// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GNOME-to-ASHA hardware volume bridge (AUDIO.OUTPUT_VOLUME_MODE
//! = `hardware` / `system` hardware phase).
//!
//! # What this module is
//!
//! The single translation and arbitration layer between the PipeWire
//! Props surface of the ASHA sink node and the manager's existing GATT
//! volume writer. It owns NO PipeWire objects and NO GATT client: the
//! native backend ([`crate::pw`]) delivers parsed Props, and the
//! application's [`VolumeBridgeDeps`] carries confirmed writes into the
//! existing `write_volume` retry engine. Every piece of state here is
//! plain data behind a mutex, deterministic and unit-testable without a
//! PipeWire daemon or BlueZ.
//!
//! # The volume scales
//!
//! * PipeWire `channelVolumes` / `softVolumes`: LINEAR amplitude per
//!   channel, 0.0 = silence, 1.0 = unity (no attenuation). GNOME's
//!   slider arrives through pipewire-pulse as this linear value after
//!   the cubic conversion (`0.5³ = 0.125` linear at the slider's 50%).
//! * ASHA volume: ONE signed byte per device, **-128..=0**, where 0 is
//!   the aid's base (maximum) gain and -128 is the minimum. This is the
//!   scale every existing surface uses — the GATT Volume
//!   characteristic write, the ACP Start payload, the sink's
//!   `VOLUME <i8>` stdin sync and the persisted `ASHA.SINK_VOLUME`.
//!
//! The bridge's ONE authoritative mapping ([`volume_mapping`]):
//! `linear = (byte + 128) / 128` — linear in amplitude, matching the
//! scale PipeWire stores. It is NOT a perceptual curve and NOT the
//! unsigned 0-255 scale; both directions round-trip exactly (see
//! [`volume_mapping::tests`]).
//!
//! # Echo suppression and the unity guard
//!
//! The same Props surface is used in both directions: GNOME's requests
//! arrive as Props, and the bridge PUBLISHES the confirmed volume back
//! as Props so GNOME/pavucontrol display what the aid acknowledged.
//! Comparing float values cannot distinguish a published echo from a
//! user request (WirePlumber may restore a value identical to ours, and
//! float equality is fragile). Instead every publish carries a
//! monotonic GENERATION: the bridge remembers the generation and the
//! exact channel-vector it last published. An incoming Props event is
//! OUR OWN ECHO if and only if its channel vector equals the one
//! published by the CURRENT generation ([`BridgeState::classify`]).
//! Anything else is a user request (or a stale event superseded before
//! publication) and flows to GATT.
//!
//! The UNITY GUARD: every Props pod this bridge publishes carries
//! `softVolumes = [1.0; N]` next to the hardware channelVolumes (the
//! documented meaning: channelVolumes is the effective volume which
//! "can result in a hardware volume and software volume", softVolumes
//! is "the volume applied in software"). With softVolumes present at
//! unity, SPA audioconvert's `set_volume` selects the soft set and the
//! channelmix never attenuates — the samples leaving the G.722 encoder
//! are never scaled. The guard is RE-ASSERTED (published again) whenever
//! an incoming event's soft volume is not unity: another actor
//! (WirePlumber restore, pavucontrol writing raw softVolumes) is
//! corrected safely, and because the corrective publish itself bumps
//! the generation, it cannot loop.
//!
//! # Concurrency
//!
//! All methods take `&self` and lock one [`std::sync::Mutex`]; nothing
//! here blocks (no PipeWire round trip, no D-Bus). The application
//! calls [`VolumeBridge::on_props`] from its event loop (off the
//! real-time audio thread and off the PipeWire loop thread) and
//! [`VolumeBridge::publish`] from the GATT completion path.

use asha_core::poison::PoisonPolicy;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// One observed Props event, reduced to what the bridge arbitrates on.
/// Self-contained (NOT the pipewire-feature pod parse) so the bridge's
/// logic builds and tests without libpipewire; the pipewire-enabled
/// app converts its parsed pods into this shape ([`From`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PropsObservation {
    /// The per-channel linear volumes (channelVolumes, or the scalar
    /// volume repeated).
    pub channel: Vec<f32>,
    /// The channelVolumes property carried the SPA HARDWARE flag
    /// (informational: the pulse layer maps it to its hw-volume
    /// semantics).
    pub hardware: bool,
    /// The mute flag (never conflated with volume here).
    pub muted: bool,
}

