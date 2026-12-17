// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sink's own configuration (`Config.cxx/.hh`): buffer algorithm
//! Selection and the persisted items, with the same key/value line
//! Format and defaults. (The manager's full registry is `asha-config`;
//! This is the in-sink subset the C++ `Config` implements.)

/// Buffering algorithm (`Config::BufferAlgorithmEnum`), in the
/// Factory's order (`BUFFER_ALGORITHM_ENUM_STR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BufferAlgorithm {
    None,
    Threaded,
    #[default]
    Threaded8,
    Poll4,
    Poll8,
    Timed,
}

impl BufferAlgorithm {
    pub const STRINGS: [&'static str; 6] =
        ["none", "threaded", "threaded8", "poll4", "poll8", "timed"];

    pub fn as_str(self) -> &'static str {
        Self::STRINGS[self as usize]
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "none" => Self::None,
            "threaded" => Self::Threaded,
            "threaded8" => Self::Threaded8,
            "poll4" => Self::Poll4,
            "poll8" => Self::Poll8,
            "timed" => Self::Timed,
            _ => return None,
        })
    }
}

/// The sink configuration (`Config` statics), with the C++ defaults.
#[derive(Debug, Clone)]
pub struct SinkConfig {
    pub buffer_algorithm: BufferAlgorithm,
    /// Connection interval, units of 1.25 ms.
    pub interval: u16,
    /// Supervision timeout, units of 10 ms.
    pub timeout: u16,
    /// Connection-event length, units of 0.625 ms.
    pub celength: u16,
    /// -128 (muted) to 0.
    pub left_volume: i8,
    pub right_volume: i8,
    pub left_microphone: u8,
    pub right_microphone: u8,
    pub phy1m: bool,
    pub phy2m: bool,
    /// Minimum RSSI (−127..−1; 0 disables) that triggers reconnection
    /// For a previously paired device.
    pub rssi_paired: i16,
    /// Minimum RSSI for pairing/connecting a previously unseen device.
    pub rssi_unpaired: i16,
    /// `--reconnect`: enable the auto-reconnection mechanism (accepted for
    /// Command-line compatibility; in the Rust architecture reconnection
    /// Is performed by the manager process, see _AUDIO_CORRECTNESS).
    pub reconnect: bool,
    /// The pause hold (`ASHA.SILENCE_HOLD_SECONDS`): on a
    /// PipeWire PAUSED the sides are NOT stopped for up to this many
    /// Seconds — the stream keeps flowing silence, so a quick resume
    /// Needs no ACP Stop/Start at all (zero added latency; a resumed
    /// Stream's real frames continue in the same ring). 0 restores the
    /// Legacy behavior (an immediate stop on every pause).
    pub silence_hold_seconds: f64,
    /// The forever hold (`ASHA.SILENCE_FOREVER`): never stop on
    /// A pause — silence flows until the device disconnects.
    pub silence_forever: bool,
    /// Control socket path ("" and "none" disable the interface).
    pub control_socket: String,
    /// The render-delay hold (`ASHA.RENDER_DELAY_HOLD`, the CLI
    /// `--render_delay_hold`): after every side's AudioStatus OK —
    /// the point the ASHA Start sequence is complete — the freshly
    /// armed stream holds its audio for the devices' reported render
    /// delay (ReadOnlyProperties bytes 11-12, the maximum across the
    /// sides) before the first audio packet is released. Both aids
    /// are then past their render pipelines' fill time and the two
    /// channels start at the same sample.
    ///
    /// * `"auto"` (the default) — hold for max(render_delay of the
    ///   sides), the spec-declared value the aid itself reports.
    /// * `"off"` — no hold (the pre-R13 behavior: audio flows the
    ///   moment the state is Streaming).
    /// * `"<ms>"` — hold a fixed number of milliseconds (0..=1000).
    pub render_delay_hold: RenderDelayHold,
    /// The per-candidate upper bound (ms) a GENUINELY pending L2CAP
    /// CoC connect is waited for (`ASHA.L2CAP_PENDING_BOUND_MS`, the
    /// CLI `--l2cap_pending_bound_ms`): the walk's free first poll
    /// and the state-aware ordering do the real work; this bound only
    /// caps a pending socket. 0 = the built-in defaults (750 ms on a
    /// connected device, 2500 ms while dialing).
    pub l2cap_pending_bound_ms: u32,
    /// r17: how long an object-path RPA stays a PREFERRED connect
    /// candidate (`BT.RPA_FRESHNESS_S`, the CLI
    /// `--rpa_freshness_s`; the r16 constant 300 as the default).
    /// 0 = the never-stale sentinel (the RPA always leads while
    /// disconnected).
    pub rpa_freshness_s: u64,
    pub description: String,
    /// Persisted/updated items (SetConfigItem); the sink keeps last-set
    /// Values for the volume keys the sides write.
    pub modified: bool,
}

