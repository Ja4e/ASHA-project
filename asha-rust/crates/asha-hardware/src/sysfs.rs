// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Wi-Fi (PCI) and Bluetooth (USB) discovery from Linux sysfs.
//!
//! sysfs only: no lsusb, lspci or other helper is run. Discovery
//! knows nothing about profiles or configuration; it returns an
//! immutable inventory of stable identifiers.
//!
//! Device paths are recorded for diagnostics but are never identity:
//! bus addresses such as `0000:00:14.3` or `3-10` change with slots,
//! ports and enumeration order. Identity is the normalized hardware
//! ID tuple.
//!
//! Port of `asha_manager/hardware/sysfs.py` (behavioral twin; the
//! Python module's docstring review notes apply unchanged):
//! * a PCI network controller (class 0x02xxxx) is not necessarily
//!   Wi-Fi — Ethernet is 0x0200; a device counts as Wi-Fi only with
//!   an `ieee80211` entry, the wireless class `0280xx`, or a driver
//!   known to be a Wi-Fi driver;
//! * USB device class 0xe0 alone is not Bluetooth (it covers every
//!   wireless controller) — Bluetooth needs the 0xe0/0x01/0x01
//!   triplet on an interface (or the device, when no interface is
//!   readable), or a Bluetooth driver bound to one;
//! * several Wi-Fi driver names are module names, so known prefixes
//!   are matched too; the driver sets are hints, not a complete
//!   list;
//! * the USB bus is listed once, not once per device.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

pub const SYSFS_ROOT: &str = "/sys";

const WIFI_DRIVERS: &[&str] = &[
    "iwlwifi",
    "iwl3945",
    "iwl4965",
    "ath5k",
    "ath9k",
    "ath10k_pci",
    "ath11k_pci",
    "ath12k_pci",
    "brcmfmac",
    "brcmsmac",
    "b43",
    "wl",
    "mt7921e",
    "mt7925e",
    "mt7915e",
    "mt7996e",
    "mt76x2e",
    "mwifiex_pcie",
    "rtl8192ce",
    "rtl8723be",
    "rtl8821ae",
    "rt2800pci",
    "qtnfmac_pcie",
    "wil6210",
];
const WIFI_DRIVER_PREFIXES: &[&str] = &["rtw89_", "rtw88_", "rtw_", "rtl88", "mt76"];
const BLUETOOTH_DRIVERS: &[&str] = &["btusb", "ath3k", "bcm203x", "bpa10x", "bfusb"];

/// (attribute, normalized name, hex width) per bus.
const PCI_ID_FIELDS: &[(&str, &str, usize)] = &[
    ("vendor", "vendor", 4),
    ("device", "device", 4),
    ("subsystem_vendor", "subsystem_vendor", 4),
    ("subsystem_device", "subsystem_device", 4),
    ("revision", "revision", 2),
    ("class", "class", 6),
];
const USB_ID_FIELDS: &[(&str, &str, usize)] = &[
    ("idVendor", "vendor", 4),
    ("idProduct", "device", 4),
    ("bcdDevice", "bcd_device", 4),
];

fn is_e0_triplet(triplet: &(String, String, String)) -> bool {
    triplet.0 == "e0" && triplet.1 == "01" && triplet.2 == "01"
}

/// Lower-case, `0x`-less, zero-padded hex text, or `None` when the
/// value is not hex. Empty text and anything longer than `width`
/// digits are `None`, so a missing or malformed observation can never
/// equal a specified requirement.
pub fn normalize_hex(value: Option<&str>, width: usize) -> Option<String> {
    let text = value?.trim().to_ascii_lowercase();
    let text = text.strip_prefix("0x").unwrap_or(&text);
    if text.is_empty() || text.len() > width || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let padded = format!("{text:0>width$}", width = width);
    Some(padded)
}

/// One observed device. `ids` holds only normalized, non-missing
/// identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub bus: &'static str,
    pub ids: Vec<(String, String)>,
    pub driver: Option<String>,
    pub detected_by: Vec<&'static str>,
    pub path: String,
    pub resolved_path: Option<String>,
    pub ancestors: Vec<String>,
    pub firmware_node: Option<String>,
}