impl PropsObservation {
    /// The effective per-channel vector (empty when the event carried
    /// no volume at all).
    pub fn effective(&self) -> Vec<f32> {
        self.channel.clone()
    }
}

#[cfg(feature = "pipewire")]
impl From<&crate::pw_pod::ParsedVolumes> for PropsObservation {
    fn from(p: &crate::pw_pod::ParsedVolumes) -> Self {
        PropsObservation {
            channel: p.effective(),
            hardware: p.hardware,
            muted: p.muted,
        }
    }
}

/// The single authoritative linear <-> ASHA-byte mapping. Kept as a
/// module so both directions and the round trip live next to each
/// other, and so the application layer can import it without the rest
/// of the bridge.
pub mod volume_mapping {
    /// The ASHA volume byte's minimum (the aid's quietest setting).
    pub const BYTE_MIN: i8 = -128;
    /// The ASHA volume byte's maximum (the aid's base/maximum gain).
    pub const BYTE_MAX: i8 = 0;

    /// ASHA signed byte (-128..=0) to the PipeWire LINEAR amplitude
    /// (0.0..=1.0). Linear in amplitude: the aid's gain steps are
    /// treated as equal-amplitude steps, matching how the sink's own
    /// slider (the same -128..0 scale) has always behaved. Out-of-range
    /// bytes clamp.
    pub fn byte_to_linear(byte: i8) -> f32 {
        let b = byte.clamp(BYTE_MIN, BYTE_MAX) as f32;
        (b + 128.0) / 128.0
    }

    /// PipeWire LINEAR amplitude (clamped 0.0..=1.0) to the ASHA signed
    /// byte. 1.0 maps to the base gain (0); 0.0 to -128. Rounding is
    /// half-away-from-zero so the midpoints land consistently.
    pub fn linear_to_byte(linear: f32) -> i8 {
        let l = linear.clamp(0.0, 1.0);
        let scaled = l * 128.0;
        let byte = scaled.round() - 128.0;
        // round() of f32 in -128.0..=0.0 is integral; the clamp is a
        // belt-and-braces guard against NaN inputs (NaN clamps to 0.0
        // above, so this cannot trigger, but the mapping must NEVER
        // produce an out-of-range byte).
        byte.clamp(BYTE_MIN as f32, BYTE_MAX as f32) as i8
    }

    /// The full linear channel vector a confirmed byte publishes (all
    /// channels the node reports carry the same value: the aids share
    /// one volume).
    pub fn channel_vector(byte: i8, channels: usize) -> Vec<f32> {
        let linear = byte_to_linear(byte);
        vec![linear; channels.max(1)]
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn endpoints_map_exactly() {
            assert!((byte_to_linear(0) - 1.0).abs() < f32::EPSILON);
            assert!((byte_to_linear(-128) - 0.0).abs() < f32::EPSILON);
            assert_eq!(linear_to_byte(1.0), 0);
            assert_eq!(linear_to_byte(0.0), -128);
        }

        #[test]
        fn round_trip_every_byte() {
            for b in BYTE_MIN..=BYTE_MAX {
                let back = linear_to_byte(byte_to_linear(b));
                assert_eq!(back, b, "byte {b} did not round-trip");
            }
        }

        #[test]
        fn round_trip_every_quantized_linear() {
            // Every linear value that IS a byte image round-trips; a
            // linear between two byte images quantizes to the NEARER
            // one (ties up, because round() is half-away-from-zero on
            // the positive scaled value).
            let mut l = 0.0f32;
            while l <= 1.0 {
                let byte = linear_to_byte(l);
                let back = byte_to_linear(byte);
                // The quantized image is within half a step (1/128 in
                // linear = 0.0078125) of the input.
                assert!(
                    (back - l).abs() <= 1.0 / 128.0 + f32::EPSILON,
                    "linear {l} quantized to byte {byte} (image {back})"
                );
                l += 1.0 / 1024.0;
            }
        }

        #[test]
        fn clamping_is_total() {
            assert_eq!(linear_to_byte(7.5), 0);
            assert_eq!(linear_to_byte(-3.0), -128);
            assert!((byte_to_linear(127) - 1.0).abs() < f32::EPSILON);
            // NaN cannot produce an out-of-range byte.
            assert!([BYTE_MIN, BYTE_MAX].contains(&linear_to_byte(f32::NAN)));
        }

        #[test]
        fn midpoint_examples() {
            // The slider's 100% = byte 0; 0% = -128; a quarter of the
            // amplitude range = -96.
            assert_eq!(linear_to_byte(0.25), -96);
            assert_eq!(linear_to_byte(0.5), -64);
            assert!((byte_to_linear(-64) - 0.5).abs() < f32::EPSILON);
        }

        #[test]
        fn channel_vector_is_uniform() {
            assert_eq!(channel_vector(-64, 2), vec![0.5, 0.5]);
            assert_eq!(channel_vector(0, 1), vec![1.0]);
            // Zero channels requested still yields one entry (a scalar
            // fallback shape).
            assert_eq!(channel_vector(-128, 0), vec![0.0]);
        }
    }
}

