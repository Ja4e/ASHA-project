// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `diagnose.rs`.

use super::collect::{collect_audio_with, collect_bluetooth_with};
use super::*;

#[test]
fn tri_state_never_fakes_a_negative() {
    let u = DiagValue::unavailable("tool missing", "install it");
    assert_ne!(u, DiagValue::Ok(Value::Bool(false)));
    match u.to_json() {
        Value::Object(m) => {
            assert!(m.contains_key("unavailable"));
            assert!(m.contains_key("hint"));
            assert!(!m.contains_key("value"));
        }
        _ => panic!("json shape"),
    }
    assert!(u
        .render(0)
        .starts_with("unavailable (tool missing) — install it"));
}

#[test]
fn ok_value_renders_both_modes() {
    let o = DiagValue::ok_str("1.2.3");
    assert_eq!(o.to_json(), json!({"value": "1.2.3"}));
    assert_eq!(o.render(0), "1.2.3");
    let b = DiagValue::Ok(Value::Bool(false));
    assert_eq!(b.render(0), "false"); // a REAL negative, not unavailable
}

#[test]
fn bluetoothctl_show_parser_reads_the_standard_shape() {
    let text = "Controller 11:22:33:44:55:66\n\
                 \tName: example\n\
                 \tPowered: yes\n\
                 \tDiscoverable: no\n";
    let m = parse_bluetoothctl_show(text);
    assert_eq!(
        m.get("Controller").map(String::as_str),
        Some("11:22:33:44:55:66")
    );
    assert_eq!(m.get("Powered").map(String::as_str), Some("yes"));
    assert_eq!(m.get("Discoverable").map(String::as_str), Some("no"));
}

#[test]
fn collect_sections_are_independent() {
    // On this sandbox: no bluetoothctl, likely no pw-cli — every
    // affected field must be Unavailable (not Ok(false)), and the
    // section must still contain the fields it COULD collect.
    let d = Diagnostics::collect();
    for sec in [&d.system, &d.bluetooth, &d.audio, &d.asha, &d.runtime] {
        assert!(!sec.is_empty(), "a section must never be dropped wholesale");
    }
    // System section must have collected something real.
    assert!(matches!(d.system["arch"], DiagValue::Ok(_)));
    // JSON round-trip: every section serializes.
    let j = d.to_json();
    assert!(j["diagnostics"]["system"]["arch"]["value"].is_string());
}

#[test]
fn bounded_tool_kill_reports_unavailable_not_hang() {
    // `sleep` will not answer in 0s: the bounded runner must
    // kill it and return Err (which the collectors map to
    // Unavailable), never hang.
    let r = run_tool_bounded("sleep", &["5"], 0);
    let err = r.expect_err("sleep must time out with a zero-second deadline");
    assert_eq!(err.kind, ToolErrorKind::Timeout);
    let msg = err.to_string();
    assert!(msg.contains("did not answer"), "{msg}");
    assert!(msg.contains("(killed)"), "{msg}");
}

fn run_shell(script: &str, timeout: Duration) -> Result<CapturedTool, ToolError> {
    run_tool_capture("sh", &["-c", script], Some(timeout))
}

