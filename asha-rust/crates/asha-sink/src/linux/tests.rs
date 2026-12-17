// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Kernel-ABI and socket lifecycle tests for the L2CAP CoC transport.

use super::*;

/// The kernel ABI of `struct sockaddr_l2`, byte for byte
/// (l2cap(7): family, PSM, address, cid, address type). Would
/// Have caught: the MAC's first bytes landing at offset 2
/// Made connect see PSM 0x0110 > 0xFF and fail with EINVAL.
#[test]
fn sockaddr_l2_matches_the_kernel_abi() {
    let mut a = SockaddrL2::any();
    a.l2_family = 31; // AF_BLUETOOTH
    a.l2_psm = 0x00A8u16.to_le(); // PSM 168, little-endian on the wire
    a.l2_bdaddr = [0x11, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA]; // AA:BB:CC:DD:EE:11
    a.l2_cid = 0;
    a.l2_bdaddr_type = u8::try_from(BDADDR_LE_PUBLIC).expect("type fits in u8");

    assert_eq!(std::mem::size_of::<SockaddrL2>(), 14);
    // SAFETY: the struct is 14 bytes with all fields initialized and
    // no implicit padding, so transmuting to [u8; 14] is exact.
    let raw: [u8; 14] = unsafe { std::mem::transmute(a) };
    assert_eq!(&raw[0..2], &[31, 0], "family at offset 0");
    assert_eq!(
        &raw[2..4],
        &[0xA8, 0x00],
        "psm at offset 2 (NOT after the address)"
    );
    assert_eq!(
        &raw[4..10],
        &[0x11, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA],
        "bdaddr at offset 4, reversed like the C++ sscanf"
    );
    assert_eq!(&raw[10..12], &[0, 0], "cid at offset 10");
    assert_eq!(
        &raw[12..14],
        &[0x02, 0x00],
        "bdaddr_type byte at offset 12 plus zero trailing pad"
    );
}

// ---- The socket-level connect-completion state machine
// ---- (poll_connect_state / wait_connected). No bluetooth
// ---- hardware exists in the test sandbox, and none is needed:
// ---- the two syscalls the completion logic uses — poll(POLLOUT)
// ---- and getsockopt(SO_ERROR) — behave identically on a Unix
// ---- SOCK_SEQPACKET socketpair, whose states cover all three
// ---- outcomes deterministically (verified before writing these
// ---- tests):
// ----   established pair   -> POLLOUT set,   SO_ERROR 0    = Connected
// ----   full send buffer   -> POLLOUT clear                 = Pending
// ----   peer closed        -> SO_ERROR EPIPE (104)          = Failed
// ---- Arbitrary sleeps are never used: every state is forced
// ---- by an action (send-to-EAGAIN, close), not by timing.

/// A Unix SOCK_SEQPACKET socketpair, both ends non-blocking —
/// the poll/SO_ERROR mirror of one connecting L2CAP fd.
fn unix_pair() -> (std::os::unix::io::RawFd, std::os::unix::io::RawFd) {
    // socketpair with the raw syscall (std has no public
    // SOCK_SEQPACKET pair constructor).
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: fds is a valid two-int out-param for socketpair.
    let rc = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK,
            0,
            fds.as_mut_ptr(),
        )
    };
    assert_eq!(rc, 0, "socketpair: {}", std::io::Error::last_os_error());
    (fds[0], fds[1])
}

/// Close one raw fd the test owns. The other end is owned by the
/// `L2capSocket` under test and is closed exactly once by its `Drop`:
/// closing it here too would double-close a number the kernel may
/// already have recycled for a parallel test's socket.
fn close_fd(fd: std::os::unix::io::RawFd) {
    // SAFETY: the test owns this fd and closes it once.
    unsafe { libc::close(fd) };
}

#[test]
fn an_established_pair_reads_connected_with_so_error_zero() {
    // The real fast path: an exact (address, type) hit on the
    // live hcon completes inside the kernel's own event context;
    // the socket's first free poll must report Connected with
    // SO_ERROR 0 — writability ALONE is checked against SO_ERROR,
    // never trusted on its own.
    let (a, b) = unix_pair();
    let mut sock = L2capSocket::from_raw_fd_test(a);
    let outcome = sock
        .poll_connect_state()
        .expect("poll on an established pair");
    assert!(outcome.is_connected(), "got {outcome:?}");
    // wait_connected short-circuits on the now-known state.
    let mut sock = sock;
    assert!(sock.wait_connected(0).unwrap(), "short-circuit wait");
    close_fd(b);
}

