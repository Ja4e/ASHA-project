// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Diagnostic resolver loading, history, control-socket probes and runtime collection.

use super::*;

/// Real-process environment for the read-only diagnostic resolver.
pub(super) struct DiagEnv;
impl EnvLookup for DiagEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// Tiny env wrapper so the same env snapshot serves the path tier and
/// the final loader without requiring `EnvLookup: Clone`.
pub(super) struct EnvRef(pub(super) Arc<dyn EnvLookup>);
impl EnvLookup for EnvRef {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name)
    }
}

/// Build the same configuration resolver the production bootstrap uses,
/// parsed only (never validated/applied): CLI + environment + the JSON
/// file tier. The file path honours ASHA_DIAGNOSE_CONFIG first, then
/// APP.CONFIG_PATH resolved from the passed CLI map (so `--config` is
/// honoured exactly like a normal run) and environment; a default path
/// is loaded only when it exists, an explicitly requested path must
/// exist.
pub(super) fn load_diagnostic_resolver_with(
    env: Arc<dyn EnvLookup>,
    cli: &HashMap<String, Value>,
) -> Result<ConfigResolver, String> {
    let path_loader = asha_config::ConfigLoader::with_env(
        Box::new(EnvRef(Arc::clone(&env))),
        Some(cli.clone()),
        None,
        None,
        None,
    )
    .map_err(|e| e.to_string())?;
    let path_resolver = ConfigResolver::new(path_loader);
    let app_path = crate::config::expanduser(
        path_resolver
            .get(
                "APP.CONFIG_PATH",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .unwrap_or("~/.config/asha_manager/config.json"),
    );
    let app_explicit = path_resolver
        .loader()
        .get_raw("APP.CONFIG_PATH", None, None)
        .is_some();
    let diag_override = env.get("ASHA_DIAGNOSE_CONFIG").filter(|v| !v.is_empty());
    let (path, label, require_file) = match diag_override {
        Some(f) => (
            crate::config::expanduser(&f),
            format!("ASHA_DIAGNOSE_CONFIG={f}"),
            true,
        ),
        None => (
            app_path,
            "the configured config file".to_string(),
            app_explicit,
        ),
    };
    let file_data: Option<serde_json::Map<String, Value>> = if path.is_empty() {
        if require_file {
            return Err(format!("{label} is empty"));
        }
        None
    } else if require_file {
        if !std::path::Path::new(&path).is_file() {
            return Err(format!("{label} does not exist"));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{label}: {e}"))?;
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| format!("config file parse error ({path}): {e}"))?;
        match parsed {
            Value::Object(m) => Some(m),
            _ => return Err(format!("{path} is not a JSON object")),
        }
    } else if std::path::Path::new(&path).is_file() {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{label}: {e}"))?;
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| format!("config file parse error ({path}): {e}"))?;
        match parsed {
            Value::Object(m) => Some(m),
            _ => return Err(format!("{path} is not a JSON object")),
        }
    } else {
        None
    };
    asha_config::ConfigLoader::with_env(
        Box::new(EnvRef(env)),
        Some(cli.clone()),
        None,
        file_data,
        None,
    )
    .map(ConfigResolver::new)
    .map_err(|e| e.to_string())
}

pub(super) fn load_diagnostic_resolver(
    cli: &HashMap<String, Value>,
) -> Result<ConfigResolver, String> {
    load_diagnostic_resolver_with(Arc::new(DiagEnv), cli)
}

pub(super) fn resolve_history_path(
    resolver: &Result<ConfigResolver, String>,
) -> Result<std::path::PathBuf, String> {
    if let Ok(p) = std::env::var("ASHA_DIAGNOSE_HISTORY") {
        if !p.is_empty() {
            return Ok(std::path::PathBuf::from(p));
        }
    }
    let resolver = resolver
        .as_ref()
        .map_err(|e| format!("configuration could not be loaded: {e}"))?;
    Ok(crate::config::lock_dir(resolver).join("asha_recovery_history.json"))
}

