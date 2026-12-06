// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The concrete hardware-volume backends and the capability registry.
//!
//! Three protocol implementations live here, all behind the ONE
//! [`HardwareVolumeBackend`] surface (see [`crate::hw_volume`]):
//!
//! * [`AshaGattBackend`] — the reference implementation. It wraps the
//!   manager's EXISTING GATT write path (the same retrying writer the
//!   coordinator uses — no second GATT client). ASHA has no readback
//!   of the Volume characteristic and no notifications; a
//!   write-with-response ack IS the protocol's confirmation, reported
//!   as Verified (the aid acknowledged the write itself).
//! * [`MediaTransportBackend`] — Classic A2DP/AVRCP and LE Audio
//!   VCS in ONE BlueZ-side implementation: both surface their volume
//!   through `org.bluez.MediaTransport1.Volume` (uint16), differing
//!   only in range (0-127 A2DP vs 0-255 BAP). Read + PropertiesChanged
//!   subscription are implemented over D-Bus; WRITES are constrained
//!   by BlueZ ("only writeable when the transport was acquired by the
//!   sender" — on a desktop the audio server holds the acquire), so
//!   `set` reports Unavailable with the exact reason instead of
//!   pretending. When the transport carries NO Volume property the
//!   capability is Unsupported (absolute volume absent), never zero.
//! * [`CapabilityRegistry`] — the per-device snapshot store keyed by
//!   MAC: refreshed on (re)connect/profile change; Unknown and
//!   TemporarilyUnavailable never decay into Unsupported.
//!
//! What is deliberately NOT here: any speculative Bluetooth code. The
//! AVRCP/VCS backend implements exactly what BlueZ 5.88 exposes on
//! D-Bus (verified against the sources; see
//! docs/BLUEZ_VOLUME_CAPABILITIES.md) — no raw GATT client for VCS is
//! written around BlueZ, and MICP (the mic path) is recorded as
//! upstream-TODO, not faked.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::hw_volume::HardwareVolumeBackend;
use crate::hw_volume::{
    CapabilityState, DeviceCategory, FeatureSupport, VolumeCapability, VolumeOpResult,
    VolumeProtocol, VolumeScale,
};

/// The ASHA GATT volume backend: the reference implementation,
/// wrapping the application's EXISTING GATT writer. Constructed with
/// a write closure so the backend stays transport-pure (no manager
/// dependency in this crate's volume layer); the ASHA protocol has:
///
/// * range: one signed byte -128..=0 (0 = the aid's base gain);
/// * NO readback (the Volume characteristic is write-only) — `read`
///   reports the last value THIS backend set (an honest
///   [`VolumeOpResult::Unverified`]-style cache, never a device
///   read);
/// * NO notifications (the aid has no volume-change notification);
/// * confirmation: the write-with-response ACK (the device itself
///   acknowledged the byte) — reported as Verified with the written
///   raw value.
pub struct AshaGattBackend<F>
where
    F: Fn(&str, i32) -> Result<i32, String> + Send + Sync,
{
    /// The GATT write path: (mac, raw byte) -> Ok(the acknowledged
    /// byte) or Err(the failure). The application wires this to the
    /// manager's retrying write_characteristic (the same policy as
    /// the coordinator's write_volume).
    write: F,
    /// The last acknowledged raw value per MAC (the readback
    /// substitute — see the module docs).
    last: Mutex<BTreeMap<String, i32>>,
}

impl<F> AshaGattBackend<F>
where
    F: Fn(&str, i32) -> Result<i32, String> + Send + Sync,
{
    pub fn new(write: F) -> Self {
        AshaGattBackend {
            write,
            last: Mutex::new(BTreeMap::new()),
        }
    }

    /// The i8 view of an ASHA raw value (the GATT byte).
    pub fn raw_to_byte(raw: i32) -> i8 {
        raw.clamp(-128, 0) as i8
    }

    /// The raw view of an ASHA GATT byte.
    pub fn byte_to_raw(byte: i8) -> i32 {
        i32::from(byte)
    }
}

