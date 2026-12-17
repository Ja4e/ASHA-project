// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mock-bus verification: discovery (scanner) lifecycle,
//! Reconnect backoff workers, agent, advertisement and GattProfile
//! Registration — on a real private `dbus-daemon` bus with the zbus
//! Mock BlueZ service. Mocked verification only: no radio, no
//! Bluetoothd; the pure logic paths (rfkill sysfs, backoff math, the
//! Discovery session machine without a bus) are unit-tested inside
//! Their modules.

// The Phase-8 mock BlueZ crate (the old tests/common harness, now
// Shared with the standalone mock_bluez server).
use asha_mock_bluez as common;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{ov, AdapterState, MockBus};
use zbus::zvariant::OwnedValue;

use asha_bluetooth::advertise::{AdvertisementProfile, AdvertisementRegistration};
use asha_bluetooth::agent::{
    Agent, AgentPolicy, AgentRegistration, TrackedDeviceAuthorizationPolicy, AGENT_PATH,
};
use asha_bluetooth::discovery::{AdapterDiscovery, DiscoverySession, DiscoveryTransport};
use asha_bluetooth::gatt_profile::GattProfileRegistration;
use asha_bluetooth::pairing::PairBeforeConnectGate;
use asha_bluetooth::reconnect::{
    ReconnectBackoff, ReconnectTransport, SecondaryReconnectionManager,
};
use asha_bluetooth::resolver::Resolver;
use asha_bluetooth::settings::{DbusSettings, PairGateSettings};

static BUS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn wait_for(mut pred: impl FnMut() -> bool, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pred()
}

// ---------------------------------------------------------------------
// Discovery / scanner
// ---------------------------------------------------------------------

/// A pure fake transport (no bus): scripted properties and start/stop
/// Behavior with call recording.
struct FakeDiscovery {
    props: Mutex<std::collections::HashMap<String, OwnedValue>>,
    start_calls: AtomicU32,
    stop_calls: AtomicU32,
    fail_start_in_progress: AtomicBool,
    /// Fire an invalidate on the session DURING start (the abandoned
    /// Request path).
    invalidate_during_start: AtomicBool,
    session: Mutex<Option<Arc<DiscoverySession>>>,
    read_fails: AtomicBool,
}

impl FakeDiscovery {
    fn ready() -> Self {
        let mut props = std::collections::HashMap::new();
        props.insert("Powered".to_owned(), OwnedValue::from(true));
        props.insert("PowerState".to_owned(), ov("on"));
        props.insert("Discovering".to_owned(), OwnedValue::from(false));
        Self {
            props: Mutex::new(props),
            start_calls: AtomicU32::new(0),
            stop_calls: AtomicU32::new(0),
            fail_start_in_progress: AtomicBool::new(false),
            invalidate_during_start: AtomicBool::new(false),
            session: Mutex::new(None),
            read_fails: AtomicBool::new(false),
        }
    }

    fn set(&self, key: &str, value: OwnedValue) {
        self.props.lock().unwrap().insert(key.to_owned(), value);
    }
}

impl DiscoveryTransport for FakeDiscovery {
    fn read_properties(&self) -> zbus::Result<std::collections::HashMap<String, OwnedValue>> {
        if self.read_fails.load(Ordering::Relaxed) {
            return Err(zbus::Error::Failure("adapter gone".into()));
        }
        Ok(self.props.lock().unwrap().clone())
    }

    fn start(&self) -> zbus::Result<()> {
        self.start_calls.fetch_add(1, Ordering::Relaxed);
        if self.invalidate_during_start.swap(false, Ordering::Relaxed) {
            // The generation moves while the request is in flight.
            if let Some(session) = self.session.lock().unwrap().clone() {
                session.invalidate(false);
            }
        }
        if self.fail_start_in_progress.load(Ordering::Relaxed) {
            self.fail_start_in_progress.store(false, Ordering::Relaxed);
            return Err(zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from("org.bluez.Error.InProgress")
                    .expect("error name"),
                Some("Operation already in progress".into()),
                zbus::Message::method_call("/org/bluez/hci0", "StartDiscovery")
                    .expect("fake message")
                    .interface("org.bluez.Adapter1")
                    .expect("fake interface")
                    .build(&())
                    .expect("fake body"),
            ));
        }
        let mut props = self.props.lock().unwrap();
        props.insert("Discovering".to_owned(), OwnedValue::from(true));
        Ok(())
    }

    fn stop(&self) -> zbus::Result<()> {
        self.stop_calls.fetch_add(1, Ordering::Relaxed);
        let mut props = self.props.lock().unwrap();
        props.insert("Discovering".to_owned(), OwnedValue::from(false));
        Ok(())
    }
}

