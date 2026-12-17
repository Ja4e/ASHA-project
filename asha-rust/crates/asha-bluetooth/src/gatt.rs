// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GATT operations over the D-Bus client (`gatt_read` / `gatt_write` /
//! `gatt_write_manual` + notifications), preserving the backend's
//! Outcome contract:
//!
//! * `WriteValue` is the write-with-response path the ASHA
//!   audioControlPoint requires; a returned reply is
//!   `BACKEND_CONFIRMED`;
//! * a timeout (or any ambiguous result) is `UNCONFIRMED` — the
//!   uncertain case: never repeated automatically, never reported as a
//!   device failure;
//! * a missing-object error drops the cached device/characteristic
//!   resolution so the next operation re-resolves fresh;
//! * notification subscriptions capture a generation counter; ending a
//!   subscription bumps it, so values arriving from an old
//!   subscription never reach the callback (stale-completion
//!   protection).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use asha_core::poison::PoisonPolicy;
use asha_core::worker;
use futures_util::StreamExt;

use zbus::zvariant::{ObjectPath, OwnedFd, Value};

use crate::outcome::{report, GattOutcome};
use crate::resolver::Resolver;
use crate::settings::{trace, trace_env_mode, DbusSettings};

/// The result of one GATT write attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteResult {
    /// The backend accepted the write (a reply arrived).
    Confirmed,
    /// The remote outcome is unknown (timeout / ambiguous). The
    /// Uncertain case: never retried unless the policy opted in.
    Uncertain(String),
    /// A definitive failure per the backend's contract (the underlying
    /// Evidence was logged). Safe to retry per policy.
    Failed(String),
    /// The device/characteristic could not be resolved: nothing was
    /// Attempted.
    NotAvailable(String),
}

/// Which `WriteValue` flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpType {
    /// Write-with-response (the AudioControlPoint requirement).
    Write,
    /// Write-without-response (`type=command`; the C++ `WriteCmd`).
    Command,
}

/// How a call failed (the caller maps it to outcome semantics).
#[derive(Debug)]
pub enum CallFailure {
    Zbus(zbus::Error),
    Timeout,
}

impl From<zbus::Error> for CallFailure {
    fn from(e: zbus::Error) -> Self {
        Self::Zbus(e)
    }
}

impl std::fmt::Display for CallFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Zbus(e) => write!(f, "{e}"),
            Self::Timeout => write!(f, "timeout: the result is unknown"),
        }
    }
}

/// Extra-arguments dict for ReadValue/WriteValue (`a{sv}`).
type CallOptions = HashMap<&'static str, Value<'static>>;

fn command_options() -> CallOptions {
    HashMap::from([("type", Value::from("command"))])
}

/// The device-state wake latch (r15 / PHASE78 §3): one counter +
/// condvar shared by every GATT waiter and the monitor's device
/// watchers. Signal-driven consumers (ServicesResolved waits,
/// Connected re-checks) sleep on it instead of re-reading the
/// authoritative property at a fixed cadence: `bump()` is called
/// from the monitor's live signal loop on every Device1
/// `PropertiesChanged`, and a bounded `wait()` also serves as the
/// missed-signal safety slice. The counter (not a bare bool) makes
/// wake-ups edge-accurate: a bump that arrives BEFORE a waiter's
/// first `wait()` is still consumed instead of silently merging
/// with a later one.
pub struct DeviceWatch {
    count: std::sync::Mutex<u64>,
    cv: std::sync::Condvar,
}

impl Default for DeviceWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceWatch {
    pub fn new() -> Self {
        Self {
            count: std::sync::Mutex::new(0),
            cv: std::sync::Condvar::new(),
        }
    }

    /// Record one relevant device event and wake every waiter.
    pub fn bump(&self) {
        let mut guard = self.count.lock_recover();
        *guard += 1;
        drop(guard);
        self.cv.notify_all();
    }

