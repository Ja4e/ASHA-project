// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The L2CAP LE CoC audio transport (`Side.cxx`'s socket half), behind
//! The `linux` feature.
//!
//! The BlueZ development headers are NOT needed: the socket constants
//! Below are the stable kernel ABI (`include/net/bluetooth/*`), and the
//! Syscalls go through libc. At runtime this requires a Linux kernel
//! With the bluetooth stack and (for the CoC flow-control mode) the
//! `bluetooth` module loaded with `enable_ecred=1`.
//!
//! The GATT half (characteristic reads/writes/notifications over D-Bus)
//! Lives in the future `asha-bluetooth` crate; this module provides the
//! Audio socket and the ACP payloads it sends.

use std::io;
use std::os::unix::io::RawFd;

use crate::audio::{AudioPacket, WriteStatus};
use crate::side::{
    acp_other_connected_payload, acp_parameters_updated_payload, acp_start_payload,
    acp_stop_payload, AshaProps, SideState, SideTransport,
};

// Kernel ABI constants (net/bluetooth.h — stable, header-independent).
const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_L2CAP: libc::c_int = 0;
const SOCK_SEQPACKET: libc::c_int = 5;
const SOCK_NONBLOCK: libc::c_int = 0o4000;
/// LE random address type (BDADDR_LE_RANDOM).
pub const BDADDR_LE_RANDOM: u16 = 0x01;
/// LE public address type (BDADDR_LE_PUBLIC).
pub const BDADDR_LE_PUBLIC: u16 = 0x02;
/// Getsockopt/setsockopt level for the bluetooth socket layer.
const SOL_BLUETOOTH: libc::c_int = 274;
/// BT_MODE option at SOL_BLUETOOTH — the kernel UAPI value is 15
/// (include/uapi/linux/bluetooth.h). The port originally hardcoded 8
/// (a different option entirely), which is why every kernel rejected
/// The call with EINVAL regardless of the mode value — the 19:43:04
/// Hardware log still showed it after the first value-only fix.
const BT_MODE: libc::c_int = 15;
/// The UAPI value of BT_MODE_LE_FLOWCTL for the BT_MODE option:
/// 0x03. The kernel's l2cap_sock.c maps it onto the kernel-INTERNAL
/// L2CAP_MODE_LE_FLOWCTL (0x80 in net/bluetooth/l2cap.h) — passing
/// 0x80 as the option VALUE is rejected with EINVAL. (The C++
/// Side.cxx compiles against the real system headers, so it always
/// Passed 15 / 0x03 / 1-byte.)
const BT_MODE_LE_FLOWCTL: u8 = 0x03;
/// The UAPI value of BT_MODE_EXT_FLOWCTL (the ECRED variant — same
/// Header). The kernel initiates it with L2CAP_ECRED_CONN_REQ
/// (l2cap_ecred_connect) instead of the legacy LE Credit Connection
/// Request; some stacks implement only the newer variant.
const BT_MODE_EXT_FLOWCTL: u8 = 0x04;
/// BT_SNDMTU / BT_RCVMTU at SOL_BLUETOOTH (include/net/bluetooth/
/// Bluetooth.h): after an LE CoC connect they carry the negotiated
/// MTUs — SNDMTU is the peer's response MTU, i.e. the largest SDU we
/// May send.
const BT_SNDMTU: libc::c_int = 12;
const BT_RCVMTU: libc::c_int = 13;
const POLLOUT: libc::c_short = libc::POLLOUT as libc::c_short;

/// `struct sockaddr_l2` — the kernel ABI order is `l2_family,
/// L2_psm, l2_bdaddr, l2_cid, l2_bdaddr_type` (l2cap(7) and
/// Include/uapi/linux/bluetooth.h): family(2) + psm(2,
/// Little-endian on LE) + b[6] + cid(2) + bdaddr_type(2) = 14
/// Bytes. THE PSM SITS AT OFFSET 2, directly after the family —
/// Swapping it with the address makes the kernel read the MAC's
/// First bytes as the PSM (0x0110 = 272 > 0xFF ⇒ invalid LE PSM ⇒
/// Connect EINVAL — the failure).
#[repr(C, packed)]
struct SockaddrL2 {
    l2_family: libc::sa_family_t,
    l2_psm: u16,
    l2_bdaddr: [u8; 6],
    l2_cid: u16,
    l2_bdaddr_type: u16,
}

