// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A real private D-Bus bus (`dbus-daemon --session`) with a mock
//! BlueZ service implemented through zbus interfaces — the mock-D-Bus
//! test rig. The mock owns the `org.bluez` name and serves:
//!
//! * `org.freedesktop.DBus.ObjectManager` at `/org/bluez`
//!   (`GetManagedObjects` + `InterfacesAdded`/`InterfacesRemoved`
//!   signals) — or, with [`MockBus::start_root_om`], at the bus root
//!   `/` only, the layout stock bluetoothd actually serves,
//! * `org.bluez.Device1` objects with Connect/Disconnect/Pair and the
//!   observed properties,
//! * `org.bluez.GattCharacteristic1` objects with
//!   ReadValue/WriteValue/StartNotify/StopNotify, recorded writes and
//!   configurable failures/hangs (for timeout→uncertain semantics),
//! * `org.freedesktop.DBus.Properties.PropertiesChanged` emission for
//!   property and Value (notification) changes.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, Connection};
mod mock_adapter;
mod mock_adv_monitor;
mod mock_gatt;
pub use mock_adapter::{AdapterState, MockAdapter, MockAgentManager, MockGattManager};
pub use mock_adv_monitor::MockAdvMonitorManager;
pub use mock_gatt::{MockChar, MockDevice, MockObjectManager};

/// The mock's shared state, mutated by the tests and read by the
/// served interfaces.
#[derive(Default)]
pub struct BusState {
    /// path → interface → properties.
    pub objects: HashMap<String, HashMap<String, HashMap<String, OwnedValue>>>,
    /// Every WriteValue: (path, payload).
    pub writes: Vec<(String, Vec<u8>)>,
    /// Every method call: (path, method).
    pub calls: Vec<(String, String)>,
    /// ReadValue replies: path → value (a hang when missing).
    pub reads: HashMap<String, Vec<u8>>,
    /// WriteValue behavior: path → Hang | Error(msg) | Ok.
    pub write_behavior: HashMap<String, MethodBehavior>,
    /// ReadValue behavior: path → Hang | Error(msg) (Ok by default).
    pub read_behavior: HashMap<String, MethodBehavior>,
    /// Pair behavior per device path (Ok by default).
    pub pair_behavior: HashMap<String, MethodBehavior>,
    /// Test tooling: device PATHS whose NEXT Device1.Connect models the
    /// real BlueZ TOCTOU race the terminal classification exists for —
    /// the object existed at pair-gate time but is gone when the
    /// connect executes, so BlueZ answers UnknownObject (the
    /// connector's OUTCOME_NOT_AVAILABLE).
    pub vanish_on_connect: std::collections::HashSet<String>,
    /// Test tooling: device PATHS whose NEXT Device1.Connect answers an
    /// error. `(message, link_up)`: with `link_up` the device ALSO ends
    /// up `Connected=true` — the real BlueZ pattern where the reply
    /// reports a timeout/abort while the link came up anyway.
    pub connect_error: HashMap<String, (String, bool)>,
    /// Test tooling: device PATHS whose NEXT Device1.Connect is held
    /// until released by the test (async pending -> D-Bus timeout).
    pub connect_holds: HashMap<String, tokio::sync::oneshot::Receiver<Result<(), String>>>,
    /// Test tooling: device PATHS whose Connect behavior is scripted.
    pub connect_behavior: HashMap<String, MethodBehavior>,
    /// Concurrent in-flight Connect calls per device path.
    pub connect_in_flight: HashMap<String, usize>,
    /// High-water mark of concurrent Connect calls per device path.
    pub connect_max_in_flight: HashMap<String, usize>,
    /// Test tooling: hold the NEXT GetManagedObjects reply until released.
    pub managed_objects_hold: Option<(
        tokio::sync::oneshot::Receiver<()>,
        Arc<std::sync::atomic::AtomicBool>,
    )>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MethodBehavior {
    Ok,
    Hang,
    Error(String),
}

pub type SharedState = Arc<Mutex<BusState>>;

/// Test handle for a held Device1.Connect call. Complete it with a
/// success or error reply; the mock method returns to its caller.
pub struct ConnectHold {
    tx: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<(), String>>>>,
}

impl ConnectHold {
    pub fn complete_ok(&self) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(Ok(()));
        }
    }
    pub fn complete_error(&self, message: impl Into<String>) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(Err(message.into()));
        }
    }
}

