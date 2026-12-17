// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the long-lived `pactl subscribe` event source.
//!
//! One subscriber PROCESS serves the whole application session — a
//! `pactl` spawn per incoming event (the legacy shape: a spawn
//! Per poll tick) is exactly what this replaces. The reader thread:
//!
//! * spawns `pactl subscribe` once and keeps it alive;
//! * parses its `Event 'kind' on facility 'name'` lines into
//!   [`PulseEvent`]s and broadcasts them to every listener channel;
//! * when the child exits while not stopped (the audio server went
//!   away — the subscription process is the server-liveness
//!   detector), announces [`PulseEvent::ServerRestarted`] and
//!   respawns with a bounded backoff (0.5 s doubling, 8 s cap);
//! * `stop` sets the flag, kills the child (the read unblocks)
//!   and joins the thread — bounded, idempotent.
//!
//! Sinks report their NAME in the event line; modules report their
//! INDEX (`on module #42`) — module events therefore carry the index
//! And consumers treat ANY module event as a reconciliation trigger.
use asha_core::poison::PoisonPolicy;
use std::io::BufRead;
use std::os::unix::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The event line kinds pactl reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseEventKind {
    New,
    Change,
    Remove,
}

/// One parsed server event (or a synthesized restart marker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PulseEvent {
    /// A sink appeared/changed/was removed (named).
    Sink { kind: PulseEventKind, name: String },
    /// A module event (pactl reports the INDEX, not the name).
    Module { kind: PulseEventKind, id: String },
    /// `Event 'change' on server` (e.g. the default sink moved).
    ServerChanged,
    /// The subscription process died and respawned: the audio server
    /// Restarted. Consumers MUST re-enumerate and drop stale
    /// Server-side bookkeeping.
    ServerRestarted,
    /// Any other facility (client, card, sink_input,...).
    Other,
}

impl PulseEvent {
    /// Whether the event can change the pactl topology this app
    /// Manages (sinks, modules, the server itself).
    pub fn is_audio_relevant(&self) -> bool {
        !matches!(self, PulseEvent::Other)
    }

    /// Whether the event is specifically about `name` (a sink event
    /// For that exact sink, or a server restart).
    pub fn concerns_sink(&self, name: &str) -> bool {
        match self {
            PulseEvent::Sink { name: n, .. } => n == name,
            PulseEvent::ServerRestarted => true,
            _ => false,
        }
    }
}

/// Parse one `pactl subscribe` output line.
fn parse_event_line(line: &str) -> Option<PulseEvent> {
    let rest = line.strip_prefix("Event '")?;
    let (kind, rest) = rest.split_once('\'')?;
    let kind = match kind {
        "new" => PulseEventKind::New,
        "change" => PulseEventKind::Change,
        "remove" => PulseEventKind::Remove,
        _ => return Some(PulseEvent::Other),
    };
    let rest = rest.strip_prefix(" on ")?;
    // "facility 'name'" | "facility #index" | "server"
    let (facility, tail) = match rest.split_once(' ') {
        Some((f, t)) => (f, Some(t.trim())),
        None => (rest, None),
    };
    let unquote = |s: &str| s.trim().trim_matches('\'').to_owned();
    match facility {
        "sink" => Some(PulseEvent::Sink {
            kind,
            name: unquote(tail?),
        }),
        "module" => Some(PulseEvent::Module {
            kind,
            id: tail?.trim_start_matches('#').to_owned(),
        }),
        "server" => Some(PulseEvent::ServerChanged),
        _ => Some(PulseEvent::Other),
    }
}

/// The narrow event-source boundary the combiner's event-driven wait
/// Consumes: tests script it without a process; the production
/// Implementation is a [`PulseChannel`]. `Send` only — the reference
/// Stays on the calling thread.
pub trait PulseEventSource: Send {
    /// Block up to `bound` for the next event (a futex-grade wait;
    /// `None` = the bound elapsed).
    fn recv_timeout(&self, bound: Duration) -> Option<PulseEvent>;
    /// Take an already-queued event without blocking (burst
    /// Coalescing).
    fn try_recv(&self) -> Option<PulseEvent>;
}