/// The application-side surface the bridge observes through. Pure
/// OBSERVATION: the bridge arbitrates and classifies, it never writes
/// GATT itself — the host owns the dispatch path (and its threads).
pub trait VolumeBridgeDeps: Send + Sync {
    /// The connection generation of a device right now (monotonic per
    /// MAC; 0 = not connected). A completion carrying an older
    /// generation is stale by construction.
    fn connection_generation(&self, mac: &str) -> u64;

    /// Log one bridge line (level 0 = debug, 1 = info, 2 = warn).
    fn log(&self, level: u8, message: &str);
}

/// One device's arbitration state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceVolumeState {
    /// The byte most recently REQUESTED (user intent). Survives
    /// failures so a reconnect re-applies it.
    pub requested: i8,
    /// The operation IN FLIGHT: the request ID that issued it (see
    /// [`BridgeInner::next_request_id`]), the byte it carries and the
    /// connection generation it was issued under. None when idle.
    ///
    /// Identity is the (request_id, byte, generation) TRIPLE: a byte
    /// alone cannot establish it (request -32, then -64, then -32
    /// again would let the FIRST -32 completion match the THIRD
    /// request — the ABA race). The request ID is strictly monotonic
    /// per bridge, so an older operation can never match a newer one.
    pub pending: Option<PendingOp>,
    /// The byte the device last CONFIRMED (what PipeWire publishes).
    pub confirmed: i8,
    /// The number of consecutive failed requests for the CURRENT
    /// requested byte (reset by any confirmation or new request).
    pub failures: u32,
}

/// The identity of one in-flight hardware-volume operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingOp {
    /// The unique request ID (monotonic per bridge).
    pub request_id: u64,
    /// The volume byte the operation carries.
    pub byte: i8,
    /// The connection generation the write was issued under.
    pub generation: u64,
}

impl DeviceVolumeState {
    fn new(start: i8) -> Self {
        DeviceVolumeState {
            requested: start,
            pending: None,
            confirmed: start,
            failures: 0,
        }
    }
}

/// What one parsed Props event turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum PropsClassification {
    /// Our own published echo (the channel vector equals the current
    /// generation's publication). Nothing to do.
    Echo,
    /// A user/GNOME request: the linear maps to a NEW byte.
    Request { linear: f32, byte: i8 },
    /// A request whose byte equals the current confirmed byte (a
    /// no-op drag back to the same value, or WirePlumber restoring
    /// exactly what the aid already holds).
    NoopRequest { linear: f32, byte: i8 },
    /// The event carried a non-unity softVolumes (another actor trying
    /// to scale samples in software). The caller must re-publish the
    /// guard; the channel vector is still reported so the caller can
    /// decide whether it ALSO carries a new request.
    GuardViolation {
        linear: Option<f32>,
        byte: Option<i8>,
    },
    /// Not a Props event we act on (no volume property at all).
    Ignored,
}

