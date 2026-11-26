//! Pidfd: the Linux process file descriptor (the event-driven
//! Child-wait foundation).
//!
//! A pidfd is a kernel handle to a process: `poll(2)` on it reports
//! `POLLIN` exactly when the process exits (and stays readable), and
//! `pidfd_send_signal(2)` can never hit a reused PID — the kernel
//! Keeps the reference. This is what lets the bounded death waits
//! (the 200 ms `ASHA.KILL_POLL_INTERVAL` poll and the 20 ms
//! `try_wait` slices) collapse into ONE bounded `poll` call with zero
//! Intermediate wake-ups.
//!
//! Ownership rules are unchanged: opening a pidfd does NOT reap the
//! Child; the parent still owns `waitpid`/`Child::wait`. Kernels
//! Before 5.3 (or a process that already exited AND was reaped)
//! Answer `pidfd_open` with an error: every API here then reports
//! `None`/`false` and callers keep their documented fallback polling
//! — the fallback, not the event path, is the compatibility surface.
use std::fmt;
use std::os::unix::io::RawFd;
use std::time::Duration;

/// `SYS_pidfd_open` (5.3+; x86_64/aarch64 share the number).
const SYS_PIDFD_OPEN: libc::c_long = 434;
/// `SYS_pidfd_send_signal` (5.1+).
const SYS_PIDFD_SEND_SIGNAL: libc::c_long = 424;

/// A kernel process handle. Cheap to hold; closing it never signals
/// Or reaps the target.
pub struct Pidfd {
    fd: RawFd,
}

impl Pidfd {
    /// `pidfd_open(2)` for `pid`. `None` when this kernel has no
    /// Pidfds (`ENOSYS`/`EINVAL`) or the process is already gone AND
    /// Reaped (`ESRCH`) — callers treat both as "use the fallback";
    /// For an unreaped zombie child the open SUCCEEDS and the fd is
    /// Immediately readable, so "process already exited" is handled
    /// By the normal wait, not by this error.
    pub fn open(pid: u32) -> Option<Pidfd> {
        // SAFETY: a raw syscall with scalar arguments; the returned
        // Fd is validated below.
        let fd = unsafe { libc::syscall(SYS_PIDFD_OPEN, pid as libc::pid_t, 0u32) as libc::c_int };
        if fd < 0 {
            return None;
        }
        Some(Pidfd { fd })
    }

    /// Block until the process exits or `timeout` elapses. Returns
    /// Whether the exit was observed. Never reaps: the parent still
    /// Calls `waitpid`/`Child::wait` afterwards (a zombie stays
    /// Readable, so a later re-check also returns true).
    ///
    /// A zero timeout is a pure poll: `false` means "still running",
    /// Not "unusable". `EINTR` (a caught signal mid-wait — e.g. the
    /// GUI-reopen poke) retries with the REMAINING budget: the stray
    /// Signal can neither abort the wait nor extend it past the
    /// Deadline. Other poll errors report `false` — callers fail
    /// Safe (kill + reap), exactly like a timeout.
    pub fn wait_exited(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let ms = match left.as_millis() {
                0 if timeout.is_zero() => 0,
                0 => 1, // sub-millisecond remainder: one tick of grace
                m => m.min(i32::MAX as u128) as i32,
            };
            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll(2) on one owned fd with a bounded timeout.
            let n = unsafe { libc::poll(&mut pfd as *mut libc::pollfd, 1, ms) };
            if n > 0 {
                return (pfd.revents & libc::POLLIN) != 0;
            }
            if n == 0 {
                return false;
            }
            let interrupted = std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
            if !interrupted || std::time::Instant::now() >= deadline {
                return false;
            }
            // EINTR with budget left: retry.
        }
    }

    /// `pidfd_send_signal(2)`: the PID-reuse-safe signal. Returns
    /// Whether the kernel accepted it.
    pub fn send_signal(&self, signal: libc::c_int) -> bool {
        // SAFETY: a raw syscall with scalar arguments.
        let r = unsafe {
            libc::syscall(
                SYS_PIDFD_SEND_SIGNAL,
                self.fd,
                signal as libc::c_int,
                std::ptr::null::<libc::c_void>(),
                0u32,
            )
        };
        r == 0
    }

    /// The raw fd (for callers that fold it into their own `poll`
    /// Sets, e.g. the sink's output reader).
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}

