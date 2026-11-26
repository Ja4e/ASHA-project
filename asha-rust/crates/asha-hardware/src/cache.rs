// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Persistent hardware inventory cache.
//!
//! The cache stores the *inventory* [`crate::sysfs`] discovered,
//! never the selected profile, so profile selection always runs the
//! unchanged matching code on whatever inventory is supplied here.
//!
//! Correctness rule: a cached inventory is used only after it has
//! been re-validated against the current sysfs; anything that cannot
//! be validated falls back to fresh discovery.
//!
//! Schema 1 (strict: unknown or missing fields reject the file):
//! `{"schema": 1, "created": "<UTC timestamp, informational>",
//! "sysfs_root": "/sys", "inventory": {"wifi": [...],
//! "bluetooth": [...]}, "evidence": {"pci": {name: observation},
//! "usb": {name: {"interfaces": [...], "observation": ...}}}}`.
//! `evidence` records, for EVERY entry of `bus/pci/devices` and
//! `bus/usb/devices` (relevant or not), the exact inputs discovery
//! classifies from. Validation re-reads those inputs and compares:
//! an entry added or removed, or any classification input changed,
//! invalidates the cache; every cached device is rebuilt from sysfs
//! and must be identical; the cached inventory must equal what its
//! own evidence classifies as relevant. Timestamps are never
//! trusted.
//!
//! Port of `asha_manager/hardware/cache.py`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::sysfs::{self, DiscoveredDevice, HardwareInventory, PciObservation};

pub const CACHE_SCHEMA_VERSION: i64 = 1;
pub const CACHE_FILE_NAME: &str = "hardware_inventory_cache.json";
pub const MAX_CACHE_BYTES: u64 = 4_194_304;

use crate::paths::resolve_beside_config;

/// The cache cannot be trusted. `kind`: `malformed` (structure),
/// `schema` (unsupported version) or `stale` (well-formed but no
/// longer true of this machine).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheInvalid {
    pub kind: &'static str,
    pub reason: String,
}

impl CacheInvalid {
    fn malformed(reason: impl Into<String>) -> Self {
        CacheInvalid {
            kind: "malformed",
            reason: reason.into(),
        }
    }
    fn stale(reason: impl Into<String>) -> Self {
        CacheInvalid {
            kind: "stale",
            reason: reason.into(),
        }
    }
}

/// What the cache layer did. `status`: `hit`, `created` (no cache
/// existed), `invalidated` (a cache existed and was rejected; fresh
/// discovery was used) or `unavailable` (the cache could not be read
/// or written; the inventory is still correct).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheReport {
    pub status: &'static str,
    pub path: String,
    pub reason: String,
    pub written: bool,
    pub messages: Vec<(String, String)>,
}

impl CacheReport {
    fn created(path: &str) -> Self {
        CacheReport {
            status: "created",
            path: path.to_owned(),
            reason: String::new(),
            written: false,
            messages: Vec::new(),
        }
    }
}

/// Empty `configured` → `hardware_inventory_cache.json` beside the
/// application configuration file; `~` expands; a relative path is
/// relative to that directory, never the working directory.
pub fn resolve_cache_path(configured: &str, app_config_path: &str) -> PathBuf {
    resolve_beside_config(configured, app_config_path, CACHE_FILE_NAME)
}

// ------------------------------------------------- observation <-> JSON

fn pci_observation_json(path: &Path) -> Value {
    match sysfs::pci_observation(path) {
        Some((vendor, device, class, driver, has_ieee80211)) => {
            json!([vendor, device, class, driver, has_ieee80211])
        }
        None => Value::Null,
    }
}

fn usb_observation_json(root: &Path, name: &str, interfaces: &[String]) -> Value {
    match sysfs::usb_observation(root, name, interfaces) {
        Some((vendor, device, seen, device_triplet)) => json!([
            vendor,
            device,
            seen.iter()
                .map(|(interface, (a, b, c), driver)| json!([interface, [a, b, c], driver]))
                .collect::<Vec<_>>(),
            [device_triplet.0, device_triplet.1, device_triplet.2],
        ]),
        None => Value::Null,
    }
}