/// Test handle for a held GetManagedObjects call.
pub struct ManagedObjectsHold {
    tx: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    started: Arc<std::sync::atomic::AtomicBool>,
}

impl ManagedObjectsHold {
    pub fn complete(&self) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }

    pub fn waiting(&self) -> bool {
        self.started.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A GattProfile registration as the mock GattManager1 observed it:
/// (application path, the UUIDs the application reported, sender).
pub type GattRegistration = (String, Vec<String>, String);

/// One persistent tokio runtime for every connection the harness
/// builds: zbus's tokio executor must stay alive for the lifetime of
/// its connection, so ephemeral per-call runtimes would wedge the bus
/// under parallel tests.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime")
    })
}

/// OwnedValue from any Value-convertible (OwnedValue has no direct
/// From<String> etc.).
pub fn ov<V: Into<zbus::zvariant::Value<'static>>>(v: V) -> OwnedValue {
    let value: zbus::zvariant::Value<'static> = v.into();
    value.try_into().expect("owned value")
}

// ---------------------------------------------------------------------
// The bus harness
// ---------------------------------------------------------------------

pub struct MockBus {
    pub address: String,
    pub state: SharedState,
    pub server: Connection,
    daemon: std::process::Child,
    socket: std::path::PathBuf,
    /// Keeps the bus socket directory alive as long as the harness.
    _dir: tempfile::TempDir,
    /// Where this bus serves its ObjectManager ("/org/bluez" for the
    /// classic layout, "/" for the stock-bluetoothd layout).
    om_path: String,
    /// Agent registrations observed by the mock AgentManager1.
    agent_registrations: Arc<Mutex<Vec<(String, String, String)>>>,
    /// GattProfile registrations observed by the mock GattManager1.
    gatt_registrations: Arc<Mutex<Vec<GattRegistration>>>,
    /// Advertisement paths registered with the mock Adapter1.
    advertisements_shared: Arc<Mutex<Vec<String>>>,
    /// Advertisement monitors registered with the mock manager.
    adv_monitor_registrations: Arc<Mutex<Vec<(String, String)>>>,
}

impl MockBus {
    /// Start the private daemon and serve the mock BlueZ tree with the
    /// ObjectManager at `/org/bluez` (the layout the original harness
    /// used).
    pub fn start() -> Self {
        Self::start_at("/org/bluez")
    }

    /// Start with the ObjectManager at the bus ROOT (`/`) ONLY — the
    /// layout stock bluetoothd serves (and the Python manager's busctl
    /// calls query). A manager that hardcodes `/org/bluez` sees
    /// `UnknownMethod` and discovers nothing against this bus.
    pub fn start_root_om() -> Self {
        Self::start_at("/")
    }

