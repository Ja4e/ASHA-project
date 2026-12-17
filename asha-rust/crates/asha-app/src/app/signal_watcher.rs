// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Follow-up: the dedicated signal watcher.
//!
//! `main` blocks SIGINT/SIGTERM/SIGHUP BEFORE the first thread
//! Spawns, so every thread inherits the block and the signals PEND
//! (process queue) instead of racing default dispositions or
//! Handlers. This watcher owns a `signalfd` over that set plus a
//! Stop pipe, and `poll(2)`s both:
//!
//! * a termination signal converts into the caller's callback AT
//!   oNCE (the production callback sets the existing shutdown event
//!   — the main loop's `wait_timeout` wakes on the set, so the
//!   0.5 s tick no longer gates signal response) and is then
//!   re-armed — repeated signals are acknowledged, never turned
//!   into duplicate shutdown requests (the event is idempotent);
//! * the stop byte terminates the thread cleanly (bounded join).
//!
//! Safety: the callback runs on THIS thread, not in a signal
//! Handler — it is ordinary code, but it must stay lock-free (the
//! Production callback is an atomic store + event set + notify).
//! `EINTR` (e.g. the GUI-reopen poke's handler) retries the poll.
//! The watcher holds no application locks, so it cannot deadlock
//! Shutdown; `stop` joins it bounded.
//!
//! Fallback: if the block, `signalfd`, the pipe or the thread
//! Cannot start, `unblock_shutdown_signals` + the legacy
//! `libc::signal` atomic-flip handlers (observed at the main-loop
//! Tick) remain the documented compatibility path.
use asha_core::poison::PoisonPolicy;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

static SIGNALS_BLOCKED: AtomicBool = AtomicBool::new(false);

fn fill_set() -> libc::sigset_t {
    // SAFETY: sigset_t is a fixed-size POD kernel struct (valid at
    // all zero, no references); sigemptyset/sigaddset only WRITE
    // the live aligned local with fixed SIGINT/SIGTERM/SIGHUP
    // constants — a fully-initialized set is returned.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: see the detailed invariants above; this block holds.
    unsafe {
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGHUP);
    }
    set
}

/// Block the termination signal set in the CALLING thread. Call from
/// `main` BEFORE the first thread spawn: every later thread
/// Inherits the block, so the signals pend for this watcher's
/// `signalfd`. Returns whether the mask was applied (on failure the
/// Caller keeps the legacy handler path).
pub fn block_shutdown_signals() -> bool {
    let set = fill_set();
    // SAFETY: pthread_sigmask(2) on the calling thread with a local set.
    let ok = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) == 0 };
    if ok {
        SIGNALS_BLOCKED.store(true, Ordering::SeqCst);
    }
    ok
}

/// Whether `block_shutdown_signals` succeeded in this process (the
/// Watcher path is only eligible then).
pub fn signals_blocked_process_wide() -> bool {
    SIGNALS_BLOCKED.load(Ordering::SeqCst)
}

/// Unblock the termination set in the calling thread — the legacy
/// `libc::signal` fallback path needs delivery, not pending.
pub fn unblock_shutdown_signals() -> bool {
    let set = fill_set();
    // SAFETY: pthread_sigmask(2) on the calling thread with a local set.
    unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) == 0 }
}

/// The dedicated watcher. `stop` is idempotent and bounded; `Drop`
/// Stops too. The watcher's thread id is published for thread-directed
/// Test delivery (`tgkill`) — production signals arrive process-directed.
pub struct SignalWatcher {
    stop_write: Mutex<Option<std::os::unix::io::RawFd>>,
    tid: Arc<AtomicU32>,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
    stop_requested: AtomicBool,
}

