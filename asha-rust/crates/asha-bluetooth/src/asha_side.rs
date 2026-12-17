// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA side over BlueZ D-Bus + the L2CAP CoC socket
//! (`Side.cxx`'s GATT half composed with the sink's transport
//! Interfaces): implements [`asha_sink::linux::GattCommands`] (the ACP
//! Control writes) and [`asha_sink::side::SideTransport`] (the full
//! Side: GATT commands + the audio socket + the state machine driven
//! By the device's completion entry points).
//!
//! Construction mirrors `Side::CreateIfValid` + `Side::Reconnect`:
//! The monitor reports a ready device (all five ASHA characteristics,
//! Connected, services resolved); the side then reads the 17-byte
//! ReadOnlyProperties and the LE PSM, opens the L2CAP CoC socket with
//! The flow-control mode, and enables AudioStatus notifications.

use asha_core::poison::PoisonPolicy;
use std::sync::{Arc, Mutex};

use asha_sink::audio::{AudioPacket, WriteStatus};
use asha_sink::linux::{ConnectOutcome, GattCommands, L2capSocket};
use std::sync::atomic::{AtomicU64, Ordering};

use asha_sink::side::{AshaProps, SideState, SideTransport};

mod transport;

/// The monotonically increasing CoC-socket generation (R12): every
/// `BluezSide` built (first connect or any reconnect) takes the next
/// number, so a stale socket's readiness can never match a newer
/// one's.
static NEXT_SOCKET_GENERATION: AtomicU64 = AtomicU64::new(1);

use crate::gatt::{GattClient, OpType};
use crate::raw_hci::{log_phy, read_system_config, RawHci};
use crate::resolver::Resolver;

/// Errors while bringing a side up.
#[derive(Debug)]
pub enum SideSetupError {
    NotAvailable(String),
    BadProperties(String),
    BadPsm(String),
    Socket(String),
    /// The characteristic read failed with an unsupported-suffix
    /// Error (`DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES`): terminal —
    /// The device does not expose the characteristic, so repeating
    /// The read can never succeed (.1).
    UnsupportedRead(String),
}

/// The GATT half of a side: ACP writes through the canonical
/// [`GattClient`] (write-with-response for AudioControlPoint, the
/// Command flavor where the C++ used `WriteCmd`).
pub struct BluezGatt {
    gatt: Arc<GattClient>,
    mac: String,
    volume_written: Option<i8>,
}

impl BluezGatt {
    pub fn new(gatt: Arc<GattClient>, mac: &str) -> Self {
        Self {
            gatt,
            mac: mac.to_owned(),
            volume_written: None,
        }
    }

    pub fn last_volume_written(&self) -> Option<i8> {
        self.volume_written
    }
}

impl GattCommands for BluezGatt {
    fn audio_control_write(&mut self, payload: &[u8]) -> bool {
        matches!(
            self.gatt.write_characteristic(
                &self.mac,
                asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT,
                payload,
                OpType::Write,
                None,
            ),
            crate::gatt::WriteResult::Confirmed
        )
    }

    fn audio_control_command(&mut self, payload: &[u8]) -> bool {
        matches!(
            self.gatt.write_characteristic(
                &self.mac,
                asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT,
                payload,
                OpType::Command,
                None,
            ),
            crate::gatt::WriteResult::Confirmed
        )
    }

    fn volume_write(&mut self, volume: i8) {
        // The ASHA volume characteristic takes the absolute value byte
        // (-128..0 mapped to the signed byte the device expects).
        self.volume_written = Some(volume);
        self.gatt.write_characteristic(
            &self.mac,
            asha_sink::side::uuids::ASHA_VOLUME,
            &[volume as u8],
            OpType::Write,
            None,
        );
    }
}

/// The full side: props + GATT commands + the L2CAP CoC audio socket
/// (the `Side` class's GATT+socket half; the state machine transitions
/// Are driven by `asha_sink::device::Device` through the transport
/// Trait).
pub struct BluezSide {
    props: AshaProps,
    /// The generation this side's CoC socket was established in
    /// (R12): every reconnect builds a new side + socket, so this IS
    /// the socket's identity for staleness checks.
    socket_generation: u64,
    mac: String,
    state: SideState,
    volume: i8,
    psm: u16,
    socket: Option<L2capSocket>,
    ready_to_receive_audio: bool,
    gatt: Arc<GattClient>,
    resolver: Arc<Resolver>,
    commands: Arc<Mutex<BluezGatt>>,
    /// The connection interval told to the aid at the original
    /// Connect (the arming sequence's ACP notice); a CoC
    /// Reconnect re-sends the same notice on the fresh socket.
    interval: u16,
    /// The (address, type) of the candidate that won the original
    /// L2CAP connect; a reconnect tries it first (the live
    /// ACL is keyed by it — a mid-session hit answers in
    /// Milliseconds) before the full candidate list.
    coc_addr: Option<(String, u16)>,
    /// The connect's link parameters (the reconnect's pending bound
    /// and interval notice reuse them).
    link: LinkParams,
}