fn install_fake_tool(dir: &std::path::Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn subprocess_drains_large_stdout_beyond_pipe_buffer() {
    const BYTES: usize = 256 * 1024;
    let script = format!("yes stdout-payload-0123456789 | head -c {BYTES}");
    let captured = run_shell(&script, Duration::from_secs(10))
        .expect("large stdout must be drained concurrently, not deadlock");
    assert!(captured.status.success());
    assert_eq!(captured.output.stdout.len(), BYTES);
    assert_eq!(captured.output.stderr, "");
    assert!(!captured.output.stdout_truncated);
    assert!(!captured.output.stderr_truncated);
    assert!(captured
        .output
        .stdout
        .starts_with("stdout-payload-0123456789\n"));
    // The wrapper must preserve successful output compatibility.
    let wrapped = run_tool_bounded("sh", &["-c", &script], 10).expect("bounded wrapper");
    assert_eq!(wrapped.len(), BYTES);
}

#[test]
fn subprocess_drains_large_stderr_beyond_pipe_buffer() {
    const BYTES: usize = 256 * 1024;
    let script = format!("yes stderr-payload-0123456789 | head -c {BYTES} >&2");
    let captured = run_shell(&script, Duration::from_secs(10))
        .expect("large stderr must be drained concurrently, not deadlock");
    assert!(captured.status.success());
    assert_eq!(captured.output.stdout, "");
    assert_eq!(captured.output.stderr.len(), BYTES);
    assert!(!captured.output.stdout_truncated);
    assert!(!captured.output.stderr_truncated);
    assert!(captured
        .output
        .stderr
        .starts_with("stderr-payload-0123456789\n"));
    let wrapped = run_tool_bounded("sh", &["-c", &script], 10).expect("bounded wrapper");
    assert_eq!(wrapped.len(), BYTES);
}

#[test]
fn subprocess_drains_simultaneous_large_stdout_and_stderr() {
    const BYTES: usize = 256 * 1024;
    let script = format!(
        "yes out-line-0123456789 | head -c {BYTES} & p1=$!; \
         yes err-line-0123456789 | head -c {BYTES} >&2 & p2=$!; \
         wait $p1; a=$?; wait $p2; b=$?; [ $a -eq 0 ] && [ $b -eq 0 ]"
    );
    let captured = run_shell(&script, Duration::from_secs(10))
        .expect("simultaneous stdout/stderr must be drained concurrently");
    assert!(captured.status.success());
    assert_eq!(captured.output.stdout.len(), BYTES);
    assert_eq!(captured.output.stderr.len(), BYTES);
    assert!(captured.output.stdout.starts_with("out-line-0123456789\n"));
    assert!(captured.output.stderr.starts_with("err-line-0123456789\n"));
    assert!(!captured.output.truncated());
}

#[test]
fn subprocess_preserves_output_written_before_and_during_exit() {
    let script = "printf 'first-'; sleep 0.05; \
                  printf 'second'; printf 'err-first' >&2; \
                  sleep 0.02; printf 'err-second' >&2";
    let captured = run_shell(script, Duration::from_secs(2)).expect("partial output then success");
    assert!(captured.status.success());
    assert_eq!(captured.output.stdout, "first-second");
    assert_eq!(captured.output.stderr, "err-firsterr-second");
}

#[test]
fn subprocess_child_closing_streams_early_is_handled() {
    let ok = run_shell("exec 1>&- 2>&-; sleep 0.05; exit 0", Duration::from_secs(2))
        .expect("early EOF on both pipes is normal");
    assert!(ok.output.stdout.is_empty());
    assert!(ok.output.stderr.is_empty());

    let err = run_shell("exec 1>&- 2>&-; sleep 0.05; exit 4", Duration::from_secs(2))
        .expect_err("exit status must still be checked after early stream EOF");
    assert_eq!(err.kind, ToolErrorKind::ExitStatus);
    assert_eq!(err.status.and_then(|s| s.code()), Some(4));
}

#[test]
fn successful_empty_output_is_ok_and_distinct_from_failure() {
    let ok = run_tool_capture("sh", &["-c", "exit 0"], Some(Duration::from_secs(2)))
        .expect("exit zero with empty streams is a successful result");
    assert!(ok.status.success());
    assert_eq!(ok.output.combined(), "");
    assert!(!ok.output.truncated());
    assert_eq!(run_tool_bounded("true", &[], 2).expect("true succeeds"), "");

    let err = run_tool_bounded("false", &[], 2).expect_err("false must not be treated as success");
    assert_eq!(err.kind, ToolErrorKind::ExitStatus);
    assert_eq!(err.status.and_then(|s| s.code()), Some(1));
    assert!(err.output.stdout.is_empty());
    assert!(err.output.stderr.is_empty());
    let msg = err.to_string();
    assert!(msg.contains("`false` failed"), "{msg}");
    assert!(msg.contains("exit status"), "{msg}");
    assert!(msg.contains("stdout: <empty>"), "{msg}");
    assert!(msg.contains("stderr: <empty>"), "{msg}");
}

#[test]
fn nonzero_exit_reports_status_stdout_and_stderr() {
    let cases = [
        (
            "printf 'only-stderr\\n' >&2; exit 3",
            "",
            "only-stderr\n",
            Some(3),
        ),
        ("printf 'only-stdout'; exit 7", "only-stdout", "", Some(7)),
        (
            "printf 'both-out'; printf 'both-err' >&2; exit 5",
            "both-out",
            "both-err",
            Some(5),
        ),
    ];
    for (script, expect_out, expect_err, code) in cases {
        let err = run_tool_capture("sh", &["-c", script], Some(Duration::from_secs(2)))
            .expect_err("nonzero exit must be an error");
        assert_eq!(err.kind, ToolErrorKind::ExitStatus, "{script}");
        assert_eq!(err.status.and_then(|s| s.code()), code, "{script}");
        assert_eq!(err.output.stdout, expect_out, "{script}");
        assert_eq!(err.output.stderr, expect_err, "{script}");
        let msg = err.to_string();
        assert!(msg.contains("sh -c"), "{msg}");
        assert!(msg.contains("failed"), "{msg}");
        assert!(msg.contains("exit status"), "{msg}");
        if expect_out.is_empty() {
            assert!(msg.contains("stdout: <empty>"), "{msg}");
        } else {
            assert!(msg.contains(expect_out), "{msg}");
        }
        if expect_err.is_empty() {
            assert!(msg.contains("stderr: <empty>"), "{msg}");
        } else {
            assert!(msg.contains(expect_err), "{msg}");
        }
    }

    // The wrapper must not return stdout from a failed command as if it
    // were successful diagnostic data.
    let err = run_tool_bounded("sh", &["-c", "printf 'error text'; exit 9"], 2)
        .expect_err("nonzero exit through wrapper");
    assert_eq!(err.kind, ToolErrorKind::ExitStatus);
    let msg = err.to_string();
    assert!(msg.contains("error text"), "{msg}");
    assert!(msg.contains("exit status"), "{msg}");
}

#[test]
fn spawn_failure_and_invalid_executable_are_spawn_errors() {
    let err = run_tool_bounded("asha-definitely-missing-tool", &["arg"], 1)
        .expect_err("missing executable must fail");
    assert_eq!(err.kind, ToolErrorKind::Spawn);
    let msg = err.to_string();
    assert!(
        msg.contains("`asha-definitely-missing-tool` could not be run"),
        "{msg}"
    );
    assert!(!msg.contains("exit status"), "{msg}");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-executable");
    std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
    let err = run_tool_bounded(path.to_str().unwrap(), &[], 1)
        .expect_err("non-executable file must fail to spawn");
    assert_eq!(err.kind, ToolErrorKind::Spawn, "{err}");
    assert!(err.to_string().contains("could not be run"), "{err}");
}

#[test]
fn timeout_kills_and_reaps_child_and_cleans_up_readers() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("child.pid");
    let script = format!("echo $$ > '{}'; exec sleep 30", pidfile.display());
    let started = Instant::now();
    let err = run_tool_capture("sh", &["-c", &script], Some(Duration::from_millis(120)))
        .expect_err("sleep must time out");
    let elapsed = started.elapsed();
    assert_eq!(err.kind, ToolErrorKind::Timeout, "{err}");
    assert!(
        elapsed >= Duration::from_millis(100),
        "returned before the deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "timeout cleanup hung: {elapsed:?}"
    );
    let status = err.status.expect("killed child status was reaped");
    assert!(!status.success());
    assert!(
        status.code().is_none(),
        "expected signal termination, got {status}"
    );
    let msg = err.to_string();
    assert!(msg.contains("did not answer within"), "{msg}");
    assert!(msg.contains("(killed)"), "{msg}");
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "child {pid} was not reaped"
    );
}