impl SignalWatcher {
    /// Start the watcher thread. `on_signal` runs once per CONVERTED
    /// Termination signal (it must be lock-free and fast). `None`
    /// When the signalfd/pipe/thread could not be created — the
    /// Caller then installs its documented fallback.
    pub fn start(on_signal: impl Fn() + Send + 'static) -> Option<Arc<Self>> {
        let set = fill_set();
        // SAFETY: signalfd(2) over the local set; the fd is owned by
        // The watcher thread (FdGuard closes it on every exit path).
        let sigfd = unsafe { libc::signalfd(-1, &set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC) };
        if sigfd < 0 {
            return None;
        }
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: pipe2(2) with O_NONBLOCK|O_CLOEXEC; both ends owned
        // Below (read: the thread, write: this struct).
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            // SAFETY: close(2) the signalfd we just created on failure.
            unsafe { libc::close(sigfd) };
            return None;
        }
        let (stop_read, stop_write) = (fds[0], fds[1]);
        let tid = Arc::new(AtomicU32::new(0));
        let publish = Arc::clone(&tid);
        // SAFETY: thread spawn; the closure owns sigfd + stop_read.
        let spawned = std::thread::Builder::new()
            .name("asha-signal-watch".into())
            .spawn(move || {
                // SAFETY: gettid(2) — our own thread id.
                publish.store(
                    unsafe { libc::syscall(libc::SYS_gettid) as u32 },
                    Ordering::SeqCst,
                );
                watcher_loop(sigfd, stop_read, Box::new(on_signal));
            });
        match spawned {
            Ok(handle) => Some(Arc::new(SignalWatcher {
                stop_write: Mutex::new(Some(stop_write)),
                tid,
                join: Mutex::new(Some(handle)),
                stop_requested: AtomicBool::new(false),
            })),
            Err(_) => {
                // SAFETY: close(2) the three fds we created.
                unsafe {
                    libc::close(sigfd);
                    libc::close(stop_read);
                    libc::close(stop_write);
                }
                None
            }
        }
    }

    /// The watcher thread's id (0 until published) — for
    /// Thread-directed signal delivery in tests.
    pub fn watcher_tid(&self) -> u32 {
        self.tid.load(Ordering::SeqCst)
    }

    /// Stop the watcher: wake the poll, join the thread. Idempotent
    /// And bounded (the poll wakes on the stop byte at once; the
    /// Callback never blocks).
    pub fn stop(&self) {
        if !self.stop_requested.swap(true, Ordering::SeqCst) {
            if let Some(fd) = *self.stop_write.lock_recover() {
                let mut tries = 0;
                // EINTR retries; EPIPE (thread already gone, read end
                // Closed) and EAGAIN (impossible: one byte, empty
                // Pipe) just stop — the join below handles both.
                while tries < 3 {
                    // SAFETY: write(2) of one byte to the owned pipe.
                    let n = unsafe { libc::write(fd, &1u8 as *const u8 as *const libc::c_void, 1) };
                    if n >= 0 {
                        break;
                    }
                    if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                        break;
                    }
                    tries += 1;
                }
            }
        }
        if let Some(handle) = self.join.lock_recover().take() {
            // A panicking watcher joins with Err: ignored, never
            // Propagated into the shutdown sequence.
            let _ = handle.join();
        }
    }
}

impl Drop for SignalWatcher {
    fn drop(&mut self) {
        self.stop();
        if let Some(fd) = self.stop_write.lock_recover().take() {
            // SAFETY: close(2) the write end this struct owned.
            unsafe { libc::close(fd) };
        }
    }
}

/// Closes an fd on every exit path (including a panic mid-loop).
struct FdGuard(std::os::unix::io::RawFd);
impl Drop for FdGuard {
    fn drop(&mut self) {
        // SAFETY: close(2) on an fd owned exactly once.
        unsafe { libc::close(self.0) };
    }
}

