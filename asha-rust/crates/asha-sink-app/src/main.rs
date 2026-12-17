// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `asha-sink` — the native Rust ASHA PipeWire sink binary.
//!
//! The port of the C++ `pipewire_sink.cxx` main: the GLib main loop is
//! Replaced by a tokio runtime (the control server's driver) plus the
//! PipeWire loop thread ([`asha_sink::pw`]); the C++ sink's own BlueZ
//! Stack (Bluetooth/BluetoothMonitor/GattProfile/ObjectManager) is
//! Replaced by the `asha-bluetooth` manager (one bus connection, one
//! Discovery session — the same ownership rules as the manager side)
//! Feeding the ported `asha-sink` aggregator, whose pipelines drive
//! The PipeWire frontend.
//!
//! Lifecycle (the C++ order preserved): the forwarding gate and
//! Aggregator first, the control server binds (the sink KEEPS RUNNING
//! When the socket cannot be created), then the Bluetooth monitor and
//! The PipeWire frontend; SIGINT/SIGTERM tear everything down in
//! Reverse — control server shut down gracefully, manager dropped,
//! PipeWire streams destroyed and the loop thread joined — leaving no
//! Orphan process and no leaked resource.

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use asha_bluetooth::asha_side::{BluezGatt, BluezSide};
use asha_bluetooth::manager::{BluetoothManager, ManagerEvent, ManagerSettings};
use asha_sink::aggregator::Aggregator;
use asha_sink::config::{ArgsOutcome, SinkConfig};
use asha_sink::control;
use asha_sink::gate::ForwardingGate;
use asha_sink::pw::PwRuntime;
use asha_sink::stats::StatsReporter;

mod panic_containment;
mod tracing_bridge;

/// The sink's direct stderr lines : the `eprintln!` shape,
/// Run through the process-wide redaction first
/// (`LOG.REDACT_SENSITIVE`, forwarded as `ASHA_LOG_REDACT` +
/// `ASHA_LOG_REDACT_SALT`; identity when redaction is off, so
/// Standalone output is byte-identical to the legacy behavior). The
/// Tracing bridge redacts its own events; this covers the binary's
/// Direct prints. The manager re-redacts the mirrored [SINK-OUTPUT]
/// Copy of every line either way (idempotent tokens).
macro_rules! elog {
    ($($arg:tt)*) => {
        eprintln!("{}", asha_core::redaction::redact(&format!($($arg)*)))
    };
}

