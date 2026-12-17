// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! R8: the Linux Bluetooth MGMT observer — a supplementary,
//! READ-ONLY window onto information BlueZ does not expose over
//! D-Bus (per the R1-R12 reliability investigation, 2026-12-02).
//!
//! Kernel facts this is built on (verified against torvalds/linux
//! net/bluetooth/{hci_sock.c,mgmt.c} and BlueZ doc/mgmt-protocol.rst):
//!
//! * MGMT events are a BROADCAST: `__hci_send_to_channel` walks every
//!   bound `HCI_CHANNEL_CONTROL` socket and clones each event to it.
//!   A second mgmt socket therefore RECEIVES everything bluetoothd
//!   receives without taking anything away from it — observation
//!   cannot interfere with BlueZ's management ownership.
//! * The socket is `AF_BLUETOOTH / BTPROTO_HCI / SOCK_RAW` (or
//!   SOCK_CLOEXEC|SOCK_RAW) bound with `hci_dev = HCI_DEV_NONE`,
//!   `hci_channel = HCI_CHANNEL_CONTROL`. Opening it and issuing
//!   commands requires CAP_NET_ADMIN — the SAME privilege class the
//!   existing RawHci path already uses (CAP_NET_RAW); nothing new is
//!   granted.
//! * This observer NEVER issues a command that mutates state. It
//!   sends exactly one command at startup — `Read Version` (0x0001)
//!   — purely to detect liveness, and treats the reply as a socket
//!   health probe. Everything else is passive event reception. (The
//!   kernel requires a command before index events are delivered to
//!   a new socket in some configurations; Read Version is the
//!   canonical benign probe btmgmt itself uses first.)
//!
//! Events parsed (the ASHA-relevant subset of the 52 documented):
//! `0x0004 Index Added`, `0x0005 Index Removed`, `0x000A New Long
//! Term Key`, `0x000B Device Connected`, `0x000C Device
//! Disconnected`, `0x000D Connect Failed`, `0x0011 Authentication
//! Failed`, `0x0012 Device Found`, `0x0016 Device Unpaired`,
//! `0x0018 New Identity Resolving Key`, `0x001C New Connection
//! Parameter`, `0x002B/0x002C Advertisement Monitor Added/Removed`.
//!
//! SECURITY: `New Long Term Key` and `New Identity Resolving Key`
//! carry key material. The parser captures ONLY the non-secret
//! metadata (address, address type, store hint, key type,
//! central/peripheral role) and deliberately DROPS the key bytes —
//! [`MgmtEvent::NewLongTermKey`] has no field that can hold a key,
//! so no debug print, log line, or serialization can leak one.
//! BlueZ remains the sole owner of stored keys.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// The mgmt channel value (`HCI_CHANNEL_CONTROL`).
pub const HCI_CHANNEL_CONTROL: u16 = 1;
/// Bind to all controllers (`HCI_DEV_NONE`): index events arrive for
/// every controller without opening one per index.
pub const HCI_DEV_NONE: u16 = 0xFFFF;
/// The special controller index meaning "not a controller".
pub const MGMT_INDEX_NONE: u16 = 0xFFFF;

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;

/// `struct sockaddr_hci` (kernel ABI): family, dev, channel (6 bytes,
/// three naturally aligned `u16`s, no padding).
#[repr(C)]
struct SockaddrHci {
    hci_family: u16,
    hci_dev: u16,
    hci_channel: u16,
}

// ---------------------------------------------------------------------
// The event model
// ---------------------------------------------------------------------

/// The mgmt address types (mgmt-protocol.rst).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MgmtAddressType {
    BrEdr,
    LePublic,
    LeRandom,
    /// Any other value: kept raw, never guessed.
    Other(u8),
}