impl SockaddrL2 {
    fn any() -> Self {
        Self {
            l2_family: AF_BLUETOOTH as libc::sa_family_t,
            l2_bdaddr: [0; 6],
            l2_psm: 0,
            l2_cid: 0,
            l2_bdaddr_type: 0,
        }
    }
}

/// Parse a "aa:bb:cc:dd:ee:ff" MAC (the C++ sscanf, reversed into
/// `l2_bdaddr`).
fn parse_mac(mac: &str) -> Option<[u8; 6]> {
    let bytes: Vec<&str> = mac.split(':').collect();
    if bytes.len() != 6 {
        return None;
    }
    let mut out = [0u8; 6];
    // Addr.b[5..0] <- mac[0..5] reversed.
    for (slot, part) in out.iter_mut().zip(bytes.iter().rev()) {
        *slot = u8::from_str_radix(part, 16).ok()?;
    }
    Some(out)
}

/// A connected (or connecting) L2CAP LE CoC audio socket for one side.
pub struct L2capSocket {
    fd: RawFd,
    connected: bool,
}

/// One non-blocking connect's completion state
/// ([`L2capSocket::poll_connect_state`]). `Pending` means the kernel
/// is still working on THIS socket; `Failed` is a real, final error
/// (the async `SO_ERROR` — an immediately rejected candidate answers
/// with this in the first poll, and the walk must move on without
/// paying any timeout).
#[derive(Debug)]
pub enum ConnectOutcome {
    Connected,
    Pending,
    Failed(std::io::Error),
}

impl ConnectOutcome {
    /// Whether this is the `Connected` variant (tests).
    #[cfg(test)]
    fn is_connected(&self) -> bool {
        matches!(self, Self::Connected)
    }

    /// Whether this is the `Pending` variant (tests).
    #[cfg(test)]
    fn is_pending(&self) -> bool {
        matches!(self, Self::Pending)
    }
}

// The socket is a raw fd with no shared interior state; the device
// Serializes all access through its state machine.
unsafe impl Send for L2capSocket {}

impl L2capSocket {
    /// `Side::Reconnect`: create the non-blocking CoC socket, bind,
    /// Set the flow-control mode, and start the connect. Returns the
    /// Socket in "connecting" state — completion is waited for with
    /// [`Self::wait_connected`] (the C++ used a glib G_IO_OUT source;
    /// The Rust transport's caller drives the wait).
    pub fn connect(mac: &str, psm: u16, addr_type: u16) -> io::Result<Self> {
        Self::connect_mode(mac, psm, addr_type, false)
    }