    fn start_at(om_path: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let kept_dir = dir.path().to_path_buf();
        let socket = kept_dir.join("bus");
        let socket_str = socket.to_str().unwrap().to_owned();
        let mut daemon = std::process::Command::new("dbus-daemon")
            .arg("--session")
            .arg("--nofork")
            .arg("--print-address=1")
            .arg(format!("--address=unix:path={socket_str}"))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon");

        // The first stdout line is the bus address.
        let address = {
            use std::io::BufRead;
            let stdout = daemon.stdout.take().expect("daemon stdout");
            let reader = std::io::BufReader::new(stdout);
            let mut first = String::new();
            // The reader must live only for the first line.
            let mut reader = reader;
            reader.read_line(&mut first).expect("bus address line");
            first.trim().to_owned()
        };

        // Wait for the socket to exist.
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let state: SharedState = Arc::new(Mutex::new(BusState::default()));
        let server = Self::serve(&address, &state, om_path).expect("serve mock bluez");

        Self {
            address,
            state,
            server,
            daemon,
            socket,
            _dir: dir,
            om_path: om_path.to_owned(),
            agent_registrations: Arc::new(Mutex::new(Vec::new())),
            gatt_registrations: Arc::new(Mutex::new(Vec::new())),
            advertisements_shared: Arc::new(Mutex::new(Vec::new())),
            adv_monitor_registrations: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn serve(address: &str, state: &SharedState, om_path: &str) -> zbus::Result<Connection> {
        let om = MockObjectManager {
            state: Arc::clone(state),
        };
        let builder = zbus::connection::Builder::address(address)?
            .serve_at(om_path, om)?
            .name("org.bluez")?;
        runtime().block_on(builder.build())
    }

    /// Add (and serve) a Device1 object.
    pub fn add_device(&self, mac: &str, name: &str, paired: bool) -> String {
        self.add_device_at("/org/bluez/hci0", mac, name, paired)
    }

    /// Add (and serve) a Device1 object under an arbitrary adapter path.
    pub fn add_device_at(&self, adapter_path: &str, mac: &str, name: &str, paired: bool) -> String {
        let suffix = format!("dev_{}", mac.replace(':', "_").to_ascii_uppercase());
        let path = format!("{adapter_path}/{suffix}");
        let props: HashMap<String, OwnedValue> = HashMap::from([
            ("Address".to_owned(), ov(mac.to_owned())),
            ("Name".to_owned(), ov(name.to_owned())),
            ("Alias".to_owned(), ov(name.to_owned())),
            ("Connected".to_owned(), ov(false)),
            ("ServicesResolved".to_owned(), ov(false)),
            ("Paired".to_owned(), ov(paired)),
            ("RSSI".to_owned(), ov(0i16)),
        ]);
        {
            let mut state = asha_core::poison::recover(self.state.lock());
            state
                .objects
                .entry(path.clone())
                .or_default()
                .insert("org.bluez.Device1".to_owned(), props);
        }
        let device = MockDevice {
            state: Arc::clone(&self.state),
            path: path.clone(),
            conn: Some(self.server.clone()),
        };
        self.serve_object(&path, device);
        path
    }

    /// Set a Device1 `ServiceData` advertisement payload on a device
    /// (R2 testing): `payload` is the Service Data of the 16-bit
    /// service `uuid16` (the bytes AFTER the UUID, exactly as BlueZ
    /// reports them in the ServiceData dict value).
    pub fn set_service_data(&self, device_path: &str, uuid16: &str, payload: &[u8]) {
        // ServiceData is a{sv}: rebuild the whole dict from the
        // objects map (existing entries kept, this UUID replaced) and
        // store it back as one OwnedValue.
        let key = uuid16.to_ascii_lowercase();
        let mut dict: std::collections::BTreeMap<String, OwnedValue> =
            self.service_data_map(device_path).unwrap_or_default();
        dict.insert(key, ov(payload.to_vec()));
        let dict_value = self.owned_dict(dict.clone());
        {
            let mut state = asha_core::poison::recover(self.state.lock());
            state
                .objects
                .entry(device_path.to_owned())
                .or_default()
                .entry("org.bluez.Device1".to_owned())
                .or_default()
                .insert("ServiceData".to_owned(), dict_value);
        }
        // Emit the property change the way bluetoothd does.
        let emit_value = self
            .service_data_of(device_path)
            .unwrap_or_else(|| self.owned_dict(std::collections::BTreeMap::new()));
        self.set_property(device_path, "org.bluez.Device1", "ServiceData", emit_value);
    }

    /// A `a{sv}` OwnedValue from a plain map (the ServiceData shape
    /// BlueZ reports).
    fn owned_dict(&self, map: std::collections::BTreeMap<String, OwnedValue>) -> OwnedValue {
        let value: zbus::zvariant::Value<'_> =
            zbus::zvariant::Value::Dict(zbus::zvariant::Dict::from(map));
        value.try_into().expect("owned ServiceData dict")
    }

    /// The device's ServiceData entries as a plain map (test
    /// assertions and the dict rebuild above).
    fn service_data_map(
        &self,
        device_path: &str,
    ) -> Option<std::collections::BTreeMap<String, OwnedValue>> {
        let state = asha_core::poison::recover(self.state.lock());
        let value = state
            .objects
            .get(device_path)?
            .get("org.bluez.Device1")?
            .get("ServiceData")?
            .clone();
        let v: zbus::zvariant::Value<'_> = value.into();
        let d = match v {
            zbus::zvariant::Value::Dict(d) => d,
            _ => return None,
        };
        let mut out = std::collections::BTreeMap::new();
        for (k, val) in d.iter() {
            let key: String = k.try_into().ok()?;
            let owned: OwnedValue = val.clone().try_into().ok()?;
            out.insert(key, owned);
        }
        Some(out)
    }

    /// The device's current ServiceData property (test assertions).
    pub fn service_data_of(&self, device_path: &str) -> Option<OwnedValue> {
        let state = asha_core::poison::recover(self.state.lock());
        state
            .objects
            .get(device_path)?
            .get("org.bluez.Device1")?
            .get("ServiceData")
            .cloned()
    }

    /// Add (and serve) a GattService1 wrapper entry with one
    /// characteristic (unique service/char indexes per device).
    pub fn add_characteristic(&self, device_path: &str, uuid: &str) -> String {
        let next_index = {
            let state = asha_core::poison::recover(self.state.lock());
            state
                .objects
                .keys()
                .filter(|p| p.starts_with(device_path) && p.contains("char"))
                .count()
                + 1
        };
        let service_path = format!("{device_path}/service{next_index:04}");
        let char_path = format!("{service_path}/char{next_index:04}");
        {
            let mut state = asha_core::poison::recover(self.state.lock());
            state
                .objects
                .entry(service_path.clone())
                .or_default()
                .insert(
                    "org.bluez.GattService1".to_owned(),
                    HashMap::from([
                        ("UUID".to_owned(), ov("service-uuid".to_owned())),
                        ("Device".to_owned(), ov(device_path.to_owned())),
                    ]),
                );
            state.objects.entry(char_path.clone()).or_default().insert(
                "org.bluez.GattCharacteristic1".to_owned(),
                HashMap::from([
                    ("UUID".to_owned(), ov(uuid.to_owned())),
                    ("Service".to_owned(), ov(service_path.clone())),
                    (
                        "Flags".to_owned(),
                        ov(vec![
                            "read".to_owned(),
                            "write".to_owned(),
                            "notify".to_owned(),
                        ]),
                    ),
                ]),
            );
        }
        let char = MockChar {
            state: Arc::clone(&self.state),
            path: char_path.clone(),
        };
        self.serve_object(&char_path, char);
        char_path
    }

    /// Serve the five ASHA characteristics for a device and return
    /// their (uuid → path) map.
    pub fn add_asha_characteristics(&self, device_path: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for uuid in asha_bluetooth::bluez::ASHA_REQUIRED_UUIDS {
            out.insert(uuid.to_owned(), self.add_characteristic(device_path, uuid));
        }
        out
    }

    fn serve_object<I>(&self, path: &str, iface: I)
    where
        I: zbus::object_server::Interface + Send + Sync + 'static,
    {
        let server = self.server.object_server();
        let path = ObjectPath::try_from(path).expect("valid path");
        let fut = server.at(path, iface);
        runtime().block_on(fut).expect("serve object");
    }

    /// Change a property through the standard Properties.Set, then emit
    /// PropertiesChanged the way bluetoothd does (raw signal on the
    /// same path; the property value is carried in the changed dict).
    pub fn set_property(&self, path: &str, iface: &str, key: &str, value: OwnedValue) {
        {
            let mut state = asha_core::poison::recover(self.state.lock());
            state
                .objects
                .entry(path.to_owned())
                .or_default()
                .entry(iface.to_owned())
                .or_default()
                .insert(key.to_owned(), value.clone());
        }
        let value: Value<'_> = value.into();
        let changed: std::collections::HashMap<&str, Value<'_>> =
            std::collections::HashMap::from([(key, value)]);
        let msg =
            zbus::Message::signal(path, "org.freedesktop.DBus.Properties", "PropertiesChanged")
                .expect("signal builder")
                .build(&(iface.to_owned(), changed, Vec::<String>::new()))
                .expect("signal message");
        runtime().block_on(self.server.send(&msg)).expect("emit");
    }

    /// Emit an ObjectManager signal (InterfacesRemoved for device
    /// removal; InterfacesAdded is delivered through property changes
    /// in this harness).
    pub fn emit_interfaces_removed(&self, path: &str, ifaces: &[&str]) {
        let msg = zbus::Message::signal(
            self.om_path.as_str(),
            "org.freedesktop.DBus.ObjectManager",
            "InterfacesRemoved",
        )
        .expect("signal builder")
        .build(&(
            zbus::zvariant::ObjectPath::try_from(path).expect("path"),
            ifaces.to_vec(),
        ))
        .expect("signal message");
        runtime()
            .block_on(self.server.send(&msg))
            .expect("send signal");
    }

    /// Release the org.bluez name (the first half of a BlueZ restart).
    pub fn release_bluez_name(&self) {
        runtime()
            .block_on(self.server.release_name("org.bluez"))
            .expect("release name");
    }

    /// Re-acquire the org.bluez name (the second half of a BlueZ
    /// restart: the NameOwnerChanged signal with a new owner).
    pub fn reacquire_bluez_name(&self) {
        runtime()
            .block_on(self.server.request_name("org.bluez"))
            .expect("re-acquire name");
    }

    /// A client connection (async) bound to this bus.
    pub fn client_async(&self) -> zbus::Connection {
        let builder =
            zbus::connection::Builder::address(self.address.as_str()).expect("client builder");
        runtime()
            .block_on(builder.build())
            .expect("client connection")
    }

    pub fn writes(&self) -> Vec<(String, Vec<u8>)> {
        asha_core::poison::recover(self.state.lock()).writes.clone()
    }

    /// The Device1 object path of a tracked device, by MAC (the
    /// command protocol resolves `add_asha`/`seed_read` targets).
    pub fn device_path_of(&self, mac: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .objects
            .iter()
            .filter(|(path, _)| path.starts_with("/org/bluez/hci0/dev_"))
            .find(|(_, ifaces)| {
                ifaces
                    .get("org.bluez.Device1")
                    .and_then(|props| props.get("Address"))
                    .and_then(|v| v.downcast_ref::<String>().ok())
                    .map(|a| a.eq_ignore_ascii_case(mac))
                    .unwrap_or(false)
            })
            .map(|(path, _)| path.clone())
    }

    /// The characteristic object path for (device MAC, UUID), when
    /// that characteristic already exists.
    pub fn characteristic_path_of(&self, mac: &str, uuid: &str) -> Option<String> {
        let device = self.device_path_of(mac)?;
        let prefix = format!("{device}/");
        self.state
            .lock()
            .unwrap()
            .objects
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix))
            .find(|(_, ifaces)| {
                ifaces
                    .get("org.bluez.GattCharacteristic1")
                    .and_then(|props| props.get("UUID"))
                    .and_then(|v| v.downcast_ref::<String>().ok())
                    .map(|u| u.eq_ignore_ascii_case(uuid))
                    .unwrap_or(false)
            })
            .map(|(path, _)| path.clone())
    }