impl MgmtAddressType {
    fn from_raw(v: u8) -> Self {
        match v {
            0 => Self::BrEdr,
            1 => Self::LePublic,
            2 => Self::LeRandom,
            other => Self::Other(other),
        }
    }
    /// The 6 address bytes rendered `AA:BB:CC:DD:EE:FF`. A kernel
    /// `bdaddr_t` stores the address LSB-first, so the DISPLAY
    /// (btmgmt, bluetoothctl) is the array REVERSED: bytes[5] is the
    /// most significant octet.
    pub fn render_address(bytes: &[u8; 6]) -> String {
        bytes
            .iter()
            .rev()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }
}

/// The Device Disconnected reasons (mgmt-protocol.rst).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectReason {
    Unspecified,
    ConnectionTimeout,
    TerminatedByLocalHost,
    TerminatedByRemoteHost,
    /// 0x04 — the link died of an authentication failure: R9's key
    /// evidence.
    TerminatedByAuthFailure,
    TerminatedByLocalHostForSuspend,
    Other(u8),
}

impl DisconnectReason {
    fn from_raw(v: u8) -> Self {
        match v {
            0x00 => Self::Unspecified,
            0x01 => Self::ConnectionTimeout,
            0x02 => Self::TerminatedByLocalHost,
            0x03 => Self::TerminatedByRemoteHost,
            0x04 => Self::TerminatedByAuthFailure,
            0x05 => Self::TerminatedByLocalHostForSuspend,
            other => Self::Other(other),
        }
    }
}

/// One parsed mgmt event — the ASHA-relevant subset. Key material is
/// structurally absent (see the module SECURITY note).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MgmtEvent {
    /// 0x0004: a controller index appeared (a dongle was plugged, or
    /// the controller was (re)powered).
    IndexAdded { controller: u16 },
    /// 0x0005: a controller index went away (dongle removed / BlueZ
    /// restart re-enumerating).
    IndexRemoved { controller: u16 },
    /// 0x000A: pairing completed for this address — key material
    /// DROPPED, only the metadata is observable. `store_hint` = the
    /// kernel expects the key to be persisted (BlueZ stores it).
    NewLongTermKey {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        store_hint: bool,
        key_type: u8,
        central: bool,
    },
    /// 0x000B: a baseband connection was established. The kernel
    /// already resolved the address through the IRK when one is
    /// known — this is the CURRENT address of the aid.
    DeviceConnected {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        initiated_by_us: bool,
    },
    /// 0x000C: the baseband connection was lost, with the reason.
    DeviceDisconnected {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        reason: DisconnectReason,
    },
    /// 0x000D: an outgoing connection attempt failed (per-attempt
    /// status, e.g. 0x04 Authentication Failed, 0x09 Not Connected).
    ConnectFailed {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        status: u8,
    },
    /// 0x0011: authentication with the remote failed — the R9
    /// evidence event. `status` is the mgmt status code (0x04
    /// Authentication Failed, 0x05 PIN or Key Missing ...).
    AuthenticationFailed {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        status: u8,
    },
    /// 0x0012: an advertising report during discovery.
    DeviceFound {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        rssi: i8,
        /// The raw EIR data (R10 may parse ASHA Service Data from it).
        eir: Vec<u8>,
    },
    /// 0x0016: the device was unpaired (BlueZ or the user removed the
    /// bond) — R6/R9 bookkeeping.
    DeviceUnpaired {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
    },
    /// 0x0018: an identity resolving key was generated — key material
    /// DROPPED; the fact that identity resolution for this address
    /// will now succeed is the observable part.
    NewIdentityResolvingKey {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        store_hint: bool,
    },
    /// 0x001C: connection parameters reported by the controller —
    /// R11's OBSERVED (not requested) parameters, in the BT spec's
    /// units (interval × 1.25 ms, timeout × 10 ms).
    NewConnectionParameter {
        controller: u16,
        address: String,
        address_type: MgmtAddressType,
        min_interval_units: u16,
        max_interval_units: u16,
        latency: u16,
        supervision_timeout_units: u16,
    },
    /// Any other event: kept as (code, controller, payload-length).
    /// Unknown events are NOT errors — the kernel emits 52+ kinds and
    /// this observer subscribes to all of them; ignoring the rest is
    /// correct behavior, and recording their identity keeps the log
    /// honest.
    Other {
        code: u16,
        controller: u16,
        len: u16,
    },
}

