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

use std::fs;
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

pub struct LiveGraph {
    _serial: MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    children: Vec<Child>,
    pub runtime_dir: PathBuf,
    env: Vec<(String, String)>,
    saved_env: Vec<(String, Option<String>)>,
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
        let guard = serial().lock().unwrap_or_else(|e| e.into_inner());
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
        let spawn = |prog: &str, args: &[&str], log: &str| -> Child {
            use std::os::unix::process::CommandExt;
            let mut c = Command::new(prog);
            c.args(args)
                .envs(env.iter().cloned())
                .stdin(Stdio::null())
                .stdout(fs::File::create(root.join(log)).unwrap())
                .stderr(fs::File::create(root.join(format!("{log}.err"))).unwrap())
                .process_group(0);
            c.spawn().unwrap_or_else(|e| panic!("spawn {prog}: {e}"))
        };
        let mut children = Vec::new();
        children.push(spawn(
            "dbus-daemon",
            &["--session", "--nofork", &format!("--address={bus}")],
            "dbus.log",
        ));
        wait_for(
            || run.join("bus").exists(),
            Duration::from_secs(10),
            "dbus socket",
        );
        children.push(spawn("pipewire", &[], "pipewire.log"));
        wait_for(
            || run.join("pipewire-0").exists(),
            Duration::from_secs(10),
            "pipewire socket",
        );
        children.push(spawn("wireplumber", &[], "wireplumber.log"));

        let mut saved_env = Vec::new();
        for (k, v) in &env {
            saved_env.push((k.clone(), std::env::var(k).ok()));
            std::env::set_var(k, v);
        }
        let graph = Self {
            _serial: guard,
            dir,
            children,
            runtime_dir: run,
            env,
            saved_env,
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
        // Reverse order; SIGTERM then SIGKILL, and reap (no orphans).
        for child in self.children.iter_mut().rev() {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
        }
        let end = Instant::now() + Duration::from_secs(3);
        for child in self.children.iter_mut().rev() {
            while Instant::now() < end && child.try_wait().ok().flatten().is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
            if child.try_wait().ok().flatten().is_none() {
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
            }
        }
        for (k, v) in &self.saved_env {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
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