/// The watcher body: poll the signalfd and the stop pipe; convert
/// Each drained termination signal through the callback; exit on the
/// Stop byte or an unrecoverable poll error.
fn watcher_loop(
    sigfd: std::os::unix::io::RawFd,
    stop_read: std::os::unix::io::RawFd,
    on_signal: Box<dyn Fn() + Send>,
) {
    let _sig_guard = FdGuard(sigfd);
    let _stop_guard = FdGuard(stop_read);
    loop {
        let mut fds = [
            libc::pollfd {
                fd: sigfd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stop_read,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: poll(2) over two owned fds, blocking.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return; // unrecoverable: degrade to no watcher (stop joins)
        }
        // Stop wins even with a signal pending: the app is exiting.
        if fds[1].revents & libc::POLLIN != 0 {
            return;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            // Drain everything queued (repeated signals become
            // Multiple acknowledged callbacks; the target event is
            // Idempotent).
            // SAFETY: signalfd_siginfo is a POD struct of plain
            // integers/arrays (128 bytes, valid at all zero, no
            // references); the read(2) below WRITES at most
            // sizeof(signalfd_siginfo) into it and checks the count.
            let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
            loop {
                // SAFETY: read(2) of one signalfd_siginfo from the
                // Nonblocking fd; short/EAGAIN = drained.
                let got = unsafe {
                    libc::read(
                        sigfd,
                        &mut info as *mut _ as *mut libc::c_void,
                        std::mem::size_of::<libc::signalfd_siginfo>(),
                    )
                };
                if got != std::mem::size_of::<libc::signalfd_siginfo>() as isize {
                    break;
                }
                let sig = info.ssi_signo as libc::c_int;
                if matches!(sig, libc::SIGINT | libc::SIGTERM | libc::SIGHUP) {
                    on_signal();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Thread-directed signal delivery: `tgkill` to the watcher's own
    /// Thread pends on ITS queue (the watcher blocks the set — it
    /// Inherited the block from the spawning test thread), so sibling
    /// Test threads are never touched and no default disposition can
    /// Fire. This is exactly the delivery path the production
    /// Process-directed signals take through the shared queue.
    fn deliver_to_watcher(w: &SignalWatcher, sig: libc::c_int) {
        let pid = std::process::id() as libc::pid_t;
        let tid = w.watcher_tid() as libc::pid_t;
        assert_ne!(tid, 0, "watcher tid published");
        // SAFETY: tgkill(2) — thread-directed signal to the watcher.
        let r = unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, sig) };
        assert_eq!(r, 0, "tgkill delivered");
    }

    fn wait_until(deadline: Duration, cond: impl Fn() -> bool) -> bool {
        let end = Instant::now() + deadline;
        while Instant::now() < end {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        cond()
    }

    #[test]
    fn block_and_unblock_roundtrip() {
        assert!(block_shutdown_signals());
        assert!(signals_blocked_process_wide());
        assert!(unblock_shutdown_signals());
        // Re-block for the other tests in this module (thread-local
        // Mask; each test thread blocks for itself).
        assert!(block_shutdown_signals());
    }

    #[test]
    fn termination_signal_converts_to_the_event_within_the_latency_budget() {
        assert!(block_shutdown_signals());
        let hit = Arc::new(AtomicU32::new(0));
        let event = Arc::new(asha_core::state::EventFlag::new());
        let w = SignalWatcher::start({
            let hit = Arc::clone(&hit);
            let event = Arc::clone(&event);
            move || {
                hit.fetch_add(1, Ordering::SeqCst);
                event.set();
            }
        })
        .expect("watcher started");
        assert!(wait_until(Duration::from_secs(2), || w.watcher_tid() != 0));
        let t0 = Instant::now();
        deliver_to_watcher(&w, libc::SIGTERM);
        assert!(
            wait_until(Duration::from_secs(1), || event.is_set()),
            "the signal must convert into the event"
        );
        let latency = t0.elapsed();
        println!("SIGTERM -> event latency: {latency:?}");
        // The legacy tick path answered in up to 500 ms (measured mean
        // 577 ms end-to-end); the watcher must beat the tick by an
        // Order of magnitude.
        assert!(latency < Duration::from_millis(100), "latency {latency:?}");
        assert_eq!(hit.load(Ordering::SeqCst), 1);
        w.stop();
    }

    #[test]
    fn sigint_converts_the_same_way() {
        assert!(block_shutdown_signals());
        let event = Arc::new(asha_core::state::EventFlag::new());
        let w = SignalWatcher::start({
            let event = Arc::clone(&event);
            move || event.set()
        })
        .expect("watcher started");
        assert!(wait_until(Duration::from_secs(2), || w.watcher_tid() != 0));
        deliver_to_watcher(&w, libc::SIGINT);
        assert!(wait_until(Duration::from_secs(1), || event.is_set()));
        w.stop();
    }

    #[test]
    fn repeated_signals_are_acknowledged_and_stay_idempotent() {
        assert!(block_shutdown_signals());
        let hit = Arc::new(AtomicU32::new(0));
        let event = Arc::new(asha_core::state::EventFlag::new());
        let w = SignalWatcher::start({
            let hit = Arc::clone(&hit);
            let event = Arc::clone(&event);
            move || {
                hit.fetch_add(1, Ordering::SeqCst);
                event.set();
            }
        })
        .expect("watcher started");
        assert!(wait_until(Duration::from_secs(2), || w.watcher_tid() != 0));
        deliver_to_watcher(&w, libc::SIGTERM);
        deliver_to_watcher(&w, libc::SIGINT);
        deliver_to_watcher(&w, libc::SIGHUP);
        assert!(
            wait_until(Duration::from_secs(1), || hit.load(Ordering::SeqCst) >= 3),
            "each signal is acknowledged (drained, not coalesced away)"
        );
        assert!(event.is_set(), "the event is set — and idempotent");
        // The watcher is still alive and convertible after the burst.
        deliver_to_watcher(&w, libc::SIGTERM);
        assert!(wait_until(Duration::from_secs(1), || hit
            .load(Ordering::SeqCst)
            >= 4));
        w.stop();
    }

    #[test]
    fn stop_terminates_the_watcher_cleanly_without_firing() {
        assert!(block_shutdown_signals());
        let hit = Arc::new(AtomicU32::new(0));
        let w = SignalWatcher::start({
            let hit = Arc::clone(&hit);
            move || {
                hit.fetch_add(1, Ordering::SeqCst);
            }
        })
        .expect("watcher started");
        assert!(wait_until(Duration::from_secs(2), || w.watcher_tid() != 0));
        let t0 = Instant::now();
        w.stop();
        assert!(t0.elapsed() < Duration::from_secs(2), "stop is bounded");
        w.stop(); // idempotent
        assert_eq!(hit.load(Ordering::SeqCst), 0, "never fired");
    }
}
