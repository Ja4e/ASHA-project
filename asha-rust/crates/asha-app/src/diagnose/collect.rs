// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only diagnostic collectors for system, Bluetooth, audio and ASHA.

use super::runtime::{query_sink_status_detail, read_recovery_history};
use super::*;

/// The production runner used by collectors: unbounded for the quick
/// identity/version probes, bounded for the commands that may hang.
fn production_tool_runner(
    program: &str,
    args: &[&str],
    timeout_secs: Option<u64>,
) -> Result<String, ToolError> {
    match timeout_secs {
        Some(secs) => run_tool_bounded(program, args, secs),
        None => run_tool(program, args),
    }
}

pub(super) fn collect_system() -> Section {
    let mut s = Section::new();
    // OS/distribution: /etc/os-release is the canonical, read-only source.
    s.insert(
        "os".into(),
        match std::fs::read_to_string("/etc/os-release") {
            Ok(t) => {
                let name = t
                    .lines()
                    .find(|l| l.starts_with("PRETTY_NAME="))
                    .map(|l| {
                        l.trim_start_matches("PRETTY_NAME=")
                            .trim_matches('"')
                            .to_string()
                    })
                    .unwrap_or_else(|| "unknown (os-release without PRETTY_NAME)".into());
                DiagValue::ok_str(name)
            }
            Err(e) => DiagValue::unavailable(
                format!("/etc/os-release unreadable: {e}"),
                "the distribution cannot be identified on this system",
            ),
        },
    );
    // Kernel: uname -r (read-only).
    s.insert(
        "kernel".into(),
        match run_tool("uname", &["-r"]) {
            Ok(v) if !v.trim().is_empty() => DiagValue::ok_str(v.trim().to_string()),
            Ok(_) => DiagValue::unavailable("uname returned nothing", "kernel version unknown"),
            Err(e) => DiagValue::unavailable(e.to_string(), "install the coreutils uname"),
        },
    );
    // Architecture: the compiled target of THIS binary (also a proxy
    // for the running kernel arch on a normal system).
    s.insert("arch".into(), DiagValue::ok_str(std::env::consts::ARCH));
    // Process identity: euid/egid via id -u/-g would be another tool
    // call; /proc/self/status is read-only and authoritative.
    s.insert(
        "process_identity".into(),
        match std::fs::read_to_string("/proc/self/status") {
            Ok(t) => {
                let pick = |k: &str| {
                    t.lines()
                        .find(|l| l.starts_with(k))
                        .and_then(|l| l.split_whitespace().nth(1).map(|v| v.to_string()))
                };
                let uid = pick("Uid:");
                let euid = pick("Gid:");
                match (uid, euid) {
                    (Some(u), Some(g)) => DiagValue::ok_str(format!("uid={u} gid={g}")),
                    _ => DiagValue::unavailable(
                        "/proc/self/status missing Uid:/Gid: fields",
                        "process identity unreadable",
                    ),
                }
            }
            Err(e) => DiagValue::unavailable(format!("/proc/self/status: {e}"), "identity unknown"),
        },
    );
    // Relevant permissions: bluetooth group membership (the BlueZ
    // D-Bus policy class), audio group (PipeWire), and the RT
    // scheduling class of THIS process (SCHED_OTHER = no RT).
    s.insert(
        "groups".into(),
        match run_tool("id", &["-nG"]) {
            Ok(v) => {
                let g = v.trim();
                let bt = g
                    .split_whitespace()
                    .any(|x| x == "bluetooth" || x == "netdev");
                let au = g
                    .split_whitespace()
                    .any(|x| x == "audio" || x == "pipewire");
                DiagValue::ok_str(format!(
                    "{g} (bluetooth: {}, audio: {})",
                    if bt { "member" } else { "NOT a member" },
                    if au { "member" } else { "NOT a member" }
                ))
            }
            Err(e) => DiagValue::unavailable(e.to_string(), "group membership unknown"),
        },
    );
    s.insert(
        "sched_class".into(),
        match std::fs::read_to_string("/proc/self/status") {
            Ok(t) => {
                let sc = t
                    .lines()
                    .find(|l| l.starts_with("voluntary_ctxt_switches"))
                    .is_some();
                let _ = sc;
                // sched class comes from chrt; a missing chrt is unavailable
                match run_tool("chrt", &["-p", &std::process::id().to_string()]) {
                    Ok(v) => {
                        DiagValue::ok_str(v.lines().last().unwrap_or_default().trim().to_string())
                    }
                    Err(e) => DiagValue::unavailable(e.to_string(), "install util-linux for chrt"),
                }
            }
            Err(e) => DiagValue::unavailable(format!("/proc/self/status: {e}"), "unknown"),
        },
    );
    s
}

