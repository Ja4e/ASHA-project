// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The complete ASHA Manager CLI surface — the behavioral port of
//! `asha_manager/cli.py`.
//!
//! The surface has three layers, exactly like the Python argparse
//! parser:
//!
//! 1. the hand-written application flags (`--config/-c`,
//!    `--reconnect/-r`, `--gtk-ui/-gtk` with its `--no-gtk-ui`
//!    negation, the persistence/lock/pool/combiner/regex groups, …);
//! 2. every registry option's legacy `--section-key` spelling
//!    (`option.cli_flag`, dest `option.cli_dest`); duplicate dests
//!    with the hand flags are intentional — argparse lets several
//!    spellings write the same dest and so do we;
//! 3. every non-alias option's canonical hierarchical flag
//!    (`option.canonical_cli_flag`, dest `option.canonical_cli_dest`).
//!
//! All optional values default to `None` (absent), never to the
//! setting default: an absent argument must not mask the file tier
//! (the catalog fix `action.default = None` in `cli.py`).
//!
//! Output is the `dest -> value` map the `asha-config` loader
//! consumes (`ConfigLoader::new(cli_args, ...)`); parsing errors and
//! `--help` text mirror argparse semantics.

use std::collections::HashMap;

use serde_json::{json, Value};

/// One parsed argument's shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `--flag` stores true; no negation spelling exists
    /// (argparse `store_true`).
    StoreTrue,
    /// `--flag`/`--no-flag` store true/false (argparse
    /// `BooleanOptionalAction`, default absent).
    OptionalBool,
    /// A single value parsed as int; argparse's `type=int`.
    Int,
    /// A single value parsed as float; argparse's `type=float`.
    Float,
    /// A single string value.
    Str,
    /// Repeatable; each occurrence appends (argparse `append`).
    AppendList,
    /// A single list value (JSON array or comma-separated, the
    /// catalog's `_config_list`).
    List,
    /// `--wrapper-cmd` with `nargs="*"`: zero or more tokens.
    NargsAny,
}

#[derive(Debug, Clone)]
struct Spec {
    flag: String,
    aliases: Vec<String>,
    dest: String,
    kind: Kind,
    /// argparse `choices` (validated with argparse's message shape).
    choices: Option<Vec<String>>,
}

/// The parsed argument set: `dest -> value` (values are JSON typed;
/// absent dests are simply missing, i.e. Python's `None` default).
#[derive(Debug, Default, Clone)]
pub struct CliArgs {
    values: HashMap<String, Value>,
}

impl CliArgs {
    pub fn get(&self, dest: &str) -> Option<&Value> {
        self.values.get(dest)
    }

    pub fn as_map(&self) -> &HashMap<String, Value> {
        &self.values
    }

    fn set(&mut self, dest: &str, v: Value) {
        self.values.insert(dest.to_string(), v);
    }
}

pub struct Cli {
    specs: Vec<Spec>,
    by_flag: HashMap<String, usize>,
    prog: String,
}

/// argparse-style error: message without the usage preamble
/// (`parse_args` prints usage + `error: <msg>` and exits 2).
#[derive(Debug)]
pub struct CliError(pub String);

impl Default for Cli {
    fn default() -> Self {
        Self::new()
    }
}