// ---------------------------------------------------------------------
// The parser (pure; unit-testable without any socket)
// ---------------------------------------------------------------------

/// The mgmt status code meaning "PIN or Key Missing" (mgmt-protocol
/// Error Codes table) — the one status that, on an authentication
/// event, is explicit missing-key evidence (R9).
pub const MGMT_STATUS_PIN_OR_KEY_MISSING: u8 = 0x06;

/// The mgmt status code meaning "Authentication Failed".
pub const MGMT_STATUS_AUTH_FAILED: u8 = 0x04;

/// Parse one mgmt packet (event): 6-byte header
/// `code (u16 LE) / controller_index (u16 LE) / param_len (u16 LE)`
/// followed by the parameters. Truncated or malformed packets return
/// None — the observer drops them and counts the drop, never panics.
pub fn parse_event(packet: &[u8]) -> Option<MgmtEvent> {
    if packet.len() < 6 {
        return None;
    }
    let code = u16::from_le_bytes([packet[0], packet[1]]);
    let controller = u16::from_le_bytes([packet[2], packet[3]]);
    let len = u16::from_le_bytes([packet[4], packet[5]]);
    let params = packet.get(6..6 + len as usize)?;

    // The shared (address, type) prefix of most events.
    let addr_at = |p: &[u8]| -> Option<(String, MgmtAddressType)> {
        let bytes: [u8; 6] = p.get(..6)?.try_into().ok()?;
        let t = MgmtAddressType::from_raw(*p.get(6)?);
        Some((MgmtAddressType::render_address(&bytes), t))
    };

    match code {
        0x0004 => Some(MgmtEvent::IndexAdded { controller }),
        0x0005 => Some(MgmtEvent::IndexRemoved { controller }),
        0x000A => {
            // store_hint(1) addr(6) type(1) key_type(1) central(1)
            // enc_size(1) ediv(2) rand(8) value(16) = 37 bytes; the
            // KEY FIELDS (ediv/rand/value) are parsed past, never
            // stored.
            if params.len() < 12 {
                return None;
            }
            let (address, address_type) = addr_at(&params[1..])?;
            Some(MgmtEvent::NewLongTermKey {
                controller,
                address,
                address_type,
                store_hint: params[0] != 0,
                key_type: params[8],
                central: params[9] != 0,
            })
        }
        0x000B => {
            // addr(6) type(1) flags(4) eir_len(2) eir(...)
            if params.len() < 13 {
                return None;
            }
            let (address, address_type) = addr_at(params)?;
            let flags = u32::from_le_bytes(params[7..11].try_into().ok()?);
            Some(MgmtEvent::DeviceConnected {
                controller,
                address,
                address_type,
                // MGMT_DEV_FOUND_INITIATED_CONN (bit 3): we created it.
                initiated_by_us: flags & (1 << 3) != 0,
            })
        }
        0x000C => {
            // addr(6) type(1) reason(1)
            if params.len() < 8 {
                return None;
            }
            let (address, address_type) = addr_at(params)?;
            Some(MgmtEvent::DeviceDisconnected {
                controller,
                address,
                address_type,
                reason: DisconnectReason::from_raw(params[7]),
            })
        }
        0x000D => {
            // addr(6) type(1) status(1)
            if params.len() < 8 {
                return None;
            }
            let (address, address_type) = addr_at(params)?;
            Some(MgmtEvent::ConnectFailed {
                controller,
                address,
                address_type,
                status: params[7],
            })
        }
        0x0011 => {
            // addr(6) type(1) status(1)
            if params.len() < 8 {
                return None;
            }
            let (address, address_type) = addr_at(params)?;
            Some(MgmtEvent::AuthenticationFailed {
                controller,
                address,
                address_type,
                status: params[7],
            })
        }
        0x0012 => {
            // addr(6) type(1) rssi(1) flags(4) eir_len(2) eir(...)
            if params.len() < 14 {
                return None;
            }
            let (address, address_type) = addr_at(params)?;
            let eir_len = u16::from_le_bytes(params[12..14].try_into().ok()?) as usize;
            let eir = params.get(14..14 + eir_len)?.to_vec();
            Some(MgmtEvent::DeviceFound {
                controller,
                address,
                address_type,
                rssi: params[7] as i8,
                eir,
            })
        }
        0x0016 => {
            if params.len() < 7 {
                return None;
            }
            let (address, address_type) = addr_at(params)?;
            Some(MgmtEvent::DeviceUnpaired {
                controller,
                address,
                address_type,
            })
        }
        0x0018 => {
            // store_hint(1) addr(6) type(1) key(16) — key DROPPED.
            if params.len() < 8 {
                return None;
            }
            let (address, address_type) = addr_at(&params[1..])?;
            Some(MgmtEvent::NewIdentityResolvingKey {
                controller,
                address,
                address_type,
                store_hint: params[0] != 0,
            })
        }
        0x001C => {
            // store_hint(1) addr(6) type(1) min(2) max(2) lat(2) sup(2)
            if params.len() < 16 {
                return None;
            }
            let (address, address_type) = addr_at(&params[1..])?;
            let u16le = |o: usize| -> Option<u16> {
                params
                    .get(o..o + 2)
                    .and_then(|s| s.try_into().ok())
                    .map(u16::from_le_bytes)
            };
            Some(MgmtEvent::NewConnectionParameter {
                controller,
                address,
                address_type,
                min_interval_units: u16le(8)?,
                max_interval_units: u16le(10)?,
                latency: u16le(12)?,
                supervision_timeout_units: u16le(14)?,
            })
        }
        _ => Some(MgmtEvent::Other {
            code,
            controller,
            len,
        }),
    }
}