    /// Sleep until `bound` elapses OR a bump arrived that this waiter
    /// has not yet consumed. Returns immediately when a pending bump
    /// exists (the "condition already satisfied before waiting" case
    /// of PHASE78 §3.3) — the caller re-reads the authoritative state
    /// after every return, signal or timeout alike.
    pub fn wait(&self, bound: std::time::Duration) {
        let mut guard = self.count.lock_recover();
        if *guard == 0 {
            let (g, _timed_out) = self
                .cv
                .wait_timeout(guard, bound)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = g;
        }
        *guard = 0;
    }
}

pub struct GattClient {
    conn: zbus::blocking::Connection,
    /// The same bus connection, for async signal streams (the blocking
    /// Iterator cannot time out or select).
    async_conn: zbus::Connection,
    resolver: Arc<Resolver>,
    settings: DbusSettings,
    /// The device-state wake latch the ServicesResolved wait sleeps
    /// on (r15). Shared with the monitor: the monitor's signal loop
    /// is the producer, this client's waiters are the consumers.
    device_watch: Arc<DeviceWatch>,
}

/// The classified cause of a failed characteristic READ
/// (`DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES` /
/// `DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES`,.1): a
/// Timeout-suffix failure is TRANSIENT (the setup retry may repeat
/// The read); an unsupported-suffix failure is TERMINAL (the device
/// Does not expose this characteristic — repeating the read can never
/// Succeed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailureClass {
    Timeout,
    Unsupported,
    Other,
}

/// The ServicesResolved outcome of a [`GattClient::ensure_connected_reported`]:
/// the fresh-resolution verdict for R8/R12 recovery verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServicesResolution {
    /// ServicesResolved flipped to true AFTER a connect this
    /// call: a fresh, trustworthy resolution.
    Fresh,
    /// The device was already connected AND resolved before this
    /// call: kept as-is (a healthy re-entry, not a new connect).
    AlreadyResolved,
    /// ServicesResolved never turned true within the wait: the
    /// GATT layer is NOT ready (the old behavior logged and
    /// continued; R12 verification treats this as NOT recovered).
    Unresolved,
    /// The property was unreadable: no evidence either way.
    Unknown,
}

impl GattClient {
    /// Classify a failed characteristic read by the configured error
    /// Suffixes (the rendered failure embeds the D-Bus error name).
    pub fn classify_read_failure(&self, failure: &CallFailure) -> ReadFailureClass {
        let rendered = format!("{failure}");
        if self
            .settings
            .gatt_read_unsupported_suffixes
            .iter()
            .any(|m| !m.is_empty() && rendered.contains(m.as_str()))
        {
            return ReadFailureClass::Unsupported;
        }
        if self
            .settings
            .gatt_read_timeout_suffixes
            .iter()
            .any(|m| !m.is_empty() && rendered.contains(m.as_str()))
        {
            return ReadFailureClass::Timeout;
        }
        ReadFailureClass::Other
    }
    pub fn new(
        conn: zbus::blocking::Connection,
        async_conn: zbus::Connection,
        resolver: Arc<Resolver>,
        settings: DbusSettings,
    ) -> Arc<Self> {
        Self::with_device_watch(
            conn,
            async_conn,
            resolver,
            settings,
            Arc::new(DeviceWatch::new()),
        )
    }

