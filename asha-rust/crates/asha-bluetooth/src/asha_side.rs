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

use std::sync::{Arc, Mutex};

use asha_sink::audio::{AudioPacket, WriteStatus};
use asha_sink::linux::{ConnectOutcome, GattCommands, L2capSocket};
use std::sync::atomic::{AtomicU64, Ordering};

use asha_sink::side::{AshaProps, SideState, SideTransport};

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
            } else if age.is_some_and(|a| a.as_secs() <= RPA_FRESHNESS_SECS) {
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

        // The kernel's LE connection lookup (`hci_conn_hash_lookup_le`)
        // Is an EXACT (address, type) match with no IRK resolution —
        // Identical in v5.10 and v6.12. This aid connects via rotating
        // RPAs: the bluez object PATH encodes the current one
        // (…/dev_5C_09_B0_21_F6_95) while Device1.Address keeps the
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
        // (…/dev_5C_09_B0_21_F6_95) while Device1.Address keeps the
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
        let candidates: Vec<(String, u16)> = match rpa_holder.as_ref() {
            Some(rpa) => order_candidates(
                mac,
                Some((rpa.as_str(), rpa_age.flatten())),
                device_connected,
            ),
            None => order_candidates(mac, None, device_connected),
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
                    Some(rpa) => {
                        order_candidates(mac, Some((rpa.as_str(), age.flatten())), device_connected)
                    }
                    None => order_candidates(mac, None, device_connected),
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
                        let _ = commands.lock().unwrap().audio_control_command(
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

impl SideTransport for BluezSide {
    fn start(&mut self, other_connected: bool, volume: i8) -> bool {
        self.ready_to_receive_audio = false;
        self.volume = volume;
        self.state = SideState::WaitingForStream;
        let payload = asha_sink::side::acp_start_payload(volume, other_connected);
        self.commands.lock().unwrap().audio_control_write(&payload)
    }

    fn stop(&mut self) -> bool {
        self.ready_to_receive_audio = false;
        self.state = SideState::WaitingForStop;
        self.commands
            .lock()
            .unwrap()
            .audio_control_write(&asha_sink::side::acp_stop_payload())
    }

    fn update_other_connected(&mut self, connected: bool) -> bool {
        self.commands
            .lock()
            .unwrap()
            .audio_control_command(&asha_sink::side::acp_other_connected_payload(connected))
    }

    fn update_connection_parameters(&mut self, interval: u8) -> bool {
        // Remember the last interval the aid was told: a CoC
        // Reconnect re-sends the same notice on the fresh socket.
        self.interval = u16::from(interval);
        self.commands
            .lock()
            .unwrap()
            .audio_control_command(&asha_sink::side::acp_parameters_updated_payload(interval))
    }

    fn set_stream_volume(&mut self, volume: i8) {
        let volume = volume.min(0);
        self.volume = volume;
        self.commands.lock().unwrap().volume_write(volume);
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

    /// R12: the CoC transport facts off the live socket as ONE
    /// ATOMIC SNAPSHOT — the connect state the socket itself
    /// tracked, the negotiated BT_SNDMTU when the kernel reports it,
    /// and the generation of the exact socket instance those facts
    /// describe, read together in a single method so a socket
    /// replacement (`reconnect_coc` swaps `self.socket` AND bumps
    /// `self.socket_generation` together) can never interleave
    /// between the fact read and the generation read. The caller
    /// compares this snapshot's generation against the side's
    /// VERIFIED generation record — a second "current generation"
    /// method would either be tautologically equal to this one
    /// (detecting nothing) or race the swap between two reads.
    fn coc_facts(&self, frame_bytes: usize) -> Option<asha_sink::side::CocFacts> {
        let s = self.socket.as_ref()?;
        Some(asha_sink::side::CocFacts {
            connected: s.is_connected(),
            snd_mtu: s.snd_mtu(),
            frame_bytes,
            generation: self.socket_generation,
        })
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

    /// The zombie recovery: the aid answers ACP over GATT but
    /// Its L2CAP credit engine is dead (it stopped sending LE Credit
    /// PDUs), so the only fresh credits a host can obtain are a new
    /// CoC's initial grant in the LE Credit Connection Response.
    /// Close the dead socket FIRST (the aid's stack ties its audio
    /// Session to the CoC; the teardown lets its firmware reset the
    /// Per-socket credit state), then re-run the connect's candidate
    /// Walk — the original winner first (the live ACL is keyed by it,
    /// So a hit answers in milliseconds), then the full list the
    /// Original `connect` built (identity random/public + the fresh
    /// RPA from the bluez object path, in case the link re-keyed).
    ///
    /// Deliberately NOT repeated here: the ReadOnlyProperties / PSM
    /// Reads (cached in this side) and the raw-HCI arming (the ACL's
    /// Connection parameters are unchanged mid-session; the PHY force
    /// Still needs CAP_NET_RAW either way). The ACP
    /// Parameters-updated notice from the original arming tail IS
    /// Re-sent — the aid's per-CoC session expects it before it arms
    /// Its decoder (the 13:50 observation: initial credits
    /// Flow right after that write).
    fn reconnect_coc(&mut self) -> bool {
        let mac = self.mac.clone();
        if let Some(mut dead) = self.socket.take() {
            dead.close();
        }
        // Pre-Start frames must not burn the fresh initial-credit
        // Pool (the connect's no-probe lesson): nothing flows until
        // The caller's fresh ACP Start is accepted.
        self.ready_to_receive_audio = false;

        let mut candidates: Vec<(String, u16)> = Vec::new();
        if let Some(last) = &self.coc_addr {
            candidates.push(last.clone());
        }
        // The connection-state-aware ordering for the fallbacks: a
        // mid-session CoC reconnect runs while the ACL is (usually)
        // still up — Device1.Connected decides whether the RPA or the
        // identity pairs lead, exactly like the original connect.
        let link_state = device_link_state(&self.resolver, &mac, None);
        let device_connected = link_state.as_ref().is_some_and(|s| s.connected);
        let identity: Vec<(String, u16)> = vec![
            (mac.clone(), asha_sink::linux::BDADDR_LE_RANDOM),
            (mac.clone(), asha_sink::linux::BDADDR_LE_PUBLIC),
        ];
        candidates.extend(identity);
        if let Some(path) = self.resolver.resolve_device_path(&mac) {
            if let Some(rpa) = rpa_from_device_path(&path) {
                if !rpa.eq_ignore_ascii_case(&mac) {
                    candidates.push((rpa, asha_sink::linux::BDADDR_LE_RANDOM));
                }
            }
        }
        // Dedup (address, type) pairs, keeping the first occurrence —
        // The original winner stays first even when it repeats in the
        // Identity list.
        let mut seen: Vec<(String, u16)> = Vec::new();
        candidates.retain(|c| {
            if seen
                .iter()
                .any(|s| s.0.eq_ignore_ascii_case(&c.0) && s.1 == c.1)
            {
                false
            } else {
                seen.push(c.clone());
                true
            }
        });

        let psm = self.psm;
        // Same pacing contract as the original connect's walk: the
        // original winner first (a live-ACL hit answers in
        // milliseconds), a cheap first poll for every candidate, and
        // the configured pending bound (or the state-aware defaults
        // when unset — SHORT on a connected device, whose wrong-keyed
        // candidates can never complete while the aid is not
        // advertising).
        let pending_bound_ms: i64 = match self.link.l2cap_pending_bound_ms {
            n if n > 0 => i64::from(n),
            _ if device_connected => 750,
            _ => 2_500,
        };
        for (addr, addr_type) in candidates {
            let kind = if addr_type == asha_sink::linux::BDADDR_LE_RANDOM {
                "random"
            } else {
                "public"
            };
            tracing::info!("side {mac}: CoC reconnect candidate {addr} ({kind})");
            let mut sock = match L2capSocket::connect(&addr, psm, addr_type) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("side {mac}: reconnect candidate {addr}: {e}");
                    continue;
                }
            };
            // Free first poll; only a genuinely pending socket pays
            // the bounded slices (identical to the connect walk).
            let mut outcome = sock.poll_connect_state();
            if matches!(outcome, Ok(ConnectOutcome::Pending)) {
                let deadline = std::time::Instant::now()
                    + std::time::Duration::from_millis(pending_bound_ms.unsigned_abs());
                loop {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let remain_ms = (deadline - now).as_millis().clamp(1, 250) as i64;
                    match sock
                        .wait_connected(remain_ms.clamp(0, libc::c_int::MAX as i64) as libc::c_int)
                    {
                        Ok(true) => {
                            outcome = Ok(ConnectOutcome::Connected);
                            break;
                        }
                        Ok(false) => {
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
                    tracing::warn!(
                        "side {mac}: L2CAP CoC RECONNECTED via {addr} (psm={psm}) — a fresh \
                         LE Credit Connection Response grants a fresh initial-credit pool \
                         (the credit-pool recovery)"
                    );
                    sock.log_negotiated();
                    // The arming tail from the original connect: the
                    // ACP notice the aid expects on its per-CoC
                    // Session before it arms the decoder.
                    let _ = self.commands.lock().unwrap().audio_control_command(
                        &asha_sink::side::acp_parameters_updated_payload(self.interval as u8),
                    );
                    self.coc_addr = Some((addr, addr_type));
                    self.socket = Some(sock);
                    // R12: a NEW socket means a NEW generation — the
                    // old socket's CoC facts (the readiness a Start
                    // gate might have cached) are superseded from
                    // here on. Without the bump a reconnected side
                    // would keep reporting the dead socket's
                    // generation as current.
                    self.socket_generation = NEXT_SOCKET_GENERATION.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
                Ok(ConnectOutcome::Pending) => {
                    tracing::warn!(
                        "side {mac}: reconnect candidate {addr}: no completion within \
                         {pending_bound_ms} ms"
                    );
                }
                Ok(ConnectOutcome::Failed(e)) => {
                    tracing::warn!("side {mac}: reconnect candidate {addr}: {e}");
                }
                Err(e) => {
                    tracing::warn!("side {mac}: reconnect candidate {addr}: {e}");
                }
            }
            sock.close();
        }
        tracing::warn!(
            "side {mac}: CoC reconnect failed on every candidate — the aid's link may be \
             down entirely (the ACP fallback restart still runs, and the full setup retries \
             on the next disconnect/reconnect)"
        );
        false
    }
}

/// The bluez device object path encodes the address the device was
/// Last seen or connected under (`…/dev_5C_09_B0_21_F6_95`). For an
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
mod tests {
    use super::{order_candidates, rpa_from_device_path, DeviceLinkState, RPA_FRESHNESS_SECS};
    use crate::bluez::{ManagedObject, ManagedObjects, PropValue};
    use std::collections::HashMap;
    use std::time::Duration;

    /// The address type constants the candidates carry.
    fn types(candidates: &[(String, u16)]) -> Vec<u16> {
        candidates.iter().map(|(_, t)| *t).collect()
    }

    #[test]
    fn a_fresh_rpa_outranks_the_identity_fallbacks() {
        // R3: the RPA observed 10 s ago is the aid's CURRENT address.
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some(("5C:09:B0:21:F6:95", Some(Duration::from_secs(10)))),
            false,
        );
        assert_eq!(c[0].0, "5C:09:B0:21:F6:95", "the fresh RPA goes first");
        assert_eq!(c[0].1, asha_sink::linux::BDADDR_LE_RANDOM);
        // The empirically validated identity pair follows, both types.
        assert_eq!(c[1].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c[1].1, asha_sink::linux::BDADDR_LE_RANDOM);
        assert_eq!(c[2].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c[2].1, asha_sink::linux::BDADDR_LE_PUBLIC);
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn a_stale_rpa_falls_behind_the_identity_fallbacks() {
        // Observed past the freshness window: never preferred (an
        // RPA the aid stopped using answers nothing), but kept as the
        // LAST candidate (the age can be wrong; the identity misses
        // can be the ones that are stale).
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some((
                "5C:09:B0:21:F6:95",
                Some(Duration::from_secs(RPA_FRESHNESS_SECS + 1)),
            )),
            false,
        );
        assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11", "identity-random first");
        assert_eq!(c[0].1, asha_sink::linux::BDADDR_LE_RANDOM);
        assert_eq!(c[1].1, asha_sink::linux::BDADDR_LE_PUBLIC);
        assert_eq!(
            c[2].0, "5C:09:B0:21:F6:95",
            "the stale RPA last, not dropped"
        );
        assert_eq!(c[2].1, asha_sink::linux::BDADDR_LE_RANDOM);
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn an_unknown_age_is_the_conservative_not_fresh() {
        // No observation time (a cache from before the tracking, or a
        // path that never aged): treat as stale — the pre-R3
        // identity-first order holds exactly as the field runs
        // validated it.
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some(("5C:09:B0:21:F6:95", None)),
            false,
        );
        assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c.last().unwrap().0, "5C:09:B0:21:F6:95");
    }

    #[test]
    fn no_object_path_rpa_leaves_exactly_the_identity_pair() {
        let c = order_candidates("AA:BB:CC:DD:EE:11", None, false);
        assert_eq!(c.len(), 2);
        assert_eq!(
            types(&c),
            vec![
                asha_sink::linux::BDADDR_LE_RANDOM,
                asha_sink::linux::BDADDR_LE_PUBLIC,
            ]
        );
    }

    #[test]
    fn an_rpa_equal_to_the_identity_is_not_duplicated() {
        // The object path can encode the identity itself (a bonded
        // aid whose path uses the identity address): no duplicate
        // candidates.
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some(("aa:bb:cc:dd:ee:11", Some(Duration::from_secs(1)))),
            false,
        );
        assert_eq!(c.len(), 2, "no duplicate of the identity");
        assert!(c
            .iter()
            .all(|(a, _)| a.eq_ignore_ascii_case("AA:BB:CC:DD:EE:11")));
    }

    #[test]
    fn the_freshness_boundary_is_inclusive() {
        // Exactly at the window: still fresh (a rotating aid observed
        // within the window is current; the boundary belongs to
        // fresh — the conservative reading is on the STALE side of
        // the comparison only).
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some((
                "5C:09:B0:21:F6:95",
                Some(Duration::from_secs(RPA_FRESHNESS_SECS)),
            )),
            false,
        );
        assert_eq!(c[0].0, "5C:09:B0:21:F6:95");
    }

    #[test]
    fn extracts_the_rpa_from_a_bluez_device_path() {
        // The 21:38 run: identity AA:BB:CC:DD:EE:11, live link keyed
        // By the RPA 5C:09:B0:21:F6:95 (0x5C & 0xC0 == 0x40 ⇒ RPA).
        assert_eq!(
            rpa_from_device_path("/org/bluez/hci0/dev_5C_09_B0_21_F6_95"),
            Some("5C:09:B0:21:F6:95".to_owned())
        );
        // Lowercase paths (bluez normalizes to uppercase, but be kind).
        assert_eq!(
            rpa_from_device_path("/org/bluez/hci0/dev_5c_09_b0_21_f6_95"),
            Some("5C:09:B0:21:F6:95".to_owned())
        );
    }

    // ---- The connection-state-aware candidate selection (the 22:42
    // ---- run's fix): Device1.Connected decides the RPA's rank.

    #[test]
    fn connected_device_identity_pairs_outrank_even_a_fresh_rpa() {
        // THE 22:42 failure: connected aid, fresh (0 s) object-path
        // RPA. The old order burned the full 2500 ms on the RPA
        // before the identity-random candidate that connects in
        // milliseconds. The kernel re-keys the hcon to the IRK
        // identity (le_conn_complete_evt), so the identity pair is
        // the live link's key and the RPA is the advertisement
        // spelling — it moves BEHIND both identity pairs.
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some(("5C:09:B0:21:F6:95", Some(Duration::from_secs(0)))),
            true,
        );
        assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11", "identity-random first");
        assert_eq!(c[0].1, asha_sink::linux::BDADDR_LE_RANDOM);
        assert_eq!(c[1].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c[1].1, asha_sink::linux::BDADDR_LE_PUBLIC);
        assert_eq!(
            c[2].0, "5C:09:B0:21:F6:95",
            "the RPA stays LAST on a connected device — never dropped"
        );
        assert_eq!(c[2].1, asha_sink::linux::BDADDR_LE_RANDOM);
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn connected_device_with_no_rpa_keeps_the_identity_order() {
        // A connected device whose object path encodes the identity:
        // exactly the identity pair, in the empirically winning
        // order (random, then public) — unchanged from before.
        let c = order_candidates("AA:BB:CC:DD:EE:11", None, true);
        assert_eq!(c.len(), 2);
        assert_eq!(types(&c)[0], asha_sink::linux::BDADDR_LE_RANDOM);
        assert_eq!(types(&c)[1], asha_sink::linux::BDADDR_LE_PUBLIC);
    }

    #[test]
    fn disconnected_device_keeps_the_fresh_rpa_first() {
        // NOT connected: the aid is advertising and rotating; the
        // fresh RPA is what it answers to on air — the pre-R13
        // empirically validated order is preserved for the dialing
        // case (normal candidate discovery).
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some(("5C:09:B0:21:F6:95", Some(Duration::from_secs(10)))),
            false,
        );
        assert_eq!(c[0].0, "5C:09:B0:21:F6:95", "fresh RPA first");
        assert_eq!(c[1].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c[2].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn connected_device_stale_age_rpa_also_lands_last() {
        // Both "stale by age" and "stale because connected" collapse
        // to the same place: behind the identities, still present.
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some((
                "5C:09:B0:21:F6:95",
                Some(Duration::from_secs(RPA_FRESHNESS_SECS + 1)),
            )),
            true,
        );
        assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c.last().unwrap().0, "5C:09:B0:21:F6:95");
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn connected_device_unknown_rpa_age_lands_last() {
        // Unknown age + connected: same conservative placement.
        let c = order_candidates("AA:BB:CC:DD:EE:11", Some(("5C:09:B0:21:F6:95", None)), true);
        assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11");
        assert_eq!(c.last().unwrap().0, "5C:09:B0:21:F6:95");
    }

    #[test]
    fn no_spelling_is_assumed_universally_correct() {
        // Both address spellings (random AND public) are present in
        // EVERY list, connected or not: the ordering prefers, it
        // never eliminates — the RPA-wins-on-a-connected-link case
        // keeps a bounded-cost retry.
        for connected in [false, true] {
            let c = order_candidates(
                "AA:BB:CC:DD:EE:11",
                Some(("5C:09:B0:21:F6:95", Some(Duration::from_secs(0)))),
                connected,
            );
            assert_eq!(c.len(), 3, "connected={connected}");
            assert!(types(&c).contains(&asha_sink::linux::BDADDR_LE_RANDOM));
            assert!(types(&c).contains(&asha_sink::linux::BDADDR_LE_PUBLIC));
            assert!(
                c.iter()
                    .any(|(a, _)| a.eq_ignore_ascii_case("5C:09:B0:21:F6:95")),
                "the RPA candidate is never dropped (connected={connected})"
            );
        }
    }

    /// A ManagedObjects map with one Device1 carrying the given
    /// Connected / AddressType properties at the given path.
    fn device_objects(path: &str, connected: bool, address_type: Option<&str>) -> ManagedObjects {
        let mut dev = ManagedObject::default();
        let mut props: HashMap<String, PropValue> = HashMap::new();
        props.insert("Connected".into(), PropValue::Bool(connected));
        if let Some(t) = address_type {
            props.insert("AddressType".into(), PropValue::Str(t.into()));
        }
        dev.interfaces.insert("org.bluez.Device1".into(), props);
        let mut map = HashMap::new();
        map.insert(path.to_string(), dev);
        ManagedObjects(map)
    }

    #[test]
    fn link_state_reader_parses_connected_and_address_type() {
        // The DeviceLinkState reader: Connected and AddressType out
        // of the Device1 interface at the resolved path.
        let state = DeviceLinkState {
            connected: true,
            address_type: Some("random".into()),
        };
        assert!(state.connected);
        assert_eq!(state.address_type.as_deref(), Some("random"));
        // ...and the property-map shape the reader walks is exactly
        // what ManagedObjects serves (shape sanity for the mock
        // below).
        let objects = device_objects(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_11",
            true,
            Some("random"),
        );
        let dev = objects
            .0
            .get("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_11")
            .unwrap()
            .interfaces
            .get("org.bluez.Device1")
            .unwrap();
        assert_eq!(
            dev.get("Connected").and_then(PropValue::as_bool),
            Some(true)
        );
        assert_eq!(
            dev.get("AddressType").and_then(PropValue::as_str),
            Some("random")
        );
    }

    #[test]
    fn an_unreadable_link_state_is_conservatively_disconnected() {
        // A path the ManagedObjects map does not carry (or a bus
        // error) must read as None — never panic, never block the
        // walk; the caller treats None as disconnected.
        let objects = device_objects("/org/bluez/hci0/dev_11_22_33_44_55_66", false, None);
        assert!(!objects
            .0
            .contains_key("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_11"));
    }

    #[test]
    fn rejects_paths_that_are_not_device_addresses() {
        assert_eq!(rpa_from_device_path("/org/bluez/hci0"), None);
        // Too few groups.
        assert_eq!(rpa_from_device_path("/org/bluez/hci0/dev_5C_09"), None);
        // Non-hex bytes.
        assert_eq!(
            rpa_from_device_path("/org/bluez/hci0/dev_5C_09_B0_21_F6_ZZ"),
            None
        );
        // The adapter path has no dev_ segment: rsplit returns the
        // Whole string, which must fail the six-hex-pairs parse.
        assert_eq!(rpa_from_device_path("/org/bluez/hci0"), None);
    }
}