impl Drop for Pidfd {
    fn drop(&mut self) {
        // SAFETY: close(2) on an fd this struct owns exactly once.
        unsafe { libc::close(self.fd) };
    }
}

impl fmt::Debug for Pidfd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pidfd({})", self.fd)
    }
}

/// Whether this kernel supports pidfds (probed once by callers that
/// Want to decide the path up front).
pub fn kernel_supported() -> bool {
    Pidfd::open(std::process::id()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pidfd_open_works_on_this_kernel() {
        // 5.3+ kernels (this deployment: 5.10) answer the open for
        // Our own pid.
        assert!(kernel_supported());
    }

    #[test]
    fn a_live_process_never_reports_an_exit() {
        let fd = Pidfd::open(std::process::id()).expect("pidfd for self");
        // Zero timeout = pure poll: still running.
        assert!(!fd.wait_exited(Duration::ZERO));
        // A short bounded wait on a live process: times out, no exit.
        assert!(!fd.wait_exited(Duration::from_millis(50)));
    }

    #[test]
    fn a_child_exit_is_observed_immediately() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 30 & wait") // survives a stray SIGTERM to the pgid? no — keep it simple
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("child");
        let pid = child.id();
        let fd = Pidfd::open(pid).expect("pidfd for the child");
        let _ = child.kill();
        let _ = child.wait();
        // After the reap the pidfd is still readable (it held the
        // Kernel's reference): the exit is observed, not missed.
        assert!(fd.wait_exited(Duration::from_secs(2)));
    }

    #[test]
    fn a_reaped_pid_reports_no_handle() {
        let mut child = std::process::Command::new("true")
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("child");
        let pid = child.id();
        let _ = child.wait();
        // Fully reaped and gone: open fails; the caller's fallback
        // (the bookkeeping flags) is the correct source.
        assert!(Pidfd::open(pid).is_none());
    }

    extern "C" fn noop_signal(_sig: libc::c_int) {}

    #[test]
    fn an_interrupted_poll_retries_with_the_remaining_budget() {
        // A caught (handler-installed) signal EINTRs the mid-wait
        // Poll; the wait must retry with its REMAINING budget and
        // Still observe the exit — never abort early into the
        // Timeout/kill path, never run past the deadline.
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 0.5")
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("child");
        let fd = Pidfd::open(child.id()).expect("pidfd");
        // A helper thread pokes SIGUSR2 (no-op handler) at the
        // Waiting thread 150 ms in: the poll EINTRs mid-wait.
        // SAFETY: a no-op handler is process-wide, so the poke can
        // Never trigger a default disposition anywhere.
        unsafe {
            libc::signal(
                libc::SIGUSR2,
                noop_signal as *const () as libc::sighandler_t,
            );
        }
        let pid = std::process::id() as libc::pid_t;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            // SAFETY: kill(2), process-directed, handler installed.
            unsafe { libc::kill(pid, libc::SIGUSR2) };
        });
        let t0 = std::time::Instant::now();
        assert!(fd.wait_exited(Duration::from_secs(4)));
        assert!(t0.elapsed() < Duration::from_secs(3));
        let _ = child.wait();
    }

    #[test]
    fn signals_travel_the_pidfd_safely() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("trap '' TERM; sleep 30")
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("child");
        let fd = Pidfd::open(child.id()).expect("pidfd for the child");
        // The child ignores SIGTERM; the send must still be accepted.
        assert!(fd.send_signal(libc::SIGTERM));
        let _ = child.kill();
        assert!(fd.wait_exited(Duration::from_secs(2)));
        let _ = child.wait();
    }
}