fn session_with(transport: Arc<FakeDiscovery>) -> Arc<DiscoverySession> {
    let session = DiscoverySession::new(
        transport.clone() as Arc<dyn DiscoveryTransport>,
        vec!["org.bluez.Error.InProgress".to_owned()],
    );
    *transport.session.lock().unwrap() = Some(Arc::clone(&session));
    session
}

#[test]
fn discovery_session_ownership_lifecycle() {
    let transport = Arc::new(FakeDiscovery::ready());
    let session = session_with(Arc::clone(&transport));

    // Request -> one StartDiscovery, owned.
    assert!(session.request());
    assert!(session.owned());
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 1);

    // A poll while Discovering=true: no extra traffic.
    assert!(session.ensure());
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 1);
    assert_eq!(transport.stop_calls.load(Ordering::Relaxed), 0);

    // Stop -> the release, exactly one StopDiscovery.
    session.stop();
    assert!(!session.owned());
    assert!(!session.wanted());
    assert_eq!(transport.stop_calls.load(Ordering::Relaxed), 1);

    // Ensure after stop: no intent, no traffic.
    assert!(!session.ensure());
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn discovery_adapter_not_ready_keeps_pending_release() {
    let transport = Arc::new(FakeDiscovery::ready());
    let session = session_with(Arc::clone(&transport));

    // Own a session first: the pending release only exists for a
    // Session this client actually held (BlueZ keeps it alive across
    // Adapter power-off).
    assert!(session.request());
    assert!(session.owned());
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 1);

    // The adapter goes off mid-session: Discovering=false invalidates
    // With a pending release, and no dispatch happens while not ready.
    transport.set("Powered", ov(false));
    transport.set("PowerState", ov("off"));
    transport.set("Discovering", ov(false));
    session.discovering_stopped();
    assert!(!session.ensure());
    assert!(!session.owned());
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 1);

    // PowerState != on is equally not ready (unknown is not ready).
    transport.set("Powered", ov(true));
    assert!(!session.ensure());
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 1);

    // Ready again: the pending release sends StopDiscovery first, then
    // StartDiscovery.
    transport.set("PowerState", ov("on"));
    assert!(session.ensure());
    assert!(session.owned());
    assert_eq!(transport.stop_calls.load(Ordering::Relaxed), 1);
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 2);
}

#[test]
fn discovery_in_progress_recovery() {
    let transport = Arc::new(FakeDiscovery::ready());
    let session = session_with(Arc::clone(&transport));

    transport
        .fail_start_in_progress
        .store(true, Ordering::Relaxed);
    // Simulate BlueZ holding our session: Discovering=true globally.
    transport.set("Discovering", OwnedValue::from(true));
    assert!(!session.request(), "InProgress failure: not owned");
    assert!(!session.owned());

    // Next poll: StopDiscovery (release the phantom session) then
    // StartDiscovery.
    transport.set("Discovering", OwnedValue::from(false));
    assert!(session.ensure());
    assert!(session.owned());
    assert_eq!(transport.stop_calls.load(Ordering::Relaxed), 1);
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 2);
}