/// The channel vector this generation published, for echo matching.
/// (The generation itself is the atomic counter on the bridge; the
/// channel vector is the echo key.)
#[derive(Debug, Clone)]
struct Published {
    channels: Vec<f32>,
}

/// The bridge's whole state. One instance per ASHA sink node (the
/// application owns it; typically exactly one).
pub struct VolumeBridge<D: VolumeBridgeDeps> {
    deps: D,
    state: Mutex<BridgeInner>,
    /// Monotonic publish generation. Atomic so the (lock-free) readers
    /// on hot paths can short-circuit.
    generation: AtomicU64,
}

struct BridgeInner {
    /// Per-device (MAC) arbitration state. BTreeMap: the dispatch
    /// order and every deterministic pick (agreement scan, fallback
    /// reads) are MAC-sorted, never HashMap-order.
    devices: BTreeMap<String, DeviceVolumeState>,
    /// The last publication (generation + exact channel vector).
    published: Option<Published>,
    /// Whether the unity guard is believed intact (softVolumes = 1.0).
    /// Set false by a GuardViolation, re-true by a re-publish.
    guard_intact: bool,
    /// Counters for instrumentation (the unity-gain proof).
    stats: BridgeStats,
    /// The next operation's request ID (strictly monotonic). Every
    /// dispatch (a request fan-out or a reconnect re-apply) draws one
    /// ID per device, so completions match the EXACT operation they
    /// belong to — never a same-byte predecessor (the ABA race).
    next_request_id: u64,
}

/// Instrumentation: the bridge's observable behavior counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BridgeStats {
    /// Props events classified as our own echo.
    pub echoes: u32,
    /// Events classified as user requests (dispatched to GATT).
    pub requests: u32,
    /// Requests whose byte equaled the confirmed value.
    pub noops: u32,
    /// Foreign soft-volume writes detected (guard violations).
    pub guard_violations: u32,
    /// Corrective guard publications issued.
    pub guard_republished: u32,
    /// Confirmed GATT completions applied (per device, summed).
    pub confirmations: u32,
    /// Failed GATT completions (retry engine exhausted).
    pub failures: u32,
    /// Stale completions dropped (generation mismatch).
    pub stale_completions: u32,
    /// Publications of confirmed volume to the Props surface.
    pub publications: u32,
}

impl<D: VolumeBridgeDeps> VolumeBridge<D> {
    /// Build the bridge for one sink node. `devices` seeds the per-MAC
    /// state with the last APPLIED volume byte each device holds (the
    /// persisted `ASHA.SINK_VOLUME` / the coordinator's last volume) —
    /// the confirmed baseline the first Props event is compared
    /// against.
    pub fn new(node: &str, deps: D, devices: &[(String, i8)]) -> Self {
        let mut map = BTreeMap::new();
        for (mac, start) in devices {
            map.insert(mac.clone(), DeviceVolumeState::new(*start));
        }
        deps.log(
            0,
            &format!(
                "[VOL-BRIDGE] arbitration bridge built for {node} ({} device(s))",
                map.len()
            ),
        );
        VolumeBridge {
            deps,
            state: Mutex::new(BridgeInner {
                devices: map,
                published: None,
                guard_intact: true,
                stats: BridgeStats::default(),
                next_request_id: 1,
            }),
            generation: AtomicU64::new(0),
        }
    }

    /// The current publish generation (instrumentation).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Register a device that joined AFTER construction (the second
    /// aid connecting mid-session). Idempotent: a MAC already present
    /// keeps its requested/confirmed state (no reset, no duplicate).
    /// `confirmed` seeds the newcomer's baseline — the byte the
    /// application last saw applied (the persisted ASHA.SINK_VOLUME);
    /// when the pair already agrees, the newcomer inherits the agreed
    /// value so the FIRST Props event classifies against it.
    ///
    /// Returns true when the device was actually added (false = it was
    /// already a participant). The application calls this from its
    /// DeviceReady hook — no bridge reconstruction, no watch restart.
    pub fn register_device(&self, mac: &str, confirmed: i8) -> bool {
        let mut st = self.state.lock_recover();
        if st.devices.contains_key(mac) {
            return false;
        }
        st.devices
            .insert(mac.to_owned(), DeviceVolumeState::new(confirmed));
        self.deps.log(
            1,
            &format!(
                "[VOL-BRIDGE] device {mac} joined the volume group (confirmed {confirmed}, \
                 {} participant(s))",
                st.devices.len()
            ),
        );
        true
    }