    /// Seed a characteristic's ReadValue payload (by device MAC +
    /// characteristic UUID).
    pub fn seed_read(&self, mac: &str, uuid: &str, data: Vec<u8>) {
        if let Some(path) = self.characteristic_path_of(mac, uuid) {
            asha_core::poison::recover(self.state.lock())
                .reads
                .insert(path, data);
        }
    }

    /// Server-side device removal (the command protocol's
    /// `remove_device`): purge the device's object subtree and emit
    /// InterfacesRemoved, exactly as a BlueZ that dropped the device
    /// does (the monitor must forget it).
    pub fn remove_device_object(&self, mac: &str) -> bool {
        let Some(path) = self.device_path_of(mac) else {
            return false;
        };
        let prefix = format!("{path}/");
        self.state
            .lock()
            .unwrap()
            .objects
            .retain(|k, _| k != &path && !k.starts_with(&prefix));
        self.emit_interfaces_removed(&path, &["org.bluez.Device1"]);
        true
    }

    /// Test tooling: arm the NEXT Device1.Connect for `mac` to model
    /// the vanished-object race (see BusState::vanish_on_connect).
    pub fn vanish_on_connect(&self, mac: &str) -> bool {
        let Some(path) = self.device_path_of(mac) else {
            return false;
        };
        asha_core::poison::recover(self.state.lock())
            .vanish_on_connect
            .insert(path);
        true
    }