/// The upstream README's fix for the connection interval (also the
/// Connect_test guidance), printed by the arming-sequence warnings.
const MAIN_CONF: &str = "/etc/bluetooth/main.conf [LE]: \
 MinConnectionInterval=16, MaxConnectionInterval=16, ConnectionLatency=10, \
 ConnectionSupervisionTimeout=100 — then 'sudo systemctl restart bluetooth'";

/// The link parameters the C++ `Side::ConnectSucceeded` arms the
/// Connection with (the Config.cxx statics + Side.hh's fixed
/// `m_latency = 10`). The Rust port carried these in `SinkConfig` but
/// Never used them at connect time.
#[derive(Clone, Copy, Debug)]
pub struct LinkParams {
    /// Connection interval in 1.25 ms units (16 = 20 ms).
    pub interval: u16,
    /// Connection latency in connection events (the C++ fixed 10).
    pub latency: u16,
    /// Supervision timeout in 10 ms units (100 = 1 s).
    pub timeout: u16,
    /// Connection-event length in 0.625 ms units.
    pub celength: u16,
    pub phy1m: bool,
    pub phy2m: bool,
    /// The configured upper bound (ms) for a GENUINELY pending L2CAP
    /// candidate (`ASHA.L2CAP_PENDING_BOUND_MS`, 0 = the built-in
    /// state-aware defaults). See [`BluezSide::connect`]'s walk.
    pub l2cap_pending_bound_ms: u32,
    /// r17: how long an object-path RPA stays a PREFERRED connect
    /// candidate (`BT.RPA_FRESHNESS_S`, the r16 constant 300 as the
    /// registered default; `0` = never stale — the RPA always leads
    /// while the device is disconnected).
    pub rpa_freshness_s: u64,
}

impl Default for LinkParams {
    fn default() -> Self {
        Self {
            interval: 16,
            latency: 10,
            timeout: 100,
            celength: 12,
            phy1m: false,
            phy2m: false,
            l2cap_pending_bound_ms: 0,
            rpa_freshness_s: RPA_FRESHNESS_SECS,
        }
    }
}

/// How long a resolved object-path RPA stays a PREFERRED candidate
/// (R3, BlueCaster's `RPA_FRESH_MS` = 5 min): an RPA the aid stopped
/// advertising answers to nothing, so a stale one must not outrank
/// the identity fallbacks. The window is generous because the
/// object-path RPA is refreshed by every BlueZ observation — an
/// actively rotating aid keeps it fresh on its own.
pub const RPA_FRESHNESS_SECS: u64 = 300;

