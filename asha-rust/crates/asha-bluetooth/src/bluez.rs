// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! BlueZ constants and the managed-objects model
//! (`a(oa{sa{sv}})` parsed by walking a dynamic `zvariant::Value`, so
//! The parse cannot depend on exact proxy typing).

use std::collections::HashMap;

use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

pub const BLUEZ_NAME: &str = "org.bluez";
pub const OM_PATH: &str = "/org/bluez";
/// Where stock bluetoothd actually serves
/// `org.freedesktop.DBus.ObjectManager`: the bus ROOT object ("/"),
/// Covering the whole /org/bluez subtree — the layout the Python
/// Manager's `busctl --system call org.bluez /... GetManagedObjects`
/// Has always queried. Some environments (and this crate's own mock)
/// Serve it at [`OM_PATH`] instead, so the resolver probes both.
pub const OM_PATH_ROOT: &str = "/";
/// The ObjectManager probe order: the stock-BlueZ root layout first,
/// Then the /org/bluez spelling.
pub const OM_PATH_CANDIDATES: [&str; 2] = [OM_PATH_ROOT, OM_PATH];
pub const IFACE_OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
pub const IFACE_PROPERTIES: &str = "org.freedesktop.DBus.Properties";
pub const IFACE_DEVICE: &str = "org.bluez.Device1";
pub const IFACE_ADAPTER: &str = "org.bluez.Adapter1";
/// Org.bluez.AdvertisementMonitorManager1 (adapter).
pub const IFACE_ADV_MONITOR_MANAGER: &str = "org.bluez.AdvertisementMonitorManager1";
pub const IFACE_GATT_SERVICE: &str = "org.bluez.GattService1";
pub const IFACE_GATT_CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";
pub const IFACE_GATT_MANAGER: &str = "org.bluez.GattManager1";
pub const IFACE_AGENT_MANAGER: &str = "org.bluez.AgentManager1";

/// The five characteristics an ASHA device must expose
/// (`Side::CreateIfValid`): the device is only treated as ASHA when all
/// Five exist (UUIDs shared with `asha_sink::side::uuids` — the single
/// Source).
pub const ASHA_REQUIRED_UUIDS: [&str; 5] = [
    asha_sink::side::uuids::ASHA_READ_ONLY_PROPERTIES,
    asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT,
    asha_sink::side::uuids::ASHA_AUDIO_STATUS,
    asha_sink::side::uuids::ASHA_VOLUME,
    asha_sink::side::uuids::ASHA_LE_PSM_OUT,
];

/// The BlueCaster external-volume characteristic (the microphone-volume
/// control): OPTIONAL — a device that carries it reports microphone
/// support (the GUI's mic-row signal), one without it hides the row.
pub const ASHA_EXTERNAL_VOLUME_UUID: &str = asha_sink::side::uuids::EXTERNAL_VOLUME;

/// One managed object's interfaces (interface name → property → value).
#[derive(Debug, Clone, Default)]
pub struct ManagedObject {
    pub interfaces: HashMap<String, HashMap<String, PropValue>>,
}

/// A parsed property value: only the shapes the subsystem needs.
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue {
    Str(String),
    Bool(bool),
    Int(i64),
    Uint(u32),
    Double(f64),
    Bytes(Vec<u8>),
    StrList(Vec<String>),
    /// A `a{sv}` dictionary (BlueZ's `ServiceData` /
    /// `ManufacturerData` shape: a string key → a variant). Values
    /// keep the nested variant's own shape through the same
    /// [`PropValue`] grammar; a value this grammar cannot hold parses
    /// as [`PropValue::Other`].
    Dict(Vec<(String, PropValue)>),
    Other,
}