    /// Make the NEXT `Connect` for `mac` answer `message` as an error;
    /// with `link_up` the device is also left `Connected=true`.
    pub fn fail_next_connect(&self, mac: &str, message: &str, link_up: bool) -> bool {
        let Some(path) = self.device_path_of(mac) else {
            return false;
        };
        self.state
            .lock()
            .unwrap()
            .connect_error
            .insert(path, (message.to_owned(), link_up));
        true
    }

    /// Hold the NEXT GetManagedObjects reply until released.
    pub fn hold_next_managed_objects(&self) -> ManagedObjectsHold {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        asha_core::poison::recover(self.state.lock()).managed_objects_hold =
            Some((rx, Arc::clone(&started)));
        ManagedObjectsHold {
            tx: std::sync::Mutex::new(Some(tx)),
            started,
        }
    }

    /// Hold the NEXT Device1.Connect call for `mac` open until the
    /// returned handle is completed. Used by timeout / pending-connect /
    /// generation-invalidation tests (deterministic, no sleeps).
    pub fn hold_next_connect(&self, mac: &str) -> Option<ConnectHold> {
        let path = self.device_path_of(mac)?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        asha_core::poison::recover(self.state.lock())
            .connect_holds
            .insert(path, rx);
        Some(ConnectHold {
            tx: std::sync::Mutex::new(Some(tx)),
        })
    }

