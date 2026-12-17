// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Test-only construction of `DeviceInner` for the render-delay hold unit suite.

use super::*;

/// The props a hold-test side reports.
#[derive(Default)]
pub struct HoldProps {
    pub render_delay: u16,
}

/// One side whose transport answers every trait method with the
/// C++-shaped defaults and reports `props`.
struct HoldTransport {
    props: AshaProps,
    state: SideState,
}

impl crate::side::SideTransport for HoldTransport {
    fn start(&mut self, _other_connected: bool, _volume: i8) -> bool {
        self.state = SideState::WaitingForStream;
        true
    }
    fn stop(&mut self) -> bool {
        self.state = SideState::WaitingForStop;
        true
    }
    fn update_other_connected(&mut self, _connected: bool) -> bool {
        true
    }
    fn update_connection_parameters(&mut self, _interval: u8) -> bool {
        true
    }
    fn set_stream_volume(&mut self, _volume: i8) {}
    fn write_audio_frame(&mut self, _packet: &AudioPacket) -> WriteStatus {
        WriteStatus::WriteOk
    }
    fn poll_writable(&self) -> bool {
        true
    }
    fn state(&self) -> SideState {
        self.state
    }
    fn set_state(&mut self, s: SideState) {
        self.state = s;
    }
    fn props(&self) -> &AshaProps {
        &self.props
    }
}

/// The hold WINDOW for the given sides' props and policy, as a
/// duration (None = no hold). The integrations must not touch
/// `DeviceInner` (private); this is the whole surface they need.
pub fn hold_window_for(
    props: &[HoldProps],
    policy: crate::config::RenderDelayHold,
) -> Option<std::time::Duration> {
    let inner = device_inner_with_sides(props, policy);
    render_delay_hold_window(&inner)
        .map(|deadline| deadline.saturating_duration_since(std::time::Instant::now()))
}

/// A `DeviceInner` with `sides.len()` sides reporting the given
/// props, the given render-delay hold policy attached as the
/// shared config, and every other field at its default.
fn device_inner_with_sides(
    props: &[HoldProps],
    policy: crate::config::RenderDelayHold,
) -> DeviceInner {
    let config = SinkConfig {
        render_delay_hold: policy,
        ..SinkConfig::default()
    };
    let mut inner = DeviceInner {
        state: AudioState::Stopped,
        stream_generation: 0,
        sides: props
            .iter()
            .enumerate()
            .map(|(i, p)| SideEntry {
                path: format!("/side{i}"),
                transport: Box::new(HoldTransport {
                    props: AshaProps {
                        render_delay: p.render_delay,
                        ..AshaProps::default()
                    },
                    state: SideState::Stopped,
                }),
                pending: None,
                rejected_starts: 0,
                start_epoch: 0,
                verified_socket_generation: 0,
            })
            .collect(),
        encoder_left: Encoder::new(EncoderRate::RATE_64000),
        encoder_right: Encoder::new(EncoderRate::RATE_64000),
        audio_seq: 0,
        deferred: Vec::new(),
        due_stop_completions: Vec::new(),
        audio_hold_until: None,
        volume_left: -64,
        volume_right: -64,
        config: Some(Arc::new(Mutex::new(config))),
    };
    inner.audio_hold_until = None;
    inner
}