fn main() {
    // Panic containment FIRST, before any thread exists: the hook is
    // process-wide, so it must be installed before the tokio runtime,
    // the PipeWire loop and the Bluetooth manager spawn their worker
    // threads (a panic on any of them is otherwise a dead audio
    // worker inside a live process). See panic_containment.rs.
    panic_containment::install();
    // The tracing bridge FIRST: the asha-sink crate's PipeWire and
    // Stream diagnostics flow through `tracing`; without a subscriber
    // They are silently discarded. Under the manager's PTY every line
    // Written here is forwarded into the manager's log.
    tracing_bridge::install();
    // FIRST, before any thread exists: block SIGINT/SIGTERM so every thread
    // Inherits the mask and a signal that arrives at ANY point (even before
    // `started`, or while a thread is still being created) stays pending
    // Until `wait_for_signal` consumes it. Blocking later (as before) left a
    // Window in which a signal killed the process by default action, with no
    // Teardown (control socket left behind, streams not destroyed).
    block_termination_signals();
    // `Config::ReadArgs`: the REAL command line — `--key value` pairs and
    // Bare flags, exactly as the manager launches the C++ sink
    // (`--volume N --buffer_algorithm A --phy2m --timeout N...`). It is
    // NOT the config-file grammar (`key value` lines): feeding argv to
    // That parser (the earlier code) rejected every option as an
    // "Invalid config entry" and silently ran on defaults.
    let mut config = SinkConfig::default();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let prog = std::env::args()
        .next()
        .unwrap_or_else(|| "asha-sink-app".into());
    match config.read_args(&argv) {
        ArgsOutcome::Ok => {}
        ArgsOutcome::Help => {
            print!("{}", config.help_text(&prog, ""));
            std::process::exit(1);
        }
        ArgsOutcome::Error(message) => {
            print!("{}", config.help_text(&prog, &message));
            std::process::exit(1);
        }
    }
    let control_socket = config.control_socket.clone();

    // The upstream connect_test's CheckConfig, at startup: the LIVE
    // Kernel LE connection interval (the mgmt socket read needs no
    // Privileges). 16/16 = the 20 ms interval ASHA streams need; the
    // Bluez default is 30 ms, and with it the aid grants its initial
    // Credits but never re-grants (the 13:50 run vs the 13:13
    // C++ run with the interval forced).
    match asha_bluetooth::raw_hci::read_system_config() {
        Some(cfg) if cfg.interval_is_asha_ok() => {
            elog!(
                "asha-sink: kernel LE connection interval: {}/{} (20 ms — ASHA-ok)",
                cfg.min_conn_interval,
                cfg.max_conn_interval
            );
        }
        Some(cfg) if cfg.has_intervals => {
            elog!(
                "asha-sink: WARNING: the kernel's LE connection interval is \
                 {}/{} (units of 1.25 ms); ASHA streaming needs 16/16 (20 ms), \
                 and bluez defaults to 30 ms. The hearing aid will connect but \
                 not stream in this state. Please edit /etc/bluetooth/main.conf \
                 and set, in the [LE] section: MinConnectionInterval=16, \
                 MaxConnectionInterval=16, ConnectionLatency=10, \
                 ConnectionSupervisionTimeout=100 — then 'sudo systemctl \
                 restart bluetooth'. (Alternative: grant this binary \
                 CAP_NET_RAW with 'sudo setcap cap_net_raw+ep <binary>' and \
                 the sink will force the interval itself.)",
                cfg.min_conn_interval,
                cfg.max_conn_interval
            );
        }
        _ => {
            // No mgmt answer (no bluetooth stack here?): the per-side
            // Check in the arming sequence reports it when a device
            // Actually connects.
        }
    }

    // The link-arming parameters the side setup passes to
    // BluezSide::connect (the C++ Side::ConnectSucceeded sequence:
    // Raw-HCI PHY + connection update, then the ACP write) — built
    // Here while `config` is still in scope; the setup thread below
    // Captures it by move.
    let link = asha_bluetooth::asha_side::LinkParams {
        interval: config.interval,
        // Side.hh's fixed m_latency = 10.
        latency: 10,
        timeout: config.timeout,
        celength: config.celength,
        phy1m: config.phy1m,
        phy2m: config.phy2m,
        // ASHA.L2CAP_PENDING_BOUND_MS (--l2cap_pending_bound_ms):
        // 0 keeps the walk's state-aware defaults.
        l2cap_pending_bound_ms: config.l2cap_pending_bound_ms,
        // BT.RPA_FRESHNESS_S (--rpa_freshness_s, r17): how long an
        // object-path RPA stays preferred; 0 = never stale.
        rpa_freshness_s: config.rpa_freshness_s,
    };

    elog!(
        "asha-sink: starting (buffer={}, control={})",
        config.buffer_algorithm.as_str(),
        control_socket.as_str()
    );

    // The forwarding gate + the aggregator (the C++ `asha::Asha a;`).
    let gate = Arc::new(ForwardingGate::new());
    let aggregator = Aggregator::new(Arc::clone(&gate), config);

    // The control interface (the C++ keeps the sink running when the
    // Socket cannot be created). Its server drives a tokio task.
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            elog!("asha-sink: tokio runtime failed to start: {e}");
            std::process::exit(1);
        }
    };
    // Hold the guard for the whole of `main`: dropping it immediately
    // (as `rt.enter;` did) enters and leaves the runtime context at
    // Once, i.e. does nothing.
    let _runtime_guard = rt.enter();
    let control_path = resolve_control_path(&control_socket);
    let control_server =
        match control::start_control(&control_path, Arc::clone(&aggregator), Arc::clone(&gate)) {
            Ok(server) if server.bound() => Some(server),
            Ok(_) => {
                elog!(
                    "asha-sink: control socket owned by another sink; \
                 the control interface is disabled"
                );
                None
            }
            Err(e) => {
                elog!("asha-sink: control interface disabled: {e}");
                None
            }
        };

    // The PipeWire frontend (the C++ pw::Thread singleton; abort on
    // Failure — the sink is useless without audio).
    let pw = Arc::new(Mutex::new(match PwRuntime::start() {
        Ok(p) => p,
        Err(e) => {
            elog!("asha-sink: PipeWire runtime failed to start: {e:?}");
            std::process::exit(1);
        }
    }));

    // Devices ↔ streams (the C++ `SideReady` creates one pw::Stream
    // Per device; `OnRemoveDevice` destroys it). The attached counter
    // Feeds the fatal-error exit: a side-setup failure with NOTHING
    // Attached means the sink can never serve audio — exit properly
    // Instead of idling forever (the user-facing rule: any fatal issue
    // Exits, it never hangs).
    let attached = Arc::new(AtomicUsize::new(0));
    {
        let pw_streams = Arc::clone(&pw);
        let agg = Arc::clone(&aggregator);
        let attached = Arc::clone(&attached);
        aggregator.set_device_added(move |hisync, device: &asha_sink::device::Device| {
            attached.fetch_add(1, Ordering::Relaxed);
            //: register the stream's identity surfaces (the
            // `asha_<hisync>` node label and the device's name — the
            // Node description) BEFORE the stream exists, so the
            // Failure path's `PipeWire stream {name} ({alias})` line
            // Can already redact them. Registration is a no-op while
            // Redaction is off.
            asha_core::redaction::register(&format!("asha_{hisync}"));
            asha_core::redaction::register(device.name());
            if let Some(buffer) = agg.buffer_of(hisync) {
                let pw = pw_streams.lock_recover();
                // The C++ pw::Stream("asha_<hisync>", side->Name):
                // Node.name is the stream key, node.description the
                // Device's name.
                let _ = pw.add_stream(
                    &format!("asha_{hisync}"),
                    device.name(),
                    buffer,
                    agg.silence_policy(),
                );
            }
        });
    }
    {
        let pw_streams = Arc::clone(&pw);
        let attached = Arc::clone(&attached);
        aggregator.set_device_removed(move |hisync| {
            attached.fetch_sub(1, Ordering::Relaxed);
            let pw = pw_streams.lock_recover();
            let _ = pw.remove_stream(&format!("asha_{hisync}"));
        });
    }

    // The Bluetooth monitor (the C++ BluetoothMonitor callbacks). The
    // Manager owns the single bus connection and discovery session.
    let manager_slot: Arc<OnceLock<Arc<BluetoothManager>>> = Arc::new(OnceLock::new());
    let sink = SinkState {
        aggregator: Arc::clone(&aggregator),
        manager: Arc::clone(&manager_slot),
        attached: Arc::clone(&attached),
        aliases: Arc::new(Mutex::new(HashMap::new())),
        paths: Arc::new(Mutex::new(HashMap::new())),
        setups: Arc::new(Mutex::new(HashMap::new())),
        link,
    };
    let settings = ManagerSettings {
        system_bus: true,
        ..ManagerSettings::default()
    };
    let manager: Option<Arc<BluetoothManager>> = match BluetoothManager::start(settings) {
        Ok(m) => Some(m),
        Err(e) => {
            // The C++ monitor logs and the sink keeps running (the
            // Control interface stays up; devices simply never appear).
            elog!("asha-sink: Bluetooth manager failed to start: {e}");
            None
        }
    };
    if let Some(manager) = &manager {
        // The OnceLock BEFORE the callback registration: registering
        // The callback replays the CURRENT device state (the monitor's
        // Initial enumeration happened inside `start`), and the
        // Replayed DeviceReady must be able to reach the manager
        // Handle. With the set below after set_event_callback, the
        // Replay hit `manager.get == None` and was silently dropped
        // — a device already connected+ready at sink startup never got
        // Its side setup, L2CAP attach or PipeWire stream (the 12 s
        // Of silence in the 2026-11-20 hardware log).
        let _ = manager_slot.set(Arc::clone(manager));
        manager.set_event_callback({
            let sink = sink.clone();
            move |event: &ManagerEvent| sink.on_event(event)
        });
    }

    // The manager's command channel (stdin = the pty slave). One line
    // Per command; `VOLUME <i8>` records the value on every device so
    // The next (re)start re-asserts the CURRENT volume — never a stale
    // Startup value (the consistency fix). EOF (the manager
    // Died / the pty closed) ends the thread.
    {
        let aggregator = Arc::clone(&aggregator);
        match std::thread::Builder::new()
            .name("asha-sink-stdin".to_string())
            .spawn(move || {
                use std::io::BufRead;
                let stdin = std::io::stdin();
                for line in stdin.lock().lines() {
                    let Ok(line) = line else { break };
                    if let Some(v) = parse_volume_command(&line) {
                        aggregator.note_volume_all(v);
                    }
                }
            }) {
            Ok(_handle) => {}
            // [T6] A failed spawn is an observable dead worker, never a silent drop.
            Err(e) => tracing::error!("[WORKER-SPAWN-FAIL] asha-sink-stdin: {e}"),
        }
    }

    // The once-a-second statistics line on stdout (the C++ `stat_timer`):
    // The manager's packet-loss engine parses it.
    let mut stats_reporter = StatsReporter::start(
        Arc::clone(&aggregator),
        std::time::Duration::from_secs(1),
        std::io::stdout(),
    );

    elog!("asha-sink: started");

    // Test-only fault injection (tests/panic_containment.rs drives the
    // real binary through the real panic+containment path). Compiled
    // only under the non-default fault-injection feature: production
    // builds never read ASHA_SINK_TEST_PANIC at all.
    #[cfg(all(not(test), feature = "fault-injection"))]
    {
        panic_containment::maybe_inject_worker_fault();
        panic_containment::maybe_inject_fault();
    }

    // Signal wait (the C++ g_unix_signal_add SIGINT/SIGTERM).
    wait_for_signal();

    // Teardown in reverse: control (graceful SHUTDOWN events), the
    // Manager (drop), then PipeWire (streams destroyed, loop joined).
    stats_reporter.stop();
    if let Some(server) = control_server {
        rt.block_on(async move { server.shutdown().await });
    }
    drop(manager);
    pw.lock_recover().shutdown();
    elog!("asha-sink: stopped");
}

