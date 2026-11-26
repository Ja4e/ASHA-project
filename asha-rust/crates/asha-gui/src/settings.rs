// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Validated GUI settings (`config/settings/gtk.py`): `GtkSettings`,
//! `ManualGattSettings` and `ManualGattTextSettings`, each resolved
//! once from the configuration and validated as a whole, so a bad value
//! is reported when the GUI is built, not at the first click.

use asha_config::{ConfigResolver, TypeHint};
use serde_json::Value;

/// `threading.TIMEOUT_MAX` on 64-bit Linux, in seconds.
const TIMEOUT_MAX: f64 = 9_223_372_036.0;

fn get(resolver: &ConfigResolver, key: &str, hint: TypeHint) -> Value {
    resolver.get(key, hint, None, None, None)
}

fn text(resolver: &ConfigResolver, key: &str) -> Result<String, String> {
    match get(resolver, key, TypeHint::Str) {
        Value::String(s) => check_display_text(key, &s).map(|()| s),
        _ => Err(format!("{key} requires NUL-free text")),
    }
}

fn int(resolver: &ConfigResolver, key: &str) -> Option<i64> {
    get(resolver, key, TypeHint::Int).as_i64()
}

fn float(resolver: &ConfigResolver, key: &str) -> Option<f64> {
    get(resolver, key, TypeHint::Float).as_f64()
}

/// `_check_display_text`: text that may be shown by a widget.
pub fn check_display_text(key: &str, value: &str) -> Result<(), String> {
    if value.contains('\0') {
        return Err(format!("{key} requires NUL-free text"));
    }
    Ok(())
}

/// Render a display template whose only fields are `{name}` (with
/// `{{` / `}}` for literal braces). Format specs and conversions are
/// not supported (a documented narrowing of `str.format`): they are
/// rejected at validation time instead of being interpreted.
pub fn render_template(template: &str, fields: &[(&str, String)]) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(ch) => name.push(ch),
                        None => return Err("unbalanced braces".to_owned()),
                    }
                }
                match fields.iter().find(|(n, _)| *n == name) {
                    Some((_, value)) => out.push_str(value),
                    None => return Err(format!("unknown field {{{name}}}")),
                }
            }
            '}' => return Err("unbalanced braces".to_owned()),
            other => out.push(other),
        }
    }
    Ok(out)
}