impl Cli {
    /// The full parser: hand flags plus the registry-generated flags.
    pub fn new() -> Self {
        let mut specs: Vec<Spec> = Vec::new();
        let mut add = |flag: &str, aliases: &[&str], dest: &str, kind: Kind| {
            specs.push(Spec {
                flag: flag.to_string(),
                aliases: aliases.iter().map(|s| s.to_string()).collect(),
                dest: dest.to_string(),
                kind,
                choices: None,
            });
        };

        // ---- hand-written application flags (cli.py order) ----
        add("--config", &["-c"], "config_file", Kind::Str);
        // The read-only diagnostic dump (Task 5): exits after
        // collecting/printing; never touches Bluetooth, PipeWire or
        // ASHA state.
        add("--diagnose", &["-diag"], "diagnose", Kind::StoreTrue);
        add("--diagnose-json", &[], "diagnose_json", Kind::StoreTrue);
        add("--manual-pairing", &[], "manual_pairing", Kind::StoreTrue);
        add(
            "--enable-bluetooth",
            &[],
            "enable_bluetooth",
            Kind::StoreTrue,
        );
        add("--clean-state", &["-cst"], "clean_state", Kind::StoreTrue);
        add("--reconnect", &["-r"], "reconnect", Kind::StoreTrue);
        add("--disconnect", &["-d"], "disconnect", Kind::StoreTrue);
        add("--pair", &["-p"], "pair", Kind::StoreTrue);
        add(
            "--disable-advertisement",
            &["-da"],
            "disable_advertisement",
            Kind::StoreTrue,
        );
        add(
            "--reset-on-failure",
            &["-rof"],
            "reset_on_failure",
            Kind::StoreTrue,
        );
        add("--loudness", &["-l"], "loudness", Kind::StoreTrue);
        add("--primary-only", &["-po"], "primary_only", Kind::StoreTrue);
        add(
            "--secondary-only",
            &["-so"],
            "secondary_only",
            Kind::StoreTrue,
        );
        add(
            "--secondary-reconnect",
            &["-sr"],
            "secondary_reconnect",
            Kind::OptionalBool,
        );
        add(
            "--connection-delay",
            &["-cd"],
            "connection_delay",
            Kind::Float,
        );
        add(
            "--delay-only-after-both",
            &["-dob"],
            "delay_only_after_both",
            Kind::OptionalBool,
        );
        add(
            "--audio-combiner",
            &["-ac"],
            "audio_combiner",
            Kind::OptionalBool,
        );
        add("--gtk-ui", &["-gtk"], "gtk_ui", Kind::OptionalBool);
        add(
            "--keep-gtk-on-reconnect",
            &["-kgtk"],
            "keep_gtk_on_reconnect",
            Kind::OptionalBool,
        );
        add(
            "--packetloss-adjust",
            &["-pa"],
            "packetloss_adjust",
            Kind::OptionalBool,
        );
        add(
            "--pl-reconnect-on-loss",
            &[],
            "pl_reconnect_on_loss",
            Kind::OptionalBool,
        );
        add(
            "--pl-reconnect-loss-count",
            &[],
            "pl_reconnect_loss_count",
            Kind::Int,
        );
        add(
            "--pl-reconnect-when-maxed-out",
            &[],
            "pl_reconnect_when_maxed_out",
            Kind::OptionalBool,
        );
        add(
            "--remove-on-timeout",
            &[],
            "remove_on_timeout",
            Kind::OptionalBool,
        );
        add("--primary-device", &[], "primary_devices", Kind::AppendList);
        add(
            "--secondary-device",
            &[],
            "secondary_devices",
            Kind::AppendList,
        );

        // Persistence
        add(
            "--persist-volumes",
            &[],
            "persist_volumes",
            Kind::OptionalBool,
        );
        add(
            "--persist-latencies",
            &[],
            "persist_latencies",
            Kind::OptionalBool,
        );
        add("--save-on-apply", &[], "save_on_apply", Kind::OptionalBool);

        // Lock
        add("--lock-dir", &[], "lock_dir", Kind::Str);
        add("--lock-file", &[], "lock_file", Kind::Str);
        add("--lock-state-file", &[], "lock_state_file", Kind::Str);
        add("--lock-perms", &[], "lock_perms", Kind::Str);
        add("--lock-flush-delay", &[], "lock_flush_delay", Kind::Str);
        add("--lock-version", &[], "lock_version", Kind::Str);

        // PersistentProcess
        for flag in [
            "--pp-drain-timeout",
            "--pp-read-timeout",
            "--pp-terminate-wait",
            "--pp-select-timeout",
            "--pp-send-sleep",
        ] {
            add(flag, &[], &flag[2..].replace('-', "_"), Kind::Str);
        }
        add("--pp-drain-max-lines", &[], "pp_drain_max_lines", Kind::Int);
        add("--pp-max-lines", &[], "pp_max_lines", Kind::Int);
        add("--pp-buf-size", &[], "pp_buf_size", Kind::Int);
        add("--pp-close-fds", &[], "pp_close_fds", Kind::OptionalBool);

        // BluetoothctlPool
        add("--btp-max-workers", &[], "btp_max_workers", Kind::Int);
        for flag in [
            "--btp-gatt-timeout",
            "--btp-select-timeout",
            "--btp-write-delay",
            "--btp-connect-marker",
            "--btp-already-connected-marker",
            "--btp-gatt-select-timeout",
            "--btp-gatt-write-timeout",
            "--btp-write-success-marker",
            "--btp-bluetoothctl-cmd",
            "--btp-echo-timeout",
        ] {
            add(flag, &[], &flag[2..].replace('-', "_"), Kind::Str);
        }
        // --btp-gatt-method carries argparse `choices`; patched after
        // the shared `add` closure ends (exactly cli.py's list).
        add("--btp-gatt-method", &[], "btp_gatt_method", Kind::Str);

        // Cached subprocess
        add(
            "--cmd-default-timeout",
            &[],
            "cmd_default_timeout",
            Kind::Str,
        );
        add("--cmd-default-ttl", &[], "cmd_default_ttl", Kind::Float);
        add("--cmd-cache-max-size", &[], "cmd_cache_max_size", Kind::Int);

        // Cleanup
        add("--cleanup-signal", &[], "cleanup_signal", Kind::Str);
        add("--cleanup-proc-name", &[], "cleanup_proc_name", Kind::Str);

        // Packet loss adjuster
        add("--pl-threshold", &[], "pl_threshold", Kind::Int);
        add("--pl-step", &[], "pl_step", Kind::Int);
        add("--pl-max-latency", &[], "pl_max_latency", Kind::Int);
        add(
            "--pl-reset-on-reconnect",
            &[],
            "pl_reset_on_reconnect",
            Kind::OptionalBool,
        );
        add("--pl-affect-sink", &[], "pl_affect_sink", Kind::Str);
        add("--pl-cooldown", &[], "pl_cooldown", Kind::Str);
        add("--pl-history-size", &[], "pl_history_size", Kind::Int);
        add("--pl-drift-limit", &[], "pl_drift_limit", Kind::Float);
        add(
            "--pl-spike-threshold",
            &[],
            "pl_spike_threshold",
            Kind::Float,
        );
        add("--pl-spike-count", &[], "pl_spike_count", Kind::Int);

        // Audio combiner
        add("--lat1", &[], "lat1", Kind::Int);
        add("--lat2", &[], "lat2", Kind::Int);
        for flag in [
            "--sink1",
            "--sink2",
            "--target1",
            "--target2",
            "--desc1",
            "--desc2",
            "--desc3",
            "--comb",
            "--chan1",
            "--chan2",
            "--monitor-interval",
            "--sink-wait-timeout",
            "--sink-poll-interval",
            "--sink-ttl",
            "--loopback-volume",
            "--pactl-cmd",
            "--module-null-sink",
            "--module-loopback",
            "--module-combine-sink",
            "--channel-map-left",
            "--channel-map-right",
            "--join-timeout",
        ] {
            add(flag, &[], &flag[2..].replace('-', "_"), Kind::Str);
        }
        add(
            "--reset-latency-on-reconnect",
            &[],
            "reset_latency_on_reconnect",
            Kind::OptionalBool,
        );

        // Regex patterns
        for flag in [
            "--re-ring-pattern",
            "--re-device-pattern",
            "--re-new-pattern",
            "--re-chg-pattern",
            "--re-mac-pattern",
            "--re-crit-pattern",
            "--re-ready-pattern",
            "--re-remove-pattern",
        ] {
            add(flag, &[], &flag[2..].replace('-', "_"), Kind::Str);
        }

        // Stream parser
        for flag in [
            "--parser-line-delim",
            "--parser-decode-errors",
            "--parser-remove-marker",
            "--parser-ring-marker",
            "--parser-ready-marker",
            "--parser-state-marker",
            "--parser-paused-marker",
            "--parser-streaming-marker",
            "--parser-connected-false-marker",
        ] {
            add(flag, &[], &flag[2..].replace('-', "_"), Kind::Str);
        }

        // Log colors (LOG.COLOR_* settings; string values)
        for c in [
            "COLOR_INFO",
            "COLOR_WARN",
            "COLOR_ERR",
            "COLOR_DEBUG",
            "COLOR_CONFIG",
            "COLOR_ASHA",
            "COLOR_GATT",
            "COLOR_AUDIO",
            "COLOR_RECONN",
            "COLOR_DELAY",
            "COLOR_GTK",
            "COLOR_CONN_INFO",
            "COLOR_CONN_SUCCESS",
            "COLOR_CONN_ERROR",
            "COLOR_CONN_WARNING",
            "COLOR_DEV_PRIMARY",
            "COLOR_DEV_SECONDARY",
            "COLOR_DEV_DEVICE",
            "COLOR_PKTLOSS",
        ] {
            add(
                &format!("--{}", c.to_lowercase().replace('_', "-")),
                &[],
                &c.to_lowercase(),
                Kind::Str,
            );
        }

        // Timeouts (float-typed hand flags)
        for flag in [
            "--gtk-widget-timeout",
            "--gtk-poll-interval",
            "--gtk-restart-timeout",
            "--gtk-join-timeout",
            "--btpool-circuit-cooldown",
            "--asha-terminate-wait",
            "--asha-post-kill-wait",
            "--dbus-worker-join-timeout",
            "--dbus-pair-timeout",
            "--bt-ad-join-timeout",
            "--async-loop-join-timeout",
            "--lock-pid-threshold",
        ] {
            add(flag, &[], &flag[2..].replace('-', "_"), Kind::Float);
        }

        // ASHA startup
        add("--wrapper-cmd", &[], "wrapper_cmd", Kind::NargsAny);
        add("--auto-build", &[], "auto_build", Kind::OptionalBool);
        add("--auto-setcap", &[], "auto_setcap", Kind::OptionalBool);
        add("--verify-commit", &[], "verify_commit", Kind::OptionalBool);
        add(
            "--allow-mac-replacement",
            &[],
            "allow_mac_replacement",
            Kind::OptionalBool,
        );
        add(
            "--secondary-max-connections",
            &[],
            "secondary_max_connections",
            Kind::Int,
        );
        add("--delay-seconds-key", &[], "delay_seconds_key", Kind::Str);
        add("--use-dbus", &[], "use_dbus", Kind::OptionalBool);

        for spec in specs.iter_mut() {
            if spec.flag == "--btp-gatt-method" {
                spec.choices = Some(vec!["echo".to_string(), "returncode".to_string()]);
            }
        }

        // ---- registry-generated flags (the catalog loop) ----
        // The hand flags' spellings (including aliases) are reserved.
        let by_flag_hand: std::collections::HashSet<String> = specs
            .iter()
            .flat_map(|s| std::iter::once(s.flag.clone()).chain(s.aliases.iter().cloned()))
            .collect();
        let registry = &asha_config::registry::REGISTRY;
        let alias_ids: std::collections::HashSet<&str> =
            registry.alias_ids.iter().map(String::as_str).collect();
        for option in &registry.options {
            // The legacy --section-key spelling, dest option.cli_dest.
            let kind = kind_of(&option.default);
            // The hand-written flags own their spellings (argparse
            // registers whichever spelling came first — the hand flag).
            if !option.cli_flag.is_empty() && !by_flag_hand.contains(&option.cli_flag) {
                specs.push(Spec {
                    flag: option.cli_flag.clone(),
                    aliases: Vec::new(),
                    dest: option.cli_dest.clone(),
                    kind,
                    choices: None,
                });
            }
            // The canonical hierarchical flag for non-alias options.
            if !alias_ids.contains(option.key.as_str())
                && !option.canonical_cli_flag.is_empty()
                && !by_flag_hand.contains(&option.canonical_cli_flag)
            {
                specs.push(Spec {
                    flag: option.canonical_cli_flag.clone(),
                    aliases: Vec::new(),
                    dest: option.canonical_cli_dest.clone(),
                    kind,
                    choices: None,
                });
            }
        }

        let mut by_flag = HashMap::new();
        for (i, s) in specs.iter().enumerate() {
            by_flag.insert(s.flag.clone(), i);
            for a in &s.aliases {
                by_flag.insert(a.clone(), i);
            }
        }
        Self {
            specs,
            by_flag,
            prog: "asha-manager".to_string(),
        }
    }