/// The live AudioStatus subscriptions, parked for the sink's
/// Life: dropping one unsubscribes, and the side itself is boxed into
/// The aggregator — nothing else can hold them. On a side's removal
/// The PropertiesChanged listener simply goes quiet.
static AUDIO_STATUS_SUBS: OnceLock<Mutex<Vec<(String, asha_bluetooth::gatt::NotifySubscription)>>> =
    OnceLock::new();

/// Drop the parked AudioStatus subscriptions for one mac (a side is
/// Gone — disconnected or removed). Dropping a subscription
/// Unsubscribes it (the aid's CCC is cleared), so a reconnect's setup
/// Does not stack stale subscriptions on the aid's GATT server — the
/// 0x48 "stale/blocked GATT state" hygiene (/34: the aid
/// Rejects ROP reads with ATT 0x48 right after back-to-back sessions).
fn drop_audio_status_subs(mac: &str) {
    if let Some(subs) = AUDIO_STATUS_SUBS.get() {
        let mut guard = subs.lock_recover();
        let before = guard.len();
        guard.retain(|(m, _)| m != mac);
        let dropped = before - guard.len();
        if dropped > 0 {
            elog!(
                "asha-sink: side {mac}: dropped {dropped} AudioStatus subscription(s) \
                 (side removed; the aid's CCC is unsubscribed before a reconnect)"
            );
        }
    }
}

