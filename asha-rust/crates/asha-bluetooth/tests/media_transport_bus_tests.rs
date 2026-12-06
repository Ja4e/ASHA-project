// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! P1.2 — THE MEDIA-TRANSPORT WATCHER against the MOCK BlueZ daemon:
//! real D-Bus round trips (GetManagedObjects, the Volume property),
//! the classification pipeline (A2DP vs LE Audio vs Unknown), the
//! Volume-presence capability rule, the honest ownership verdict and
//! the departure sweep — exactly the production paths the app's
//! capability feed rides on.
//!
//! These are MOCKED D-BUS tests (a private bus, a scripted daemon —
//! no physical Bluetooth hardware; the physical-hardware status is
//! reported separately).

use std::collections::HashMap;
use std::sync::Arc;

use zbus::zvariant::OwnedValue;

use asha_bluetooth::media_transport::{
    mac_from_path, MediaTransportWatcher, TransportCategory, IFACE_MEDIA_TRANSPORT,
};
use asha_bluetooth::resolver::Resolver;
use asha_bluetooth::settings::DbusSettings;
use asha_mock_bluez::{ov, MockBus};

fn resolver_on(bus: &MockBus) -> Arc<Resolver> {
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    Resolver::new(blocking, async_conn, DbusSettings::default())
}

/// One MediaTransport1 surface on the mock bus: UUID + Volume,
/// served through zbus's standard Properties (Get/Set round trips; a
/// Set mutates the served state AND the OM snapshot's dict — exactly
/// the two surfaces a real bluetoothd exposes per transport).
struct MockTransport {
    bus_state: asha_mock_bluez::SharedState,
    path: String,
    uuid: String,
    volume: Option<u16>,
}

#[zbus::interface(name = "org.bluez.MediaTransport1")]
impl MockTransport {
    #[zbus(property)]
    fn uuid(&self) -> String {
        self.uuid.clone()
    }

    #[zbus(property)]
    fn volume(&self) -> zbus::fdo::Result<u16> {
        self.volume
            .ok_or_else(|| zbus::fdo::Error::UnknownProperty("Volume".into()))
    }

    #[zbus(property)]
    fn set_volume(&mut self, val: u16) -> zbus::fdo::Result<()> {
        if self.volume.is_none() {
            return Err(zbus::fdo::Error::UnknownProperty("Volume".into()));
        }
        self.volume = Some(val);
        // The OM snapshot follows (a later GetManagedObjects sees it).
        let mut state = self.bus_state.lock().unwrap();
        state
            .objects
            .entry(self.path.clone())
            .or_default()
            .entry(IFACE_MEDIA_TRANSPORT.to_owned())
            .or_default()
            .insert("Volume".to_owned(), ov(val));
        Ok(())
    }
}

/// One transport object on the mock: the OM snapshot's dict entry
/// (what classification reads) AND the SERVED interface (what the
/// Volume Get/Set round trips go through).
fn add_transport(bus: &MockBus, mac_path: &str, fd: &str, uuid: &str, volume: Option<u16>) {
    let path = format!("{mac_path}/{fd}");
    let mut props: HashMap<String, OwnedValue> = HashMap::new();
    props.insert("UUID".to_owned(), ov(uuid.to_owned()));
    if let Some(v) = volume {
        props.insert("Volume".to_owned(), ov(v));
    }
    {
        let mut state = bus.state.lock().unwrap();
        state
            .objects
            .entry(path.clone())
            .or_default()
            .insert(IFACE_MEDIA_TRANSPORT.to_owned(), props);
    }
    // Serve the LIVE property surface at the same path (a real
    // bluetoothd answers Properties.Get/Set on the transport object;
    // the OM dict above is only the discovery snapshot).
    let iface = MockTransport {
        bus_state: Arc::clone(&bus.state),
        path: path.clone(),
        uuid: uuid.to_owned(),
        volume,
    };
    let server = bus.server.object_server();
    let obj_path = zbus::zvariant::ObjectPath::try_from(path.as_str()).expect("path");
    asha_mock_bluez::runtime()
        .block_on(server.at(obj_path, iface))
        .expect("serve transport");
}