    /// argparse's `parse_args`: `Err` mirrors `parser.error` (exit 2).
    pub fn parse<I, S>(&self, argv: I) -> Result<CliArgs, CliError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let argv: Vec<String> = argv.into_iter().map(|s| s.as_ref().to_string()).collect();
        let mut out = CliArgs::default();
        let mut i = 0;
        while i < argv.len() {
            let arg = argv[i].clone();
            if arg == "--" {
                // argparse: everything after -- is positional; the app
                // takes none, so the first one is the classic error.
                return Err(CliError(format!(
                    "unrecognized arguments: {}",
                    argv[i + 1..].join(" ")
                )));
            }
            if arg == "--help" || arg == "-h" {
                return Err(CliError("__help__".to_string()));
            }
            if arg == "--help-advanced" {
                return Err(CliError("__help_advanced__".to_string()));
            }
            if !arg.starts_with('-') || arg == "-" {
                return Err(CliError(format!("unrecognized arguments: {arg}")));
            }
            // --flag=value and --flag value are both accepted
            // (argparse allows both for single-value options).
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (arg.clone(), None),
            };
            let Some(&idx) = self.by_flag.get(&name) else {
                // --no-<flag> for OptionalBool kinds (argparse
                // BooleanOptionalAction registers the negation).
                if let Some(base) = name.strip_prefix("--no-") {
                    if let Some(&j) = self.by_flag.get(&format!("--{base}")) {
                        if self.specs[j].kind == Kind::OptionalBool {
                            out.set(&self.specs[j].dest, Value::Bool(false));
                            i += 1;
                            continue;
                        }
                    }
                }
                return Err(CliError(format!("unrecognized arguments: {arg}")));
            };
            let spec = &self.specs[idx];
            match spec.kind {
                Kind::StoreTrue => {
                    if let Some(v) = inline {
                        return Err(CliError(format!(
                            "argument {name}: ignored explicit argument '{v}'"
                        )));
                    }
                    out.set(&spec.dest, Value::Bool(true));
                    i += 1;
                }
                Kind::OptionalBool => {
                    if let Some(v) = inline {
                        // argparse: --flag=true/false (const-true action
                        // rejects values; BooleanOptionalAction accepts
                        // them). We accept =true/=false.
                        match v.as_str() {
                            "true" => out.set(&spec.dest, Value::Bool(true)),
                            "false" => out.set(&spec.dest, Value::Bool(false)),
                            other => {
                                return Err(CliError(format!(
                                    "argument {name}: invalid bool value: '{other}'"
                                )))
                            }
                        }
                    } else {
                        out.set(&spec.dest, Value::Bool(true));
                    }
                    i += 1;
                }
                Kind::Int | Kind::Float | Kind::Str | Kind::List => {
                    let raw = match inline {
                        Some(v) => v,
                        None => {
                            i += 1;
                            if i >= argv.len() {
                                return Err(CliError(format!(
                                    "argument {name}: expected one argument"
                                )));
                            }
                            argv[i].clone()
                        }
                    };
                    if let Some(choices) = &spec.choices {
                        if !choices.contains(&raw) {
                            return Err(CliError(format!(
                                "argument {name}: invalid choice: '{raw}' (choose from {})",
                                choices
                                    .iter()
                                    .map(|c| format!("'{c}'"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )));
                        }
                    }
                    let value = match spec.kind {
                        Kind::Int => match raw.parse::<i64>() {
                            Ok(n) => json!(n),
                            Err(_) => {
                                return Err(CliError(format!(
                                    "argument {name}: invalid int value: '{raw}'"
                                )))
                            }
                        },
                        Kind::Float => match raw.parse::<f64>() {
                            Ok(n) => json!(n),
                            Err(_) => {
                                return Err(CliError(format!(
                                    "argument {name}: invalid float value: '{raw}'"
                                )))
                            }
                        },
                        Kind::List => parse_list_value(&name, &raw)?,
                        _ => json!(raw),
                    };
                    out.set(&spec.dest, value);
                    i += 1;
                }
                Kind::AppendList => {
                    let raw = match inline {
                        Some(v) => v,
                        None => {
                            i += 1;
                            if i >= argv.len() {
                                return Err(CliError(format!(
                                    "argument {name}: expected one argument"
                                )));
                            }
                            argv[i].clone()
                        }
                    };
                    let entry = out
                        .values
                        .entry(spec.dest.clone())
                        .or_insert_with(|| json!([]));
                    let Some(list) = entry.as_array_mut() else {
                        return Err(CliError(format!(
                            "argument {name}: destination is not a list"
                        )));
                    };
                    list.push(json!(raw));
                    i += 1;
                }
                Kind::NargsAny => {
                    // nargs="*": consume tokens until the next flag.
                    let mut items: Vec<Value> = Vec::new();
                    if let Some(v) = inline {
                        items.push(json!(v));
                    } else {
                        // argparse nargs='*': consume following tokens
                        // until one LOOKS like an option (starts with
                        // '-'); a negative number stays positional
                        // (argparse's negative-number matcher). The
                        // option-like token is matched by the main
                        // loop — an unknown one is the classic
                        // `unrecognized arguments` error.
                        i += 1;
                        while i < argv.len()
                            && (!argv[i].starts_with('-') || is_negative_number(&argv[i]))
                        {
                            items.push(json!(argv[i].clone()));
                            i += 1;
                        }
                        out.set(&spec.dest, json!(items));
                        continue;
                    }
                    out.set(&spec.dest, json!(items));
                    i += 1;
                }
            }
        }

        Ok(out)
    }