    /// [`Self::new`] with an EXISTING device-state latch (the
    /// manager/monitor share ONE watch with the GATT client so the
    /// monitor's signal loop wakes GATT waiters at the source).
    pub fn with_device_watch(
        conn: zbus::blocking::Connection,
        async_conn: zbus::Connection,
        resolver: Arc<Resolver>,
        settings: DbusSettings,
        device_watch: Arc<DeviceWatch>,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            async_conn,
            resolver,
            settings,
            device_watch,
        })
    }

    /// The shared device-state latch (the monitor's signal loop is
    /// the producer: it calls [`DeviceWatch::bump`] on every
    /// relevant Device1 `PropertiesChanged`).
    pub fn device_watch(&self) -> &Arc<DeviceWatch> {
        &self.device_watch
    }

    /// Run `f` with the GATT timeout. On timeout the underlying call
    /// Is abandoned — it cannot be recalled, exactly like the Python
    /// Backend's unrecallable async request — and the caller reports
    /// `Uncertain`. Shared with the monitor (Connect/property calls)
    /// And the pair gate.
    pub(crate) fn with_timeout<T: Send + 'static>(
        timeout_s: f64,
        f: impl (FnOnce() -> zbus::Result<T>) + Send + 'static,
    ) -> Result<T, CallFailure> {
        let (tx, rx) = std::sync::mpsc::channel();
        // Named + failure-logged (Task 6): a timeout-helper spawn
        // failing silently would turn every call into a Timeout.
        let _helper = worker::spawn_worker_or_log(
            "asha-gatt-call",
            "run a GATT call to completion so the caller can time it out",
            move || {
                // A send error means the caller timed out: the result is
                // Dropped, mirroring the abandoned pending call.
                let _ = tx.send(f());
            },
        );
        match rx.recv_timeout(Duration::from_secs_f64(timeout_s.max(0.001))) {
            Ok(result) => result.map_err(CallFailure::Zbus),
            Err(_) => Err(CallFailure::Timeout),
        }
    }

    /// Read a characteristic (`gatt_read`).
    pub fn read_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        timeout_s: Option<f64>,
    ) -> Result<Vec<u8>, CallFailure> {
        let Some(path) = self.resolver.resolve_characteristic_path(mac, uuid) else {
            return Err(CallFailure::Zbus(zbus::Error::FDO(Box::new(
                zbus::fdo::Error::UnknownObject(format!("no characteristic {uuid} for {mac}")),
            ))));
        };
        let timeout = timeout_s.unwrap_or(self.settings.gatt_timeout_s);
        let conn = self.conn.clone();
        let service_name = self.settings.service_name.clone();
        let char_iface = self.settings.gatt_char_iface.clone();
        Self::with_timeout(timeout, move || {
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                service_name,
                ObjectPath::try_from(path.as_str())?,
                char_iface,
            )?;
            let options: CallOptions = HashMap::new();
            let reply = proxy.call_method("ReadValue", &(options))?;
            let body = reply.body();
            let value: Vec<u8> = body.deserialize()?;
            Ok(value)
        })
    }

    /// The device's bluez `AddressType` ("public" or "random"): the
    /// L2CAP connect must use the matching BDADDR_LE_* constant. The
    /// C++ sink hardcodes BDADDR_LE_PUBLIC, which cannot reach an RPA
    /// (random-address) device — and this aid's identity churn
    /// (three MACs in one evening) looks exactly like RPA behavior.
    /// None on any failure: the caller falls back to the C++ default.
    pub fn device_address_type(&self, mac: &str) -> Option<String> {
        let path = self.resolver.resolve_device_path(mac)?;
        let conn = self.conn.clone();
        let service_name = self.settings.service_name.clone();
        let properties_iface = self.settings.properties_iface.clone();
        let device_iface = self.settings.device_iface.clone();
        Self::with_timeout(self.settings.gatt_timeout_s, move || {
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                service_name,
                ObjectPath::try_from(path.as_str())?,
                properties_iface,
            )?;
            // Org.freedesktop.DBus.Properties.Get — the monitor's Set
            // Pattern, read side.
            let reply = proxy.call_method("Get", &(device_iface, "AddressType"))?;
            let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
            let text = String::try_from(value)?;
            Ok(text)
        })
        .ok()
    }

    /// Read a Device1 boolean property (Connected, ServicesResolved).
    /// None on any failure: the caller treats the state as unknown.
    pub fn device_bool_property(&self, mac: &str, prop: &str) -> Option<bool> {
        let path = self.resolver.resolve_device_path(mac)?;
        let conn = self.conn.clone();
        let prop = prop.to_owned();
        let service_name = self.settings.service_name.clone();
        let properties_iface = self.settings.properties_iface.clone();
        let device_iface = self.settings.device_iface.clone();
        Self::with_timeout(self.settings.gatt_timeout_s, move || {
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                service_name,
                ObjectPath::try_from(path.as_str())?,
                properties_iface,
            )?;
            let reply = proxy.call_method("Get", &(device_iface, prop.as_str()))?;
            let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
            Ok(bool::try_from(value)?)
        })
        .ok()
    }

    /// The authoritative Connected probe (`APP.DBUS_PROBE_TIMEOUT`,
    /// 1.0 s — the Python's own probe budget, shorter than the GATT
    /// Timeout the generic property read uses).
    pub fn device_connected_probe(&self, mac: &str) -> Option<bool> {
        let path = self.resolver.resolve_device_path(mac)?;
        let conn = self.conn.clone();
        let service_name = self.settings.service_name.clone();
        let properties_iface = self.settings.properties_iface.clone();
        let device_iface = self.settings.device_iface.clone();
        Self::with_timeout(self.settings.probe_timeout_s, move || {
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                service_name,
                ObjectPath::try_from(path.as_str())?,
                properties_iface,
            )?;
            let reply = proxy.call_method("Get", &(device_iface, "Connected"))?;
            let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
            Ok(bool::try_from(value)?)
        })
        .ok()
    }

    /// `Connect` on the Device1 object — the monitor's dispatch
    /// Pattern (the GATT timeout governs the blocking wait).
    pub fn device_connect(&self, mac: &str) -> Result<(), CallFailure> {
        let path = self.resolver.resolve_device_path(mac).ok_or_else(|| {
            CallFailure::Zbus(zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownObject(
                format!("no Device1 object for {mac}"),
            ))))
        })?;
        let conn = self.conn.clone();
        let service_name = self.settings.service_name.clone();
        let device_iface = self.settings.device_iface.clone();
        Self::with_timeout(self.settings.gatt_timeout_s, move || {
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                service_name,
                ObjectPath::try_from(path.as_str())?,
                device_iface,
            )?;
            proxy.call_method("Connect", &())?;
            Ok(())
        })
    }

    /// Ensure the device's bluez link is up: `Connect` ONLY —
    /// This port NEVER disconnects an existing link during setup
    /// (the user's directive after the link-cycle drops: "NEVER DO
    /// … disconnect during setup"). The manager normally connects the
    /// Device before the side setup runs; this is the cheap safety
    /// For the window where it has not. The connect ladder (3
    /// Attempts, 1 s apart) and the ServicesResolved wait mirror the
    /// Old cycle's re-establish half exactly.
    pub fn ensure_connected(&self, mac: &str) -> Result<(), String> {
        self.ensure_connected_reported(mac).map(|_| ())
    }

    /// [`Self::ensure_connected`] with the R8/R12 verdict: whether
    /// the ServicesResolved that (may) have been observed is FRESH
    /// (arrived after this call's Connect), stale-but-healthy
    /// (already connected+resolved on entry), or missing.
    pub fn ensure_connected_reported(&self, mac: &str) -> Result<ServicesResolution, String> {
        let connected_on_entry = self.device_connected_probe(mac) == Some(true);
        let resolved_on_entry =
            connected_on_entry && self.device_bool_property(mac, "ServicesResolved") == Some(true);
        if !connected_on_entry {
            let mut last_err = String::new();
            // The Connect result is authoritative (the property flip
            // Is asynchronous on the real bus).
            let mut connected = false;
            for attempt in 1..=3 {
                tracing::info!("side {mac}: Connect() (attempt {attempt}/3)");
                match self.device_connect(mac) {
                    Ok(()) => {
                        connected = true;
                        break;
                    }
                    Err(e) => {
                        tracing::warn!("side {mac}: Connect attempt {attempt} failed: {e}");
                        last_err = e.to_string();
                        if attempt < 3 {
                            std::thread::sleep(std::time::Duration::from_millis(1000));
                        }
                    }
                }
            }
            if !connected {
                return Err(format!("bluez Connect failed: {last_err}"));
            }
        }
        // A device that entered connected AND resolved needs no new
        // resolution — but a device we just CONNECTED must flip
        // ServicesResolved to true NOW: a value that was already
        // true from the previous connection is not evidence of a
        // fresh GATT session (the monitor invalidates cached handles
        // on exactly that transition for the same reason).
        if resolved_on_entry {
            self.resolver.forget_device_path(mac);
            return Ok(ServicesResolution::AlreadyResolved);
        }
        // r17: the deadline is `BTP.SERVICES_RESOLVED_TIMEOUT` (the
        // registered 15.0 default keeps the r16 bound); `0` is the
        // UNBOUNDED sentinel — no deadline at all, and with
        // `BTP.SERVICES_RESOLVED_POLL_INTERVAL > 0` still a bounded
        // safety slice. Shutdown ends the enclosing call at once.
        let timeout_s = self.settings.services_resolved_timeout_s;
        let unbounded = timeout_s <= 0.0;
        let deadline = if unbounded {
            None
        } else {
            Some(
                std::time::Instant::now()
                    + std::time::Duration::from_secs_f64(timeout_s.max(0.001)),
            )
        };
        loop {
            match self.device_bool_property(mac, "ServicesResolved") {
                Some(true) => {
                    self.resolver.forget_device_path(mac);
                    return Ok(ServicesResolution::Fresh);
                }
                Some(false) => {}
                None => {
                    tracing::warn!("side {mac}: ServicesResolved unreadable; continuing");
                    self.resolver.forget_device_path(mac);
                    return Ok(ServicesResolution::Unknown);
                }
            }
            if let Some(d) = deadline {
                if std::time::Instant::now() >= d {
                    tracing::warn!(
                        "side {mac}: ServicesResolved never turned true within {timeout_s:.0} s;                      the GATT layer is not ready"
                    );
                    self.resolver.forget_device_path(mac);
                    return Ok(ServicesResolution::Unresolved);
                }
            }
            // r15 / PHASE78 §3: the wait is EVENT-driven. The monitor's
            // live signal loop bumps the shared device watch on every
            // Device1 PropertiesChanged — one wake-up per relevant
            // signal instead of a property re-read every tick. The
            // poll interval remains only as the missed-signal safety
            // slice (bounded by the deadline), so the configured
            // cadence BTP.SERVICES_RESOLVED_POLL_INTERVAL (0.2) now
            // bounds the WORST case instead of driving the loop.
            // BTP.SERVICES_RESOLVED_POLL_INTERVAL (0.2): the missed-signal
            // safety slice — the worst-case wake cadence when no signal
            // arrives (previously the fixed poll cadence).
            let slice =
                std::time::Duration::from_secs_f64(self.settings.services_resolved_poll_interval_s);
            let bound = match deadline {
                Some(d) => slice.min(d.saturating_duration_since(std::time::Instant::now())),
                // Unbounded: the slice alone bounds one wait (or the
                // latch with no timeout at all if the slice is 0 —
                // the resolver clamps it to 0.01, so this arm keeps
                // the missed-signal net for the sentinel mode).
                None => slice,
            };
            self.device_watch.wait(bound);
        }
    }

    /// Write a characteristic (`gatt_write` / `gatt_write_manual`).
    pub fn write_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        value: &[u8],
        op: OpType,
        timeout_s: Option<f64>,
    ) -> WriteResult {
        let started = std::time::Instant::now();
        let Some(path) = self.resolver.resolve_characteristic_path(mac, uuid) else {
            return WriteResult::NotAvailable(format!("no characteristic {uuid} for {mac}"));
        };
        let timeout = timeout_s.unwrap_or(self.settings.gatt_timeout_s);
        let data = value.to_vec();
        let use_command = matches!(op, OpType::Command);
        let conn = self.conn.clone();
        let owned_path = path.clone();
        let service_name = self.settings.service_name.clone();
        let char_iface = self.settings.gatt_char_iface.clone();
        let result = Self::with_timeout(timeout, move || {
            let proxy = zbus::blocking::Proxy::new(
                &conn,
                service_name,
                ObjectPath::try_from(owned_path.as_str())?,
                char_iface,
            )?;
            let options: CallOptions = if use_command {
                command_options()
            } else {
                HashMap::new()
            };
            proxy.call_method("WriteValue", &(data, options))?;
            Ok(())
        });
        let elapsed = started.elapsed().as_secs_f64();
        match result {
            Ok(()) => {
                trace(
                    trace_env_mode(),
                    &format!("WriteValue {uuid} on {mac} confirmed ({elapsed:.6}s)"),
                );
                report(
                    "asha-bluetooth",
                    "write",
                    mac,
                    uuid,
                    elapsed,
                    1,
                    GattOutcome::BackendConfirmed,
                    "",
                );
                WriteResult::Confirmed
            }
            Err(CallFailure::Timeout) => {
                // The uncertain case: the remote outcome is unknown.
                report(
                    "asha-bluetooth",
                    "write",
                    mac,
                    uuid,
                    elapsed,
                    1,
                    GattOutcome::Unconfirmed,
                    "timeout: the write result is unknown",
                );
                WriteResult::Uncertain("timeout: the write result is unknown".into())
            }
            Err(CallFailure::Zbus(e)) => {
                // A missing object drops the cached resolution so the
                // Next operation re-resolves fresh.
                self.resolver
                    .drop_resolved_path_if_missing(mac, &path, &e.to_string(), "");
                report(
                    "asha-bluetooth",
                    "write",
                    mac,
                    uuid,
                    elapsed,
                    1,
                    GattOutcome::Unconfirmed,
                    &e.to_string(),
                );
                WriteResult::Failed(e.to_string())
            }
        }
    }

    /// Start notifications on a characteristic (`StartNotify` + the
    /// Value property from `PropertiesChanged`). The subscription
    /// Handle stops the collection on drop; `stop` additionally
    /// Sends `StopNotify` to the device.
    pub fn start_notify(
        &self,
        mac: &str,
        uuid: &str,
        callback: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    ) -> zbus::Result<NotifySubscription> {
        let path = self
            .resolver
            .resolve_characteristic_path(mac, uuid)
            .ok_or_else(|| {
                zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownObject(format!(
                    "no characteristic {uuid} for {mac}"
                ))))
            })?;
        let proxy = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(path.clone())?,
            self.settings.gatt_char_iface.clone(),
        )?;
        // Modern bluez removed the characteristic's StartNotify
        // Method: AcquireNotify arms the notifications and returns the
        // Fast-path fd — keep it open for the subscription's life
        // (closing it cancels the notify). Older bluez still has
        // StartNotify; fall back for the old world.
        let notify_fd = match (|| -> zbus::Result<(OwnedFd, u16)> {
            let reply = proxy.call_method("AcquireNotify", &())?;
            reply.body().deserialize()
        })() {
            Ok((fd, _mtu)) => Some(fd),
            Err(_) => {
                proxy.call_method("StartNotify", &())?;
                None
            }
        };

        // Subscribe to PropertiesChanged on the characteristic object
        // (async stream: the collection thread must wake on stop, which
        // The blocking iterator cannot do).
        // Per-subscription stop signal: ending THIS subscription never
        // Ends another one's delivery.
        let stop = Arc::new(tokio::sync::Notify::new());
        let stop_wait = Arc::clone(&stop);
        let async_conn = self.async_conn.clone();
        let char_path = path.clone();
        let mac_label = mac.to_owned();
        let service_name = self.settings.service_name.clone();
        let properties_iface = self.settings.properties_iface.clone();
        let iface_filter = self.settings.gatt_char_iface.clone();
        let handle = std::thread::Builder::new()
            .name(format!("notify-{mac_label}"))
            .spawn(move || {
                // The structure: ONE receive task forwards
                // Every Value notification over a channel; the thread
                // Drives the runtime with SHORT block_on calls and
                // Invokes the callback BETWEEN them — outside any
                // Runtime context. The old single block_on loop ran
                // The callback INSIDE the ambient runtime context, so
                // The first blocking zbus call from the callback chain
                // (the hardware report: the aid's AudioStatus Start
                // Ack -> on_side_start_status -> the post-Start volume
                // Re-assert write) panicked in zbus's global
                // Multi-thread block_on with "Cannot start a runtime
                // From within a runtime" — the notify thread died
                // Exactly when streaming began and the side could
                // Never complete its Start.
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        tracing::error!(
                            "[GATT-NOTIFY] could not build the notify runtime for {char_path}: {e}"
                        );
                        return;
                    }
                };
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
                rt.handle().spawn(async move {
                    let Ok(char_object_path) = ObjectPath::try_from(char_path) else {
                        return;
                    };
                    let Ok(props_proxy) = zbus::Proxy::new(
                        &async_conn,
                        service_name,
                        char_object_path,
                        properties_iface,
                    )
                    .await
                    else {
                        return;
                    };
                    let Ok(mut stream) = props_proxy.receive_signal("PropertiesChanged").await
                    else {
                        return;
                    };
                    // Pure forwarding: no stop select here — the
                    // Thread's exit below drops the runtime and
                    // Cancels this task.
                    while let Some(msg) = stream.next().await {
                        let body = msg.body();
                        let Ok((iface, changed, invalidated)) =
                            body.deserialize::<(String, HashMap<String, Value>, Vec<String>)>()
                        else {
                            continue;
                        };
                        let _ = invalidated;
                        if iface != iface_filter {
                            continue;
                        }
                        if let Some(value) = changed.get("Value") {
                            let _ = tx.send(value_to_bytes(value));
                        }
                    }
                });
                loop {
                    // Drive the receive task until the next message
                    // Or the stop; tokio mpsc recv is cancellation
                    // Safe across these short block_on calls.
                    let item = rt.block_on(async {
                        tokio::select! {
                            _ = stop_wait.notified() => None,
                            maybe = rx.recv() => maybe,
                        }
                    });
                    // OUTSIDE the runtime context: a blocking zbus
                    // Call in the callback chain is legal here.
                    match item {
                        Some(bytes) => callback(bytes),
                        None => break,
                    }
                }
            })?;
        Ok(NotifySubscription {
            path,
            stop,
            conn: self.conn.clone(),
            service_name: self.settings.service_name.clone(),
            char_iface: self.settings.gatt_char_iface.clone(),
            thread: Some(handle),
            fd: notify_fd,
        })
    }

    /// `StopNotify` (device side), leaving the stream alone.
    pub fn stop_notify(&self, mac: &str, uuid: &str) -> zbus::Result<()> {
        let path = self
            .resolver
            .resolve_characteristic_path(mac, uuid)
            .ok_or_else(|| {
                zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownObject(format!(
                    "no characteristic {uuid} for {mac}"
                ))))
            })?;
        zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(path)?,
            self.settings.gatt_char_iface.clone(),
        )?
        .call_method("StopNotify", &())?;
        Ok(())
    }
}