#[test]
fn timeout_with_continuous_output_does_not_restart_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("streaming.pid");
    let script = format!(
        "echo $$ > '{}'; while :; do printf 'out-line\\n'; printf 'err-line\\n' >&2; done",
        pidfile.display()
    );
    let started = Instant::now();
    let err = run_tool_capture("sh", &["-c", &script], Some(Duration::from_millis(200)))
        .expect_err("continuous output must still time out");
    let elapsed = started.elapsed();
    assert_eq!(err.kind, ToolErrorKind::Timeout, "{err}");
    assert!(
        elapsed < Duration::from_secs(5),
        "continuous output restarted the deadline: {elapsed:?}"
    );
    assert!(
        !err.output.stdout.is_empty(),
        "partial stdout should be preserved"
    );
    assert!(
        !err.output.stderr.is_empty(),
        "partial stderr should be preserved"
    );
    let msg = err.to_string();
    assert!(msg.contains("did not answer"), "{msg}");
    assert!(msg.contains("stdout: out-line"), "{msg}");
    assert!(msg.contains("stderr: err-line"), "{msg}");
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "streaming child {pid} was not reaped"
    );
}

#[test]
fn capture_limit_bounds_both_streams_and_continues_draining() {
    let total = TOOL_CAPTURE_LIMIT + 64 * 1024;
    let script = format!(
        "yes abcdefghij | head -c {total} & p1=$!; \
         yes 0123456789 | head -c {total} >&2 & p2=$!; \
         wait $p1; a=$?; wait $p2; b=$?; [ $a -eq 0 ] && [ $b -eq 0 ]"
    );
    let err = run_shell(&script, Duration::from_secs(15))
        .expect_err("excess output must be reported as truncated");
    assert_eq!(err.kind, ToolErrorKind::Truncated, "{err}");
    assert!(
        err.status.map(|s| s.success()).unwrap_or(false),
        "child should complete successfully: {err}"
    );
    assert_eq!(err.output.stdout.len(), TOOL_CAPTURE_LIMIT);
    assert_eq!(err.output.stderr.len(), TOOL_CAPTURE_LIMIT);
    assert!(err.output.stdout_truncated);
    assert!(err.output.stderr_truncated);
    assert_eq!(
        err.output.stdout_omitted,
        (total - TOOL_CAPTURE_LIMIT) as u64
    );
    assert_eq!(
        err.output.stderr_omitted,
        (total - TOOL_CAPTURE_LIMIT) as u64
    );
    assert!(err.output.stdout.starts_with("abcdefghij\n"));
    assert!(err.output.stderr.starts_with("0123456789\n"));
    let msg = err.to_string();
    assert!(msg.contains("capture limit"), "{msg}");
    assert!(msg.contains("truncated; 65536 bytes omitted"), "{msg}");
    assert!(msg.contains("stdout: abcdefghij"), "{msg}");
    assert!(msg.contains("stderr: 0123456789"), "{msg}");
}