// ---------------------------------------------------------------------
// The observer
// ---------------------------------------------------------------------

type EventCallback = Arc<dyn Fn(&MgmtEvent) + Send + Sync>;

/// The observer's health (for diagnostics and tests).
#[derive(Debug, Default)]
pub struct MgmtObserverStats {
    /// Events delivered to the callback.
    pub delivered: AtomicU64,
    /// Packets that failed to parse (truncated/malformed).
    pub dropped_malformed: AtomicU64,
    /// The observer generation: bumped by every (re)start; callbacks
    /// receive it so stale readers can discard their own work.
    pub generation: AtomicU64,
}

/// A running (or stopped) MGMT observer. Clone-safe handle; the
/// socket and reader thread live in the Arc and shut down on Drop
/// (or explicitly through [`MgmtObserver::stop`]).
pub struct MgmtObserver {
    inner: Arc<Inner>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

struct Inner {
    sock: Mutex<Option<i32>>,
    stop: AtomicBool,
    stats: MgmtObserverStats,
    callback: Mutex<Option<EventCallback>>,
}

impl std::fmt::Debug for MgmtObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MgmtObserver")
            .field("running", &self.is_running())
            .field("delivered", &self.stats().delivered.load(Ordering::Relaxed))
            .finish()
    }
}

