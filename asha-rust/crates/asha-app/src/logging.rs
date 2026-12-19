// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Application logging — the port of `logger.py`'s production surface.
//!
//! Python: `logging.basicConfig` with the `LOG.FORMAT`
//! (`%(asctime)s [%(levelname)s] %(message)s`, date `%(H:%M:%S)s`,
//! LOCAL time) and the level from `APP.DEBUG`; `LazyLogger` colors each
//! Message by its color ROLE (`LOG.COLOR_*`, colorama `Fore` names,
//! Stripped for non-tty output).
//!
//! Rust: one global logger writing to stderr (and the configured
//! `LOG.FILE` when set), with the same `[HH:MM:SS] [LEVEL] message`
//! Layout, level filtering (`DEBUG` when `APP.DEBUG`, else `INFO`) and
//! Component tags. Colors are emitted only when stderr is a terminal
//! (colorama's autoreset + strip behavior for pipes). The 19
//! `LOG.COLOR_*` roles are configuration-driven (`ColorTable`): a
//! Message is colored by its component role when one matches
//! (`RECONN`, `ASHA`, `GATT`, …), else by its level role
//! (`INFO`/`WARN`/`ERR`/`DEBUG`).

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

pub const DEBUG: u8 = 0;
pub const INFO: u8 = 1;
pub const WARN: u8 = 2;
pub const ERROR: u8 = 3;

/// The 19 `LOG.COLOR_*` roles (defaults.py's LOG section).
pub const COLOR_ROLES: [&str; 19] = [
    "INFO",
    "WARN",
    "ERR",
    "DEBUG",
    "CONFIG",
    "ASHA",
    "GATT",
    "AUDIO",
    "RECONN",
    "DELAY",
    "GTK",
    "CONN_INFO",
    "CONN_SUCCESS",
    "CONN_ERROR",
    "CONN_WARNING",
    "DEV_PRIMARY",
    "DEV_SECONDARY",
    "DEV_DEVICE",
    "PKTLOSS",
];

fn default_color(role: &str) -> &'static str {
    // The registered LOG.COLOR_* defaults (defaults.py).
    match role {
        "INFO" | "CONN_SUCCESS" | "DEV_PRIMARY" => "GREEN",
        "WARN" | "CONN_WARNING" | "DEV_SECONDARY" | "PKTLOSS" => "YELLOW",
        "ERR" | "CONN_ERROR" => "RED",
        "DEBUG" | "GATT" | "DELAY" | "GTK" => "CYAN",
        "CONFIG" | "AUDIO" | "RECONN" => "MAGENTA",
        "ASHA" | "CONN_INFO" | "DEV_DEVICE" => "BLUE",
        _ => "",
    }
}

/// Colorama `Fore` names -> ANSI foreground codes.
fn ansi_code(name: &str) -> Option<&'static str> {
    Some(match name.trim().to_ascii_uppercase().as_str() {
        "BLACK" => "\x1b[30m",
        "RED" => "\x1b[31m",
        "GREEN" => "\x1b[32m",
        "YELLOW" => "\x1b[33m",
        "BLUE" => "\x1b[34m",
        "MAGENTA" => "\x1b[35m",
        "CYAN" => "\x1b[36m",
        "WHITE" => "\x1b[37m",
        "LIGHTBLACK_EX" => "\x1b[90m",
        "LIGHTRED_EX" => "\x1b[91m",
        "LIGHTGREEN_EX" => "\x1b[92m",
        "LIGHTYELLOW_EX" => "\x1b[93m",
        "LIGHTBLUE_EX" => "\x1b[94m",
        "LIGHTMAGENTA_EX" => "\x1b[95m",
        "LIGHTCYAN_EX" => "\x1b[96m",
        "LIGHTWHITE_EX" => "\x1b[97m",
        _ => return None,
    })
}

/// The resolved `LOG.COLOR_*` table (role -> colorama Fore name).
#[derive(Debug, Clone, Default)]
pub struct ColorTable {
    roles: HashMap<String, String>,
}

