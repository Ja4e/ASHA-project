// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Routing backend selection policy and volume-scale conversions.

use super::*;

// -------------------------------------------------------- selection policy

/// `AUDIO.BACKEND` — the routing backend selection .
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    /// The pactl subprocess backend (the legacy implementation).
    Legacy,
    /// Native first; on native INITIALIZATION failure fall back to
    /// Legacy exactly once per session (per-operation failures are
    /// Surfaced, never switched).
    NativePreferred,
    /// Native only; a failure to initialize is a hard error.
    NativeOnly,
}

impl BackendMode {
    /// Resolve the registry spelling (`legacy` / `native-preferred` /
    /// `native-only`).
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "legacy" => Some(BackendMode::Legacy),
            "native-preferred" => Some(BackendMode::NativePreferred),
            "native-only" => Some(BackendMode::NativeOnly),
            _ => None,
        }
    }
}

/// `AUDIO.NATIVE_FALLBACK_POLICY` — what `native-preferred` does when
/// The native backend cannot initialize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackPolicy {
    /// Fall back to the legacy backend ONCE for the whole session
    /// (default; logged with the reason).
    Once,
    /// Refuse: no routing backend (the combiner stays disabled with an
    /// Error log; no silent fallback).
    Fail,
}

impl FallbackPolicy {
    /// Resolve the registry spelling (`once` / `fail`).
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "once" => Some(FallbackPolicy::Once),
            "fail" => Some(FallbackPolicy::Fail),
            _ => None,
        }
    }
}

/// The selection outcome the application logs and wires (:
/// "clear logging identifying the selected backend and fallback
/// Reason").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionNote {
    /// The chosen backend's id.
    pub chosen: &'static str,
    /// The backend we fell back FROM, when a fallback happened.
    pub fell_back_from: Option<&'static str>,
    /// Why (init failure text or "not compiled in"), when relevant.
    pub reason: Option<String>,
}

/// The audio routing mode  — how the combiner maps
/// Channels onto the two routing sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingMode {
    /// Exactly the configured chan1/chan2 behavior (legacy).
    Legacy,
    /// Both channels to every routing side.
    Combined,
    /// Left channel to routing side A (target 1), right channel to
    /// Side B (target 2) — the separate physical outputs.
    Separate,
}

impl RoutingMode {
    /// Resolve the registry spelling (`legacy` / `combined` /
    /// `separate`).
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "legacy" => Some(RoutingMode::Legacy),
            "combined" => Some(RoutingMode::Combined),
            "separate" => Some(RoutingMode::Separate),
            _ => None,
        }
    }
}

/// Select the session's backend, ONCE ('s fallback policy).
///
/// `attempt_native` is called only when the mode asks for native; it
/// Returns the connected native backend or the init-failure reason
/// (an application built without the `pipewire` feature passes a
/// Closure answering the "not compiled in" error). `make_legacy`
/// Constructs the legacy backend with the CONFIGURED program and
/// Protocol (never a hardcoded `pactl`). `Err` means the selected
/// Mode could not be satisfied and NO fallback is allowed
/// (`native-only`, or `native-preferred` with the `fail` policy) —
/// The caller then keeps audio routing disabled and logs the error;
/// It must NOT retry in a loop.
pub fn select_backend(
    mode: BackendMode,
    policy: FallbackPolicy,
    make_legacy: impl FnOnce() -> Box<dyn RoutingBackend>,
    attempt_native: impl FnOnce() -> Result<Box<dyn RoutingBackend>, String>,
) -> Result<(Box<dyn RoutingBackend>, SelectionNote), String> {
    match mode {
        BackendMode::Legacy => Ok((
            make_legacy(),
            SelectionNote {
                chosen: "legacy-pactl",
                fell_back_from: None,
                reason: Some("AUDIO.BACKEND=legacy (explicit selection)".to_owned()),
            },
        )),
        BackendMode::NativePreferred => match attempt_native() {
            Ok(backend) => {
                let note = SelectionNote {
                    chosen: backend.id(),
                    fell_back_from: None,
                    reason: None,
                };
                Ok((backend, note))
            }
            Err(reason) => match policy {
                FallbackPolicy::Once => {
                    // The ONE session-level fallback, with the reason
                    // Logged by the caller from the note.
                    Ok((
                        make_legacy(),
                        SelectionNote {
                            chosen: "legacy-pactl",
                            fell_back_from: Some("native-pipewire"),
                            reason: Some(reason),
                        },
                    ))
                }
                FallbackPolicy::Fail => Err(format!(
                    "native backend failed to initialize and AUDIO.NATIVE_FALLBACK_POLICY=fail: {reason}"
                )),
            },
        },
        BackendMode::NativeOnly => match attempt_native() {
            Ok(backend) => {
                let note = SelectionNote {
                    chosen: backend.id(),
                    fell_back_from: None,
                    reason: None,
                };
                Ok((backend, note))
            }
            Err(reason) => Err(format!(
                "AUDIO.BACKEND=native-only and the native backend failed to initialize: {reason}"
            )),
        },
    }
}

/// The PulseAudio/system display scale is CUBIC: the interface's 50%
/// is the linear amplitude 0.5³ = 0.125 (−18.06 dB), not 0.5. A
/// volume observed on a PipeWire node (linear) must be converted with
/// the cube root before it is shown as a system percentage, and a
/// system percentage must be cubed before it is written as a linear
/// amplitude. Copying raw percentages between the scales misrepresents
/// the level by up to a factor of 8.
pub fn linear_to_cubic_percent(linear: f32) -> u32 {
    (linear.clamp(0.0, 1.0).powf(1.0 / 3.0) * 100.0).round() as u32
}

/// The inverse of [`linear_to_cubic_percent`] (the write direction:
/// a system/pulse percentage to the linear amplitude PipeWire stores).
pub fn cubic_percent_to_linear(percent: u32) -> f32 {
    (percent.min(100) as f32 / 100.0).powi(3)
}

/// Percent (the pactl level: 100 = unity) to linear volume.
pub fn percent_to_linear(percent: u32) -> f32 {
    percent as f32 / 100.0
}

/// Linear volume to the pactl percent level (rounded).
pub fn linear_to_percent(linear: f32) -> u32 {
    (linear.clamp(0.0, 10.0) * 100.0).round() as u32
}
