// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Port of the C++ `RawHci` (asha/RawHci.cxx): the raw-HCI commands
//! `Side::ConnectSucceeded` issues right after the audio CoC connects
//! — `LE Set PHY` (0x2032) and `LE Connection Update` (0x2013) — which
//! Force the 20 ms connection interval and (with `--phy2m`) the 2M
//! PHY the ASHA stream needs. The 13:13 reference run of the original
//! C++ binary shows both succeeding; the Rust port never had them, and
//! The aid never armed its receiver (every run since: zero L2CAP
//! Credits, zero audio bytes).
//!
//! The handle discovery mirrors the C++ exactly: the CoC socket's
//! `L2CAP_CONNINFO` gives the ACL handle, `HCIGETDEVLIST` +
//! `HCIGETCONNLIST` find the matching outgoing LE connection and its
//! Adapter, and a raw HCI socket (needs CAP_NET_RAW — the same
//! Privilege the C++ requires) carries the commands. Every failure is
//! Non-fatal: the caller logs and continues, exactly like the C++
//! (`g_warning`, never an abort).

use std::io;
use std::os::fd::RawFd;
use tracing::warn;

// ---------------------------------------------------------------------
// UAPI constants (bluez lib/bluetooth/hci.h + l2cap.h; verified against
// The headers — the values, not the names, are the ABI)
// ---------------------------------------------------------------------
const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;
/// SOL_HCI socket level (bluez: `#define SOL_HCI 0`).
const SOL_HCI: libc::c_int = 0;
/// The HCI_FILTER setsockopt option at SOL_HCI.
const HCI_FILTER_OPT: libc::c_int = 2;
/// SOL_L2CAP socket level.
const SOL_L2CAP: libc::c_int = 6;
/// The L2CAP_CONNINFO getsockopt option at SOL_L2CAP.
const L2CAP_CONNINFO: libc::c_int = 2;
/// `_IOR('H', 210, int)` — HCIGETDEVLIST.
const HCIGETDEVLIST: libc::c_ulong = 0x8004_48D2;
/// `_IOR('H', 212, int)` — HCIGETCONNLIST.
const HCIGETCONNLIST: libc::c_ulong = 0x8004_48D4;
/// HCI_UP: bit INDEX 0 of the adapter flags (an enum member, not a mask).
const HCI_UP_BIT: u32 = 0;
const HCI_MAX_DEV: usize = 16;

const HCI_COMMAND_PKT: u8 = 0x01;
const HCI_EVENT_PKT: u8 = 0x04;
const EVT_CMD_COMPLETE: u8 = 0x0E;
const EVT_CMD_STATUS: u8 = 0x0F;
const EVT_LE_META_EVENT: u8 = 0x3E;
/// OGF 0x08 (LE) shifted into the opcode: (0x08 << 10) | ocf.
const OGF_LE_OPCODE: u16 = 0x08 << 10;
const OCF_LE_CONNECTION_UPDATE: u16 = 0x0013;
const OCF_LE_SET_PHY: u16 = 0x0032;
/// LE Connection Update Complete (the meta subevent 0x2013 completes
/// With).
const LE_META_CONN_UPDATE: u8 = 0x03;
/// LE PHY Update Complete.
const LE_META_PHY_UPDATE: u8 = 0x0C;

/// `struct l2cap_conninfo` (bluez l2cap.h): handle, class, trailing pad.
#[repr(C)]
struct L2capConnInfo {
    hci_handle: u16,
    dev_class: [u8; 3],
    _padding: u8,
}

/// `struct hci_dev_req` (bluez hci.h): id, natural alignment pad, options.
#[repr(C)]
#[derive(Clone, Copy)]
struct HciDevReq {
    dev_id: u16,
    _padding: u16,
    dev_opt: u32,
}

/// `struct hci_dev_list_req { dev_num, dev_req[] }`, sized for
/// `HCI_MAX_DEV` entries (the flexible array follows a 2-byte
/// alignment pad so `dev_req` sits at offset 4, matching the C ABI).
#[repr(C)]
struct HciDevListReq {
    dev_num: u16,
    _padding: u16,
    dev_req: [HciDevReq; HCI_MAX_DEV],
}

/// `struct hci_conn_info` (bluez hci.h; no padding in the C layout).
#[repr(C)]
#[derive(Clone, Copy)]
struct HciConnInfo {
    handle: u16,
    bdaddr: [u8; 6],
    _type: u8,
    out: u8,
    _state: u16,
    _link_mode: u32,
}

/// `struct hci_conn_list_req { dev_id, conn_num, conn_info[] }`,
/// sized for the C++'s MAX_CONN = 10.
#[repr(C)]
struct HciConnListReq {
    dev_id: u16,
    conn_num: u16,
    conn_info: [HciConnInfo; 10],
}