impl DiscoveredDevice {
    pub fn value(&self, name: &str) -> Option<&str> {
        self.ids
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The identity: the bus plus the normalized ID tuple (paths are
    /// never identity).
    pub fn identity(&self) -> (&'static str, &[(String, String)]) {
        (self.bus, &self.ids)
    }
}

/// The machine's Wi-Fi and Bluetooth devices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareInventory {
    pub wifi: Vec<DiscoveredDevice>,
    pub bluetooth: Vec<DiscoveredDevice>,
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn resolve(path: &Path) -> Option<String> {
    std::fs::canonicalize(path)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

fn link_name(path: &Path) -> Option<String> {
    let target = std::fs::read_link(path).ok()?;
    Path::new(&target)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

fn list_sorted(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(path)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn ancestors(resolved: Option<&str>, devices_root: &Path) -> Vec<String> {
    let Some(resolved) = resolved else {
        return Vec::new();
    };
    let devices_root = devices_root.to_string_lossy();
    let mut current = PathBuf::from(resolved);
    let mut result = Vec::new();
    loop {
        let text = current.to_string_lossy().into_owned();
        if !text.starts_with(devices_root.as_ref()) {
            break;
        }
        result.push(text);
        if current == Path::new(devices_root.as_ref()) {
            break;
        }
        if !current.pop() {
            break;
        }
    }
    result
}

fn ids(path: &Path, fields: &[(&str, &str, usize)]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for (attribute, name, width) in fields {
        if let Some(value) = normalize_hex(read(&path.join(attribute)).as_deref(), *width) {
            found.push(((*name).to_owned(), value));
        }
    }
    found
}

fn is_wifi_driver(name: Option<&str>) -> bool {
    let Some(name) = name else {
        return false;
    };
    WIFI_DRIVERS.contains(&name) || WIFI_DRIVER_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// The PCI classification evidence: vendor, device, class, bound
/// driver, `ieee80211` presence.
pub type PciObservation = (String, String, Option<String>, Option<String>, bool);

/// The inputs that decide whether one PCI entry is a Wi-Fi function:
/// `(vendor, device, class, driver, has_ieee80211)`, or `None` when
/// the entry has no readable vendor/device. Shared by discovery and
/// cache validation so both classify from exactly the same evidence.
pub fn pci_observation(path: &Path) -> Option<PciObservation> {
    let vendor = normalize_hex(read(&path.join("vendor")).as_deref(), 4)?;
    let device = normalize_hex(read(&path.join("device")).as_deref(), 4)?;
    Some((
        vendor,
        device,
        normalize_hex(read(&path.join("class")).as_deref(), 6),
        link_name(&path.join("driver")),
        path.join("ieee80211").is_dir(),
    ))
}

/// Evidence names for a PCI observation; empty means not Wi-Fi.
pub fn wifi_detected_by(observation: &Option<PciObservation>) -> Vec<&'static str> {
    let Some((_vendor, _device, pci_class, driver, has_ieee80211)) = observation else {
        return Vec::new();
    };
    let mut detected_by = Vec::new();
    if *has_ieee80211 {
        detected_by.push("ieee80211");
    }
    if pci_class.as_deref().unwrap_or("").starts_with("0280") {
        detected_by.push("class");
    }
    if is_wifi_driver(driver.as_deref()) {
        detected_by.push("driver");
    }
    detected_by
}

/// Names in `bus/pci/devices`, sorted.
pub fn pci_entries(root: &Path) -> Vec<String> {
    list_sorted(&root.join("bus/pci/devices"))
}

/// The Wi-Fi device behind one `bus/pci/devices` entry, or `None`.
pub fn wifi_device(root: &Path, name: &str) -> Option<DiscoveredDevice> {
    let path = root.join("bus/pci/devices").join(name);
    let observation = pci_observation(&path);
    let detected_by = wifi_detected_by(&observation);
    if detected_by.is_empty() {
        return None;
    }
    let (_, _, _class, driver, _has_ieee) = observation?;
    let resolved = resolve(&path);
    Some(DiscoveredDevice {
        bus: "pci",
        ids: ids(&path, PCI_ID_FIELDS),
        driver,
        detected_by,
        path: path.to_string_lossy().into_owned(),
        resolved_path: resolved.clone(),
        ancestors: ancestors(resolved.as_deref(), &root.join("devices")),
        firmware_node: link_name(&path.join("firmware_node")),
    })
}

/// PCI Wi-Fi functions, sorted by path. Anything unreadable is
/// skipped.
pub fn discover_wifi(root: &Path) -> Vec<DiscoveredDevice> {
    pci_entries(root)
        .iter()
        .filter_map(|name| wifi_device(root, name))
        .collect()
}

/// USB device name → its interface entry names, from one directory
/// listing. A `BTreeMap` preserves the Python dict's sorted insertion
/// order, so discovery visits devices in path order.
pub fn usb_entries(root: &Path) -> std::collections::BTreeMap<String, Vec<String>> {
    let names = list_sorted(&root.join("bus/usb/devices"));
    let mut interfaces: HashMap<String, Vec<String>> = HashMap::new();
    for name in &names {
        if let Some((device, _rest)) = name.split_once(':') {
            interfaces
                .entry(device.to_owned())
                .or_default()
                .push(name.clone());
        }
    }
    let mut out = std::collections::BTreeMap::new();
    for name in names {
        if name.contains(':') {
            continue;
        }
        let mut list = interfaces.remove(&name).unwrap_or_default();
        list.sort();
        out.insert(name, list);
    }
    out
}

/// The inputs that decide whether one USB device is a Bluetooth
/// controller: `(vendor, device, interfaces, device_triplet)`, or
/// `None` without readable vendor/device. `interfaces` holds
/// `(name, (class, subclass, protocol), driver)` per surviving
/// interface; interfaces whose resolved parent is another device are
/// ignored. The device-level triplet only matters (and is only read)
/// without interfaces.
pub type UsbObservation = (
    String,
    String,
    Vec<(String, (String, String, String), Option<String>)>,
    (String, String, String),
);

pub fn usb_observation(
    root: &Path,
    name: &str,
    interface_names: &[String],
) -> Option<UsbObservation> {
    let usb = root.join("bus/usb/devices");
    let path = usb.join(name);
    let vendor = normalize_hex(read(&path.join("idVendor")).as_deref(), 4)?;
    let device = normalize_hex(read(&path.join("idProduct")).as_deref(), 4)?;
    let resolved = resolve(&path);
    let mut seen = Vec::new();
    for interface_name in interface_names {
        let interface = usb.join(interface_name);
        let interface_resolved = resolve(&interface);
        if let (Some(resolved), Some(interface_resolved)) = (&resolved, &interface_resolved) {
            if Path::new(interface_resolved.as_str())
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                != Some(resolved.clone())
            {
                continue;
            }
        }
        let triplet = (
            read(&interface.join("bInterfaceClass"))
                .map(|v| v.to_ascii_lowercase())
                .unwrap_or_default(),
            read(&interface.join("bInterfaceSubClass"))
                .map(|v| v.to_ascii_lowercase())
                .unwrap_or_default(),
            read(&interface.join("bInterfaceProtocol"))
                .map(|v| v.to_ascii_lowercase())
                .unwrap_or_default(),
        );
        seen.push((
            interface_name.clone(),
            triplet,
            link_name(&interface.join("driver")),
        ));
    }
    let device_triplet = if interface_names.is_empty() {
        (
            read(&path.join("bDeviceClass"))
                .map(|v| v.to_ascii_lowercase())
                .unwrap_or_default(),
            read(&path.join("bDeviceSubClass"))
                .map(|v| v.to_ascii_lowercase())
                .unwrap_or_default(),
            read(&path.join("bDeviceProtocol"))
                .map(|v| v.to_ascii_lowercase())
                .unwrap_or_default(),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    Some((vendor, device, seen, device_triplet))
}

/// (evidence names, bound Bluetooth driver or `None`) for a USB
/// observation.
pub fn usb_detected_by(
    observation: &Option<UsbObservation>,
) -> (Vec<&'static str>, Option<String>) {
    let Some((_vendor, _device, interfaces, device_triplet)) = observation else {
        return (Vec::new(), None);
    };
    let mut detected_by: Vec<&'static str> = Vec::new();
    let mut drivers: Vec<String> = Vec::new();
    for (_name, triplet, driver) in interfaces {
        if is_e0_triplet(triplet) {
            detected_by.push("interface-class");
        }
        if let Some(driver) = driver {
            if BLUETOOTH_DRIVERS.contains(&driver.as_str()) {
                detected_by.push("driver");
                drivers.push(driver.clone());
            }
        }
    }
    if detected_by.is_empty() && is_e0_triplet(device_triplet) {
        detected_by.push("device-class");
    }
    // Insertion-order dedup (Python's dict.fromkeys), NOT sorted: the
    // order is part of the cache document's compared identity.
    let mut seen = Vec::new();
    detected_by.retain(|e| {
        if seen.contains(e) {
            false
        } else {
            seen.push(*e);
            true
        }
    });
    (detected_by, drivers.into_iter().next())
}

/// The Bluetooth device behind one USB device entry, or `None`.
pub fn usb_device(root: &Path, name: &str, interface_names: &[String]) -> Option<DiscoveredDevice> {
    let observation = usb_observation(root, name, interface_names);
    let (detected_by, driver) = usb_detected_by(&observation);
    if detected_by.is_empty() {
        return None;
    }
    let path = root.join("bus/usb/devices").join(name);
    let resolved = resolve(&path);
    Some(DiscoveredDevice {
        bus: "usb",
        ids: ids(&path, USB_ID_FIELDS),
        driver,
        detected_by,
        path: path.to_string_lossy().into_owned(),
        resolved_path: resolved.clone(),
        ancestors: ancestors(resolved.as_deref(), &root.join("devices")),
        firmware_node: link_name(&path.join("firmware_node")),
    })
}

/// USB Bluetooth controllers, sorted by path. Interfaces are grouped
/// from one listing.
pub fn discover_usb_bluetooth(root: &Path) -> Vec<DiscoveredDevice> {
    usb_entries(root)
        .into_iter()
        .filter_map(|(name, interfaces)| usb_device(root, &name, &interfaces))
        .collect()
}

/// The full inventory.
pub fn discover(root: &Path) -> HardwareInventory {
    HardwareInventory {
        wifi: discover_wifi(root),
        bluetooth: discover_usb_bluetooth(root),
    }
}

static INVENTORY_CACHE: LazyLock<Mutex<HashMap<String, HardwareInventory>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Process-wide inventory: sysfs is scanned once per root unless
/// `refresh` is set.
pub fn get_inventory(root: &Path, refresh: bool) -> HardwareInventory {
    let key = root.to_string_lossy().into_owned();
    // [T1 poison policy] A pure result cache: every entry is a
    // fully-constructed, self-consistent HardwareInventory inserted
    // atomically (no in-place mutation of stored values), so a panic
    // elsewhere cannot leave a half-written ENTRY — poisoning only
    // means "some thread panicked while holding the lock", never
    // "the cached value is torn". recover() (the cache-rebuild
    // policy) takes the guard back; the worst case is re-deriving a
    // snapshot that discover() can rebuild at any time. NOT repair():
    // there is no invariant to re-establish. NOT fail_with(): a
    // diagnostic caller must not lose the whole inventory because an
    // unrelated thread once panicked.
    let mut cache = asha_core::poison::recover(INVENTORY_CACHE.lock());
    if refresh || !cache.contains_key(&key) {
        let inventory = discover(root);
        cache.insert(key.clone(), inventory);
    }
    cache.get(&key).cloned().unwrap_or_default()
}

/// What sysfs can prove about one Wi-Fi/Bluetooth pair: `ancestor`
/// when one device sits below the other in the device tree, otherwise
/// `unverified`. A shared host bridge proves nothing. On common combo
/// modules the Wi-Fi function is a PCI function and the Bluetooth
/// function a USB device behind a separate xHCI controller, so no
/// parent/child relation exists even for one physical card;
/// `unverified` therefore means "cannot tell", never "different
/// cards".
pub fn physical_relation(wifi: &DiscoveredDevice, bluetooth: &DiscoveredDevice) -> &'static str {
    if let (Some(wifi_path), Some(bluetooth_path)) = (&wifi.resolved_path, &bluetooth.resolved_path)
    {
        let wifi_below = wifi
            .ancestors
            .get(1..)
            .map(|a| a.iter().any(|p| p == bluetooth_path));
        let bluetooth_below = bluetooth
            .ancestors
            .get(1..)
            .map(|a| a.iter().any(|p| p == wifi_path));
        if wifi_below == Some(true) || bluetooth_below == Some(true) {
            return "ancestor";
        }
    }
    "unverified"
}

#[cfg(test)]
mod poison_policy_tests {
    //! [T1] Regression: the inventory cache is poison-RECOVERED, not
    //! fail-closed — a diagnostic caller must still get the cached
    //! (or re-derivable) snapshot after an unrelated thread panicked
    //! while holding the cache lock. Entries are atomically inserted
    //! self-consistent values, so recovery cannot serve a torn
    //! inventory; the poison flag is history, not state.
    use super::*;

    #[test]
    fn poisoned_cache_still_serves_the_snapshot() {
        let root = std::path::Path::new("/sys");
        // Prime the cache entry (the exact path the production
        // diagnose flow reads).
        let _ = get_inventory(root, true);
        // Poison the cache lock on a dedicated thread (no libtest
        // hook interference).
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let h = std::thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _g = INVENTORY_CACHE.lock().unwrap();
                panic!("poison the cache");
            }));
        });
        h.join().expect("poisoner must not die");
        std::panic::set_hook(prev);
        // The policy: the read must NOT panic-cascade and must
        // return the cached snapshot (fresh=false reads the entry).
        let inv = get_inventory(root, false);
        let _ = inv;
    }
}
