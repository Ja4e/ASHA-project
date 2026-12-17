// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Startup / shutdown / restart time and idle resource use of the REAL
//! `asha-sink-app` process against an isolated live PipeWire graph
//!. Timings are recorded, never asserted as real-time
//! claims; only gross sanity bounds are asserted. `ASHA_PERF_OUT=<file>`
//! keeps the numbers. (No device exists in this setup: idle figures.)
#[path = "../../asha-sink/tests/common/live_graph.rs"]
mod live_graph;

use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use live_graph::{ChildGuard, LiveGraph};

const SINK: &str = env!("CARGO_BIN_EXE_asha-sink-app");

fn spawn(graph: &LiveGraph, sock: &str) -> (ChildGuard, Receiver<String>) {
    let bus = format!("unix:path={}", graph.runtime_dir.join("bus").display());
    let mut child = graph
        .command(SINK)
        .args([
            "--control_socket",
            sock,
            "--volume",
            "-64",
            "--buffer_algorithm",
            "threaded",
            "--timeout",
            "200",
        ])
        .env("DBUS_SYSTEM_BUS_ADDRESS", bus)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for l in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                return;
            }
        }
    });
    (ChildGuard::new(child), rx)
}

fn wait_started(rx: &Receiver<String>) {
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let l = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .expect("started line");
        if l.contains("asha-sink: started") {
            return;
        }
    }
}

fn proc_field(pid: u32, key: &str) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let after = &stat[stat.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = after.split_whitespace().collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

#[test]
fn real_process_startup_shutdown_restart_and_idle_resources() {
    let Some(graph) = LiveGraph::start(16_000, 1024) else {
        return;
    };
    let sock = graph.path().join("control.sock").display().to_string();
    let mut startups = Vec::new();
    let mut shutdowns = Vec::new();
    let mut restarts = Vec::new();
    let mut idle = serde_json::Value::Null;
    for i in 0..7 {
        let t = Instant::now();
        let (mut child, rx) = spawn(&graph, &sock);
        wait_started(&rx);
        let startup = t.elapsed().as_secs_f64() * 1e3;
        let pid = child.id();
        if i == 3 {
            // Idle resource profile over 5 s.
            let (c0, w0) = (cpu_ticks(pid), Instant::now());
            std::thread::sleep(Duration::from_secs(5));
            let ticks_per_s = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
            idle = serde_json::json!({
                "idle_cpu_percent": (cpu_ticks(pid) - c0) as f64 / ticks_per_s / w0.elapsed().as_secs_f64() * 100.0,
                "rss_kb": proc_field(pid, "VmRSS:"),
                "threads": proc_field(pid, "Threads:"),
                "vm_peak_kb": proc_field(pid, "VmPeak:"),
            });
        }
        let t = Instant::now();
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        let status = LiveGraph::wait_exit(&mut child, Duration::from_secs(10)).expect("exit");
        let shutdown = t.elapsed().as_secs_f64() * 1e3;
        assert!(status.success(), "{status:?}");
        startups.push(startup);
        shutdowns.push(shutdown);
        // Restart time: stop -> next process "started" is measured by the next loop's startup.
        restarts.push(shutdown + startups.last().copied().unwrap_or(0.0));
    }
    let stat = |v: &[f64]| {
        let mut s = v.to_vec();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        serde_json::json!({"min": s[0], "median": s[s.len() / 2], "max": s[s.len() - 1], "n": s.len()})
    };
    let out = serde_json::json!({
        "environment": "REAL asha-sink-app process (release binary) + live isolated PipeWire; no devices",
        "startup_to_started_ms": stat(&startups),
        "sigterm_to_exit_ms": stat(&shutdowns),
        "restart_cycle_ms (shutdown + next startup)": stat(&restarts),
        "idle": idle,
    });
    eprintln!("PROC-PERF {out}");
    if let Ok(path) = std::env::var("ASHA_PERF_OUT") {
        std::fs::write(path, serde_json::to_string_pretty(&out).unwrap()).unwrap();
    }
    assert!(shutdowns.iter().all(|s| *s < 5000.0), "{shutdowns:?}");
}