/// `struct hci_filter` (bluez hci.h): type_mask, event_mask[2],
/// opcode, trailing alignment pad (16 bytes, the kernel's
/// `hci_ufilter` size that `copy_safe_from_sockptr` requires).
#[repr(C)]
struct HciFilter {
    type_mask: u32,
    event_mask: [u32; 2],
    opcode: u16,
    _padding: u16,
}

/// `struct sockaddr_hci`: family, dev, channel (6 bytes, no padding).
#[repr(C)]
struct SockaddrHci {
    hci_family: u16,
    hci_dev: u16,
    hci_channel: u16,
}

/// One armed raw-HCI socket for a single LE connection.
pub struct RawHci {
    sock: RawFd,
    #[allow(dead_code)]
    device_id: u16,
    connection_id: u16,
}

impl RawHci {
    /// The C++ constructor: map the CoC socket's ACL handle to the
    /// Adapter, open the raw HCI socket, install the event filter.
    /// `None` = any step failed (most commonly no CAP_NET_RAW); the
    /// Caller logs and continues without the arming commands.
    pub fn new(mac: &str, connection_sock: RawFd) -> Option<Self> {
        // The ACL handle of the CoC's connection.
        let mut ci = L2capConnInfo {
            hci_handle: 0,
            dev_class: [0; 3],
            _padding: 0,
        };
        let mut len = std::mem::size_of::<L2capConnInfo>() as libc::socklen_t;
        // SAFETY: ci/len are valid option out-params.
        if unsafe {
            libc::getsockopt(
                connection_sock,
                SOL_L2CAP,
                L2CAP_CONNINFO,
                &mut ci as *mut _ as *mut libc::c_void,
                &mut len,
            )
        } != 0
        {
            return None;
        }
        let handle = ci.hci_handle;

        let mut mac_addr = [0u8; 6];
        let parts: Vec<&str> = mac.split(':').collect();
        if parts.len() != 6 {
            return None;
        }
        for (slot, part) in mac_addr.iter_mut().zip(parts.iter()) {
            *slot = u8::from_str_radix(part, 16).ok()?;
        }

        // SAFETY: plain socket creation.
        let sock = unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_RAW, BTPROTO_HCI) };
        if sock < 0 {
            return None;
        }
        // SAFETY: the closure runs only with fds THIS function
        // created and owns (the raw HCI socket, fd >= 0 checked);
        // close is called at most once per fd on the error paths
        // before the early return; no memory is passed.
        let close_sock = |fd: RawFd| unsafe { libc::close(fd) };

        // Find the adapter that owns an outgoing LE connection with
        // Our handle and MAC (the C++ skips the type check: "Source
        // Code says 0x03, but gdb says 0x80").
        let mut dev_list = HciDevListReq {
            dev_num: HCI_MAX_DEV as u16,
            _padding: 0,
            dev_req: [HciDevReq {
                dev_id: 0,
                _padding: 0,
                dev_opt: 0,
            }; HCI_MAX_DEV],
        };
        // SAFETY: dev_list is a valid HCIGETDEVLIST argument.
        if unsafe { libc::ioctl(sock, HCIGETDEVLIST, &mut dev_list) } < 0 {
            close_sock(sock);
            return None;
        }
        let mut device_id: Option<u16> = None;
        let mut connection_id: Option<u16> = None;
        for req in dev_list.dev_iter() {
            if req.dev_opt & (1 << HCI_UP_BIT) == 0 {
                continue;
            }
            let mut conn_list = HciConnListReq {
                dev_id: req.dev_id,
                conn_num: 10,
                conn_info: [HciConnInfo {
                    handle: 0,
                    bdaddr: [0; 6],
                    _type: 0,
                    out: 0,
                    _state: 0,
                    _link_mode: 0,
                }; 10],
            };
            // SAFETY: conn_list is a valid HCIGETCONNLIST argument.
            if unsafe { libc::ioctl(sock, HCIGETCONNLIST, &mut conn_list) } != 0 {
                continue;
            }
            for conn in conn_list.conn_iter() {
                if conn.out == 0 {
                    continue;
                }
                if conn.handle == handle && conn.bdaddr == mac_addr {
                    device_id = Some(req.dev_id);
                    connection_id = Some(conn.handle);
                    break;
                }
            }
            if device_id.is_some() {
                break;
            }
        }
        let (device_id, connection_id) = (device_id?, connection_id?);

        // Bind to that adapter's raw channel.
        let addr = SockaddrHci {
            hci_family: AF_BLUETOOTH as u16,
            hci_dev: device_id,
            hci_channel: 0,
        };
        // SAFETY: addr is a valid sockaddr of its own length.
        if unsafe {
            libc::bind(
                sock,
                &addr as *const SockaddrHci as *const libc::sockaddr,
                std::mem::size_of::<SockaddrHci>() as libc::socklen_t,
            )
        } != 0
        {
            close_sock(sock);
            return None;
        }

        // The event filter: event packets, command status/complete,
        // LE meta — exactly hci_filter_set_ptype/hci_filter_set_event.
        let filter = HciFilter {
            type_mask: 1 << (HCI_EVENT_PKT - 1),
            event_mask: [
                (1 << (EVT_CMD_COMPLETE - 1)) | (1 << (EVT_CMD_STATUS - 1)),
                1 << ((EVT_LE_META_EVENT as u32 - 1) & 31),
            ],
            opcode: 0,
            _padding: 0,
        };
        // SAFETY: filter is a valid HCI_FILTER option value.
        if unsafe {
            libc::setsockopt(
                sock,
                SOL_HCI,
                HCI_FILTER_OPT,
                &filter as *const _ as *const libc::c_void,
                std::mem::size_of::<HciFilter>() as libc::socklen_t,
            )
        } != 0
        {
            // The C++ TODOs an error report here; unfiltered still
            // Works (we just see more events), so keep going.
            warn!("RawHci: HCI_FILTER setsockopt failed (continuing unfiltered)");
        }

        Some(Self {
            sock,
            device_id,
            connection_id,
        })
    }

    /// `RawHci::SendPhy`: LE Set PHY (0x2032), completing with the LE
    /// PHY Update Complete meta subevent 0x0C. `phy1m`/`phy2m` mirror
    /// The `--phy1m`/`--phy2m` flags.
    pub fn send_phy(&self, phy1m: bool, phy2m: bool) -> bool {
        let mut tx: u8 = 0;
        let mut rx: u8 = 0;
        if phy1m {
            tx |= 1;
            rx |= 1;
        }
        if phy2m {
            tx |= 2;
            rx |= 2;
        }
        // Params: handle, all_phys(0), tx_phys, rx_phys, phy_options(0)
        let params: [u8; 7] = [
            (self.connection_id & 0xFF) as u8,
            (self.connection_id >> 8) as u8,
            0,
            tx,
            rx,
            0,
            0,
        ];
        self.send_and_wait(
            OGF_LE_OPCODE | OCF_LE_SET_PHY,
            &params,
            LE_META_PHY_UPDATE,
            6,
        )
    }

    /// `RawHci::SendConnectionUpdate`: LE Connection Update (0x2013),
    /// Completing with the LE Connection Update Complete meta subevent
    /// 0x03. Units per the C++: interval 1.25 ms, timeout 10 ms,
    /// Ce length 0.625 ms.
    #[allow(clippy::too_many_arguments)]
    pub fn send_connection_update(
        &self,
        min_interval: u16,
        max_interval: u16,
        latency: u16,
        timeout: u16,
        min_ce: u16,
        max_ce: u16,
    ) -> bool {
        let words = [
            self.connection_id,
            min_interval,
            max_interval,
            latency,
            timeout,
            min_ce,
            max_ce,
        ];
        let mut params = [0u8; 14];
        for (i, w) in words.iter().enumerate() {
            params[i * 2] = (w & 0xFF) as u8;
            params[i * 2 + 1] = (w >> 8) as u8;
        }
        self.send_and_wait(
            OGF_LE_OPCODE | OCF_LE_CONNECTION_UPDATE,
            &params,
            LE_META_CONN_UPDATE,
            10,
        )
    }

    /// `RawHci::SendCommand` + `SendAndWaitForResponse`: send the
    /// Command packet, then wait (poll 2 s × 5) for the matching
    /// Completion. `meta_sub_event` selects the LE meta subevent that
    /// Completes the command (both of ours do); `response_len` is the
    /// Byte length the response must carry (status + handle + …).
    fn send_and_wait(
        &self,
        opcode: u16,
        params: &[u8],
        meta_sub_event: u8,
        response_len: usize,
    ) -> bool {
        if self.sock < 0 {
            return false;
        }
        let mut packet = Vec::with_capacity(4 + params.len());
        packet.push(HCI_COMMAND_PKT);
        packet.extend_from_slice(&opcode.to_le_bytes());
        packet.push(params.len() as u8);
        packet.extend_from_slice(params);

        // Send (EINTR retry; EPERM = no CAP_NET_RAW → false, like the
        // C++).
        loop {
            // SAFETY: packet is a valid buffer of exactly its length.
            let n = unsafe {
                libc::send(
                    self.sock,
                    packet.as_ptr() as *const libc::c_void,
                    packet.len(),
                    0,
                )
            };
            if n == packet.len() as libc::ssize_t {
                break;
            }
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) | Some(libc::EAGAIN) => continue,
                _ => {
                    warn!("RawHci: unable to send command {opcode:#06x}: {e}");
                    return false;
                }
            }
        }

        // Wait for the matching event (5 × 2 s, like the C++).
        for _ in 0..5 {
            let mut pfd = libc::pollfd {
                fd: self.sock,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: pfd is a valid single-entry pollfd array.
            let rc = unsafe { libc::poll(&mut pfd, 1, 2000) };
            if rc == 0 {
                warn!("RawHci: timed out waiting for the {opcode:#06x} response");
                return false;
            }
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                warn!("RawHci: poll failed: {e}");
                return false;
            }
            let mut buffer = [0u8; 260];
            // SAFETY: buffer is a valid read destination.
            let len = unsafe {
                libc::read(
                    self.sock,
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    buffer.len(),
                )
            };
            if len < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                warn!("RawHci: failed to read the command response: {e}");
                return false;
            }
            let len = len as usize;
            // An HCI event: type(1) + hdr{evt, plen}(2) + params.
            if len < 1 + 2 {
                continue;
            }
            let evt = buffer[1];
            let plen = buffer[2] as usize;
            if len < 3 + plen {
                // Truncated; read the next event.
                continue;
            }
            let p = &buffer[3..3 + plen];
            match evt {
                EVT_CMD_STATUS => {
                    // Evt_cmd_status{status, ncmd, opcode} — matching
                    // Opcode with nonzero status is final; zero means
                    // Pending (keep waiting).
                    if p.len() >= 4 {
                        let status = p[0];
                        let op = u16::from_le_bytes([p[2], p[3]]);
                        if op == opcode && status != 0 {
                            warn!(
                                "RawHci: command {opcode:#06x} error response: status \
                                 {status:#04x}"
                            );
                            return false;
                        }
                    }
                }
                EVT_CMD_COMPLETE => {
                    // Evt_cmd_complete{ncmd, opcode} + return params.
                    if p.len() >= 3 {
                        let op = u16::from_le_bytes([p[1], p[2]]);
                        if op == opcode {
                            // Our two commands complete via LE meta
                            // Events, not command complete — but honor
                            // A matching completion anyway (status +
                            // Handle, like the C++'s generic path).
                            let body = &p[3..];
                            if body.len() >= 3 {
                                let status = body[0];
                                let handle = u16::from_le_bytes([body[1], body[2]]);
                                if handle == self.connection_id {
                                    return status == 0;
                                }
                            }
                        }
                    }
                }
                EVT_LE_META_EVENT => {
                    // Evt_le_meta_event{subevent} + subevent params.
                    if !p.is_empty() && p[0] == meta_sub_event {
                        let body = &p[1..];
                        if body.len() >= response_len {
                            let status = body[0];
                            let handle = u16::from_le_bytes([body[1], body[2]]);
                            if handle == self.connection_id {
                                return status == 0;
                            }
                            // Somebody else's response; keep waiting.
                        } else {
                            return false;
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }
}

impl Drop for RawHci {
    fn drop(&mut self) {
        if self.sock >= 0 {
            // SAFETY: plain close of our own fd.
            unsafe { libc::close(self.sock) };
        }
    }
}

impl HciDevListReq {
    /// The filled entries (`dev_num` of them).
    fn dev_iter(&self) -> impl Iterator<Item = &HciDevReq> {
        let n = (self.dev_num as usize).min(HCI_MAX_DEV);
        self.dev_req[..n].iter()
    }
}

impl HciConnListReq {
    /// The filled entries (`conn_num` of them).
    fn conn_iter(&self) -> impl Iterator<Item = &HciConnInfo> {
        let n = (self.conn_num as usize).min(10);
        self.conn_info[..n].iter()
    }
}

/// `RawHci::SystemConfig` + `ReadSysConfig`: the kernel's live default
/// LE connection parameters, read over the management socket — **no
/// Privileges needed** (the C++: "Root should not be needed for this
/// One"). The connect_test utility uses exactly this to check that the
/// 20 ms interval (16 × 1.25 ms) is actually configured; bluez's
/// Default is 30 ms, and the ASHA stream needs 16.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemConfig {
    /// MGMT option 0x0017, units of 1.25 ms.
    pub min_conn_interval: u16,
    /// MGMT option 0x0018, units of 1.25 ms.
    pub max_conn_interval: u16,
    /// Both interval options were present in the response.
    pub has_intervals: bool,
}

impl SystemConfig {
    /// The connect_test verdict: min == max == 16 is the ASHA
    /// Requirement (20 ms); anything else needs the main.conf fix.
    pub fn interval_is_asha_ok(&self) -> bool {
        self.has_intervals && self.min_conn_interval == 16 && self.max_conn_interval == 16
    }
}

/// MGMT_OP_READ_DEF_SYSTEM_CONFIG (0x004b) over the control channel.
/// `None` = the mgmt socket or the read failed.
pub fn read_system_config() -> Option<SystemConfig> {
    const HCI_CHANNEL_CONTROL: u16 = 3;
    const HCI_DEV_NONE: u16 = 0xffff;
    const MGMT_OP_READ_DEF_SYSTEM_CONFIG: u16 = 0x004b;
    const MGMT_EV_CMD_COMPLETE: u16 = 0x0001;

    // SAFETY: plain socket creation.
    let sock = unsafe {
        libc::socket(
            AF_BLUETOOTH,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            BTPROTO_HCI,
        )
    };
    if sock < 0 {
        return None;
    }
    // SAFETY: cleanup closes the fd this function opened and still
    // owns (fd >= 0 checked above); it runs exactly once on every
    // exit path that did not return the fd; no memory is passed.
    let cleanup = |fd: RawFd| unsafe { libc::close(fd) };

    let addr = SockaddrHci {
        hci_family: AF_BLUETOOTH as u16,
        hci_dev: HCI_DEV_NONE,
        hci_channel: HCI_CHANNEL_CONTROL,
    };
    // SAFETY: addr is a valid sockaddr of its own length.
    if unsafe {
        libc::bind(
            sock,
            &addr as *const SockaddrHci as *const libc::sockaddr,
            std::mem::size_of::<SockaddrHci>() as libc::socklen_t,
        )
    } != 0
    {
        cleanup(sock);
        return None;
    }

    // The 6-byte mgmt header: {opcode 0x004b, index 0, len 0}, LE.
    let req = [
        (MGMT_OP_READ_DEF_SYSTEM_CONFIG & 0xFF) as u8,
        (MGMT_OP_READ_DEF_SYSTEM_CONFIG >> 8) as u8,
        0,
        0,
        0,
        0,
    ];
    let mut sent = 0usize;
    while sent < req.len() {
        // SAFETY: req is a valid buffer; sent stays in bounds.
        let n = unsafe {
            libc::send(
                sock,
                req.as_ptr().add(sent) as *const libc::c_void,
                req.len() - sent,
                0,
            )
        };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            cleanup(sock);
            return None;
        }
        sent += n as usize;
    }

    // Read events until the CMD COMPLETE for our opcode (2 s
    // Deadline, like the C++'s reads).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut buffer = [0u8; 4096];
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: sock,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd is a valid single-entry pollfd array.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc == 0 {
            break;
        }
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        // SAFETY: buffer is a valid read destination.
        let len =
            unsafe { libc::read(sock, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len()) };
        if len < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        let len = len as usize;
        // Mgmt frame: {opcode u16, index u16, len u16, payload}.
        if len < 6 {
            continue;
        }
        let ev_opcode = u16::from_le_bytes([buffer[0], buffer[1]]);
        let plen = u16::from_le_bytes([buffer[4], buffer[5]]) as usize;
        if ev_opcode != MGMT_EV_CMD_COMPLETE || len < 6 + plen {
            // Other events (index added, …) — keep reading.
            continue;
        }
        let p = &buffer[6..6 + plen];
        // CMD COMPLETE payload: {cmd opcode u16, status u8, params}.
        if p.len() < 3 {
            continue;
        }
        let cmd = u16::from_le_bytes([p[0], p[1]]);
        if cmd != MGMT_OP_READ_DEF_SYSTEM_CONFIG {
            continue;
        }
        let cfg = parse_system_config_tlvs(&p[3..]);
        cleanup(sock);
        return Some(cfg);
    }
    cleanup(sock);
    None
}