    /// Set an adapter's authoritative power state and emit the
    /// matching Adapter1 PropertiesChanged signal (PowerState included
    /// when `power_state` is `Some`; `None` models older BlueZ that
    /// does not expose the optional property).
    pub fn set_adapter_power_at(
        &self,
        path: &str,
        adapter: &Arc<Mutex<AdapterState>>,
        powered: bool,
        power_state: Option<&str>,
    ) {
        {
            let mut state = asha_core::poison::recover(adapter.lock());
            state.powered = powered;
            if let Some(ps) = power_state {
                state.power_state = ps.to_owned();
            }
            if !powered {
                state.discovering = false;
            }
        }
        {
            let mut state = asha_core::poison::recover(self.state.lock());
            if let Some(ifaces) = state.objects.get_mut(path) {
                if let Some(props) = ifaces.get_mut("org.bluez.Adapter1") {
                    props.insert("Powered".to_owned(), ov(powered));
                    if let Some(ps) = power_state {
                        props.insert("PowerState".to_owned(), ov(ps.to_owned()));
                    }
                    if !powered {
                        props.insert("Discovering".to_owned(), ov(false));
                    }
                }
            }
        }
        let mut changed: HashMap<String, Value<'_>> = HashMap::new();
        changed.insert("Powered".to_owned(), Value::Bool(powered));
        if let Some(ps) = power_state {
            changed.insert("PowerState".to_owned(), Value::Str(ps.into()));
        }
        if !powered {
            changed.insert("Discovering".to_owned(), Value::Bool(false));
        }
        let msg =
            zbus::Message::signal(path, "org.freedesktop.DBus.Properties", "PropertiesChanged")
                .expect("signal builder")
                .build(&(
                    "org.bluez.Adapter1".to_owned(),
                    changed,
                    Vec::<String>::new(),
                ))
                .expect("signal message");
        runtime().block_on(self.server.send(&msg)).expect("emit");
    }

    pub fn set_adapter_power(
        &self,
        adapter: &Arc<Mutex<AdapterState>>,
        powered: bool,
        power_state: Option<&str>,
    ) {
        self.set_adapter_power_at("/org/bluez/hci0", adapter, powered, power_state);
    }

    /// Add and serve a second Adapter1 object (multi-adapter tests).
    pub fn add_adapter_at(
        &self,
        path: &str,
        powered: bool,
        power_state: Option<&str>,
    ) -> Arc<Mutex<AdapterState>> {
        let ad_state = AdapterState {
            powered,
            power_state: power_state
                .map(str::to_owned)
                .unwrap_or_else(|| AdapterState::default().power_state),
            ..AdapterState::default()
        };
        let adapter_state = Arc::new(Mutex::new(ad_state));
        let adapter = MockAdapter {
            state: Arc::clone(&self.state),
            adapter: Arc::clone(&adapter_state),
            path: path.to_owned(),
            advertisements: Arc::clone(&self.advertisements_shared),
        };
        self.serve_object(path, adapter);
        let mut props = HashMap::from([
            ("Address".to_owned(), ov("22:33:44:55:66:77".to_owned())),
            ("Powered".to_owned(), ov(powered)),
            ("Discovering".to_owned(), ov(false)),
        ]);
        if let Some(ps) = power_state {
            props.insert("PowerState".to_owned(), ov(ps.to_owned()));
        }
        asha_core::poison::recover(self.state.lock())
            .objects
            .entry(path.to_owned())
            .or_default()
            .insert("org.bluez.Adapter1".to_owned(), props);
        adapter_state
    }