impl ColorTable {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        let mut roles = HashMap::new();
        for role in COLOR_ROLES {
            let key = format!("LOG.COLOR_{role}");
            // The resolver already falls back to the registered
            // Default; an EXPLICIT empty value is kept (it disables
            // The role's color, `ansi`'s empty-name rule).
            let name = resolver
                .get(&key, asha_config::TypeHint::Str, None, None, None)
                .as_str()
                .unwrap_or_default()
                .to_string();
            roles.insert(role.to_string(), name);
        }
        Self { roles }
    }

    /// The ANSI code for a role (its configured color, the registered
    /// Default, or None when the color name is unknown/disabled).
    pub fn ansi(&self, role: &str) -> Option<&'static str> {
        let name = self.roles.get(role).map(String::as_str);
        let name = match name {
            Some("") => return None, // explicitly disabled
            Some(n) => n,
            None => default_color(role),
        };
        ansi_code(name)
    }
}

struct LoggerState {
    level: u8,
    colors: bool,
    colors_table: ColorTable,
    file: Option<Mutex<std::fs::File>>,
}

static STATE: OnceLock<LoggerState> = OnceLock::new();

/// `localtime_r`'s broken-down time for one epoch instant.
fn local_hms(secs: i64) -> (i32, i32, i32) {
    // SAFETY: libc::tm is a POD struct of plain integers (valid at
    // all zero — no references/niches); `t` is a live local and
    // localtime_r WRITES only tm (re-entrant — no static state);
    // both borrows are valid, aligned, exclusive; result checked.
    let t = secs as libc::time_t;
    // SAFETY: see the detailed invariants above; this block holds.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: see the detailed invariants above; this block holds.
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    if ok {
        (tm.tm_hour, tm.tm_min, tm.tm_sec)
    } else {
        // Unreachable on POSIX hosts; UTC keeps the log line shaped.
        let day = secs.rem_euclid(86_400);
        (
            (day / 3600) as i32,
            ((day % 3600) / 60) as i32,
            (day % 60) as i32,
        )
    }
}

fn now_hms() -> String {
    // The Python formatter's LOCAL-time HH:MM:SS (`%(asctime)s` with
    // Datefmt %H:%M:%S; the previous Rust code printed UTC).
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (h, m, s) = local_hms(secs);
    format!("{h:02}:{m:02}:{s:02}")
}

fn level_tag(level: u8) -> &'static str {
    match level {
        DEBUG => "DEBUG",
        INFO => "INFO",
        WARN => "WARNING",
        _ => "ERROR",
    }
}

fn level_role(level: u8) -> &'static str {
    match level {
        DEBUG => "DEBUG",
        INFO => "INFO",
        WARN => "WARN",
        _ => "ERR",
    }
}

/// The zbus-internal debug gate (, `LOG.ZBUS_DEBUG`): zbus's
/// Own tracing events (the per-message "Sending message…", "Waiting
/// For message on the socket.." firehose — several lines per D-Bus
/// Message, from BOTH processes) are DEBUG-level. With APP.DEBUG=true
/// They used to bury every other line; they are now silenced unless
/// This gate is explicitly opened. zbus WARN/ERROR always flow (real
/// Transport failures matter).
static ZBUS_DEBUG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set the zbus-internal debug gate from `LOG.ZBUS_DEBUG`.
pub fn set_zbus_debug(enabled: bool) {
    ZBUS_DEBUG.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// The zbus/zvariant tracing targets' chatter gate (shared shape with
/// The sink's bridge): DEBUG/TRACE events from the transport crates
/// Are dropped unless the gate is open.
fn zbus_chatter(metadata: &tracing::Metadata<'_>) -> bool {
    is_zbus_chatter(metadata.target(), metadata.level())
}

/// The pure decision: is this (target, level) pair zbus-internal
/// Chatter that the LOG.ZBUS_DEBUG gate currently silences?
fn is_zbus_chatter(target: &str, level: &tracing::Level) -> bool {
    (target.starts_with("zbus") || target.starts_with("zvariant"))
        && !ZBUS_DEBUG.load(std::sync::atomic::Ordering::Relaxed)
        && matches!(*level, tracing::Level::DEBUG | tracing::Level::TRACE)
}

/// Initialize the global logger from the resolved configuration.
///
/// `debug` is `APP.DEBUG`; `log_file` is `LOG.FILE` (none by default);
/// `colors` is the resolved `LOG.COLOR_*` role table.
pub fn init(debug: bool, log_file: Option<&str>, colors: ColorTable) {
    let file = log_file.and_then(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
            .map(Mutex::new)
    });
    let _ = STATE.set(LoggerState {
        level: if debug { DEBUG } else { INFO },
        // SAFETY: isatty takes the fixed STDERR_FILENO constant (a
        // valid open descriptor for this process's lifetime) and
        // reads only the tty flag — no memory, no side effects.
        colors: unsafe { libc::isatty(libc::STDERR_FILENO) } == 1,
        colors_table: colors,
        file,
    });
}