#[test]
fn discovery_abandoned_success_is_released() {
    let transport = Arc::new(FakeDiscovery::ready());
    let session = session_with(Arc::clone(&transport));
    assert!(session.request());
    // An owner change invalidates the session (owned=false, generation
    // Bumps); the next start is then abandoned mid-flight by a second
    // Invalidation: the orphaned success must be released.
    session.invalidate(false);
    transport.set("Discovering", OwnedValue::from(false));
    transport
        .invalidate_during_start
        .store(true, Ordering::Relaxed);
    assert!(!session.ensure());
    assert!(!session.owned());
    assert_eq!(transport.start_calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        transport.stop_calls.load(Ordering::Relaxed),
        1,
        "the orphaned success is released immediately"
    );
}

#[test]
fn discovery_adapter_unreadable_is_retried() {
    let transport = Arc::new(FakeDiscovery::ready());
    let session = session_with(Arc::clone(&transport));
    session.request();
    transport.read_fails.store(true, Ordering::Relaxed);
    assert!(!session.ensure());
    assert!(!session.owned());
    // Recovery on the next poll.
    transport.read_fails.store(false, Ordering::Relaxed);
    assert!(session.ensure());
}

#[test]
fn discovery_over_the_bus_from_start_to_stop() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    let transport = Arc::new(AdapterDiscovery::new(blocking));
    let session = DiscoverySession::new(
        Arc::clone(&transport) as Arc<dyn DiscoveryTransport>,
        vec!["org.bluez.Error.InProgress".to_owned()],
    );

    // The ASHA discovery filter is set before discovery starts.
    transport.set_filter_asha().expect("discovery filter");

    assert!(session.request());
    assert!(session.owned());
    assert!(adapter.lock().unwrap().discovering);
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == "/org/bluez/hci0" && m == "StartDiscovery"));

    // Idempotent poll: no second StartDiscovery.
    assert!(session.ensure());
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == "/org/bluez/hci0" && m == "StartDiscovery")
            .count(),
        1
    );

    // The adapter powers off mid-session: the next poll keeps a
    // Pending release and dispatches nothing.
    adapter.lock().unwrap().powered = false;
    adapter.lock().unwrap().power_state = "off".to_owned();
    adapter.lock().unwrap().discovering = false;
    assert!(!session.ensure());
    assert!(!session.owned());

    // Power back on: release + reacquire.
    adapter.lock().unwrap().powered = true;
    adapter.lock().unwrap().power_state = "on".to_owned();
    assert!(session.ensure());
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == "/org/bluez/hci0" && m == "StopDiscovery"));

    session.stop();
    assert!(!adapter.lock().unwrap().discovering);
}

// ---------------------------------------------------------------------
// Reconnect
// ---------------------------------------------------------------------

struct FakeReconnect {
    fail_times: AtomicU32,
    attempts: AtomicU32,
    present: AtomicBool,
}

impl FakeReconnect {
    fn new(fail_times: u32) -> Self {
        Self {
            fail_times: AtomicU32::new(fail_times),
            attempts: AtomicU32::new(0),
            present: AtomicBool::new(true),
        }
    }
}

impl ReconnectTransport for FakeReconnect {
    fn try_connect(&self, _mac: &str) -> bool {
        let n = self.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        n > self.fail_times.load(Ordering::Relaxed)
    }

    fn device_present(&self, _mac: &str) -> bool {
        self.present.load(Ordering::Relaxed)
    }
}

fn quick_backoff() -> ReconnectBackoff {
    ReconnectBackoff {
        mode: "incremental".to_owned(),
        initial_delay_s: 0.05,
        max_delay_s: 0.2,
        max_attempts: 10,
        backoff_multiplier: 1.5,
        retry_attempts: 1,
        retry_delay_s: 0.01,
        immediate_first: false,
        ..ReconnectBackoff::default()
    }
}

fn manager_for(transport: Arc<FakeReconnect>) -> Arc<SecondaryReconnectionManager> {
    let bus = MockBus::start();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    let resolver = Resolver::new(
        blocking.clone(),
        async_conn.clone(),
        DbusSettings::default(),
    );
    // The gate is disabled: the reconnect tests exercise the worker,
    // Not the gate (which has its own tests).
    let gate = PairBeforeConnectGate::new(
        PairGateSettings { enabled: false },
        &DbusSettings::default(),
        blocking,
        resolver,
    );
    SecondaryReconnectionManager::new(transport, gate, quick_backoff())
}

