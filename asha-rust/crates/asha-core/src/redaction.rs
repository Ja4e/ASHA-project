// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Log redaction: censor device identities in log output.
//!
//! `LOG.REDACT_SENSITIVE=true` replaces every device-identifying value
//! in a log line with a stable pseudonym token, so a log can be shared
//! without leaking which hearing aids (and which host) it came from:
//!
//! * MAC addresses — both spellings that appear in this system: the
//!   colon form (`AA:BB:CC:DD:EE:11`) and the BlueZ object-path form
//!   (`dev_AA_BB_CC_DD_EE_11`). Both spellings of the same address
//!   map to the SAME token, so a line stays correlatable.
//! * GATT UUIDs — the canonical 8-4-4-4-12 hex form.
//! * Registered free text — device names/aliases (registered at the
//!   source: `BluezDevice::from_managed` runs before any line that
//!   carries the name can be logged), the sink's PipeWire node labels,
//!   and the user's `LOG.REDACT_EXTRA` strings.
//! * The user's home directory — `/home/<user>/...` becomes `~/...`.
//!
//! Tokens are `[mac-a1b2c3]` / `[uuid-d4e5f6]` / `[name-98f0a1]`: a
//! Six-hex-digit keyed hash (FNV-1a over the value mixed with a
//! Per-run salt). Same value → same token within and across the
//! Manager and sink processes (the manager forwards its salt to the
//! Sink child as `ASHA_LOG_REDACT_SALT`), so "the aid at
//! `[mac-9f3a2c]`" still reads as one device through a whole log.
//! The salt itself is never logged; without it the tokens cannot be
//! Inverted to the real values. Tokens contain no separators the
//! Structural patterns match, so redaction is idempotent (the
//! Manager re-redacts the sink's already-redacted mirrored lines as
//! A no-op).
//!
//! What is deliberately NOT redacted: log timestamps (`02:07:56` is
//! Three groups, a MAC is six — never confused), the parser protocol
//! Markers on the sink's stdout (`on_change_state`, `Ring Occupancy:`,
//! `PAUSED` … — none carry identity), request counters and adapter
//! Paths (`/org/bluez/hci0`). Free-text registration has a minimum
//! Length of [`MIN_REGISTERED_LEN`] characters: hearing aids commonly
//! Alias to `L`/`R`, and replacing single letters would wreck log
//! Readability while leaking nothing identifying.

use std::sync::LazyLock;
use std::sync::Mutex;

use regex::Regex;

/// Free-text values shorter than this are not registered (the `L`/`R`
/// Aid-alias case: a one-letter replacement corrupts every line it
/// Touches and identifies nobody).
pub const MIN_REGISTERED_LEN: usize = 4;

/// One redaction configuration plus its registered value set. The
/// Pure engine; the process-wide [`configure`]/[`register`]/[`redact`]
/// API below wraps a single global instance.
pub struct Redactor {
    enabled: bool,
    salt: u64,
    /// Registered free-text values, longest first (so "Aid Left"
    /// Wins over "Aid" when both are registered).
    registered: Vec<String>,
    /// The user's home directory, replaced with `~` at word boundary.
    home: Option<String>,
}