/// Read the manager's bounded recovery-history mirror (T2). The path is
/// LOCK.DIR via [`crate::config::lock_dir`] (the same state directory the
/// lock file lives in, with `~` and `{uid}` expansion, CLI/env/config-file
/// aware); ASHA_DIAGNOSE_HISTORY overrides for non-default deployments.
/// One bounded file read — this is a SNAPSHOT, and the file is written
/// atomically (tmp+rename), so a partial read is a corrupt JSON,
/// reported as such.
pub(super) fn read_recovery_history(
    resolver: &Result<ConfigResolver, String>,
) -> Result<Vec<HistoryEntry>, String> {
    let path = resolve_history_path(resolver)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let parsed: Vec<HistoryEntry> = serde_json::from_str(&text)
        .map_err(|e| format!("the history mirror at {} is corrupt: {e}", path.display()))?;
    Ok(parsed)
}

pub(super) fn resolve_control_socket(
    resolver: &Result<ConfigResolver, String>,
) -> Result<String, String> {
    if let Ok(p) = std::env::var("ASHA_DIAGNOSE_SOCKET") {
        if !p.trim().is_empty() {
            return Ok(p);
        }
    }
    let resolver = resolver
        .as_ref()
        .map_err(|e| format!("configuration could not be loaded: {e}"))?;
    let settings = crate::app::forwarding::ForwardingHoldSettings::from_resolver(resolver);
    let path = settings.resolved_path();
    if path.trim().is_empty() {
        return Err("the sink control socket path could not be resolved \
             (FORWARDING_HOLD.SOCKET_PATH is empty and XDG_RUNTIME_DIR is unset)"
            .to_string());
    }
    Ok(path)
}

/// Bound a UNIX-domain connect (the std `UnixStream::connect` has no
/// timeout; a full listen backlog could block the diagnostic dump).
pub(super) fn connect_unix_bounded(
    path: &str,
    timeout: Duration,
) -> Result<std::os::unix::net::UnixStream, String> {
    use std::os::fd::FromRawFd;
    use std::os::unix::net::UnixStream;

    let bytes = path.as_bytes();
    // SAFETY: sockaddr_un is a C struct of integer and byte-array
    // fields; the all-zero bit pattern is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let max = std::mem::size_of_val(&addr.sun_path);
    if bytes.is_empty() || bytes.len() >= max {
        return Err(format!(
            "no live sink control socket at {path} (invalid socket path)"
        ));
    }
    // SAFETY: AF_UNIX stream socket; SOCK_CLOEXEC|SOCK_NONBLOCK are
    // plain flag bits with no pointer arguments.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(format!(
            "cannot create a socket to probe {path}: {}",
            std::io::Error::last_os_error()
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // SAFETY: bytes.len() < sun_path capacity and the target is a
    // plain byte array inside the local sockaddr_un.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            addr.sun_path.as_mut_ptr() as *mut u8,
            bytes.len(),
        );
    }
    let addr_len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    // SAFETY: fd is owned here; addr is a valid sockaddr_un of addr_len.
    let rc = unsafe { libc::connect(fd, &addr as *const _ as *const libc::sockaddr, addr_len) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        let in_progress = err.kind() == std::io::ErrorKind::WouldBlock
            || err.raw_os_error() == Some(libc::EINPROGRESS);
        if !in_progress {
            // SAFETY: fd is a live owned descriptor.
            unsafe { libc::close(fd) };
            return Err(format!(
                "no live sink control socket at {path} (is the sink running?): {err}"
            ));
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                // SAFETY: fd is a live owned descriptor.
                unsafe { libc::close(fd) };
                return Err(format!(
                    "timed out connecting to the sink control socket at {path}"
                ));
            }
            let ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: one live pollfd, bounded timeout.
            let n = unsafe { libc::poll(&mut pfd, 1, ms) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                // SAFETY: fd is a live owned descriptor.
                unsafe { libc::close(fd) };
                return Err(format!(
                    "timed out connecting to the sink control socket at {path}: {e}"
                ));
            }
            if n == 0 {
                // SAFETY: fd is a live owned descriptor.
                unsafe { libc::close(fd) };
                return Err(format!(
                    "timed out connecting to the sink control socket at {path}"
                ));
            }
            let mut so_err: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: valid fd and a live c_int output buffer.
            let g = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    &mut so_err as *mut _ as *mut libc::c_void,
                    &mut len,
                )
            };
            if g != 0 || so_err != 0 {
                let e = if g != 0 {
                    std::io::Error::last_os_error()
                } else {
                    std::io::Error::from_raw_os_error(so_err)
                };
                // SAFETY: fd is a live owned descriptor.
                unsafe { libc::close(fd) };
                return Err(format!(
                    "no live sink control socket at {path} (is the sink running?): {e}"
                ));
            }
            break;
        }
    }
    // Back to blocking mode; the read/write timeouts bound the exchange.
    // SAFETY: F_GETFL/F_SETFL on a live owned descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags >= 0 {
        // SAFETY: same live descriptor.
        unsafe {
            libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    // SAFETY: fd is a connected AF_UNIX stream socket owned here.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("cannot bound the socket read: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("cannot bound the socket write: {e}"))?;
    Ok(stream)
}