#[test]
fn reconnect_backoff_math_matches_the_registry_modes() {
    let policy = ReconnectBackoff::default();
    // Incremental (the registered default): previous * multiplier,
    // Capped at the max delay.
    assert!((policy.next_delay(5.0, 1) - 7.5).abs() < 1e-9);
    assert!((policy.next_delay(50.0, 1) - 60.0).abs() < 1e-9, "capped");
    // Constant: always the initial delay.
    let constant = ReconnectBackoff {
        mode: "constant".into(),
        ..ReconnectBackoff::default()
    };
    assert!((constant.next_delay(50.0, 3) - 5.0).abs() < 1e-9);
    // Any other mode: the exponential-from-initial branch.
    let other = ReconnectBackoff {
        mode: "exponential".into(),
        ..ReconnectBackoff::default()
    };
    assert!((other.next_delay(50.0, 2) - (5.0 * 1.5f64.powi(2))).abs() < 1e-9);
}

#[test]
fn reconnect_worker_connects_and_publishes_once() {
    let transport = Arc::new(FakeReconnect::new(2));
    let manager = manager_for(Arc::clone(&transport));
    let reconnected: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reconnected);
    manager.set_reconnected_callback(move |mac| sink.lock().unwrap().push(mac.to_owned()));

    assert!(manager.start("AA:BB:CC:DD:EE:FF", "LeftHA"));
    assert!(wait_for(|| !reconnected.lock().unwrap().is_empty(), 5000));
    assert_eq!(reconnected.lock().unwrap()[0], "AA:BB:CC:DD:EE:FF");
    assert!(!manager.worker_active("AA:BB:CC:DD:EE:FF"), "worker exited");
    // The inner attempts: 2 failed + 1 success.
    assert_eq!(transport.attempts.load(Ordering::Relaxed), 3);
    assert!(wait_for(
        || !manager.worker_active("AA:BB:CC:DD:EE:FF"),
        2000
    ));
}

#[test]
fn reconnect_new_start_supersedes_the_old_worker() {
    let transport = Arc::new(FakeReconnect::new(0));
    let manager = manager_for(Arc::clone(&transport));
    let reconnected: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reconnected);
    manager.set_reconnected_callback(move |mac| sink.lock().unwrap().push(mac.to_owned()));

    assert!(manager.start("AA:BB:CC:DD:EE:FF", "LeftHA"));
    assert!(manager.worker_active("AA:BB:CC:DD:EE:FF"));
    // A second start supersedes: still exactly one live worker, and
    // The reconnect publishes exactly once.
    assert!(manager.start("AA:BB:CC:DD:EE:FF", "LeftHA"));
    assert!(wait_for(|| !reconnected.lock().unwrap().is_empty(), 5000));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        reconnected.lock().unwrap().len(),
        1,
        "the superseded worker's success is suppressed"
    );
}

#[test]
fn reconnect_cancel_and_removal_stop_the_worker() {
    let transport = Arc::new(FakeReconnect::new(u32::MAX)); // never connects
    let manager = manager_for(Arc::clone(&transport));
    assert!(manager.start("AA:BB:CC:DD:EE:FF", "LeftHA"));
    assert!(manager.worker_active("AA:BB:CC:DD:EE:FF"));
    manager.cancel("AA:BB:CC:DD:EE:FF");
    assert!(
        wait_for(|| !manager.worker_active("AA:BB:CC:DD:EE:FF"), 2000),
        "cancel stops the worker promptly"
    );

    // A worker whose device disappears mid-backoff also ends.
    assert!(manager.start("AA:BB:CC:DD:EE:FF", "LeftHA"));
    transport.present.store(false, Ordering::Relaxed);
    assert!(
        wait_for(|| !manager.worker_active("AA:BB:CC:DD:EE:FF"), 2000),
        "a removed device ends its worker"
    );
}