#[test]
fn descendant_holding_pipe_is_bounded_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("descendant.pid");
    let script = format!("sleep 2 & echo $! > '{}'; exit 0", pidfile.display());
    let started = Instant::now();
    let err = run_tool_capture("sh", &["-c", &script], Some(Duration::from_secs(5)))
        .expect_err("a descendant holding the pipes open must not be silently waited on");
    let elapsed = started.elapsed();
    assert_eq!(err.kind, ToolErrorKind::Capture, "{err}");
    assert_eq!(err.status.and_then(|s| s.code()), Some(0));
    assert!(err.to_string().contains("did not reach EOF"), "{err}");
    assert!(
        elapsed >= TOOL_DRAIN_GRACE && elapsed < Duration::from_secs(2),
        "drain grace was not bounded: {elapsed:?}"
    );
    if let Ok(pid) = std::fs::read_to_string(&pidfile) {
        if let Ok(pid) = pid.trim().parse::<i32>() {
            // SAFETY: kill(2) on the test descendant's pid; best-effort
            // cleanup so the test leaves no background process behind.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

#[test]
fn diagnose_resolver_honours_cli_config_lock_dir_and_forwarding_socket() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let sock = dir.path().join("control.sock");
    let cfg = dir.path().join("config.json");
    let body = json!({
        "LOCK": { "DIR": state.to_string_lossy() },
        "ASHA": {
            "FORWARDING": {
                "HOLD": { "SOCKET_PATH": sock.to_string_lossy() }
            }
        }
    });
    std::fs::write(&cfg, serde_json::to_vec(&body).unwrap()).unwrap();
    let mut cli = HashMap::new();
    cli.insert("config_file".to_string(), json!(cfg.to_string_lossy()));
    let env: Arc<dyn EnvLookup> = Arc::new(HashMap::<String, String>::new());
    let resolver = load_diagnostic_resolver_with(env, &cli)
        .expect("CLI --config resolver loads the file tier");
    assert_eq!(crate::config::lock_dir(&resolver), state);
    let settings = crate::app::forwarding::ForwardingHoldSettings::from_resolver(&resolver);
    assert_eq!(settings.resolved_path(), sock.to_string_lossy());
    assert_eq!(
        resolve_control_socket(&Ok(resolver)).unwrap(),
        sock.to_string_lossy()
    );
}

#[test]
fn missing_cli_config_file_is_an_error_not_a_silent_default() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("does-not-exist.json");
    let mut cli = HashMap::new();
    cli.insert("config_file".to_string(), json!(missing.to_string_lossy()));
    let env: Arc<dyn EnvLookup> = Arc::new(HashMap::<String, String>::new());
    let err = match load_diagnostic_resolver_with(env, &cli) {
        Ok(_) => panic!("missing --config must be an error"),
        Err(e) => e,
    };
    assert!(err.contains("does not exist"), "{err}");
}

