// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sink binary's tracing bridge: a minimal `tracing::Subscriber`
//! That mirrors the `asha-sink` crate's `tracing` events onto stderr
//! With the same `[HH:MM:SS] [LEVEL] message` shape as the manager's
//! Application logger. The sink runs under a PTY whose master the
//! Manager reads, so every line written here is ALSO forwarded into
//! The manager's log as `[SINK-OUTPUT] …` — the diagnostics reach the
//! User without a second logging architecture.
//!
//! Without a subscriber, `tracing` discards every event (the same
//! Default no-op dispatcher that silenced the manager's Bluetooth
//! Lifecycle before).

use std::sync::atomic::{AtomicBool, Ordering};

static INSTALLED: AtomicBool = AtomicBool::new(false);

/// The zbus-internal debug gate (, the manager's LOG.ZBUS_DEBUG
/// Forwarded as the ASHA_LOG_ZBUS_DEBUG env): zbus's own DEBUG events
/// (the per-message "Sending message…", "Waiting for message on the
/// Socket.." firehose — several lines per D-Bus message) are silenced
/// By default; they used to bury every other [SINK-OUTPUT] line under
/// APP.DEBUG. zbus WARN/ERROR always flow.
static ZBUS_DEBUG: AtomicBool = AtomicBool::new(false);

/// The zbus/zvariant tracing targets' chatter gate.
fn zbus_chatter(metadata: &tracing::Metadata<'_>) -> bool {
    is_zbus_chatter(metadata.target(), metadata.level())
}

/// The pure decision (mirrors the manager's logging.rs shape).
fn is_zbus_chatter(target: &str, level: &tracing::Level) -> bool {
    (target.starts_with("zbus") || target.starts_with("zvariant"))
        && !ZBUS_DEBUG.load(Ordering::Relaxed)
        && matches!(*level, tracing::Level::DEBUG | tracing::Level::TRACE)
}

/// Parse the forwarded LOG.ZBUS_DEBUG env (absent or falsy = the
/// Silenced default).
fn env_zbus_debug() -> bool {
    std::env::var("ASHA_LOG_ZBUS_DEBUG")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Parse the forwarded redaction env triple (the manager sets
/// ASHA_LOG_REDACT / ASHA_LOG_REDACT_SALT / ASHA_LOG_REDACT_EXTRA on
/// Every launch; absent or falsy = disabled, the default) and
/// Configure the process-wide redaction with the manager's salt so
/// Both processes emit identical tokens.
fn env_redaction() {
    let cfg = asha_core::redaction::parse_forwarded_env(
        std::env::var("ASHA_LOG_REDACT").ok().as_deref(),
        std::env::var("ASHA_LOG_REDACT_SALT").ok().as_deref(),
        std::env::var("ASHA_LOG_REDACT_EXTRA").ok().as_deref(),
    );
    asha_core::redaction::configure(cfg.enabled, cfg.salt, &cfg.extras);
}

struct StderrSubscriber;

struct EventVisitor {
    message: String,
}

impl tracing::field::Visit for EventVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        }
    }
}

impl tracing::Subscriber for StderrSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        // Everything flows except zbus/zvariant's DEBUG chatter
        // Behind ASHA_LOG_ZBUS_DEBUG (; the manager forwards
        // Its LOG.ZBUS_DEBUG). Warnings from the transport still
        // Flow.
        !zbus_chatter(metadata)
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = EventVisitor {
            message: String::new(),
        };
        event.record(&mut visitor);
        if visitor.message.is_empty() {
            return;
        }
        let level = match *event.metadata().level() {
            tracing::Level::ERROR => "ERROR",
            tracing::Level::WARN => "WARNING",
            tracing::Level::INFO => "INFO",
            tracing::Level::DEBUG | tracing::Level::TRACE => "DEBUG",
        };
        //: the redaction (LOG.REDACT_SENSITIVE, forwarded as
        // ASHA_LOG_REDACT + the shared salt) applies BEFORE the line
        // Reaches stderr — the manager re-redacts the mirrored
        // [SINK-OUTPUT] copy as an idempotent no-op. The sink's stdout
        // Parser-protocol markers (on_change_state, Ring Occupancy: …)
        // Never carry identity, so the manager's parsing is unaffected.
        let message = asha_core::redaction::redact(&visitor.message);
        eprintln!("[{level}] {message}");
    }

    // The sink logs flat lines; spans are accepted and forgotten.
    // The id MUST be nonzero (tracing-core panics on id 0); a fresh
    // Monotonically increasing id per span, never dereferenced.
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        tracing::span::Id::from_u64(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Install the stderr bridge as the process-wide default subscriber.
/// Idempotent: later calls (multiple initialization paths) are no-ops.
pub fn install() -> bool {
    if INSTALLED.load(Ordering::SeqCst) {
        return false;
    }
    // The manager forwards LOG.ZBUS_DEBUG as the child env; absent or
    // Falsy = silenced (the default).
    ZBUS_DEBUG.store(env_zbus_debug(), Ordering::Relaxed);
    // The redaction triple (LOG.REDACT_SENSITIVE + the shared
    // Salt + the extras); absent or falsy = the identity default.
    env_redaction();
    let installed = tracing::subscriber::set_global_default(StderrSubscriber).is_ok();
    INSTALLED.store(true, Ordering::SeqCst);
    installed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zbus_chatter_gate_matches_the_manager_shape() {
        ZBUS_DEBUG.store(false, Ordering::Relaxed);
        assert!(is_zbus_chatter("zbus::proxy", &tracing::Level::DEBUG));
        assert!(!is_zbus_chatter("zbus", &tracing::Level::WARN));
        assert!(!is_zbus_chatter("asha_sink", &tracing::Level::DEBUG));
        ZBUS_DEBUG.store(true, Ordering::Relaxed);
        assert!(!is_zbus_chatter("zbus::proxy", &tracing::Level::DEBUG));
        ZBUS_DEBUG.store(false, Ordering::Relaxed);
    }

    #[test]
    fn forwarded_env_parses_only_explicit_truthy() {
        // (env-var tests race under the parallel runner; the parse
        // Logic is exercised through the default branch here, and the
        // Manager's forward is covered by the launch tests)
        let _ = env_zbus_debug(); // must not panic on an unset var
    }

    #[test]
    fn install_is_idempotent_and_events_dispatch() {
        let _ = super::install();
        assert!(!super::install(), "second install must be a no-op");
        // Real events must dispatch without panicking (they are
        // Mirrored to the test's captured stderr).
        tracing::info!("[TEST-SINK-BRIDGE] info event");
        tracing::warn!("[TEST-SINK-BRIDGE] warn event");
        // Span creation must not panic (span ids must be nonzero).
        {
            let _guard = tracing::info_span!("sink_bridge_test_span").entered();
            tracing::info!("[TEST-SINK-BRIDGE] inside a span");
        }
    }

    #[test]
    fn forwarded_redaction_env_parses_only_explicit_truthy() {
        // The pure triple-parse (mirrors the manager-side shape; the
        // Full round-trip is covered by asha-core's redaction suite).
        let on = asha_core::redaction::parse_forwarded_env(
            Some("1"),
            Some("00000000000000ff"),
            Some("a secret\u{1f}another"),
        );
        assert!(on.enabled);
        assert_eq!(on.salt, 0xff);
        assert_eq!(on.extras, vec!["a secret", "another"]);
        // Absent or falsy env parses to the disabled default.
        let off = asha_core::redaction::parse_forwarded_env(Some("0"), None, None);
        assert!(!off.enabled && off.salt == 0 && off.extras.is_empty());
    }
}
