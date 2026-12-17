// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The pause-hold policy: the pure logic behind
//! `ASHA.SILENCE_HOLD_SECONDS` / `ASHA.SILENCE_FOREVER`
//! (`SilencePolicy`, config.rs).
//!
//! This module is deliberately NOT behind the `pipewire` feature:
//! the hold policy is PipeWire-independent (it drives the `Buffer`
//! boundary), and keeping it compilable — and testable — without
//! libpipewire is what guards its contract. The regression that
//! broke `ASHA.SILENCE_HOLD_SECONDS=0` lived in pw.rs's PAUSED arm,
//! which was only ever compiled with the feature on: the zero
//! semantics (and the window's expiry) became unreachable for the
//! default `threaded` buffer algorithm and no headless test could
//! see it.
//!
//! The contract (the phase53/`silence_hold_zero_fix` semantics, the
//! configurability matrix's `ASHA.SILENCE_HOLD_SECONDS` row):
//! * `hold_seconds > 0` — on a PipeWire PAUSED the sides are NOT
//!   stopped for up to that many seconds; the stream keeps flowing
//!   silence (the threaded delivery thread's dry-ring synthesis, or
//!   the hold ticker's zero packets for the algorithms without a
//!   delivery thread — `ticker_feeds_silence` decides, the WINDOW
//!   applies to every algorithm), and a resume inside the window
//!   needs NO ACP Stop/Start at all. Expiry without a resume runs
//!   the normal pause stop.
//! * `forever` — the window never expires: silence flows until the
//!   device disconnects.
//! * `hold_seconds == 0.0 && !forever` — the legacy behavior: every
//!   pause stops the sides immediately. Zero is a CONFIGURED value
//!   (the immediate stop), never "unset" or "use the default".

use asha_core::poison::PoisonPolicy;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::buffer::Buffer;
use crate::config::SilencePolicy;

/// The pause-hold OWNERSHIP lock: engagements, the ticker's
/// generation-checked flag clears, and the resume's flag consumption
/// all serialize through ONE mutex, so each check-and-store pair is a
/// single atomic step. The shapes this replaces (a load-then-store,
/// then even a CAS-then-restore) each left a window in which a stale
/// ticker could clear — or worse, re-set — a flag a newer window or a
/// resume had already consumed: pause -> resume -> pause within one
/// 20 ms tick, or a stale ticker clearing after a newer pause AND its
/// resume, resurrecting a consumed hold flag.
pub type HoldOwner = Arc<Mutex<u64>>;

/// Clear one hold flag ONLY while `my_gen` still owns the hold — as
/// ONE atomic step under the ownership lock (see [`HoldOwner`]).
pub fn clear_flag_if_owned(
    owner: &Mutex<u64>,
    pause_gen: &AtomicU64,
    flag: &AtomicBool,
    my_gen: u64,
) {
    let token = owner.lock().unwrap_or_else(|p| p.into_inner());
    if pause_gen.load(Ordering::Relaxed) == my_gen && *token == my_gen {
        flag.store(false, Ordering::Relaxed);
    }
}

/// The resume decision for a pause that a hold owned: a fresh ACP
/// Start is needed when the device is not streaming OR the hold's
/// silence stopped landing (the stream was torn down out-of-band —
/// the sink's state machine can still say Streaming while the aid
/// consumes nothing). A healthy hold resumes with NO command at all
/// (the smoothest path).
pub fn resume_needs_start(device_streaming: bool, flow_ok: bool) -> bool {
    !device_streaming || !flow_ok
}

/// The PAUSED arm's policy decision: `hold_seconds > 0` or `forever`
/// engages the pause-hold window; `hold_seconds == 0.0 && !forever`
/// is the LEGACY immediate stop. The decision is ALGORITHM-INDEPENDENT
/// — the default `threaded` variants engage the window exactly like
/// the others (the ticker times them without sending packets: their
/// delivery thread paces its own dry-ring silence); an algorithm
/// branch in front of this decision is the regression that made
/// `ASHA.SILENCE_HOLD_SECONDS=0` (and the window's expiry)
/// unreachable for the default algorithm.
pub fn pause_hold_engages(policy: SilencePolicy) -> bool {
    policy.hold_seconds > 0.0 || policy.forever
}