/// Parse the CMD COMPLETE parameter list: mgmt TLVs of
/// {type u16, len u8, data} (see bluez src/adapter.c's load defaults).
fn parse_system_config_tlvs(tlvs: &[u8]) -> SystemConfig {
    let mut cfg = SystemConfig::default();
    let (mut have_min, mut have_max) = (false, false);
    let mut p = tlvs;
    while p.len() >= 3 {
        let t = u16::from_le_bytes([p[0], p[1]]);
        let dlen = p[2] as usize;
        if p.len() < 3 + dlen {
            break;
        }
        let data = &p[3..3 + dlen];
        match (t, data.len()) {
            (0x0017, 2) => {
                cfg.min_conn_interval = u16::from_le_bytes([data[0], data[1]]);
                have_min = true;
            }
            (0x0018, 2) => {
                cfg.max_conn_interval = u16::from_le_bytes([data[0], data[1]]);
                have_max = true;
            }
            _ => {}
        }
        p = &p[3 + dlen..];
    }
    cfg.has_intervals = have_min && have_max;
    cfg
}

/// SOL_BLUETOOTH socket level for the BT_* options (274, the same
/// Value asha-sink's linux.rs uses).
const SOL_BLUETOOTH: libc::c_int = 274;
/// The BT_PHY getsockopt option at SOL_BLUETOOTH.
const BT_PHY: libc::c_int = 14;
const BT_PHY_LE_1M_TX: u32 = 1 << 9;
const BT_PHY_LE_1M_RX: u32 = 1 << 10;
const BT_PHY_LE_2M_TX: u32 = 1 << 11;
const BT_PHY_LE_2M_RX: u32 = 1 << 12;