#[test]
fn reconnect_gives_up_after_max_attempts() {
    let transport = Arc::new(FakeReconnect::new(u32::MAX));
    let mut backoff = quick_backoff();
    backoff.max_attempts = 2;
    backoff.initial_delay_s = 0.02;
    let bus = MockBus::start();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    let resolver = Resolver::new(
        blocking.clone(),
        async_conn.clone(),
        DbusSettings::default(),
    );
    let gate = PairBeforeConnectGate::new(
        PairGateSettings { enabled: false },
        &DbusSettings::default(),
        blocking,
        resolver,
    );
    let manager = SecondaryReconnectionManager::new(
        Arc::clone(&transport) as Arc<dyn ReconnectTransport>,
        gate,
        backoff,
    );
    assert!(manager.start("AA:BB:CC:DD:EE:FF", "LeftHA"));
    assert!(wait_for(
        || !manager.worker_active("AA:BB:CC:DD:EE:FF"),
        5000
    ));
    // Max_attempts=2 outer attempts, each with 1 inner connect.
    assert_eq!(
        manager_attempts(&transport),
        2,
        "the outer attempt budget is respected"
    );
}

fn manager_attempts(transport: &FakeReconnect) -> u32 {
    transport.attempts.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------
// Agent, advertisement, GattProfile (object-server registrations)
// ---------------------------------------------------------------------

#[allow(clippy::type_complexity)]
fn manager_stack() -> (
    MockBus,
    Arc<Mutex<AdapterState>>,
    zbus::blocking::Connection,
    zbus::Connection,
) {
    // NOTE: tests using this stack hold BUS_LOCK for their whole body
    // (the registration choreography — the mock calls back into our
    // Served objects across runtimes — must not interleave with
    // Another test's under load).
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    (bus, adapter, blocking, async_conn)
}

#[test]
fn agent_registration_fail_closed_decisions_and_unregister() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, _adapter, blocking, async_conn) = manager_stack();

    let (agent, released) = Agent::new(None);
    let registration = AgentRegistration::register(
        blocking,
        async_conn,
        agent,
        AGENT_PATH,
        "NoInputNoOutput",
        true,
    )
    .expect("agent registration");

    // The mock AgentManager1 recorded the registration with the
    // Capability and verified the object (its RegisterAgent call into
    // Our agent was refused fail-closed with org.bluez.Error.Canceled
    // — BlueZ accepts the registration anyway, as the real daemon does
    // For capability registration).
    assert_eq!(bus.agent_registrations().len(), 1);
    let (path, capability, _) = &bus.agent_registrations()[0];
    assert_eq!(path, AGENT_PATH);
    assert_eq!(capability, "NoInputNoOutput");
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == "AgentManager1" && m.starts_with("RequestDefaultAgent")));

    // Direct fail-closed decision: an absent policy cancels every
    // Request. The proxy targets OUR served object through the mock's
    // Connection (destination = our unique name).
    let client_name = bus.agent_registrations()[0].2.clone();
    let device = zbus::zvariant::ObjectPath::try_from("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF")
        .expect("device path");
    let decision = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "RequestAuthorization",
        &(device,),
    );
    assert!(
        decision.contains("Canceled")
            || decision.contains("canceled")
            || decision.contains("org.bluez.Error"),
        "the decision is refused fail-closed, got: {decision}"
    );

    // Release from BlueZ (adapter teardown): the released flag flips.
    let release = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "Release",
        &(),
    );
    assert!(
        !release.contains("Error") && !release.contains("error"),
        "Release succeeds, got: {release}"
    );
    assert!(wait_for(|| released.load(Ordering::Relaxed), 2000));

    // Unregister on drop.
    drop(registration);
    assert!(bus.agent_registrations().is_empty());
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == "AgentManager1" && m.starts_with("UnregisterAgent")));
}