///: a factory of per-caller event sources. The dual start
/// Runs one wait per routing side CONCURRENTLY, so each side thread
/// Takes its OWN source from the factory (a `PulseSubscriber`
/// Listener channel per side; a native backend hands out registry
/// Listener channels). `Send + Sync` because the factory reference is
/// Shared by the side threads.
pub trait EventSourceFactory: Send + Sync {
    fn source(&self) -> Box<dyn PulseEventSource>;
}

/// One listener's channel into the subscriber's broadcast.
pub struct PulseChannel {
    rx: Receiver<PulseEvent>,
}

impl PulseEventSource for PulseChannel {
    fn recv_timeout(&self, bound: Duration) -> Option<PulseEvent> {
        self.rx.recv_timeout(bound).ok()
    }
    fn try_recv(&self) -> Option<PulseEvent> {
        self.rx.try_recv().ok()
    }
}

impl EventSourceFactory for PulseSubscriber {
    /// One listener channel per caller (each side of a dual start
    /// Gets its own copy of every event).
    fn source(&self) -> Box<dyn PulseEventSource> {
        Box::new(self.listen())
    }
}

struct Inner {
    txs: Mutex<Vec<std::sync::mpsc::Sender<PulseEvent>>>,
    stop: AtomicBool,
    /// The live child's pid (killed by `stop` so the reader's
    /// Blocking line read unblocks at once).
    child_pid: Mutex<Option<u32>>,
    /// Whether the first spawn ever succeeded (the caller decides the
    /// Event-vs-fallback path from this).
    started_ok: AtomicBool,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Inner {
    fn broadcast(&self, ev: PulseEvent) {
        let mut txs = self.txs.lock_recover();
        txs.retain(|tx| tx.send(ev.clone()).is_ok());
    }
}

/// The long-lived `pactl subscribe` subscription .
pub struct PulseSubscriber {
    inner: Arc<Inner>,
}

impl PulseSubscriber {
    /// Start the reader thread (the child spawns on the thread; a
    /// Missing binary or a down server just retries with backoff —
    /// `alive` stays false and callers keep the poll fallback).
    pub fn start_with_backoff_cap(program: impl Into<String>, cap: Duration) -> Arc<Self> {
        let inner = Arc::new(Inner {
            txs: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            child_pid: Mutex::new(None),
            started_ok: AtomicBool::new(false),
            join: Mutex::new(None),
        });
        let spawned = std::thread::Builder::new()
            .name("asha-pulse-subscribe".into())
            .spawn({
                let inner = Arc::clone(&inner);
                let program: String = program.into();
                move || reader(inner, program, cap)
            });
        match spawned {
            Ok(handle) => *inner.join.lock_recover() = Some(handle),
            Err(e) => {
                // No reader thread: `alive` stays false and callers keep
                // their polling fallback, exactly as when spawns fail later.
                eprintln!("asha-audio: could not spawn pulse subscribe reader thread: {e}");
            }
        }
        Arc::new(PulseSubscriber { inner })
    }

    /// [`Self::start_with_backoff_cap`] with the r16 cap (8 s).
    pub fn start(program: impl Into<String>) -> Arc<Self> {
        Self::start_with_backoff_cap(program, BACKOFF_CAP)
    }

    /// Register a listener; events after this point are delivered on
    /// The returned channel (each listener gets its own copy).
    pub fn listen(&self) -> PulseChannel {
        let (tx, rx) = std::sync::mpsc::channel();
        self.inner.txs.lock_recover().push(tx);
        PulseChannel { rx }
    }

    /// Whether a subscription child is (or ever was) alive.
    pub fn alive(&self) -> bool {
        self.inner.started_ok.load(Ordering::SeqCst)
    }