/// The `--render_delay_hold` policy (see `SinkConfig::render_delay_hold`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RenderDelayHold {
    /// Hold for the devices' reported render delay (the default).
    #[default]
    Auto,
    /// No hold — audio flows the moment the state is Streaming.
    Off,
    /// Hold a fixed number of milliseconds.
    FixedMs(u32),
}

impl Default for SinkConfig {
    fn default() -> Self {
        Self {
            buffer_algorithm: BufferAlgorithm::default(),
            interval: 16,
            timeout: 100,
            celength: 12,
            left_volume: -64,
            right_volume: -64,
            left_microphone: 0,
            right_microphone: 0,
            phy1m: false,
            phy2m: false,
            rssi_paired: 0,
            rssi_unpaired: 0,
            reconnect: false,
            silence_hold_seconds: 30.0,
            silence_forever: false,
            control_socket: String::new(),
            render_delay_hold: RenderDelayHold::Auto,
            l2cap_pending_bound_ms: 0,
            rpa_freshness_s: 300, // the r16 constant; BT.RPA_FRESHNESS_S overrides
            description: "Implementation of ASHA streaming protocol for pipewire.".into(),
            modified: false,
        }
    }
}

/// The pause-hold policy (the manager passes it as
/// `--silence_hold <secs>` / `--silence_forever` argv tokens from
/// `ASHA.SILENCE_HOLD_SECONDS` / `ASHA.SILENCE_FOREVER`):
///
/// * `hold_seconds > 0` — on a PipeWire PAUSED the sides are NOT
///   stopped for up to that many seconds. The stream keeps flowing
///   silence (the threaded delivery thread's dry-ring synthesis, or
///   the hold ticker's zero packets for the algorithms without a
///   delivery thread), so a resume inside the window needs NO ACP
///   stop/Start at all — the smoothest possible transition, with
///   zero added latency (real frames continue in the same ring).
///   When the window expires without a resume the normal stop runs,
///   exactly like the legacy behavior delayed.
/// * `forever` — the window never expires: silence flows until the
///   device disconnects.
/// * `hold_seconds == 0.0 && !forever` — the legacy behavior: every
///   pause stops the sides immediately.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilencePolicy {
    pub hold_seconds: f64,
    pub forever: bool,
    /// The buffer algorithm has its own delivery thread that already
    /// Paces dry-ring silence (the `threaded*` variants); the others
    /// (`none`/`timed`/`poll*`) need the hold ticker to feed silence
    /// Packets while paused.
    pub ticker_feeds_silence: bool,
}

impl SilencePolicy {
    pub const fn legacy() -> Self {
        Self {
            hold_seconds: 0.0,
            forever: false,
            ticker_feeds_silence: true,
        }
    }
}
impl SinkConfig {
    /// The PipeWire-stream policy derived from this configuration
    /// (the aggregator hands it to every `add_stream`): the hold
    /// Window, the forever flag, and whether the buffer algorithm
    /// Has its own delivery thread (the `threaded*` variants pace
    /// Their dry-ring silence; the others need the hold ticker to
    /// Feed zero packets while paused).
    pub fn silence_policy(&self) -> SilencePolicy {
        SilencePolicy {
            hold_seconds: self.silence_hold_seconds,
            forever: self.silence_forever,
            ticker_feeds_silence: !matches!(
                self.buffer_algorithm,
                BufferAlgorithm::Threaded | BufferAlgorithm::Threaded8
            ),
        }
    }
}