#[test]
fn agent_tracked_device_policy_authorizes_tracked_and_refuses_strangers() {
    // The field fix: BlueZ forwards the Just Works pairing
    // Confirmation of a device the manager tracks to the agent as
    // RequestAuthorization/RequestConfirmation — the tracked-device
    // Policy must APPROVE those (a headless manager canceling its own
    // Aid's pairing is what killed the link: SMP "numeric comparison
    // Failed" -> disconnect), while strangers and the no-source
    // Pin/passkey requests keep the fail-closed refusal.
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, _adapter, blocking, async_conn) = manager_stack();

    // The tracked set: the manager's monitor view — the aid from the
    // Field log (an RPA), recognized by object path or MAC.
    let tracked: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync> =
        std::sync::Arc::new(|device: &str| {
            device.ends_with("dev_4A_BB_CC_DD_EE_03") || device == "4A:BB:CC:DD:EE:03"
        });
    let policy = TrackedDeviceAuthorizationPolicy::new(tracked);
    let (agent, _released) = Agent::new(Some(std::sync::Arc::new(policy) as Arc<dyn AgentPolicy>));
    let registration = AgentRegistration::register(
        blocking,
        async_conn,
        agent,
        AGENT_PATH,
        "NoInputNoOutput",
        true,
    )
    .expect("agent registration");
    let client_name = bus.agent_registrations()[0].2.clone();

    let known = zbus::zvariant::ObjectPath::try_from("/org/bluez/hci0/dev_4A_BB_CC_DD_EE_03")
        .expect("device path");
    let stranger = zbus::zvariant::ObjectPath::try_from("/org/bluez/hci0/dev_11_22_33_44_55_66")
        .expect("device path");

    // The Just Works step the aid actually triggered (the passkey is
    // The numeric-comparison value from the field log).
    let authorized = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "RequestAuthorization",
        &(known.clone(),),
    );
    assert!(
        !authorized.contains("Error") && !authorized.contains("error"),
        "the tracked device's RequestAuthorization is approved, got: {authorized}"
    );
    let confirmed = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "RequestConfirmation",
        &(known.clone(), 0x000c7488u32),
    );
    assert!(
        !confirmed.contains("Error") && !confirmed.contains("error"),
        "the tracked device's RequestConfirmation is approved, got: {confirmed}"
    );

    // Strangers: canceled (the original fail-closed posture).
    let refused = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "RequestAuthorization",
        &(stranger.clone(),),
    );
    assert!(
        refused.contains("Canceled") || refused.contains("org.bluez.Error"),
        "a stranger's request is refused, got: {refused}"
    );
    let refused_service = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "AuthorizeService",
        &(stranger, "0000fdf0-0000-1000-8000-00805f9b34fb"),
    );
    assert!(
        refused_service.contains("Canceled") || refused_service.contains("org.bluez.Error"),
        "a stranger's service authorization is refused, got: {refused_service}"
    );

    // No pin/passkey source exists (NoInputNoOutput): refused even
    // For the tracked device.
    let pin = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "RequestPinCode",
        &(known.clone(),),
    );
    assert!(
        pin.contains("Canceled") || pin.contains("org.bluez.Error"),
        "RequestPinCode has no source and is refused, got: {pin}"
    );
    let passkey = runtime_call(
        &bus,
        &client_name,
        AGENT_PATH,
        "org.bluez.Agent1",
        "RequestPasskey",
        &(known.clone(),),
    );
    assert!(
        passkey.contains("Canceled") || passkey.contains("org.bluez.Error"),
        "RequestPasskey has no source and is refused, got: {passkey}"
    );

    drop(registration);
    assert!(bus.agent_registrations().is_empty());
}

/// Call a method on a served object of ours through the mock's
/// Connection, returning the reply (or the error text).
fn runtime_call<B: serde::Serialize + zbus::zvariant::DynamicType>(
    bus: &MockBus,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> String {
    common::runtime().block_on(async {
        let proxy = zbus::Proxy::new(
            &bus.server,
            dest,
            zbus::zvariant::ObjectPath::try_from(path).unwrap(),
            iface,
        )
        .await
        .expect("proxy");
        match proxy.call_method(method, body).await {
            Ok(reply) => format!("{:?}", reply.body()),
            Err(e) => e.to_string(),
        }
    })
}

#[test]
fn agent_re_register_after_bluez_restart() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, _adapter, blocking, async_conn) = manager_stack();
    let (agent, _released) = Agent::new(None);
    let registration = AgentRegistration::register(
        blocking,
        async_conn,
        agent,
        AGENT_PATH,
        "NoInputNoOutput",
        false,
    )
    .expect("agent registration");

    // BlueZ restarts: the daemon-side registration is gone.
    bus.release_bluez_name();
    bus.reacquire_bluez_name();
    bus.clear_agent_registrations();

    registration.re_register().expect("re-register");
    assert_eq!(bus.agent_registrations().len(), 1);
    drop(registration);
    assert!(bus.agent_registrations().is_empty());
}

