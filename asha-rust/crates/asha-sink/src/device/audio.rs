// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device audio encode/send path and encoder observability.

use super::*;

impl Device {
    // ------------------------------------------------------------------
    // Audio path (buffer/PipeWire thread)
    // ------------------------------------------------------------------

    /// `SendAudio`: gate-serialized encode + transport of one 20 ms
    /// Frame. `expected_generation` is the gate generation captured when
    /// The frame entered the buffer ([`crate::gate::CURRENT_GENERATION`]
    /// For direct callers).
    pub fn send_audio(&self, samples: &RawS16, expected_generation: u64) -> bool {
        match &self.gate {
            Some(gate) => {
                let this: &Device = self;
                gate.with_open_generation(expected_generation, || this.send_audio_impl(samples))
            }
            None => self.send_audio_impl(samples),
        }
    }

    pub(super) fn send_audio_impl(&self, samples: &RawS16) -> bool {
        if self.state() != AudioState::Streaming {
            return false;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !sides_are_all(&inner, SideState::Streaming) {
            return false;
        }
        // R13 — the render-delay hold: a freshly armed stream does
        // not release audio before its hold deadline. The check is
        // under the same lock the rest of the send path holds; once
        // the window elapses the field is cleared here, so the
        // steady-state cost is one Option read.
        if let Some(deadline) = inner.audio_hold_until {
            if std::time::Instant::now() < deadline {
                return false;
            }
            inner.audio_hold_until = None;
        }
        // The poll(POLLOUT) readiness check on every side socket.
        if !inner.sides.iter().all(|e| e.transport.poll_writable()) {
            return false;
        }

        let seq = inner.audio_seq;
        let mut left = AudioPacket {
            seq,
            data: [0; AudioPacket::PAYLOAD_BYTES],
        };
        let right_packet;

        let right = if inner.sides.len() == 1 {
            // Mix the two sides together (mono).
            let mono = samples.mono_mix();
            inner.encoder_left.encode(&mut left.data, &mono);
            &left
        } else {
            let mut right = AudioPacket {
                seq,
                data: [0; AudioPacket::PAYLOAD_BYTES],
            };
            inner.encoder_left.encode(&mut left.data, &samples.l);
            inner.encoder_right.encode(&mut right.data, &samples.r);
            right_packet = right;
            &right_packet
        };

        let mut success = false;
        for e in &mut inner.sides {
            let packet = if is_right(e.transport.props()) {
                right
            } else {
                &left
            };
            let status = e.transport.write_audio_frame(packet);
            if status == WriteStatus::WriteOk {
                success = true;
            } else {
                tracing::info!("WriteAudioFrame returned {status:?} for {}", e.path);
            }
        }
        if success {
            inner.audio_seq = inner.audio_seq.wrapping_add(1);
        }
        success
    }

    /// Observable encoder state (differential/continuity tests).
    pub fn encoder_state_left(&self) -> asha_g722::EncoderState {
        *self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .encoder_left
            .state_dump()
    }

    pub fn encoder_state_right(&self) -> asha_g722::EncoderState {
        *self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .encoder_right
            .state_dump()
    }

    pub fn audio_seq(&self) -> u8 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .audio_seq
    }
}