pub(super) fn collect_bluetooth() -> Section {
    collect_bluetooth_with(&production_tool_runner)
}

pub(super) fn collect_bluetooth_with<F>(run: &F) -> Section
where
    F: Fn(&str, &[&str], Option<u64>) -> Result<String, ToolError>,
{
    let mut s = Section::new();
    // BlueZ version: bluetoothctl --version is read-only.
    s.insert(
        "bluez_version".into(),
        match run("bluetoothctl", &["--version"], None) {
            Ok(v) if !v.trim().is_empty() => DiagValue::ok_str(v.trim().to_string()),
            Ok(_) => {
                DiagValue::unavailable("bluetoothctl printed no version", "is BlueZ installed?")
            }
            Err(e) => {
                DiagValue::unavailable(e.to_string(), "install bluez (provides bluetoothctl)")
            }
        },
    );
    // Adapter identification/powered/availability: bluetoothctl show.
    // (The zbus property read of org.bluez.Adapter1 would need a live
    // bus connection; bluetoothctl show gives the same properties
    // read-only and works even when THIS process has no bus.)
    let show = match run("bluetoothctl", &["show"], Some(10)) {
        Ok(t) if t.trim().is_empty() => None,
        Ok(t) => Some(t),
        Err(e) => {
            s.insert(
                "adapter".into(),
                DiagValue::unavailable(
                    e.to_string(),
                    "bluetoothctl show failed — is bluetoothd running?",
                ),
            );
            return s;
        }
    };
    let Some(show) = show else {
        s.insert(
            "adapter".into(),
            DiagValue::unavailable(
                "bluetoothctl show printed nothing (no adapter object on the bus)",
                "is an adapter present and bluetoothd running?",
            ),
        );
        return s;
    };
    let props = parse_bluetoothctl_show(&show);
    s.insert(
        "adapter".into(),
        DiagValue::ok_str(
            props
                .get("Controller")
                .map(|v| redact(v))
                .unwrap_or_else(|| "present (address not reported)".into()),
        ),
    );
    s.insert(
        "powered".into(),
        match props.get("Powered") {
            Some(v) => DiagValue::Ok(Value::Bool(v == "yes")),
            None => DiagValue::unavailable("Powered not reported", "adapter state unknown"),
        },
    );
    s.insert(
        "discoverable".into(),
        match props.get("Discoverable") {
            Some(v) => DiagValue::Ok(Value::Bool(v == "yes")),
            None => DiagValue::unavailable("Discoverable not reported", "state unknown"),
        },
    );
    s.insert(
        "availability".into(),
        DiagValue::ok_str(
            if props.get("Powered").map(|v| v == "yes").unwrap_or(false) {
                "available"
            } else {
                "present but not powered"
            },
        ),
    );
    // Connected devices + ServicesResolved: bluetoothctl devices
    // Connected (read-only listing).
    s.insert(
        "devices_connected".into(),
        match run("bluetoothctl", &["devices", "Connected"], Some(10)) {
            Ok(t) if t.trim().is_empty() => DiagValue::ok_str("none"),
            Ok(t) => DiagValue::ok_str(
                t.lines()
                    .filter_map(|l| l.split_once(' ').map(|(_, rest)| rest.to_string()))
                    .map(|d| redact(&d))
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            Err(e) => DiagValue::unavailable(e.to_string(), "device listing failed"),
        },
    );
    // ServicesResolved requires per-device info; keep the command
    // count low: `devices Connected` then `info <mac>` per device is
    // bounded by connected count (diagnose is interactive-speed).
    s.insert(
        "services_resolved".into(),
        match run("bluetoothctl", &["devices", "Connected"], Some(10)) {
            Ok(t) if t.trim().is_empty() => DiagValue::ok_str("no connected devices"),
            Ok(t) => {
                let macs: Vec<String> = t
                    .lines()
                    .filter_map(|l| l.split_whitespace().nth(1).map(|m| m.to_string()))
                    .take(4) // bounded: at most L/R pair and a spare
                    .collect();
                let mut states = Vec::new();
                let mut failures = Vec::new();
                for mac in &macs {
                    match run("bluetoothctl", &["info", mac], Some(10)) {
                        Ok(info) => {
                            let resolved = parse_bluetoothctl_show(&info)
                                .get("ServicesResolved")
                                .cloned()
                                .unwrap_or_else(|| "not reported".into());
                            states.push(format!("{}: {}", redact(mac), resolved));
                        }
                        Err(e) => failures.push(format!("{}: {e}", redact(mac))),
                    }
                }
                if !failures.is_empty() {
                    DiagValue::unavailable(
                        format!("per-device info failed: {}", failures.join("; ")),
                        "bluetoothctl info could not read the connected device state",
                    )
                } else {
                    DiagValue::ok_str(states.join("; "))
                }
            }
            Err(e) => DiagValue::unavailable(e.to_string(), "per-device info failed"),
        },
    );
    s
}

pub(super) fn collect_audio() -> Section {
    collect_audio_with(&production_tool_runner)
}

pub(super) fn collect_audio_with<F>(run: &F) -> Section
where
    F: Fn(&str, &[&str], Option<u64>) -> Result<String, ToolError>,
{
    let mut s = Section::new();
    // PipeWire version: pw-cli --version.
    let version_line = |text: &str| -> Option<String> {
        text.lines()
            .rev()
            .find(|l| l.chars().any(|c| c.is_ascii_digit()))
            .map(|l| l.trim().to_string())
    };
    s.insert(
        "pipewire_version".into(),
        match run("pw-cli", &["--version"], None) {
            Ok(v) => version_line(&v).map(DiagValue::ok_str).unwrap_or_else(|| {
                DiagValue::unavailable("pw-cli printed no version line", "is PipeWire installed?")
            }),
            Err(e) => DiagValue::unavailable(e.to_string(), "install pipewire-tools"),
        },
    );
    s.insert(
        "wireplumber_version".into(),
        match run("wireplumber", &["--version"], None) {
            Ok(v) => version_line(&v).map(DiagValue::ok_str).unwrap_or_else(|| {
                DiagValue::unavailable(
                    "wireplumber printed no version line",
                    "is WirePlumber installed?",
                )
            }),
            Err(e) => DiagValue::unavailable(e.to_string(), "install wireplumber"),
        },
    );
    // The active audio server: check the sockets (pipewire-0,
    // pulse-native) in the runtime dir — read-only filesystem probes.
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
    let pw_sock = std::path::Path::new(&runtime).join("pipewire-0");
    let pulse_sock = std::path::Path::new(&runtime).join("pulse/native");
    s.insert(
        "audio_server".into(),
        DiagValue::ok_str(if pw_sock.exists() {
            format!("PipeWire (socket {} exists)", pw_sock.display())
        } else if pulse_sock.exists() {
            format!(
                "PulseAudio-compatible socket ({}), PipeWire socket absent",
                pulse_sock.display()
            )
        } else {
            format!("none found in {runtime}")
        }),
    );
    // Output devices: pw-dump filtered to nodes with MediaClass
    // Audio/Sink — a pure read of the object graph.
    s.insert(
        "output_devices".into(),
        match run("pw-dump", &["Node"], Some(15)) {
            Ok(t) if t.trim().is_empty() => {
                DiagValue::unavailable("pw-dump printed nothing", "is the PipeWire daemon running?")
            }
            Ok(t) => match serde_json::from_str::<Value>(&t) {
                Err(e) => DiagValue::unavailable(
                    format!("pw-dump output was not valid JSON: {e}"),
                    "is the PipeWire daemon healthy?",
                ),
                Ok(Value::Array(arr)) => {
                    let mut names: Vec<String> = Vec::new();
                    for obj in arr {
                        let class = obj
                            .pointer("/info/props/media.class")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if class.contains("Audio/Sink") || class.contains("Audio/Source") {
                            let name = obj
                                .pointer("/info/props/node.name")
                                .and_then(Value::as_str)
                                .unwrap_or("?node?");
                            names.push(format!("{name} [{class}]"));
                        }
                    }
                    if names.is_empty() {
                        DiagValue::ok_str("no audio nodes found in the graph")
                    } else {
                        DiagValue::ok_str(names.join("; "))
                    }
                }
                Ok(_) => DiagValue::unavailable(
                    "pw-dump output was not a JSON array of nodes",
                    "pw-dump Node should print an array of PipeWire objects",
                ),
            },
            Err(e) => DiagValue::unavailable(e.to_string(), "install pipewire-tools (pw-dump)"),
        },
    );
    s
}

pub(super) fn collect_asha(resolver: &Result<ConfigResolver, String>) -> Section {
    let mut s = Section::new();
    // The ASHA sink process (asha-sink-app) and the manager itself,
    // both by /proc name probe — READ-ONLY process identity, no
    // signals sent.
    let mut sink_pids = Vec::new();
    let manager_pid = std::process::id();
    if let Ok(dir) = std::fs::read_dir("/proc") {
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(pid) = name.parse::<u32>() else {
                continue;
            };
            let Ok(cmdline) = std::fs::read_to_string(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            let cmdline = cmdline.replace('\0', " ");
            if cmdline.contains("asha-sink-app") && pid != manager_pid {
                sink_pids.push(pid);
            }
        }
    }
    s.insert(
        "sink_process".into(),
        if sink_pids.is_empty() {
            DiagValue::ok_str(format!(
                "not running (probe of /proc; manager pid {manager_pid})"
            ))
        } else {
            DiagValue::ok_str(format!(
                "running, pid(s) {}",
                sink_pids
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        },
    );
    // ASHA-side fields that need a LIVE sink (L/R identification,
    // CoC state, ACP START/STOP, recovery attempts): the sink's
    // control socket now answers the read-only STATUS DETAIL query
    // (Task 5, r20 follow-up) — one output line per device carrying
    // the side object paths (L/R identity), live side states, the
    // pending ACP command, the outstanding Start's epoch, R12's
    // verified socket generation and the live CoC facts snapshot.
    // Reading it is a pure Unix-socket request/response: no ACP
    // write, no BlueZ/PipeWire method call, no session stop/start —
    // strictly read-only, exactly like the rest of this module.
    // The socket path: FORWARDING_HOLD.SOCKET_PATH resolved with the
    // sink's default control-socket fallback (empty => default path;
    // "none" => disabled/unavailable); ASHA_DIAGNOSE_SOCKET overrides.
    let detail = query_sink_status_detail(resolver);
    // A live sink answering with zero devices is a SUCCESSFUL read of
    // "nothing connected" — the fields stay unavailable (with the
    // honest reason) rather than switching to a fake OK with empty
    // values; an empty-line filter keeps the join meaningful when a
    // device IS present.
    s.insert(
        "device_left_right".to_string(),
        match &detail {
            Ok(lines) if lines.is_empty() => DiagValue::unavailable(
                "the live sink reports no connected devices".to_string(),
                "connect a hearing aid; the L/R identity is the sink's                  STATUS DETAIL view".to_string(),
            ),
            Ok(lines) => DiagValue::ok_str(lines.join("; ")),
            Err(reason) => DiagValue::unavailable(
                reason.clone(),
                "run the sink with --control_socket set and a device connected".to_string(),
            ),
        },
    );
    s.insert(
        "coc_state".to_string(),
        match &detail {
            Ok(lines) => {
                // The CoC facts are embedded per side in the detail
                // lines ("coc=gen=...,connected=...,snd_mtu=...").
                let coc: Vec<String> = lines
                    .iter()
                    .filter(|l| l.contains("coc="))
                    .map(|l| {
                        l.split(" coc=").nth(1).map(|c| format!("coc={c}"))
                            .unwrap_or_else(|| "coc=none-reported".to_string())
                    })
                    .collect();
                if coc.is_empty() {
                    DiagValue::unavailable(
                        "the sink reported no sides (no device connected)".to_string(),
                        "connect a hearing aid and re-run --diagnose".to_string(),
                    )
                } else {
                    DiagValue::ok_str(coc.join(" | "))
                }
            }
            Err(reason) => DiagValue::unavailable(
                reason.clone(),
                "the L2CAP CoC state lives in the sink's BlueZ session;                  read it through the sink's control socket".to_string(),
            ),
        },
    );
    s.insert(
        "acp_start_stop".to_string(),
        match &detail {
            Ok(lines) => {
                let acp: Vec<String> = lines
                    .iter()
                    .filter_map(|l| {
                        l.split_once("device=").map(|(_, rest)| {
                            format!("device={rest}")
                        })
                    })
                    .collect();
                if acp.is_empty() {
                    DiagValue::unavailable(
                        "the sink reported no devices (no START/STOP state to show)".to_string(),
                        "connect a hearing aid and re-run --diagnose".to_string(),
                    )
                } else {
                    DiagValue::ok_str(acp.join(" | "))
                }
            }
            Err(reason) => DiagValue::unavailable(
                reason.clone(),
                "the ACP START/STOP state is per-device streaming state inside the sink;                  read it through the sink's control socket".to_string(),
            ),
        },
    );
    // [T2 closing] The manager's recovery HISTORY is now on disk:
    // every [TIMELINE] event also (best-effort, atomically) writes
    // the bounded newest-first snapshot to the state directory's
    // asha_recovery_history.json — the same file this diagnose
    // process reads below. That closes the last "log-lines-only"
    // gap: recent attempts, timestamps, outcomes and failure notes
    // are a single --diagnose invocation away. The in-flight view
    // (rejected_starts) still comes from the live sink above; the
    // full forever history is still the log (the mirror is a 64-entry
    // ring — a snapshot, not an archive).
    let history = read_recovery_history(resolver);
    s.insert(
        "recovery_attempts".to_string(),
        {
            match (&history, &detail) {
                (Ok(h), _) if !h.is_empty() => {
                    let lines: Vec<String> = h
                        .iter()
                        .map(|e| {
                            format!(
                                "t+{:.1}s {} mac={} gen={} attempt={} delay={} recovery={} src={} {}",
                                e.elapsed_s,
                                e.event,
                                e.mac,
                                e.generation,
                                e.attempt.map(|a| a.to_string()).unwrap_or_else(|| "-".into()),
                                e.delay_s.map(|d| format!("{d:.1}s")).unwrap_or_else(|| "-".into()),
                                e.recovery_so_far_s
                                    .map(|d| format!("{d:.1}s"))
                                    .unwrap_or_else(|| "-".into()),
                                e.source,
                                e.note
                            )
                        })
                        .collect();
                    DiagValue::ok_str(lines.join(" | "))
                }
                (Ok(_), Ok(lines)) if !lines.is_empty() => {
                    // No manager history yet, but a live sink session
                    // with sides: report the in-flight view.
                    let rej: Vec<String> = lines
                        .iter()
                        .filter_map(|l| {
                            l.split_once("rejected_starts=").map(|(pre, post)| {
                                format!("{} rejected_starts={}", pre.rsplit("path=").next().unwrap_or(pre), post)
                            })
                        })
                        .collect();
                    if rej.is_empty() {
                        DiagValue::unavailable(
                            "no recovery history recorded and no attempts in flight".to_string(),
                            "the timeline ring (asha_recovery_history.json) fills as [TIMELINE] events occur;                              the full history is the manager log's [TIMELINE] lines".to_string(),
                        )
                    } else {
                        DiagValue::ok_str(rej.join(" | "))
                    }
                }
                (Ok(_), _) => DiagValue::unavailable(
                    "no recovery history recorded and no live sink session".to_string(),
                    "the timeline ring fills as [TIMELINE] events occur".to_string(),
                ),
                (Err(reason), _) => DiagValue::unavailable(
                    reason.clone(),
                    "the manager writes the bounded history (asha_recovery_history.json) after every                      [TIMELINE] event; is a manager running under this LOCK.DIR?".to_string(),
                ),
            }
        },
    );
    s
}