    /// Current in-flight Device1.Connect calls for `mac`.
    pub fn concurrent_connects(&self, mac: &str) -> usize {
        let Some(path) = self.device_path_of(mac) else {
            return 0;
        };
        asha_core::poison::recover(self.state.lock())
            .connect_in_flight
            .get(&path)
            .copied()
            .unwrap_or(0)
    }

    /// High-water mark of concurrent Device1.Connect calls for `mac`.
    pub fn max_concurrent_connects(&self, mac: &str) -> usize {
        let Some(path) = self.device_path_of(mac) else {
            return 0;
        };
        asha_core::poison::recover(self.state.lock())
            .connect_max_in_flight
            .get(&path)
            .copied()
            .unwrap_or(0)
    }

    pub fn calls(&self) -> Vec<(String, String)> {
        asha_core::poison::recover(self.state.lock()).calls.clone()
    }
}

impl MockBus {
    /// Serve the adapter + agent + gatt manager interfaces at their
    /// BlueZ paths and return the shared adapter state handle.
    pub fn add_manager_interfaces(&self) -> Arc<Mutex<AdapterState>> {
        self.add_manager_interfaces_impl(true)
    }

    /// The stock-bluetoothd mode: NO `AdvertisementMonitorManager1` on
    /// the adapter (the API is experimental; a bluetoothd without
    /// `--experimental` answers UnknownMethod). The manager under test
    /// must start cleanly without the monitor.
    pub fn add_manager_interfaces_without_adv_monitor(&self) -> Arc<Mutex<AdapterState>> {
        self.add_manager_interfaces_impl(false)
    }

    fn add_manager_interfaces_impl(&self, adv_monitor_manager: bool) -> Arc<Mutex<AdapterState>> {
        let adapter_state = Arc::new(Mutex::new(AdapterState::default()));
        let adapter = MockAdapter {
            state: Arc::clone(&self.state),
            adapter: Arc::clone(&adapter_state),
            path: "/org/bluez/hci0".to_owned(),
            advertisements: Arc::clone(&self.advertisements_shared),
        };
        // The served interfaces share the harness-owned Arcs so the
        // accessors below always see live registrations.
        let agent_manager = MockAgentManager {
            state: Arc::clone(&self.state),
            registered: Arc::clone(&self.agent_registrations),
        };
        let gatt_manager = MockGattManager {
            state: Arc::clone(&self.state),
            registrations: Arc::clone(&self.gatt_registrations),
        };
        let server = self.server.object_server();
        runtime().block_on(async {
            let _ = server
                .at(
                    zbus::zvariant::ObjectPath::try_from("/org/bluez/hci0").unwrap(),
                    adapter,
                )
                .await;
            let _ = server
                .at(
                    zbus::zvariant::ObjectPath::try_from("/org/bluez").unwrap(),
                    agent_manager,
                )
                .await;
            let _ = server
                .at(
                    zbus::zvariant::ObjectPath::try_from("/org/bluez/hci0").unwrap(),
                    gatt_manager,
                )
                .await;
        });
        if adv_monitor_manager {
            let adv_monitor_manager = MockAdvMonitorManager {
                state: Arc::clone(&self.state),
                registered: Arc::clone(&self.adv_monitor_registrations),
            };
            {
                let server = self.server.object_server();
                runtime().block_on(async {
                    let _ = server
                        .at(
                            zbus::zvariant::ObjectPath::try_from("/org/bluez/hci0").unwrap(),
                            adv_monitor_manager,
                        )
                        .await;
                });
            }
        }
        // The manager interfaces are also visible in managed objects.
        self.state
            .lock()
            .unwrap()
            .objects
            .entry("/org/bluez/hci0".to_owned())
            .or_default()
            .insert(
                "org.bluez.Adapter1".to_owned(),
                HashMap::from([
                    ("Address".to_owned(), ov("11:22:33:44:55:66")),
                    ("Powered".to_owned(), ov(true)),
                    ("PowerState".to_owned(), ov("on".to_owned())),
                    ("Discovering".to_owned(), ov(false)),
                ]),
            );
        adapter_state
    }

    pub fn agent_registrations(&self) -> Vec<(String, String, String)> {
        asha_core::poison::recover(self.agent_registrations.lock()).clone()
    }