    /// Remove a device that left the group (disconnected for good /
    /// unpaired). Its in-flight pending operation is DROPPED — the
    /// completion will find no state and count as stale, exactly the
    /// isolation a dead participant needs. The remaining devices'
    /// state (requested/confirmed/pending) is untouched: one device
    /// leaving must never corrupt another's operation.
    ///
    /// Returns the removed device's state when it was a participant.
    pub fn remove_device(&self, mac: &str) -> Option<DeviceVolumeState> {
        let removed = self.state.lock_recover().devices.remove(mac);
        if removed.is_some() {
            self.deps.log(
                1,
                &format!("[VOL-BRIDGE] device {mac} left the volume group"),
            );
        }
        removed
    }

    /// The current participants (MAC-sorted; a read-model copy).
    pub fn participants(&self) -> Vec<String> {
        self.state.lock_recover().devices.keys().cloned().collect()
    }

    /// A snapshot of the instrumentation counters.
    pub fn stats(&self) -> BridgeStats {
        self.state.lock_recover().stats
    }

    /// One device's state (a copy) for the GUI/telemetry read model.
    pub fn device_state(&self, mac: &str) -> Option<DeviceVolumeState> {
        self.state.lock_recover().devices.get(mac).cloned()
    }

    /// ANY one device's state (deterministic: the lowest MAC key) —
    /// the host's fallback display value during a partial failure,
    /// when no agreement exists.
    pub fn device_state_any(&self) -> Option<DeviceVolumeState> {
        self.state
            .lock_recover()
            .devices
            .iter()
            .min_by(|a, b| a.0.cmp(b.0))
            .map(|(_, d)| d.clone())
    }

    /// The confirmed byte every device agrees on, when they all agree
    /// (the value PipeWire should display). When devices temporarily
    /// disagree the bridge reports the CONFIRMED majority is not
    /// fabricated: it reports None until reconciliation (the failed
    /// device re-applies the requested byte or a fresh request
    /// arrives). The Props surface meanwhile keeps the last published
    /// value — a stale-but-true display rather than a lie.
    pub fn agreed_confirmed(&self) -> Option<i8> {
        let st = self.state.lock_recover();
        let mut iter = st.devices.values();
        let first = iter.next()?.confirmed;
        if iter.all(|d| d.confirmed == first) {
            Some(first)
        } else {
            None
        }
    }

    /// Classify one parsed Props event. Pure: no dispatch, no
    /// publication — the caller ([`Self::on_props`]) combines this with
    /// the dispatch/publish steps, and tests assert the classification
    /// alone.
    pub fn classify(&self, parsed: &PropsObservation) -> PropsClassification {
        let mut st = self.state.lock_recover();
        let effective = parsed.effective();
        if effective.is_empty() {
            return PropsClassification::Ignored;
        }
        // The unity guard check comes FIRST: even our own echo with a
        // broken soft volume is a guard violation (it cannot happen —
        // we always publish softVolumes = 1.0 — so a non-unity soft
        // volume is by definition a foreign write).
        // ParsedVolumes does not carry softVolumes; the application
        // layer passes the parsed channel volumes and, separately,
        // whether the event carried non-unity soft volumes. See
        // [`Self::on_props`] — the soft-volume part of the guard is
        // checked there via the raw pod before this classification.
        let mean = effective.iter().sum::<f32>() / effective.len() as f32;
        // Echo: the exact channel vector of the current generation's
        // publication.
        if let Some(published) = &st.published {
            if published.channels == effective {
                st.stats.echoes += 1;
                return PropsClassification::Echo;
            }
        }
        let byte = volume_mapping::linear_to_byte(mean);
        let all_agree = st.devices.values().all(|d| d.confirmed == byte);
        if all_agree && !st.devices.is_empty() {
            st.stats.noops += 1;
            return PropsClassification::NoopRequest { linear: mean, byte };
        }
        st.stats.requests += 1;
        PropsClassification::Request { linear: mean, byte }
    }