impl PropValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Self::Uint(v) => Some(*v),
            Self::Int(v) => u32::try_from(*v).ok(),
            _ => None,
        }
    }

    /// A u8-shaped value (the Battery1 `Percentage`).
    pub fn as_u8(&self) -> Option<u8> {
        match self {
            Self::Uint(v) => u8::try_from(*v).ok(),
            Self::Int(v) => u8::try_from(*v).ok(),
            _ => None,
        }
    }
}

/// The whole `GetManagedObjects` reply: object path → interfaces.
#[derive(Debug, Clone, Default)]
pub struct ManagedObjects(pub HashMap<String, ManagedObject>);

impl ManagedObjects {
    /// From the typed `GetManagedObjects` reply
    /// (`a(oa{sa{sv}})`).
    pub fn from_typed(
        objects: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>,
    ) -> Self {
        let mut out = HashMap::new();
        for (path, ifaces) in objects {
            let mut obj = ManagedObject::default();
            for (iface, props) in ifaces {
                let mut prop_map = HashMap::new();
                for (k, val) in props {
                    prop_map.insert(k, parse_owned_value(&val));
                }
                obj.interfaces.insert(iface, prop_map);
            }
            out.insert(path.to_string(), obj);
        }
        Self(out)
    }

    /// THE single `Device1.Address` → object-path matcher
    /// (`_match_device_path`): the address is the identity, the path is
    /// Whatever BlueZ reports; compared case-insensitively; never
    /// Panics. `device_iface` is the CONFIGURED interface name
    /// (`DBUS.DEVICE_IFACE`), exactly as the Python signature carries
    /// It.
    pub fn match_device_path(&self, mac: &str, device_iface: &str) -> Option<String> {
        let target = mac.trim().to_ascii_uppercase();
        if target.is_empty() {
            return None;
        }
        for (path, obj) in &self.0 {
            let Some(dev) = obj.interfaces.get(device_iface) else {
                continue;
            };
            let Some(addr) = dev.get("Address").and_then(|v| v.as_str()) else {
                continue;
            };
            if addr.trim().to_ascii_uppercase() == target {
                return Some(path.clone());
            }
        }
        None
    }

    /// All objects exposing an interface, with their paths.
    pub fn objects_with(&self, iface: &str) -> Vec<(String, &HashMap<String, PropValue>)> {
        self.0
            .iter()
            .filter_map(|(path, obj)| obj.interfaces.get(iface).map(|props| (path.clone(), props)))
            .collect()
    }

    /// All GATT characteristics of `device_path`'s service tree whose
    /// Service property points at a service of the device: BlueZ
    /// Nests service paths under the device path, and characteristic
    /// Paths under the service path, so prefix-matching mirrors the
    /// Tree walk. `char_iface` is the CONFIGURED characteristic
    /// Interface name (`DBUS.GATT_CHAR_IFACE`).
    /// The standard Battery1 percentage exposed on the device object
    /// (`org.bluez.Battery1` / `Percentage`), when present: BLE
    /// hearing aids publish their battery through it. None = the
    /// device does not expose the interface (an explicit unavailable,
    /// never a fabricated value).
    pub fn battery_of(&self, device_path: &str) -> Option<u8> {
        // A percentage outside 0..100 is refused (not clamped): the
        // display never shows a value the device did not really
        // report.
        self.0
            .get(device_path)?
            .interfaces
            .get("org.bluez.Battery1")?
            .get("Percentage")?
            .as_u8()
            .filter(|p| *p <= 100)
    }