fn state() -> &'static LoggerState {
    static DEFAULT: std::sync::OnceLock<LoggerState> = std::sync::OnceLock::new();
    STATE.get_or_init(|| {
        let _ = &DEFAULT;
        LoggerState {
            level: INFO,
            colors: false,
            colors_table: ColorTable::default(),
            file: None,
        }
    })
}

/// Whether the message should be logged (exposed for tests).
#[allow(dead_code)]
pub fn enabled(level: u8) -> bool {
    level >= state().level
}

pub fn log(level: u8, message: &str) {
    log_with(level, None, message);
}

/// One log line, colored by `role` when the table and the tty allow
/// It (`LazyLogger._log`'s `color_key`), else by the level role.
pub fn log_with(level: u8, role: Option<&str>, message: &str) {
    let st = state();
    if level < st.level {
        return;
    }
    //: the process-wide redaction (LOG.REDACT_SENSITIVE)
    // Rewrites device identities before the line reaches any
    // Destination — stderr, LOG.FILE and the mirrored [SINK-OUTPUT]
    // Lines all funnel through here. Identity when redaction is off.
    // i18n (the PO structure for logs): the SINGLE translation point
    // for every log line — looked up by the pre-redaction original
    // (the exact msgid the .pot extraction records). Lines with
    // runtime values (already `format!`ed at the call site) miss the
    // table and log in English — the documented policy in po/README:
    // translate the STATIC skeleton lines, keep dynamic diagnostics
    // English (identifiers, numbers and paths must never be
    // translated around).
    let translated = asha_i18n::t(message);
    let message: &str = translated.unwrap_or(message);
    let redacted = asha_core::redaction::redact(message);
    let message = redacted.as_str();
    let plain = format!("{} [{}] {}\n", now_hms(), level_tag(level), message);
    let line = if st.colors {
        let color_role = role
            .filter(|r| st.colors_table.ansi(r).is_some())
            .unwrap_or_else(|| level_role(level));
        match st.colors_table.ansi(color_role) {
            Some(code) => {
                let (ts, rest) = plain.split_once(' ').unwrap_or(("", plain.as_str()));
                format!("{ts} {code}{}\x1b[0m\n", rest.trim_end_matches('\n'))
            }
            None => plain.clone(),
        }
    } else {
        plain.clone()
    };
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Some(f) = &st.file {
        if let Ok(mut fh) = f.lock() {
            let _ = fh.write_all(plain.as_bytes());
        }
    }
}

/// The component logger (`LazyLogger("ASHA", config)`): one tagged
/// Prefix per subsystem, mirroring the Python `[WIRING]`-style tags;
/// The component's `LOG.COLOR_*` role colors its messages when one is
/// Registered for the tag.
#[derive(Clone, Copy)]
pub struct Logger {
    tag: &'static str,
    role: Option<&'static str>,
}

impl Logger {
    pub fn new(tag: &'static str) -> Self {
        let role = COLOR_ROLES
            .iter()
            .find(|r| **r == tag)
            .copied()
            .or_else(|| {
                // A dashed tag like "ASHA-CONTROL" resolves to its
                // Leading segment's role (ASHA), like the Python
                // Component loggers named after their roles.
                let head = tag.split('-').next().unwrap_or(tag);
                COLOR_ROLES.iter().find(|r| **r == head).copied()
            });
        Self { tag, role }
    }

    fn fmt(&self, message: &str) -> String {
        format!("[{}] {}", self.tag, message)
    }

    pub fn debug(&self, message: &str) {
        log_with(DEBUG, self.role, &self.fmt(message));
    }

    pub fn info(&self, message: &str) {
        log_with(INFO, self.role, &self.fmt(message));
    }

    pub fn warn(&self, message: &str) {
        log_with(WARN, self.role, &self.fmt(message));
    }

    pub fn error(&self, message: &str) {
        log_with(ERROR, self.role, &self.fmt(message));
    }
}

/// The redaction settings resolved from the configuration
/// (`LOG.REDACT_SENSITIVE` + `LOG.REDACT_EXTRA`): consumed by the
/// Bootstrap right after `init`, before any device identity can be
/// Logged (see `asha_core::redaction::configure`).
#[derive(Debug, Clone, Default)]
pub struct RedactionSettings {
    pub enabled: bool,
    pub extra: Vec<String>,
}

