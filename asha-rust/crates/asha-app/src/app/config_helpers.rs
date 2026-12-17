// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Configuration-resolution helpers extracted from `app.rs`.
//!
//! These functions translate registry-backed `ConfigResolver` values into
//! application-owned settings structs. They are pure reads with no lifecycle
//! side effects.

use std::sync::{Arc, Mutex};

use asha_audio::combiner::{Combiner, PactlProtocol, Topology};
use asha_audio::packet_loss::PacketLossSettings;
use asha_core::lock::LockConfig;

use crate::persistence::{LATENCY_MAX, LATENCY_MIN};

pub(super) fn resolver_f64(resolver: &asha_config::ConfigResolver, key: &str, default: f64) -> f64 {
    resolver
        .get(key, asha_config::TypeHint::Float, None, None, None)
        .as_f64()
        .unwrap_or(default)
}

pub(super) fn build_combiner(
    resolver: &asha_config::ConfigResolver,
    routing_mode: asha_audio::routing::RoutingMode,
) -> Arc<Mutex<Combiner>> {
    let get_str = |key: &str, default: &str| {
        resolver
            .get(key, asha_config::TypeHint::Str, None, None, None)
            .as_str()
            .unwrap_or(default)
            .to_string()
    };
    let (lat1, lat2) = audio_latencies(resolver);
    let mut topology = Topology {
        sink1: get_str("AUDIO.SINK1", "asha_null"),
        sink2: get_str("AUDIO.SINK2", "bt_null"),
        target1: get_str("AUDIO.TARGET1", "asha_sink"),
        target2: get_str("AUDIO.TARGET2", "bt_sink"),
        desc1: get_str("AUDIO.DESC1", "ASHA Null"),
        desc2: get_str("AUDIO.DESC2", "BT Null"),
        desc3: get_str("AUDIO.DESC3", "Combined"),
        comb: get_str("AUDIO.COMB", "combined_asha"),
        chan1: get_str("AUDIO.CHAN1", "both"),
        chan2: get_str("AUDIO.CHAN2", "both"),
        channel_map_left: get_str("AUDIO.CHANNEL_MAP_LEFT", "front-left"),
        channel_map_right: get_str("AUDIO.CHANNEL_MAP_RIGHT", "front-right"),
        loopback_volume: get_str("AUDIO.LOOPBACK_VOLUME", ""),
        take_default: resolver
            .get(
                "AUDIO.COMBINER_TAKE_DEFAULT",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(true),
    };
    //: apply the audio routing mode to the per-side channel
    // Selection (Legacy keeps the configured chan1/chan2 values).
    topology.with_routing_mode(routing_mode);
    Arc::new(Mutex::new(Combiner::new(
        topology,
        PactlProtocol::default(),
        lat1,
        lat2,
    )))
}

pub(super) fn audio_latencies(resolver: &asha_config::ConfigResolver) -> (i64, i64) {
    let lat1 = resolver
        .get("AUDIO.LAT1", asha_config::TypeHint::Int, None, None, None)
        .as_i64()
        .unwrap_or(34);
    let lat2 = resolver
        .get("AUDIO.LAT2", asha_config::TypeHint::Int, None, None, None)
        .as_i64()
        .unwrap_or(0);
    (
        lat1.clamp(LATENCY_MIN, LATENCY_MAX),
        lat2.clamp(LATENCY_MIN, LATENCY_MAX),
    )
}

pub(super) fn packet_loss_settings(resolver: &asha_config::ConfigResolver) -> PacketLossSettings {
    let get_bool = |key: &str, default: bool| {
        resolver
            .get(key, asha_config::TypeHint::Bool, None, None, None)
            .as_bool()
            .unwrap_or(default)
    };
    let get_int = |key: &str, default: i64| {
        resolver
            .get(key, asha_config::TypeHint::Int, None, None, None)
            .as_i64()
            .unwrap_or(default)
    };
    PacketLossSettings {
        enabled: get_bool("PL.ENABLED", false),
        threshold: get_int("PL.THRESHOLD", 3).max(0) as u32,
        step: get_int("PL.STEP", 5),
        max_latency: get_int("PL.MAX_LATENCY", 200),
        reset_on_reconnect: get_bool("PL.RESET_ON_RECONNECT", true),
        affect_sink: match get_str_lc(resolver, "PL.AFFECT_SINK", "asha").as_str() {
            "bt" => asha_audio::packet_loss::AffectSink::Bt,
            "both" => asha_audio::packet_loss::AffectSink::Both,
            _ => asha_audio::packet_loss::AffectSink::Asha,
        },
        cooldown: resolver_f64(resolver, "PL.COOLDOWN", 2.0),
        history_size: get_int("PL.HISTORY_SIZE", 50).max(1) as usize,
        detection_mode: if get_str_lc(resolver, "PL.DETECTION_MODE", "drift_spike") == "simple" {
            asha_audio::packet_loss::DetectionMode::Simple
        } else {
            asha_audio::packet_loss::DetectionMode::DriftSpike
        },
        drift_limit: resolver_f64(resolver, "PL.DRIFT_LIMIT", 6.0),
        spike_threshold: resolver_f64(resolver, "PL.SPIKE_THRESHOLD", 20.0),
        spike_count: get_int("PL.SPIKE_COUNT", 2).max(0) as u32,
        reconnect_on_loss: get_bool("PL.RECONNECT_ON_LOSS", false),
        reconnect_loss_count: get_int("PL.RECONNECT_LOSS_COUNT", 3).max(0) as u32,
        sustained_loss_seconds: resolver_f64(resolver, "PL.SUSTAINED_LOSS_SECONDS", 5.0),
        reconnect_when_maxed_out: get_bool("PL.RECONNECT_WHEN_MAXED_OUT", false),
        reset_on_manual_adjust: get_bool("PL.RESET_ON_MANUAL_ADJUST", true),
    }
}

/// RETRY.VOLUME_* — the GATT volume write retry policy (defaults:
/// disabled, max 0, delay 1 s, uncertain never), read like the
/// start/stop twins. ONE constructor shared by the coordinator's
/// `write_volume` deps AND the hardware-volume bridge host — the two
/// volume write paths must never diverge on retry behavior.
pub(super) fn volume_retry_settings(
    resolver: &asha_config::ConfigResolver,
) -> asha_bluetooth::settings::OperationRetrySettings {
    let getb = |key: &str, default: bool| {
        resolver
            .get(key, asha_config::TypeHint::Bool, None, None, None)
            .as_bool()
            .unwrap_or(default)
    };
    let geti = |key: &str, default: i64| {
        resolver
            .get(key, asha_config::TypeHint::Int, None, None, None)
            .as_i64()
            .unwrap_or(default)
    };
    asha_bluetooth::settings::OperationRetrySettings {
        enabled: getb("RETRY.VOLUME_ENABLED", false),
        max_retries: Some(geti("RETRY.VOLUME_MAX_RETRIES", 0).max(0) as u32),
        unlimited: getb("RETRY.VOLUME_UNLIMITED", false),
        // The volume retry pacing goes through the DELAYS.OFF master
        // like every other deliberate wait (RETRY.VOLUME_DELAY_S is on
        // the forced list).
        delay_s: crate::delays::seconds(resolver, "RETRY.VOLUME_DELAY_S", 1.0),
        on_uncertain: match resolver
            .get(
                "RETRY.VOLUME_ON_UNCERTAIN",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
        {
            Some("retry") => "retry",
            _ => "never",
        },
    }
}

fn get_str_lc(resolver: &asha_config::ConfigResolver, key: &str, default: &str) -> String {
    resolver
        .get(key, asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .unwrap_or(default)
        .to_lowercase()
}

pub(super) fn lock_config_from(resolver: &asha_config::ConfigResolver) -> LockConfig {
    let (lat1, lat2) = audio_latencies(resolver);
    let get_list = |key: &str| {
        resolver
            .get(key, asha_config::TypeHint::List, None, None, None)
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    LockConfig {
        flush_delay: resolver_f64(resolver, "LOCK.FLUSH_DELAY", 0.1),
        persist_latencies: get_bool_via(resolver, "PERSIST.LATENCIES_ENABLED", true),
        persist_volumes: get_bool_via(resolver, "PERSIST.VOLUMES_ENABLED", true),
        lat1_default: lat1,
        lat2_default: lat2,
        // ----: the LOCK.* family (previously the struct's
        // ---- hardcoded defaults; core/lock.py consumes each).
        version: get_str_via(resolver, "LOCK.VERSION", "3.0"),
        state_tmp_suffix: get_str_via(resolver, "LOCK.STATE_TMP_SUFFIX", ".tmp"),
        flush_thread_join_timeout: resolver_f64(resolver, "LOCK.FLUSH_THREAD_JOIN_TIMEOUT", 2.0)
            .max(0.0),
        state_encoding: get_str_via(resolver, "LOCK.STATE_ENCODING", "utf-8"),
        // LOCK.DIR_PERMS, the same value prepare_lock_dir applied to the
        // Directory: a start that has to recreate a vanished directory
        // Gives it the configured mode.
        dir_perms: crate::config::lock_dir_perms(resolver),
        // LOCK.PERMS is octal TEXT ("0o600") with the integer
        // LOCK.FALLBACK_PERMS on parse failure (lock.py:65).
        perms: resolver
            .get("LOCK.PERMS", asha_config::TypeHint::Str, None, None, None)
            .as_str()
            .and_then(|t| u32::from_str_radix(t.trim_start_matches("0o"), 8).ok())
            .unwrap_or_else(|| resolver_f64(resolver, "LOCK.FALLBACK_PERMS", 384.0) as u32),
        mark_restart_flag: get_bool_via(resolver, "LOCK.MARK_RESTART_FLAG", true),
        remove_on_exit: get_bool_via(resolver, "LOCK.REMOVE_ON_EXIT", true),
        gui_reopen_signal_name: get_str_via(resolver, "LOCK.GUI_REOPEN_SIGNAL", "SIGUSR1"),
        gui_reopen_signum: 10, // SIGUSR1 (the LOCK.GUI_REOPEN_SIGNAL name's number)
        env_lock_fd_key: get_str_via(resolver, "ENV.LOCK_FD_KEY", "_ASHA_LOCK_FD"),
        env_lock_path_key: get_str_via(resolver, "ENV.LOCK_PATH_KEY", "_ASHA_LOCK_PATH"),
        cleanup: asha_core::lock::CleanupSettings {
            // LOCK.CLEANUP_COMMAND_TIMEOUT (10.0). The pactl command
            // Identity itself is the struct's pinned default (no
            // Registry key carries it).
            cleanup_command_timeout: resolver_f64(resolver, "LOCK.CLEANUP_COMMAND_TIMEOUT", 10.0)
                .max(0.0),
            ..asha_core::lock::CleanupSettings::default()
        },
        // The stale-owner guards (core/lock.py:302-324): who gets
        // SIGTERM'd as a stale owner is a SAFETY decision and must be
        // Configurable.
        stale_owner: asha_core::lock::StaleOwnerSettings {
            pid_reuse_threshold: resolver_f64(resolver, "LOCK.PID_REUSE_THRESHOLD", 1.0).max(0.0),
            owner_cmdline_markers: {
                let m = get_list("LOCK.OWNER_CMDLINE_MARKERS");
                if m.is_empty() {
                    vec!["asha_manager".to_string()]
                } else {
                    m
                }
            },
            owner_cmdline_suffixes: {
                let sfx = get_list("LOCK.OWNER_CMDLINE_SUFFIXES");
                if sfx.is_empty() {
                    vec!["__main__.py".to_string()]
                } else {
                    sfx
                }
            },
            cleanup_signum: 15,
            cleanup_signal_name: get_str_via(resolver, "CLEANUP.SIGNAL", "SIGTERM"),
        },
    }
}

fn get_str_via(resolver: &asha_config::ConfigResolver, key: &str, default: &str) -> String {
    resolver
        .get(key, asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .unwrap_or(default)
        .to_string()
}

pub(super) fn get_bool_via(
    resolver: &asha_config::ConfigResolver,
    key: &str,
    default: bool,
) -> bool {
    resolver
        .get(key, asha_config::TypeHint::Bool, None, None, None)
        .as_bool()
        .unwrap_or(default)
}