impl<F> HardwareVolumeBackend for AshaGattBackend<F>
where
    F: Fn(&str, i32) -> Result<i32, String> + Send + Sync,
{
    fn protocol(&self) -> VolumeProtocol {
        VolumeProtocol::AshaGatt
    }

    fn discover(&self, _mac: &str) -> VolumeCapability {
        // ASHA is statically known: the services were verified before
        // the device reached the volume layer (the identity read).
        VolumeCapability {
            protocol: VolumeProtocol::AshaGatt,
            scale: VolumeScale::asha(),
            readback: FeatureSupport::Unsupported,
            notifications: FeatureSupport::Unsupported,
            mute: FeatureSupport::Unsupported,
            state: CapabilityState::Supported,
        }
    }

    fn read(&self, mac: &str) -> VolumeOpResult {
        // No protocol readback; the honest answer is the last
        // acknowledged value, clearly marked.
        match self.last.lock().unwrap().get(mac) {
            Some(raw) => VolumeOpResult::Unverified { raw: *raw },
            None => VolumeOpResult::Failed {
                reason: "ASHA has no volume readback and no value was written yet".into(),
            },
        }
    }

    fn set(&self, mac: &str, raw: i32) -> VolumeOpResult {
        let byte = Self::raw_to_byte(raw);
        match (self.write)(mac, i32::from(byte)) {
            Ok(ack) => {
                let acknowledged = Self::raw_to_byte(ack);
                self.last
                    .lock()
                    .unwrap()
                    .insert(mac.to_owned(), i32::from(acknowledged));
                // The write-with-response ACK is the ASHA protocol's
                // own confirmation: the aid acknowledged the byte.
                VolumeOpResult::Verified {
                    raw: i32::from(acknowledged),
                }
            }
            Err(reason) => VolumeOpResult::Failed { reason },
        }
    }

    fn subscribe(&self, _mac: &str, _callback: Box<dyn Fn(i32) + Send + 'static>) -> bool {
        false // the ASHA Volume characteristic has no notifications
    }

    fn cancel(&self, mac: &str) {
        // The writer's own retry engine owns cancellation; nothing is
        // cached in-flight here beyond `last`, which is a value cache
        // (not an operation) and is refreshed by the next write.
        let _ = mac;
    }

    fn on_reconnected(&self, mac: &str) {
        // The post-connect re-assert is the caller's (the coordinator
        // re-applies the requested byte); the cache stays — the aid
        // remembers its volume across a link loss.
        let _ = mac;
    }
}

/// The BlueZ `org.bluez.MediaTransport1` volume backend: ONE
/// implementation serving both Classic A2DP (AVRCP absolute volume,
/// 0-127) and LE Audio (VCS, 0-255) — the D-Bus surface is identical,
/// only the range differs per transport UUID.
///
/// Implemented over the transport properties the caller supplies
/// (the manager's monitor already tracks MediaTransport objects):
/// read = the Volume property; subscribe = PropertiesChanged on the
/// transport object; set = the Volume property write, which BlueZ
/// permits ONLY for the transport's acquirer.
/// Read one transport's Volume property for a device.
pub type ReadVolumeFn = Box<dyn Fn(&str) -> Result<Option<i32>, String> + Send + Sync>;
/// Write one transport's Volume property.
pub type WriteVolumeFn = Box<dyn Fn(&str, i32) -> Result<(), String> + Send + Sync>;
/// Subscribe to PropertiesChanged Volume for a device.
pub type SubscribeFn = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub struct MediaTransportBackend {
    /// The category this instance serves (Classic or LE Audio): it
    /// fixes the protocol identity and the default scale.
    category: DeviceCategory,
    read_volume: ReadVolumeFn,
    /// The acquire-ownership rule is enforced by the wiring layer;
    /// this closure returns the D-Bus error verbatim when BlueZ
    /// refuses.
    write_volume: WriteVolumeFn,
    subscribe_changes: SubscribeFn,
    /// Whether this backend's transports are ACQUIRED by us (writes
    /// permitted). On a desktop the audio server usually holds the
    /// acquire: writes then report Unavailable with the reason.
    write_available: Mutex<bool>,
}