/// Extract `(APP.DEBUG, LOG.FILE, LOG.COLOR_*, redaction)` from a
/// Resolved config.
pub fn settings_from(
    resolver: &asha_config::ConfigResolver,
) -> (bool, Option<String>, ColorTable, RedactionSettings) {
    let debug = resolver
        .get("APP.DEBUG", asha_config::TypeHint::Bool, None, None, None)
        .as_bool()
        .unwrap_or(false);
    let file = resolver
        .get("LOG.FILE", asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .map(str::to_string);
    let redaction = RedactionSettings {
        enabled: resolver
            .get(
                "LOG.REDACT_SENSITIVE",
                asha_config::TypeHint::Bool,
                None,
                None,
                None,
            )
            .as_bool()
            .unwrap_or(false),
        extra: resolver
            .get(
                "LOG.REDACT_EXTRA",
                asha_config::TypeHint::List,
                None,
                None,
                None,
            )
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    };
    (debug, file, ColorTable::from_resolver(resolver), redaction)
}

// ---------------------------------------------------------------------------
// The tracing bridge
//
// The native crates (`asha-bluetooth`, `asha-core`, `asha-gui`,
// `asha-protocol`, `asha-sink`) emit their diagnostics through
// `tracing::{info,warn,error,debug}!` — 100+ event sites covering the
// Entire Bluetooth lifecycle (startup, adapter power, agent
// Registration, discovery, device classification, connection
// Dispatch). Without a global subscriber every one of those events is
// Silently discarded by tracing's default no-op dispatcher, which is
// Exactly why a real system showed no Bluetooth activity: the events
// Fired, nothing printed them.
//
// The bridge is a hand-rolled minimal `tracing::Subscriber` (no
// `tracing-subscriber` dependency, no second logging architecture):
// Every event is forwarded to this module's `log_with`, preserving the
// Existing timestamp format, level filtering (`APP.DEBUG`), colors and
// Destinations (stderr + optional `LOG.FILE`). Messages pass through
// Verbatim — the crates already embed their `[BT-*]`/`[MANAGER]`
// Prefixes, so the output reads `HH:MM:SS [INFO] [BT-STARTUP] …` like
// The Python implementation's startup logs.
// ---------------------------------------------------------------------------

/// Whether the tracing bridge has been installed (installed exactly
/// Once per process; later calls are no-ops so multiple runtime
/// Initialization paths cannot clobber or duplicate it).
static TRACING_BRIDGE_INSTALLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The message visitor: extracts the event's `message` field (the
/// Formatted text of `info!("…")`) plus any extra str fields appended
/// By `info!(field = value, "…")`-style calls.
struct EventVisitor {
    message: String,
    extras: Vec<String>,
}

impl tracing::field::Visit for EventVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            // `info!("x {y}")` records a `format_args!` value whose
            // Debug output is the formatted text itself (unquoted).
            self.message = format!("{value:?}");
        } else {
            self.extras.push(format!("{}={value:?}", field.name()));
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.extras.push(format!("{}={value}", field.name()));
        }
    }
}

/// Map a `tracing::Level` onto the logger's level constants.
fn tracing_level_to_u8(level: &tracing::Level) -> u8 {
    match *level {
        tracing::Level::ERROR => ERROR,
        tracing::Level::WARN => WARN,
        tracing::Level::INFO => INFO,
        // The application logger has no TRACE level; TRACE events
        // Surface as DEBUG rather than being discarded.
        tracing::Level::DEBUG | tracing::Level::TRACE => DEBUG,
    }
}

/// The subscriber: forwards every enabled event to `log_with`.
struct AppLogSubscriber;

