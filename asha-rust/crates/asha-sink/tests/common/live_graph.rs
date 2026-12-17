// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A throw-away, fully isolated PipeWire graph for live-audio tests:
//! its own private D-Bus session bus, `pipewire` daemon and
//! `wireplumber` session manager in a temporary runtime directory,
//! with the graph clock forced to the ASHA sink's native rate so no
//! resampler sits between a 16 kHz producer and the 16 kHz S16P sink.
//!
//! Availability policy: when the binaries are missing the test reports
//! NOT RUN (stderr) — unless `ASHA_REQUIRE_LIVE_PW=1`, in which case
//! unavailability is a hard FAILURE (the verification runs set it, so
//! a skipped test can never be mistaken for a passed one).
#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

/// The environment is process-global, so live tests run one at a time.
fn serial() -> &'static Mutex<()> {
    static M: OnceLock<Mutex<()>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(()))
}

/// Serializes process-environment changes against the other tests in
/// this binary and restores every touched variable on drop (including
/// panic unwind).
pub struct EnvGuard {
    _serial: MutexGuard<'static, ()>,
    saved: Vec<(String, Option<OsString>)>,
}

impl EnvGuard {
    pub fn new() -> Self {
        Self {
            _serial: serial().lock().unwrap_or_else(|e| e.into_inner()),
            saved: Vec::new(),
        }
    }

    pub fn set(&mut self, key: &str, value: impl AsRef<OsStr>) {
        self.remember(key);
        std::env::set_var(key, value);
    }

    pub fn remove(&mut self, key: &str) {
        self.remember(key);
        std::env::remove_var(key);
    }