/// One stdin command line: `VOLUME <i8>` (the manager's volume sync —
/// Stdin is the pty slave). Unknown lines are ignored (the channel is
/// Write-only from the manager; nothing else speaks it).
pub fn parse_volume_command(line: &str) -> Option<i8> {
    let rest = line.trim().strip_prefix("VOLUME")?;
    rest.trim().parse::<i8>().ok()
}

#[cfg(test)]
mod volume_command_tests {
    use super::parse_volume_command;

    #[test]
    fn accepts_only_volume_lines() {
        assert_eq!(parse_volume_command("VOLUME -32"), Some(-32));
        assert_eq!(parse_volume_command("  VOLUME   -1  "), Some(-1));
        assert_eq!(parse_volume_command("VOLUME 0"), Some(0));
        assert_eq!(parse_volume_command("VOLUME 128"), None); // out of i8
        assert_eq!(parse_volume_command("PING"), None);
        assert_eq!(parse_volume_command(""), None);
        assert_eq!(
            parse_volume_command("on_change_state old: PAUSED new: STREAMING"),
            None
        );
    }
}

/// Shared sink-side state for the manager's event callback.
#[derive(Clone)]
struct SinkState {
    aggregator: Arc<Aggregator>,
    manager: Arc<OnceLock<Arc<BluetoothManager>>>,
    /// The live side count (device_added/device_removed) — decides the
    /// Fatal-exit rule below.
    attached: Arc<AtomicUsize>,
    /// Mac → alias (DeviceAdded).
    aliases: Arc<Mutex<HashMap<String, String>>>,
    /// Mac → BlueZ object path (DeviceReady).
    paths: Arc<Mutex<HashMap<String, String>>>,
    /// Mac → side-setup in flight. A setup owns its device's link
    /// Lifecycle (the expected-disconnect cycle): re-ready events are
    /// Absorbed (no double attach) and disconnects during the setup
    /// Do not remove the pipeline.
    setups: Arc<Mutex<HashMap<String, bool>>>,
    /// The link-arming parameters every side setup passes to
    /// `BluezSide::connect` (the C++ Side::ConnectSucceeded sequence:
    /// Raw-HCI PHY + connection update, then the ACP write).
    link: asha_bluetooth::asha_side::LinkParams,
}