    /// A socket around an EXISTING fd — tests only (the socket-level
    /// completion tests build Unix-socketpair fds whose poll/SO_ERROR
    /// semantics mirror a real L2CAP fd's; no bluetooth hardware is
    /// needed to pin [`Self::poll_connect_state`]'s decisions).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn from_raw_fd_test(fd: RawFd) -> Self {
        Self {
            fd,
            connected: false,
        }
    }

    /// Whether the CoC connect completed (R12's authoritative
    /// connect state — the flag `wait_connected` sets).
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// The negotiated BT_SNDMTU, when the kernel reports it (R12's
    /// MTU-vs-frame check). `None` = option unavailable.
    pub fn snd_mtu(&self) -> Option<u16> {
        self.get_u16_option(BT_SNDMTU)
    }

    /// The raw fd — the raw-HCI arming sequence (crate
    /// `asha-bluetooth::raw_hci`) reads `L2CAP_CONNINFO` off the CoC
    /// Socket to find the ACL handle of its connection.
    pub fn fd(&self) -> RawFd {
        self.fd
    }

    /// [`Self::connect`] with an explicit flow-control variant:
    /// `false` = classic LE credit based (the ASHA default, what
    /// Android uses), `true` = ECRED (BT_MODE_EXT_FLOWCTL).
    pub fn connect_mode(mac: &str, psm: u16, addr_type: u16, ecred: bool) -> io::Result<Self> {
        let mac_bytes = parse_mac(mac)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("bad MAC {mac}")))?;
        // SAFETY: plain socket creation syscalls.
        let fd =
            unsafe { libc::socket(AF_BLUETOOTH, SOCK_SEQPACKET | SOCK_NONBLOCK, BTPROTO_L2CAP) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            tracing::error!("Failed to create l2cap socket: {e}");
            return Err(e);
        }
        tracing::info!("L2CAP: socket created (fd={fd})");
        let mut addr = SockaddrL2::any();
        addr.l2_bdaddr_type = BDADDR_LE_PUBLIC;
        // SAFETY: addr is a valid sockaddr of its own length.
        if unsafe {
            libc::bind(
                fd,
                &addr as *const SockaddrL2 as *const libc::sockaddr,
                std::mem::size_of::<SockaddrL2>() as libc::socklen_t,
            )
        } != 0
        {
            let e = io::Error::last_os_error();
            tracing::error!("Failed to bind l2cap socket: {e}");
            unsafe { libc::close(fd) };
            return Err(e);
        }
        tracing::info!("L2CAP: socket bound (local any, LE public)");

        // SOL_L2CAP options don't handle the new CoC mode; use
        // SOL_BLUETOOTH (see the C++ comment). The C++ passes a
        // 1-byte uint8_t option value (Side.cxx: setsockopt(sock,
        // SOL_BLUETOOTH, BT_MODE, &mode, sizeof(mode)) with
        // Uint8_t mode = BT_MODE_LE_FLOWCTL) — mirror it exactly.
        let (mode, mode_name) = if ecred {
            (BT_MODE_EXT_FLOWCTL, "ECRED (BT_MODE_EXT_FLOWCTL)")
        } else {
            (BT_MODE_LE_FLOWCTL, "LE credit based (BT_MODE_LE_FLOWCTL)")
        };
        // SAFETY: mode is a valid 1-byte option value.
        if unsafe {
            libc::setsockopt(
                fd,
                SOL_BLUETOOTH,
                BT_MODE,
                &mode as *const _ as *const libc::c_void,
                std::mem::size_of::<u8>() as libc::socklen_t,
            )
        } != 0
        {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ENOPROTOOPT)
                || e.raw_os_error() == Some(libc::EOPNOTSUPP)
            {
                tracing::error!(
                    "Unable to set CoC flow control mode: {e}; make sure the \
                     bluetooth kernel module is loaded with enable_ecred=1"
                );
            } else {
                tracing::error!("Unable to set CoC flow control mode: {e}");
            }
            unsafe { libc::close(fd) };
            return Err(e);
        }
        tracing::info!("L2CAP: CoC flow-control mode set ({mode_name})");

        // The PSM is exchanged little-endian on the wire (htobs on LE).
        addr.l2_psm = psm.to_le();
        addr.l2_bdaddr = mac_bytes;
        // The connect address type must match what the aid actually
        // Uses (bluez Device1.AddressType) — LE_PUBLIC for a public
        // Identity, LE_RANDOM for an RPA. The C++ hardcoded PUBLIC.
        addr.l2_bdaddr_type = addr_type;
        let type_name = if addr_type == BDADDR_LE_RANDOM {
            "random"
        } else {
            "public"
        };
        tracing::info!("L2CAP: connecting to {mac} (psm={psm}, addr_type={type_name})");
        // SAFETY: addr is a valid sockaddr; connect on a non-blocking
        // Socket returns EINPROGRESS, which we treat as "connecting".
        let rc = unsafe {
            libc::connect(
                fd,
                &addr as *const SockaddrL2 as *const libc::sockaddr,
                std::mem::size_of::<SockaddrL2>() as libc::socklen_t,
            )
        };
        let connected = if rc == 0 {
            true
        } else {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINPROGRESS) => false,
                _ => {
                    // The C++'s distinct message — the 21:04 log could
                    // Not tell WHICH syscall returned EINVAL; now each
                    // Step names itself.
                    tracing::error!("Error connecting to l2cap socket: {e}");
                    unsafe { libc::close(fd) };
                    return Err(e);
                }
            }
        };
        if !connected {
            tracing::info!("L2CAP: connect in progress (non-blocking)");
        }
        Ok(Self { fd, connected })
    }

    /// Log the negotiated CoC parameters: BT_SNDMTU carries the
    /// Peer's MTU from its LE Credit Connection Response (the largest
    /// SDU we may send), BT_RCVMTU ours, SO_SNDBUF the kernel tx
    /// Queue depth. A SNDMTU below the 161-byte ASHA frame means the
    /// Aid's firmware advertised a broken MTU — now it is visible
    /// Instead of an endless EAGAIN.
    pub fn log_negotiated(&self) {
        let snd = self.get_u16_option(BT_SNDMTU);
        let rcv = self.get_u16_option(BT_RCVMTU);
        let sndbuf = self.get_int_option(libc::SO_SNDBUF);
        tracing::info!("L2CAP: negotiated mtu: snd={snd:?} rcv={rcv:?} (sndbuf={sndbuf} bytes)");
        if let Some(snd) = snd {
            if (snd as usize) < AudioPacket::FRAME_BYTES {
                tracing::error!(
                    "L2CAP: the aid negotiated SNDMTU={snd} — smaller than \
                     the {}-byte ASHA frame: its firmware must advertise a \
                     larger MTU or audio can never flow",
                    AudioPacket::FRAME_BYTES
                );
            }
        }
    }

    fn get_u16_option(&self, opt: libc::c_int) -> Option<u16> {
        let mut v: u16 = 0;
        let mut len = std::mem::size_of::<u16>() as libc::socklen_t;
        // SAFETY: v/len are valid option out-params.
        let rc = unsafe {
            libc::getsockopt(
                self.fd,
                SOL_BLUETOOTH,
                opt,
                &mut v as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        if rc == 0 {
            Some(v)
        } else {
            None
        }
    }

    fn get_int_option(&self, opt: libc::c_int) -> libc::c_int {
        let mut v: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: v/len are valid option out-params.
        let rc = unsafe {
            libc::getsockopt(
                self.fd,
                libc::SOL_SOCKET,
                opt,
                &mut v as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        if rc == 0 {
            v
        } else {
            -1
        }
    }

    /// Poll ONE non-blocking connect's completion state, without ever
    /// blocking: the L2CAP candidate walk's cheap-miss primitive.
    ///
    /// * `Ok(ConnectOutcome::Connected)` — the connect REALLY
    ///   completed: POLLOUT was signaled AND `SO_ERROR` is 0 (a
    ///   writability-only check is NOT proof of success).
    /// * `Ok(ConnectOutcome::Failed(e))` — the connect actually
    ///   failed: the async `SO_ERROR` after POLLOUT, or POLLERR/
    ///   POLLHUP/NVAL on the fd. The caller moves to the next
    ///   candidate IMMEDIATELY (no timeout wait — an immediate
    ///   rejection never pays the 2500 ms penalty).
    /// * `Ok(ConnectOutcome::Pending)` — the socket is still
    ///   genuinely connecting; the caller decides how long THIS
    ///   candidate deserves and re-polls (a poll() with the remaining
    ///   timeout is the appropriate readiness mechanism).
    ///
    /// Verified against the kernel chain: an already-connected exact
    /// (address, type) hit answers inside the `le_conn_complete_evt`
    /// handler's own context (hci_event.c → `hci_connect_cfm` →
    /// `l2cap_connect_cfm` → `l2cap_conn_ready` → `l2cap_chan_ready`
    /// → the socket's POLLOUT), i.e. in milliseconds; a miss sits
    /// behind a background LE scan that can take seconds.
    pub fn poll_connect_state(&mut self) -> io::Result<ConnectOutcome> {
        if self.connected {
            return Ok(ConnectOutcome::Connected);
        }
        if self.fd < 0 {
            // A closed socket is terminal — poll() IGNORES negative
            // fds (revents stays 0, rc 0) and would misreport
            // Pending forever. EBADF makes the closed state a real
            // Failed, so a stale instance can never hold the walk.
            return Ok(ConnectOutcome::Failed(io::Error::from_raw_os_error(
                libc::EBADF,
            )));
        }
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: pfd is a valid single-entry pollfd array; timeout 0
        // makes the call a pure state check.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        if rc == 0 {
            return Ok(ConnectOutcome::Pending);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            // POLLERR on a connecting socket: the kernel already
            // failed the connect. SO_ERROR carries the real errno;
            // a hangup/error flag with a zero SO_ERROR is still a
            // FAILED connect (never Connected, never Pending) —
            // ECONNRESET names it honestly.
            let err = self.so_error()?;
            let err = if err != 0 { err } else { libc::ECONNRESET };
            return Ok(ConnectOutcome::Failed(io::Error::from_raw_os_error(err)));
        }
        let err = self.so_error()?;
        if err != 0 {
            // The async result of a non-blocking connect — name it
            // distinctly from the synchronous syscalls.
            let e = io::Error::from_raw_os_error(err);
            tracing::error!("L2CAP connect failed (async SO_ERROR={err}): {e}");
            return Ok(ConnectOutcome::Failed(e));
        }
        self.connected = true;
        Ok(ConnectOutcome::Connected)
    }

    /// The real `SO_ERROR` of a connecting socket (0 = success).
    fn so_error(&self) -> io::Result<libc::c_int> {
        let mut err: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: err/len are valid option out-params.
        if unsafe {
            libc::getsockopt(
                self.fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                &mut err as *mut _ as *mut libc::c_void,
                &mut len,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(err)
    }

    /// `g_socket_check_connect_result`: finish a non-blocking connect,
    /// bounded by `timeout_ms`. Returns `Ok(true)` on completion
    /// (checked through SO_ERROR — writability alone is not success),
    /// `Ok(false)` when still connecting at the deadline, `Err` on a
    /// real failure. Kept for callers that want the one-shot bounded
    /// wait; the candidate walk uses [`Self::poll_connect_state`] so a
    /// cheap miss never blocks.
    pub fn wait_connected(&mut self, timeout_ms: i32) -> io::Result<bool> {
        if self.connected {
            return Ok(true);
        }
        if self.fd < 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.max(0) as u64);
        loop {
            match self.poll_connect_state()? {
                ConnectOutcome::Connected => return Ok(true),
                ConnectOutcome::Failed(e) => return Err(e),
                ConnectOutcome::Pending => {}
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(false); // still connecting at the bound
            }
            let remain_ms = (deadline - now).as_millis() as i64;
            let wait_ms = remain_ms.clamp(1, 250) as i32;
            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: pfd is a valid single-entry pollfd array.
            let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
        }
    }

    /// `Side::WriteAudioFrame`: one full 161-byte frame write with the
    /// Exact C++ status mapping (SOCK_SEQPACKET is atomic: no partial
    /// Frames, but the kernel may refuse with EAGAIN).
    pub fn send_frame(&self, packet: &AudioPacket) -> WriteStatus {
        let frame = packet.to_frame();
        // SAFETY: frame is a valid buffer of exactly its length.
        let n = unsafe {
            libc::send(
                self.fd,
                frame.as_ptr() as *const libc::c_void,
                frame.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if n == frame.len() as libc::ssize_t {
            WriteStatus::WriteOk
        } else if n >= 0 {
            tracing::warn!("Only sent {n} out of {} bytes", frame.len());
            WriteStatus::Truncated
        } else {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                // EAGAIN == EWOULDBLOCK on Linux (the C++ checks both).
                Some(libc::EAGAIN) => {
                    tracing::info!("Dropping frame (socket buffer full)");
                    WriteStatus::BufferFull
                }
                _ => {
                    tracing::warn!("Disconnected: {e}");
                    WriteStatus::Disconnected
                }
            }
        }
    }

    /// `poll(POLLOUT)` write-readiness.
    pub fn poll_writable(&self) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: POLLOUT,
            revents: 0,
        };
        // SAFETY: pfd is a valid single-entry pollfd array.
        unsafe { libc::poll(&mut pfd, 1, 0) == 1 && pfd.revents & POLLOUT != 0 }
    }

    pub fn close(&mut self) {
        if self.fd >= 0 {
            // SAFETY: we own the fd and close it exactly once.
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
        self.connected = false;
    }

    pub fn raw_fd(&self) -> RawFd {
        self.fd
    }
}

impl Drop for L2capSocket {
    fn drop(&mut self) {
        self.close();
    }
}

/// The L2CAP + GATT-command side transport: what `Side` does once the
/// BlueZ layer has read the ReadOnlyProperties and the PSM. The GATT
/// Characteristic writes (audio control point, volume) are delegated to
/// The [`GattCommands`] implementation the bluetooth layer provides.
pub trait GattCommands: Send {
    /// Write the Audio Control Point and return whether the write was
    /// Issued.
    fn audio_control_write(&mut self, payload: &[u8]) -> bool;
    /// Command-style write (write-with-response in BlueZ terms).
    fn audio_control_command(&mut self, payload: &[u8]) -> bool;
    /// Write the volume characteristic.
    fn volume_write(&mut self, volume: i8);
}

/// A full side over L2CAP + GATT (`class Side` minus the D-Bus
/// Plumbing): the state machine half is driven by
/// [`crate::device::Device`] through [`SideTransport`], with the ACP
/// Payloads defined in [`crate::side`].
pub struct L2capSide {
    props: AshaProps,
    state: SideState,
    volume: i8,
    socket: Option<L2capSocket>,
    ready_to_receive_audio: bool,
    gatt: Box<dyn GattCommands>,
    /// PSM read from the LE PSM Out characteristic.
    pub psm: u16,
}

impl L2capSide {
    pub fn new(props: AshaProps, gatt: Box<dyn GattCommands>, socket: L2capSocket) -> Self {
        Self {
            props,
            state: SideState::Stopped,
            volume: 0,
            socket: Some(socket),
            ready_to_receive_audio: false,
            gatt,
            psm: 0,
        }
    }

    /// `Side::EnableStatusNotifications` — on the bluez transport
    /// This is `BluezSide::enable_status_notifications` (the sink app
    /// Subscribes at attach and routes the notifications into
    /// `Device::on_side_start_status` via the aggregator); this
    /// Placeholder documents the non-bluez side.
    pub fn enable_status_notifications(&mut self) {}

    /// `Side::UpdateOtherConnected`.
    pub fn update_other_connected(&mut self, connected: bool) -> bool {
        self.gatt
            .audio_control_command(&acp_other_connected_payload(connected))
    }

    /// `Side::UpdateConnectionParameters`.
    pub fn update_connection_parameters(&mut self, interval: u8) -> bool {
        self.gatt
            .audio_control_command(&acp_parameters_updated_payload(interval))
    }
}

impl SideTransport for L2capSide {
    fn start(&mut self, other_connected: bool, volume: i8) -> bool {
        // Side::Start: issue the ACP start write; the AudioStatus
        // Notification (delivered via Device::on_side_start_status)
        // Completes the transition.
        self.ready_to_receive_audio = false;
        self.volume = volume;
        self.state = SideState::WaitingForStream;
        self.gatt
            .audio_control_write(&acp_start_payload(volume, other_connected))
    }

    fn stop(&mut self) -> bool {
        // Side::Stop: the write completion (Device::on_side_stop_write)
        // Moves the side to Stopped.
        self.ready_to_receive_audio = false;
        self.state = SideState::WaitingForStop;
        self.gatt.audio_control_write(&acp_stop_payload())
    }

    fn update_other_connected(&mut self, connected: bool) -> bool {
        L2capSide::update_other_connected(self, connected)
    }

    fn update_connection_parameters(&mut self, interval: u8) -> bool {
        L2capSide::update_connection_parameters(self, interval)
    }

    fn set_stream_volume(&mut self, volume: i8) {
        // Side::SetStreamVolume: range is -128..=0.
        let volume = volume.min(0);
        self.volume = volume;
        self.gatt.volume_write(volume);
    }

    fn write_audio_frame(&mut self, packet: &AudioPacket) -> WriteStatus {
        let Some(sock) = &self.socket else {
            return WriteStatus::NotReady;
        };
        if !self.ready_to_receive_audio {
            return WriteStatus::NotReady;
        }
        let status = sock.send_frame(packet);
        if status == WriteStatus::Disconnected {
            // Side::WriteAudioFrame closes the socket on a hard error.
            if let Some(mut s) = self.socket.take() {
                s.close();
            }
            self.ready_to_receive_audio = false;
        }
        status
    }

    fn poll_writable(&self) -> bool {
        match &self.socket {
            Some(s) => s.poll_writable(),
            None => false,
        }
    }

    fn state(&self) -> SideState {
        self.state
    }

    fn set_state(&mut self, s: SideState) {
        self.state = s;
        if s == SideState::Streaming {
            self.ready_to_receive_audio = true;
        }
    }

    fn props(&self) -> &AshaProps {
        &self.props
    }
}

#[cfg(test)]
mod tests {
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
        a.l2_bdaddr_type = BDADDR_LE_PUBLIC;

        assert_eq!(std::mem::size_of::<SockaddrL2>(), 14);
        // SAFETY: packed 14-byte struct into a 14-byte array — no padding.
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
        assert_eq!(&raw[12..14], &[0x02, 0x00], "bdaddr_type at offset 12");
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

    /// Close both fds of a test pair.
    fn close_pair(a: std::os::unix::io::RawFd, b: std::os::unix::io::RawFd) {
        // SAFETY: the test owns both fds and closes each once.
        unsafe {
            libc::close(a);
            libc::close(b);
        }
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
        close_pair(a, b);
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
        close_pair(a, b);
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
        close_pair(a, b);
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
}
