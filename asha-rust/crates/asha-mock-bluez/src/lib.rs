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
}

#[derive(Clone, Debug, PartialEq)]
pub enum MethodBehavior {
    Ok,
    Hang,
    Error(String),
}

pub type SharedState = Arc<Mutex<BusState>>;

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
// org.bluez.Device1
// ---------------------------------------------------------------------

pub struct MockDevice {
    state: SharedState,
    path: String,
}

#[interface(name = "org.bluez.Device1")]
impl MockDevice {
    fn connect(&self) -> zbus::fdo::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.calls.push((self.path.clone(), "Connect".into()));
        if state.vanish_on_connect.remove(&self.path) {
            // The real BlueZ race: the object existed at pair-gate time
            // but is gone when the connect executes.
            let prefix = format!("{}/", self.path);
            state
                .objects
                .retain(|k, _| k != &self.path && !k.starts_with(&prefix));
            // BlueZ reports this as a Failed error carrying the
            // br-connection-device-not-available marker text (the
            // Python connector's BTP.DEVICE_NOT_AVAILABLE_MARKER).
            return Err(zbus::fdo::Error::Failed(
                "br-connection-device-not-available: the device is not available".to_owned(),
            ));
        }
        Ok(())
    }

    fn disconnect(&self) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "Disconnect".into()));
    }

    fn remove(&self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "Remove".into()));
        let prefix = format!("{}/", self.path);
        self.state
            .lock()
            .unwrap()
            .objects
            .retain(|k, _| k != &self.path && !k.starts_with(&prefix));
        Ok(())
    }

    async fn pair(&self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "Pair".into()));
        let behavior = self
            .state
            .lock()
            .unwrap()
            .pair_behavior
            .get(&self.path)
            .cloned()
            .unwrap_or(MethodBehavior::Ok);
        match behavior {
            MethodBehavior::Ok => Ok(()),
            MethodBehavior::Error(msg) => Err(zbus::fdo::Error::Failed(msg)),
            // A hang parks the TASK, never the runtime worker thread
            // (a thread-blocked interface method starves the whole
            // bus harness).
            MethodBehavior::Hang => {
                std::future::pending::<()>().await;
                Ok(())
            }
        }
    }

    #[zbus(property)]
    fn address(&self) -> String {
        self.string_prop("Address")
    }

    #[zbus(property)]
    fn name(&self) -> String {
        self.string_prop("Name")
    }

    #[zbus(property)]
    fn alias(&self) -> String {
        self.string_prop("Alias")
    }

    #[zbus(property)]
    fn connected(&self) -> bool {
        self.bool_prop("Connected")
    }

    #[zbus(property)]
    fn services_resolved(&self) -> bool {
        self.bool_prop("ServicesResolved")
    }

    #[zbus(property)]
    fn paired(&self) -> bool {
        self.bool_prop("Paired")
    }

    #[zbus(property)]
    fn rssi(&self) -> i16 {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.Device1"))
            .and_then(|props| props.get("RSSI"))
            .and_then(|v| v.downcast_ref::<i16>().ok())
            .unwrap_or(0)
    }

    // Setters: the standard Properties.Set path, each emitting the
    // PropertiesChanged signal (zbus does this automatically for
    // property setters).
    #[zbus(property)]
    fn set_connected(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("Connected", val)
    }

    #[zbus(property)]
    fn set_services_resolved(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("ServicesResolved", val)
    }

    #[zbus(property)]
    fn set_trusted(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("Trusted", val)
    }

    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.bool_prop("Trusted")
    }

    #[zbus(property)]
    fn set_paired(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("Paired", val)
    }
}

impl MockDevice {
    fn set_prop(&self, key: &str, val: impl Into<OwnedValue>) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .objects
            .get_mut(&self.path)
            .and_then(|ifaces| ifaces.get_mut("org.bluez.Device1"))
            .and_then(|props| props.insert(key.to_owned(), val.into()));
        Ok(())
    }
}

impl MockDevice {
    fn string_prop(&self, key: &str) -> String {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.Device1"))
            .and_then(|props| props.get(key))
            .and_then(|v| v.downcast_ref::<String>().ok())
            .unwrap_or_default()
    }

    fn bool_prop(&self, key: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.Device1"))
            .and_then(|props| props.get(key))
            .and_then(|v| v.downcast_ref::<bool>().ok())
            .unwrap_or(false)
    }
}

// ---------------------------------------------------------------------
// org.bluez.GattCharacteristic1
// ---------------------------------------------------------------------

pub struct MockChar {
    state: SharedState,
    path: String,
}