/// What `read_args` decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgsOutcome {
    Ok,
    /// `--help`: print the help and exit 1.
    Help,
    /// A bad option: print the message and the help, exit 1.
    Error(String),
}

/// The option part of `Config::HelpAndExit`, byte for byte.
const HELP_OPTIONS: &str =
    "  --buffer_algorithm   One of (none, threaded, threaded8, poll4, poll8, timed)
                       [Default: threaded]
  --volume             Stream volume from -128 to 0 [Default: -64]
  --rssi_paired        Minimum rssi from (-127 to -1, 0 to disable) which will
                       trigger a reconnection for a previously paired asha
                       device. A value around -80 should work for normal use.
  --rssi_unpaired      Minimum rssi from (-127 to -1, 0 to disable) which will
                       trigger pairing and connection for a previously unseen
                       device. A value around -50 would indicate close proximity
                       to the transmitter.
  --render_delay_hold  Hold the freshly armed stream for the devices' reported
                       render delay (ReadOnlyProperties bytes 11-12, the max
                       across the sides) before releasing the first audio
                       packet, so both aids start at the same sample.
                       'auto'/'on' (default) uses the reported value,
                       'off' disables the hold, or a fixed 0..1000 ms.
  --rpa_freshness_s         How long (s) an object-path RPA stays the PREFERRED
                            connect candidate (r17; 0 = never stale).
  --l2cap_pending_bound_ms  The upper bound (ms) waited on a genuinely PENDING
                       L2CAP CoC candidate (an immediate rejection or a
                       completed connect never waits). 0 = the built-in
                       state-aware defaults (750 connected / 2500 dialing).
  --control_socket     Path of the local unix control socket used to hold or
                       release audio forwarding at runtime (see
                       docs/forwarding_gate.md). Defaults to
                       $XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock when
                       XDG_RUNTIME_DIR is set; the value 'none' disables the
                       control socket.
  --help               Shows this message

Options requiring CAP_NET_RAW to be effective:
  --interval           How often the peripheral should check for incoming
                       traffic in units of 1.25ms. This value needs to be low
                       enough to account for 20ms of incoming audio data at the
                       selected PHY. Most devices will not work with anything
                       other than the default. [Default 16]
  --celength           CE Length in units of 0.625ms. This requests that the
                       peripheral wake and listen for traffic for at least this
                       amount of time each cycle. The ASHA spec recommends that
                       this get set to at least 4 times the connection interval
                       multiplied by the PHY data rate. Please note the unit
                       difference between the two settings.
                       [Default 12 with CAP_NET_RAW, 0 without CAP_NET_RAW]
  --timeout            How long in units of 10ms a device is silent before it
                       gets disconnected. [Default 100]
  --phy1m              Request 1M PHY. Requires longer celength, but more stable
                       and longer range [Default enabled]
  --phy2m              Request 2M PHY. Better battery life, shorter bursts work
                       better in busy bluetooth environments. [Default enabled
                       for kernel 6.8 or newer if the peripheral supports it]
";