#[test]
fn history_path_uses_lock_dir_from_the_resolver() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = serde_json::Map::new();
    let mut lock = serde_json::Map::new();
    lock.insert(
        "DIR".to_string(),
        Value::String(dir.path().to_string_lossy().into_owned()),
    );
    file.insert("LOCK".to_string(), Value::Object(lock));
    let env: Arc<dyn EnvLookup> = Arc::new(HashMap::<String, String>::new());
    let loader =
        asha_config::ConfigLoader::with_env(Box::new(EnvRef(env)), None, None, Some(file), None)
            .unwrap();
    let resolver = Ok(ConfigResolver::new(loader));
    let path = resolve_history_path(&resolver).unwrap();
    assert_eq!(path, dir.path().join("asha_recovery_history.json"));
    let entries = json!([{
        "elapsed_s": 1.5,
        "event": "DeviceLost",
        "mac": "AA:BB:CC:DD:EE:FF",
        "generation": 2,
        "attempt": null,
        "delay_s": null,
        "recovery_so_far_s": null,
        "source": "app",
        "note": "probe"
    }]);
    std::fs::write(&path, serde_json::to_vec(&entries).unwrap()).unwrap();
    let parsed = read_recovery_history(&resolver).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].event, "DeviceLost");
}

#[test]
fn status_detail_parser_is_strict_about_count_shape_and_errors() {
    use DetailParse::{Complete, Incomplete};
    assert_eq!(parse_status_detail_response(""), Incomplete);
    assert_eq!(
        parse_status_detail_response("OK DETAIL 0\n"),
        Complete(Ok(Vec::new()))
    );
    assert_eq!(
        parse_status_detail_response("OK DETAIL 2\nDETAIL left coc=ok\n"),
        Incomplete,
        "partial bodies wait for the remaining lines"
    );
    assert_eq!(
        parse_status_detail_response("OK DETAIL 2\nDETAIL left coc=ok\nDETAIL right coc=none\n"),
        Complete(Ok(vec![
            "left coc=ok".to_string(),
            "right coc=none".to_string()
        ]))
    );
    // Malformed header / count / body / extra lines:
    for bad in [
        "OK PONG\n",
        "OK DETAIL\n",
        "OK DETAIL x\n",
        "OK DETAIL -1\n",
        "OK DETAIL 1 extra\n",
        "OK DETAIL 0\nDETAIL unexpected\n",
        "OK DETAIL 1\nWRONG device\n",
        "OK DETAIL 1\nDETAIL \n",
        "OK DETAIL 1\nDETAIL left\nDETAIL extra\n",
        "ERR\n",
    ] {
        match parse_status_detail_response(bad) {
            Complete(Err(_)) => {}
            other => panic!("expected malformed error for {bad:?}, got {other:?}"),
        }
    }
    // Protocol-level error replies map to Err (unavailable), never
    // Ok(empty).
    for (line, needle) in [
        ("ERR NO_DETAIL\n", "no stream-detail"),
        ("ERR NO_STREAM_CONTROL\n", "without stream control"),
        ("ERR UNKNOWN_COMMAND\n", "does not support"),
    ] {
        match parse_status_detail_response(line) {
            Complete(Err(e)) => assert!(e.contains(needle), "{e}"),
            other => panic!("expected Err for {line:?}, got {other:?}"),
        }
    }
}

fn run_detail_server(
    response: &'static [u8],
    hold_open: Duration,
    timeout: Duration,
) -> (Result<Vec<String>, String>, Vec<u8>) {
    use std::io::{Read, Write};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control.sock");
    let path_s = path.to_string_lossy().into_owned();
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut req = [0u8; 64];
        let n = stream.read(&mut req).unwrap_or(0);
        let _ = tx.send(req[..n].to_vec());
        let _ = stream.write_all(response);
        let _ = stream.flush();
        if !hold_open.is_zero() {
            std::thread::sleep(hold_open);
        }
    });
    let result = query_sink_status_detail_at(&path_s, timeout);
    let req = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let _ = handle.join();
    (result, req)
}