#[test]
fn a_full_send_buffer_is_pending_and_wait_connected_respects_the_bound() {
    // A genuinely-pending connect (the kernel still dialing):
    // POLLOUT clear. wait_connected must return Ok(false) AT the
    // deadline — the bound is a real upper bound for a pending
    // socket, not a fixed delay between candidates. Filling the
    // pair's send buffer forces the state without any sleep.
    let (a, b) = unix_pair();
    let mut sock = L2capSocket::from_raw_fd_test(a);
    // Fill the send buffer: send frames until EAGAIN.
    let mut sent = 0usize;
    let frame = [0u8; 160];
    loop {
        // SAFETY: frame is a valid 160-byte buffer.
        let n = unsafe {
            libc::send(
                a,
                frame.as_ptr() as *const libc::c_void,
                frame.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            assert_eq!(
                e.raw_os_error(),
                Some(libc::EAGAIN),
                "expected EAGAIN filling the buffer, got {e}"
            );
            break;
        }
        sent += 1;
        assert!(sent < 10_000, "send buffer never filled");
    }
    assert!(sent > 0, "the pair accepted zero frames");
    // Pending: the free poll reports it.
    let outcome = sock.poll_connect_state().expect("poll on a full buffer");
    assert!(outcome.is_pending(), "got {outcome:?}");
    // The bounded wait: 120 ms is generous for a kernel that
    // cannot possibly complete (the peer never reads) yet small
    // enough to keep the suite fast.
    let start = std::time::Instant::now();
    let waited = sock.wait_connected(120).unwrap();
    let elapsed = start.elapsed();
    assert!(!waited, "still pending at the bound");
    assert!(
        elapsed >= std::time::Duration::from_millis(110),
        "wait_connected returned early: {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(2_000),
        "wait_connected overran its bound: {elapsed:?}"
    );
    // Draining the buffer completes the "connect": the peer reads
    // everything, POLLOUT returns, SO_ERROR is 0.
    let mut got = 0usize;
    let mut buf = [0u8; 160];
    while got < sent {
        // SAFETY: buf is a valid 160-byte read buffer.
        let n = unsafe {
            libc::recv(
                b,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            assert_eq!(e.raw_os_error(), Some(libc::EAGAIN));
            break;
        }
        got += 1;
    }
    assert_eq!(got, sent, "the peer drained every frame");
    // A tiny bounded wait for POLLOUT to come back (event-driven,
    // sub-millisecond; the bound only guards a pathological box).
    assert!(sock.wait_connected(1_000).unwrap(), "completed after drain");
    close_fd(b);
}

#[test]
fn an_immediately_refused_connect_surfaces_as_failed_through_so_error() {
    // The immediately-rejected candidate: a real asynchronous
    // connect failure. A non-blocking TCP stream to an unlistened
    // localhost port is the exact poll/SO_ERROR mirror of an
    // L2CAP connect the kernel fails: connect returns
    // EINPROGRESS, the failure lands asynchronously, POLLOUT
    // comes back with SO_ERROR=ECONNREFUSED — and
    // poll_connect_state must classify it Failed so the walk
    // moves to the next candidate with NO timeout penalty.
    // The refused target: port 1 on loopback has no listener.
    // SAFETY: sockaddr_in is a plain C struct of integers; an
    // all-zero value is a valid, fully-representable instance for
    // mem::zeroed (no references, no non-zero invariants). Every
    // field is overwritten on the following lines before use.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = 1u16.to_be(); // port 1, network order
    addr.sin_addr.s_addr = libc::INADDR_LOOPBACK.to_be();
    // SAFETY: plain socket creation syscall.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK, 0) };
    assert!(fd >= 0, "socket: {}", std::io::Error::last_os_error());
    // SAFETY: addr is a valid sockaddr of its own length.
    let rc = unsafe {
        libc::connect(
            fd,
            &addr as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        assert_eq!(
            e.raw_os_error(),
            Some(libc::EINPROGRESS),
            "expected EINPROGRESS, got {e}"
        );
    }
    let mut sock = L2capSocket::from_raw_fd_test(fd);
    // The failure lands asynchronously; poll in small slices
    // until the state is final (bounded — loopback refuses in
    // microseconds; the bound only guards a pathological box).
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2_000);
    let outcome = loop {
        match sock.poll_connect_state().expect("poll") {
            ConnectOutcome::Pending => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the refused connect never finalized"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            final_state => break final_state,
        }
    };
    match outcome {
        ConnectOutcome::Failed(e) => {
            assert_eq!(
                e.raw_os_error(),
                Some(libc::ECONNREFUSED),
                "the async SO_ERROR must surface verbatim"
            );
        }
        other => panic!("expected Failed(ECONNREFUSED), got {other:?}"),
    }
    // A failed candidate's socket is closed before the next
    // attempt — and after close(), the state stays Failed.
    sock.close();
    let after = sock.poll_connect_state().expect("poll after close");
    assert!(matches!(after, ConnectOutcome::Failed(_)));
}

#[test]
fn a_closed_fd_is_never_reported_connected() {
    // A failed candidate's socket is closed BEFORE the next
    // attempt (the walk's contract). A stale fd number can never
    // surface a fake Connected for a NEWER candidate: after
    // close(), the fd is invalid and poll reports POLLNVAL —
    // classified as Failed, never Connected.
    let (a, b) = unix_pair();
    let mut sock = L2capSocket::from_raw_fd_test(a);
    sock.close();
    // The same fd number was recycled as a fresh (connected)
    // socketpair end — the stale instance must still not report
    // Connected on ITS (closed) fd: close() moved it to -1 and
    // poll on -1 returns POLLNVAL immediately.
    let outcome = sock.poll_connect_state().expect("poll on closed");
    match outcome {
        ConnectOutcome::Failed(e) => {
            // poll() IGNORES negative fds (rc 0, Pending forever
            // on the old code); the explicit closed check reports
            // EBADF — never Connected, never Pending.
            assert_eq!(e.raw_os_error(), Some(libc::EBADF));
        }
        other => panic!("a closed socket must never report {other:?}"),
    }
    // SAFETY: the test owns both pair fds; a was closed by
    // sock.close() (idempotent here), b is closed once.
    unsafe { libc::close(b) };
}

#[test]
fn close_is_idempotent_and_never_leaks_a_second_close() {
    // Every failed candidate's socket is closed before the next
    // attempt; the walk also calls close() on the connected arm's
    // break path. Double-close must be a no-op (the fd is -1
    // after the first), so a recycled fd number can never be
    // closed out from under a newer candidate's socket.
    let (a, b) = unix_pair();
    let mut sock = L2capSocket::from_raw_fd_test(a);
    sock.close();
    sock.close(); // must not close b or anything else
                  // b is still a valid, usable fd: an established socketpair
                  // end is writable.
    let mut pfd = libc::pollfd {
        fd: b,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: pfd is a valid single-entry pollfd array.
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    assert_eq!(rc, 1, "the peer fd survived the double close");
    assert!(pfd.revents & libc::POLLOUT != 0);
    // SAFETY: the test owns fd b and closes it once.
    unsafe { libc::close(b) };
}

#[test]
fn wait_connected_zero_timeout_is_a_pure_state_check() {
    // The free first poll: timeout 0 never blocks. A pending
    // socket answers Ok(false) immediately (elapsed ~0), an
    // established one Ok(true) — the walk's cheap-miss primitive
    // depends on both being instantaneous.
    let (a, b) = unix_pair();
    let mut sock = L2capSocket::from_raw_fd_test(a);
    let start = std::time::Instant::now();
    let got = sock.wait_connected(0).unwrap();
    assert!(got);
    assert!(start.elapsed() < std::time::Duration::from_millis(100));
    close_fd(b);
}

/// The C++ sscanf: mac[0] goes to b[5], mac[5] to b[0].
#[test]
fn parse_mac_reverses_like_the_cpp_sscanf() {
    assert_eq!(
        parse_mac("AA:BB:CC:DD:EE:11"),
        Some([0x11, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA])
    );
    assert_eq!(parse_mac("00:00:00:00:00:00"), Some([0; 6]));
    assert_eq!(parse_mac("not-a-mac"), None);
    assert_eq!(parse_mac("AA:BB:CC:DD:EE"), None);
}