    /// The full Props event handler: classify, then (for requests)
    /// record the requested byte and dispatch GATT writes to every
    /// connected device. `soft_volumes` is the softVolumes array the
    /// event carried (None = the property was absent; the adapter's
    /// default selection then falls back to channelVolumes — which the
    /// guard re-publish corrects only when hardware mode is active and
    /// the event did NOT come from us).
    ///
    /// Returns the actions the caller must perform:
    /// * `dispatch` — (MAC, byte, request ID) triples to send through
    ///   the GATT writer NOW (each on the application's async volume
    ///   path; the request ID rides along to the completion).
    /// * `republish_guard` — true when the unity guard must be
    ///   re-published (a foreign actor scaled softVolumes).
    pub fn on_props(
        &self,
        parsed: &PropsObservation,
        soft_volumes: Option<&[f32]>,
    ) -> BridgeActions {
        let mut actions = BridgeActions::default();
        // The unity-gain invariant is checked INDEPENDENTLY of the
        // echo classification: a foreign actor can scale softVolumes
        // while leaving channelVolumes exactly at our published
        // vector — the channel-vector echo match would classify the
        // event as our own echo, but the non-unity soft vector is
        // still a violation of the invariant the bridge must restore
        // (samples WOULD be attenuated in software). So: non-unity
        // softVolumes in ANY event = guard violation, echo or not.
        // The corrective publication cannot loop: it bumps the
        // generation and re-writes BOTH vectors, so the echo of the
        // correction carries unity soft volumes.
        let foreign_soft = match soft_volumes {
            Some(soft) if !soft.is_empty() => soft.iter().any(|v| (*v - 1.0).abs() > 1e-6),
            _ => false,
        };
        let classification = self.classify(parsed);
        if foreign_soft {
            let mut st = self.state.lock_recover();
            st.stats.guard_violations += 1;
            st.guard_intact = false;
            actions.republish_guard = true;
            self.deps.log(
                2,
                &format!(
                    "[VOL-BRIDGE] foreign software volume detected (softVolumes {:?}) — \
                     re-publishing the unity guard",
                    soft_volumes
                ),
            );
        }
        match classification {
            PropsClassification::Request { byte, .. } => {
                {
                    let mut st = self.state.lock_recover();
                    st.published.take(); // a request invalidates the echo match
                                         // Snapshot the connection generations BEFORE the
                                         // per-device loop (uniform lock ordering with
                                         // on_completion: the bridge lock is never held
                                         // across a connection_generation() read of the
                                         // host's lifecycle registry... except here, where
                                         // the generations must be read atomically with the
                                         // pending assignment. The host's
                                         // connection_generation is a leaf lookup (a mutex
                                         // on a plain map, never calling back into the
                                         // bridge), so this nesting is one-directional and
                                         // deadlock-free; the discipline is documented in
                                         // the module header.
                    let generations: Vec<(String, u64)> = st
                        .devices
                        .keys()
                        .map(|mac| {
                            let gen = self.deps.connection_generation(mac);
                            (mac.clone(), gen)
                        })
                        .collect();
                    for (mac, gen) in generations {
                        // Devices with NO connection (generation 0)
                        // are skipped: the write could never run, and
                        // their requested intent re-applies on
                        // reconnect.
                        if gen == 0 {
                            let st = &mut *st;
                            if let Some(dev) = st.devices.get_mut(&mac) {
                                dev.requested = byte;
                                dev.failures = 0;
                                dev.pending = None;
                            }
                            self.deps.log(
                                1,
                                &format!(
                                    "[VOL-BRIDGE] {mac} not connected — request {byte} \
                                     deferred to reconnect"
                                ),
                            );
                            continue;
                        }
                        let request_id = st.next_request_id;
                        st.next_request_id += 1;
                        let Some(dev) = st.devices.get_mut(&mac) else {
                            continue;
                        };
                        dev.requested = byte;
                        dev.failures = 0;
                        // Coalescing: an in-flight write for an older
                        // request is superseded — the pending match
                        // (request ID + byte + generation) drops the
                        // stale operation's result.
                        dev.pending = Some(PendingOp {
                            request_id,
                            byte,
                            generation: gen,
                        });
                        actions.dispatch.push((mac, byte, request_id));
                    }
                }
                self.deps.log(
                    1,
                    &format!(
                        "[VOL-BRIDGE] GNOME volume request -> ASHA byte {byte}, dispatching \
                         to {} device(s)",
                        actions.dispatch.len()
                    ),
                );
            }
            PropsClassification::NoopRequest { byte, .. } => {
                self.deps.log(
                    0,
                    &format!("[VOL-BRIDGE] volume request {byte} equals confirmed — no-op"),
                );
            }
            PropsClassification::GuardViolation { .. } => {
                // classify() never returns this today (the guard is
                // handled above); kept for API completeness.
            }
            PropsClassification::Echo => {
                self.deps
                    .log(0, "[VOL-BRIDGE] Props echo of our own publication ignored");
            }
            PropsClassification::Ignored => {}
        }
        actions
    }