impl MgmtObserver {
    /// Open the mgmt control socket and start the reader thread.
    /// `Err(reason)` when the socket cannot be opened — most commonly
    /// "Operation not permitted" (no CAP_NET_ADMIN) or "Address
    /// family not supported" (Bluetooth stack absent). The caller
    /// treats the observer as OPTIONAL diagnostics: an error here
    /// never blocks the application.
    pub fn start() -> Result<Arc<Self>, String> {
        let fd = Self::open_socket()?;
        let inner = Arc::new(Inner {
            sock: Mutex::new(Some(fd)),
            stop: AtomicBool::new(false),
            stats: MgmtObserverStats::default(),
            callback: Mutex::new(None),
        });
        inner.stats.generation.fetch_add(1, Ordering::Relaxed);

        // The liveness probe: Read Version (0x0001), index NONE.
        // One 10-byte command packet, purely to (a) confirm the
        // socket is writable and (b) satisfy kernels that want a
        // command before index events flow to a new socket. The
        // reply arrives as an ordinary event and is parsed as
        // Other{code:0x0001} — harmless by construction.
        let probe = [0x01u8, 0x00, 0xFF, 0xFF, 0x00, 0x00];
        // SAFETY: fd is a freshly opened, owned raw fd.
        unsafe {
            if libc::write(fd, probe.as_ptr().cast(), probe.len()) < 0 {
                let err = std::io::Error::last_os_error();
                libc::close(fd);
                return Err(format!("mgmt probe write failed: {err}"));
            }
        }

        let reader_inner = Arc::clone(&inner);
        let handle = std::thread::Builder::new()
            .name("mgmt-observer".to_owned())
            .spawn(move || reader_loop(reader_inner))
            .map_err(|e| {
                // The socket must not leak on a spawn failure.
                if let Some(fd) = inner.sock.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    // SAFETY: fd was take()n from the socket slot
                    // exactly once (the reader thread never started on
                    // this spawn-failure path); close runs once; no
                    // memory is passed.
                    unsafe { libc::close(fd) };
                }
                format!("mgmt observer thread spawn failed: {e}")
            })?;

        Ok(Arc::new(Self {
            inner,
            reader: Mutex::new(Some(handle)),
        }))
    }

    /// The AF_BLUETOOTH/HCI_CHANNEL_CONTROL socket, bound to
    /// HCI_DEV_NONE (all controllers). CAP_NET_ADMIN is required to
    /// bind; a plain user gets EPERM and we surface that verbatim.
    fn open_socket() -> Result<i32, String> {
        // SAFETY: plain socket creation; fd checked below.
        let fd = unsafe {
            libc::socket(
                AF_BLUETOOTH,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                BTPROTO_HCI,
            )
        };
        if fd < 0 {
            return Err(format!("mgmt socket: {}", std::io::Error::last_os_error()));
        }
        let addr = SockaddrHci {
            hci_family: AF_BLUETOOTH as u16,
            hci_dev: HCI_DEV_NONE,
            hci_channel: HCI_CHANNEL_CONTROL,
        };
        // SAFETY: addr is a valid sockaddr_hci of its own 6-byte size.
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const SockaddrHci as *const libc::sockaddr,
                std::mem::size_of::<SockaddrHci>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            // SAFETY: fd is ours and open.
            unsafe { libc::close(fd) };
            return Err(format!("mgmt bind: {err}"));
        }
        Ok(fd)
    }

    /// Install the event callback. Called before events of interest
    /// can race past the reader start; events already delivered are
    /// gone (the reader begins with no callback and counts nothing).
    pub fn set_event_callback(&self, f: impl Fn(&MgmtEvent) + Send + Sync + 'static) {
        *self
            .inner
            .callback
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(f));
    }

    /// The current stats snapshot.
    pub fn stats(&self) -> &MgmtObserverStats {
        &self.inner.stats
    }

    /// Whether the reader thread is still alive.
    pub fn is_running(&self) -> bool {
        !self.inner.stop.load(Ordering::Relaxed)
            && self
                .reader
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|h| !h.is_finished())
    }

    /// Stop the reader and close the socket. Idempotent; safe from
    /// any thread. The generation is left as-is (a RESTART bumps it).
    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        // Wake the blocking read by closing the socket out from under
        // it: the reader's recv then fails and the loop exits. Taking
        // the fd also guarantees no double close.
        if let Some(fd) = self
            .inner
            .sock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            // SAFETY: fd is ours, taken exactly once.
            unsafe { libc::close(fd) };
        }
        if let Some(h) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
    }
}