#[derive(Debug, PartialEq)]
pub(super) enum DetailParse {
    Complete(Result<Vec<String>, String>),
    Incomplete,
}

fn status_detail_error(line: &str) -> String {
    match line.trim() {
        "ERR NO_DETAIL" => "this sink build has no stream-detail surface".to_string(),
        "ERR NO_STREAM_CONTROL" => "the sink runs without stream control".to_string(),
        "ERR UNKNOWN_COMMAND" => "the sink does not support the STATUS DETAIL command".to_string(),
        other => format!("the sink rejected STATUS DETAIL: {other}"),
    }
}

/// Strict parser for the `STATUS DETAIL` wire contract:
/// `OK DETAIL <n>` followed by exactly `<n>` lines `DETAIL <device...>`
/// (`OK DETAIL 0` is the explicit empty success), or one `ERR ...` line.
/// Malformed headers/counts/bodies are errors; a header/body not yet
/// complete is `Incomplete` (the transport bounds the wait and rejects
/// a truncated/partial answer).
pub(super) fn parse_status_detail_response(buf: &str) -> DetailParse {
    let mut complete: Vec<&str> = Vec::new();
    for part in buf.split_inclusive('\n') {
        if let Some(line) = part.strip_suffix('\n') {
            complete.push(line.strip_suffix('\r').unwrap_or(line));
        }
    }
    let Some(first) = complete.first().copied() else {
        return DetailParse::Incomplete;
    };
    if first == "ERR" {
        return DetailParse::Complete(Err(
            "malformed STATUS DETAIL response: bare ERR line".to_string()
        ));
    }
    if first.starts_with("ERR ") {
        return DetailParse::Complete(Err(status_detail_error(first)));
    }
    let tokens: Vec<&str> = first.split_whitespace().collect();
    if tokens.len() != 3 || tokens[0] != "OK" || tokens[1] != "DETAIL" {
        return DetailParse::Complete(Err(format!(
            "malformed STATUS DETAIL response: unexpected header {first:?}"
        )));
    }
    if tokens[2].is_empty() || !tokens[2].chars().all(|c| c.is_ascii_digit()) {
        return DetailParse::Complete(Err(format!(
            "malformed STATUS DETAIL response: invalid device count {:?}",
            tokens[2]
        )));
    }
    let want: usize = match tokens[2].parse() {
        Ok(n) => n,
        Err(_) => {
            return DetailParse::Complete(Err(format!(
                "malformed STATUS DETAIL response: invalid device count {:?}",
                tokens[2]
            )))
        }
    };
    if want == 0 {
        if complete.iter().skip(1).any(|l| !l.is_empty()) {
            return DetailParse::Complete(Err(
                "malformed STATUS DETAIL response: unexpected lines after OK DETAIL 0".to_string(),
            ));
        }
        return DetailParse::Complete(Ok(Vec::new()));
    }
    let body = &complete[1..];
    // Cap the pre-allocation: a hostile/buggy peer can announce an
    // arbitrarily large count, and the count is only trusted once that
    // many valid DETAIL lines have actually arrived.
    let mut devices = Vec::with_capacity(want.min(64));
    for line in body {
        if devices.len() == want {
            return DetailParse::Complete(Err(
                "malformed STATUS DETAIL response: more DETAIL lines than announced".to_string(),
            ));
        }
        let Some(rest) = line.strip_prefix("DETAIL ") else {
            return DetailParse::Complete(Err(format!(
                "malformed STATUS DETAIL response: expected a DETAIL line, got {line:?}"
            )));
        };
        if rest.trim().is_empty() {
            return DetailParse::Complete(Err(
                "malformed STATUS DETAIL response: empty DETAIL line".to_string(),
            ));
        }
        devices.push(rest.to_string());
    }
    if devices.len() < want {
        return DetailParse::Incomplete;
    }
    DetailParse::Complete(Ok(devices))
}