impl Redactor {
    /// A disabled redactor (everything passes through unchanged).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            salt: 0,
            registered: Vec::new(),
            home: None,
        }
    }

    /// A fresh enabled redactor with an explicit salt (0 = the
    /// Deterministic test salt).
    pub fn new(enabled: bool, salt: u64) -> Self {
        Self {
            enabled,
            salt,
            registered: Vec::new(),
            home: None,
        }
    }

    pub fn set_home(&mut self, home: Option<&str>) {
        // "/" or "" would match everything; keep a real prefix only.
        self.home = home
            .filter(|h| h.len() >= 2 && *h != "/")
            .map(str::to_string);
    }

    /// Register one free-text sensitive value. Values shorter than
    /// [`MIN_REGISTERED_LEN`] are ignored (see the module docs).
    pub fn register(&mut self, value: &str) {
        let value = value.trim();
        if value.len() < MIN_REGISTERED_LEN || self.registered.iter().any(|v| v == value) {
            return;
        }
        self.registered.push(value.to_string());
        // Longest first: a longer registered phrase must win over a
        // Shorter one that is its prefix/suffix.
        self.registered.sort_by_key(|v| std::cmp::Reverse(v.len()));
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn salt(&self) -> u64 {
        self.salt
    }

    /// Redact one log line. Disabled (or unconfigured) → the input
    /// Unchanged; the caller's `format!` allocations are all that
    /// Happen in the default configuration.
    pub fn redact(&self, text: &str) -> String {
        if !self.enabled {
            return text.to_string();
        }
        let mut out = match &self.home {
            Some(home) => replace_home(text, home),
            None => text.to_string(),
        };
        out = STRUCTURAL
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let m = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
                let (kind, normalized) = if m.contains(':') {
                    ("mac", m.to_ascii_lowercase())
                } else if m.to_ascii_lowercase().starts_with("dev_") {
                    // Dev_AA_BB_CC_DD_EE_11: normalize to the bare hex
                    // Digits so both spellings of one address share a
                    // Token.
                    let hex: String = m
                        .to_ascii_lowercase()
                        .trim_start_matches("dev_")
                        .chars()
                        .filter(|c| *c != '_')
                        .collect();
                    ("mac", format!("mac:{hex}"))
                } else {
                    ("uuid", m.to_ascii_lowercase())
                };
                let normalized = if kind == "mac" && !normalized.starts_with("mac:") {
                    format!("mac:{}", normalized.replace(':', ""))
                } else {
                    normalized
                };
                token(kind, &normalized, self.salt)
            })
            .into_owned();
        for value in &self.registered {
            if out.contains(value.as_str()) {
                out = out.replace(
                    value.as_str(),
                    &token("name", &value.to_ascii_lowercase(), self.salt),
                );
            }
        }
        out
    }
}

/// The structural patterns, one alternation so a single pass covers a
/// Line: the `dev_`-path MAC form FIRST (its alternative must consume
/// The whole path before the colon form could try a mid-path start),
/// Then the colon MAC form, then the canonical UUID form. Word
/// Boundaries keep timestamps (`02:07:56` — three groups, not six)
/// And ordinary hex text out of the match set.
// INVARIANT: the pattern is a fixed compile-time literal (the redaction
// tests exercise every branch); Regex::new cannot fail at runtime.
#[allow(clippy::expect_used)]
static STRUCTURAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\bdev_[0-9a-f]{2}(?:_[0-9a-f]{2}){5}\b",
        r"|\b[0-9a-f]{2}(?::[0-9a-f]{2}){5}\b",
        r"|\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
    ))
    .expect("the redaction patterns compile")
});