impl SinkConfig {
    /// `Config::Read`: parse `key value` lines, skipping invalid ones
    /// With a message (parse errors do not abort the file).
    pub fn read(&mut self, text: &str) {
        for (line_number, line) in text.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once(' ') else {
                eprintln!("Invalid config entry at line #{}", line_number + 1);
                continue;
            };
            if let Err(e) = self.parse_config_item(key, value) {
                //: the parse error echoes the offending value
                // (a config line can carry a device address) — redact.
                eprintln!("{}", asha_core::redaction::redact(&e.to_string()));
            }
        }
    }

    /// `Config::ReadArgs`: the REAL command line (`argv[1..]`), not
    /// Config-file lines. `--key value` takes the next token as the value
    /// Unless it also starts with `--`; otherwise the value is `true`
    /// (`false` for a key of more than 3 characters starting with `no-`,
    /// Which — as in the C++ — then fails as an unknown key unless a
    /// Registered key of that name exists). The first error ends parsing.
    pub fn read_args(&mut self, args: &[String]) -> ArgsOutcome {
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--help" {
                return ArgsOutcome::Help;
            } else if let Some(key) = args[i].strip_prefix("--") {
                let value = if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                    i += 1;
                    args[i].clone()
                } else if key.len() > 3 && key.starts_with("no-") {
                    "false".to_owned()
                } else {
                    "true".to_owned()
                };
                if let Err(e) = self.parse_config_item(key, &value) {
                    return ArgsOutcome::Error(e);
                }
            }
            i += 1;
        }
        ArgsOutcome::Ok
    }

    /// `Config::HelpAndExit` text (`error` first when non-empty).
    pub fn help_text(&self, prog: &str, error: &str) -> String {
        let mut out = String::new();
        if !error.is_empty() {
            out.push_str(error);
            out.push('\n');
        }
        out.push_str(&format!(
            "{}\nUsage: {prog} [options]\nOptions:\n{HELP_OPTIONS}",
            self.description
        ));
        out
    }

    /// One `ParseConfigItem` (the accepted persisted keys, with the C++
    /// Validation ranges and bool spelling: a value starting with
    /// T/T/y/Y/1 is true, everything else — including empty — false).
    pub fn parse_config_item(&mut self, key: &str, value: &str) -> Result<(), String> {
        let read_bool = || {
            matches!(
                value.chars().next(),
                Some('t') | Some('T') | Some('y') | Some('Y') | Some('1')
            )
        };
        match key {
            "buffer_algorithm" => {
                self.buffer_algorithm = BufferAlgorithm::parse(value)
                    .ok_or_else(|| "Unknown buffer algorithm".to_owned())?;
            }
            "volume" => {
                let v = parse_int(value, key, -128, 0)? as i8;
                self.left_volume = v;
                self.right_volume = v;
            }
            "left_volume" => {
                self.left_volume = parse_int(value, key, -128, 0)? as i8;
            }
            "right_volume" => {
                self.right_volume = parse_int(value, key, -128, 0)? as i8;
            }
            "left_microphone" => {
                self.left_microphone = parse_int(value, key, 0, 255)? as u8;
            }
            "right_microphone" => {
                self.right_microphone = parse_int(value, key, 0, 255)? as u8;
            }
            "silence_hold" => {
                self.silence_hold_seconds = parse_float(value, key, 0.0, 86_400.0)?;
            }
            "silence_forever" => {
                self.silence_forever = parse_bool(value, key)?;
            }
            "interval" => {
                self.interval = parse_int(value, key, 6, 16)? as u16;
            }
            "timeout" => {
                self.timeout = parse_int(value, key, 10, 3200)? as u16;
            }
            "celength" => {
                self.celength = parse_int(value, key, 0, 65536)? as u16;
            }
            "phy1m" => {
                self.phy1m = read_bool();
            }
            "phy2m" => {
                self.phy2m = read_bool();
            }
            "reconnect" => {
                self.reconnect = read_bool();
            }
            "control_socket" => {
                if value.is_empty() {
                    return Err(format!("Argument required for {key}"));
                }
                self.control_socket = value.to_owned();
            }
            "render_delay_hold" => {
                self.render_delay_hold = if value.eq_ignore_ascii_case("auto")
                    || value.eq_ignore_ascii_case("on")
                    || value.eq_ignore_ascii_case("true")
                {
                    // ON: the devices' reported render delay (the
                    // default policy — "on", "auto" and "true" all
                    // spell it).
                    RenderDelayHold::Auto
                } else if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("false") {
                    RenderDelayHold::Off
                } else {
                    RenderDelayHold::FixedMs(parse_int(value, key, 0, 1000)? as u32)
                };
            }
            "l2cap_pending_bound_ms" => {
                self.l2cap_pending_bound_ms = parse_int(value, key, 0, 60_000)? as u32;
            }
            "rpa_freshness_s" => {
                self.rpa_freshness_s = parse_int(value, key, 0, 86_400)? as u64;
            }
            "rssi_paired" => {
                self.rssi_paired = parse_int(value, key, -127, 0)? as i16;
            }
            "rssi_unpaired" => {
                self.rssi_unpaired = parse_int(value, key, -127, 0)? as i16;
            }
            _ => return Err(format!("Unknown key {key}")),
        }
        Ok(())
    }

    /// `Config::Write`: the persisted representation (only the items
    /// `Write` emits; phy flags only when set, like the C++).
    pub fn write(&self) -> String {
        let mut out = String::new();
        out.push_str("buffer_algorithm ");
        out.push_str(self.buffer_algorithm.as_str());
        out.push('\n');
        out.push_str(&format!("left_volume {}\n", self.left_volume));
        out.push_str(&format!("right_volume {}\n", self.right_volume));
        out.push_str(&format!("left_microphone {}\n", self.left_microphone));
        out.push_str(&format!("right_microphone {}\n", self.right_microphone));
        out.push_str(&format!("interval {}\n", self.interval));
        out.push_str(&format!("timeout {}\n", self.timeout));
        out.push_str(&format!("celength {}\n", self.celength));
        if self.phy2m {
            out.push_str("phy2m\n");
        }
        if self.phy1m {
            out.push_str("phy1m\n");
        }
        // The C++ `Write` also emits reconnect (flag), control_socket
        // (when non-empty) and both RSSI thresholds.
        if self.reconnect {
            out.push_str("reconnect\n");
        }
        if !self.control_socket.is_empty() {
            out.push_str("control_socket ");
            out.push_str(&self.control_socket);
            out.push('\n');
        }
        out.push_str(&format!("rssi_paired {}\n", self.rssi_paired));
        out.push_str(&format!("rssi_unpaired {}\n", self.rssi_unpaired));
        out
    }

    /// `Config::SetConfigItem` as used by the sides (volume updates).
    pub fn set_config_item(&mut self, key: &str, value: &str) -> Result<(), String> {
        self.modified = true;
        self.parse_config_item(key, value)
    }
}