/// The classification inputs of every PCI and USB entry, in stored
/// (JSON) form.
pub fn observe(root: &Path) -> Value {
    let mut pci = Map::new();
    for name in sysfs::pci_entries(root) {
        pci.insert(
            name.clone(),
            pci_observation_json(&root.join("bus/pci/devices").join(&name)),
        );
    }
    let mut usb = Map::new();
    for (name, interfaces) in sysfs::usb_entries(root) {
        usb.insert(
            name.clone(),
            json!({"interfaces": interfaces, "observation": usb_observation_json(root, &name, &interfaces)}),
        );
    }
    json!({"pci": pci, "usb": usb})
}

fn encode_device(device: &DiscoveredDevice) -> Value {
    json!({
        "bus": device.bus,
        "ids": device.ids.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "driver": device.driver,
        "detected_by": device.detected_by,
        "path": device.path,
        "resolved_path": device.resolved_path,
        "ancestors": device.ancestors,
        "firmware_node": device.firmware_node,
    })
}

/// The complete cache document.
pub fn build_document(
    inventory: &HardwareInventory,
    evidence: &Value,
    root: &Path,
    created: &str,
) -> Value {
    json!({
        "schema": CACHE_SCHEMA_VERSION,
        "created": created,
        "sysfs_root": root.to_string_lossy(),
        "inventory": {
            "wifi": inventory.wifi.iter().map(encode_device).collect::<Vec<_>>(),
            "bluetooth": inventory.bluetooth.iter().map(encode_device).collect::<Vec<_>>(),
        },
        "evidence": evidence,
    })
}

/// Canonical text of everything except the informational timestamp
/// (change detection).
fn payload(document: &Value) -> String {
    let mut copy = document.clone();
    if let Some(map) = copy.as_object_mut() {
        map.remove("created");
    }
    let mut sorted = BTreeMap::new();
    for (key, value) in copy.as_object().unwrap() {
        sorted.insert(key.clone(), value.clone());
    }
    serde_json::to_string(&Value::Object(sorted.into_iter().collect())).unwrap_or_default()
}

// ------------------------------------------------ decoding and validation

const DEVICE_KEYS: &[&str] = &[
    "bus",
    "ids",
    "driver",
    "detected_by",
    "path",
    "resolved_path",
    "ancestors",
    "firmware_node",
];