impl tracing::Subscriber for AppLogSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        // Level filtering happens in `log_with` against the
        // Application's configured level (APP.DEBUG) — the subscriber
        // Itself must not drop events, or warnings could be silently
        // Discarded whenever a stricter tracing filter was assumed.
        // The one deliberate exception : zbus/zvariant's own
        // DEBUG chatter behind LOG.ZBUS_DEBUG (default silenced) —
        // Warnings from the transport still flow.
        !zbus_chatter(metadata)
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = EventVisitor {
            message: String::new(),
            extras: Vec::new(),
        };
        event.record(&mut visitor);
        if visitor.message.is_empty() && visitor.extras.is_empty() {
            return;
        }
        let mut message = visitor.message;
        if !visitor.extras.is_empty() {
            // Structured fields ride along after the text, space
            // Separated (`field=value`), never silently dropped.
            if !message.is_empty() {
                message.push(' ');
            }
            message.push_str(&visitor.extras.join(" "));
        }
        log_with(
            tracing_level_to_u8(event.metadata().level()),
            None,
            &message,
        );
    }

    // The application logger has no span concept (the Python
    // Implementation logged flat lines); spans are accepted and
    // Forgotten so `info!` events inside `span!` scopes still flow.
    // The id MUST be nonzero (tracing-core panics on id 0); a fresh
    // Monotonically increasing id per span, never dereferenced.
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        tracing::span::Id::from_u64(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Install the tracing→logger bridge as the process-wide default
/// Subscriber. Idempotent: the first call installs, later calls (from
/// Any runtime initialization path) are no-ops. Returns whether this
/// Call performed the installation.
pub fn install_tracing_bridge() -> bool {
    if TRACING_BRIDGE_INSTALLED.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    // Set_global_default fails only when a default is already set
    // (ours or a test's); either way the events already have a
    // Destination — never panic, never install a duplicate.
    let installed = tracing::subscriber::set_global_default(AppLogSubscriber).is_ok();
    TRACING_BRIDGE_INSTALLED.store(true, std::sync::atomic::Ordering::SeqCst);
    installed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zbus_chatter_gate_silences_transport_debug_by_default() {
        // LOG.ZBUS_DEBUG default: zbus/zvariant DEBUG/TRACE silenced
        // (the per-message firehose), everything else — including
        // Zbus WARN — flows.
        set_zbus_debug(false);
        assert!(is_zbus_chatter("zbus::conn", &tracing::Level::DEBUG));
        assert!(is_zbus_chatter("zvariant", &tracing::Level::TRACE));
        assert!(!is_zbus_chatter("zbus", &tracing::Level::WARN));
        assert!(!is_zbus_chatter("asha_app::device", &tracing::Level::DEBUG));

        // Opened: nothing is chatter.
        set_zbus_debug(true);
        assert!(!is_zbus_chatter("zbus::conn", &tracing::Level::DEBUG));
        set_zbus_debug(false);
    }

    fn resolver_from(file: serde_json::Value) -> ColorTable {
        let loader = asha_config::loader::ConfigLoader::new(
            None,
            None,
            Some(file.as_object().cloned().unwrap_or_default()),
            None,
        )
        .unwrap();
        ColorTable::from_resolver(&asha_config::resolver::ConfigResolver::new(loader))
    }

    #[test]
    fn level_filtering() {
        assert!(enabled(ERROR));
        assert!(enabled(WARN));
        assert!(enabled(INFO));
    }

    #[test]
    fn all_nineteen_roles_resolve_to_ansi_codes_from_the_defaults() {
        let table = resolver_from(serde_json::json!({}));
        for role in COLOR_ROLES {
            assert!(
                table.ansi(role).is_some(),
                "role {role} must resolve its default color"
            );
        }
        // Spot-check the registered defaults.
        assert_eq!(table.ansi("INFO"), Some("\x1b[32m"));
        assert_eq!(table.ansi("ERR"), Some("\x1b[31m"));
        assert_eq!(table.ansi("RECONN"), Some("\x1b[35m"));
        assert_eq!(table.ansi("DEV_SECONDARY"), Some("\x1b[33m"));
    }

    #[test]
    fn custom_and_disabled_colors() {
        // The canonical registered spelling (LOG.* is an alias of
        // LOGGING.OUTPUT.*).
        let table = resolver_from(serde_json::json!({
            "LOGGING": {
                "OUTPUT": {
                    "COLOR_RECONN": "LIGHTMAGENTA_EX",
                    "COLOR_GTK": "NOT_A_COLOR",
                    "COLOR_AUDIO": ""
                }
            }
        }));
        assert_eq!(table.ansi("RECONN"), Some("\x1b[95m"));
        // An unknown colorama name disables the color (never panics).
        assert_eq!(table.ansi("GTK"), None);
        // An explicit empty value disables the color.
        assert_eq!(table.ansi("AUDIO"), None);
    }

    #[test]
    fn component_loggers_resolve_their_roles() {
        assert_eq!(Logger::new("RECONN").role, Some("RECONN"));
        assert_eq!(Logger::new("ASHA-CONTROL").role, Some("ASHA"));
        assert_eq!(Logger::new("WIRING").role, None);
    }

    #[test]
    fn redaction_settings_resolve_from_both_spellings() {
        // The canonical registered spelling (LOGGING.OUTPUT.*).
        let loader = asha_config::loader::ConfigLoader::new(
            None,
            None,
            Some(
                serde_json::json!({
                    "LOGGING": {
                        "OUTPUT": {
                            "REDACT_SENSITIVE": true,
                            "REDACT_EXTRA": ["a hostname", "a person"]
                        }
                    }
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            ),
            None,
        )
        .unwrap();
        let (.., redaction) = settings_from(&asha_config::resolver::ConfigResolver::new(loader));
        assert!(redaction.enabled);
        assert_eq!(redaction.extra, vec!["a hostname", "a person"]);

        // The short LOG.* alias and the disabled default.
        let loader = asha_config::loader::ConfigLoader::new(
            None,
            None,
            Some(
                serde_json::json!({
                    "LOG": {
                        "REDACT_SENSITIVE": false,
                        "REDACT_EXTRA": []
                    }
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            ),
            None,
        )
        .unwrap();
        let (.., redaction) = settings_from(&asha_config::resolver::ConfigResolver::new(loader));
        assert!(!redaction.enabled);
        assert!(redaction.extra.is_empty());
    }

    extern "C" {
        fn tzset();
    }

    /// Serializes TZ mutation within this test binary and restores the
    /// previous TZ and libc timezone state on drop (including panic unwind).
    struct TzGuard {
        _serial: std::sync::MutexGuard<'static, ()>,
        saved: Option<std::ffi::OsString>,
    }

    impl TzGuard {
        fn set(value: &str) -> Self {
            static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let serial = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let saved = std::env::var_os("TZ");
            std::env::set_var("TZ", value);
            // SAFETY: tzset only re-reads the TZ environment into libc's
            // per-process timezone state; it touches no Rust-owned memory.
            unsafe { tzset() };
            Self {
                _serial: serial,
                saved,
            }
        }
    }

    impl Drop for TzGuard {
        fn drop(&mut self) {
            match self.saved.take() {
                Some(value) => std::env::set_var("TZ", value),
                None => std::env::remove_var("TZ"),
            }
            // SAFETY: same as TzGuard::set: pure libc timezone re-read,
            // no Rust-owned memory involved.
            unsafe { tzset() };
        }
    }

    #[test]
    fn local_time_honors_the_timezone() {
        // Epoch (1970-01-01T00:00Z) under a fixed POSIX TZ: "UTC-2"
        // Means UTC+2 (POSIX sign inversion) -> 02:00:00. tzset is
        // Not exposed by the libc crate; declared above.
        let _tz = TzGuard::set("UTC-2");
        let (h, m, s) = local_hms(0);
        assert_eq!((h, m, s), (2, 0, 0));
    }

    #[test]
    fn tracing_levels_map_onto_logger_levels() {
        assert_eq!(tracing_level_to_u8(&tracing::Level::ERROR), ERROR);
        assert_eq!(tracing_level_to_u8(&tracing::Level::WARN), WARN);
        assert_eq!(tracing_level_to_u8(&tracing::Level::INFO), INFO);
        assert_eq!(tracing_level_to_u8(&tracing::Level::DEBUG), DEBUG);
        assert_eq!(tracing_level_to_u8(&tracing::Level::TRACE), DEBUG);
    }

    #[test]
    fn bridge_install_is_idempotent() {
        // First call installs; subsequent calls are no-ops (multiple
        // Runtime initialization paths must not duplicate events).
        let first = install_tracing_bridge();
        let second = install_tracing_bridge();
        let third = install_tracing_bridge();
        assert!(!second, "second install must be a no-op");
        assert!(!third, "third install must be a no-op");
        // Real events — plain and with structured fields — must reach
        // The (possibly just-installed) dispatcher without panicking.
        // The message/field extraction itself is verified end-to-end:
        // The mock-BlueZ startup test asserts the [BT-STARTUP] /
        // [BT-DISCOVERY] lines this bridge produces in the
        // Application's captured output.
        tracing::info!("[TEST-BRIDGE] event dispatched");
        tracing::warn!(path = "/org/bluez/hci0", "[TEST-BRIDGE] structured");
        tracing::debug!("[TEST-BRIDGE] debug passthrough");
        // Span creation and entry must not panic (regression: the
        // First bridge draft returned span id 0, which tracing-core
        // Rejects at runtime — zbus/tokio internals create spans).
        {
            let _guard = tracing::info_span!("bridge_test_span").entered();
            tracing::info!("[TEST-BRIDGE] inside a span");
        }
        let _ = first;
    }
}