impl Drop for MgmtObserver {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The reader loop: blocking recv with a stop-aware timeout, parse,
/// count, dispatch. Socket errors (other than a stop) end the loop —
/// the observer reports not-running and the APPLICATION decides
/// whether to restart it (bounded, never a spin).
fn reader_loop(inner: Arc<Inner>) {
    let mut buf = [0u8; 4096];
    // A poll timeout so the stop flag is checked even with no
    // traffic: the socket recv would otherwise block forever and
    // stop() would rely solely on the close-race (which is also
    // handled, this is defense in depth).
    loop {
        if inner.stop.load(Ordering::Relaxed) {
            return;
        }
        let fd = match *inner.sock.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(fd) => fd,
            None => return, // stopped: socket taken
        };
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd is a valid pollfd.
        let rc = unsafe { libc::poll(&mut pfd, 1, 250) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            // A real error (or EBADF after a stop-time close): exit.
            if !inner.stop.load(Ordering::Relaxed) {
                tracing::warn!("mgmt observer: poll failed: {err}; observer stopped");
            }
            return;
        }
        if rc == 0 {
            continue; // timeout: re-check stop
        }
        // SAFETY: fd is open and readable; buf is ours.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            if !inner.stop.load(Ordering::Relaxed) {
                if n == 0 {
                    tracing::warn!("mgmt observer: socket closed by the kernel; observer stopped");
                } else {
                    tracing::warn!(
                        "mgmt observer: read failed: {}; observer stopped",
                        std::io::Error::last_os_error()
                    );
                }
            }
            return;
        }
        let packet = &buf[..n as usize];
        match parse_event(packet) {
            Some(event) => {
                inner.stats.delivered.fetch_add(1, Ordering::Relaxed);
                if let Some(cb) = inner
                    .callback
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    cb(&event);
                }
            }
            None => {
                inner
                    .stats
                    .dropped_malformed
                    .fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    "mgmt observer: dropped a malformed packet ({} bytes)",
                    packet.len()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Header helper: code, controller, params.
    fn pkt(code: u16, controller: u16, params: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(6 + params.len());
        v.extend_from_slice(&code.to_le_bytes());
        v.extend_from_slice(&controller.to_le_bytes());
        v.extend_from_slice(&(params.len() as u16).to_le_bytes());
        v.extend_from_slice(params);
        v
    }

    const ADDR: [u8; 6] = [0x95, 0xF6, 0x21, 0xB0, 0x09, 0x5C]; // 4A:BB:CC:DD:EE:01
    const ADDR_STR: &str = "4A:BB:CC:DD:EE:01";

    #[test]
    fn parses_device_connected_with_the_initiator_flag() {
        let params = [
            ADDR.as_slice(),
            &[2u8 /* LE Random */],
            &0x0008u32.to_le_bytes(),
            &0u16.to_le_bytes(),
        ]
        .concat();
        let e = parse_event(&pkt(0x000B, 0, &params)).expect("parses");
        match e {
            MgmtEvent::DeviceConnected {
                address,
                address_type,
                initiated_by_us,
                ..
            } => {
                assert_eq!(address, ADDR_STR);
                assert_eq!(address_type, MgmtAddressType::LeRandom);
                assert!(initiated_by_us);
            }
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn parses_device_disconnected_with_the_reason_codes() {
        for (raw, expected) in [
            (0x01u8, DisconnectReason::ConnectionTimeout),
            (0x02, DisconnectReason::TerminatedByLocalHost),
            (0x03, DisconnectReason::TerminatedByRemoteHost),
            (0x04, DisconnectReason::TerminatedByAuthFailure),
            (0x42, DisconnectReason::Other(0x42)),
        ] {
            let params = [ADDR.as_slice(), &[1u8], &[raw]].concat();
            let e = parse_event(&pkt(0x000C, 3, &params)).expect("parses");
            match e {
                MgmtEvent::DeviceDisconnected {
                    reason, controller, ..
                } => {
                    assert_eq!(reason, expected);
                    assert_eq!(controller, 3);
                }
                other => panic!("wrong event: {other:?}"),
            }
        }
    }

    #[test]
    fn parses_authentication_failed_with_the_status() {
        let params = [ADDR.as_slice(), &[2u8], &[MGMT_STATUS_PIN_OR_KEY_MISSING]].concat();
        let e = parse_event(&pkt(0x0011, 0, &params)).expect("parses");
        match e {
            MgmtEvent::AuthenticationFailed {
                address, status, ..
            } => {
                assert_eq!(address, ADDR_STR);
                assert_eq!(status, MGMT_STATUS_PIN_OR_KEY_MISSING);
            }
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn parses_connect_failed() {
        let params = [ADDR.as_slice(), &[2u8], &[0x04]].concat();
        assert!(matches!(
            parse_event(&pkt(0x000D, 0, &params)),
            Some(MgmtEvent::ConnectFailed { status: 0x04, .. })
        ));
    }

    #[test]
    fn parses_new_ltk_and_drops_the_key_material() {
        // store_hint(1) addr(6) type(1) key_type(1) central(1)
        // enc_size(1) ediv(2) rand(8) value(16)
        let mut params = vec![1u8];
        params.extend_from_slice(&ADDR);
        params.push(2); // LE Random
        params.push(0x03); // authenticated P-256
        params.push(1); // we are central
        params.push(16); // enc size
        params.extend_from_slice(&[0xAA, 0xBB]); // ediv
        params.extend_from_slice(&[0x11u8; 8]); // rand
        params.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // value (truncated on purpose: len check is >= 12)
        let e = parse_event(&pkt(0x000A, 0, &params)).expect("parses");
        let rendered = format!("{e:?}");
        assert!(!rendered.to_lowercase().contains("deadbeef"));
        match e {
            MgmtEvent::NewLongTermKey {
                store_hint,
                key_type,
                central,
                address,
                ..
            } => {
                assert!(store_hint && central);
                assert_eq!(key_type, 0x03);
                assert_eq!(address, ADDR_STR);
                // Structural: the enum variant has NO key fields —
                // compiling this match without them is the proof.
            }
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn parses_new_irk_dropping_the_key() {
        // store_hint(1) addr(6) type(1) key(16)
        let mut params = vec![1u8];
        params.extend_from_slice(&ADDR);
        params.push(1); // LE Public
        params.extend_from_slice(&[0x42u8; 16]);
        let e = parse_event(&pkt(0x0018, 0, &params)).expect("parses");
        assert!(matches!(
            e,
            MgmtEvent::NewIdentityResolvingKey {
                store_hint: true,
                ..
            }
        ));
    }

    #[test]
    fn parses_new_connection_parameter_in_spec_units() {
        // store_hint(1) addr(6) type(1) min(2) max(2) lat(2) sup(2)
        let mut params = vec![1u8];
        params.extend_from_slice(&ADDR);
        params.push(2);
        params.extend_from_slice(&16u16.to_le_bytes()); // 20 ms
        params.extend_from_slice(&16u16.to_le_bytes());
        params.extend_from_slice(&10u16.to_le_bytes());
        params.extend_from_slice(&100u16.to_le_bytes());
        let e = parse_event(&pkt(0x001C, 2, &params)).expect("parses");
        match e {
            MgmtEvent::NewConnectionParameter {
                min_interval_units,
                max_interval_units,
                latency,
                supervision_timeout_units,
                controller,
                ..
            } => {
                assert_eq!((min_interval_units, max_interval_units), (16, 16));
                assert_eq!(latency, 10);
                assert_eq!(supervision_timeout_units, 100);
                assert_eq!(controller, 2);
            }
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn parses_index_events_and_device_found_with_eir() {
        assert_eq!(
            parse_event(&pkt(0x0004, 0, &[])),
            Some(MgmtEvent::IndexAdded { controller: 0 })
        );
        assert_eq!(
            parse_event(&pkt(0x0005, 5, &[])),
            Some(MgmtEvent::IndexRemoved { controller: 5 })
        );
        let eir = [0x02, 0x01, 0x06, 0x05, 0x16, 0xF0, 0xFD, 0x01, 0x03, 0x2D];
        let mut params = ADDR.to_vec();
        params.push(2); // LE Random
        params.push(-60i8 as u8); // RSSI
        params.extend_from_slice(&0u32.to_le_bytes()); // flags
        params.extend_from_slice(&(eir.len() as u16).to_le_bytes());
        params.extend_from_slice(&eir);
        let e = parse_event(&pkt(0x0012, 0, &params)).expect("parses");
        match e {
            MgmtEvent::DeviceFound { rssi, eir: got, .. } => {
                assert_eq!(rssi, -60);
                assert_eq!(got, eir.to_vec());
            }
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn unknown_events_are_recorded_not_errors() {
        let e = parse_event(&pkt(0x0034, 7, &[1, 2, 3])).expect("parses");
        assert_eq!(
            e,
            MgmtEvent::Other {
                code: 0x0034,
                controller: 7,
                len: 3
            }
        );
    }

    #[test]
    fn malformed_and_truncated_packets_are_rejected() {
        // Too short for the header.
        assert!(parse_event(&[]).is_none());
        assert!(parse_event(&[1, 2, 3]).is_none());
        // Header says 8 params, only 3 present (truncated).
        assert!(parse_event(&[0x0C, 0x00, 0, 0, 0x08, 0x00, 1, 2, 3]).is_none());
        // A known event with too-short params.
        assert!(parse_event(&pkt(0x000C, 0, &[1, 2])).is_none());
        assert!(parse_event(&pkt(0x0011, 0, ADDR.as_slice())).is_none());
        // Declared EIR length longer than the buffer.
        let mut params = ADDR.to_vec();
        params.push(2);
        params.push(-60i8 as u8);
        params.extend_from_slice(&0u32.to_le_bytes());
        params.extend_from_slice(&999u16.to_le_bytes());
        assert!(parse_event(&pkt(0x0012, 0, &params)).is_none());
    }

    #[test]
    fn the_address_renders_kernel_byte_order() {
        assert_eq!(MgmtAddressType::render_address(&ADDR), "4A:BB:CC:DD:EE:01");
        // The address-type mapping keeps unknown values raw.
        assert_eq!(MgmtAddressType::from_raw(7), MgmtAddressType::Other(7));
        assert_eq!(MgmtAddressType::from_raw(1), MgmtAddressType::LePublic);
    }

    /// The observer handles a missing Bluetooth stack gracefully:
    /// on this sandbox (no CAP_NET_ADMIN, possibly no AF_BLUETOOTH)
    /// start() must return an Err, never panic. This is the
    /// "socket failure" lifecycle test, run where no hardware exists.
    #[test]
    fn start_fails_cleanly_without_cap_net_admin_or_bluetooth() {
        match MgmtObserver::start() {
            Ok(obs) => {
                // We somehow COULD open it (a privileged CI): stop
                // must be idempotent and clean.
                obs.stop();
                obs.stop();
                assert!(!obs.is_running());
            }
            Err(reason) => {
                // The expected sandbox outcome: EPERM or EAFNOSUPPORT,
                // rendered with a reason, not a panic.
                assert!(!reason.is_empty());
                assert!(
                    reason.contains("mgmt socket")
                        || reason.contains("mgmt bind")
                        || reason.contains("mgmt probe"),
                    "unexpected reason: {reason}"
                );
            }
        }
    }
}