    /// The registered kind of a flag (tests build type-correct
    /// samples; hand-owned flags keep their argparse types).
    #[cfg(test)]
    pub fn kind_of_flag(&self, flag: &str) -> Option<Kind> {
        self.by_flag.get(flag).map(|&i| self.specs[i].kind)
    }

    /// A valid value for a flag with `choices` (tests).
    #[cfg(test)]
    pub fn sample_choice(&self, flag: &str) -> Option<String> {
        self.by_flag
            .get(flag)
            .and_then(|&i| self.specs[i].choices.as_ref())
            .and_then(|c| c.first().cloned())
    }

    /// Concise normal `--help` text: the common workflow flags and where
    /// to find the complete advanced/compatibility surface.
    pub fn help(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!("usage: {} [options]\n\n", self.prog));
        s.push_str("ASHA Bluetooth Manager — ENV > CLI > installed JSON > defaults\n");
        s.push_str("First run: with no config, a minimal default is created at\n");
        s.push_str("~/.config/asha_manager/config.json. Use '--gtk-ui' for the guided\n");
        s.push_str("discovery, selection and pairing setup.\n\n");
        s.push_str("Common options:\n");
        s.push_str("  -h, --help                 Show this concise help\n");
        s.push_str("  --help-advanced            Show every setting/compatibility flag\n");
        s.push_str("  --version                  Print the version\n");
        s.push_str("  -c, --config PATH          Use PATH instead of the default config\n");
        s.push_str("  --use-dbus                 Use the native BlueZ D-Bus backend\n");
        s.push_str("  --gtk-ui | --no-gtk-ui     Enable or disable the GTK4 window\n");
        s.push_str("  --primary-device NAME      Configure a primary/left aid (repeatable)\n");
        s.push_str("  --secondary-device NAME    Configure a secondary/right aid (repeatable)\n");
        s.push_str(
            "  --manual-pairing           Pair/connect through the bounded manual workflow\n",
        );
        s.push_str("  --diagnose                 Print a read-only diagnostic report\n");
        s.push_str("  --diagnose-json            Print the diagnostic report as JSON\n");
        s.push_str("  --enable-bluetooth         Run the Bluetooth enable preflight\n");
        s.push_str("  --lock-dir DIR             Override the single-instance lock directory\n");
        s.push_str("  --lat1 MS --lat2 MS        Set the combiner latencies\n");
        s.push_str("  --audio-combiner           Enable the audio combiner\n\n");
        s.push_str("All registered settings also have a canonical hierarchical flag.\n");
        s.push_str("Run 'asha-manager --help-advanced' for the full option surface\n");
        s.push_str("(including every compatibility alias); see docs/CONFIGURATION.md\n");
        s.push_str("for persistence, restart requirements and examples.\n");
        s
    }

    /// The complete argparse-style flag surface (advanced/compatibility
    /// options included; available through `--help-advanced`).
    pub fn help_advanced(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "usage: {} [-h] [--help-advanced] [--config CONFIG] ...\n\n",
            self.prog
        ));
        s.push_str("ASHA Bluetooth Manager — complete option surface\n");
        s.push_str(
            "  (ENV > CLI > installed JSON > defaults; ENV.CLI_OVER_ENV selects CLI > ENV)\n\n",
        );
        s.push_str("application and compatibility flags:\n");
        for spec in &self.specs {
            let neg = if spec.kind == Kind::OptionalBool {
                format!(" | --no-{}", &spec.flag[2..])
            } else {
                String::new()
            };
            s.push_str(&format!("  {}{}\n", spec.flag, neg));
        }
        s.push_str("\nEvery registered setting also accepts its canonical hierarchical flag\n");
        s.push_str("(see the configuration catalog). See CONFIGURATION.md for persistence,\n");
        s.push_str("restart requirements and compatibility aliases.\n");
        s
    }
}