impl SinkState {
    fn on_event(&self, event: &ManagerEvent) {
        match event {
            ManagerEvent::DeviceAdded { mac, alias, .. } => {
                self.aliases
                    .lock_recover()
                    .insert(mac.clone(), alias.clone());
            }
            ManagerEvent::DeviceReady { mac, path } => {
                self.paths.lock_recover().insert(mac.clone(), path.clone());
                // A setup already in flight means this re-ready is the
                // Link cycle's reconnect (or a ServicesResolved
                // Toggle): the running setup owns the outcome, and a
                // Second setup would double-attach the side.
                if *self.setups.lock_recover().get(mac).unwrap_or(&false) {
                    elog!("asha-sink: side {mac}: setup already in flight; re-ready absorbed");
                    return;
                }
                let Some(manager) = self.manager.get() else {
                    // Unreachable with the current startup order (the
                    // OnceLock is set before the callback registers),
                    // But a drop here must never be silent again.
                    elog!("asha-sink: DeviceReady for {mac} dropped: manager handle not set");
                    return;
                };
                let alias = self
                    .aliases
                    .lock_recover()
                    .get(mac)
                    .cloned()
                    .unwrap_or_else(|| mac.clone());
                // The side setup blocks (GATT reads + up to 10 s of
                // L2CAP connect), so it must not run on the manager's
                // Dispatch thread: one worker per device, like the C++
                // GattProfile's per-device async setup.
                // Marked in flight only once the spawn is certain (the
                // Early returns above must not leave a stuck flag).
                self.setups.lock_recover().insert(mac.clone(), true);
                let gatt = manager.gatt_handle();
                let resolver = manager.resolver_handle();
                let commands = Arc::new(Mutex::new(BluezGatt::new(manager.gatt_handle(), mac)));
                let aggregator = Arc::clone(&self.aggregator);
                let attached = Arc::clone(&self.attached);
                let setups = Arc::clone(&self.setups);
                let link = self.link;
                let mac = mac.clone();
                let path = path.clone();
                let mac_log = mac.clone();
                let setup_thread = std::thread::Builder::new()
                    .name(format!("asha-side-{mac}"))
                    .spawn(move || {
                        // Bounded retries: transient aid-side failures
                        // (an ATT error right after a previous
                        // Session's teardown, a busy GATT server)
                        // Recover on a fresh attempt — the 19:17 C++
                        // Run died permanently on exactly such an
                        // ATT 0x48 ROP read.
                        const SETUP_ATTEMPTS: u32 = 3;
                        const SETUP_RETRY_PAUSE_S: u64 = 2;
                        elog!(
                            "asha-sink: side {mac}: setup starting (ROP + PSM reads, then L2CAP)"
                        );
                        let mut side = None;
                        for attempt in 1..=SETUP_ATTEMPTS {
                            // NEVER disconnect during setup (the
                            // User's directive — the link-cycle drop
                            // Is gone). If the manager has not
                            // Connected the device yet, Connect it;
                            // Otherwise proceed on the live link.
                            if let Err(e) = gatt.ensure_connected(&mac) {
                                elog!(
                                    "asha-sink: side {mac}: Connect before setup failed \
                                     ({e}); the attempts proceed on whatever link exists"
                                );
                            }
                            match BluezSide::connect(
                                Arc::clone(&gatt),
                                Arc::clone(&resolver),
                                &mac,
                                Arc::clone(&commands),
                                link,
                            ) {
                                Ok(s) => {
                                    side = Some(s);
                                    break;
                                }
                                Err(e) if attempt < SETUP_ATTEMPTS => {
                                    // Growing pause (2 s, 4 s): absorb the
                                    // GATT churn a device connect flurry
                                    // Causes — bluez serializes ATT
                                    // Operations per connection, so a
                                    // Manager Connect storm answers the
                                    // Reads with InProgress.
                                    let pause_s = SETUP_RETRY_PAUSE_S * u64::from(attempt);
                                    elog!(
                                        "asha-sink: side {mac} setup failed (attempt \
                                         {attempt}/{SETUP_ATTEMPTS}): {e:?}; retrying in \
                                         {pause_s} s"
                                    );
                                    std::thread::sleep(std::time::Duration::from_secs(pause_s));
                                }
                                Err(e) => {
                                    elog!(
                                        "asha-sink: side {mac} setup failed (attempt \
                                         {attempt}/{SETUP_ATTEMPTS}, giving up): {e:?}"
                                    );
                                }
                            }
                        }
                        setups.lock_recover().insert(mac.clone(), false);
                        match side {
                            Some(side) => {
                                let name = alias.clone();
                                let props = *side.asha_props();
                                elog!(
                                    "asha-sink: side {mac}: attached (psm={}, caps=0x{:02x}); \
                                     creating the PipeWire stream",
                                    side.psm(),
                                    props.capabilities
                                );
                                // The aid answers Start asynchronously
                                // Via the AudioStatus notification
                                // (ACCEPTED / ILLEGAL_PARAMETER /
                                // CALL_FAILED) — the run was
                                // Blind to it (the subscription was
                                // Dead code calling a bluez method
                                // That no longer exists). Subscribe
                                // BEFORE boxing the side; the decoded
                                // Answer is the only place a Start
                                // Reject is visible.
                                let mac_cb = mac.clone();
                                let mac_cb_alias = mac.clone();
                                let path_cb = path.clone();
                                let aggregator_cb = Arc::clone(&aggregator);
                                match side.enable_status_notifications(Arc::new(
                                    move |value: Vec<u8>| {
                                        let decoded = match value.first().copied() {
                                            // Code 0 is success for Start AND Stop — the notify is
                                            // Op-agnostic (a stop ack
                                            // Prints the same code).
                                            //
                                            // The spec's AudioStatusPoint
                                            // Status codes are a SIGNED
                                            // Byte: 0 OK, -1 unknown
                                            // Command, -2 illegal
                                            // Parameters (Side.hh's enum
                                            // Adds -128 call-failed).
                                            // On the wire they arrive as
                                            // Two's-complement u8: -1 ->
                                            // 255 (0xFF), -2 -> 254
                                            // (0xFE), -128 -> 128
                                            // (0x80). The previous table
                                            // Mapped the enum values as
                                            // If they were unsigned, so
                                            // Every real-world reject
                                            // Printed as a raw "code
                                            // 254" instead of its name
                                            // (field fix: the aid
                                            // Answering Start with -2
                                            // Was the observed case).
                                            Some(0) => "OK".to_string(),
                                            Some(255) => "UNKNOWN_COMMAND".to_string(),
                                            Some(254) => "ILLEGAL_PARAMETER".to_string(),
                                            Some(128) => "CALL_FAILED".to_string(),
                                            Some(b) => format!("code {b}"),
                                            None => "(empty)".to_string(),
                                        };
                                        elog!(
                                            "asha-sink: side {mac_cb}: AudioStatus from the \
                                             aid: {decoded}"
                                        );
                                        // The last inch (the btsnoop
                                        // Finding): the aid CONFIRMS Start
                                        // With exactly this notification.
                                        // Until it is routed into the device
                                        // State machine the side never
                                        // Leaves WaitingForStream and
                                        // SendAudio refuses every frame —
                                        // The original's on-air flow (ACP
                                        // Start -> notify 0x00 -> audio
                                        // 85 ms later) never starts.
                                        // STATUS_OK = 0 (Side.hh).
                                        aggregator_cb.on_side_start_status(
                                            &path_cb,
                                            value.first() == Some(&0),
                                        );
                                    },
                                )) {
                                    Ok(sub) => {
                                        AUDIO_STATUS_SUBS
                                            .get_or_init(|| Mutex::new(Vec::new()))
                                            .lock_recover()
                                            .push((mac_cb_alias.clone(), sub));
                                    }
                                    Err(e) => {
                                        elog!(
                                            "asha-sink: side {mac}: AudioStatus subscribe \
                                             failed ({e}); the aid's Start answer will be \
                                             invisible"
                                        );
                                    }
                                }
                                aggregator.on_add_device(&path, &name, props, Box::new(side));
                                aggregator.side_ready(&path);
                            }
                            None => {
                                // The user-facing rule: a fatal setup
                                // Error EXITS the sink properly — it
                                // Never idles in a hang. With other
                                // Sides still attached the sink keeps
                                // Serving them; with none attached it
                                // Is serving nothing and shuts down
                                // (SIGTERM to self: the main thread's
                                // Sigwait runs the full clean teardown;
                                // Every thread has the signal blocked,
                                // So nothing dies mid-work).
                                if attached.load(Ordering::Relaxed) == 0 {
                                    elog!(
                                        "asha-sink: fatal: side setup failed and no sides are \
                                         attached; exiting cleanly (the manager's sink lifecycle \
                                         takes over per its restart policy)"
                                    );
                                    // SAFETY: self-termination: the
                                    // PID is THIS process (getpid from
                                    // std::process::id()) and SIGTERM is a
                                    // fixed signal; kill to self is
                                    // async-signal-safe, no memory passed.
                                    // SAFETY: see the detailed invariants above; this block holds.
                                    unsafe {
                                        libc::kill(
                                            std::process::id() as libc::pid_t,
                                            libc::SIGTERM,
                                        );
                                    }
                                }
                            }
                        }
                    });
                if let Err(e) = setup_thread {
                    self.setups.lock_recover().insert(mac_log.clone(), false);
                    elog!("asha-sink: side {mac_log}: could not spawn setup thread: {e}");
                }
            }
            ManagerEvent::DeviceDisconnected { mac } | ManagerEvent::DeviceRemoved { mac } => {
                // A disconnect while the setup thread is mid-flight:
                // The setup thread owns this device's outcome (its
                // Bounded retries re-Connect and re-try), so the
                // Pipeline and the path bookkeeping stay in place —
                // But nothing here disconnects on purpose anymore.
                if *self.setups.lock_recover().get(mac).unwrap_or(&false) {
                    elog!(
                        "asha-sink: side {mac}: disconnect during setup — the setup \
                         thread's retries own this device's outcome"
                    );
                    return;
                }
                // `OnRemoveDevice`: drop the side by path; the
                // Aggregator destroys the pipeline (and its stream)
                // When the last side goes.
                if let Some(path) = self.paths.lock_recover().remove(mac) {
                    self.aggregator.on_remove_device(&path);
                    // 0x48 hygiene: unsubscribe the side's AudioStatus
                    // Notify (the aid's CCC) when the side goes away,
                    // Instead of leaking the subscription for the
                    // Process's life.
                    drop_audio_status_subs(mac);
                }
            }
            _ => {}
        }
    }
}