    fn remember(&mut self, key: &str) {
        if !self.saved.iter().any(|(k, _)| k == key) {
            self.saved.push((key.to_owned(), std::env::var_os(key)));
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..).rev() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// A spawned helper process that is killed and reaped on drop, so a
/// panicking assertion cannot leave the child running.
pub struct ChildGuard(Option<Child>);

impl ChildGuard {
    pub fn new(child: Child) -> Self {
        Self(Some(child))
    }
}

impl Deref for ChildGuard {
    type Target = Child;

    fn deref(&self) -> &Child {
        self.0.as_ref().expect("live child")
    }
}

impl DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("live child")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub struct LiveGraph {
    _env: EnvGuard,
    dir: tempfile::TempDir,
    children: Vec<Child>,
    pub runtime_dir: PathBuf,
    env: Vec<(String, String)>,
}

/// Kill and reap every child, reverse order, so no process leaks even
/// if the harness is dropped during startup or on panic unwind.
fn terminate_children(children: &mut [Child]) {
    for child in children.iter_mut().rev() {
        unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
    }
    let end = Instant::now() + Duration::from_secs(3);
    for child in children.iter_mut().rev() {
        while Instant::now() < end && child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        if child.try_wait().ok().flatten().is_none() {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

/// Arms child cleanup during startup; disarmed when the children move
/// into a constructed `LiveGraph`.
struct SpawnedChildren {
    children: Vec<Child>,
    armed: bool,
}

impl SpawnedChildren {
    fn new() -> Self {
        Self {
            children: Vec::new(),
            armed: true,
        }
    }

    fn push(&mut self, child: Child) {
        self.children.push(child);
    }

    fn into_children(mut self) -> Vec<Child> {
        self.armed = false;
        std::mem::take(&mut self.children)
    }
}

impl Drop for SpawnedChildren {
    fn drop(&mut self) {
        if self.armed {
            terminate_children(&mut self.children);
        }
    }
}

fn have(binary: &str) -> bool {
    Command::new("which")
        .arg(binary)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

impl LiveGraph {
    /// `None` = NOT RUN (binaries absent and not required).
    pub fn start(rate: u32, quantum: u32) -> Option<Self> {
        let required = std::env::var("ASHA_REQUIRE_LIVE_PW").as_deref() == Ok("1");
        for bin in [
            "pipewire",
            "wireplumber",
            "dbus-daemon",
            "pw-cat",
            "pw-dump",
            "pw-metadata",
        ] {
            if !have(bin) {
                assert!(
                    !required,
                    "ASHA_REQUIRE_LIVE_PW=1 but `{bin}` is not installed"
                );
                eprintln!("NOT RUN: `{bin}` not installed (live PipeWire graph unavailable)");
                return None;
            }
        }
        let mut env_guard = EnvGuard::new();
        let dir = tempfile::Builder::new()
            .prefix("asha-live-pw.")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let run = root.join("run");
        let home = root.join("home");
        fs::create_dir_all(home.join(".config/pipewire/pipewire.conf.d")).unwrap();
        fs::create_dir_all(home.join(".local/state")).unwrap();
        fs::create_dir_all(&run).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(
            home.join(".config/pipewire/pipewire.conf.d/10-asha-test.conf"),
            format!(
                "context.properties = {{\n  default.clock.rate = {rate}\n  \
                 default.clock.allowed-rates = [ {rate} ]\n  \
                 default.clock.quantum = {quantum}\n  default.clock.min-quantum = 16\n  \
                 default.clock.max-quantum = 8192\n}}\n"
            ),
        )
        .unwrap();
        let bus = format!("unix:path={}", run.join("bus").display());
        let env: Vec<(String, String)> = vec![
            ("XDG_RUNTIME_DIR".into(), run.display().to_string()),
            ("HOME".into(), home.display().to_string()),
            (
                "XDG_CONFIG_HOME".into(),
                home.join(".config").display().to_string(),
            ),
            (
                "XDG_STATE_HOME".into(),
                home.join(".local/state").display().to_string(),
            ),
            ("DBUS_SESSION_BUS_ADDRESS".into(), bus.clone()),
        ];
        // ASHA_PW_EXTRA_ENV="K1=V1;K2=V2": extra environment for the
        // spawned graph processes (a sandbox that runs PipeWire from a
        // private prefix; empty in CI and in the field).
        let extra: Vec<(String, String)> = std::env::var("ASHA_PW_EXTRA_ENV")
            .unwrap_or_default()
            .split(';')
            .filter(|kv| !kv.is_empty())
            .filter_map(|kv| {
                kv.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect();
        let spawn = |prog: &str, args: &[&str], log: &str| -> Child {
            use std::os::unix::process::CommandExt;
            let mut c = Command::new(prog);
            c.args(args)
                .envs(env.iter().cloned())
                .envs(extra.iter().cloned())
                .stdin(Stdio::null())
                .stdout(fs::File::create(root.join(log)).unwrap())
                .stderr(fs::File::create(root.join(format!("{log}.err"))).unwrap())
                .process_group(0);
            c.spawn().unwrap_or_else(|e| panic!("spawn {prog}: {e}"))
        };
        let mut children = SpawnedChildren::new();
        children.push(spawn(
            "dbus-daemon",
            &["--session", "--nofork", &format!("--address={bus}")],
            "dbus.log",
        ));
        wait_for_with_tail(
            || run.join("bus").exists(),
            Duration::from_secs(10),
            "dbus socket",
            &[root.join("dbus.log"), root.join("dbus.log.err")],
        );
        children.push(spawn("pipewire", &[], "pipewire.log"));
        wait_for_with_tail(
            || run.join("pipewire-0").exists(),
            Duration::from_secs(10),
            "pipewire socket",
            &[root.join("pipewire.log"), root.join("pipewire.log.err")],
        );
        children.push(spawn("wireplumber", &[], "wireplumber.log"));

        for (k, v) in &env {
            env_guard.set(k, v.as_str());
        }
        let graph = Self {
            _env: env_guard,
            dir,
            children: children.into_children(),
            runtime_dir: run,
            env,
        };
        // WirePlumber is ready when its main client and auxiliary
        // client are registered. The auxiliary connection is named
        // "WirePlumber [export]" on some versions and
        // "WirePlumber [client]" on WirePlumber 0.5.x.
        wait_for(
            || {
                let dump = graph.pw_dump_all();
                let names: Vec<&str> = dump
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|object| {
                        object
                            .pointer("/info/props/application.name")
                            .and_then(Value::as_str)
                    })
                    .collect();

                names.contains(&"WirePlumber")
                    && (names.contains(&"WirePlumber [export]")
                        || names.contains(&"WirePlumber [client]"))
            },
            Duration::from_secs(20),
            "wireplumber clients",
        );
        Some(graph)
    }

    /// SIGKILL the PipeWire daemon (children[1]) and reap it.
    pub fn kill_pipewire(&mut self) {
        let child = &mut self.children[1];
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A command running inside the isolated environment.
    pub fn command(&self, prog: &str) -> Command {
        let mut c = Command::new(prog);
        c.envs(self.env.iter().cloned());
        c.envs(
            std::env::var("ASHA_PW_EXTRA_ENV")
                .unwrap_or_default()
                .split(';')
                .filter(|kv| !kv.is_empty())
                .filter_map(|kv| {
                    kv.split_once('=')
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                }),
        );
        c
    }

    /// `pw-dump` of the whole graph.
    pub fn pw_dump_all(&self) -> Value {
        let out = self.command("pw-dump").output().expect("pw-dump");
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    /// The Node object whose `node.name` is `name`.
    pub fn node(&self, name: &str) -> Option<Value> {
        self.pw_dump_all().as_array()?.iter().find_map(|o| {
            let props = o.pointer("/info/props")?;
            (o["type"].as_str()?.ends_with("Node") && props["node.name"] == name).then(|| o.clone())
        })
    }

    pub fn wait_node(&self, name: &str, timeout: Duration) -> Option<Value> {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if let Some(n) = self.node(name) {
                return Some(n);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    pub fn wait_node_gone(&self, name: &str, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if self.node(name).is_none() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Force the graph quantum at runtime (`clock.force-quantum`).
    pub fn force_quantum(&self, quantum: u32) {
        let st = self
            .command("pw-metadata")
            .args([
                "-n",
                "settings",
                "0",
                "clock.force-quantum",
                &quantum.to_string(),
            ])
            .status()
            .expect("pw-metadata");
        assert!(st.success());
    }

    /// `pw-cat --playback --target <node> <file>`; returns the child.
    pub fn play(&self, file: &Path, target: &str) -> Child {
        self.command("pw-cat")
            .args(["--playback", "--target", target])
            .arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.dir.path().join("pw-cat.err")).unwrap())
            .spawn()
            .expect("pw-cat")
    }

    /// Wait for `child` to exit within `timeout` (kills it otherwise).
    pub fn wait_exit(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if let Ok(Some(st)) = child.try_wait() {
                return Some(st);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }

    pub fn log(&self, name: &str) -> String {
        fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }
}

impl Drop for LiveGraph {
    fn drop(&mut self) {
        terminate_children(&mut self.children);
    }
}

pub fn wait_for(mut cond: impl FnMut() -> bool, timeout: Duration, what: &str) {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

/// `wait_for` with an actionable failure tail: on timeout, the panic
/// carries the last lines of the spawned service's captured log/err
/// (the TempDir is removed when the test process exits, so the tail
/// is the ONLY surviving evidence of why the service died — e.g. a
/// disk-full PipeWire that never creates its socket). The bound and
/// the polling cadence are IDENTICAL to `wait_for`: no loosening,
/// no extra waits; this only turns a bare "timed out" into a
/// diagnosable one.
pub fn wait_for_with_tail(
    mut cond: impl FnMut() -> bool,
    timeout: Duration,
    what: &str,
    log_paths: &[PathBuf],
) {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut tail = String::new();
    for p in log_paths {
        match fs::read_to_string(p) {
            Ok(txt) => {
                let lines: Vec<&str> = txt.lines().collect();
                let take: Vec<String> = lines
                    .iter()
                    .rev()
                    .take(5)
                    .rev()
                    .map(|l| (*l).to_string())
                    .collect();
                tail.push_str(&format!(
                    "\n  --- tail of {}: ---\n    {}\n",
                    p.display(),
                    take.join("\n    ")
                ));
            }
            Err(e) => tail.push_str(&format!(
                "\n  --- {}: unreadable ({e}; empty log = the process died before writing) ---",
                p.display()
            )),
        }
    }
    panic!(
        "timed out waiting for {what} (the service died or stalled; captured tails follow — \
         these are the last surviving lines before the TempDir cleanup):{tail}"
    );
}

/// Write a 16-bit stereo PCM WAV (`rate` Hz).
pub fn write_wav(path: &Path, rate: u32, left: &[i16], right: &[i16]) {
    assert_eq!(left.len(), right.len());
    let frames = left.len() as u32;
    let data_len = frames * 4;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&2u16.to_le_bytes()); // channels
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for (l, r) in left.iter().zip(right) {
        w.extend_from_slice(&l.to_le_bytes());
        w.extend_from_slice(&r.to_le_bytes());
    }
    fs::write(path, w).unwrap();
}