    /// Clear the recorded agent registrations (the daemon-side state
    /// after a BlueZ restart).
    pub fn clear_agent_registrations(&self) {
        asha_core::poison::recover(self.agent_registrations.lock()).clear();
    }

    pub fn gatt_registrations(&self) -> Vec<GattRegistration> {
        asha_core::poison::recover(self.gatt_registrations.lock()).clone()
    }

    pub fn advertisements(&self) -> Vec<String> {
        asha_core::poison::recover(self.advertisements_shared.lock()).clone()
    }

    pub fn adv_monitor_registrations(&self) -> Vec<(String, String)> {
        asha_core::poison::recover(self.adv_monitor_registrations.lock()).clone()
    }

    /// Remove the adapter object from the bus (adapter unplug).
    pub fn remove_adapter(&self) {
        self.remove_adapter_at("/org/bluez/hci0");
    }

    /// Remove an arbitrary Adapter1 object.
    pub fn remove_adapter_at(&self, path: &str) {
        asha_core::poison::recover(self.state.lock())
            .objects
            .remove(path);
        self.emit_interfaces_removed(path, &["org.bluez.Adapter1"]);
    }

    /// Emit an Adapter1 PropertiesChanged signal WITHOUT mutating the
    /// mock's served state. Models a stale/queued/invalidated signal or
    /// a notification racing ahead of an authoritative GetAll.
    pub fn emit_adapter_properties_changed(
        &self,
        path: &str,
        powered: Option<bool>,
        power_state: Option<&str>,
        invalidate_powered: bool,
        invalidate_power_state: bool,
    ) {
        let mut changed: HashMap<String, Value<'_>> = HashMap::new();
        if let Some(p) = powered {
            changed.insert("Powered".to_owned(), Value::Bool(p));
        }
        if let Some(ps) = power_state {
            changed.insert("PowerState".to_owned(), Value::Str(ps.into()));
        }
        let mut invalidated = Vec::new();
        if invalidate_powered {
            invalidated.push("Powered".to_owned());
        }
        if invalidate_power_state {
            invalidated.push("PowerState".to_owned());
        }
        let msg =
            zbus::Message::signal(path, "org.freedesktop.DBus.Properties", "PropertiesChanged")
                .expect("signal builder")
                .build(&("org.bluez.Adapter1".to_owned(), changed, invalidated))
                .expect("signal message");
        runtime().block_on(self.server.send(&msg)).expect("emit");
    }

    /// The adapter object reappears.
    pub fn restore_adapter(&self) {
        let mut props = HashMap::new();
        props.insert("Address".to_owned(), ov("11:22:33:44:55:66"));
        props.insert("Powered".to_owned(), ov(true));
        props.insert("Discovering".to_owned(), ov(false));
        let mut ifaces = HashMap::new();
        ifaces.insert("org.bluez.Adapter1".to_owned(), props);
        self.state
            .lock()
            .unwrap()
            .objects
            .insert("/org/bluez/hci0".to_owned(), ifaces);
        self.emit_interfaces_added("/org/bluez/hci0", "org.bluez.Adapter1");
    }

    /// Emit ObjectManager.InterfacesAdded for a path (the object must
    /// already be in the state). Emitted from THIS bus's ObjectManager
    /// path — the bus root for [`MockBus::start_root_om`], matching
    /// what stock bluetoothd does.
    pub fn emit_interfaces_added(&self, path: &str, iface: &str) {
        let ifaces = self
            .state
            .lock()
            .unwrap()
            .objects
            .get(path)
            .cloned()
            .unwrap_or_default();
        let _ = iface;
        let msg = zbus::Message::signal(
            self.om_path.as_str(),
            "org.freedesktop.DBus.ObjectManager",
            "InterfacesAdded",
        )
        .expect("signal builder")
        .build(&(
            zbus::zvariant::ObjectPath::try_from(path).expect("path"),
            ifaces,
        ))
        .expect("signal message");
        runtime()
            .block_on(self.server.send(&msg))
            .expect("send signal");
    }
}

impl Drop for MockBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Convenience: unique temp socket path per test (parallel tests).
pub fn unique_path(tag: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir()
        .join(format!(
            "asha-bt-test-{tag}-{}-{serial}.sock",
            std::process::id()
        ))
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod poison_policy_tests;