/// The C++ `ReadInt`: an empty value is "Argument required", otherwise
/// `std::stoi` (skips leading whitespace, optional sign, takes the
/// Leading digits and IGNORES trailing text; no digits or an
/// Out-of-`int`-range value is "Invalid argument"), then a range check.
fn parse_float(v: &str, key: &str, min: f64, max: f64) -> Result<f64, String> {
    let n: f64 = v
        .parse()
        .map_err(|_| format!("Invalid value for {key}: {v:?}"))?;
    if !(min..=max).contains(&n) || n.is_nan() {
        return Err(format!(
            "Invalid value for {key}: {v:?} (range {min}..={max})"
        ));
    }
    Ok(n)
}

fn parse_bool(v: &str, key: &str) -> Result<bool, String> {
    match v.trim() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("Invalid value for {key}: {v:?} (true/false)")),
    }
}

fn parse_int(v: &str, key: &str, min: i64, max: i64) -> Result<i64, String> {
    if v.is_empty() {
        return Err(format!("Argument required for {key}"));
    }
    let invalid = || format!("Invalid argument specified for '{key}'.");
    let t = v.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (neg, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let end = digits.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return Err(invalid());
    }
    let magnitude: i64 = digits[..end].parse().map_err(|_| invalid())?;
    let n = if neg { -magnitude } else { magnitude };
    if n < i64::from(i32::MIN) || n > i64::from(i32::MAX) {
        return Err(invalid()); // std::out_of_range
    }
    if n < min || n > max {
        return Err(format!("{key} must be in the range {min} to {max}"));
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_hold_and_forever_parse_from_argv() {
        let mut c = SinkConfig::default();
        assert_eq!(c.silence_hold_seconds, 30.0);
        assert!(!c.silence_forever);
        c.parse_config_item("silence_hold", "5.5").unwrap();
        c.parse_config_item("silence_forever", "true").unwrap();
        assert_eq!(c.silence_hold_seconds, 5.5);
        assert!(c.silence_forever);
        // Bounds and garbage rejected.
        assert!(c.parse_config_item("silence_hold", "-1").is_err());
        assert!(c.parse_config_item("silence_hold", "abc").is_err());
        assert!(c.parse_config_item("silence_forever", "yes").is_err());
        // 0 restores the legacy immediate stop.
        c.parse_config_item("silence_hold", "0").unwrap();
        assert_eq!(c.silence_hold_seconds, 0.0);
    }

    #[test]
    fn silence_policy_matches_the_buffer_algorithm() {
        let mut c = SinkConfig::default();
        // The standalone default is threaded8 (the manager's registry
        // Passes ASHA.ARGS's "threaded" explicitly at launch): either
        // Way the delivery thread paces silence — the hold ticker
        // Only times the expiry.
        assert_eq!(c.buffer_algorithm, BufferAlgorithm::Threaded8);
        assert!(!c.silence_policy().ticker_feeds_silence);
        assert_eq!(c.silence_policy().hold_seconds, 30.0);
        assert!(!c.silence_policy().forever);
        for alg in [
            BufferAlgorithm::None,
            BufferAlgorithm::Threaded8, // threaded8 keeps its own thread
        ] {
            c.buffer_algorithm = alg;
            assert_eq!(
                c.silence_policy().ticker_feeds_silence,
                alg == BufferAlgorithm::None,
                "{alg:?}"
            );
        }
        c.buffer_algorithm = BufferAlgorithm::Poll4;
        assert!(c.silence_policy().ticker_feeds_silence);
        c.buffer_algorithm = BufferAlgorithm::Timed;
        assert!(c.silence_policy().ticker_feeds_silence);
    }

    #[test]
    fn defaults_match_the_cxx_statics() {
        let c = SinkConfig::default();
        //: the ring default moved Threaded (4 slots) →
        // Threaded8 — 4 slots touched full on every quantum burst
        // (the 00:52 run's "High: 4"), 8 absorbs the 41.7 ms PipeWire
        // Quantum's 2-3 packet bursts with headroom.
        assert_eq!(c.buffer_algorithm, BufferAlgorithm::Threaded8);
        assert_eq!(c.interval, 16);
        assert_eq!(c.timeout, 100);
        assert_eq!(c.celength, 12);
        assert_eq!(c.left_volume, -64);
        assert_eq!(c.right_volume, -64);
    }

    #[test]
    fn render_delay_hold_accepts_on_off_auto_and_fixed_ms() {
        // "on" = the auto policy (the user-facing ON spelling — the
        // hold IS on by default); "off"/"false" disable it; "auto"
        // is the default; a plain number is a fixed 0..1000 ms hold.
        let mut c = SinkConfig::default();
        assert_eq!(c.render_delay_hold, RenderDelayHold::Auto);
        // ON.
        c.parse_config_item("render_delay_hold", "on").unwrap();
        assert_eq!(c.render_delay_hold, RenderDelayHold::Auto);
        c.parse_config_item("render_delay_hold", "auto").unwrap();
        assert_eq!(c.render_delay_hold, RenderDelayHold::Auto);
        c.parse_config_item("render_delay_hold", "true").unwrap();
        assert_eq!(c.render_delay_hold, RenderDelayHold::Auto);
        // OFF.
        c.parse_config_item("render_delay_hold", "off").unwrap();
        assert_eq!(c.render_delay_hold, RenderDelayHold::Off);
        c.parse_config_item("render_delay_hold", "false").unwrap();
        assert_eq!(c.render_delay_hold, RenderDelayHold::Off);
        // Fixed milliseconds.
        c.parse_config_item("render_delay_hold", "250").unwrap();
        assert_eq!(c.render_delay_hold, RenderDelayHold::FixedMs(250));
        c.parse_config_item("render_delay_hold", "0").unwrap();
        assert_eq!(c.render_delay_hold, RenderDelayHold::FixedMs(0));
        // Out of range rejects.
        assert!(c.parse_config_item("render_delay_hold", "1001").is_err());
        // And via argv (the manager forwards the string verbatim).
        let mut c2 = SinkConfig::default();
        c2.read_args(&["--render_delay_hold".to_string(), "off".to_string()]);
        assert_eq!(c2.render_delay_hold, RenderDelayHold::Off);
    }

    #[test]
    fn l2cap_pending_bound_ms_parses_and_defaults_to_zero() {
        let mut c = SinkConfig::default();
        assert_eq!(c.l2cap_pending_bound_ms, 0, "0 = state-aware defaults");
        c.parse_config_item("l2cap_pending_bound_ms", "1200")
            .unwrap();
        assert_eq!(c.l2cap_pending_bound_ms, 1200);
        c.parse_config_item("l2cap_pending_bound_ms", "0").unwrap();
        assert_eq!(c.l2cap_pending_bound_ms, 0);
        // The bound is capped at 60 s and rejects negatives.
        c.parse_config_item("l2cap_pending_bound_ms", "60000")
            .unwrap();
        assert_eq!(c.l2cap_pending_bound_ms, 60_000);
        assert!(c
            .parse_config_item("l2cap_pending_bound_ms", "60001")
            .is_err());
        assert!(c.parse_config_item("l2cap_pending_bound_ms", "-1").is_err());
        // And via argv.
        let mut c2 = SinkConfig::default();
        c2.read_args(&["--l2cap_pending_bound_ms".to_string(), "1500".to_string()]);
        assert_eq!(c2.l2cap_pending_bound_ms, 1500);
    }

    #[test]
    fn write_then_read_round_trips() {
        let c = SinkConfig {
            buffer_algorithm: BufferAlgorithm::Poll8,
            left_volume: -100,
            right_volume: -12,
            interval: 16,
            ..SinkConfig::default()
        };
        let text = c.write();
        let mut c2 = SinkConfig::default();
        c2.read(&text);
        assert_eq!(c2.buffer_algorithm, BufferAlgorithm::Poll8);
        assert_eq!(c2.left_volume, -100);
        assert_eq!(c2.right_volume, -12);
        assert_eq!(c2.interval, 16);
        // The C++ Write emits bare "phy2m"/"phy1m" flag lines, which its
        // Own Read rejects (no space separator) — the round trip loses
        // The flags. Faithful port: same quirk.
        assert!(!c2.phy2m);
        assert!(!c2.phy1m);
        // Setting them through ParseConfigItem works (bool spelling:
        // Leading t/y/1).
        c2.parse_config_item("phy2m", "yes").unwrap();
        c2.parse_config_item("phy1m", "true").unwrap();
        assert!(c2.phy2m);
        assert!(c2.phy1m);
        // Ranges match the C++ ReadInt bounds.
        assert!(c2.parse_config_item("interval", "17").is_err());
        assert!(c2.parse_config_item("left_volume", "5").is_err());
        assert!(c2.parse_config_item("left_volume", "-128").is_ok());
    }
}

#[cfg(test)]
mod args_tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    /// The EXACT command line the manager launches the sink with
    /// (`asha-app` `LaunchProfile::command`): before this was a real
    /// Argument parser the Rust sink printed `Invalid config entry` for
    /// Every token and ran on defaults.
    #[test]
    fn the_managers_launch_arguments_are_honored() {
        let mut c = SinkConfig::default();
        let out = c.read_args(&args(&[
            "--volume",
            "-64",
            "--buffer_algorithm",
            "poll4",
            "--phy2m",
            "--timeout",
            "200",
        ]));
        assert_eq!(out, ArgsOutcome::Ok);
        assert_eq!((c.left_volume, c.right_volume), (-64, -64));
        assert_eq!(c.buffer_algorithm.as_str(), "poll4");
        assert!(c.phy2m);
        assert_eq!(
            c.timeout, 200,
            "the supervision timeout is no longer silently ignored"
        );
    }

    #[test]
    fn flag_value_and_no_prefix_semantics_follow_the_cpp() {
        let mut c = SinkConfig::default();
        // A bare flag is "true"; a following `--x` is not consumed as a value.
        assert_eq!(c.read_args(&args(&["--phy1m", "--phy2m"])), ArgsOutcome::Ok);
        assert!(c.phy1m && c.phy2m);
        // An explicit value.
        assert_eq!(c.read_args(&args(&["--phy2m", "false"])), ArgsOutcome::Ok);
        assert!(!c.phy2m);
        // `--no-x` sets value "false" but the key stays `no-x` => unknown (C++ quirk).
        assert_eq!(
            c.read_args(&args(&["--no-phy2m"])),
            ArgsOutcome::Error("Unknown key no-phy2m".into())
        );
        // Tokens that are not options are skipped, like the C++ loop.
        let mut c = SinkConfig::default();
        assert_eq!(
            c.read_args(&args(&["stray", "--timeout", "150"])),
            ArgsOutcome::Ok
        );
        assert_eq!(c.timeout, 150);
        // Control socket / reconnect / rssi
        let mut c = SinkConfig::default();
        assert_eq!(
            c.read_args(&args(&[
                "--control_socket",
                "/run/x.sock",
                "--reconnect",
                "--rssi_paired",
                "-80",
                "--rssi_unpaired",
                "-50"
            ])),
            ArgsOutcome::Ok
        );
        assert_eq!(c.control_socket, "/run/x.sock");
        assert!(c.reconnect);
        assert_eq!((c.rssi_paired, c.rssi_unpaired), (-80, -50));
    }

    #[test]
    fn errors_and_help_match_the_cpp_messages() {
        let run = |a: &[&str]| SinkConfig::default().read_args(&args(a));
        assert_eq!(run(&["--help"]), ArgsOutcome::Help);
        assert_eq!(
            run(&["--bogus", "1"]),
            ArgsOutcome::Error("Unknown key bogus".into())
        );
        assert_eq!(
            run(&["--buffer_algorithm", "fast"]),
            ArgsOutcome::Error("Unknown buffer algorithm".into())
        );
        assert_eq!(
            run(&["--volume", "5"]),
            ArgsOutcome::Error("volume must be in the range -128 to 0".into())
        );
        assert_eq!(
            run(&["--volume", "loud"]),
            ArgsOutcome::Error("Invalid argument specified for 'volume'.".into())
        );
        assert_eq!(
            run(&["--timeout"]),
            ArgsOutcome::Error("Invalid argument specified for 'timeout'.".into())
        );
        // C++ quirk: a bare string option becomes the literal "true".
        let mut c = SinkConfig::default();
        assert_eq!(c.read_args(&args(&["--control_socket"])), ArgsOutcome::Ok);
        assert_eq!(c.control_socket, "true");
    }

    #[test]
    fn stoi_semantics_are_reproduced() {
        // Std::stoi("12abc") == 12, " 7" == 7, "+9" == 9; overflow/none are invalid.
        assert_eq!(parse_int("12abc", "timeout", 10, 3200), Ok(12));
        assert_eq!(parse_int(" 40", "timeout", 10, 3200), Ok(40));
        assert_eq!(parse_int("+99", "timeout", 10, 3200), Ok(99));
        assert!(parse_int("abc", "timeout", 10, 3200).is_err());
        assert!(parse_int("99999999999", "timeout", 10, 3200).is_err());
        assert_eq!(
            parse_int("", "timeout", 10, 3200),
            Err("Argument required for timeout".into())
        );
    }

    #[test]
    fn help_text_starts_like_the_cpp() {
        let c = SinkConfig::default();
        let h = c.help_text("asha-sink-app", "oops");
        assert!(h.starts_with("oops\nImplementation of ASHA streaming protocol for pipewire.\nUsage: asha-sink-app [options]\nOptions:\n  --buffer_algorithm"));
        assert!(h.contains("--phy2m              Request 2M PHY."));
    }
}