/// The R3 candidate ordering: which (address, type) pairs to try, in
/// what order, for a side whose identity MAC is `mac`.
///
/// Inputs:
/// * `mac` — the identity MAC the side is known by (BlueZ Device1
///   Address: the identity for bonded aids);
/// * `path_rpa` — the RPA parsed from the CURRENT BlueZ object path,
///   when the object's path encodes one (`Some(rpa)`, different from
///   the identity);
/// * `rpa_age` — how long ago that path was OBSERVED (the resolver
///   cache hit / the last re-enumeration). `None` = unknown age
///   (treated as NOT fresh — the conservative reading; the empirical
///   behavior that validated the identity-first order stays).
/// * `device_connected` — BlueZ Device1.Connected for the device.
///   THIS is the state that decides the RPA's rank (see
///   [`order_candidates`]'s connected-device rule below).
///
/// Order, by connection state:
///
/// * **Device CONNECTED over BLE** (the fast path — the manager's
///   `Connect` succeeded and GATT already resolved, so the kernel's
///   live ACL hcon exists and is keyed by exactly one (address,
///   type) pair): the object-path RPA is NOT trusted as the first
///   candidate. The kernel's `le_conn_complete_evt` re-keys the hcon
///   to the IRK identity (`conn->dst = irk->bdaddr; conn->dst_type =
///   irk->addr_type`, hci_event.c — verified against v6.x master),
///   so after a CONNECTED link the identity pair is the live-key
///   candidate while the object-path RPA is, at best, the address an
///   ADVERTISEMENT used — and `hci_conn_hash_lookup_le` is an EXACT
///   (address, type) match with no IRK re-resolution, so a
///   wrong-keyed L2CAP connect misses the live hcon and parks the
///   socket behind `hci_connect_le_scan`'s background scan (a
///   connected aid does not advertise → the scan never completes →
///   the old code burned the full 2500 ms before the identity
///   candidate that answers in milliseconds — the 22:42 run's
///   candidate 1/3 miss). The identity-random pair goes first, the
///   identity-public second, and the object-path RPA — even a FRESH
///   one — moves BEHIND them: on a connected link it is the stale
///   advertisement address, not the link key. (The link CAN still be
///   keyed by the RPA — BlueZ reports the same Device1 object for
///   both addressings — so the RPA candidate stays in the list as a
///   fallback, never dropped; the empirically observed RPA-wins case
///   keeps a bounded-cost retry behind the identities.)
///
/// * **Device NOT connected**: a FRESH object-path RPA (observed
///   within [`RPA_FRESHNESS_SECS`]) goes FIRST — the pre-R13
///   empirically validated behavior (the aid is rotating and the RPA
///   is what it answers to on air while advertising), then the
///   identity pairs, then a stale RPA last.
///
/// The identity fallbacks are ALWAYS present, so a vanished RPA can
/// never leave the side with no candidates. No address is assumed
/// UNIVERSALLY correct: both spellings stay in every list; only
/// their ORDER changes with the connection state.
pub fn order_candidates(
    mac: &str,
    path_rpa: Option<(&str, Option<std::time::Duration>)>,
    device_connected: bool,
    rpa_freshness_s: u64,
) -> Vec<(String, u16)> {
    let identity_random = (mac.to_owned(), asha_sink::linux::BDADDR_LE_RANDOM);
    let identity_public = (mac.to_owned(), asha_sink::linux::BDADDR_LE_PUBLIC);
    let mut out = Vec::with_capacity(4);
    let mut stale_rpa: Option<(String, u16)> = None;
    if let Some((rpa, age)) = path_rpa {
        if !rpa.eq_ignore_ascii_case(mac) {
            let entry = (rpa.to_owned(), asha_sink::linux::BDADDR_LE_RANDOM);
            if device_connected {
                // Connected: the hcon is identity-keyed (the kernel's
                // le_conn_complete re-key); the RPA is the
                // advertisement spelling. Keep it — never dropped —
                // but behind both identity pairs.
                stale_rpa = Some(entry);
            } else if rpa_freshness_s == 0 {
                // r17 (`BT.RPA_FRESHNESS_S`, 0 sentinel): an RPA
                // NEVER ages out of the preferred slot.
                out.push(entry);
            } else if age.is_some_and(|a| a.as_secs() <= rpa_freshness_s) {
                out.push(entry);
            } else {
                stale_rpa = Some(entry);
            }
        }
    }
    out.push(identity_random);
    out.push(identity_public);
    if let Some(entry) = stale_rpa {
        out.push(entry);
    }
    out
}

/// The BlueZ-side facts the candidate walk needs: the device's
/// `Device1.Connected` state and its `AddressType` spelling, read
/// from ONE `GetManagedObjects` pass (the resolver's cached objects
/// when fresh, a live enumeration otherwise).
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceLinkState {
    /// Device1.Connected: the kernel ACL hcon exists and is keyed by
    /// exactly one (address, type) pair.
    pub connected: bool,
    /// Device1.AddressType ("random"/"public"): the spelling BlueZ
    /// itself resolves the device's identity to. Used ONLY as a
    /// tie-breaker hint (the kernel's re-key empirically disagrees
    /// with it for some bonds); both spellings stay in every list.
    pub address_type: Option<String>,
}

/// Read the device's BlueZ link state for the candidate walk. An
/// unreadable state is `None` — the walk then treats the device as
/// NOT connected (the conservative ordering: identity first either
/// way), never an error.
fn device_link_state(
    resolver: &Resolver,
    mac: &str,
    path: Option<&str>,
) -> Option<DeviceLinkState> {
    let path = path
        .map(str::to_owned)
        .or_else(|| resolver.resolve_device_path(mac))?;
    let objects = resolver.managed_objects().ok()?;
    let dev = objects
        .0
        .get(&path)?
        .interfaces
        .get(crate::bluez::IFACE_DEVICE)?;
    let connected = dev
        .get("Connected")
        .and_then(crate::bluez::PropValue::as_bool)
        .unwrap_or(false);
    let address_type = dev
        .get("AddressType")
        .and_then(crate::bluez::PropValue::as_str)
        .map(str::to_owned);
    Some(DeviceLinkState {
        connected,
        address_type,
    })
}

