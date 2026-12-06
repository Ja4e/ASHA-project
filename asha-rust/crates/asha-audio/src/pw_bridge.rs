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
        let mut st = self.state.lock().unwrap();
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
        let removed = self.state.lock().unwrap().devices.remove(mac);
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
        self.state.lock().unwrap().devices.keys().cloned().collect()
    }

    /// A snapshot of the instrumentation counters.
    pub fn stats(&self) -> BridgeStats {
        self.state.lock().unwrap().stats
    }

    /// One device's state (a copy) for the GUI/telemetry read model.
    pub fn device_state(&self, mac: &str) -> Option<DeviceVolumeState> {
        self.state.lock().unwrap().devices.get(mac).cloned()
    }

    /// ANY one device's state (deterministic: the lowest MAC key) —
    /// the host's fallback display value during a partial failure,
    /// when no agreement exists.
    pub fn device_state_any(&self) -> Option<DeviceVolumeState> {
        self.state
            .lock()
            .unwrap()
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
        let st = self.state.lock().unwrap();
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
        let mut st = self.state.lock().unwrap();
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
            let mut st = self.state.lock().unwrap();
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
                    let mut st = self.state.lock().unwrap();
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
                        let dev = st.devices.get_mut(&mac).expect("keys snapshot above");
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
            let mut st = self.state.lock().unwrap();
            if !st.devices.contains_key(mac) {
                st.stats.stale_completions += 1;
                return None;
            }
            let dev = st.devices.get_mut(mac).expect("checked above");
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
            let mut st = self.state.lock().unwrap();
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
            .lock()
            .unwrap()
            .devices
            .values()
            .next()
            .map(|d| d.confirmed)
            .unwrap_or(0);
        let pubn = self.publish(byte, channels);
        self.state.lock().unwrap().stats.guard_republished += 1;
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
        let mut st = self.state.lock().unwrap();
        let gen = self.deps.connection_generation(mac);
        if !st.devices.contains_key(mac) {
            return None;
        }
        let request_id = st.next_request_id;
        st.next_request_id += 1;
        let dev = st.devices.get_mut(mac).expect("checked above");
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
        self.state.lock().unwrap().guard_intact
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
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64 as Gen;
    use std::sync::Arc;
    use std::sync::Mutex as StdMutex;

    /// Deterministic deps: recorded writes, scriptable confirmations,
    /// per-MAC connection generations.
    struct FakeDeps {
        #[allow(dead_code)]
        writes: StdMutex<Vec<(String, i8)>>,
        generations: StdMutex<HashMap<String, u64>>,
        logs: StdMutex<Vec<(u8, String)>>,
        next_gen: Gen,
    }

    impl FakeDeps {
        fn new() -> Self {
            FakeDeps {
                writes: StdMutex::new(Vec::new()),
                generations: StdMutex::new(HashMap::new()),
                logs: StdMutex::new(Vec::new()),
                next_gen: Gen::new(1),
            }
        }

        fn connect(&self, mac: &str) -> u64 {
            let g = self.next_gen.fetch_add(1, Ordering::SeqCst);
            self.generations.lock().unwrap().insert(mac.to_owned(), g);
            g
        }

        #[allow(dead_code)]
        fn writes(&self) -> Vec<(String, i8)> {
            self.writes.lock().unwrap().clone()
        }
    }

    impl VolumeBridgeDeps for FakeDeps {
        fn connection_generation(&self, mac: &str) -> u64 {
            self.generations
                .lock()
                .unwrap()
                .get(mac)
                .copied()
                .unwrap_or(0)
        }
        fn log(&self, level: u8, message: &str) {
            self.logs.lock().unwrap().push((level, message.to_owned()));
        }
    }

    fn parsed(channel: Vec<f32>) -> PropsObservation {
        PropsObservation {
            channel,
            hardware: false,
            muted: false,
        }
    }

    fn bridge() -> (VolumeBridge<FakeDepsHandle>, Arc<FakeDeps>) {
        let deps = Arc::new(FakeDeps::new());
        deps.connect("AA");
        deps.connect("BB");
        let b = VolumeBridge::new(
            "asha_combined",
            FakeDepsHandle(deps.clone()),
            &[("AA".into(), -64), ("BB".into(), -64)],
        );
        (b, deps)
    }

    // A tiny adapter so the tests can share one FakeDeps between the
    // bridge and the assertions (the bridge takes ownership).
    struct FakeDepsHandle(Arc<FakeDeps>);
    impl VolumeBridgeDeps for FakeDepsHandle {
        fn connection_generation(&self, mac: &str) -> u64 {
            self.0.connection_generation(mac)
        }
        fn log(&self, level: u8, message: &str) {
            self.0.log(level, message)
        }
    }

    #[test]
    fn echo_of_publication_is_ignored() {
        let (b, _deps) = bridge();
        let publication = b.publish(-64, 2);
        // The exact channel vector we published comes back as a Props
        // event: it is an echo, nothing is dispatched.
        let actions = b.on_props(
            &parsed(publication.channel_volumes.clone()),
            Some(&publication.soft_volumes),
        );
        assert!(actions.dispatch.is_empty());
        assert!(!actions.republish_guard);
        assert_eq!(b.stats().echoes, 1);
        assert_eq!(b.stats().requests, 0);
    }

    #[test]
    fn user_request_dispatches_to_all_devices() {
        let (b, _deps) = bridge();
        // GNOME sets ~43.75% linear -> byte -72 (0.4375*128-128 = -72).
        let actions = b.on_props(&parsed(vec![0.4375, 0.4375]), None);
        // MAC-sorted deterministic order (BTreeMap), one DISTINCT
        // request ID per device.
        assert_eq!(actions.dispatch.len(), 2);
        let (mac_a, byte_a, id_a) = &actions.dispatch[0];
        let (mac_b, byte_b, id_b) = &actions.dispatch[1];
        assert_eq!((mac_a.as_str(), *byte_a), ("AA", -72));
        assert_eq!((mac_b.as_str(), *byte_b), ("BB", -72));
        assert_ne!(id_a, id_b, "each device's write carries its own request ID");
        // The bridge ARBITRATES: the host performs the writes, so no
        // deps method fired during classification (the trait has no
        // write surface at all).
        assert_eq!(b.stats().requests, 1);
    }

    /// THE DUAL-AID PROOF (the combined-topology contract): ONE
    /// request on the combined surface must move BOTH aids' hardware
    /// volume in the SAME dispatch. The bridge's device set is
    /// topology-independent; the surface only names the watched node.
    #[test]
    fn one_combined_surface_request_controls_both_aids_simultaneously() {
        let (b, deps) = bridge();
        // The combined surface publishes its prior display state first
        // (0.5 linear = byte -64): the watch on the combined node
        // starts from a KNOWN value.
        let _publication = b.publish(-64, 2);
        // ONE GNOME request on the combined surface: 0.6875 linear
        // -> byte -40.
        let actions = b.on_props(&parsed(vec![0.6875, 0.6875]), Some(&[1.0, 1.0]));
        // BOTH aids dispatched the SAME byte in ONE dispatch batch
        // (MAC-sorted, each with its own request ID).
        assert_eq!(actions.dispatch.len(), 2);
        assert_eq!(actions.dispatch[0].0, "AA");
        assert_eq!(actions.dispatch[1].0, "BB");
        assert!(
            actions.dispatch.iter().all(|(_, byte, _)| *byte == -40),
            "one slider request must fan out to both aids simultaneously"
        );
        // Both devices' requested state advanced together.
        assert_eq!(b.device_state("AA").unwrap().requested, -40);
        assert_eq!(b.device_state("BB").unwrap().requested, -40);
        // Both completions land -> agreed publication (both aids
        // CONFIRMED -40: the "both hardware volumes moved" outcome).
        // Each completion carries ITS device's request ID.
        let (_, _, id_a) = actions.dispatch[0].clone();
        let (_, _, id_b) = actions.dispatch[1].clone();
        let gen_a = deps.connection_generation("AA");
        let gen_b = deps.connection_generation("BB");
        assert_eq!(b.on_completion("AA", id_a, gen_a, true, -40), None);
        assert_eq!(
            b.on_completion("BB", id_b, gen_b, true, -40),
            Some(-40),
            "both aids confirmed: the agreed volume publishes"
        );
    }

    /// A topology transition restarts the HOST's watch on a different
    /// surface name, but the arbitration state (requested/confirmed
    /// per device) is topology-independent and survives: the new
    /// surface's first publication is the LAST AGREED volume, and a
    /// fresh request on the new surface still fans to both aids.
    #[test]
    fn topology_restart_preserves_dual_device_state() {
        let (b, deps) = bridge();
        // Establish an agreed volume on the DIRECT surface.
        let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // byte -32
        let (id_a, id_b) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
        let gen_a = deps.connection_generation("AA");
        let gen_b = deps.connection_generation("BB");
        assert_eq!(b.on_completion("AA", id_a, gen_a, true, -32), None);
        assert_eq!(b.on_completion("BB", id_b, gen_b, true, -32), Some(-32));
        // The host restarts its watch on the COMBINED surface: a NEW
        // bridge instance seeded with the SAME per-device confirmed
        // bytes (exactly what hw_volume_ensure constructs on a
        // topology change).
        let seeds: Vec<(String, i8)> = ["AA", "BB"]
            .into_iter()
            .map(|mac| (mac.to_owned(), b.device_state(mac).unwrap().confirmed))
            .collect();
        let deps2 = Arc::new(FakeDeps::new());
        deps2.connect("AA");
        deps2.connect("BB");
        let b2 = VolumeBridge::new("combined_asha", FakeDepsHandle(deps2), &seeds);
        // The new surface's initial publication is the agreed byte.
        let p = b2.publish(-32, 2);
        assert_eq!(p.byte, -32);
        // A fresh GNOME request on the COMBINED surface still fans out
        // to BOTH aids with the same byte (MAC-sorted — the exact,
        // deterministic dispatch order).
        let actions = b2.on_props(&parsed(vec![0.5, 0.5]), None); // byte -64
        assert_eq!(actions.dispatch.len(), 2);
        assert_eq!(actions.dispatch[0].0, "AA");
        assert_eq!(actions.dispatch[0].1, -64);
        assert_eq!(actions.dispatch[1].0, "BB");
        assert_eq!(actions.dispatch[1].1, -64);
        // The prior surface's echo does not leak into the new one.
        assert!(b2
            .on_props(&parsed(p.channel_volumes.clone()), Some(&p.soft_volumes))
            .dispatch
            .is_empty());
    }

    #[test]
    fn noop_request_when_byte_equals_confirmed() {
        let (b, _deps) = bridge();
        // Confirmed starts at -64; linear 0.5 is exactly byte -64.
        let actions = b.on_props(&parsed(vec![0.5, 0.5]), None);
        assert!(actions.dispatch.is_empty());
        assert_eq!(b.stats().noops, 1);
    }

    #[test]
    fn completion_publishes_only_when_all_devices_agree() {
        let (b, deps) = bridge();
        let dispatched = b.on_props(&parsed(vec![0.25, 0.25]), None); // byte -96
        let (id_a, id_b) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
        // Only AA confirms: no agreed publication yet.
        assert_eq!(
            b.on_completion("AA", id_a, deps.connection_generation("AA"), true, -96),
            None
        );
        assert_eq!(b.agreed_confirmed(), None);
        // BB confirms: agreement reached.
        assert_eq!(
            b.on_completion("BB", id_b, deps.connection_generation("BB"), true, -96),
            Some(-96)
        );
        assert_eq!(b.agreed_confirmed(), Some(-96));
    }

    #[test]
    fn failed_completion_keeps_display_and_counts() {
        let (b, deps) = bridge();
        let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // byte -32
        let (mac, _, id) = dispatched.dispatch[0].clone();
        let gen = deps.connection_generation(&mac);
        assert_eq!(b.on_completion(&mac, id, gen, false, -32), None);
        assert_eq!(b.stats().failures, 1);
        // The confirmed value did NOT change.
        assert_eq!(b.device_state(&mac).unwrap().confirmed, -64);
    }

    #[test]
    fn stale_generation_completion_is_dropped() {
        let (b, deps) = bridge();
        let old_gen = deps.connection_generation("AA");
        let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // byte -32
        let id = dispatched.dispatch[0].2;
        // The device reconnects mid-write: a NEW generation.
        let _new = deps.connect("AA");
        // The OLD connection's completion (even a successful one) is
        // stale: dropped with zero side effects, and the NEW
        // connection's pending (the reconnect re-apply below) is
        // untouched.
        let reapply = b.on_reconnect("AA").expect("re-apply dispatched");
        assert_eq!(
            b.on_completion("AA", id, old_gen, true, -32),
            None,
            "a dead connection's completion must never publish"
        );
        assert_eq!(b.stats().stale_completions, 1);
        assert_eq!(b.device_state("AA").unwrap().confirmed, -64);
        // The reconnect re-apply's pending SURVIVED the stale completion.
        assert_eq!(
            b.device_state("AA")
                .unwrap()
                .pending
                .map(|op| op.request_id),
            Some(reapply.2),
            "a stale completion must not erase a newer pending operation"
        );
    }

    /// THE ABA PROOF: request -32, then -64, then -32 again. The FIRST
    /// -32 operation's completion must NOT match the THIRD operation
    /// (same byte, different request ID) — the byte alone never
    /// establishes identity.
    #[test]
    fn aba_same_byte_completion_matches_only_its_own_request() {
        let (b, deps) = bridge();
        let gen = deps.connection_generation("AA");
        // Request A: byte -32.
        let dispatch_a = b.on_props(&parsed(vec![0.75, 0.75]), None);
        let id_a = dispatch_a.dispatch[0].2;
        assert_eq!(dispatch_a.dispatch[0].1, -32);
        // Request B supersedes: byte -16.
        let dispatch_b = b.on_props(&parsed(vec![0.875, 0.875]), None);
        let id_b = dispatch_b.dispatch[0].2;
        assert_eq!(dispatch_b.dispatch[0].1, -16);
        // Request A again: byte -32, a NEW request ID.
        let dispatch_a2 = b.on_props(&parsed(vec![0.75, 0.75]), None);
        let id_a2 = dispatch_a2.dispatch[0].2;
        assert_eq!(dispatch_a2.dispatch[0].1, -32);
        assert_ne!(id_a, id_a2, "the same byte re-requested gets a fresh ID");
        // The FIRST A's completion arrives: it must be dropped (it is
        // not the current pending operation — the current one is A2).
        assert_eq!(
            b.on_completion("AA", id_a, gen, true, -32),
            None,
            "the ABA completion must not match the newer same-byte request"
        );
        assert_eq!(b.stats().stale_completions, 1);
        // B's completion is stale too (A2 superseded it).
        assert_eq!(b.on_completion("AA", id_b, gen, true, -16), None);
        assert_eq!(b.stats().stale_completions, 2);
        // Only A2's completion lands — and it publishes only when the
        // OTHER device also confirms -32 (which it never requested:
        // BB still holds -64 confirmed, so no publication).
        assert_eq!(b.on_completion("AA", id_a2, gen, true, -32), None);
        assert_eq!(b.device_state("AA").unwrap().confirmed, -32);
        // The stale completions NEVER changed confirmed through B:
        assert_eq!(b.stats().confirmations, 1);
    }

    #[test]
    fn superseded_byte_completion_is_dropped() {
        let (b, deps) = bridge();
        let gen = deps.connection_generation("AA");
        let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32 dispatched
        let id_old = dispatched.dispatch[0].2;
        // The user drags on before the write lands: -16 requested.
        let dispatched2 = b.on_props(&parsed(vec![0.875, 0.875]), None);
        let (id_new_a, id_new_b) = (dispatched2.dispatch[0].2, dispatched2.dispatch[1].2);
        // The OLD byte's completion arrives: dropped.
        assert_eq!(b.on_completion("AA", id_old, gen, true, -32), None);
        assert_eq!(b.stats().stale_completions, 1);
        // The NEW byte's completions land — but publication waits for
        // BOTH devices (dual-aid: one confirmation is not agreement).
        assert_eq!(b.on_completion("AA", id_new_a, gen, true, -16), None);
        assert_eq!(
            b.on_completion("BB", id_new_b, deps.connection_generation("BB"), true, -16),
            Some(-16)
        );
    }

    /// THE RECONNECT-DURING-WRITE PROOF: a stale (dead-connection)
    /// completion arrives AFTER the reconnect re-apply scheduled a new
    /// write. The new operation's pending must survive; its own
    /// completion then lands cleanly.
    #[test]
    fn stale_completion_never_erases_newer_pending_after_reconnect() {
        let (b, deps) = bridge();
        // Request -32 under generation 1.
        let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None);
        let (id_old, gen_old) = (dispatched.dispatch[0].2, deps.connection_generation("AA"));
        // The device drops and reconnects: generation 2, the reconnect
        // path schedules the re-apply of the REQUESTED byte.
        deps.connect("AA"); // -> generation 2
        let (mac, byte, id_new) = b.on_reconnect("AA").expect("re-apply dispatched");
        assert_eq!((mac.as_str(), byte), ("AA", -32));
        let gen_new = deps.connection_generation("AA");
        assert_ne!(gen_old, gen_new);
        // The OLD write's completion arrives now (out of order): it is
        // stale (its generation is dead AND its request ID is not the
        // current pending) — dropped WITHOUT erasing the re-apply.
        assert_eq!(b.on_completion("AA", id_old, gen_old, true, -32), None);
        assert_eq!(b.stats().stale_completions, 1);
        assert_eq!(
            b.device_state("AA").unwrap().pending,
            Some(PendingOp {
                request_id: id_new,
                byte: -32,
                generation: gen_new
            }),
            "the newer operation's pending survived the stale completion"
        );
        // The NEW operation's completion lands: AA confirmed, and the
        // publication waits for BB (which was never dispatched for
        // this request — the re-apply is per-device).
        assert_eq!(b.on_completion("AA", id_new, gen_new, true, -32), None);
        assert_eq!(b.device_state("AA").unwrap().confirmed, -32);
        assert_eq!(b.device_state("AA").unwrap().pending, None);
    }

    /// THE DYNAMIC-REGISTRATION PROOF: the second aid connects AFTER
    /// the bridge started. register_device adds it without
    /// reconstruction; a subsequent request fans out to BOTH; the
    /// newcomer's state joins the agreement discipline.
    #[test]
    fn late_joining_device_becomes_a_participant() {
        let deps = Arc::new(FakeDeps::new());
        deps.connect("AA");
        // The bridge starts with ONE aid (AA only, confirmed -64).
        let b = VolumeBridge::new(
            "asha_ab",
            FakeDepsHandle(deps.clone()),
            &[("AA".into(), -64)],
        );
        // One request while single: dispatches to AA only, publishes
        // on its sole confirmation (a single-device group's agreement
        // is its one member's confirmation).
        let d1 = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32
        assert_eq!(d1.dispatch.len(), 1);
        assert_eq!(d1.dispatch[0].0, "AA");
        assert_eq!(
            b.on_completion(
                "AA",
                d1.dispatch[0].2,
                deps.connection_generation("AA"),
                true,
                -32
            ),
            Some(-32),
            "single-device agreement is the one device's confirmation"
        );
        // The second aid joins mid-session.
        deps.connect("BB");
        assert!(b.register_device("BB", -32));
        assert_eq!(b.participants(), vec!["AA".to_owned(), "BB".to_owned()]);
        // Idempotent: re-registering is a no-op that PRESERVES state.
        assert!(!b.register_device("BB", -64));
        assert_eq!(b.device_state("BB").unwrap().confirmed, -32);
        // A fresh request now fans out to BOTH, and the publication
        // waits for BOTH confirmations.
        let d2 = b.on_props(&parsed(vec![0.5, 0.5]), None); // -64
        assert_eq!(d2.dispatch.len(), 2);
        assert_eq!(d2.dispatch[0].0, "AA");
        assert_eq!(d2.dispatch[1].0, "BB");
        assert_eq!(
            b.on_completion(
                "AA",
                d2.dispatch[0].2,
                deps.connection_generation("AA"),
                true,
                -64
            ),
            None,
            "one of two confirmations is not agreement"
        );
        assert_eq!(
            b.on_completion(
                "BB",
                d2.dispatch[1].2,
                deps.connection_generation("BB"),
                true,
                -64
            ),
            Some(-64)
        );
        assert_eq!(b.agreed_confirmed(), Some(-64));
    }

    /// A departing device's in-flight completion finds no state (it is
    /// stale by construction) and the REMAINING device's operations
    /// are untouched.
    #[test]
    fn removed_device_completion_is_stale_and_survivors_untouched() {
        let (b, deps) = bridge();
        let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32 to both
        let (id_aa, id_bb) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
        // BB leaves before its write lands.
        let removed = b.remove_device("BB").expect("BB was a participant");
        assert_eq!(removed.requested, -32);
        // BB's late completion: no state -> stale, zero side effects.
        assert_eq!(
            b.on_completion("BB", id_bb, deps.connection_generation("BB"), true, -32),
            None
        );
        assert_eq!(b.stats().stale_completions, 1);
        // AA's operation survived; its confirmation now publishes
        // alone (the group shrank to one member).
        assert_eq!(
            b.on_completion("AA", id_aa, deps.connection_generation("AA"), true, -32),
            Some(-32)
        );
    }

    #[test]
    fn reconnect_reapplies_requested_byte() {
        let (b, deps) = bridge();
        let _ = b.on_props(&parsed(vec![0.25, 0.25]), None); // requested -96
        let _ = deps.connect("AA"); // reconnect: new generation
        let dispatched = b.on_reconnect("AA");
        assert_eq!(
            dispatched,
            Some(("AA".into(), -96, dispatched.as_ref().unwrap().2))
        );
    }

    #[test]
    fn guard_violation_triggers_republish() {
        let (b, _deps) = bridge();
        let _ = b.publish(-64, 2);
        // A foreign actor writes softVolumes 0.5 with channelVolumes 1.0.
        let actions = b.on_props(&parsed(vec![1.0, 1.0]), Some(&[0.5, 0.5]));
        assert!(actions.republish_guard);
        assert!(!b.guard_intact());
        let fixed = b.republish_guard(2);
        assert!(fixed.soft_volumes.iter().all(|v| (*v - 1.0).abs() < 1e-6));
        assert_eq!(b.stats().guard_republished, 1);
        assert!(b.guard_intact());
    }

    /// THE ECHO-HOLE GUARD PROOF: a foreign actor changes softVolumes
    /// while leaving channelVolumes EXACTLY at our published vector.
    /// The event classifies as an ECHO (the channel vector matches),
    /// but the non-unity soft vector is STILL a guard violation — the
    /// invariant check is independent of the echo classification.
    #[test]
    fn echo_with_foreign_soft_volume_is_still_a_guard_violation() {
        let (b, _deps) = bridge();
        let publication = b.publish(-64, 2);
        // channelVolumes unchanged (our exact published vector),
        // softVolumes scaled to 0.5 by a foreign actor.
        let actions = b.on_props(
            &parsed(publication.channel_volumes.clone()),
            Some(&[0.5, 0.5]),
        );
        assert!(
            actions.republish_guard,
            "a non-unity soft vector must trip the guard even when the channel \
             vector matches our own publication"
        );
        assert_eq!(b.stats().guard_violations, 1);
        // And it is STILL an echo on the channel-vector side: no GATT
        // dispatch (the channel volume did not change — only the
        // software gain did).
        assert!(actions.dispatch.is_empty());
        assert_eq!(b.stats().echoes, 1);
        // The corrective publication restores BOTH vectors at once.
        let fixed = b.republish_guard(2);
        assert!(fixed.soft_volumes.iter().all(|v| (*v - 1.0).abs() < 1e-6));
    }

    #[test]
    fn own_echo_with_unity_soft_is_not_a_violation() {
        let (b, _deps) = bridge();
        let publication = b.publish(-64, 2);
        let actions = b.on_props(
            &parsed(publication.channel_volumes),
            Some(&publication.soft_volumes),
        );
        assert!(!actions.republish_guard);
        assert_eq!(b.stats().guard_violations, 0);
    }

    #[test]
    fn publish_bumps_generation_and_matches_echo() {
        let (b, _deps) = bridge();
        let p1 = b.publish(-64, 2);
        let p2 = b.publish(-32, 2);
        assert_eq!(p2.generation, p1.generation + 1);
        // The OLD publication's vector is NOT an echo anymore (the
        // generation moved). Both devices still hold -64 confirmed, so
        // the old vector (-64's) classifies as a NOOP request: exactly
        // zero dispatch (the byte equals confirmed), and the
        // classification counters prove WHICH branch ran.
        let actions_old = b.on_props(&parsed(p1.channel_volumes), Some(&p1.soft_volumes));
        assert_eq!(b.stats().noops, 1, "the old vector is a no-op request");
        assert_eq!(b.stats().requests, 0, "the old vector must not dispatch");
        assert!(actions_old.dispatch.is_empty());
        // The CURRENT vector is an echo: no dispatch, echoed once.
        let actions_new = b.on_props(&parsed(p2.channel_volumes), Some(&p2.soft_volumes));
        assert!(actions_new.dispatch.is_empty());
        assert_eq!(b.stats().echoes, 1);
    }

    #[test]
    fn dual_device_partial_failure_reports_disagreement() {
        let (b, deps) = bridge();
        let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32 to both
        let (id_a, id_b) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
        assert_eq!(
            b.on_completion("AA", id_a, deps.connection_generation("AA"), true, -32),
            None
        );
        assert_eq!(
            b.on_completion("BB", id_b, deps.connection_generation("BB"), false, -32),
            None
        );
        // Disagreement: AA confirmed -32, BB still -64. No fabricated
        // agreement.
        assert_eq!(b.agreed_confirmed(), None);
        // The failed device's requested intent survives: a reconnect
        // re-applies it.
        assert_eq!(
            b.on_reconnect("BB").map(|(m, b, _)| (m, b)),
            Some(("BB".into(), -32))
        );
    }

    #[test]
    fn volume_zero_linear_is_silence_not_mute_semantics() {
        // 0.0 linear maps to byte -128: the aid's minimum volume. Mute
        // is a SEPARATE Props property and never conflated here.
        let (b, deps) = bridge();
        let actions = b.on_props(&parsed(vec![0.0, 0.0]), None);
        assert!(actions.dispatch.iter().all(|(_, byte, _)| *byte == -128));
        assert_eq!(actions.dispatch.len(), 2);
        let _ = deps;
    }

    /// A device with NO connection (generation 0) is never dispatched:
    /// the request is recorded and re-applies on reconnect instead of
    /// burning a retry cycle against a dead device.
    #[test]
    fn unconnected_device_is_not_dispatched() {
        let deps = Arc::new(FakeDeps::new());
        deps.connect("AA"); // BB stays at generation 0 (never connected)
        let b = VolumeBridge::new(
            "asha_ab",
            FakeDepsHandle(deps.clone()),
            &[("AA".into(), -64), ("BB".into(), -64)],
        );
        let actions = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32
        assert_eq!(
            actions.dispatch.len(),
            1,
            "only the connected device dispatches"
        );
        assert_eq!(actions.dispatch[0].0, "AA");
        // BB's REQUESTED intent is still recorded (reconnect re-applies).
        assert_eq!(b.device_state("BB").unwrap().requested, -32);
        assert_eq!(b.device_state("BB").unwrap().pending, None);
        // And BB reconnecting later picks the request up.
        deps.connect("BB");
        assert_eq!(
            b.on_reconnect("BB").map(|(m, b, _)| (m, b)),
            Some(("BB".into(), -32))
        );
    }
}