fn decode_device(raw: &Value, where_: &str) -> Result<DiscoveredDevice, CacheInvalid> {
    let bad = |what: String| CacheInvalid::malformed(format!("{where_}: {what}"));
    let Some(map) = raw.as_object() else {
        return Err(bad("expected a device object".into()));
    };
    let keys = map.keys().map(|k| k.as_str()).collect::<Vec<_>>();
    let mut wanted = DEVICE_KEYS.to_vec();
    wanted.sort_unstable();
    let mut have = keys.clone();
    have.sort_unstable();
    if wanted != have {
        return Err(bad(format!(
            "expected exactly the fields {DEVICE_KEYS:?} (differs: {keys:?})"
        )));
    }
    let bus = map["bus"].as_str().unwrap_or_default();
    if bus != "pci" && bus != "usb" {
        return Err(bad("invalid field type or value".into()));
    }
    let ids = map["ids"]
        .as_array()
        .filter(|pairs| {
            pairs.iter().all(|p| {
                p.as_array()
                    .map(|a| a.len() == 2 && a[0].is_string() && a[1].is_string())
                    .unwrap_or(false)
            })
        })
        .ok_or_else(|| bad("ids: invalid".into()))?;
    const KNOWN_EVIDENCE: &[&str] = &[
        "ieee80211",
        "class",
        "driver",
        "interface-class",
        "device-class",
    ];
    let detected_by = map["detected_by"]
        .as_array()
        .filter(|d| !d.is_empty())
        .and_then(|d| {
            d.iter()
                .map(|v| {
                    let text = v.as_str()?;
                    KNOWN_EVIDENCE.iter().find(|e| **e == text).copied()
                })
                .collect::<Option<Vec<&'static str>>>()
        });
    let Some(detected_by) = detected_by else {
        return Err(bad("invalid field type or value".into()));
    };
    Ok(DiscoveredDevice {
        bus: if bus == "pci" { "pci" } else { "usb" },
        ids: ids
            .iter()
            .filter_map(|p| Some((p[0].as_str()?.to_owned(), p[1].as_str()?.to_owned())))
            .collect(),
        driver: map["driver"].as_str().map(str::to_owned),
        detected_by,
        path: map["path"].as_str().unwrap_or_default().to_owned(),
        resolved_path: map["resolved_path"].as_str().map(str::to_owned),
        ancestors: map["ancestors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        firmware_node: map["firmware_node"].as_str().map(str::to_owned),
    })
}

/// Structure check only; raises `CacheInvalid('malformed' |
/// 'schema')`.
pub fn decode_document(data: &Value) -> Result<(), CacheInvalid> {
    let Some(map) = data.as_object() else {
        return Err(CacheInvalid::malformed("the cache root must be an object"));
    };
    if let Some(schema) = map.get("schema") {
        if schema.as_i64() != Some(CACHE_SCHEMA_VERSION) {
            return Err(CacheInvalid {
                kind: "schema",
                reason: format!(
                    "unsupported schema version {schema:?} (supported: {CACHE_SCHEMA_VERSION})"
                ),
            });
        }
    }
    let wanted = ["created", "evidence", "inventory", "schema", "sysfs_root"];
    let mut have = map.keys().map(|k| k.as_str()).collect::<Vec<_>>();
    have.sort_unstable();
    if wanted != have.as_slice() {
        return Err(CacheInvalid::malformed(format!(
            "expected exactly the fields {wanted:?} (differs: {have:?})"
        )));
    }
    if !map["created"].is_string() || !map["sysfs_root"].is_string() {
        return Err(CacheInvalid::malformed(
            "created and sysfs_root must be text",
        ));
    }
    let Some(inventory) = map["inventory"].as_object() else {
        return Err(CacheInvalid::malformed(
            "inventory must hold exactly the lists \"wifi\" and \"bluetooth\"",
        ));
    };
    let mut sides = inventory.keys().map(|k| k.as_str()).collect::<Vec<_>>();
    sides.sort_unstable();
    if sides != ["bluetooth", "wifi"]
        || !inventory["wifi"].is_array()
        || !inventory["bluetooth"].is_array()
    {
        return Err(CacheInvalid::malformed(
            "inventory must hold exactly the lists \"wifi\" and \"bluetooth\"",
        ));
    }
    let Some(evidence) = map["evidence"].as_object() else {
        return Err(CacheInvalid::malformed(
            "evidence must hold exactly the objects \"pci\" and \"usb\"",
        ));
    };
    let mut buses = evidence.keys().map(|k| k.as_str()).collect::<Vec<_>>();
    buses.sort_unstable();
    if buses != ["pci", "usb"] {
        return Err(CacheInvalid::malformed(
            "evidence must hold exactly the objects \"pci\" and \"usb\"",
        ));
    }
    for (name, value) in evidence["pci"].as_object().into_iter().flatten() {
        check_pci_observation(name, value)?;
    }
    for (name, value) in evidence["usb"].as_object().into_iter().flatten() {
        let Some(entry) = value.as_object() else {
            return Err(CacheInvalid::malformed(format!(
                "evidence.usb.{name}: invalid entry"
            )));
        };
        let mut keys = entry.keys().map(|k| k.as_str()).collect::<Vec<_>>();
        keys.sort_unstable();
        if keys != ["interfaces", "observation"]
            || !entry["interfaces"]
                .as_array()
                .map(|a| a.iter().all(|v| v.is_string()))
                .unwrap_or(false)
        {
            return Err(CacheInvalid::malformed(format!(
                "evidence.usb.{name}: invalid entry"
            )));
        }
        check_usb_observation(name, &entry["observation"])?;
    }
    Ok(())
}

fn text_or_null(value: &Value) -> bool {
    value.is_null() || value.is_string()
}

fn check_pci_observation(name: &str, value: &Value) -> Result<(), CacheInvalid> {
    if value.is_null() {
        return Ok(());
    }
    let ok = value
        .as_array()
        .map(|a| {
            a.len() == 5
                && a[0].is_string()
                && a[1].is_string()
                && text_or_null(&a[2])
                && text_or_null(&a[3])
                && a[4].is_boolean()
        })
        .unwrap_or(false);
    if !ok {
        return Err(CacheInvalid::malformed(format!(
            "evidence.pci.{name}: invalid observation"
        )));
    }
    Ok(())
}

fn check_usb_observation(name: &str, value: &Value) -> Result<(), CacheInvalid> {
    if value.is_null() {
        return Ok(());
    }
    let Some(a) = value.as_array() else {
        return Err(CacheInvalid::malformed(format!(
            "evidence.usb.{name}: invalid observation"
        )));
    };
    let mut ok = a.len() == 4 && a[0].is_string() && a[1].is_string() && a[2].is_array();
    if let Some(triplet) = a[3].as_array() {
        ok = ok && triplet.iter().all(|v| v.is_string());
    } else {
        ok = false;
    }
    if ok {
        for entry in a[2].as_array().into_iter().flatten() {
            ok = ok
                && entry
                    .as_array()
                    .map(|e| {
                        e.len() == 3
                            && e[0].is_string()
                            && e[1]
                                .as_array()
                                .map(|t| t.iter().all(|v| v.is_string()))
                                .unwrap_or(false)
                            && text_or_null(&e[2])
                    })
                    .unwrap_or(false);
        }
    }
    if !ok {
        return Err(CacheInvalid::malformed(format!(
            "evidence.usb.{name}: invalid observation"
        )));
    }
    Ok(())
}

fn entry_change(
    label: &str,
    current: &std::collections::BTreeSet<String>,
    cached: &std::collections::BTreeSet<String>,
) -> String {
    let mut parts = Vec::new();
    let added: Vec<_> = current.difference(cached).collect();
    let removed: Vec<_> = cached.difference(current).collect();
    if !added.is_empty() {
        parts.push(format!(
            "added: {}",
            added
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !removed.is_empty() {
        parts.push(format!(
            "removed: {}",
            removed
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    format!("{label} entries changed ({})", parts.join("; "))
}

/// The cached inventory when (and only when) it is still true of
/// `root`; otherwise `CacheInvalid`. Never partially trusts a cache.
pub fn validate(document: &Value, root: &Path) -> Result<HardwareInventory, CacheInvalid> {
    let root_text = root.to_string_lossy();
    let map = document.as_object().unwrap();
    if map["sysfs_root"].as_str().unwrap_or_default() != root_text {
        return Err(CacheInvalid::stale(format!(
            "built for sysfs root {:?}, not {root_text:?}",
            map["sysfs_root"].as_str().unwrap_or_default()
        )));
    }
    let evidence = map["evidence"].as_object().unwrap();
    let pci_evidence = evidence["pci"].as_object().unwrap();
    let usb_evidence = evidence["usb"].as_object().unwrap();

    let current_pci: std::collections::BTreeSet<String> =
        sysfs::pci_entries(root).into_iter().collect();
    let cached_pci: std::collections::BTreeSet<String> = pci_evidence.keys().cloned().collect();
    if current_pci != cached_pci {
        return Err(CacheInvalid::stale(entry_change(
            "PCI",
            &current_pci,
            &cached_pci,
        )));
    }
    for name in &cached_pci {
        let now = pci_observation_json(&root.join("bus/pci/devices").join(name));
        if Some(&now) != pci_evidence.get(name.as_str()) {
            return Err(CacheInvalid::stale(format!("PCI {name} changed")));
        }
    }

    let current_usb = sysfs::usb_entries(root);
    let cached_usb: std::collections::BTreeSet<String> = usb_evidence.keys().cloned().collect();
    let current_usb_set: std::collections::BTreeSet<String> = current_usb.keys().cloned().collect();
    if current_usb_set != cached_usb {
        return Err(CacheInvalid::stale(entry_change(
            "USB",
            &current_usb_set,
            &cached_usb,
        )));
    }
    for (name, entry) in usb_evidence {
        let interfaces = current_usb[name].clone();
        if entry.get("interfaces") != Some(&serde_json::to_value(&interfaces).unwrap()) {
            return Err(CacheInvalid::stale(format!(
                "USB {name} interface entries changed"
            )));
        }
        let now = usb_observation_json(root, name, &interfaces);
        if Some(&now) != entry.get("observation") {
            return Err(CacheInvalid::stale(format!("USB {name} changed")));
        }
    }

    let relevant_pci: std::collections::BTreeSet<String> = pci_evidence
        .iter()
        .filter(|(_, observation)| {
            let tuple = observation_to_pci(observation);
            !sysfs::wifi_detected_by(&tuple).is_empty()
        })
        .map(|(name, _)| name.clone())
        .collect();
    let relevant_usb: std::collections::BTreeSet<String> = usb_evidence
        .iter()
        .filter(|(_, entry)| {
            let tuple = observation_to_usb(&entry["observation"]);
            !sysfs::usb_detected_by(&tuple).0.is_empty()
        })
        .map(|(name, _)| name.clone())
        .collect();

    let wifi = validated_side(
        &map["inventory"]["wifi"],
        "wifi",
        "pci",
        root,
        |name| sysfs::wifi_device(root, name),
        &relevant_pci,
    )?;
    let bluetooth = validated_side(
        &map["inventory"]["bluetooth"],
        "bluetooth",
        "usb",
        root,
        |name| {
            current_usb
                .get(name)
                .map(|i| sysfs::usb_device(root, name, i))
                .unwrap_or(None)
        },
        &relevant_usb,
    )?;
    Ok(HardwareInventory { wifi, bluetooth })
}

fn observation_to_pci(value: &Value) -> Option<PciObservation> {
    let a = value.as_array()?;
    Some((
        a[0].as_str()?.to_owned(),
        a[1].as_str()?.to_owned(),
        a[2].as_str().map(str::to_owned),
        a[3].as_str().map(str::to_owned),
        a[4].as_bool()?,
    ))
}

fn observation_to_usb(value: &Value) -> Option<sysfs::UsbObservation> {
    let a = value.as_array()?;
    let interfaces = a[2]
        .as_array()?
        .iter()
        .map(|e| {
            let e = e.as_array()?;
            let t = e[1].as_array()?;
            Some((
                e[0].as_str()?.to_owned(),
                (
                    t[0].as_str()?.to_owned(),
                    t[1].as_str()?.to_owned(),
                    t[2].as_str()?.to_owned(),
                ),
                e[2].as_str().map(str::to_owned),
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    let triplet = a[3].as_array()?;
    Some((
        a[0].as_str()?.to_owned(),
        a[1].as_str()?.to_owned(),
        interfaces,
        (
            triplet[0].as_str()?.to_owned(),
            triplet[1].as_str()?.to_owned(),
            triplet[2].as_str()?.to_owned(),
        ),
    ))
}

fn validated_side(
    raw: &Value,
    side: &str,
    bus: &str,
    root: &Path,
    rebuild: impl Fn(&str) -> Option<DiscoveredDevice>,
    relevant: &std::collections::BTreeSet<String>,
) -> Result<Vec<DiscoveredDevice>, CacheInvalid> {
    let prefix = format!("{}/bus/{bus}/devices/", root.to_string_lossy());
    let mut devices = Vec::new();
    let mut names = Vec::new();
    for (index, raw_device) in raw.as_array().unwrap().iter().enumerate() {
        let device = decode_device(raw_device, &format!("inventory.{side}[{index}]"))?;
        if device.bus != bus
            || !device.path.starts_with(&prefix)
            || device.path[prefix.len()..].contains('/')
        {
            return Err(CacheInvalid::malformed(format!(
                "inventory.{side}[{index}]: path {:?} is not an entry of {prefix:?}",
                device.path
            )));
        }
        let name = device.path[prefix.len()..].to_owned();
        let Some(fresh) = rebuild(&name) else {
            return Err(CacheInvalid::stale(format!(
                "{} {name} is no longer a {side} device",
                bus.to_uppercase()
            )));
        };
        if encode_device(&fresh) != encode_device(&device) {
            return Err(CacheInvalid::stale(format!(
                "{} {name} changed",
                bus.to_uppercase()
            )));
        }
        devices.push(device);
        names.push(name);
    }
    let mut sorted_names = names.clone();
    sorted_names.sort();
    let mut sorted_relevant: Vec<_> = relevant.iter().cloned().collect();
    sorted_relevant.sort();
    if sorted_names != sorted_relevant
        || names.len() != names.iter().collect::<std::collections::HashSet<_>>().len()
    {
        return Err(CacheInvalid::malformed(format!(
            "inventory.{side} does not match what its own evidence classifies as {side}"
        )));
    }
    Ok(devices)
}

// ---------------------------------------------------------------- file handling

enum ReadDocument {
    Document(Value),
    Absent,
}

fn read_document(path: &Path) -> Result<ReadDocument, CacheInvalid> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ReadDocument::Absent),
        Err(e) => return Err(CacheInvalid::malformed(format!("cannot stat: {e}"))),
    };
    if metadata.len() > MAX_CACHE_BYTES {
        return Err(CacheInvalid::malformed(format!(
            "{} bytes exceeds the {MAX_CACHE_BYTES}-byte limit",
            metadata.len()
        )));
    }
    let text = fs::read_to_string(path)
        .map_err(|e| CacheInvalid::malformed(format!("invalid JSON ({e})")))?;
    let data: Value = serde_json::from_str(&text)
        .map_err(|e| CacheInvalid::malformed(format!("invalid JSON ({e})")))?;
    decode_document(&data)?;
    Ok(ReadDocument::Document(data))
}

/// Complete replacement or nothing: a temporary file in the same
/// directory is flushed to disk, then renamed over the target, so
/// readers never see a partial file.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    let mut unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    loop {
        temporary.set_extension(format!("{unique}.tmp"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
                file.flush()?;
                let _ = file.sync_data();
                drop(file);
                fs::rename(&temporary, path)?;
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                unique += 1;
                continue;
            }
            Err(e) => {
                let _ = fs::remove_file(&temporary);
                return Err(e);
            }
        }
    }
}

/// Write `document` unless an identical-payload cache already exists.
/// The cache directory is locked non-blockingly (flock) so concurrent
/// writers cannot interleave; a busy lock means someone else is
/// writing, and that is not waited for.
fn store(path: &Path, document: &Value) -> Result<(bool, String), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if let Err(e) = fs::create_dir_all(parent) {
        return Err(format!("cannot create the cache directory ({e})"));
    }
    let descriptor = match fs::File::open(parent) {
        Ok(file) => file,
        Err(e) => return Err(format!("cannot lock the cache directory ({e})")),
    };
    let lock = unsafe { libc::flock(descriptor.as_raw_fd_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if lock != 0 {
        return Ok((
            false,
            "another process is updating the cache; not written".to_owned(),
        ));
    }
    let result = (|| {
        if let Ok(ReadDocument::Document(existing)) = read_document(path) {
            if payload(&existing) == payload(document) {
                return Ok((false, "cache already current; not rewritten".to_owned()));
            }
        }
        let text = serde_json::to_string_pretty(document).unwrap_or_default() + "\n";
        write_atomic(path, &text).map_err(|e| format!("cannot write the cache ({e})"))?;
        Ok((true, String::new()))
    })();
    unsafe { libc::flock(descriptor.as_raw_fd_fd(), libc::LOCK_UN) };
    result
}

// A tiny trait-free adapter: `std::os::fd::AsRawFd` would be the
// normal spelling; keep the call sites short.
trait FdAdapter {
    fn as_raw_fd_fd(&self) -> i32;
}
impl FdAdapter for fs::File {
    fn as_raw_fd_fd(&self) -> i32 {
        use std::os::unix::io::AsRawFd;
        self.as_raw_fd()
    }
}

fn now_utc() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Informational only: a compact UTC timestamp (epoch-based).
    let days = seconds / 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    let rest = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// Howard Hinnant's civil-from-days algorithm (public domain).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (inventory, CacheReport). The inventory is always one that is true
/// of `root` right now: either the validated cached one or a fresh
/// discovery. A cache that cannot be read, validated or written never
/// prevents startup and never leaks stale data.
pub fn cached_inventory(path: &Path, root: &Path) -> (HardwareInventory, CacheReport) {
    let mut report = CacheReport::created(&path.to_string_lossy());
    let read = match read_document(path) {
        Ok(ReadDocument::Document(document)) => Some(document),
        Ok(ReadDocument::Absent) => None,
        Err(invalid) => {
            invalidate(&mut report, &invalid);
            None
        }
    };
    if let Some(document) = read {
        match validate(&document, root) {
            Ok(inventory) => {
                report.status = "hit";
                report.messages.push((
                    "info".into(),
                    summary("hardware inventory cache hit", &report.path, &inventory),
                ));
                return (inventory, report);
            }
            Err(invalid) => invalidate(&mut report, &invalid),
        }
    }

    let before = observe(root);
    let inventory = sysfs::discover(root);
    if observe(root) != before {
        report.status = "unavailable";
        report.reason = "sysfs changed during the scan".into();
        report.messages.push((
            "info".into(),
            format!(
                "hardware inventory cache {}: sysfs changed while scanning; not written",
                report.path
            ),
        ));
        return (inventory, report);
    }
    match store(path, &build_document(&inventory, &before, root, &now_utc())) {
        Ok((written, note)) => {
            report.written = written;
            if report.status == "created" {
                report.messages.push((
                    "info".into(),
                    summary("hardware inventory cache created", &report.path, &inventory),
                ));
            } else if report.status == "invalidated" {
                report.messages.push((
                    "info".into(),
                    format!(
                        "{} ({})",
                        summary(
                            "hardware inventory cache refreshed",
                            &report.path,
                            &inventory
                        ),
                        report.reason
                    ),
                ));
            }
            if !note.is_empty() {
                report.messages.push((
                    "info".into(),
                    format!("hardware inventory cache {}: {note}", report.path),
                ));
            }
        }
        Err(reason) => {
            report.status = "unavailable";
            report.reason = if report.reason.is_empty() {
                reason.clone()
            } else {
                format!("{}; {reason}", report.reason)
            };
            report.messages.push(("warning".into(), {
                let reason = &report.reason;
                format!(
                    "hardware inventory cache {path}: {reason}; discovery result still used",
                    path = report.path
                )
            }));
        }
    }
    (inventory, report)
}

fn invalidate(report: &mut CacheReport, invalid: &CacheInvalid) {
    report.status = "invalidated";
    report.reason = format!("{}: {}", invalid.kind, invalid.reason);
    let level = if invalid.kind == "stale" {
        "info"
    } else {
        "warning"
    };
    report.messages.push((
        level.into(),
        format!(
            "hardware inventory cache {} invalidated ({}); running fresh discovery",
            report.path, report.reason
        ),
    ));
}

fn summary(prefix: &str, path: &str, inventory: &HardwareInventory) -> String {
    format!(
        "{prefix}: {path} ({} Wi-Fi, {} Bluetooth)",
        inventory.wifi.len(),
        inventory.bluetooth.len()
    )
}
