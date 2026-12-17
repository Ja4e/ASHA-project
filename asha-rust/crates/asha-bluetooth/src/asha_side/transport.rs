// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sink-side transport surface implemented by `BluezSide`.

use super::*;

impl SideTransport for BluezSide {
    fn start(&mut self, other_connected: bool, volume: i8) -> bool {
        self.ready_to_receive_audio = false;
        self.volume = volume;
        self.state = SideState::WaitingForStream;
        let payload = asha_sink::side::acp_start_payload(volume, other_connected);
        self.commands.lock_recover().audio_control_write(&payload)
    }

    fn stop(&mut self) -> bool {
        self.ready_to_receive_audio = false;
        self.state = SideState::WaitingForStop;
        self.commands
            .lock_recover()
            .audio_control_write(&asha_sink::side::acp_stop_payload())
    }

    fn update_other_connected(&mut self, connected: bool) -> bool {
        self.commands
            .lock_recover()
            .audio_control_command(&asha_sink::side::acp_other_connected_payload(connected))
    }

    fn update_connection_parameters(&mut self, interval: u8) -> bool {
        // Remember the last interval the aid was told: a CoC
        // Reconnect re-sends the same notice on the fresh socket.
        self.interval = u16::from(interval);
        self.commands
            .lock_recover()
            .audio_control_command(&asha_sink::side::acp_parameters_updated_payload(interval))
    }

    fn set_stream_volume(&mut self, volume: i8) {
        let volume = volume.min(0);
        self.volume = volume;
        self.commands.lock_recover().volume_write(volume);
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
                    let _ = self.commands.lock_recover().audio_control_command(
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
