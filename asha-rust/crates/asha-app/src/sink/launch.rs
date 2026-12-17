// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sink launch-profile resolution and argv construction.

/// The resolved launch profile (AshaLaunchCommandSettings).
#[derive(Debug, Clone)]
pub struct LaunchProfile {
    pub args: Vec<String>,
    pub extra_args: Vec<String>,
    pub sink_volume: i64,
    pub startup_volume_enabled: bool,
    /// ASHA.SILENCE_HOLD_SECONDS : the sink-side pause hold
    /// Window — on a PipeWire PAUSED the sides keep streaming silence
    /// For up to this many seconds, so a quick resume needs no ACP
    /// Stop/Start at all. 0 restores the legacy immediate stop.
    pub silence_hold_seconds: f64,
    /// ASHA.SILENCE_FOREVER : never stop on a pause.
    pub silence_forever: bool,
    /// ASHA.RENDER_DELAY_HOLD : the sink-side render-delay hold
    /// ("auto" / "off" / fixed ms), forwarded as `--render_delay_hold`.
    pub render_delay_hold: String,
    /// ASHA.L2CAP_PENDING_BOUND_MS : the per-candidate upper bound
    /// (ms) for a genuinely pending L2CAP CoC connect, forwarded as
    /// `--l2cap_pending_bound_ms` (0 = the walk's state-aware
    /// defaults).
    pub l2cap_pending_bound_ms: i64,
    pub wrapper_cmd: Option<Vec<String>>,
    pub use_pty: bool,
    /// ASHA.CLOSE_FDS (documented; the Rust spawn closes inherited fds
    /// By default, the flag is the compatibility record).
    #[allow(dead_code)]
    pub close_fds: bool,
}

impl LaunchProfile {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let get_strs = |key: &str| -> Vec<String> {
            resolver
                .get(key, asha_config::TypeHint::List, None, None, None)
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let wrapper_raw = get_strs("ASHA.WRAPPER_CMD");
        let wrapper_cmd = {
            let filtered: Vec<String> = wrapper_raw.into_iter().filter(|t| !t.is_empty()).collect();
            if filtered.is_empty() {
                None
            } else {
                Some(filtered)
            }
        };
        Self {
            args: get_strs("ASHA.ARGS"),
            extra_args: get_strs("ASHA.EXTRA_ARGS"),
            sink_volume: resolver
                .get(
                    "ASHA.SINK_VOLUME",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(-64),
            startup_volume_enabled: resolver
                .get(
                    "ASHA.STARTUP_VOLUME_ENABLED",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
            silence_hold_seconds: resolver
                .get(
                    "ASHA.SILENCE_HOLD_SECONDS",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(30.0),
            silence_forever: resolver
                .get(
                    "ASHA.SILENCE_FOREVER",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(false),
            render_delay_hold: {
                let v = resolver
                    .get(
                        "ASHA.RENDER_DELAY_HOLD",
                        asha_config::TypeHint::Str,
                        None,
                        None,
                        None,
                    )
                    .as_str()
                    .unwrap_or("auto")
                    .to_string();
                // A number arrives as its string form from every
                // tier; keep it verbatim. The sink validates.
                if v.is_empty() {
                    "auto".to_string()
                } else {
                    v
                }
            },
            l2cap_pending_bound_ms: resolver
                .get(
                    "ASHA.L2CAP_PENDING_BOUND_MS",
                    asha_config::TypeHint::Int,
                    None,
                    None,
                    None,
                )
                .as_i64()
                .unwrap_or(0)
                .clamp(0, 60_000),
            wrapper_cmd,
            use_pty: resolver
                .get(
                    "ASHA.USE_PTY",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
            close_fds: resolver
                .get(
                    "ASHA.CLOSE_FDS",
                    asha_config::TypeHint::Bool,
                    None,
                    None,
                    None,
                )
                .as_bool()
                .unwrap_or(true),
        }
    }

    /// Fresh argv per launch: wrapper, executable, the configured
    /// --volume tokens, ARGS, EXTRA_ARGS (the volume before ARGS so an
    /// Explicit --volume in the args keeps precedence).
    pub fn command(&self, executable: &str, volume: Option<i64>) -> Vec<String> {
        let volume = volume.or({
            if self.startup_volume_enabled {
                Some(self.sink_volume)
            } else {
                None
            }
        });
        let mut cmd = Vec::new();
        if let Some(w) = &self.wrapper_cmd {
            cmd.extend(w.iter().filter(|t| !t.is_empty()).cloned());
        }
        cmd.push(executable.to_string());
        if let Some(v) = volume {
            cmd.push("--volume".to_string());
            cmd.push(v.to_string());
        }
        // The pause-hold policy (both ears, like --volume):
        // The hold window as --silence_hold, the forever flag when
        // Set. An explicit --silence_hold in ARGS/EXTRA_ARGS still
        // Wins (the argv loop applies occurrences in order).
        //
        // ALWAYS forwarded, including 0: the sink's own default is
        // 30 s, so omitting the token for 0 silently kept a 30 s hold
        // And ASHA.SILENCE_HOLD_SECONDS=0 (the legacy immediate stop
        // On every pause) could never take effect.
        if self.silence_hold_seconds >= 0.0 {
            cmd.push("--silence_hold".to_string());
            cmd.push(self.silence_hold_seconds.to_string());
        }
        if self.silence_forever {
            cmd.push("--silence_forever".to_string());
            cmd.push("true".to_string());
        }
        // ASHA.RENDER_DELAY_HOLD ("auto"/"off"/fixed ms) — forwarded
        // BEFORE ARGS/EXTRA_ARGS so an explicit --render_delay_hold
        // there still wins (the argv loop applies in order).
        cmd.push("--render_delay_hold".to_string());
        cmd.push(self.render_delay_hold.clone());
        // ASHA.L2CAP_PENDING_BOUND_MS — ALWAYS forwarded (0 is the
        // meaningful "use the state-aware defaults" value).
        cmd.push("--l2cap_pending_bound_ms".to_string());
        cmd.push(self.l2cap_pending_bound_ms.to_string());
        cmd.extend(self.args.iter().cloned());
        cmd.extend(self.extra_args.iter().cloned());
        cmd
    }
}