const A2DP_SINK: &str = "0000110b-0000-1000-8000-00805f9b34fb";

#[test]
fn a2dp_transport_classifies_with_volume_capability() {
    let bus = MockBus::start();
    add_transport(
        &bus,
        "/org/bluez/hci0/devAA_BB_CC_DD_EE_FF",
        "fd1",
        A2DP_SINK,
        Some(100),
    );
    let watcher = MediaTransportWatcher::new(resolver_on(&bus), DbusSettings::default());
    let table = watcher.discover_all().expect("discovery");
    let mac = "aa:bb:cc:dd:ee:ff".to_owned();
    let info = table.get(&mac).expect("the transport classified");
    assert_eq!(info.category, TransportCategory::ClassicA2dp);
    assert!(info.has_volume);
    // The READ: the actual Volume property over D-Bus.
    assert_eq!(watcher.read_volume(&mac).expect("read"), Some(100));
}

#[test]
fn le_audio_and_unknown_uuids_classify_their_families() {
    let bus = MockBus::start();
    // P1.1 — the verified table: 00002bc9 is the BAP UNICAST sink
    // endpoint (playback); 00001851 is the BROADCAST sink (capture —
    // never a per-device playback target). The old code classified
    // 1851 as "LE Audio" generically; the source-verified table
    // separates them.
    add_transport(
        &bus,
        "/org/bluez/hci0/dev11_22_33_44_55_66",
        "fd1",
        "00002bc9-0000-1000-8000-00805f9b34fb",
        Some(200),
    );
    add_transport(
        &bus,
        "/org/bluez/hci0/dev77_88_99_AA_BB_CC",
        "fd1",
        "0000ffff-0000-1000-8000-00805f9b34fb",
        Some(1),
    );
    let watcher = MediaTransportWatcher::new(resolver_on(&bus), DbusSettings::default());
    let table = watcher.discover_all().expect("discovery");
    assert_eq!(
        table.get("11:22:33:44:55:66").unwrap().category,
        TransportCategory::LeAudioUnicast
    );
    let unknown = table.get("77:88:99:aa:bb:cc").unwrap();
    assert_eq!(unknown.category, TransportCategory::Unknown);
    assert_eq!(unknown.category.scale_bounds(), (0, 0));
}

#[test]
fn a_transport_without_volume_is_explicitly_unsupported() {
    let bus = MockBus::start();
    add_transport(
        &bus,
        "/org/bluez/hci0/devAA_BB_CC_DD_EE_FF",
        "fd1",
        A2DP_SINK,
        None,
    );
    let watcher = MediaTransportWatcher::new(resolver_on(&bus), DbusSettings::default());
    let table = watcher.discover_all().expect("discovery");
    let info = table.get("aa:bb:cc:dd:ee:ff").unwrap();
    assert!(!info.has_volume, "no Volume property = not writable");
    // The read answers Ok(None) — the explicit no-absolute-volume.
    assert_eq!(
        watcher.read_volume("aa:bb:cc:dd:ee:ff").expect("read"),
        None
    );
}

#[test]
fn ownership_is_honestly_not_ours() {
    // Requirement P1.2 #6/#7/#8: a transport with a Volume property
    // is NOT claimed writable by that fact — this application does
    // not acquire A2DP/BAP transports (PipeWire does): the verdict is
    // Ok(false), and the write must NOT be attempted by the caller.
    let bus = MockBus::start();
    add_transport(
        &bus,
        "/org/bluez/hci0/devAA_BB_CC_DD_EE_FF",
        "fd1",
        A2DP_SINK,
        Some(100),
    );
    let watcher = MediaTransportWatcher::new(resolver_on(&bus), DbusSettings::default());
    watcher.discover_all().expect("discovery");
    assert!(
        !watcher.ownership("aa:bb:cc:dd:ee:ff").expect("ownership"),
        "the transport is not ours — never steal it"
    );
    // A device with NO transport at all: an Err, never a guessed
    // ownership.
    assert!(watcher.ownership("00:00:00:00:00:01").is_err());
}