impl BluezSide {
    /// The ASHA GATT property reads (Task 8: extracted from
    /// `connect`, behavior-identical — the C++ `ReadReadOnlyProps` +
    /// `ReadPsm` sequence): ReadOnlyProperties (the packed 17-byte
    /// value) and LE PSM Out, in the same order with the same
    /// error classification.
    fn read_asha_gatt(gatt: &GattClient, mac: &str) -> Result<(AshaProps, u16), SideSetupError> {
        // ReadOnlyProperties: the packed 17-byte GATT value.
        tracing::info!("side {mac}: reading ReadOnlyProperties");
        let raw = gatt
            .read_characteristic(mac, asha_sink::side::uuids::ASHA_READ_ONLY_PROPERTIES, None)
            .map_err(|e| {
                // Timeout-suffix failures stay retryable
                // (NotAvailable); unsupported-suffix failures are
                // Terminal — the Python read retry's distinction.
                match gatt.classify_read_failure(&e) {
                    crate::gatt::ReadFailureClass::Unsupported => {
                        SideSetupError::UnsupportedRead(e.to_string())
                    }
                    _ => SideSetupError::NotAvailable(e.to_string()),
                }
            })?;
        tracing::info!("side {mac}: ReadOnlyProperties read ({} bytes)", raw.len());
        let props = AshaProps::from_wire(&raw).ok_or_else(|| {
            SideSetupError::BadProperties(format!(
                "ReadOnlyProperties is {} bytes, expected 17",
                raw.len()
            ))
        })?;
        if props.version != 1 {
            return Err(SideSetupError::BadProperties(format!(
                "ASHA version {} is not 1",
                props.version
            )));
        }

        // LE PSM Out: a little-endian u16.
        let psm_raw = gatt
            .read_characteristic(mac, asha_sink::side::uuids::ASHA_LE_PSM_OUT, None)
            .map_err(|e| match gatt.classify_read_failure(&e) {
                crate::gatt::ReadFailureClass::Unsupported => {
                    SideSetupError::UnsupportedRead(e.to_string())
                }
                _ => SideSetupError::BadPsm(e.to_string()),
            })?;
        if psm_raw.len() < 2 {
            return Err(SideSetupError::BadPsm(format!(
                "LE PSM Out is {} bytes, expected 2",
                psm_raw.len()
            )));
        }
        let psm = u16::from_le_bytes([psm_raw[0], psm_raw[1]]);
        if psm == 0 {
            return Err(SideSetupError::BadPsm("LE PSM Out is 0".into()));
        }
        tracing::info!("side {mac}: LE PSM Out = {psm}");
        Ok((props, psm))
    }