    /// A dispatched GATT write completed. `request_id` and
    /// `issued_generation` are the operation identity the DISPATCH
    /// carried (see [`BridgeActions::dispatch`]); the completion is
    /// accepted if and only if it matches the device's CURRENT pending
    /// operation exactly (same request ID, same byte, same connection
    /// generation) — a byte alone never establishes identity (the ABA
    /// race), and a completion from a dead connection or a superseded
    /// request has ZERO side effects: no confirmed change, no
    /// publication, no pending modification.
    ///
    /// Returns the byte to PUBLISH when the publication should advance
    /// (all devices confirmed the same byte), else None. A return of
    /// Some(_) is ALSO the dual-aid agreement signal: the application
    /// feeds its shared volume state (VolumeSync) only on it.
    pub fn on_completion(
        &self,
        mac: &str,
        request_id: u64,
        issued_generation: u64,
        confirmed: bool,
        byte: i8,
    ) -> Option<i8> {
        let now_gen = self.deps.connection_generation(mac);
        let mut publish = None;
        let mut stale = false;
        let mut failed_group = 0u32;
        {
            let mut st = self.state.lock_recover();
            let Some(dev) = st.devices.get_mut(mac) else {
                st.stats.stale_completions += 1;
                return None;
            };
            // The EXACT operation identity must match. A completion is
            // accepted only when it is the CURRENT pending operation:
            // same request ID (not a superseded predecessor carrying
            // the same byte) AND still issued under the CURRENT
            // connection generation (not a dead connection's write).
            let matches_pending = dev.pending.is_some_and(|op| {
                op.request_id == request_id && op.byte == byte && op.generation == now_gen
            });
            if !matches_pending {
                // A stale completion NEVER touches the pending state:
                // the pending may belong to a NEWER request or a NEWER
                // connection (the reconnect re-apply), and clearing it
                // would destroy that operation's completion matching.
                // Counted and dropped with zero side effects.
                st.stats.stale_completions += 1;
                stale = true;
            } else if confirmed {
                dev.pending = None;
                dev.confirmed = byte;
                dev.failures = 0;
                st.stats.confirmations += 1;
                publish = {
                    let mut iter = st.devices.values();
                    let first = iter.next().map(|d| d.confirmed);
                    match first {
                        Some(first) if iter.all(|d| d.confirmed == first) => Some(first),
                        _ => None,
                    }
                };
            } else {
                dev.pending = None;
                dev.failures += 1;
                failed_group = dev.failures;
                st.stats.failures += 1;
            }
        }
        if stale {
            self.deps.log(
                1,
                &format!(
                    "[VOL-BRIDGE] stale volume completion for {mac} dropped (request \
                     {request_id}, byte {byte}, write generation {issued_generation}, now \
                     {now_gen}) — no side effects"
                ),
            );
        } else if failed_group > 0 {
            self.deps.log(
                2,
                &format!(
                    "[VOL-BRIDGE] volume write to {mac} FAILED (byte {byte}, attempt \
                     group #{failed_group}) — display keeps the last confirmed value"
                ),
            );
        }
        publish
    }