#[interface(name = "org.bluez.GattCharacteristic1")]
impl MockChar {
    async fn read_value(
        &self,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<Vec<u8>> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "ReadValue".into()));
        let behavior = self
            .state
            .lock()
            .unwrap()
            .read_behavior
            .get(&self.path)
            .cloned()
            .unwrap_or(MethodBehavior::Ok);
        match behavior {
            MethodBehavior::Ok => Ok(self
                .state
                .lock()
                .unwrap()
                .reads
                .get(&self.path)
                .cloned()
                .unwrap_or_default()),
            MethodBehavior::Error(msg) => Err(zbus::fdo::Error::Failed(msg)),
            MethodBehavior::Hang => {
                std::future::pending::<()>().await;
                Ok(Vec::new())
            }
        }
    }

    async fn write_value(
        &self,
        value: Vec<u8>,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .writes
            .push((self.path.clone(), value));
        let behavior = self
            .state
            .lock()
            .unwrap()
            .write_behavior
            .get(&self.path)
            .cloned()
            .unwrap_or(MethodBehavior::Ok);
        match behavior {
            MethodBehavior::Ok => Ok(()),
            MethodBehavior::Error(msg) => Err(zbus::fdo::Error::Failed(msg)),
            MethodBehavior::Hang => {
                std::future::pending::<()>().await;
                Ok(())
            }
        }
    }

    fn start_notify(&self) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StartNotify".into()));
    }

    fn stop_notify(&self) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StopNotify".into()));
    }

    #[zbus(property)]
    fn uuid(&self) -> String {
        self.prop_string("UUID")
    }

    #[zbus(property)]
    fn service(&self) -> String {
        self.prop_string("Service")
    }

    #[zbus(property)]
    fn flags(&self) -> Vec<String> {
        self.prop_string_list("Flags")
    }

    #[zbus(property)]
    fn value(&self) -> Vec<u8> {
        self.state
            .lock()
            .unwrap()
            .reads
            .get(&self.path)
            .cloned()
            .unwrap_or_default()
    }

    /// Setting Value emits PropertiesChanged — the notification path a
    /// real hearing aid drives from its AudioStatus characteristic.
    #[zbus(property)]
    fn set_value(&mut self, val: Vec<u8>) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .reads
            .insert(self.path.clone(), val);
        Ok(())
    }
}

impl MockChar {
    fn prop_string(&self, key: &str) -> String {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.GattCharacteristic1"))
            .and_then(|props| props.get(key))
            .and_then(|v| v.downcast_ref::<String>().ok())
            .unwrap_or_default()
    }

    fn prop_string_list(&self, key: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.GattCharacteristic1"))
            .and_then(|props| props.get(key))
            .and_then(|v| {
                #[allow(clippy::unnecessary_fallible_conversions)]
                let val = Value::try_from(v.clone()).ok()?;
                match val {
                    Value::Array(a) => Some(
                        a.iter()
                            .filter_map(|e| match e {
                                Value::Str(s) => Some(s.to_string()),
                                _ => None,
                            })
                            .collect(),
                    ),
                    _ => None,
                }
            })
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------
// org.freedesktop.DBus.ObjectManager
// ---------------------------------------------------------------------

pub struct MockObjectManager {
    state: SharedState,
}

#[interface(name = "org.freedesktop.DBus.ObjectManager")]
impl MockObjectManager {
    fn get_managed_objects(
        &self,
    ) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> {
        let state = self.state.lock().unwrap();
        let mut out = HashMap::new();
        for (path, ifaces) in &state.objects {
            let Ok(path) = OwnedObjectPath::try_from(path.as_str()) else {
                continue;
            };
            out.insert(path, ifaces.clone());
        }
        out
    }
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
        let suffix = format!("dev_{}", mac.replace(':', "_").to_ascii_uppercase());
        let path = format!("/org/bluez/hci0/{suffix}");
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
            let mut state = self.state.lock().unwrap();
            state
                .objects
                .entry(path.clone())
                .or_default()
                .insert("org.bluez.Device1".to_owned(), props);
        }
        let device = MockDevice {
            state: Arc::clone(&self.state),
            path: path.clone(),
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
            let mut state = self.state.lock().unwrap();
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
        let state = self.state.lock().unwrap();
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
        let state = self.state.lock().unwrap();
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
            let state = self.state.lock().unwrap();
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
            let mut state = self.state.lock().unwrap();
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
            let mut state = self.state.lock().unwrap();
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
        self.state.lock().unwrap().writes.clone()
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
            self.state.lock().unwrap().reads.insert(path, data);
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
        self.state.lock().unwrap().vanish_on_connect.insert(path);
        true
    }

    pub fn calls(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().calls.clone()
    }
}

// ---------------------------------------------------------------------
// Adapter1 / AgentManager1 / GattManager1
// ---------------------------------------------------------------------

/// Adapter state the mock serves.
#[derive(Debug, Clone)]
pub struct AdapterState {
    pub powered: bool,
    pub power_state: String,
    pub discovering: bool,
    /// Fail StartDiscovery with org.bluez.Error.InProgress once the
    /// session is considered held (the in-progress recovery path).
    pub start_fails_in_progress: bool,
    /// Fail adapter property reads entirely (BlueZ gone).
    pub read_fails: bool,
}

impl Default for AdapterState {
    fn default() -> Self {
        Self {
            powered: true,
            power_state: "on".to_owned(),
            discovering: false,
            start_fails_in_progress: false,
            read_fails: false,
        }
    }
}

pub struct MockAdapter {
    state: SharedState,
    adapter: Arc<Mutex<AdapterState>>,
    path: String,
    advertisements: Arc<Mutex<Vec<String>>>,
}

#[interface(name = "org.bluez.Adapter1")]
impl MockAdapter {
    fn start_discovery(&mut self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StartDiscovery".into()));
        let mut adapter = self.adapter.lock().unwrap();
        if adapter.start_fails_in_progress && adapter.discovering {
            // BlueZ: one discovery session per client; a repeat while
            // it is held fails with InProgress.
            return Err(zbus::fdo::Error::Failed(
                "org.bluez.Error.InProgress: Operation already in progress".into(),
            ));
        }
        adapter.discovering = true;
        Ok(())
    }