    /// `CreateIfValid` + `Reconnect`: read ReadOnlyProperties and the
    /// LE PSM over GATT, then open the CoC socket (flow-control mode).
    pub fn connect(
        gatt: Arc<GattClient>,
        resolver: Arc<Resolver>,
        mac: &str,
        commands: Arc<Mutex<BluezGatt>>,
        link: LinkParams,
    ) -> Result<Self, SideSetupError> {
        // The caller (the sink app) ensures the bluez link is up
        // BEFORE this call (ensure_connected — Connect only, never a
        // Disconnect); by the time the reads run, the service tree is
        // Resolved.

        // ReadOnlyProperties + LE PSM Out (Task 8: the GATT read
        // sequence moved to read_asha_gatt; same reads, same errors).
        let (props, psm) = Self::read_asha_gatt(&gatt, mac)?;

        // The kernel's LE connection lookup (`hci_conn_hash_lookup_le`)
        // Is an EXACT (address, type) match with no IRK resolution —
        // Identical in v5.10 and v6.12. This aid connects via rotating
        // RPAs: the bluez object PATH encodes the current one
        // (…/dev_4A_BB_CC_DD_EE_01) while Device1.Address keeps the
        // Identity (AA:BB:CC:DD:EE:11). Connecting to the identity
        // Misses the live link, and `hci_connect_le_scan` then parks
        // The socket behind a background scan that never finds the
        // Peer — the silent 10s timeout of the 21:38 run. The C++
        // Hardcodes the identity too; it would hang identically.
        // Candidate connect addresses (R3): ordered by freshness. The
        // kernel's LE connection lookup (`hci_conn_hash_lookup_le`)
        // is an EXACT (address, type) match with no IRK resolution —
        // identical in v5.10 and v6.12. This aid connects via rotating
        // RPAs: the bluez object PATH encodes the current one
        // (…/dev_4A_BB_CC_DD_EE_01) while Device1.Address keeps the
        // Identity (AA:BB:CC:DD:EE:11). Connecting to the identity
        // misses the live link, and `hci_connect_le_scan` then parks
        // the socket behind a background scan that never finds the
        // peer — the silent 10s timeout of the 21:38 run. The
        // identity with RANDOM type is the empirically winning pair
        // (`le_conn_complete_evt` re-keys the hcon to the IRK
        // identity with `irk->addr_type` — empirically RANDOM for
        // this aid even when bluez reports the identity as public);
        // the object-path RPA covers a link the cycle failed to
        // refresh. R3's rule: a FRESH object-path RPA (observed
        // within RPA_FRESHNESS_SECS) goes FIRST — it is the address
        // the aid answers to right now — while a stale one keeps its
        // old last place. A hit returns in milliseconds — only a miss
        // pays the wait, so the misses stay bounded short (2.5 s: the
        // aid is not advertising while connected, a miss can only be a
        // background scan that cannot complete).
        let path = resolver.resolve_device_path(mac);
        let rpa_holder = path.as_deref().and_then(rpa_from_device_path);
        let rpa_age = rpa_holder.as_ref().map(|_| resolver.device_path_age(mac));
        if let Some(rpa) = rpa_holder.as_ref() {
            if !rpa.eq_ignore_ascii_case(mac) {
                tracing::debug!(
                    "side {mac}: object-path RPA {rpa} (observed {:?} s ago)",
                    rpa_age.and_then(|a| a.map(|d| d.as_secs()))
                );
            }
        }
        // The connection-state-aware ordering (the 22:42 failure): on
        // an ALREADY-CONNECTED device the object-path RPA is the
        // advertisement spelling, NOT the live link's key — the
        // kernel re-keys the hcon to the IRK identity in
        // le_conn_complete_evt, so the identity pairs must outrank
        // the RPA. `connected` also paces the walk below (a connected
        // device's wrong-keyed candidate can never complete; a
        // disconnected one is genuinely dialing).
        let link_state = device_link_state(&resolver, mac, path.as_deref());
        let mut device_connected = link_state.as_ref().is_some_and(|s| s.connected);
        if let Some(state) = &link_state {
            tracing::debug!(
                "side {mac}: Device1 Connected={} AddressType={:?} — {} fast-path \
                 ordering (identity pairs first, the object-path RPA behind them)",
                state.connected,
                state.address_type,
                if state.connected {
                    "connected"
                } else {
                    "disconnected"
                }
            );
        }
        let rpa_freshness_s = link.rpa_freshness_s;
        let candidates: Vec<(String, u16)> = match rpa_holder.as_ref() {
            Some(rpa) => order_candidates(
                mac,
                Some((rpa.as_str(), rpa_age.flatten())),
                device_connected,
                rpa_freshness_s,
            ),
            None => order_candidates(mac, None, device_connected, rpa_freshness_s),
        };

        let mut count = candidates.len();
        let mut connected = None;
        let mut winner: Option<(String, u16)> = None;
        // Function-scope: the reconnect work left this binding
        // Inside the candidate-success arm below, where the struct
        // Construction at the end of `connect` could not see it — the
        // `side`-featured build (the sink binary, via asha-sink-app)
        // Failed with E0425. It carries the configured interval into
        // The arming, and the system-config fallback inside the winning
        // Arm refines it before the side stores it.
        let mut interval = link.interval;
        // R3: the candidate sweep runs at most twice. The SECOND pass
        // exists because a full miss of every candidate means the
        // addresses BlueZ knew are stale — most importantly the
        // object-path RPA, which the aid may have rotated past while
        // the resolver cache sat on it. Pass two drops the cached
        // path (a fresh GetManagedObjects re-observes whatever BlueZ
        // knows NOW, possibly a new RPA) and re-runs the sweep with
        // the re-ordered candidates. Bounded: exactly one re-sweep,
        // never more (aid off / out of range must end in the error
        // below, not a loop).
        let mut candidates = candidates;
        // The per-candidate upper bound for a GENUINELY pending
        // connect (the old unconditional 2500 ms penalty is gone: a
        // pending candidate is re-polled in small slices and an
        // immediate rejection moves on at once). On a connected
        // device a wrong-keyed candidate can never complete (the
        // background scan finds nothing — the aid is not
        // advertising), so the bound is SHORT; a disconnected device
        // is genuinely dialing and keeps the full window.
        let pending_bound_ms: i64 = match link.l2cap_pending_bound_ms {
            // The configured bound overrides BOTH defaults when set
            // (a genuinely pending connect is then waited exactly
            // this long, connected or not).
            n if n > 0 => i64::from(n),
            // 0 (unset): the state-aware defaults — SHORT on a
            // connected device (a wrong-keyed candidate can never
            // complete; the aid is not advertising), the full window
            // while dialing.
            _ if device_connected => 750,
            _ => 2_500,
        };
        for sweep in 0..2u32 {
            if sweep == 1 {
                tracing::info!(
                    "side {mac}: every candidate missed; dropping the cached device \
                 path and re-evaluating the addresses (R3 re-sweep)"
                );
                // Drop the path cache so the re-ordering below sees a
                // FRESH observation instead of the stale one. The
                // resolver re-resolves on the next call.
                resolver.forget_device_path(mac);
                let path = resolver.resolve_device_path(mac);
                let rpa = path.as_deref().and_then(rpa_from_device_path);
                let age = rpa.as_ref().map(|_| resolver.device_path_age(mac));
                if let Some(rpa) = rpa.as_ref() {
                    if !rpa.eq_ignore_ascii_case(mac) {
                        tracing::info!(
                            "side {mac}: re-sweep object-path RPA {rpa} (observed \
                         {:?} s ago)",
                            age.and_then(|a| a.map(|d| d.as_secs()))
                        );
                    }
                }
                // The re-sweep re-reads the link state too: a BlueZ
                // re-enumeration is the one moment the connected
                // flag may have flipped (the aid dropped the link
                // between the sweeps).
                let link_state = device_link_state(&resolver, mac, path.as_deref());
                device_connected = link_state.as_ref().is_some_and(|s| s.connected);
                candidates = match rpa.as_ref() {
                    Some(rpa) => order_candidates(
                        mac,
                        Some((rpa.as_str(), age.flatten())),
                        device_connected,
                        rpa_freshness_s,
                    ),
                    None => order_candidates(mac, None, device_connected, rpa_freshness_s),
                };
                count = candidates.len();
            }
            for (i, (addr, addr_type)) in candidates.into_iter().enumerate() {
                let _ = count;
                let kind = if addr_type == asha_sink::linux::BDADDR_LE_RANDOM {
                    "random"
                } else {
                    "public"
                };
                tracing::info!(
                    "side {mac}: L2CAP candidate {}/{}: {addr} ({kind})",
                    i + 1,
                    count
                );
                let mut sock = match L2capSocket::connect(&addr, psm, addr_type) {
                    Ok(s) => s,
                    Err(e) => {
                        // An immediate synchronous rejection (EINVAL
                        // & friends): the NEXT candidate starts at
                        // once — no timeout penalty.
                        tracing::error!("side {mac}: candidate {addr}: {e}");
                        continue;
                    }
                };
                // The state-aware completion wait. The FIRST poll is
                // free (timeout 0): an already-completed connect (an
                // exact (address, type) hit on the live hcon answers
                // in milliseconds) or an immediately-rejected one
                // (the async SO_ERROR) never waits at all. Only a
                // genuinely PENDING socket is re-polled, in slices,
                // up to the pending bound.
                let mut outcome = sock.poll_connect_state();
                if matches!(outcome, Ok(ConnectOutcome::Pending)) {
                    let deadline = std::time::Instant::now()
                        + std::time::Duration::from_millis(pending_bound_ms.unsigned_abs());
                    loop {
                        let now = std::time::Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let remain_ms = (deadline - now).as_millis().clamp(1, 250) as libc::c_int;
                        match sock.wait_connected(remain_ms) {
                            Ok(true) => {
                                outcome = Ok(ConnectOutcome::Connected);
                                break;
                            }
                            Ok(false) => {
                                // The slice expired still pending:
                                // re-check the REAL state before
                                // deciding (SO_ERROR may have landed
                                // between the poll return and now).
                                outcome = sock.poll_connect_state();
                                if !matches!(outcome, Ok(ConnectOutcome::Pending)) {
                                    break;
                                }
                            }
                            Err(e) => {
                                outcome = Err(e);
                                break;
                            }
                        }
                    }
                }
                match outcome {
                    Ok(ConnectOutcome::Connected) => {
                        tracing::info!("side {mac}: L2CAP CoC connected via {addr} (psm={psm})");
                        sock.log_negotiated();
                        // The reconnect tries this exact pair first.
                        winner = Some((addr.clone(), addr_type));
                        // C++ Side::ConnectSucceeded — the arming sequence
                        // The Rust port never had: the raw-HCI LE Set PHY
                        // And LE Connection Update commands (forcing the
                        // 20 ms interval ASHA streams need), then the ACP
                        // Write that tells the aid the parameters are
                        // Updated. The 13:13 reference run (the C++
                        // Binary) shows both HCI commands succeeding and
                        // The aid arming; every Rust run skipped all three
                        // And the aid never granted credits.
                        // The interval the ACP tells the aid: the
                        // Configured 16 (20 ms), or the system's real
                        // Single value when the update could not be forced
                        // (the C++ ConnectSucceeded fallback, now ported).
                        match RawHci::new(&addr, sock.fd()) {
                            Some(hci) => {
                                // Short-circuit: send_phy runs only when a
                                // PHY flag is set (the C++ guards the same
                                // Way).
                                if (link.phy1m || link.phy2m)
                                    && !hci.send_phy(link.phy1m, link.phy2m)
                                {
                                    tracing::warn!(
                                        "side {mac}: unable to negotiate the \
                                     requested PHY without CAP_NET_RAW"
                                    );
                                }
                                if !hci.send_connection_update(
                                    interval,
                                    interval,
                                    link.latency,
                                    link.timeout,
                                    link.celength,
                                    link.celength,
                                ) {
                                    // The C++ fallback: extract the
                                    // Configured value with an unprivileged
                                    // Request, and notify the aid of that
                                    // Instead.
                                    match read_system_config() {
                                        Some(cfg)
                                            if cfg.min_conn_interval == cfg.max_conn_interval
                                                && cfg.max_conn_interval <= 16 =>
                                        {
                                            interval = cfg.min_conn_interval;
                                            tracing::warn!(
                                                "side {mac}: HCI connection update \
                                             failed; notifying the aid of the \
                                             system interval {interval} instead"
                                            );
                                        }
                                        _ => {
                                            tracing::warn!(
                                                "side {mac}: HCI connection update \
                                             failed and the system connection \
                                             parameters will not work. Please set \
                                             these values in \
                                             /etc/bluetooth/main.conf, and restart \
                                             the bluetooth service: [LE] \
                                             MinConnectionInterval=16 \
                                             MaxConnectionInterval=16 \
                                             ConnectionLatency=10 \
                                             ConnectionSupervisionTimeout=100"
                                            );
                                        }
                                    }
                                }
                            }
                            None => {
                                // No CAP_NET_RAW: the sink cannot force the
                                // 20 ms interval itself. The upstream
                                // README's no-privilege answer is the
                                // Main.conf configuration — bluez then
                                // Negotiates 16 at every LE connect. The
                                // 13:50 run hit exactly this state
                                // (interval left at bluez's 30 ms default)
                                // And the aid granted its initial credits
                                // But never re-granted during streaming;
                                // The 13:13 C++ run, WITH the forced 20 ms
                                // Interval, streamed ~55 frames/s.
                                match read_system_config() {
                                    Some(cfg)
                                        if cfg.min_conn_interval == cfg.max_conn_interval
                                            && cfg.max_conn_interval <= 16 =>
                                    {
                                        interval = cfg.min_conn_interval;
                                        tracing::warn!(
                                            "side {mac}: RawHci unavailable (no \
                                         CAP_NET_RAW) — the PHY/connection-update \
                                         arming was skipped, but the system \
                                         interval is {interval} so bluez negotiates \
                                         it; grant CAP_NET_RAW (sudo setcap \
                                         'cap_net_raw+ep' <binary>) to also force \
                                         the 2M PHY"
                                        );
                                    }
                                    Some(cfg) => {
                                        tracing::warn!(
                                            "side {mac}: RawHci unavailable (no \
                                         CAP_NET_RAW) AND the kernel's LE \
                                         connection interval is \
                                         {}/{} (needs 16/16 = 20 ms; bluez \
                                         defaults to 30 ms) — the aid will not \
                                         stream in this state. Fix (no privileges \
                                         needed): {}",
                                            cfg.min_conn_interval,
                                            cfg.max_conn_interval,
                                            MAIN_CONF
                                        );
                                    }
                                    None => {
                                        tracing::warn!(
                                            "side {mac}: RawHci unavailable (no \
                                         CAP_NET_RAW) and the system connection \
                                         interval could not be read — the \
                                         PHY/connection-update arming was skipped. \
                                         Either grant CAP_NET_RAW (sudo setcap \
                                         'cap_net_raw+ep' <binary>) or configure \
                                         {}",
                                            MAIN_CONF
                                        );
                                    }
                                }
                            }
                        }
                        // The ACP write the C++ issues before
                        // ConnectionReady; the Rust port's
                        // Update_connection_parameters was dead code.
                        tracing::info!(
                            "side {mac}: Sending ACP status parameters updated {}",
                            interval
                        );
                        let _ = commands.lock_recover().audio_control_command(
                            &asha_sink::side::acp_parameters_updated_payload(interval as u8),
                        );
                        // The connect_test CheckPHY, as a log line: the
                        // Negotiated PHY (2M visible when --phy2m +
                        // CAP_NET_RAW both apply). Since it also
                        // VERIFIES the request: when a PHY flag was given,
                        // BT_PHY is polled for the harness's 1.2 s window
                        // And a requested PHY that never landed warns —
                        // The audit's.3 recommendation (the original
                        // C++ sink never checked; its TODOs at
                        // RawHci.cxx:291-293).
                        log_phy(&addr, sock.fd(), link.phy1m, link.phy2m);
                        // No credit probe here — deliberately. The
                        // 13:50 run proved the aid grants its
                        // Initial LE credit pool right after this ACP
                        // Write (6 frames + one landing 400 ms later),
                        // And the probe then CONSUMED that entire pool
                        // Before Start. The aid's re-grant engine only
                        // Runs once real streaming flows (its decoder
                        // Consuming frames); pre-Start frames are never
                        // 'consumed', so a probed link starves forever.
                        // The C++ sends no probe — its startup flush
                        // Pushes the first REAL frames into the intact
                        // Initial pool and the flow sustains itself.
                        connected = Some(sock);
                        break;
                    }
                    Ok(ConnectOutcome::Pending) => {
                        tracing::error!(
                            "side {mac}: candidate {addr}: no completion within \
                             {pending_bound_ms} ms"
                        );
                    }
                    Ok(ConnectOutcome::Failed(e)) => {
                        tracing::error!("side {mac}: candidate {addr}: {e}");
                    }
                    Err(e) => {
                        tracing::error!("side {mac}: candidate {addr}: {e}");
                    }
                }
                // Every failed candidate's socket is closed BEFORE
                // the next attempt: its fd is gone, so no stale
                // asynchronous completion can ever surface on a
                // newer candidate's socket (each candidate is a
                // fresh fd; `close()` is idempotent even on the
                // connected arm's early break path).
                sock.close();
            }
            // The sweep connected: stop. A full miss falls through to
            // the re-sweep (or, after the second, to the error).
            if connected.is_some() {
                break;
            }
            // `candidates` was consumed by the inner loop; pass two
            // rebuilds it above. Keep the compiler satisfied for the
            // (unreachable) path where the loop re-enters.
            candidates = Vec::new();
        }
        let socket = connected
            .ok_or_else(|| SideSetupError::Socket("no L2CAP candidate connected".into()))?;

        Ok(Self {
            socket_generation: NEXT_SOCKET_GENERATION.fetch_add(1, Ordering::Relaxed),
            props,
            mac: mac.to_owned(),
            state: SideState::Stopped,
            volume: 0,
            psm,
            socket: Some(socket),
            ready_to_receive_audio: false,
            gatt,
            resolver,
            commands,
            interval,
            coc_addr: winner,
            link,
        })
    }