/// The pseudonym token for one normalized value under one salt:
/// `[<kind>-xxxxxx]` from a salted FNV-1a of the normalized bytes.
fn token(kind: &str, normalized: &str, salt: u64) -> String {
    let mut h = salt ^ 0xcbf2_9ce4_8422_2325_u64;
    for byte in normalized.as_bytes() {
        h ^= u64::from(*byte);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("[{kind}-{:06x}]", h & 0x00ff_ffff)
}

/// Replace `home` with `~`, only at a path-segment boundary
/// (`/home/z` matches in `/home/z/x` and at end of string, but not
/// Inside `/home/zoe/x`).
fn replace_home(text: &str, home: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find(home) {
        let after = &rest[idx + home.len()..];
        let at_boundary = after.is_empty() || after.starts_with('/');
        out.push_str(&rest[..idx]);
        if at_boundary {
            out.push('~');
            rest = after;
        } else {
            // A longer path merely prefix-matches: keep it verbatim
            // And continue scanning after the occurrence.
            out.push_str(home);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// The process-wide instance
// ---------------------------------------------------------------------------

/// Everything the manager's launcher needs to forward to the sink
/// Child so both processes redact identically.
#[derive(Debug, Clone, Default)]
pub struct ForwardedConfig {
    pub enabled: bool,
    pub salt: u64,
    /// The `LOG.REDACT_EXTRA` values (re-joined by the launcher with
    /// The unit separator; see `parse_extra_env`).
    pub extras: Vec<String>,
}

/// The unit separator for the `ASHA_LOG_REDACT_EXTRA` env value: a
/// Control character that never occurs in a configuration string.
pub const EXTRA_ENV_SEP: char = '\u{1f}';

/// Join the extras for the env forward (the inverse of the split in
/// [`parse_forwarded_env`]).
pub fn join_extras(extras: &[String]) -> String {
    extras.join(EXTRA_ENV_SEP.to_string().as_str())
}

static GLOBAL: LazyLock<Mutex<Redactor>> = LazyLock::new(|| Mutex::new(Redactor::disabled()));

/// Extra strings registered through [`configure`] (kept separately so
/// The launcher can forward exactly the configured set, not the
/// Runtime-registered device names).
static GLOBAL_EXTRAS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Configure the process-wide redaction. Called once at startup,
/// Before any line that could carry a device identity is logged; the
/// Home directory is picked up from `HOME`.
pub fn configure(enabled: bool, salt: u64, extra: &[String]) {
    let mut r = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut redactor = Redactor::new(enabled, salt);
    redactor.set_home(std::env::var("HOME").ok().as_deref());
    for value in extra {
        redactor.register(value);
    }
    *r = redactor;
    *GLOBAL_EXTRAS.lock().unwrap_or_else(|e| e.into_inner()) = extra.to_vec();
}

/// The configuration the sink child re-reads from its environment
/// (`ASHA_LOG_REDACT`, `ASHA_LOG_REDACT_SALT`, `ASHA_LOG_REDACT_EXTRA`).
pub fn forwarded_config() -> ForwardedConfig {
    let r = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    ForwardedConfig {
        enabled: r.is_enabled(),
        salt: r.salt(),
        extras: GLOBAL_EXTRAS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    }
}

/// Parse the forwarded env triple back into a [`ForwardedConfig`]
/// (absent or falsy `ASHA_LOG_REDACT` → disabled, the default).
pub fn parse_forwarded_env(
    enabled: Option<&str>,
    salt: Option<&str>,
    extra: Option<&str>,
) -> ForwardedConfig {
    let enabled = enabled
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let salt = salt
        .and_then(|v| u64::from_str_radix(v, 16).ok())
        .unwrap_or(0);
    let extras = extra
        .map(|v| {
            v.split(EXTRA_ENV_SEP)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    ForwardedConfig {
        enabled,
        salt,
        extras,
    }
}

/// Register one free-text sensitive value at its source (a device
/// Name read off BlueZ, a PipeWire node label). A no-op unless
/// Redaction was configured on — the default path never pays for it.
pub fn register(value: &str) {
    let mut r = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    if r.is_enabled() {
        r.register(value);
    }
}

/// Redact one log line through the process-wide instance (identity
/// When redaction is off).
pub fn redact(text: &str) -> String {
    GLOBAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .redact(text)
}

/// Whether the process-wide redaction is on.
pub fn enabled() -> bool {
    GLOBAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_enabled()
}

/// A fresh per-run salt: 8 bytes off `/dev/urandom` (an EXACT read —
/// The device never ends, so a slurping read would run forever),
/// Falling back to nanoseconds-xor-pid if the read fails. Never
/// Logged, never configured — only forwarded to the sink child.
pub fn generate_salt() -> u64 {
    use std::io::Read;
    let salt = std::fs::File::open("/dev/urandom").and_then(|mut f| {
        let mut buf = [0u8; 8];
        f.read_exact(&mut buf)?;
        Ok(u64::from_le_bytes(buf))
    });
    if let Ok(salt) = salt {
        return salt;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    // SAFETY: getpid has no preconditions, no pointers and no
    // failure mode (the value is a valid kernel pid); the result is
    // only mixed into a salt — even a hypothetical wrong value
    // could not violate memory safety, only change the token.
    nanos ^ ((unsafe { libc::getpid() } as u64) << 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = "AA:BB:CC:DD:EE:11";
    const UUID: &str = "f0d4de7e-4a88-476c-9d9f-1937b0996cc0";

    #[test]
    fn disabled_redactor_is_identity() {
        let r = Redactor::disabled();
        let line = format!("side {MAC} uuid={UUID} name=Example Hearing Aid");
        assert_eq!(r.redact(&line), line);
    }

    #[test]
    fn colon_mac_redacted_with_stable_token() {
        let r = Redactor::new(true, 0);
        let out = r.redact(&format!("side {MAC}: AudioStatus"));
        assert!(!out.contains(MAC), "the MAC must not survive: {out}");
        assert!(out.starts_with("side [mac-"), "token shape: {out}");
        // Determinism: same value, same token.
        assert_eq!(out, r.redact(&format!("side {MAC}: AudioStatus")));
        // Case-insensitive: a lower-case spelling shares the token.
        let lower = r.redact("side aa:bb:cc:dd:ee:11: AudioStatus");
        assert_eq!(out, lower);
    }

    #[test]
    fn object_path_and_colon_forms_share_one_token() {
        let r = Redactor::new(true, 0);
        let colon = r.redact(MAC);
        let path = r.redact("removing /org/bluez/hci0/dev_AA_BB_CC_DD_EE_11 now");
        assert!(
            path.contains(&colon),
            "both spellings must map to the same token: {path} vs {colon}"
        );
        assert!(!path.contains("dev_60"), "the path MAC must not survive");
    }

    #[test]
    fn uuid_redacted() {
        let r = Redactor::new(true, 0);
        let out = r.redact(&format!("write {UUID} on {MAC} confirmed"));
        assert!(!out.contains(UUID));
        assert!(out.contains("[uuid-"), "token shape: {out}");
        assert!(out.contains("[mac-"), "token shape: {out}");
    }

    #[test]
    fn timestamps_and_ring_lines_survive() {
        let r = Redactor::new(true, 0);
        // Three groups, not six: a timestamp is never a MAC.
        let line = "02:07:56 [DEBUG] Ring Occupancy: 3 High: 5 Ring Dropped: 5 Total: 9 \
                    Silence: 0 Total: 12 elapsed=0.059828s";
        assert_eq!(r.redact(line), line);
        // Ordinary hex-ish text is untouched.
        assert_eq!(r.redact("S16P 16000 Hz a7f00b"), "S16P 16000 Hz a7f00b");
    }

    #[test]
    fn registered_names_redacted_longest_first() {
        let mut r = Redactor::new(true, 0);
        r.register("Example Hearing Aid");
        r.register("Example Hearing Aid L");
        let out = r.redact("stop to Example Hearing Aid L: Confirmed after 1 attempt(s)");
        assert!(
            !out.contains("AudioStream"),
            "the name must not survive: {out}"
        );
        assert!(out.contains("stop to [name-"), "token shape: {out}");
        assert_eq!(out.matches("[name-").count(), 1, "one token, not two");
        // The shorter registered value still redacts on its own.
        let out2 = r.redact("connected to Example Hearing Aid");
        assert!(!out2.contains("AudioStream"));
    }

    #[test]
    fn short_values_are_never_registered() {
        let mut r = Redactor::new(true, 0);
        r.register("L");
        r.register("R");
        r.register("abc");
        let line = "sides L and R (abc) streaming";
        assert_eq!(r.redact(line), line);
        // Exactly at the minimum: registered.
        r.register("Left");
        assert_ne!(r.redact("Left aid"), "Left aid");
    }

    #[test]
    fn home_directory_becomes_tilde_at_boundaries() {
        let mut r = Redactor::new(true, 0);
        r.set_home(Some("/home/z"));
        assert_eq!(
            r.redact("config /home/z/.config/asha_manager/config.json"),
            "config ~/.config/asha_manager/config.json"
        );
        assert_eq!(r.redact("state at /home/z"), "state at ~");
        // A longer path that merely prefix-matches is untouched.
        assert_eq!(r.redact("other user /home/zoe/x"), "other user /home/zoe/x");
    }

    #[test]
    fn tokens_differ_across_salts_and_kinds() {
        let a = Redactor::new(true, 0);
        let b = Redactor::new(true, 0xdead_beef);
        assert_ne!(a.redact(MAC), b.redact(MAC));
        // A UUID that begins with the MAC's leading hex digits still
        // Gets its own kind token (the shapes cannot be confused).
        let r = Redactor::new(true, 0);
        let uuid_like = format!("{}-4a88-476c-9d9f-1937b0996cc0", &MAC.replace(':', "")[..8]);
        let out = r.redact(&uuid_like);
        assert!(out.contains("[uuid-") && !out.contains("[mac-"), "{out}");
        // And it is distinct from the token the same digits earn as a
        // MAC (kind is part of the hash input).
        assert_ne!(out, r.redact(MAC));
    }

    #[test]
    fn redaction_is_idempotent() {
        let mut r = Redactor::new(true, 7);
        r.register("Example Hearing Aid");
        let line = format!("write {UUID} on {MAC} to Example Hearing Aid confirmed");
        let once = r.redact(&line);
        assert_eq!(r.redact(&once), once, "tokens must not re-redact");
    }

    #[test]
    fn the_field_report_line_redacts_cleanly() {
        // The line that motivated the feature (a real GATT-OUTCOME
        // Line from the 02:07 run), with the name registered as the
        // Manager would have it.
        let mut r = Redactor::new(true, 0);
        r.register("Example Hearing Aid");
        let line = "02:07:57 [INFO] [ASHA-CONTROL] stop to Example Hearing Aid: Confirmed \
                    after 1 attempt(s) (side AA:BB:CC:DD:EE:11, uuid=f0d4de7e-4a88-476c-9d9f-1937b0996cc0)";
        let out = r.redact(line);
        assert!(!out.contains(MAC));
        assert!(!out.contains(UUID));
        assert!(!out.contains("AudioStream"));
        assert!(out.contains("[mac-") && out.contains("[uuid-") && out.contains("[name-"));
        // The parser-relevant text survives verbatim.
        assert!(out.contains("stop to"));
        assert!(out.contains("Confirmed after 1 attempt(s)"));
    }

    #[test]
    fn forwarded_env_round_trips() {
        let cfg = ForwardedConfig {
            enabled: true,
            salt: 0x1234_5678_9abc_def0,
            extras: vec!["first secret".to_string(), "second".to_string()],
        };
        let joined = join_extras(&cfg.extras);
        let parsed =
            parse_forwarded_env(Some("1"), Some("123456789abcdef0"), Some(joined.as_str()));
        assert!(parsed.enabled);
        assert_eq!(parsed.salt, cfg.salt);
        assert_eq!(parsed.extras, cfg.extras);
        // Absent env → disabled defaults.
        let off = parse_forwarded_env(None, None, None);
        assert!(!off.enabled && off.salt == 0 && off.extras.is_empty());
        // Falsy or garbage env → disabled / salt 0, never a panic.
        let falsy = parse_forwarded_env(Some("0"), Some("not-hex"), None);
        assert!(!falsy.enabled && falsy.salt == 0);
    }

    #[test]
    fn global_configure_register_redact() {
        configure(false, 0, &[]);
        assert!(!enabled());
        assert_eq!(redact(MAC), MAC, "unconfigured redaction is identity");
        configure(true, 42, &["an extra secret".to_string()]);
        assert!(enabled());
        let out = redact("an extra secret and AA:BB:CC:DD:EE:11");
        assert!(!out.contains("secret") && !out.contains(MAC), "{out}");
        // Runtime registration through the global (the from_managed
        // Path) redacts too.
        register("Runtime Device Name");
        let out2 = redact("Runtime Device Name streaming");
        assert!(!out2.contains("Runtime"), "{out2}");
        // The forwarded config carries the extras for the child env.
        let fwd = forwarded_config();
        assert!(fwd.enabled);
        assert_eq!(fwd.salt, 42);
        assert_eq!(fwd.extras, vec!["an extra secret".to_string()]);
        // Restore the disabled default for the other tests.
        configure(false, 0, &[]);
    }

    #[test]
    fn generate_salt_spans_values() {
        let a = generate_salt();
        let b = generate_salt();
        assert_ne!(a, b, "two draws should differ (urandom-backed)");
    }
}