fn check_template(key: &str, value: &str, allowed: &[&str]) -> Result<(), String> {
    check_display_text(key, value)?;
    let probe: Vec<(&str, String)> = allowed
        .iter()
        .map(|n| {
            (
                *n,
                if *n == "volume" {
                    "0xE0".to_owned()
                } else {
                    "1".to_owned()
                },
            )
        })
        .collect();
    render_template(value, &probe).map(|_| ()).map_err(|e| {
        if e == "unbalanced braces" {
            format!("{key} has unbalanced braces (write {{{{ and }}}} for literal braces)")
        } else if e.starts_with("unknown field") {
            format!(
                "{key} may only use the fields {}",
                allowed
                    .iter()
                    .map(|n| format!("{{{n}}}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else {
            format!("{key} is not a valid format template: {e}")
        }
    })
}

/// `GLib` application ID grammar (`APPLICATION_ID_PATTERN`): at least
/// two dot-separated elements of `[A-Za-z0-9_-]`, none starting with a
/// digit, at most 255 characters.
pub fn valid_application_id(id: &str) -> bool {
    if id.len() > 255 {
        return false;
    }
    let elements: Vec<&str> = id.split('.').collect();
    elements.len() >= 2
        && elements.iter().all(|e| {
            let mut chars = e.chars();
            matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '-')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// One ASHA volume byte, optional `0x`: `ManualGattSettings.VOLUME_PATTERN`.
pub fn valid_volume(volume: &str) -> bool {
    let digits = volume
        .strip_prefix("0x")
        .or_else(|| volume.strip_prefix("0X"))
        .unwrap_or(volume);
    digits.len() == 2 && digits.chars().all(|c| c.is_ascii_hexdigit())
}

/// A four-hex-digit short UUID or a canonical 128-bit UUID.
pub fn valid_uuid(value: &str) -> bool {
    let hex = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_hexdigit());
    if hex(value, 4) {
        return true;
    }
    let parts: Vec<&str> = value.split('-').collect();
    parts.len() == 5
        && hex(parts[0], 8)
        && hex(parts[1], 4)
        && hex(parts[2], 4)
        && hex(parts[3], 4)
        && hex(parts[4], 12)
}

/// `GtkSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct GuiSettings {
    pub widget_create_timeout: f64,
    pub widget_poll_interval: f64,
    pub restart_close_timeout: f64,
    pub thread_join_timeout: f64,
    pub keep_on_reconnect: bool,
    pub application_id: String,
    pub window_title: String,
    pub window_width: i64,
    pub window_height: i64,
    pub margin: i64,
    pub latency_min: i64,
    pub latency_max: i64,
    pub latency_step: i64,
    pub layout_spacing: i64,
    pub gatt_volume_entry_max_len: i64,
    pub window_ready_poll_slice: f64,
    pub gatt_row_max_width: i64,
    pub gatt_only_title: String,
    pub ui_poll_interval: f64,
    pub restart_button_label: String,
    pub devices_none_text: String,
    pub devices_prefix: String,
    pub apply_button_label: String,
    pub reset_button_label: String,
    pub reset_button_tooltip: String,
    pub latency_heading: String,
    pub gatt_volume_heading: String,
    pub gatt_trigger_label: String,
    pub gatt_invalid_placeholder: String,
    pub gatt_volume_tooltip: String,
    pub gatt_mixed_placeholder: String,
    pub gatt_unreadable_placeholder: String,
    pub gatt_applied_tooltip_header: String,
    pub gatt_unavailable_text: String,
    pub gatt_entry_invalid_text: String,
    pub gatt_empty_entry_status: String,
    pub gatt_invalid_entry_status: String,
    pub gatt_queued_template: String,
    /// The registry default of `GTK.WINDOW_TITLE` (the GATT-only title
    /// replaces the window title only while it is still this value).
    pub factory_window_title: String,
}

impl GuiSettings {
    /// Resolve and validate every `GTK.*` value (`GtkSettings.from_config`
    /// + `__post_init__`).
    pub fn from_resolver(resolver: &ConfigResolver) -> Result<Self, String> {
        let timing = |name: &str, positive: bool| -> Result<f64, String> {
            let key = format!("GTK.{name}");
            let value = float(resolver, &key);
            match value {
                Some(v) if v.is_finite() && (0.0..=TIMEOUT_MAX).contains(&v) => {
                    if positive && v == 0.0 {
                        Err(format!("{key} must be positive"))
                    } else {
                        Ok(v)
                    }
                }
                _ => Err(format!(
                    "{key} requires finite nonnegative platform-sized seconds"
                )),
            }
        };
        let layout = |name: &str, low: i64, high: i64| -> Result<i64, String> {
            let key = format!("GTK.{name}");
            match int(resolver, &key) {
                Some(v) if (low..=high).contains(&v) => Ok(v),
                _ => Err(format!("{key} requires integer {low}..{high}")),
            }
        };
        let t = |name: &str| text(resolver, &format!("GTK.{name}"));
        let keep = match get(resolver, "GTK.KEEP_ON_RECONNECT", TypeHint::Bool) {
            Value::Bool(b) => b,
            _ => return Err("GTK.KEEP_ON_RECONNECT requires boolean".to_owned()),
        };
        let gatt_row_max_width = match int(resolver, "GTK.GATT_ROW_MAX_WIDTH") {
            Some(v) if v > 0 => v,
            _ => return Err("GTK.GATT_ROW_MAX_WIDTH must be a positive integer".to_owned()),
        };
        let max = i64::from(i32::MAX);
        let s = Self {
            widget_create_timeout: timing("WIDGET_CREATE_TIMEOUT", false)?,
            widget_poll_interval: timing("WIDGET_POLL_INTERVAL", true)?,
            restart_close_timeout: timing("RESTART_CLOSE_TIMEOUT", false)?,
            thread_join_timeout: timing("THREAD_JOIN_TIMEOUT", false)?,
            keep_on_reconnect: keep,
            application_id: match get(resolver, "GTK_APP.APPLICATION_ID", TypeHint::Str) {
                Value::String(id) => id,
                _ => String::new(),
            },
            window_title: t("WINDOW_TITLE")?,
            window_width: layout("WINDOW_WIDTH", -1, max)?,
            window_height: layout("WINDOW_HEIGHT", -1, max)?,
            margin: layout("MARGIN", 0, max)?,
            latency_min: layout("LATENCY_MIN", 0, 500)?,
            latency_max: layout("LATENCY_MAX", 0, 500)?,
            latency_step: layout("LATENCY_STEP", 1, max)?,
            layout_spacing: layout("LAYOUT_SPACING", 0, 100)?,
            gatt_volume_entry_max_len: layout("GATT_VOLUME_ENTRY_MAX_LEN", 1, 128)?,
            window_ready_poll_slice: timing("WINDOW_READY_POLL_SLICE", true)?,
            gatt_row_max_width,
            gatt_only_title: t("GATT_ONLY_TITLE")?,
            ui_poll_interval: timing("UI_POLL_INTERVAL", true)?,
            restart_button_label: t("RESTART_BUTTON_LABEL")?,
            devices_none_text: t("DEVICES_NONE_TEXT")?,
            devices_prefix: t("DEVICES_PREFIX")?,
            apply_button_label: t("APPLY_BUTTON_LABEL")?,
            reset_button_label: t("RESET_BUTTON_LABEL")?,
            reset_button_tooltip: t("RESET_BUTTON_TOOLTIP")?,
            latency_heading: t("LATENCY_HEADING")?,
            gatt_volume_heading: t("GATT_VOLUME_HEADING")?,
            gatt_trigger_label: t("GATT_TRIGGER_LABEL")?,
            gatt_invalid_placeholder: t("GATT_INVALID_PLACEHOLDER")?,
            gatt_volume_tooltip: t("GATT_VOLUME_TOOLTIP")?,
            gatt_mixed_placeholder: t("GATT_MIXED_PLACEHOLDER")?,
            gatt_unreadable_placeholder: t("GATT_UNREADABLE_PLACEHOLDER")?,
            gatt_applied_tooltip_header: t("GATT_APPLIED_TOOLTIP_HEADER")?,
            gatt_unavailable_text: t("GATT_UNAVAILABLE_TEXT")?,
            gatt_entry_invalid_text: t("GATT_ENTRY_INVALID_TEXT")?,
            gatt_empty_entry_status: t("GATT_EMPTY_ENTRY_STATUS")?,
            gatt_invalid_entry_status: t("GATT_INVALID_ENTRY_STATUS")?,
            gatt_queued_template: t("GATT_QUEUED_TEMPLATE")?,
            factory_window_title: resolver
                .nested_default("GTK.WINDOW_TITLE")
                .and_then(Value::as_str)
                .unwrap_or("ASHA Latency Control")
                .to_owned(),
        };
        s.validate()?;
        Ok(s)
    }

    /// The cross-field and grammar checks of `__post_init__`.
    pub fn validate(&self) -> Result<(), String> {
        if self.latency_min > self.latency_max {
            return Err("GTK.LATENCY_MIN must not exceed GTK.LATENCY_MAX".to_owned());
        }
        if !valid_application_id(&self.application_id) {
            return Err(format!(
                "GTK_APP.APPLICATION_ID must be a valid GLib application ID \
                 (reverse-DNS, e.g. com.asha.manager), not {:?}",
                self.application_id
            ));
        }
        check_template(
            "GTK.GATT_QUEUED_TEMPLATE",
            &self.gatt_queued_template,
            &["volume"],
        )
    }

    /// The configured window title; the GATT-only title applies when the
    /// latency controls are hidden and the title is still the factory one.
    pub fn title_for(&self, show_latency_controls: bool) -> &str {
        if !show_latency_controls && self.window_title == self.factory_window_title {
            &self.gatt_only_title
        } else {
            &self.window_title
        }
    }
}

/// `ManualGattTextSettings` (visible readiness/status text).
#[derive(Debug, Clone, PartialEq)]
pub struct ManualGattTexts {
    pub ready_text: String,
    pub busy_text: String,
    pub settings_error_prefix: String,
    pub disabled_text: String,
    pub no_devices_text: String,
    pub invalid_volume_status: String,
    pub disabled_status: String,
    pub no_devices_status: String,
    pub busy_status: String,
    pub superseded_status: String,
    pub disconnected_status: String,
    pub unconfirmed_stop_status: String,
    pub completed_template: String,
    pub bookkeeping_error_prefix: String,
    pub not_attempted_prefix: String,
    pub unconfirmed_prefix: String,
}

impl ManualGattTexts {
    pub fn from_resolver(resolver: &ConfigResolver) -> Result<Self, String> {
        let t = |name: &str| text(resolver, &format!("GTK.GATT_{name}"));
        let s = Self {
            ready_text: t("READY_TEXT")?,
            busy_text: t("BUSY_TEXT")?,
            settings_error_prefix: t("SETTINGS_ERROR_PREFIX")?,
            disabled_text: t("DISABLED_TEXT")?,
            no_devices_text: t("NO_DEVICES_TEXT")?,
            invalid_volume_status: t("INVALID_VOLUME_STATUS")?,
            disabled_status: t("DISABLED_STATUS")?,
            no_devices_status: t("NO_DEVICES_STATUS")?,
            busy_status: t("BUSY_STATUS")?,
            superseded_status: t("SUPERSEDED_STATUS")?,
            disconnected_status: t("DISCONNECTED_STATUS")?,
            unconfirmed_stop_status: t("UNCONFIRMED_STOP_STATUS")?,
            completed_template: t("COMPLETED_TEMPLATE")?,
            bookkeeping_error_prefix: t("BOOKKEEPING_ERROR_PREFIX")?,
            not_attempted_prefix: t("NOT_ATTEMPTED_PREFIX")?,
            unconfirmed_prefix: t("UNCONFIRMED_PREFIX")?,
        };
        check_template(
            "GTK.GATT_COMPLETED_TEMPLATE",
            &s.completed_template,
            &["volume", "written"],
        )?;
        Ok(s)
    }
}

/// `ManualGattSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct ManualGattSettings {
    pub resolution_strategy: String,
    pub allow: bool,
    pub volume_id: String,
    pub volume_sec_id: String,
    pub volume_value: String,
    pub trigger_mode: String,
    pub trigger_duration: f64,
    pub frequency_int: i64,
    pub write_timeout: f64,
    pub read_timeout: f64,
}

impl ManualGattSettings {
    pub fn from_resolver(resolver: &ConfigResolver) -> Result<Self, String> {
        let t = |name: &str| match get(resolver, &format!("GTK.GATT.{name}"), TypeHint::Str) {
            Value::String(s) => s,
            _ => String::new(),
        };
        let seconds = |name: &str, low: f64, high: f64| -> Result<f64, String> {
            match float(resolver, &format!("GTK.GATT.{name}")) {
                Some(v) if v.is_finite() && (low..=high).contains(&v) => Ok(v),
                _ => Err(format!(
                    "GTK.GATT.{name} requires finite seconds {low:?}..{high:?}"
                )),
            }
        };
        let s = Self {
            resolution_strategy: t("RESOLUTION_STRATEGY"),
            allow: match get(resolver, "GTK.GATT.ALLOW", TypeHint::Bool) {
                Value::Bool(b) => b,
                _ => return Err("GTK.GATT.ALLOW requires boolean".to_owned()),
            },
            volume_id: t("VOLUME_ID"),
            volume_sec_id: t("VOLUME_SEC_ID"),
            volume_value: t("VOLUME_VALUE"),
            trigger_mode: t("TRIGGER_MODE"),
            trigger_duration: seconds("TRIGGER_DURATION", 0.0, 60.0)?,
            frequency_int: match int(resolver, "GTK.GATT.FREQUENCY_INT") {
                Some(v) if (1..=100).contains(&v) => v,
                _ => return Err("GTK.GATT.FREQUENCY_INT requires an integer 1..100".to_owned()),
            },
            write_timeout: seconds("WRITE_TIMEOUT", 0.1, 60.0)?,
            read_timeout: seconds("READ_TIMEOUT", 0.1, 60.0)?,
        };
        s.validate()?;
        Ok(s)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.resolution_strategy.as_str(),
            "connection_scoped_cache" | "fresh_per_write"
        ) {
            return Err(
                "GTK.GATT.RESOLUTION_STRATEGY must be one of connection_scoped_cache, fresh_per_write"
                    .to_owned(),
            );
        }
        for (name, value) in [
            ("VOLUME_ID", &self.volume_id),
            ("VOLUME_SEC_ID", &self.volume_sec_id),
        ] {
            if !valid_uuid(value) {
                return Err(format!(
                    "GTK.GATT.{name} must be a four-hex-digit or canonical 128-bit UUID"
                ));
            }
        }
        if !valid_volume(self.volume_value.trim()) {
            return Err("GTK.GATT.VOLUME_VALUE must be one hex byte, e.g. 0xE0".to_owned());
        }
        if !matches!(self.trigger_mode.as_str(), "fixed" | "increment") {
            return Err("GTK.GATT.TRIGGER_MODE must be fixed or increment".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_validation_matches_the_pattern() {
        for ok in ["E0", "0xE0", "0Xe0", "ff", "00"] {
            assert!(valid_volume(ok), "{ok}");
        }
        for bad in [
            "", "0x", "E", "E00", "0xE", "0xE00", "xE0", "GG", " E0", "0x 0",
        ] {
            assert!(!valid_volume(bad), "{bad:?}");
        }
    }

    #[test]
    fn uuid_validation() {
        assert!(valid_uuid("00e4"));
        assert!(valid_uuid("00e4ca9e-ab14-41e4-8823-f9e70c7e91df"));
        assert!(!valid_uuid("00e"));
        assert!(!valid_uuid("00e4ca9e-ab14-41e4-8823-f9e70c7e91d"));
        assert!(!valid_uuid(""));
    }

    #[test]
    fn application_id_grammar() {
        assert!(valid_application_id("com.asha.manager"));
        assert!(valid_application_id("_a.b-c"));
        assert!(!valid_application_id("single"));
        assert!(!valid_application_id("1com.asha"));
        assert!(!valid_application_id("com..asha"));
        assert!(!valid_application_id("com.asha manager"));
        assert!(!valid_application_id(&format!("a.{}", "b".repeat(260))));
    }

    #[test]
    fn templates_render_and_reject() {
        let f = [("volume", "0xE0".to_owned())];
        assert_eq!(
            render_template("Queued: {volume}", &f).unwrap(),
            "Queued: 0xE0"
        );
        assert_eq!(render_template("{{x}} {volume}", &f).unwrap(), "{x} 0xE0");
        assert!(render_template("{volume", &f).is_err());
        assert!(render_template("}", &f).is_err());
        assert!(render_template("{other}", &f).is_err());
        assert!(check_template("K", "ok {volume}", &["volume"]).is_ok());
        assert_eq!(
            check_template("K", "{written}", &["volume"]).unwrap_err(),
            "K may only use the fields {volume}"
        );
        assert!(check_template("K", "{volume", &["volume"])
            .unwrap_err()
            .contains("unbalanced braces"));
    }
}