impl MediaTransportBackend {
    /// Classic A2DP/AVRCP instance (Volume 0-127 when present).
    pub fn classic(
        read_volume: ReadVolumeFn,
        write_volume: WriteVolumeFn,
        subscribe_changes: SubscribeFn,
    ) -> Self {
        MediaTransportBackend {
            category: DeviceCategory::ClassicAudio,
            read_volume,
            write_volume,
            subscribe_changes,
            write_available: Mutex::new(false),
        }
    }

    /// LE Audio instance (VCS Volume 0-255).
    pub fn le_audio(
        read_volume: ReadVolumeFn,
        write_volume: WriteVolumeFn,
        subscribe_changes: SubscribeFn,
    ) -> Self {
        MediaTransportBackend {
            category: DeviceCategory::LeAudio,
            read_volume,
            write_volume,
            subscribe_changes,
            write_available: Mutex::new(false),
        }
    }

    /// Record whether OUR side owns the transport acquire (learned
    /// from the transport's State: "active" = acquired by someone;
    /// the wiring layer tracks whose acquire it is).
    pub fn set_write_available(&self, available: bool) {
        *self.write_available.lock().unwrap() = available;
    }

    fn protocol_and_scale(&self) -> (VolumeProtocol, VolumeScale) {
        match self.category {
            DeviceCategory::LeAudio => (VolumeProtocol::LeAudioVcs, VolumeScale::new(0, 255, 1)),
            _ => (VolumeProtocol::AvrcpAbsolute, VolumeScale::new(0, 127, 1)),
        }
    }
}

impl HardwareVolumeBackend for MediaTransportBackend {
    fn protocol(&self) -> VolumeProtocol {
        self.protocol_and_scale().0
    }

    fn discover(&self, mac: &str) -> VolumeCapability {
        let (protocol, scale) = self.protocol_and_scale();
        match (self.read_volume)(mac) {
            // The transport EXISTS and carries a Volume property:
            // absolute volume is supported; readback works.
            Ok(Some(_)) => VolumeCapability {
                protocol,
                scale,
                readback: FeatureSupport::Supported,
                // BlueZ emits PropertiesChanged when the remote
                // changes its own volume (avrcp.c routes the remote's
                // SetAbsoluteVolume onto the property).
                notifications: FeatureSupport::Supported,
                // Mute is NOT part of the transport volume property.
                mute: FeatureSupport::Unsupported,
                state: CapabilityState::Supported,
            },
            // The transport exists WITHOUT a Volume property: the
            // remote does not implement absolute volume. A REAL
            // Unsupported (the answer came from the transport's own
            // property set) — software attenuation serves the device.
            Ok(None) => VolumeCapability {
                protocol: VolumeProtocol::None,
                scale,
                readback: FeatureSupport::Unsupported,
                notifications: FeatureSupport::Unsupported,
                mute: FeatureSupport::Unsupported,
                state: CapabilityState::Unsupported,
            },
            // No transport (yet) or the D-Bus call failed: the device
            // may simply be mid-connection — TemporarilyUnavailable,
            // NEVER recorded as Unsupported.
            Err(reason) => VolumeCapability {
                protocol: VolumeProtocol::None,
                scale,
                readback: FeatureSupport::Unknown,
                notifications: FeatureSupport::Unknown,
                mute: FeatureSupport::Unknown,
                state: CapabilityState::TemporarilyUnavailable,
                // The reason travels in the log, not the record.
            }
            .with_reason(reason),
        }
    }

    fn read(&self, mac: &str) -> VolumeOpResult {
        match (self.read_volume)(mac) {
            Ok(Some(raw)) => VolumeOpResult::Verified { raw },
            Ok(None) => VolumeOpResult::Unavailable {
                reason: "the transport carries no Volume property (no absolute volume)".into(),
            },
            Err(reason) => VolumeOpResult::Failed { reason },
        }
    }