/// The pause-hold ticker: one thread per engaged hold. Every 20 ms
/// (the packet cadence, `ASHA_PACKET_TIME_NS`):
/// * a generation mismatch means a resume (or a newer pause cycle)
///   superseded this hold — exit WITHOUT stopping (the stream never
///   came down);
/// * the expiry (unless `forever`) runs the normal pause stop — with
///   the generation re-checked UNDER the buffer lock, so a resume
///   that slipped between the check and the stop still wins the race
///   (it re-checks the device's streaming state under the same lock);
/// * otherwise one silence packet keeps the air fed for the
///   algorithms without their own delivery thread.
pub fn engage_pause_hold(
    buffer: Arc<Mutex<Box<dyn Buffer>>>,
    pause_gen: Arc<AtomicU64>,
    hold_active: Arc<AtomicBool>,
    hold_healthy: Arc<AtomicBool>,
    owner: HoldOwner,
    my_gen: u64,
    policy: SilencePolicy,
) {
    // Ownership publishes UNDER the lock with the flags: a concurrent
    // resume (same lock) either sees this hold in full or not at all.
    {
        let mut token = owner.lock().unwrap_or_else(|p| p.into_inner());
        hold_active.store(true, Ordering::Relaxed);
        hold_healthy.store(true, Ordering::Relaxed);
        *token = my_gen;
    }
    match std::thread::Builder::new()
        .name("asha-silence-hold".to_string())
        .spawn({
            let buffer = Arc::clone(&buffer);
            let pause_gen = Arc::clone(&pause_gen);
            let hold_active = Arc::clone(&hold_active);
            let hold_healthy = Arc::clone(&hold_healthy);
            let owner = Arc::clone(&owner);
            move || {
                hold_ticker(
                    buffer,
                    pause_gen,
                    hold_active,
                    hold_healthy,
                    owner,
                    my_gen,
                    policy,
                )
            }
        }) {
        Ok(_handle) => {}
        Err(_) => hold_spawn_failed_fallback(&buffer, &hold_active, &hold_healthy, &owner),
    }
}

/// The spawn-failure fallback of [`engage_pause_hold`]: the ticker
/// thread could not spawn (thread exhaustion, RLIMIT_NPROC). Do NOT
/// run the window inline: the PAUSED edge is the PipeWire state-change
/// callback, and a 30 s (or SILENCE_FOREVER) hold there would stall
/// every later state change on this stream — audio included. Fall
/// back to the LEGACY immediate stop instead: the pause is served
/// (the sides stop now, exactly like hold_seconds=0), the flags are
/// cleared honestly, and the resume path takes its fresh-Start
/// branch. A lost hold window is a graceful degradation; a stalled
/// PipeWire callback is not.
fn hold_spawn_failed_fallback(
    buffer: &Arc<Mutex<Box<dyn Buffer>>>,
    hold_active: &AtomicBool,
    hold_healthy: &AtomicBool,
    owner: &Mutex<u64>,
) {
    {
        let mut token = owner.lock().unwrap_or_else(|p| p.into_inner());
        hold_active.store(false, Ordering::Relaxed);
        hold_healthy.store(false, Ordering::Relaxed);
        *token = 0;
    }
    buffer.lock_recover().stream_stop();
}

