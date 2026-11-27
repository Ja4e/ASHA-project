// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The shared channel-selection mode (the legacy `channel_map`
//! semantics and the GUI's LEFT / RIGHT / BOTH buttons). Lives in the
//! core crate because THREE layers name it: the audio backend (the
//! branch duplication), the configuration (`AUDIO.CHAN1`/`CHAN2`) and
//! the GUI.

/// * `LeftOnly` — the LEFT input channel duplicated into BOTH output
///   channels (`Output Left = Input Left`, `Output Right = Input
///   Left`) — full left-channel audio through both transducers, not
///   left-only playback;
/// * `RightOnly` — the symmetric right duplication;
/// * `Both` — normal stereo, no conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    /// Both channels (normal stereo).
    Both,
    /// The front-left channel duplicated into both output channels.
    LeftOnly,
    /// The front-right channel duplicated into both output channels.
    RightOnly,
}

impl ChannelMode {
    /// The configuration spelling (`AUDIO.CHAN1`/`AUDIO.CHAN2` and
    /// the Python design's `both`/`left`/`right`).
    pub fn as_str(&self) -> &'static str {
        match self {
            ChannelMode::Both => "both",
            ChannelMode::LeftOnly => "left",
            ChannelMode::RightOnly => "right",
        }
    }

    /// Parse the configuration spelling; `None` for unknown values
    /// (the caller rejects them instead of silently defaulting).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "both" => Some(ChannelMode::Both),
            "left" => Some(ChannelMode::LeftOnly),
            "right" => Some(ChannelMode::RightOnly),
            _ => None,
        }
    }
}