#[test]
fn status_detail_query_roundtrips_and_rejects_failures() {
    let (res, req) = run_detail_server(
        b"OK DETAIL 2\nDETAIL left coc=gen=1\nDETAIL right coc=gen=2\n",
        Duration::ZERO,
        Duration::from_secs(1),
    );
    assert_eq!(req, b"STATUS DETAIL\n");
    assert_eq!(
        res.unwrap(),
        vec!["left coc=gen=1".to_string(), "right coc=gen=2".to_string()]
    );

    let (res, _) = run_detail_server(
        b"OK DETAIL 0\n",
        Duration::from_millis(150),
        Duration::from_secs(1),
    );
    assert_eq!(res.unwrap(), Vec::<String>::new(), "explicit empty");

    for (wire, needle) in [
        (&b"ERR NO_DETAIL\n"[..], "no stream-detail"),
        (&b"ERR NO_STREAM_CONTROL\n"[..], "without stream control"),
        (&b"ERR UNKNOWN_COMMAND\n"[..], "does not support"),
        (&b"OK DETAIL x\n"[..], "invalid device count"),
        (&b"OK DETAIL 2\nDETAIL only\n"[..], "closed before"),
        (&b"OK DETAIL 1\nDETAIL \n"[..], "empty DETAIL"),
    ] {
        let (res, _) = run_detail_server(wire, Duration::ZERO, Duration::from_secs(1));
        let err = res.expect_err(&format!(
            "expected Err for {:?}",
            String::from_utf8_lossy(wire)
        ));
        assert!(err.contains(needle), "{err} should contain {needle}");
    }

    // A stalled peer times out honestly instead of hanging or
    // returning Ok(empty).
    let (res, req) = run_detail_server(b"", Duration::from_millis(250), Duration::from_millis(80));
    assert_eq!(req, b"STATUS DETAIL\n");
    let err = res.unwrap_err();
    assert!(err.contains("timed out"), "{err}");

    // Peer closes without any response: transport error, not empty.
    let (res, _) = run_detail_server(b"", Duration::ZERO, Duration::from_secs(1));
    assert!(res.is_err(), "closed socket is an error: {res:?}");

    // Missing socket: transport error.
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("definitely-missing.sock");
    let missing = missing.to_str().unwrap();
    let err = query_sink_status_detail_at(missing, Duration::from_millis(100)).unwrap_err();
    assert!(err.contains("no live sink control socket"), "{err}");
}

fn fake_tool_runner(
    dir: &std::path::Path,
) -> impl Fn(&str, &[&str], Option<u64>) -> Result<String, ToolError> + '_ {
    move |program, args, timeout_secs| {
        let path = dir.join(program);
        let path = path.to_str().expect("temporary fake-tool path is UTF-8");
        match timeout_secs {
            Some(secs) => run_tool_bounded(path, args, secs),
            None => run_tool(path, args),
        }
    }
}

#[test]
fn failed_pw_dump_maps_to_unavailable_not_empty_graph() {
    let dir = tempfile::tempdir().unwrap();
    install_fake_tool(
        dir.path(),
        "pw-dump",
        "printf '{\"error\":\"daemon not running\"}\\n'; \
         printf 'pw-dump: connect failed\\n' >&2; exit 3",
    );
    install_fake_tool(dir.path(), "pw-cli", "printf 'pw-cli 1.6.12\\n'");
    install_fake_tool(dir.path(), "wireplumber", "printf 'WirePlumber 0.5.21\\n'");
    let runner = fake_tool_runner(dir.path());
    let audio = collect_audio_with(&runner);
    match &audio["output_devices"] {
        DiagValue::Unavailable { reason, .. } => {
            assert!(reason.contains("pw-dump"), "{reason}");
            assert!(reason.contains("exit status"), "{reason}");
            assert!(reason.contains("daemon not running"), "{reason}");
            assert!(reason.contains("connect failed"), "{reason}");
            assert!(reason.contains("stdout:"), "{reason}");
            assert!(reason.contains("stderr:"), "{reason}");
        }
        other => panic!("failed pw-dump must be unavailable, got {other:?}"),
    }
    match &audio["pipewire_version"] {
        DiagValue::Ok(Value::String(v)) => assert_eq!(v, "pw-cli 1.6.12"),
        other => panic!("expected successful pw-cli version, got {other:?}"),
    }
    match &audio["wireplumber_version"] {
        DiagValue::Ok(Value::String(v)) => assert_eq!(v, "WirePlumber 0.5.21"),
        other => panic!("expected successful wireplumber version, got {other:?}"),
    }
}