/// The ticker body ([`engage_pause_hold`]'s ticker thread). Every
/// 20 ms (the packet cadence, `ASHA_PACKET_TIME_NS`):
/// * a generation mismatch means a resume (or a newer pause cycle)
///   superseded this hold - exit WITHOUT stopping (the stream never
///   came down);
/// * the expiry (unless `forever`) runs the normal pause stop - with
///   the generation re-checked UNDER the buffer lock, so a resume
///   that slipped between the check and the stop still wins the race
///   (it re-checks the device's streaming state under the same lock);
/// * otherwise one silence packet keeps the air fed for the
///   algorithms without their own delivery thread.
///
/// Flag ownership: `hold_active`/`hold_healthy` belong to the CURRENT
/// generation's ticker only. A stale ticker (superseded by a newer
/// pause) must NEVER clear them - the pause/resume/pause sequence
/// within one 20 ms tick once let the FIRST ticker's exit clobber the
/// SECOND hold's freshly-stored flags (the resume then misjudged
/// whether a hold owned the pause). Every clear is therefore
/// SERIALIZED THROUGH THE OWNERSHIP MUTEX (see [`HoldOwner`]): the
/// flag flips to false only while, under that one lock, both the
/// generation counter and the ownership token still name THIS
/// ticker's generation. A plain load-then-store (and even the
/// compare-and-swap-plus-restore that replaced it) left a window for
/// a stale ticker to clear - or resurrect - a flag a newer window or
/// a resume had already consumed; the lock makes the check-and-store
/// a single atomic step with no such window.
fn hold_ticker(
    buffer: Arc<Mutex<Box<dyn Buffer>>>,
    pause_gen: Arc<AtomicU64>,
    hold_active: Arc<AtomicBool>,
    hold_healthy: Arc<AtomicBool>,
    owner: HoldOwner,
    my_gen: u64,
    policy: SilencePolicy,
) {
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_secs_f64(policy.hold_seconds.max(0.0));
    // The escalation clock: sustained silence refusal (the aid
    // stopped consuming - an out-of-band stop) ends the hold by
    // stopping the device, so the next resume sends a fresh ACP
    // Start instead of assuming the stream survived.
    const SILENCE_STARVE_ESCALATE: std::time::Duration = std::time::Duration::from_secs(2);
    let mut failing_since: Option<std::time::Instant> = None;
    let flags_still_mine = || pause_gen.load(Ordering::Relaxed) == my_gen;
    // Clear a flag ONLY if this ticker's generation still owns it,
    // checked and stored as ONE atomic step under the ownership mutex
    // (a newer window or a resume that consumed the flag holds the
    // same lock, so no interleaving exists between the check and the
    // store).
    let clear_if_mine = |flag: &AtomicBool| clear_flag_if_owned(&owner, &pause_gen, flag, my_gen);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(20));
        if !flags_still_mine() {
            // Superseded: the stream never came down; nothing to do.
            // The flags (if still set) belong to the NEWER window -
            // do NOT touch them. (The resume path that superseded us
            // consumed hold_active itself; a newer PAUSE re-stored
            // it. Either way, clearing here would be a cross-window
            // clobber.)
            return;
        }
        if !policy.forever && std::time::Instant::now() >= deadline {
            // The window expired without a resume: the normal pause
            // stop, exactly like the legacy behavior. Clear the flag
            // and re-check the generation under the buffer lock so
            // the expiry-vs-resume race is decided before the stop
            // lands.
            clear_if_mine(&hold_active);
            let mut b = buffer.lock_recover();
            if !flags_still_mine() {
                return; // a resume won the race mid-stop: keep it up
            }
            b.stream_stop();
            return;
        }
        // The stream can come down some other way while the hold runs
        // (a device removal, an external stop, the sink's teardown):
        // a hold with nothing to keep alive exits instead of ticking
        // forever.
        if !buffer.lock_recover().is_device_streaming() {
            clear_if_mine(&hold_active);
            return;
        }
        if policy.ticker_feeds_silence {
            let ok = buffer.lock_recover().send_silence();
            if ok {
                failing_since = None;
            } else {
                let since = failing_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() >= SILENCE_STARVE_ESCALATE {
                    // The aid stopped consuming the hold's silence:
                    // the stream is down at the aid even though the
                    // sink's state machine says Streaming. Re-sync the
                    // state LOCALLY and mark the hold unhealthy so the
                    // resume re-Starts instead of resuming into a dead
                    // stream. NO ACP Stop is written - an error path
                    // never touches the wire (the aid already tore
                    // the stream down; a Stop is traffic to a dead
                    // link). The local stop lands the same
                    // completed-stop end state without a write.
                    clear_if_mine(&hold_healthy);
                    clear_if_mine(&hold_active);
                    let mut b = buffer.lock_recover();
                    if !flags_still_mine() {
                        return; // a resume won the race
                    }
                    b.stream_stop_local();
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::RawS16;
    use crate::buffer::{BufferNone, DeviceAudio};
    use crate::gate::ForwardingGate;
    use std::sync::atomic::AtomicI32;

    /// A device double recording every start/stop/send (the pause
    /// hold's observable effects).
    struct HoldDevice {
        starts: AtomicI32,
        stops: AtomicI32,
        /// The LOCAL-only error-path re-syncs (no wire write).
        local_stops: AtomicI32,
        sends: AtomicI32,
        streaming: AtomicBool,
        /// The escalation switch: false makes every send refuse (the
        /// aid stopped consuming) while the device still reports
        /// Streaming — exactly the out-of-band-stop shape.
        send_ok: AtomicBool,
    }

    impl HoldDevice {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                starts: AtomicI32::new(0),
                stops: AtomicI32::new(0),
                local_stops: AtomicI32::new(0),
                sends: AtomicI32::new(0),
                streaming: AtomicBool::new(true),
                send_ok: AtomicBool::new(true),
            })
        }
    }

    impl DeviceAudio for HoldDevice {
        fn send_audio(&self, _samples: &RawS16, _expected_generation: u64) -> bool {
            self.sends.fetch_add(1, Ordering::Relaxed);
            self.send_ok.load(Ordering::Relaxed) && self.streaming.load(Ordering::Relaxed)
        }
        fn stream_start(&self) {
            self.starts.fetch_add(1, Ordering::Relaxed);
        }
        fn stream_stop(&self) {
            self.stops.fetch_add(1, Ordering::Relaxed);
            self.streaming.store(false, Ordering::Relaxed);
        }
        fn stream_stop_local(&self) {
            // The error-path re-sync — LOCAL only, no wire write (the
            // real device lands the completed-stop state; the double
            // mirrors the streaming flip it causes).
            self.local_stops.fetch_add(1, Ordering::Relaxed);
            self.streaming.store(false, Ordering::Relaxed);
        }
        fn is_streaming(&self) -> bool {
            self.streaming.load(Ordering::Relaxed)
        }
    }

    type HoldParts = (
        Arc<Mutex<Box<dyn Buffer>>>,
        Arc<AtomicU64>,
        Arc<AtomicBool>,
        Arc<AtomicBool>,
        HoldOwner,
        Arc<HoldDevice>,
    );

    fn hold_fixture() -> HoldParts {
        let device = HoldDevice::new();
        let buffer: Box<dyn Buffer> = Box::new(BufferNone::new(
            Arc::clone(&device) as Arc<dyn DeviceAudio>,
            Arc::new(ForwardingGate::new()),
        ));
        // The generation the PAUSED arm hands the ticker is the
        // generation's CURRENT value (fetch_add + 1); start at 1 so
        // the engaged ticker is current, exactly like production.
        (
            Arc::new(Mutex::new(buffer)),
            Arc::new(AtomicU64::new(1)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
            Arc::new(Mutex::new(1u64)) as HoldOwner,
            device,
        )
    }

    fn wait_until(deadline_ms: u64, f: impl Fn() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(deadline_ms);
        while std::time::Instant::now() < deadline {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        f()
    }

    #[test]
    fn hold_expires_into_the_normal_stop() {
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            1,
            SilencePolicy {
                hold_seconds: 0.05, // 50 ms
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        assert!(hold_active.load(Ordering::Relaxed));
        // Within the window: no stop, silence flowing.
        assert!(wait_until(400, || device.stops.load(Ordering::Relaxed) == 1));
        assert!(!hold_active.load(Ordering::Relaxed));
        assert!(
            device.sends.load(Ordering::Relaxed) >= 1,
            "the ticker fed silence packets while holding"
        );
    }

    #[test]
    fn hold_resumed_inside_the_window_never_stops() {
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            1,
            SilencePolicy {
                hold_seconds: 0.05,
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        // The resume edge, exactly as the STREAMING arm runs it
        // (pw.rs): bump the generation FIRST, then consume the hold
        // flag (swap false) - the superseded ticker exits without
        // stopping and (its generation now stale) never touches the
        // newer owner's flags.
        pause_gen.fetch_add(1, Ordering::Relaxed);
        let was_held = hold_active.swap(false, Ordering::Relaxed);
        assert!(was_held, "the hold owned the pause at the resume");
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "a resume inside the window must not stop the stream"
        );
        assert!(!hold_active.load(Ordering::Relaxed));
    }

    #[test]
    fn hold_forever_keeps_silence_flowing() {
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            1,
            SilencePolicy {
                hold_seconds: 0.05, // ignored under forever
                forever: true,
                ticker_feeds_silence: true,
            },
        );
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "forever never expires into a stop"
        );
        assert!(
            device.sends.load(Ordering::Relaxed) >= 3,
            "silence kept flowing"
        );
        // An external stop (device removal / teardown) ends the
        // ticker's reason to exist; it exits on the next tick.
        device.streaming.store(false, Ordering::Relaxed);
        assert!(wait_until(400, || !hold_active.load(Ordering::Relaxed)));
    }

    #[test]
    fn hold_escalates_when_silence_is_refused() {
        // The field report: the manager's control stop killed the
        // stream out-of-band; the hold kept sending silence into a
        // dead aid and the resume then skipped the ACP Start. The
        // escalation ends that: sustained refusal → stop the device,
        // mark the hold unhealthy — the resume re-Starts.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        device.send_ok.store(false, Ordering::Relaxed); // the aid refuses everything
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            1,
            SilencePolicy {
                hold_seconds: 30.0, // long window: the escalation must fire first
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        assert!(wait_until(4000, || device
            .local_stops
            .load(Ordering::Relaxed)
            >= 1));
        assert!(
            device.stops.load(Ordering::Relaxed) == 0,
            "the error path must NEVER write a real ACP Stop — the re-sync is \
             local-only (a stop here would be traffic to a dead aid)"
        );
        assert!(
            !hold_active.load(Ordering::Relaxed),
            "the escalation ended the hold"
        );
        assert!(
            !hold_healthy.load(Ordering::Relaxed),
            "the hold is marked unhealthy — the resume must re-Start"
        );
        // The resume decision agrees: device state says Streaming
        // (the state machine was never told), but the flow is not ok.
        assert!(resume_needs_start(true, false));
    }

    #[test]
    fn hold_brief_refusal_below_threshold_does_not_escalate() {
        // A sub-threshold blip stays healthy: a spurious Start on
        // resume would hit an already-streaming aid.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            1,
            SilencePolicy {
                hold_seconds: 30.0,
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        // ~300 ms of refusal (15 packets), well under the 2 s
        // threshold, then the aid consumes again.
        device.send_ok.store(false, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        device.send_ok.store(true, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "a brief refusal must not escalate"
        );
        assert!(hold_healthy.load(Ordering::Relaxed));
        // Supersede (the resume edge) to end the ticker.
        pause_gen.fetch_add(1, Ordering::Relaxed);
        assert!(!resume_needs_start(true, true));
    }

    #[test]
    fn resume_decision_truth_table() {
        // The resume recovery semantics for a hold-owned pause.
        // Healthy hold + live device: NO command (the smoothest
        // path). Anything else: a fresh ACP Start.
        assert!(!resume_needs_start(true, true), "healthy hold: no start");
        assert!(resume_needs_start(true, false), "dead flow: re-start");
        assert!(resume_needs_start(false, true), "stopped device: re-start");
        assert!(resume_needs_start(false, false), "both dead: re-start");
    }

    #[test]
    fn hold_without_a_delivery_thread_forwards_the_gate() {
        // The threaded variants set ticker_feeds_silence=false: the
        // ticker only times the expiry; their delivery thread paces
        // silence itself.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            1,
            SilencePolicy {
                hold_seconds: 0.05,
                forever: false,
                ticker_feeds_silence: false,
            },
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            device.sends.load(Ordering::Relaxed) == 0,
            "no direct sends for the threaded variants"
        );
        assert!(wait_until(400, || device.stops.load(Ordering::Relaxed) == 1));
    }

    #[test]
    fn paused_policy_decision_table_covers_thirty_and_zero() {
        // The PAUSED arm's decision (the `SilencePolicy` contract):
        // the window engages for `hold_seconds > 0` and for `forever`,
        // for EVERY algorithm — including the default `threaded`
        // variants (`ticker_feeds_silence=false`), whose window the
        // ticker times without sending packets. `0.0 && !forever` is
        // the LEGACY immediate stop for every algorithm: the
        // regression that made the branch algorithm-conditional left
        // BOTH the zero stop and the window's expiry unreachable for
        // the default algorithm.
        // The registry default (30 s) on the default algorithm: hold.
        assert!(pause_hold_engages(SilencePolicy {
            hold_seconds: 30.0,
            forever: false,
            ticker_feeds_silence: false,
        }));
        // ASHA.SILENCE_HOLD_SECONDS=0 (the legacy immediate stop) on
        // the default algorithm: NO hold — the PAUSED arm's else
        // stops the stream immediately.
        assert!(!pause_hold_engages(SilencePolicy {
            hold_seconds: 0.0,
            forever: false,
            ticker_feeds_silence: false,
        }));
        // The same values on the algorithms WITH a delivery ticker.
        assert!(pause_hold_engages(SilencePolicy {
            hold_seconds: 30.0,
            forever: false,
            ticker_feeds_silence: true,
        }));
        assert!(!pause_hold_engages(SilencePolicy {
            hold_seconds: 0.0,
            forever: false,
            ticker_feeds_silence: true,
        }));
        // SILENCE_FOREVER overrides a zero window.
        assert!(pause_hold_engages(SilencePolicy {
            hold_seconds: 0.0,
            forever: true,
            ticker_feeds_silence: false,
        }));
    }

    #[test]
    fn a_stale_ticker_never_clobbers_a_newer_holds_flags() {
        // The pause/resume/pause sequence squeezed inside one 20 ms
        // tick: the FIRST ticker is superseded twice, and its exit
        // must NOT clear the SECOND hold's flags (the pre-fix bug:
        // the stale ticker's unconditional hold_active.store(false)
        // clobbered the newer window's true, so the next resume
        // misjudged who owned the pause). Reproduced deterministically:
        // engage generation 1, supersede it by a resume (gen 2) and a
        // fresh pause (gen 3) BEFORE the first ticker's opening tick
        // completes, then assert the new window's flags survive the
        // stale ticker's exit.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        // The first pause (generation 1) with a LONG window: the
        // ticker is alive but its expiry is far away.
        let first = pause_gen.fetch_add(1, Ordering::Relaxed) + 1;
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            first,
            SilencePolicy {
                hold_seconds: 30.0,
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        assert!(hold_active.load(Ordering::Relaxed));
        // The resume edge bumps the generation (gen 2) and consumes
        // the flag - exactly the STREAMING arm's bookkeeping.
        pause_gen.fetch_add(1, Ordering::Relaxed);
        hold_active.swap(false, Ordering::Relaxed);
        // An immediate re-pause (gen 3) engages a FRESH hold before
        // the first ticker's opening 20 ms sleep completes.
        let third = pause_gen.fetch_add(1, Ordering::Relaxed) + 1;
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            third,
            SilencePolicy {
                hold_seconds: 30.0,
                forever: false,
                ticker_feeds_silence: true,
            },
        );
        assert!(
            hold_active.load(Ordering::Relaxed),
            "the fresh hold's flag is set"
        );
        // Let the STALE (generation-1) ticker observe the mismatch
        // and exit. It must leave the newer window's flag alone.
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(
            hold_active.load(Ordering::Relaxed),
            "the stale ticker's exit must not clear the newer hold's flag"
        );
        assert!(
            hold_healthy.load(Ordering::Relaxed),
            "the newer hold is healthy"
        );
        // End the fixture: supersede the current window so its ticker
        // exits too (no leaked threads across tests). The stream was
        // never stopped by any of the stale exits - that is the claim.
        pause_gen.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "no window expired; nothing stopped the stream"
        );
    }

    #[test]
    fn a_repeated_pause_supersedes_the_previous_hold_exactly_once() {
        // Repeated PAUSED reports (a pause flicker, or a second pause
        // after a resume): each engagement bumps the generation, the
        // superseded ticker exits WITHOUT stopping, and only the
        // CURRENT window's expiry stops the stream — one stop total,
        // no stale timers, no double stops.
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        // The first window is SHORT (50 ms), the superseding one LONG
        // (300 ms): an UNSUPERSEDED first ticker would stop at its
        // 50 ms expiry; the superseded one must not stop at all.
        let first_policy = SilencePolicy {
            hold_seconds: 0.05,
            forever: false,
            ticker_feeds_silence: true,
        };
        let second_policy = SilencePolicy {
            hold_seconds: 0.3,
            forever: false,
            ticker_feeds_silence: true,
        };
        // The first pause (generation 1) then a superseding second
        // pause — the PAUSED arm's own fetch_add(+1) sequence, taken
        // 30 ms in (past the first ticker's opening ticks).
        let first = pause_gen.fetch_add(1, Ordering::Relaxed) + 1;
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            first,
            first_policy,
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        let second = pause_gen.fetch_add(1, Ordering::Relaxed) + 1;
        engage_pause_hold(
            Arc::clone(&buffer),
            Arc::clone(&pause_gen),
            Arc::clone(&hold_active),
            Arc::clone(&hold_healthy),
            Arc::clone(&owner),
            second,
            second_policy,
        );
        // Past the FIRST window's 50 ms expiry (t≈150 ms), still
        // inside the second's: the superseded ticker must NOT have
        // stopped the stream.
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            0,
            "the superseded hold's window must not stop the stream"
        );
        // The CURRENT window (engaged at the supersede) expires and
        // stops exactly once.
        assert!(wait_until(600, || device.stops.load(Ordering::Relaxed) == 1));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            1,
            "exactly one stop across the repeated pauses"
        );
        assert!(!hold_active.load(Ordering::Relaxed));
    }

    /// The spawn-failure fallback: the pause is served the LEGACY way
    /// (immediate stop), the flags are cleared honestly, and nothing
    /// blocks. This is the extracted fallback body engage_pause_hold
    /// runs when the ticker thread cannot spawn.
    #[test]
    fn hold_spawn_failure_serves_the_legacy_immediate_stop() {
        let parts = hold_fixture();
        let (buffer, _pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        // The engagement state a failing spawn would have left.
        hold_active.store(true, Ordering::Relaxed);
        hold_healthy.store(true, Ordering::Relaxed);
        hold_spawn_failed_fallback(&buffer, &hold_active, &hold_healthy, &owner);
        assert!(!hold_active.load(Ordering::Relaxed));
        assert!(!hold_healthy.load(Ordering::Relaxed));
        assert_eq!(
            device.stops.load(Ordering::Relaxed),
            1,
            "the fallback stops the stream immediately (the legacy hold_seconds=0 path)"
        );
        assert_eq!(device.local_stops.load(Ordering::Relaxed), 0);
    }

    /// The fallback must not stall the caller: it is a bounded, non-
    /// blocking sequence (two atomic stores + one lock-protected
    /// stop). Assert the whole thing completes well inside the
    /// smallest realistic hold window; an inline-ticker regression
    /// (the previous fallback) would blow straight through this bound
    /// with hold_seconds=30.
    #[test]
    fn hold_spawn_failure_is_bounded_and_never_blocks_the_callback() {
        let parts = hold_fixture();
        let (buffer, _gen, hold_active, hold_healthy, owner, _device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        hold_active.store(true, Ordering::Relaxed);
        hold_healthy.store(true, Ordering::Relaxed);
        let started = std::time::Instant::now();
        hold_spawn_failed_fallback(&buffer, &hold_active, &hold_healthy, &owner);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "the fallback is immediate; an inline-ticker regression blocks for the whole window"
        );
    }

    /// THE reviewer interleaving: a STALE ticker (generation 1) whose
    /// clear runs AFTER a newer pause (generation 3) AND its resume
    /// (generation 4, which consumed the hold flag) must NOT
    /// resurrect the consumed flag. The old post-CAS "restore if the
    /// generation changed" did exactly that: it saw gen 4 != 1 and
    /// re-stored hold_active=true after the resume had consumed it.
    /// The ownership lock makes the clear's check-and-store one atomic
    /// step: by the time the ticker holds the lock, the resume has
    /// already consumed (gen 4 != 1 => no store, no restore).
    #[test]
    fn a_stale_ticker_never_resurrects_a_consumed_hold_after_a_newer_pause_and_resume() {
        let parts = hold_fixture();
        let (buffer, pause_gen, hold_active, hold_healthy, owner, device) = (
            Arc::clone(&parts.0),
            Arc::clone(&parts.1),
            Arc::clone(&parts.2),
            Arc::clone(&parts.3),
            Arc::clone(&parts.4),
            Arc::clone(&parts.5),
        );
        // Engage a hold for generation 1 (the ticker that will go stale).
        {
            let mut token = owner.lock().unwrap();
            hold_active.store(true, Ordering::Relaxed);
            hold_healthy.store(true, Ordering::Relaxed);
            *token = 1;
        }
        // A newer pause supersedes it (generation 3) with its own hold.
        pause_gen.store(3, Ordering::Relaxed);
        {
            let mut token = owner.lock().unwrap();
            hold_active.store(true, Ordering::Relaxed);
            hold_healthy.store(true, Ordering::Relaxed);
            *token = 3;
        }
        // Its resume consumes the flag (generation 4) — exactly the
        // pw.rs STREAMING arm's ownership-locked consumption.
        pause_gen.store(4, Ordering::Relaxed);
        {
            let _token = owner.lock().unwrap();
            let _held = hold_active.swap(false, Ordering::Relaxed);
        }
        assert!(
            !hold_active.load(Ordering::Relaxed),
            "the resume consumed the hold"
        );
        // The STALE generation-1 ticker's clear finally runs (it was
        // parked across the whole newer pause + resume) — for BOTH of
        // the flags its exit path clears.
        clear_flag_if_owned(&owner, &pause_gen, &hold_active, 1);
        assert!(
            !hold_active.load(Ordering::Relaxed),
            "the stale clear must NOT resurrect the consumed flag"
        );
        // The healthy flag is owned by the same generation discipline:
        // the newer window set it, the resume consumed the window, and
        // the stale clear must leave the CURRENT (post-resume) value
        // untouched. Drive the full sequence for it: a newer pause
        // re-engages (generation 5, healthy=true), and the stale
        // ticker's healthy-clear must not touch it either.
        pause_gen.store(5, Ordering::Relaxed);
        {
            let mut token = owner.lock().unwrap();
            hold_healthy.store(true, Ordering::Relaxed);
            *token = 5;
        }
        clear_flag_if_owned(&owner, &pause_gen, &hold_healthy, 1);
        assert!(
            hold_healthy.load(Ordering::Relaxed),
            "the stale clear must not touch a newer window's healthy flag"
        );
        // And the device never saw a stop from the stale window.
        assert_eq!(device.stops.load(Ordering::Relaxed), 0);
        let _ = buffer;
    }
}