/// Ask the LIVE sink for the read-only STATUS DETAIL (Task 5).
/// Returns one line per device (non-empty), an explicit `Ok(vec![])` for
/// `OK DETAIL 0`, or Err(reason) for unsupported/malformed/partial/
/// timeout/transport failures — unavailable ≠ fake.
pub(super) fn query_sink_status_detail_at(
    path: &str,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    use std::io::{Read, Write};

    let mut sock = connect_unix_bounded(path, timeout)?;
    sock.write_all(b"STATUS DETAIL\n")
        .map_err(|e| format!("cannot write the query to the sink control socket at {path}: {e}"))?;
    sock.flush()
        .map_err(|e| format!("cannot flush the query to the sink control socket at {path}: {e}"))?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            "malformed STATUS DETAIL response: non-UTF-8 bytes from the sink".to_string()
        })?;
        match parse_status_detail_response(text) {
            DetailParse::Complete(result) => return result,
            DetailParse::Incomplete => {}
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for a complete STATUS DETAIL response from {path}"
            ));
        }
        match sock.read(&mut chunk) {
            Ok(0) => {
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    "malformed STATUS DETAIL response: non-UTF-8 bytes from the sink".to_string()
                })?;
                return match parse_status_detail_response(text) {
                    DetailParse::Complete(result) => result,
                    DetailParse::Incomplete => Err(format!(
                        "the sink control socket at {path} closed before a complete \
                         STATUS DETAIL response"
                    )),
                };
            }
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err(format!(
                    "timed out waiting for a complete STATUS DETAIL response from {path}"
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(format!(
                    "cannot read the STATUS DETAIL answer from {path}: {e}"
                ))
            }
        }
    }
}

pub(super) fn query_sink_status_detail(
    resolver: &Result<ConfigResolver, String>,
) -> Result<Vec<String>, String> {
    let path = resolve_control_socket(resolver)?;
    query_sink_status_detail_at(&path, Duration::from_secs(2))
}

pub(super) fn collect_runtime(resolver: &Result<ConfigResolver, String>) -> Section {
    let mut s = Section::new();
    // The configuration the manager would load — the SAME loader the
    // production bootstrap uses (CLI + environment + config file),
    // parsed only (never applied).
    // READY_MODE / ENGAGE / AUTO_RECOVER + the recovery trio.
    let get = |key: &str, hint: asha_config::TypeHint| -> DiagValue {
        match resolver {
            Ok(r) => {
                let v = r.get(key, hint, None, None, None);
                if v.is_null() {
                    DiagValue::unavailable(
                        format!("{key} not present in the loaded configuration"),
                        "the default applies; check the config file tiers",
                    )
                } else {
                    DiagValue::Ok(v)
                }
            }
            Err(e) => DiagValue::unavailable(
                format!("configuration could not be loaded: {e}"),
                "run with --config <path> (or ASHA_DIAGNOSE_CONFIG=<path>) to point at the live config",
            ),
        }
    };
    s.insert(
        "ready_mode".to_string(),
        get("FORWARDING_HOLD.READY_MODE", asha_config::TypeHint::Str),
    );
    s.insert(
        "engage".to_string(),
        get("FORWARDING_HOLD.ENGAGE", asha_config::TypeHint::Str),
    );
    s.insert(
        "auto_recover".to_string(),
        get("FORWARDING_HOLD.AUTO_RECOVER", asha_config::TypeHint::Bool),
    );
    s.insert(
        "auto_recover_delay".to_string(),
        get(
            "FORWARDING_HOLD.AUTO_RECOVER_DELAY",
            asha_config::TypeHint::Float,
        ),
    );
    s.insert(
        "auto_recover_max_attempts".to_string(),
        get(
            "FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS",
            asha_config::TypeHint::Int,
        ),
    );
    // Missing permissions / unavailable interfaces, summarized from
    // the sections themselves at render time (the collector marked
    // each field's reason).
    s
}