/// The verification window for a requested PHY: 60 × 20 ms, the same
/// Window the C++ harness gives the PHY update procedure to land
/// (stream_test.cxx CheckPHY: `for (i = 0; i < 60; ++i) {... usleep(20000); }`).
const PHY_VERIFY_ITERS: usize = 60;
const PHY_VERIFY_INTERVAL_MS: u64 = 20;

/// Read the socket's currently negotiated LE PHY via the BT_PHY
/// Getsockopt (None when the kernel/controller does not support the
/// Query).
fn read_bt_phy(fd: RawFd) -> Option<u32> {
    let mut phys: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as libc::socklen_t;
    // SAFETY: phys/len are valid getsockopt out-params.
    if unsafe {
        libc::getsockopt(
            fd,
            SOL_BLUETOOTH,
            BT_PHY,
            &mut phys as *mut u32 as *mut libc::c_void,
            &mut len,
        )
    } != 0
    {
        // Not all controllers/kernels support the query.
        return None;
    }
    Some(phys)
}

/// Format the LE PHY bits the way the C++ harness prints them.
fn format_le_phys(phys: u32) -> String {
    let mut s = String::new();
    if phys & BT_PHY_LE_1M_TX != 0 {
        s.push_str(" LE_1M_TX");
    }
    if phys & BT_PHY_LE_1M_RX != 0 {
        s.push_str(" LE_1M_RX");
    }
    if phys & BT_PHY_LE_2M_TX != 0 {
        s.push_str(" LE_2M_TX");
    }
    if phys & BT_PHY_LE_2M_RX != 0 {
        s.push_str(" LE_2M_RX");
    }
    if s.is_empty() {
        s.push_str(" (no LE PHY bits set)");
    }
    s
}