    fn stop_discovery(&mut self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StopDiscovery".into()));
        self.adapter.lock().unwrap().discovering = false;
        Ok(())
    }

    fn set_discovery_filter(
        &mut self,
        filter: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), format!("SetDiscoveryFilter:{filter:?}")));
        Ok(())
    }

    fn register_advertisement(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), format!("RegisterAdvertisement:{path}")));
        self.advertisements.lock().unwrap().push(path.to_string());
        Ok(())
    }

    fn unregister_advertisement(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), format!("UnregisterAdvertisement:{path}")));
        self.advertisements
            .lock()
            .unwrap()
            .retain(|p| p != &path.to_string());
        Ok(())
    }

    /// BlueZ-style: after adapter removal the object is gone, so
    /// every property read answers UnknownObject.
    fn adapter_check(&self) -> zbus::fdo::Result<()> {
        if self.adapter.lock().unwrap().read_fails {
            return Err(zbus::fdo::Error::UnknownObject(format!(
                "no adapter at {}",
                self.path
            )));
        }
        Ok(())
    }

    #[zbus(property)]
    fn powered(&self) -> zbus::fdo::Result<bool> {
        self.adapter_check()?;
        Ok(self.adapter.lock().unwrap().powered)
    }

    #[zbus(property)]
    fn set_powered(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.adapter_check()?;
        self.adapter.lock().unwrap().powered = val;
        Ok(())
    }

    #[zbus(property)]
    fn power_state(&self) -> zbus::fdo::Result<String> {
        self.adapter_check()?;
        Ok(self.adapter.lock().unwrap().power_state.clone())
    }

    #[zbus(property)]
    fn discovering(&self) -> zbus::fdo::Result<bool> {
        self.adapter_check()?;
        Ok(self.adapter.lock().unwrap().discovering)
    }
}

pub struct MockAgentManager {
    state: SharedState,
    /// Registered agents: (path, capability, sender unique name).
    pub registered: Arc<Mutex<Vec<(String, String, String)>>>,
}

#[interface(name = "org.bluez.AgentManager1")]
impl MockAgentManager {
    async fn register_agent(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        capability: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        self.state.lock().unwrap().calls.push((
            "AgentManager1".into(),
            format!("RegisterAgent:{path}:{capability}"),
        ));
        self.registered.lock().unwrap().push((
            path.to_string(),
            capability.to_owned(),
            sender.clone(),
        ));
        // BlueZ verifies the agent object exists by calling into it
        // (the fail-closed decision path is exercised this way).
        let proxy = zbus::Proxy::new(conn, sender.clone(), path.clone(), "org.bluez.Agent1")
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            proxy.call_method("RequestAuthorization", &(path.clone(),)),
        )
        .await;
        match reply {
            Ok(Ok(reply)) => {
                // The agent accepted (a policy is installed): fine.
                let _ = reply;
            }
            Ok(Err(_)) => {}
            Err(_) => {
                // A lost callback must fail the registration visibly
                // instead of wedging the caller forever.
                return Err(zbus::fdo::Error::Failed(format!(
                    "mock: agent callback timed out for {path}"
                )));
            }
        }
        Ok(())
    }

    fn unregister_agent(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(("AgentManager1".into(), format!("UnregisterAgent:{path}")));
        self.registered
            .lock()
            .unwrap()
            .retain(|(p, _, _)| p != &path.to_string());
    }

    fn request_default_agent(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        self.state.lock().unwrap().calls.push((
            "AgentManager1".into(),
            format!("RequestDefaultAgent:{path}"),
        ));
    }
}