    pub fn characteristics_of(
        &self,
        device_path: &str,
        char_iface: &str,
    ) -> Vec<CharacteristicInfo> {
        let mut out = Vec::new();
        for (path, obj) in &self.0 {
            let Some(props) = obj.interfaces.get(char_iface) else {
                continue;
            };
            // A characteristic belongs to the device when its Service
            // (or its own path) is rooted at the device path.
            let service = props.get("Service").and_then(|v| v.as_str());
            let rooted = path.starts_with(device_path)
                || service.is_some_and(|s| s.starts_with(device_path));
            if !rooted {
                continue;
            }
            let Some(uuid) = props.get("UUID").and_then(|v| v.as_str()) else {
                continue;
            };
            out.push(CharacteristicInfo {
                path: path.clone(),
                uuid: uuid.to_owned(),
                service: service.map(str::to_owned),
                flags: props
                    .get("Flags")
                    .and_then(|v| match v {
                        PropValue::StrList(l) => Some(l.clone()),
                        _ => None,
                    })
                    .unwrap_or_default(),
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }
}

/// A discovered GATT characteristic (`Characteristic.cxx`'s view).
#[derive(Debug, Clone, PartialEq)]
pub struct CharacteristicInfo {
    pub path: String,
    pub uuid: String,
    pub service: Option<String>,
    pub flags: Vec<String>,
}

/// The observed device snapshot (`Bluetooth::BluezDevice` +
/// `BluetoothMonitor`'s view).
#[derive(Debug, Clone, Default)]
pub struct BluezDevice {
    pub path: String,
    pub mac: String,
    pub name: String,
    pub alias: String,
    /// The standard Battery1 percentage (org.bluez.Battery1), when
    /// the device exposes it (None = not reported by BlueZ).
    pub battery: Option<u8>,
    pub connected: bool,
    pub services_resolved: bool,
    pub paired: bool,
    pub rssi: i16,
    pub characteristics: Vec<CharacteristicInfo>,
    /// The ASHA Service Data advertisement, when the device's
    /// advertisement carries one (R2): the side/binaural bits and the
    /// 4-byte HiSyncId prefix — recognition BEFORE any connection.
    /// This is a probable identity, never a verified one (the GATT
    /// ReadOnlyProperties read stays the verification).
    pub asha_advert: Option<crate::asha_advert::AshaAdvert>,
}

impl BluezDevice {
    pub fn from_managed(path: &str, props: &HashMap<String, PropValue>) -> Self {
        let get_str = |k: &str| {
            props
                .get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned()
        };
        let name = get_str("Name");
        let alias = get_str("Alias");
        //: register the device's free-text identities at the
        // SOURCE — the moment they are read off BlueZ, before any log
        // Line that carries them can exist (the monitor's
        // "properties resolved" line follows immediately). A no-op
        // While log redaction is off; the structural MAC/UUID scan
        // Needs no registration.
        asha_core::redaction::register(&name);
        asha_core::redaction::register(&alias);
        Self {
            path: path.to_owned(),
            mac: get_str("Address"),
            name,
            alias,
            battery: None,
            connected: props
                .get("Connected")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            services_resolved: props
                .get("ServicesResolved")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            paired: props
                .get("Paired")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            rssi: props
                .get("RSSI")
                .and_then(|v| match v {
                    PropValue::Int(i) => i16::try_from(*i).ok(),
                    _ => None,
                })
                .unwrap_or(0),
            characteristics: Vec::new(),
            // R2: parse the ASHA Service Data when the advertisement
            // carried one (None without / not an ASHA advert).
            asha_advert: crate::asha_advert::advert_of_service_data(props),
        }
    }

    /// `Side::CreateIfValid`'s filter: all five ASHA characteristics.
    pub fn is_asha(&self) -> bool {
        ASHA_REQUIRED_UUIDS.iter().all(|required| {
            self.characteristics
                .iter()
                .any(|c| c.uuid.eq_ignore_ascii_case(required))
        })
    }
}

fn parse_owned_value(v: &OwnedValue) -> PropValue {
    // OwnedValue -> Value<'static> (TryFrom), then the shared parser.
    #[allow(clippy::unnecessary_fallible_conversions)]
    match Value::try_from(v.clone()) {
        Ok(v) => parse_value(&v),
        Err(_) => PropValue::Other,
    }
}

fn parse_value(v: &Value<'_>) -> PropValue {
    match v {
        Value::Str(s) => PropValue::Str(s.to_string()),
        Value::Bool(b) => PropValue::Bool(*b),
        Value::I16(x) => PropValue::Int(*x as i64),
        Value::I32(x) => PropValue::Int(*x as i64),
        Value::I64(x) => PropValue::Int(*x),
        Value::U16(x) => PropValue::Uint(*x as u32),
        Value::U32(x) => PropValue::Uint(*x),
        Value::U64(x) => PropValue::Int(*x as i64),
        Value::F64(x) => PropValue::Double(*x),
        Value::Array(a) => match a.element_signature().to_string().as_str() {
            "y" => PropValue::Bytes(
                a.iter()
                    .filter_map(|e| e.try_into().ok())
                    .collect::<Vec<u8>>(),
            ),
            "s" => PropValue::StrList(
                a.iter()
                    .filter_map(|e| match e {
                        Value::Str(s) => Some(s.to_string()),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => PropValue::Other,
        },
        Value::U8(b) => PropValue::Uint(*b as u32),
        // A variant wrapper (a{sv} values, e.g. ServiceData payloads):
        // parse the INNER value — the variant itself carries no data.
        Value::Value(inner) => parse_value(inner),
        // a{sv}: BlueZ's ServiceData / ManufacturerData. The dict is
        // keyed by the 16-bit UUID string ("fdf0" for the ASHA
        // service data) with the payload as a nested variant.
        // NOTE: the key must convert through TryInto<String> — a
        // Value's Display quotes strings ("fdf0" with quotes), which
        // would never match a plain UUID lookup.
        Value::Dict(d) => PropValue::Dict(
            d.iter()
                .map(|(k, v)| {
                    let key: String = k.try_into().unwrap_or_default();
                    (key, parse_value(v))
                })
                .collect(),
        ),
        _ => PropValue::Other,
    }
}

#[cfg(test)]
mod battery_tests {
    use super::*;

    fn battery_iface(percentage: PropValue) -> ManagedObject {
        let mut interfaces = HashMap::new();
        let mut props = HashMap::new();
        props.insert("Percentage".to_owned(), percentage);
        interfaces.insert("org.bluez.Battery1".to_owned(), props);
        ManagedObject { interfaces }
    }

    fn objects_with(path: &str, obj: ManagedObject) -> ManagedObjects {
        let mut map = HashMap::new();
        map.insert(path.to_owned(), obj);
        ManagedObjects(map)
    }

    #[test]
    fn battery_of_reads_the_percentage_from_the_battery1_interface() {
        let objects = objects_with("/org/bluez/hci0/dev_AA", battery_iface(PropValue::Int(87)));
        assert_eq!(objects.battery_of("/org/bluez/hci0/dev_AA"), Some(87));
        // A u32-shaped value parses identically (zbus may hand either).
        let objects = objects_with("/org/bluez/hci0/dev_AA", battery_iface(PropValue::Uint(64)));
        assert_eq!(objects.battery_of("/org/bluez/hci0/dev_AA"), Some(64));
    }

    #[test]
    fn battery_of_is_none_without_the_interface_or_out_of_range() {
        // No Battery1 interface at all.
        let objects = objects_with(
            "/org/bluez/hci0/dev_AA",
            ManagedObject {
                interfaces: HashMap::new(),
            },
        );
        assert_eq!(objects.battery_of("/org/bluez/hci0/dev_AA"), None);
        // A different device path.
        let objects = objects_with("/org/bluez/hci0/dev_BB", battery_iface(PropValue::Int(87)));
        assert_eq!(objects.battery_of("/org/bluez/hci0/dev_AA"), None);
        // Out-of-range percentages are refused, not clamped.
        let objects = objects_with("/org/bluez/hci0/dev_AA", battery_iface(PropValue::Int(101)));
        assert_eq!(objects.battery_of("/org/bluez/hci0/dev_AA"), None);
    }
}