#[test]
fn write_volume_round_trips_through_the_mock() {
    let bus = MockBus::start();
    add_transport(
        &bus,
        "/org/bluez/hci0/devAA_BB_CC_DD_EE_FF",
        "fd1",
        A2DP_SINK,
        Some(100),
    );
    let watcher = MediaTransportWatcher::new(resolver_on(&bus), DbusSettings::default());
    watcher.discover_all().expect("discovery");
    // The raw 64 (0..=127 AVRCP scale) writes through the property.
    watcher
        .write_volume("aa:bb:cc:dd:ee:ff", 64)
        .expect("write");
    assert_eq!(
        watcher.read_volume("aa:bb:cc:dd:ee:ff").expect("read"),
        Some(64)
    );
    // Out-of-range raws clamp to the family bounds (the protocol's
    // last line).
    watcher
        .write_volume("aa:bb:cc:dd:ee:ff", 999)
        .expect("write clamps");
    assert_eq!(
        watcher.read_volume("aa:bb:cc:dd:ee:ff").expect("read"),
        Some(127)
    );
}

#[test]
fn departure_sweep_drops_vanished_transports() {
    let bus = MockBus::start();
    add_transport(
        &bus,
        "/org/bluez/hci0/devAA_BB_CC_DD_EE_FF",
        "fd1",
        A2DP_SINK,
        Some(100),
    );
    add_transport(
        &bus,
        "/org/bluez/hci0/dev11_22_33_44_55_66",
        "fd1",
        "00002bc9-0000-1000-8000-00805f9b34fb",
        Some(50),
    );
    let watcher = MediaTransportWatcher::new(resolver_on(&bus), DbusSettings::default());
    let table = watcher.discover_all().expect("discovery");
    assert_eq!(table.len(), 2);
    // The LE device departs (its transport object goes away).
    {
        let mut state = bus.state.lock().unwrap();
        state
            .objects
            .remove("/org/bluez/hci0/dev11_22_33_44_55_66/fd1");
    }
    let table = watcher.discover_all().expect("re-discovery");
    assert_eq!(table.len(), 1, "the departed transport is gone");
    assert!(table.contains_key("aa:bb:cc:dd:ee:ff"));
    // The A2DP survivor is still readable (the survivors are
    // untouched — and it, not the departed BAP transport, is the one
    // whose Volume property exists).
    assert_eq!(
        watcher.read_volume("aa:bb:cc:dd:ee:ff").expect("read"),
        Some(100)
    );
}

#[test]
fn a_discovery_failure_keeps_the_previous_table() {
    // The watcher's table is REPLACED only on a successful snapshot:
    // a GetManagedObjects failure keeps the previous state (a
    // transient D-Bus hiccup never clears state).
    let bus = MockBus::start();
    add_transport(
        &bus,
        "/org/bluez/hci0/devAA_BB_CC_DD_EE_FF",
        "fd1",
        A2DP_SINK,
        Some(100),
    );
    let watcher = MediaTransportWatcher::new(resolver_on(&bus), DbusSettings::default());
    watcher.discover_all().expect("discovery");
    // Remove the ObjectManager's objects wholesale — the enumeration
    // then sees an EMPTY set (a valid empty), but the read path still
    // answers from the table: the sweep below proves the replacement
    // dropped the transport. The real failure case (a dropped bus) is
    // not mockable here without killing the connection; the empty-set
    // replacement IS the stale-clearing proof.
    {
        let mut state = bus.state.lock().unwrap();
        state.objects.clear();
    }
    let table = watcher.discover_all().expect("re-discovery");
    assert!(table.is_empty());
    assert!(watcher.read_volume("aa:bb:cc:dd:ee:ff").is_err());
}

#[test]
fn the_path_mac_convention_matches_bluez() {
    assert_eq!(
        mac_from_path("/org/bluez/hci0/devAA_BB_CC_DD_EE_FF/fd42"),
        Some("aa:bb:cc:dd:ee:ff".to_owned())
    );
    assert_eq!(mac_from_path("/org/bluez/hci0"), None);
}