    /// Publish the confirmed byte to the Props surface: returns the
    /// channel vector + soft vector the caller must write through the
    /// native backend, and bumps the generation (the next echo of this
    /// publication is recognized exactly).
    pub fn publish(&self, byte: i8, channels: usize) -> Publication {
        let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let channel = volume_mapping::channel_vector(byte, channels);
        {
            let mut st = self.state.lock_recover();
            st.published = Some(Published {
                channels: channel.clone(),
            });
            st.guard_intact = true;
            st.stats.publications += 1;
        }
        Publication {
            generation: gen,
            channel_volumes: channel,
            soft_volumes: vec![1.0; channels.max(1)],
            byte,
        }
    }

    /// Re-assert the unity guard after node creation, PipeWire
    /// restart, or sink recreation: publishes the CURRENT confirmed
    /// volume with softVolumes = unity, with a fresh generation.
    /// The byte is the deterministic pick: the lowest-MAC device's
    /// confirmed value (BTreeMap order — never fabricated; during a
    /// disagreement this publishes a value at least one device truly
    /// holds, and the display stays stale-but-true until the failed
    /// device re-applies its requested byte).
    pub fn republish_guard(&self, channels: usize) -> Publication {
        let byte = self
            .state
            .lock_recover()
            .devices
            .values()
            .next()
            .map(|d| d.confirmed)
            .unwrap_or(0);
        let pubn = self.publish(byte, channels);
        self.state.lock_recover().stats.guard_republished += 1;
        self.deps.log(
            1,
            &format!(
                "[VOL-BRIDGE] unity guard re-published (generation {}, byte {byte})",
                pubn.generation
            ),
        );
        pubn
    }

    /// A device reconnected: re-apply the requested byte (the
    /// existing post-connect re-assert discipline) as a FRESH
    /// operation under the NEW connection generation. Returns the
    /// (MAC, byte, request ID) to dispatch, or None when the device
    /// was never seen. The fresh request ID means a completion from
    /// the PREVIOUS connection (still in flight) can never match the
    /// re-apply — it arrives stale and is dropped without touching
    /// this operation's pending state.
    pub fn on_reconnect(&self, mac: &str) -> Option<(String, i8, u64)> {
        let mut st = self.state.lock_recover();
        let gen = self.deps.connection_generation(mac);
        if !st.devices.contains_key(mac) {
            return None;
        }
        let request_id = st.next_request_id;
        st.next_request_id += 1;
        let dev = st.devices.get_mut(mac)?;
        let byte = dev.requested;
        dev.pending = Some(PendingOp {
            request_id,
            byte,
            generation: gen,
        });
        Some((mac.to_owned(), byte, request_id))
    }

    /// Whether the guard is currently believed intact (instrumentation
    /// for the unity-gain proof: `guard_violations` and this flag
    /// together show the invariant's history).
    pub fn guard_intact(&self) -> bool {
        self.state.lock_recover().guard_intact
    }
}

/// What [`VolumeBridge::on_props`] tells the caller to do.
#[derive(Debug, Default)]
pub struct BridgeActions {
    /// (MAC, byte, request ID) GATT writes to dispatch now, through
    /// the existing retrying writer, off this thread. The request ID
    /// is the operation identity: the worker thread passes it back
    /// through the completion, and only the exact match is accepted.
    pub dispatch: Vec<(String, i8, u64)>,
    /// The unity guard must be re-published (a foreign soft-volume
    /// write was detected).
    pub republish_guard: bool,
}

/// One publication to the Props surface.
#[derive(Debug, Clone, PartialEq)]
pub struct Publication {
    /// The generation this publication belongs to (echo matching).
    pub generation: u64,
    /// channelVolumes: the confirmed hardware volume, LINEAR.
    pub channel_volumes: Vec<f32>,
    /// softVolumes: UNITY — the software gain the DSP must apply.
    pub soft_volumes: Vec<f32>,
    /// The confirmed ASHA byte the vectors represent.
    pub byte: i8,
}

#[cfg(test)]
mod tests;