#[test]
fn pw_dump_invalid_json_and_non_array_are_unavailable_not_empty_graph() {
    let dir = tempfile::tempdir().unwrap();
    install_fake_tool(dir.path(), "pw-cli", "printf 'pw-cli 1.6.12\\n'");
    install_fake_tool(dir.path(), "wireplumber", "printf 'WirePlumber 0.5.21\\n'");
    install_fake_tool(
        dir.path(),
        "pw-dump",
        "printf 'pw-dump: error message on stdout\\n'",
    );
    let runner = fake_tool_runner(dir.path());
    let audio = collect_audio_with(&runner);
    match &audio["output_devices"] {
        DiagValue::Unavailable { reason, .. } => {
            assert!(reason.contains("not valid JSON"), "{reason}");
        }
        other => panic!("invalid JSON must be unavailable, got {other:?}"),
    }

    install_fake_tool(dir.path(), "pw-dump", "printf '\"hello\"\\n'");
    let audio = collect_audio_with(&runner);
    match &audio["output_devices"] {
        DiagValue::Unavailable { reason, .. } => {
            assert!(reason.contains("not a JSON array"), "{reason}");
        }
        other => panic!("non-array JSON must be unavailable, got {other:?}"),
    }

    install_fake_tool(dir.path(), "pw-dump", "printf '[]\\n'");
    let audio = collect_audio_with(&runner);
    match &audio["output_devices"] {
        DiagValue::Ok(Value::String(v)) => {
            assert_eq!(v, "no audio nodes found in the graph");
        }
        other => panic!("successful empty node array must be Ok, got {other:?}"),
    }
}

#[test]
fn failed_version_queries_keep_program_status_and_streams() {
    let dir = tempfile::tempdir().unwrap();
    install_fake_tool(
        dir.path(),
        "pw-cli",
        "printf 'pw-cli error text\\n'; \
         printf 'pw-cli: cannot connect to PipeWire\\n' >&2; exit 2",
    );
    install_fake_tool(dir.path(), "wireplumber", "printf 'WirePlumber 0.5.21\\n'");
    install_fake_tool(dir.path(), "pw-dump", "printf '[]\\n'");
    let runner = fake_tool_runner(dir.path());
    let audio = collect_audio_with(&runner);
    match &audio["pipewire_version"] {
        DiagValue::Unavailable { reason, .. } => {
            assert!(reason.contains("pw-cli"), "{reason}");
            assert!(reason.contains("--version"), "{reason}");
            assert!(reason.contains("exit status"), "{reason}");
            assert!(reason.contains("pw-cli error text"), "{reason}");
            assert!(reason.contains("cannot connect to PipeWire"), "{reason}");
        }
        other => panic!("failed version query must be unavailable, got {other:?}"),
    }
    match &audio["wireplumber_version"] {
        DiagValue::Ok(Value::String(v)) => assert_eq!(v, "WirePlumber 0.5.21"),
        other => panic!("healthy version query must stay Ok, got {other:?}"),
    }
}

#[test]
fn successful_empty_bluetooth_output_is_ok_not_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    install_fake_tool(
        dir.path(),
        "bluetoothctl",
        "case \"$1\" in\n\
         --version) printf 'bluetoothctl: 5.79\\n' ;;\n\
         show) printf 'Controller 11:22:33:44:55:66\\n\\tPowered: yes\\n\\tDiscoverable: no\\n' ;;\n\
         devices) exit 0 ;;\n\
         *) exit 1 ;;\n\
         esac",
    );
    let runner = fake_tool_runner(dir.path());
    let bluetooth = collect_bluetooth_with(&runner);
    match &bluetooth["devices_connected"] {
        DiagValue::Ok(Value::String(v)) => assert_eq!(v, "none"),
        other => panic!("successful empty device listing must be Ok, got {other:?}"),
    }
    match &bluetooth["services_resolved"] {
        DiagValue::Ok(Value::String(v)) => assert_eq!(v, "no connected devices"),
        other => panic!("successful empty services listing must be Ok, got {other:?}"),
    }
    match &bluetooth["powered"] {
        DiagValue::Ok(Value::Bool(true)) => {}
        other => panic!("healthy adapter must report powered=true, got {other:?}"),
    }
}