fn value_to_bytes(v: &Value<'_>) -> Vec<u8> {
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|e| e.try_into().ok())
            .collect::<Vec<u8>>(),
        Value::U8(b) => vec![*b],
        _ => Vec::new(),
    }
}

/// A live notification subscription. Dropping it stops the collection
/// Thread; `stop` bumps the generation and additionally sends
/// `StopNotify` to the device.
pub struct NotifySubscription {
    pub path: String,
    stop: Arc<tokio::sync::Notify>,
    conn: zbus::blocking::Connection,
    /// The configured service/characteristic names (DBUS.SERVICE_NAME
    /// / DBUS.GATT_CHAR_IFACE) for the old-world StopNotify fallback.
    service_name: String,
    char_iface: String,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The AcquireNotify fast-path fd (modern bluez). None on the
    /// Old-world StartNotify fallback. Held open: dropping it stops
    /// The notify, so it lives exactly as long as the subscription.
    fd: Option<OwnedFd>,
}

impl NotifySubscription {
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        // End the stream's delivery first...
        self.stop.notify_waiters();
        self.stop.notify_one();
        //...then tell the device to stop notifying. Modern bluez
        // (AcquireNotify) stops when the fd closes — the drop below;
        // The old-world fallback needs the explicit StopNotify.
        if self.fd.is_none() {
            if let Ok(path) = ObjectPath::try_from(self.path.as_str()) {
                if let Ok(proxy) = zbus::blocking::Proxy::new(
                    &self.conn,
                    self.service_name.clone(),
                    path,
                    self.char_iface.clone(),
                ) {
                    let _ = proxy.call_method("StopNotify", &());
                }
            }
        }
        self.fd = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for NotifySubscription {
    fn drop(&mut self) {
        self.stop_inner();
    }
}