#[test]
fn advertisement_registration_properties_and_release() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, _adapter, blocking, async_conn) = manager_stack();
    let client_name = async_conn
        .unique_name()
        .map(|n| n.to_string())
        .expect("client unique name");
    let profile = AdvertisementProfile::default();
    let registration = AdvertisementRegistration::register(blocking, async_conn, profile, 0)
        .expect("advertisement registration");

    let all = common::runtime().block_on(async {
        let proxy = zbus::Proxy::new(
            &bus.server,
            client_name.clone(),
            zbus::zvariant::ObjectPath::try_from("/org/bluez/example/advertisement0").unwrap(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        .expect("props proxy");
        let reply = proxy
            .call_method("GetAll", &("org.bluez.LEAdvertisement1",))
            .await
            .expect("GetAll");
        let map: std::collections::HashMap<String, OwnedValue> =
            reply.body().deserialize().expect("props");
        map
    });
    assert_eq!(
        all.get("Type")
            .and_then(|v| v.downcast_ref::<String>().ok())
            .as_deref(),
        Some("peripheral")
    );
    assert_eq!(
        all.get("LocalName")
            .and_then(|v| v.downcast_ref::<String>().ok())
            .as_deref(),
        Some("ASHA Stream")
    );
    let uuids = all
        .get("ServiceUUIDs")
        .and_then(|v| match &**v {
            zbus::zvariant::Value::Array(a) => Some(
                a.iter()
                    .filter_map(|e| match e {
                        zbus::zvariant::Value::Str(s) => Some(s.to_string()),
                        _ => None,
                    })
                    .collect::<Vec<String>>(),
            ),
            _ => None,
        })
        .expect("service uuids");
    assert_eq!(uuids.len(), 1);

    // Release (BlueZ dropping the advertisement) is observable.
    let released = common::runtime().block_on(async {
        let proxy = zbus::Proxy::new(
            &bus.server,
            client_name.clone(),
            zbus::zvariant::ObjectPath::try_from("/org/bluez/example/advertisement0").unwrap(),
            "org.bluez.LEAdvertisement1",
        )
        .await
        .expect("ad proxy");
        proxy.call_method("Release", &()).await.map(|_| ())
    });
    assert!(released.is_ok());

    // Unregister on drop: UnregisterAdvertisement recorded.
    drop(registration);
    assert!(wait_for(
        || bus
            .calls()
            .iter()
            .any(|(p, m)| p == "/org/bluez/hci0" && m.starts_with("UnregisterAdvertisement")),
        2000
    ));
}

#[test]
fn gatt_profile_registration_reports_asha_uuids() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, _adapter, blocking, async_conn) = manager_stack();
    let registration =
        GattProfileRegistration::register(blocking, async_conn).expect("profile registration");

    // The mock GattManager1 examined our application tree through its
    // ObjectManager before accepting the registration, and saw the
    // ASHA service UUID on the GattProfile1 object.
    assert_eq!(bus.gatt_registrations().len(), 1);
    let (path, uuids, _) = &bus.gatt_registrations()[0];
    assert_eq!(path, "/org/bluez/asha");
    assert_eq!(
        uuids,
        &vec!["0000fdf0-0000-1000-8000-00805f9b34fb".to_owned()],
        "the fdf0 ASHA service UUID is what BlueZ watches for"
    );

    // Unregister on drop.
    drop(registration);
    assert!(bus.gatt_registrations().is_empty());
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == "GattManager1" && m.starts_with("UnregisterApplication")));
}