#[test]
fn failed_bluetooth_listing_is_unavailable_not_none() {
    let dir = tempfile::tempdir().unwrap();
    install_fake_tool(
        dir.path(),
        "bluetoothctl",
        "case \"$1\" in\n\
         --version) printf 'bluetoothctl: 5.79\\n' ;;\n\
         show) printf 'Controller 11:22:33:44:55:66\\n\\tPowered: yes\\n\\tDiscoverable: no\\n' ;;\n\
         devices) printf 'Failed to connect to bus\\n' >&2; exit 4 ;;\n\
         *) exit 1 ;;\n\
         esac",
    );
    let runner = fake_tool_runner(dir.path());
    let bluetooth = collect_bluetooth_with(&runner);
    assert!(matches!(bluetooth["adapter"], DiagValue::Ok(_)));
    for field in ["devices_connected", "services_resolved"] {
        match &bluetooth[field] {
            DiagValue::Unavailable { reason, .. } => {
                assert!(reason.contains("bluetoothctl"), "{field}: {reason}");
                assert!(reason.contains("devices Connected"), "{field}: {reason}");
                assert!(reason.contains("exit status"), "{field}: {reason}");
                assert!(
                    reason.contains("Failed to connect to bus"),
                    "{field}: {reason}"
                );
                assert!(reason.contains("stderr:"), "{field}: {reason}");
            }
            other => panic!("{field}: failed listing must be unavailable, got {other:?}"),
        }
    }
}

#[test]
fn failed_bluetooth_info_is_unavailable_not_ok_string() {
    let dir = tempfile::tempdir().unwrap();
    install_fake_tool(
        dir.path(),
        "bluetoothctl",
        "case \"$1\" in\n\
         --version) printf 'bluetoothctl: 5.79\\n' ;;\n\
         show) printf 'Controller 11:22:33:44:55:66\\n\\tPowered: yes\\n\\tDiscoverable: no\\n' ;;\n\
         devices) printf 'Device AA:BB:CC:DD:EE:FF Headphones\\n'; exit 0 ;;\n\
         info) printf 'Device could not be read\\n' >&2; exit 5 ;;\n\
         *) exit 1 ;;\n\
         esac",
    );
    let runner = fake_tool_runner(dir.path());
    let bluetooth = collect_bluetooth_with(&runner);
    match &bluetooth["devices_connected"] {
        DiagValue::Ok(Value::String(v)) => assert!(v.contains("Headphones"), "{v}"),
        other => panic!("device listing should succeed, got {other:?}"),
    }
    match &bluetooth["services_resolved"] {
        DiagValue::Unavailable { reason, .. } => {
            assert!(reason.contains("per-device info failed"), "{reason}");
            assert!(reason.contains("exit status"), "{reason}");
            assert!(reason.contains("Device could not be read"), "{reason}");
        }
        other => panic!("failed info must be unavailable, got {other:?}"),
    }
}

#[test]
fn failed_bluetooth_show_and_version_are_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    install_fake_tool(
        dir.path(),
        "bluetoothctl",
        "case \"$1\" in\n\
         --version) printf 'bluez version error\\n' >&2; exit 6 ;;\n\
         show) printf 'show failed on stderr\\n' >&2; exit 5 ;;\n\
         *) exit 1 ;;\n\
         esac",
    );
    let runner = fake_tool_runner(dir.path());
    let bluetooth = collect_bluetooth_with(&runner);
    match &bluetooth["bluez_version"] {
        DiagValue::Unavailable { reason, .. } => {
            assert!(reason.contains("bluetoothctl"), "{reason}");
            assert!(reason.contains("exit status"), "{reason}");
            assert!(reason.contains("bluez version error"), "{reason}");
        }
        other => panic!("failed --version must be unavailable, got {other:?}"),
    }
    match &bluetooth["adapter"] {
        DiagValue::Unavailable { reason, hint } => {
            assert!(reason.contains("exit status"), "{reason}");
            assert!(reason.contains("show failed on stderr"), "{reason}");
            assert!(hint.contains("bluetoothctl show failed"), "{hint}");
        }
        other => panic!("failed show must be unavailable, got {other:?}"),
    }
}