    /// Stop: flag, kill the child, join the reader. Idempotent and
    /// Bounded (the kill unblocks the read; the backoff sleeps are
    /// Stop-sliced).
    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        if let Some(pid) = self.inner.child_pid.lock_recover().take() {
            // SAFETY: kill(2) on the child's own process group (the
            // Negative pid); ESRCH (already gone) is fine to ignore.
            // The group kill reaps the whole tree — the direct child
            // Alone would leave grandchildren holding the pipe.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
        if let Some(h) = self.inner.join.lock_recover().take() {
            let _ = h.join();
        }
    }
}

impl Drop for PulseSubscriber {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The reconnect backoff: 0.5 s doubling, capped at 8 s.
const BACKOFF_BASE: Duration = Duration::from_millis(500);
const BACKOFF_CAP: Duration = Duration::from_secs(8);

fn reader(inner: Arc<Inner>, program: String, cap: Duration) {
    let mut backoff = BACKOFF_BASE;
    while !inner.stop.load(Ordering::SeqCst) {
        // Own process group : stop must be able to kill
        // The WHOLE tree — killing only the direct child left an
        // Orphaned grandchild holding the stdout pipe open, and the
        // Reader then blocked on EOF until it exited on its own.
        let mut child = match std::process::Command::new(&program)
            .arg("subscribe")
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .stdin(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                // Pactl missing or the server socket down: retry at
                // The backoff pace (stop-sliced).
                backoff_sleep(&inner, backoff);
                // r17 (AUDIO.PULSE_BACKOFF_CAP_S): 0 = unbounded —
                // the doubling never stops (stop still slices it).
                backoff = if cap.is_zero() {
                    backoff.saturating_mul(2)
                } else {
                    backoff.saturating_mul(2).min(cap)
                };
                continue;
            }
        };
        // Store the live child pid and honor a stop that already
        // arrived under the SAME lock `stop()` uses: without this
        // check, a stop racing the spawn could set the flag and observe
        // child_pid=None, join the reader, and then the reader would
        // block on a silent child's stdout pipe forever.
        let stopped_before_read = {
            let mut slot = inner.child_pid.lock_recover();
            if inner.stop.load(Ordering::SeqCst) {
                true
            } else {
                *slot = Some(child.id());
                false
            }
        };
        if stopped_before_read {
            // SAFETY: kill(2) on the child's own process group (the
            // negative pid) — the child was just spawned by this
            // reader and is not yet exposed anywhere else.
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.wait();
            break;
        }
        inner.started_ok.store(true, Ordering::SeqCst);
        backoff = BACKOFF_BASE;
        if let Some(stdout) = child.stdout.take() {
            for line in std::io::BufReader::new(stdout).lines() {
                if inner.stop.load(Ordering::SeqCst) {
                    break;
                }
                match line {
                    Ok(l) => {
                        if let Some(ev) = parse_event_line(&l) {
                            inner.broadcast(ev);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        let _ = child.wait();
        *inner.child_pid.lock_recover() = None;
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        // The child died while we still want events: the server went
        // Away (or pactl crashed). Announce the restart BEFORE the
        // Respawn so consumers re-enumerate and drop stale
        // Server-side bookkeeping; the respawn then re-arms the
        // Event flow.
        inner.broadcast(PulseEvent::ServerRestarted);
        backoff_sleep(&inner, backoff);
        backoff = if cap.is_zero() {
            backoff.saturating_mul(2)
        } else {
            backoff.saturating_mul(2).min(cap)
        };
    }
}

/// Sleep `bound` in 500 ms stop-checked slices (bounded stop latency,
/// No busy loop: each slice is a kernel sleep — a down server retries
/// The spawn at most twice per second instead of ten times).
fn backoff_sleep(inner: &Inner, bound: Duration) {
    let deadline = std::time::Instant::now() + bound;
    while !inner.stop.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        std::thread::sleep(left.min(Duration::from_millis(500)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sink_module_and_server_lines() {
        assert_eq!(
            parse_event_line("Event 'new' on sink 'asha_sink'"),
            Some(PulseEvent::Sink {
                kind: PulseEventKind::New,
                name: "asha_sink".into()
            })
        );
        assert_eq!(
            parse_event_line("Event 'remove' on module #42"),
            Some(PulseEvent::Module {
                kind: PulseEventKind::Remove,
                id: "42".into()
            })
        );
        assert_eq!(
            parse_event_line("Event 'change' on server"),
            Some(PulseEvent::ServerChanged)
        );
        assert_eq!(
            parse_event_line("Event 'new' on client #7"),
            Some(PulseEvent::Other)
        );
        assert_eq!(parse_event_line("not an event"), None);
    }

    #[test]
    fn relevance_and_sink_matching() {
        let ev = PulseEvent::Sink {
            kind: PulseEventKind::New,
            name: "asha_sink".into(),
        };
        assert!(ev.is_audio_relevant());
        assert!(ev.concerns_sink("asha_sink"));
        assert!(!ev.concerns_sink("bt_sink"));
        assert!(!PulseEvent::Other.is_audio_relevant());
        assert!(PulseEvent::ServerRestarted.concerns_sink("anything"));
    }

    /// A script double for `pactl subscribe`: prints lines, then
    /// Either sleeps (alive) or exits (server gone).
    fn script(dir: &std::path::Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("fake-pactl");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_str().unwrap().to_owned()
    }

    #[test]
    fn subscriber_delivers_events_and_stops_promptly() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = script(
            dir.path(),
            "echo \"Event 'new' on sink 'asha_sink'\"; \
             echo \"Event 'remove' on module #9\"; \
             echo \"Event 'change' on server\"; sleep 30",
        );
        let sub = PulseSubscriber::start(&cmd);
        let ch = sub.listen();
        let a = ch
            .recv_timeout(Duration::from_secs(2))
            .expect("first event");
        assert_eq!(
            a,
            PulseEvent::Sink {
                kind: PulseEventKind::New,
                name: "asha_sink".into()
            }
        );
        let b = ch
            .recv_timeout(Duration::from_secs(2))
            .expect("second event");
        assert_eq!(
            b,
            PulseEvent::Module {
                kind: PulseEventKind::Remove,
                id: "9".into()
            }
        );
        let c = ch
            .recv_timeout(Duration::from_secs(2))
            .expect("third event");
        assert_eq!(c, PulseEvent::ServerChanged);
        assert!(sub.alive());
        let t0 = std::time::Instant::now();
        sub.stop();
        assert!(t0.elapsed() < Duration::from_secs(2), "stop must be prompt");
        // Idempotent.
        sub.stop();
    }

    #[test]
    fn server_exit_is_reported_as_restart() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = script(
            dir.path(),
            "echo \"Event 'new' on sink 'asha_sink'\"; sleep 0.2; exit 0",
        );
        let sub = PulseSubscriber::start(&cmd);
        let ch = sub.listen();
        // The sink event first...
        let _ = ch.recv_timeout(Duration::from_secs(2)).expect("event");
        //...then the child exits: the restart marker arrives.
        let marker = ch
            .recv_timeout(Duration::from_secs(3))
            .expect("restart marker");
        assert_eq!(marker, PulseEvent::ServerRestarted);
        sub.stop();
    }

    #[test]
    fn immediate_stop_racing_the_child_spawn_never_hangs() {
        let dir = tempfile::tempdir().unwrap();
        // A silent subscriber (no output) is the worst case: if stop
        // misses the child pid, the reader blocks on the pipe forever.
        let cmd = script(dir.path(), "sleep 30");
        for _ in 0..25 {
            let sub = PulseSubscriber::start(&cmd);
            let t0 = std::time::Instant::now();
            sub.stop();
            assert!(
                t0.elapsed() < Duration::from_secs(2),
                "stop raced the spawn and hung for {:?}",
                t0.elapsed()
            );
        }
    }

    #[test]
    fn a_missing_binary_yields_no_events() {
        let sub = PulseSubscriber::start("/nonexistent/pactl-double");
        let ch = sub.listen();
        assert!(!sub.alive());
        assert!(ch.recv_timeout(Duration::from_millis(300)).is_none());
        let t0 = std::time::Instant::now();
        sub.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}