/// Does `phys` satisfy the requested PHYs? A request is satisfied when
/// The negotiated set carries the requested PHY in BOTH directions
/// (TX and RX); when both flags were given the host expressed no
/// Preference, so either PHY satisfies.
fn phy_satisfied(phys: u32, want_1m: bool, want_2m: bool) -> bool {
    let one_m = phys & (BT_PHY_LE_1M_TX | BT_PHY_LE_1M_RX) == (BT_PHY_LE_1M_TX | BT_PHY_LE_1M_RX);
    let two_m = phys & (BT_PHY_LE_2M_TX | BT_PHY_LE_2M_RX) == (BT_PHY_LE_2M_TX | BT_PHY_LE_2M_RX);
    match (want_1m, want_2m) {
        (false, false) => true,
        (true, true) => one_m || two_m,
        (true, false) => one_m,
        (false, true) => two_m,
    }
}

/// Log the socket's negotiated PHY (the C++ connect_test's CheckPHY)
/// And, when a PHY was requested via `--phy1m`/`--phy2m`, VERIFY that
/// The request actually landed. The LE Set PHY command only asks the
/// Controller to run the PHY update procedure — the final rate is
/// Negotiated, and the original C++ never checked the result (its
/// TODOs at RawHci.cxx:291-293/323-324; only the test harnesses poll
/// BT_PHY). The btsnoop audit of the healthy reference run showed 2M
/// TX+RX actually active there while the failing Rust field runs had
/// No PHY forcing at all
/// (the reference btsnoop capture showed 2M TX+RX on the wire), so a
/// Requested PHY that silently failed to land deserves a warning.
/// Poll for the harness's 1.2 s window: the success path usually
/// Resolves on the first read (the reference capture landed 2M within
/// 42 ms of the CoC connect), and the poll only blocks the side-setup
/// Thread, in the abnormal case, for the window's duration.
pub fn log_phy(mac: &str, fd: RawFd, want_1m: bool, want_2m: bool) {
    let mut phys = match read_bt_phy(fd) {
        Some(p) => p,
        // Not all controllers/kernels support the query; stay quiet.
        None => return,
    };
    if want_1m || want_2m {
        for _ in 0..PHY_VERIFY_ITERS {
            if phy_satisfied(phys, want_1m, want_2m) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(PHY_VERIFY_INTERVAL_MS));
            match read_bt_phy(fd) {
                Some(p) => phys = p,
                None => return,
            }
        }
        if !phy_satisfied(phys, want_1m, want_2m) {
            let wanted = match (want_1m, want_2m) {
                (true, true) => "a 1M or 2M PHY",
                (true, false) => "the 1M PHY",
                // (false, false) cannot reach here: the want check.
                (false, _) => "the 2M PHY",
            };
            let negotiated = format_le_phys(phys);
            let window_secs = PHY_VERIFY_ITERS as f64 * PHY_VERIFY_INTERVAL_MS as f64 / 1000.0;
            warn!(
                "side {mac}: LE Set PHY requested {wanted} but the link \
                 negotiated{negotiated} after {window_secs:.1} s — the PHY \
                 update did not land. The healthy C++ reference ran 2M TX+RX \
                 on this aid, and its capture landed 2M within 42 ms of the \
                 connect. If the 2M rate \
                 was expected, check that the controller supports LE 2M \
                 (btmgmt info) and that the CAP_NET_RAW capability still \
                 applies to this binary"
            );
        }
    }
    tracing::info!("side {mac}: PHY:{}", format_le_phys(phys));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_masks_match_the_bluez_helpers() {
        // Hci_filter_set_ptype(HCI_EVENT_PKT): 1 << (0x04 - 1)
        assert_eq!(1u32 << (HCI_EVENT_PKT - 1), 0x8);
        // Set_event(EVT_CMD_COMPLETE=0x0E) and (EVT_CMD_STATUS=0x0F)
        assert_eq!(
            (1 << (EVT_CMD_COMPLETE - 1)) | (1 << (EVT_CMD_STATUS - 1)),
            0x6000
        );
        // Set_event(EVT_LE_META_EVENT=0x3E=62): (62-1)>>5 = 1, &31 = 29
        assert_eq!(((EVT_LE_META_EVENT as u32 - 1) >> 5), 1);
        assert_eq!(((EVT_LE_META_EVENT as u32 - 1) & 31), 29);
    }

    #[test]
    fn ioctl_numbers_match_the_uapi() {
        // _IOR('H', 210, int) = 0x80000000 | (4 << 16) | (0x48 << 8) | 210
        assert_eq!(HCIGETDEVLIST, 0x8000_0000 | (4 << 16) | (0x48 << 8) | 210);
        assert_eq!(HCIGETCONNLIST, 0x8000_0000 | (4 << 16) | (0x48 << 8) | 212);
    }

    #[test]
    fn kernel_abi_struct_sizes_and_offsets() {
        // BlueZ/kernel UAPI (bluetooth/{l2cap,hci}.h), natural C
        // alignment: bdaddr_t is packed, the surrounding structs are
        // not.
        assert_eq!(std::mem::size_of::<L2capConnInfo>(), 6);
        assert_eq!(std::mem::offset_of!(L2capConnInfo, dev_class), 2);
        assert_eq!(std::mem::size_of::<HciDevReq>(), 8);
        assert_eq!(std::mem::offset_of!(HciDevReq, dev_opt), 4);
        assert_eq!(std::mem::size_of::<HciDevListReq>(), 4 + HCI_MAX_DEV * 8);
        assert_eq!(std::mem::offset_of!(HciDevListReq, dev_req), 4);
        assert_eq!(std::mem::size_of::<HciConnInfo>(), 16);
        assert_eq!(std::mem::offset_of!(HciConnInfo, _link_mode), 12);
        assert_eq!(std::mem::size_of::<HciConnListReq>(), 4 + 10 * 16);
        assert_eq!(std::mem::offset_of!(HciConnListReq, conn_info), 4);
        // Type_mask(4) + event_mask[2](8) + opcode(2) + trailing
        // padding(2) = sizeof(struct hci_ufilter) the kernel copies.
        assert_eq!(std::mem::size_of::<HciFilter>(), 16);
        assert_eq!(std::mem::offset_of!(HciFilter, opcode), 12);
        assert_eq!(std::mem::size_of::<SockaddrHci>(), 6);
    }

    #[test]
    fn phy_satisfied_requires_both_directions() {
        let one_m = BT_PHY_LE_1M_TX | BT_PHY_LE_1M_RX;
        let two_m = BT_PHY_LE_2M_TX | BT_PHY_LE_2M_RX;
        // No request: any negotiated set satisfies.
        assert!(phy_satisfied(0, false, false));
        // 1M requested: needs both 1M bits.
        assert!(phy_satisfied(one_m, true, false));
        assert!(!phy_satisfied(BT_PHY_LE_1M_TX, true, false));
        assert!(!phy_satisfied(two_m, true, false));
        // 2M requested: needs both 2M bits.
        assert!(phy_satisfied(two_m, false, true));
        assert!(!phy_satisfied(BT_PHY_LE_2M_RX, false, true));
        assert!(!phy_satisfied(one_m, false, true));
        // Both requested: the host expressed no preference — either
        // Satisfies, but nothing negotiated does not.
        assert!(phy_satisfied(one_m, true, true));
        assert!(phy_satisfied(two_m, true, true));
        assert!(!phy_satisfied(0, true, true));
    }

    #[test]
    fn format_le_phys_matches_the_cpp_harness_names() {
        assert_eq!(format_le_phys(0), " (no LE PHY bits set)");
        let all = BT_PHY_LE_1M_TX | BT_PHY_LE_1M_RX | BT_PHY_LE_2M_TX | BT_PHY_LE_2M_RX;
        assert_eq!(format_le_phys(all), " LE_1M_TX LE_1M_RX LE_2M_TX LE_2M_RX");
        // The reference run's negotiation: 2M in both directions.
        assert_eq!(
            format_le_phys(BT_PHY_LE_2M_TX | BT_PHY_LE_2M_RX),
            " LE_2M_TX LE_2M_RX"
        );
    }

    #[test]
    fn phy_verify_window_matches_the_cpp_harness() {
        // Stream_test.cxx CheckPHY: 60 iterations × usleep(20000) —
        // 1.2 s total for the PHY update procedure to land.
        assert_eq!(PHY_VERIFY_ITERS, 60);
        assert_eq!(PHY_VERIFY_INTERVAL_MS, 20);
        assert_eq!(
            PHY_VERIFY_ITERS as u64 * PHY_VERIFY_INTERVAL_MS,
            1200,
            "the window must stay the C++ harness's 1.2 s"
        );
    }

    #[test]
    fn opcode_packing() {
        // Cmd_opcode_pack(0x08, 0x0032) = 0x2032; (0x08, 0x0013) = 0x2013
        assert_eq!(OGF_LE_OPCODE | OCF_LE_SET_PHY, 0x2032);
        assert_eq!(OGF_LE_OPCODE | OCF_LE_CONNECTION_UPDATE, 0x2013);
    }

    #[test]
    fn mgmt_tlv_parse() {
        // The connect_test scenario: intervals 16/16 (the good config)
        // Carried as TLVs 0x0017/0x0018 around unrelated options.
        let mut tlvs = Vec::new();
        tlvs.extend_from_slice(&0x0024u16.to_le_bytes()); // some other option
        tlvs.push(4);
        tlvs.extend_from_slice(&[9, 9, 9, 9]);
        tlvs.extend_from_slice(&0x0017u16.to_le_bytes());
        tlvs.push(2);
        tlvs.extend_from_slice(&16u16.to_le_bytes());
        tlvs.extend_from_slice(&0x0018u16.to_le_bytes());
        tlvs.push(2);
        tlvs.extend_from_slice(&16u16.to_le_bytes());
        let cfg = parse_system_config_tlvs(&tlvs);
        assert!(cfg.has_intervals);
        assert!(cfg.interval_is_asha_ok());
        assert_eq!(cfg.min_conn_interval, 16);
        assert_eq!(cfg.max_conn_interval, 16);

        // Bluez defaults (24..40 on many distros): not ASHA-ok.
        let mut bad = Vec::new();
        bad.extend_from_slice(&0x0017u16.to_le_bytes());
        bad.push(2);
        bad.extend_from_slice(&24u16.to_le_bytes());
        bad.extend_from_slice(&0x0018u16.to_le_bytes());
        bad.push(2);
        bad.extend_from_slice(&40u16.to_le_bytes());
        let cfg = parse_system_config_tlvs(&bad);
        assert!(cfg.has_intervals);
        assert!(!cfg.interval_is_asha_ok());

        // Truncated TLV (declares 2 data bytes, only 1 present): the
        // Parser stops at it without panicking — nothing is parsed.
        let cfg = parse_system_config_tlvs(&[0x17, 0x00, 2, 0x10]);
        assert!(!cfg.has_intervals);
        assert_eq!(cfg.min_conn_interval, 0);
    }
}