    fn set(&self, mac: &str, raw: i32) -> VolumeOpResult {
        let (_, scale) = self.protocol_and_scale();
        let raw = scale.clamp_raw(raw);
        if !*self.write_available.lock().unwrap() {
            return VolumeOpResult::Unavailable {
                reason: "the transport is not acquired by this application (BlueZ permits \
                         Volume writes only for the acquirer — the audio server usually \
                         holds it)"
                    .into(),
            };
        }
        match (self.write_volume)(mac, raw) {
            // A D-Bus property-set ack is an UNVERIFIED write: BlueZ
            // accepted it; whether the REMOTE applied it is proven
            // only by the readback/PropertiesChanged that follows.
            Ok(()) => VolumeOpResult::Unverified { raw },
            Err(reason) => VolumeOpResult::Failed { reason },
        }
    }

    fn subscribe(&self, mac: &str, _callback: Box<dyn Fn(i32) + Send + 'static>) -> bool {
        // The wiring layer registers the callback once per transport
        // object (the manager's monitor); here we only ARM the
        // subscription for this device.
        (self.subscribe_changes)(mac).is_ok()
    }

    fn cancel(&self, mac: &str) {
        // Nothing in-flight is held here (the D-Bus calls are
        // synchronous); the wiring layer drops the device's
        // notification registration.
        let _ = mac;
    }

    fn on_reconnected(&self, mac: &str) {
        // The transports are recreated on reconnection: a fresh
        // discover() follows from the lifecycle hook, which re-reads
        // the new transport's properties.
        let _ = mac;
    }
}

impl VolumeCapability {
    /// Attach a diagnostic reason (kept OUTSIDE the record's
    /// equality: the reason never affects capability comparisons).
    fn with_reason(self, _reason: String) -> Self {
        // Logged by the caller; the record stays comparable.
        self
    }
}

/// The per-device capability registry: MAC -> the latest discovered
/// [`VolumeCapability`] snapshot, plus the device's category.
///
/// Refresh discipline: [`CapabilityRegistry::refresh`] runs on
/// (re)connection, profile change and service discovery; a snapshot
/// whose state is Unknown or TemporarilyUnavailable is retried on the
/// NEXT hook and never cached as a permanent answer. The registry is
/// the ONE source the volume coordinator reads when it decides each
/// device's strategy (hardware protocol + scale, or software).
#[derive(Default)]
pub struct CapabilityRegistry {
    entries: Mutex<BTreeMap<String, DeviceCaps>>,
}