/// The catalog's kwargs rules (cli.py): bool -> BooleanOptionalAction,
/// list -> _config_list, every other default -> an untyped string flag
/// (argparse `type=` exists only on the hand-written flags).
fn kind_of(default: &Value) -> Kind {
    match default {
        Value::Bool(_) => Kind::OptionalBool,
        Value::Array(_) => Kind::List,
        _ => Kind::Str,
    }
}

/// argparse's negative-number matcher (used by nargs='*').
fn is_negative_number(token: &str) -> bool {
    let body = token.strip_prefix('-').unwrap_or(token);
    !body.is_empty()
        && body.chars().all(|c| c.is_ascii_digit() || c == '.')
        && body.chars().any(|c| c.is_ascii_digit())
}

/// cli.py's __main__ guard: empty-string wrapper-cmd tokens are
/// rejected after parse_args, before the application is constructed.
pub fn validate(args: &CliArgs) -> Result<(), CliError> {
    if let Some(v) = args.get("wrapper_cmd") {
        if v.as_array()
            .is_some_and(|a| a.iter().any(|t| t.as_str() == Some("")))
        {
            return Err(CliError(
                "--wrapper-cmd arguments must not be empty strings".to_string(),
            ));
        }
    }
    Ok(())
}

/// `_config_list`: a JSON array or a comma-separated list.
fn parse_list_value(name: &str, raw: &str) -> Result<Value, CliError> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v @ Value::Array(_)) => Ok(v),
            _ => Err(CliError(format!(
                "argument {name}: expected a JSON array or comma-separated list"
            ))),
        }
    } else {
        Ok(json!(trimmed
            .split(',')
            .map(str::to_string)
            .collect::<Vec<_>>()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_surface_accepts_the_documented_flags() {
        let cli = Cli::new();
        let args = cli
            .parse([
                "--no-gtk-ui",
                "--no-audio-combiner",
                "--no-persist-latencies",
                "--config",
                "/tmp/x.json",
                "--reconnect",
                "-r",
                "--gtk-ui",
                "--no-gtk-ui",
            ])
            .unwrap();
        // last spelling wins for one dest, argparse-style
        assert_eq!(args.get("gtk_ui"), Some(&json!(false)));
        assert_eq!(args.get("audio_combiner"), Some(&json!(false)));
        assert_eq!(args.get("persist_latencies"), Some(&json!(false)));
        assert_eq!(args.get("config_file"), Some(&json!("/tmp/x.json")));
        assert_eq!(args.get("reconnect"), Some(&json!(true)));
    }

    #[test]
    fn store_true_flags_have_no_negation() {
        let cli = Cli::new();
        // --reconnect is store_true: --no-reconnect is NOT registered
        assert!(cli.parse(["--no-reconnect"]).is_err());
    }

    #[test]
    fn registry_flags_are_registered() {
        let cli = Cli::new();
        // legacy spelling (dest packetloss_adjust) and canonical
        // hierarchical spelling both parse
        let a = cli.parse(["--pl-enabled"]).unwrap();
        assert_eq!(a.get("packetloss_adjust"), Some(&json!(true)));
        let b = cli.parse(["--audio-packet-loss-enabled"]).unwrap();
        assert_eq!(b.get("audio_packet_loss_enabled"), Some(&json!(true)));
        let c = cli
            .parse(["--pl-enabled", "--audio-packet-loss-enabled=false"])
            .unwrap();
        assert_eq!(c.get("packetloss_adjust"), Some(&json!(true)));
        assert_eq!(c.get("audio_packet_loss_enabled"), Some(&json!(false)));
    }

    #[test]
    fn int_and_list_types_reject_bad_values() {
        let cli = Cli::new();
        let err = cli.parse(["--lat1", "abc"]).unwrap_err();
        assert!(err.0.contains("invalid int value"));
        let err = cli.parse(["--lat1"]).unwrap_err();
        assert!(err.0.contains("expected one argument"));
        let ok = cli.parse(["--lat1", "120"]).unwrap();
        assert_eq!(ok.get("lat1"), Some(&json!(120)));
    }

    #[test]
    fn wrapper_cmd_nargs_and_guard() {
        let cli = Cli::new();
        // argparse nargs='*': an option-like token (-oL) ends the list
        // and is itself an unrecognized-argument error (verified
        // differentially against the Python parser).
        assert!(cli
            .parse(["--wrapper-cmd", "stdbuf", "-oL", "--reconnect"])
            .is_err());
        let a = cli
            .parse(["--wrapper-cmd", "stdbuf", "--reconnect"])
            .unwrap();
        assert_eq!(a.get("wrapper_cmd"), Some(&json!(["stdbuf"])));
        assert_eq!(a.get("reconnect"), Some(&json!(true)));
        let b = cli.parse(["--wrapper-cmd"]).unwrap();
        assert_eq!(b.get("wrapper_cmd"), Some(&json!([])));
        // the empty-token guard lives in validate() (cli.py's __main__)
        let c = cli.parse(["--wrapper-cmd", ""]).unwrap();
        assert!(validate(&c).is_err());
        assert!(validate(&a).is_ok());
    }

    #[test]
    fn append_lists_accumulate() {
        let cli = Cli::new();
        let a = cli
            .parse(["--primary-device", "Left", "--primary-device", "Right"])
            .unwrap();
        assert_eq!(a.get("primary_devices"), Some(&json!(["Left", "Right"])));
    }

    #[test]
    fn every_registry_flag_round_trips() {
        // Smoke: every registered flag parses with a value of the
        // shape its REGISTERED kind expects (a hand-owned flag keeps
        // its argparse type even when the registry default is untyped).
        let cli = Cli::new();
        let registry = &asha_config::registry::REGISTRY;
        let mut checked = 0;
        for option in &registry.options {
            if option.cli_flag.is_empty() {
                continue;
            }
            let kind = cli
                .kind_of_flag(&option.cli_flag)
                .unwrap_or_else(|| kind_of(&option.default));
            let sample = cli
                .sample_choice(&option.cli_flag)
                .or_else(|| sample_for(kind));
            let argv: Vec<String> = match sample {
                Some(v) => vec![option.cli_flag.clone(), v],
                None => vec![option.cli_flag.clone()],
            };
            assert!(
                cli.parse(argv).is_ok(),
                "flag {} (kind {kind:?}) failed",
                option.cli_flag
            );
            checked += 1;
        }
        assert!(checked > 600, "expected the full catalog, got {checked}");
    }

    fn sample_for(kind: Kind) -> Option<String> {
        match kind {
            Kind::OptionalBool | Kind::StoreTrue => None,
            Kind::List => Some("[\"x\"]".to_string()),
            Kind::Int => Some("1".to_string()),
            Kind::Float => Some("1.5".to_string()),
            _ => Some("value".to_string()),
        }
    }

    #[test]
    fn normal_help_is_concise_and_advanced_help_keeps_every_flag() {
        let cli = Cli::new();
        let concise = cli.help();
        assert!(
            concise.lines().count() < 40,
            "normal help must stay concise"
        );
        assert!(concise.contains("--gtk-ui"));
        assert!(concise.contains("--manual-pairing"));
        assert!(concise.contains("--help-advanced"));
        assert!(!concise.contains("--audio-backend"));
        let advanced = cli.help_advanced();
        assert!(advanced.contains("--app-session-devices-primary-devices"));
        assert!(advanced.contains("--audio-backend"));
        assert!(advanced.contains("--manual-pairing"));
        // Every parsed spec is still listed in the advanced help.
        for spec in &cli.specs {
            assert!(
                advanced.contains(&spec.flag),
                "advanced help omitted {}",
                spec.flag
            );
        }
        assert_eq!(cli.parse(["--help"]).unwrap_err().0, "__help__");
        assert_eq!(
            cli.parse(["--help-advanced"]).unwrap_err().0,
            "__help_advanced__"
        );
    }
}