/// The control path resolution (the C++ `Config::ControlSocket` +
/// DefaultSocketPath over XDG_RUNTIME_DIR; "" and "none" disable).
fn resolve_control_path(configured: &str) -> String {
    if configured.is_empty() || configured == "none" {
        // The C++ sink's DefaultSocketPath (ControlServer.cxx:
        // "$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock") — also the
        // Documented default the manager's FORWARDING_HOLD client dials.
        // Shared resolution: asha_protocol::default_socket_path().
        asha_protocol::default_socket_path().unwrap_or_default()
    } else {
        configured.to_owned()
    }
}

// SAFETY: sigset_t is a fixed-size POD kernel struct (libc's
// definition — no references, valid at all zero); sigemptyset/
// sigaddset only WRITE it, with fixed SIGINT/SIGTERM constants;
// the set is a live aligned local, exclusively borrowed.
fn termination_signals() -> libc::sigset_t {
    // SAFETY: see the detailed invariants above; this block holds.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        set
    }
}

/// Block SIGINT/SIGTERM in the calling (main) thread; threads spawned
/// Afterwards inherit the mask.
fn block_termination_signals() {
    // SAFETY: `set` is the fully-initialized sigset built above
    // (read-only borrow for the call); the null oldset is allowed by
    // pthread_sigmask's contract; the call runs before any thread
    // exists, so no concurrent signal-mask mutation can interleave.
    let set = termination_signals();
    // SAFETY: see the detailed invariants above; this block holds.
    unsafe {
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

/// Block until SIGINT or SIGTERM (the signal mask + sigwait pattern —
/// No async-signal-safety concerns, no handler races; the mask was
/// Installed first thing in `main`).
fn wait_for_signal() {
    // SAFETY: `set` is the initialized sigset (read-only borrow);
    // sigwait WRITES signum — a valid aligned local — and returns a
    // fully-checked error code; the signal mask was installed before
    // any thread spawned (block_termination_signals in main).
    let set = termination_signals();
    // SAFETY: see the detailed invariants above; this block holds.
    unsafe {
        let mut signum: libc::c_int = 0;
        loop {
            if libc::sigwait(&set, &mut signum) == 0
                && (signum == libc::SIGINT || signum == libc::SIGTERM)
            {
                return;
            }
        }
    }
}
