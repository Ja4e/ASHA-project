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
use asha_sink::linux::{GattCommands, L2capSocket};
use asha_sink::side::{AshaProps, SideState, SideTransport};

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

    fn microphone_volume_write(&mut self, volume: u8) -> bool {
        // Side::SetMicrophoneVolume: one byte on the External Volume
        // characteristic; absent on most aids (the write then fails).
        matches!(
            self.gatt.write_characteristic(
                &self.mac,
                asha_sink::side::uuids::EXTERNAL_VOLUME,
                &[volume],
                OpType::Write,
                None,
            ),
            crate::gatt::WriteResult::Confirmed
        )
    }
}

/// The full side: props + GATT commands + the L2CAP CoC audio socket
/// (the `Side` class's GATT+socket half; the state machine transitions
/// Are driven by `asha_sink::device::Device` through the transport
/// Trait).
pub struct BluezSide {
    props: AshaProps,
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
        }
    }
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
        // Candidate connect addresses. The link cycle the sink runs
        // BEFORE this call re-establishes the link through bluez, so
        // `le_conn_complete_evt` has re-keyed the hcon to the IRK
        // Identity address with `irk->addr_type` — empirically RANDOM
        // For this aid even when bluez reports the identity as public
        // (the run: candidate (identity, random) hit
        // Instantly, after two 4 s misses). That pair goes first;
        // The identity with the other type covers a bond registered
        // The other way; the object path's RPA covers a link the
        // Cycle failed to refresh. A hit returns in milliseconds —
        // Only a miss pays the wait, so the misses are bounded
        // Short (2.5 s: the aid is not advertising while connected,
        // A miss can only be a background scan that cannot
        // Complete).
        let mut candidates: Vec<(String, u16)> = vec![
            (mac.to_owned(), asha_sink::linux::BDADDR_LE_RANDOM),
            (mac.to_owned(), asha_sink::linux::BDADDR_LE_PUBLIC),
        ];
        if let Some(path) = resolver.resolve_device_path(mac) {
            if let Some(rpa) = rpa_from_device_path(&path) {
                if !rpa.eq_ignore_ascii_case(mac) {
                    candidates.push((rpa, asha_sink::linux::BDADDR_LE_RANDOM));
                }
            }
        }

        let count = candidates.len();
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
        for (i, (addr, addr_type)) in candidates.into_iter().enumerate() {
            let _ = count;
            // A hit answers in milliseconds; a miss (the aid is
            // Connected, not advertising) can never complete — keep
            // The waits short so the ordered candidates stay snappy.
            let timeout_ms = 2_500;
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
                    tracing::error!("side {mac}: candidate {addr}: {e}");
                    continue;
                }
            };
            match sock.wait_connected(timeout_ms) {
                Ok(true) => {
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
                            if (link.phy1m || link.phy2m) && !hci.send_phy(link.phy1m, link.phy2m) {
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
                Ok(false) => {
                    tracing::error!(
                        "side {mac}: candidate {addr}: no completion within {timeout_ms} ms"
                    );
                }
                Err(e) => {
                    tracing::error!("side {mac}: candidate {addr}: {e}");
                }
            }
            sock.close();
        }
        let socket = connected
            .ok_or_else(|| SideSetupError::Socket("no L2CAP candidate connected".into()))?;

        Ok(Self {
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

    fn set_microphone_volume(&mut self, volume: u8) -> bool {
        self.commands.lock().unwrap().microphone_volume_write(volume)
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
            match sock.wait_connected(2_500) {
                Ok(true) => {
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
                    return true;
                }
                Ok(false) => {
                    tracing::warn!(
                        "side {mac}: reconnect candidate {addr}: no completion within 2500 ms"
                    );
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
    use super::rpa_from_device_path;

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