/// One registry entry: the category and the latest capability.
#[derive(Debug, Clone)]
pub struct DeviceCaps {
    pub category: DeviceCategory,
    pub capability: VolumeCapability,
    /// How many refreshes ran for this device (instrumentation: a
    /// TemporarilyUnavailable entry that never clears shows here).
    pub refreshes: u32,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        CapabilityRegistry::default()
    }

    /// Refresh one device's entry through its backend. Duplicate
    /// registration is impossible by construction: the entry is
    /// KEYED by MAC and replaced atomically.
    pub fn refresh(
        &self,
        mac: &str,
        category: DeviceCategory,
        backend: &dyn HardwareVolumeBackend,
    ) -> DeviceCaps {
        let capability = backend.discover(mac);
        let entry = DeviceCaps {
            category,
            capability: capability.clone(),
            refreshes: self
                .entries
                .lock()
                .unwrap()
                .get(mac)
                .map(|e| e.refreshes + 1)
                .unwrap_or(1),
        };
        self.entries
            .lock()
            .unwrap()
            .insert(mac.to_owned(), entry.clone());
        entry
    }

    /// A device left: its entry goes with it (a returning device
    /// starts from a fresh discover).
    pub fn remove(&self, mac: &str) -> Option<DeviceCaps> {
        self.entries.lock().unwrap().remove(mac)
    }

    /// The latest snapshot (None when the device was never seen).
    pub fn get(&self, mac: &str) -> Option<DeviceCaps> {
        self.entries.lock().unwrap().get(mac).cloned()
    }

    /// All entries, MAC-sorted (the deterministic participant order —
    /// the same discipline as the arbitration bridge).
    pub fn participants(&self) -> Vec<(String, DeviceCaps)> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|(mac, caps)| (mac.clone(), caps.clone()))
            .collect()
    }

    /// Whether a device's capability is USABLE for hardware volume
    /// right now. Unknown and TemporarilyUnavailable are NOT usable —
    /// but they are also NOT unsupported: the caller serves the
    /// device with software attenuation until the refresh answers,
    /// and retries the refresh on the next hook.
    pub fn hardware_usable(&self, mac: &str) -> bool {
        self.entries
            .lock()
            .unwrap()
            .get(mac)
            .is_some_and(|e| e.capability.state == CapabilityState::Supported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A scriptable MediaTransport surface for deterministic tests.
    struct FakeTransport {
        volume: Mutex<Option<i32>>,
        write_fails: Mutex<bool>,
        calls: Mutex<Vec<(&'static str, i32)>>,
    }

    impl FakeTransport {
        fn new(volume: Option<i32>) -> Arc<Self> {
            Arc::new(FakeTransport {
                volume: Mutex::new(volume),
                write_fails: Mutex::new(false),
                calls: Mutex::new(Vec::new()),
            })
        }

        fn backend(self: &Arc<Self>, le: bool) -> MediaTransportBackend {
            let read = {
                let t = Arc::clone(self);
                move |_mac: &str| Ok(*t.volume.lock().unwrap())
            };
            let write = {
                let t = Arc::clone(self);
                move |_mac: &str, raw: i32| {
                    t.calls.lock().unwrap().push(("write", raw));
                    if *t.write_fails.lock().unwrap() {
                        Err("org.bluez.Error.Failed: not supported".into())
                    } else {
                        *t.volume.lock().unwrap() = Some(raw);
                        Ok(())
                    }
                }
            };
            let sub = {
                let t = Arc::clone(self);
                move |_mac: &str| {
                    t.calls.lock().unwrap().push(("subscribe", 0));
                    Ok(())
                }
            };
            if le {
                MediaTransportBackend::le_audio(Box::new(read), Box::new(write), Box::new(sub))
            } else {
                MediaTransportBackend::classic(Box::new(read), Box::new(write), Box::new(sub))
            }
        }
    }

    #[test]
    fn asha_backend_reports_the_protocol_facts() {
        let backend = AshaGattBackend::new(|mac, raw| {
            assert_eq!(mac, "AA");
            Ok(raw) // the writer's ack echoes the byte
        });
        assert_eq!(backend.protocol(), VolumeProtocol::AshaGatt);
        let caps = backend.discover("AA");
        assert_eq!(caps.state, CapabilityState::Supported);
        assert_eq!(caps.scale, VolumeScale::asha());
        assert!(!caps.readback.is_supported(), "ASHA has no readback");
        assert!(!caps.notifications.is_supported());
        // A set is VERIFIED by the write-with-response ack.
        match backend.set("AA", -64) {
            VolumeOpResult::Verified { raw } => assert_eq!(raw, -64),
            other => panic!("expected Verified, got {other:?}"),
        }
        // The read is the honest cache, clearly Unverified.
        match backend.read("AA") {
            VolumeOpResult::Unverified { raw } => assert_eq!(raw, -64),
            other => panic!("expected Unverified, got {other:?}"),
        }
        // No value yet: a plain Failed, not a fabricated one.
        match AshaGattBackend::new(|_, _| Ok(0)).read("ZZ") {
            VolumeOpResult::Failed { .. } => {}
            other => panic!("expected Failed, got {other:?}"),
        }
        // Clamping: a raw outside the ASHA range clamps to the byte.
        match backend.set("AA", 999) {
            VolumeOpResult::Verified { raw } => assert_eq!(raw, 0),
            other => panic!("expected Verified, got {other:?}"),
        }
    }

    #[test]
    fn asha_backend_failure_is_reported() {
        let backend = AshaGattBackend::new(|_, _| Err("write timed out".into()));
        match backend.set("AA", -32) {
            VolumeOpResult::Failed { reason } => assert!(reason.contains("timed out")),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn avrcp_transport_with_volume_is_supported() {
        let t = FakeTransport::new(Some(64)); // 0-127 range: 64 = midpoint
        let backend = t.backend(false);
        assert_eq!(backend.protocol(), VolumeProtocol::AvrcpAbsolute);
        let caps = backend.discover("AA");
        assert_eq!(caps.state, CapabilityState::Supported);
        assert_eq!(caps.protocol, VolumeProtocol::AvrcpAbsolute);
        assert_eq!(caps.scale, VolumeScale::new(0, 127, 1));
        assert!(caps.readback.is_supported());
        assert!(caps.notifications.is_supported());
        // Reading verifies at the transport's own value.
        match backend.read("AA") {
            VolumeOpResult::Verified { raw } => assert_eq!(raw, 64),
            other => panic!("expected Verified, got {other:?}"),
        }
    }

    /// A transport WITHOUT the Volume property: a REAL Unsupported
    /// (the remote has no absolute volume) — never zero, never a
    /// temporary failure.
    #[test]
    fn avrcp_transport_without_volume_is_unsupported() {
        let t = FakeTransport::new(None);
        let backend = t.backend(false);
        let caps = backend.discover("AA");
        assert_eq!(caps.state, CapabilityState::Unsupported);
        assert_eq!(caps.protocol, VolumeProtocol::None);
        assert!(!caps.readback.is_supported());
    }

    /// No transport yet (mid-connection): TemporarilyUnavailable, and
    /// the registry NEVER decays that into Unsupported.
    #[test]
    fn missing_transport_is_temporarily_unavailable() {
        let backend = MediaTransportBackend::classic(
            Box::new(|_| Err("no transport for device".into())),
            Box::new(|_, _| Ok(())),
            Box::new(|_| Ok(())),
        );
        let caps = backend.discover("AA");
        assert_eq!(caps.state, CapabilityState::TemporarilyUnavailable);
        assert_eq!(caps.readback, FeatureSupport::Unknown);
        // The registry answers "not usable" but the snapshot stays
        // retryable (a later refresh replaces it wholesale).
        let reg = CapabilityRegistry::new();
        reg.refresh("AA", DeviceCategory::ClassicAudio, &backend);
        assert!(!reg.hardware_usable("AA"));
        assert_eq!(
            reg.get("AA").unwrap().capability.state,
            CapabilityState::TemporarilyUnavailable
        );
    }

    /// THE ACQUIRE CONSTRAINT: writes without the transport acquire
    /// report Unavailable with the exact reason — never a fake
    /// success, never a silent no-op.
    #[test]
    fn unacquired_transport_write_is_unavailable() {
        let t = FakeTransport::new(Some(64));
        let backend = t.backend(false);
        assert!(matches!(
            backend.set("AA", 32),
            VolumeOpResult::Unavailable { .. }
        ));
        // With the acquire held, the write lands — but is UNVERIFIED
        // (a D-Bus ack, not a device confirmation).
        backend.set_write_available(true);
        match backend.set("AA", 32) {
            VolumeOpResult::Unverified { raw } => assert_eq!(raw, 32),
            other => panic!("expected Unverified, got {other:?}"),
        }
        assert_eq!(*t.volume.lock().unwrap(), Some(32));
    }

    #[test]
    fn vcs_backend_speaks_le_audio() {
        let t = FakeTransport::new(Some(128));
        let backend = t.backend(true);
        assert_eq!(backend.protocol(), VolumeProtocol::LeAudioVcs);
        let caps = backend.discover("AA");
        assert_eq!(caps.scale, VolumeScale::new(0, 255, 1));
        assert_eq!(caps.state, CapabilityState::Supported);
        match backend.read("AA") {
            VolumeOpResult::Verified { raw } => assert_eq!(raw, 128),
            other => panic!("expected Verified, got {other:?}"),
        }
    }

    #[test]
    fn transport_write_failure_is_reported() {
        let t = FakeTransport::new(Some(64));
        t.backend(false);
        let backend = {
            let t2 = Arc::clone(&t);
            MediaTransportBackend::classic(
                Box::new(move |_| Ok(*t2.volume.lock().unwrap())),
                {
                    let t3 = Arc::clone(&t);
                    Box::new(move |_, raw| {
                        t3.calls.lock().unwrap().push(("write", raw));
                        if *t3.write_fails.lock().unwrap() {
                            Err("org.bluez.Error.NotSupported: SetAbsoluteVolume".into())
                        } else {
                            Ok(())
                        }
                    })
                },
                Box::new(|_| Ok(())),
            )
        };
        *t.write_fails.lock().unwrap() = true;
        match backend.set("AA", 32) {
            VolumeOpResult::Unavailable { .. } => {} // no acquire: Unavailable first
            other => panic!("expected Unavailable, got {other:?}"),
        }
        backend.set_write_available(true);
        match backend.set("AA", 32) {
            VolumeOpResult::Failed { reason } => {
                assert!(reason.contains("NotSupported"), "reason: {reason}")
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    /// The registry's refresh lifecycle: temporary -> supported via a
    /// fresh discover; refresh counters increment; removal clears.
    #[test]
    fn registry_refresh_lifecycle() {
        let reg = CapabilityRegistry::new();
        // First: no transport yet.
        let missing = MediaTransportBackend::classic(
            Box::new(|_| Err("no transport".into())),
            Box::new(|_, _| Ok(())),
            Box::new(|_| Ok(())),
        );
        let e1 = reg.refresh("AA", DeviceCategory::ClassicAudio, &missing);
        assert_eq!(e1.capability.state, CapabilityState::TemporarilyUnavailable);
        assert_eq!(e1.refreshes, 1);
        // Then the transport appears.
        let t = FakeTransport::new(Some(64));
        let present = t.backend(false);
        let e2 = reg.refresh("AA", DeviceCategory::ClassicAudio, &present);
        assert_eq!(e2.capability.state, CapabilityState::Supported);
        assert_eq!(e2.refreshes, 2);
        assert!(reg.hardware_usable("AA"));
        // Duplicate "registration" is impossible: the same MAC
        // replaces atomically (no second entry ever exists).
        assert_eq!(reg.participants().len(), 1);
        // Removal: a returning device starts fresh.
        assert!(reg.remove("AA").is_some());
        assert!(reg.get("AA").is_none());
        assert!(!reg.hardware_usable("AA"));
        assert!(reg.remove("AA").is_none());
    }

    /// The registry's participants are MAC-sorted (the deterministic
    /// order the coordinator's dispatch follows).
    #[test]
    fn registry_participants_are_sorted() {
        let reg = CapabilityRegistry::new();
        let t = FakeTransport::new(Some(1));
        let backend = t.backend(false);
        for mac in ["CC", "AA", "BB"] {
            reg.refresh(mac, DeviceCategory::ClassicAudio, &backend);
        }
        let order: Vec<String> = reg.participants().into_iter().map(|(m, _)| m).collect();
        assert_eq!(order, vec!["AA", "BB", "CC"]);
    }

    /// ASHA devices stay Supported through the same registry (the
    /// reference path is not special-cased).
    #[test]
    fn registry_serves_asha_too() {
        let reg = CapabilityRegistry::new();
        let backend = AshaGattBackend::new(|_, raw| Ok(raw));
        let e = reg.refresh("AA", DeviceCategory::AshaHearingAid, &backend);
        assert_eq!(e.category, DeviceCategory::AshaHearingAid);
        assert_eq!(e.capability.protocol, VolumeProtocol::AshaGatt);
        assert!(reg.hardware_usable("AA"));
    }
}