    pub fn mac(&self) -> &str {
        &self.mac
    }

    pub fn psm(&self) -> u16 {
        self.psm
    }

    pub fn gatt(&self) -> &Arc<Mutex<BluezGatt>> {
        &self.commands
    }

    /// `EnableStatusNotifications`: subscribe to the AudioStatus
    /// Characteristic; every notification is delivered to `callback`
    /// (the wiring forwards it to
    /// `asha_sink::device::Device::on_side_start_status`).
    pub fn enable_status_notifications(
        &self,
        callback: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    ) -> zbus::Result<crate::gatt::NotifySubscription> {
        self.gatt.start_notify(
            &self.mac,
            asha_sink::side::uuids::ASHA_AUDIO_STATUS,
            callback,
        )
    }

    /// The stale-completion guard for a notification: the side's
    /// Device epoch. A notification captured on a previous epoch
    /// (disconnect/reconnect) never updates current state; the caller
    /// Checks `resolver.epoch` against the captured value.
    /// The device's ASHA properties (the sink's aggregator groups
    /// Sides by hi-sync-id).
    pub fn asha_props(&self) -> &asha_sink::side::AshaProps {
        &self.props
    }

    pub fn epoch(&self) -> u64 {
        self.resolver.epoch()
    }
}

/// The bluez device object path encodes the address the device was
/// Last seen or connected under (`…/dev_4A_BB_CC_DD_EE_01`). For an
/// RPA device this is the live link's actual address — unlike
/// Device1.Address, which reports the resolved identity.
fn rpa_from_device_path(path: &str) -> Option<String> {
    let tail = path.rsplit("/dev_").next()?;
    let mut parts = tail.split('_');
    let mut bytes = Vec::with_capacity(6);
    for _ in 0..6 {
        let b = parts.next()?;
        if b.len() != 2 || !b.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        bytes.push(b.to_ascii_uppercase());
    }
    if parts.next().is_some() {
        return None;
    }
    Some(bytes.join(":"))
}

#[cfg(test)]
mod tests;