pub struct MockGattManager {
    state: SharedState,
    /// Registration evidence: (path, the UUIDs the application's
    /// ObjectManager reported back to us, sender).
    pub registrations: Arc<Mutex<Vec<GattRegistration>>>,
}

#[interface(name = "org.bluez.GattManager1")]
impl MockGattManager {
    async fn register_application(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        _options: HashMap<String, OwnedValue>,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        self.state
            .lock()
            .unwrap()
            .calls
            .push(("GattManager1".into(), format!("RegisterApplication:{path}")));
        // BlueZ examines the application object tree through its
        // ObjectManager before accepting the registration: do exactly
        // that, and record what it reports.
        let proxy = zbus::Proxy::new(
            conn,
            sender.clone(),
            path.clone(),
            "org.freedesktop.DBus.ObjectManager",
        )
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let reply = proxy
            .call_method("GetManagedObjects", &())
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let objects: HashMap<
            zbus::zvariant::OwnedObjectPath,
            HashMap<String, HashMap<String, OwnedValue>>,
        > = reply
            .body()
            .deserialize()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let mut uuids = Vec::new();
        for (_, ifaces) in objects {
            if let Some(props) = ifaces.get("org.bluez.GattProfile1") {
                if let Some(v) = props.get("UUIDs") {
                    if let Ok(list) = <Vec<String> as TryFrom<zbus::zvariant::Value<'_>>>::try_from(
                        zbus::zvariant::Value::from(v.clone()),
                    ) {
                        uuids = list;
                    }
                }
            }
        }
        self.registrations
            .lock()
            .unwrap()
            .push((path.to_string(), uuids, sender.clone()));
        Ok(())
    }

    fn unregister_application(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        self.state.lock().unwrap().calls.push((
            "GattManager1".into(),
            format!("UnregisterApplication:{path}"),
        ));
        self.registrations
            .lock()
            .unwrap()
            .retain(|(p, _, _)| p != &path.to_string());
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
                    ("Discovering".to_owned(), ov(false)),
                ]),
            );
        adapter_state
    }

    pub fn agent_registrations(&self) -> Vec<(String, String, String)> {
        self.agent_registrations.lock().unwrap().clone()
    }

    /// Clear the recorded agent registrations (the daemon-side state
    /// after a BlueZ restart).
    pub fn clear_agent_registrations(&self) {
        self.agent_registrations.lock().unwrap().clear();
    }

    pub fn gatt_registrations(&self) -> Vec<GattRegistration> {
        self.gatt_registrations.lock().unwrap().clone()
    }

    pub fn advertisements(&self) -> Vec<String> {
        self.advertisements_shared.lock().unwrap().clone()
    }

    pub fn adv_monitor_registrations(&self) -> Vec<(String, String)> {
        self.adv_monitor_registrations.lock().unwrap().clone()
    }

    /// Remove the adapter object from the bus (adapter unplug).
    pub fn remove_adapter(&self) {
        self.state.lock().unwrap().objects.remove("/org/bluez/hci0");
        self.emit_interfaces_removed("/org/bluez/hci0", &["org.bluez.Adapter1"]);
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

pub struct MockAdvMonitorManager {
    state: SharedState,
    /// Registered advertisement monitors: (path, the Type property the
    /// monitor object reported back to us).
    pub registered: Arc<Mutex<Vec<(String, String)>>>,
}

#[interface(name = "org.bluez.AdvertisementMonitorManager1")]
impl MockAdvMonitorManager {
    async fn register_monitor(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        _options: HashMap<String, OwnedValue>,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        self.state.lock().unwrap().calls.push((
            "AdvMonitorManager1".into(),
            format!("RegisterMonitor:{path}"),
        ));
        // BlueZ inspects the monitor object before accepting it: read
        // its Type property and record what it reported.
        let props = zbus::Proxy::new(
            conn,
            sender,
            path.clone(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let reply = props
            .call_method("Get", &("org.bluez.AdvertisementMonitor1", "Type"))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let ty: String = reply
            .body()
            .deserialize::<zbus::zvariant::Value<'_>>()
            .ok()
            .and_then(|v| v.downcast_ref::<String>().ok())
            .unwrap_or_default();
        self.registered.lock().unwrap().push((path.to_string(), ty));
        Ok(())
    }

    fn unregister_monitor(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        self.state.lock().unwrap().calls.push((
            "AdvMonitorManager1".into(),
            format!("UnregisterMonitor:{path}"),
        ));
        self.registered
            .lock()
            .unwrap()
            .retain(|(p, _)| p != &path.to_string());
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
    format!("/tmp/asha-bt-test-{tag}-{}.sock", std::process::id())
}
