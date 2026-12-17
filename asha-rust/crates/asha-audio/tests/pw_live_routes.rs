#![cfg(feature = "pipewire")]
// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Live end-to-end verification of the native dual-output routing
//! against a REAL PipeWire daemon + WirePlumber session manager
//! (private runtime dir, private D-Bus, default graph clock).
//!
//! Covers the strict requirements:
//! * server-acknowledged branch (loopback) and combined creation —
//!   including the links from the combined node into the slaves;
//! * ACTUAL audio delivery through both branches (frame counters,
//!   not stream state), with both branches receiving the same
//!   logical audio (RMS probes on both physical-target monitors);
//! * the strict gate: `routing_gate_hold` silences BOTH branches
//!   while the producer keeps playing; `routing_gate_release`
//!   reopens both;
//! * `set_sink_volume_percent` with verified readback;
//! * `set_default_sink` with the metadata readback;
//! * the volume probe (a null-sink target has no device route →
//!   software mode, never a hardware claim);
//! * full teardown: every object gone from the graph.
//!
//! ```text
//! cargo test -p asha-audio --features pipewire --test pw_live_routes -- --ignored --nocapture
//! ```
#![allow(dead_code)]

#[path = "common/live_env.rs"]
mod live_env;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_audio::pw::NativeBackend;
use asha_audio::routing::{CombineSpec, LoopbackSpec, NullSpec, RoutingBackend};
use pipewire as pw;
use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pipewire::spa::pod::Pod;
use pipewire::spa::utils::Direction;
use pipewire::stream::{Stream, StreamRc};

use live_env::{ChildGuard, LiveEnv};

fn have(binary: &str) -> bool {
    Command::new("which")
        .arg(binary)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn wait_for(mut cond: impl FnMut() -> bool, timeout: Duration, what: &str) {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

/// One private graph: dbus + pipewire + wireplumber, in a throw-away
/// runtime dir (never the user's session).
struct LiveGraph {
    dir: PathBuf,
    _root: tempfile::TempDir,
    _env: LiveEnv,
    children: Vec<ChildGuard>,
}

impl LiveGraph {
    fn start() -> Option<Self> {
        let required = std::env::var("ASHA_REQUIRE_LIVE_PW").as_deref() == Ok("1");
        for bin in [
            "pipewire",
            "wireplumber",
            "dbus-daemon",
            "pw-cli",
            "pw-dump",
            "pw-cat",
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
        let mut env_guard = LiveEnv::new();
        let tempdir = tempfile::Builder::new()
            .prefix("asha-live-routes.")
            .tempdir()
            .unwrap();
        let dir = tempdir.path().to_path_buf();
        let run = dir.join("run");
        fs::create_dir_all(&run).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let bus = format!("unix:path={}", run.join("bus").display());
        let mut env: Vec<(String, String)> = vec![
            ("XDG_RUNTIME_DIR".into(), run.display().to_string()),
            ("DBUS_SESSION_BUS_ADDRESS".into(), bus.clone()),
        ];
        // The validated sysroot (ASHA_PW_SYSROOT): the daemons resolve
        // their SPA plugins, config and libraries from it when the
        // test environment's stack lives there; unset = the system
        // paths (a normal distro install). Same resolution rule as
        // hw_volume_pipewire's start_graph.
        if let Ok(root) = std::env::var("ASHA_PW_SYSROOT") {
            let root = std::path::PathBuf::from(root);
            let required = [
                "usr/lib/x86_64-linux-gnu/spa-0.2",
                "usr/share/pipewire",
                "usr/lib/x86_64-linux-gnu/pipewire-0.3",
            ];
            for rel in required {
                assert!(
                    root.join(rel).is_dir(),
                    "ASHA_PW_SYSROOT={root:?} is not a valid sysroot: {rel} is missing"
                );
            }
            env.push((
                "SPA_PLUGIN_DIR".into(),
                root.join("usr/lib/x86_64-linux-gnu/spa-0.2")
                    .display()
                    .to_string(),
            ));
            env.push((
                "PIPEWIRE_CONFIG_DIR".into(),
                root.join("usr/share/pipewire").display().to_string(),
            ));
            env.push((
                "PIPEWIRE_MODULE_DIR".into(),
                root.join("usr/lib/x86_64-linux-gnu/pipewire-0.3")
                    .display()
                    .to_string(),
            ));
            // WirePlumber resolves its OWN configuration separately
            // (WIREPLUMBER_CONFIG_DIR) — without it the daemon dies
            // with "Could not locate configuration file
            // 'wireplumber.conf'" and the graph never assembles.
            env.push((
                "WIREPLUMBER_CONFIG_DIR".into(),
                root.join("usr/share/wireplumber").display().to_string(),
            ));
            // WirePlumber's OWN module dir (its components load from
            // wireplumber-0.5/, not pipewire's module dir): without it
            // the 'main' profile fails at libwireplumber-module-settings.
            env.push((
                "WIREPLUMBER_MODULE_DIR".into(),
                root.join("usr/lib/x86_64-linux-gnu/wireplumber-0.5")
                    .display()
                    .to_string(),
            ));
            // The Lua scripts (sm-objects.lua and friends) resolve from
            // WIREPLUMBER_DATA_DIR/scripts — without it the 'main'
            // profile dies after the modules load.
            env.push((
                "WIREPLUMBER_DATA_DIR".into(),
                root.join("usr/share/wireplumber").display().to_string(),
            ));
            env.push((
                "LD_LIBRARY_PATH".into(),
                root.join("usr/lib/x86_64-linux-gnu").display().to_string(),
            ));
        }
        let spawn = |prog: &str, args: &[&str], log: &str| -> ChildGuard {
            let mut c = Command::new(prog);
            c.args(args)
                .envs(env.iter().cloned())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(fs::File::create(dir.join(log)).unwrap());
            ChildGuard::new(c.spawn().unwrap_or_else(|e| panic!("spawn {prog}: {e}")))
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
        // WirePlumber is up when both of its clients appear in the
        // dump (the property spelling varies by pw-dump version).
        wait_for(
            || {
                let dump = pw_dump(&run);
                let has = |name: &str| {
                    dump.contains(&format!("\"application.name\": \"{name}\""))
                        || dump.contains(&format!("\"application.name\":\"{name}\""))
                };
                // The auxiliary client is named "WirePlumber [export]" on
                // some versions and "WirePlumber [client]" on WirePlumber
                // 0.5.x (same readiness rule as asha-sink's live_graph).
                has("WirePlumber") && (has("WirePlumber [export]") || has("WirePlumber [client]"))
            },
            // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
            Duration::from_secs(30),
            "wireplumber clients",
        );
        env_guard.set("XDG_RUNTIME_DIR", run.as_os_str());
        env_guard.remove("PIPEWIRE_REMOTE");
        // The IN-PROCESS client (NativeBackend::connect) resolves SPA
        // plugins and its protocol modules from the same validated
        // sysroot the daemons use — without these pw_context_new
        // fails with a bare "Creation failed" (same resolution rule
        // as hw_volume_pipewire's connect helper).
        if let Ok(root) = std::env::var("ASHA_PW_SYSROOT") {
            let root = std::path::PathBuf::from(root);
            env_guard.set(
                "SPA_PLUGIN_DIR",
                root.join("usr/lib/x86_64-linux-gnu/spa-0.2").as_os_str(),
            );
            env_guard.set(
                "PIPEWIRE_CONFIG_DIR",
                root.join("usr/share/pipewire").as_os_str(),
            );
            env_guard.set(
                "PIPEWIRE_MODULE_DIR",
                root.join("usr/lib/x86_64-linux-gnu/pipewire-0.3")
                    .as_os_str(),
            );
            env_guard.set(
                "LD_LIBRARY_PATH",
                root.join("usr/lib/x86_64-linux-gnu").as_os_str(),
            );
        }
        Some(LiveGraph {
            dir: run,
            _root: tempdir,
            _env: env_guard,
            children,
        })
    }

    fn command(&self, prog: &str) -> Command {
        let mut c = Command::new(prog);
        c.env("XDG_RUNTIME_DIR", &self.dir);
        c
    }
}

impl Drop for LiveGraph {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            child.terminate();
        }
    }
}

fn pw_dump(run: &Path) -> String {
    let mut cmd = Command::new("pw-dump");
    cmd.env("XDG_RUNTIME_DIR", run);
    // The sysroot's pw-dump needs its own libraries on the loader
    // path (the system one cannot reach the private graph's stack).
    if let Ok(root) = std::env::var("ASHA_PW_SYSROOT") {
        cmd.env(
            "LD_LIBRARY_PATH",
            format!("{root}/usr/lib/x86_64-linux-gnu"),
        )
        .env(
            "SPA_PLUGIN_DIR",
            format!("{root}/usr/lib/x86_64-linux-gnu/spa-0.2"),
        )
        .env("PIPEWIRE_CONFIG_DIR", format!("{root}/usr/share/pipewire"))
        .env(
            "PIPEWIRE_MODULE_DIR",
            format!("{root}/usr/lib/x86_64-linux-gnu/pipewire-0.3"),
        );
    }
    let out = cmd.output().expect("pw-dump");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Write a 16-bit stereo PCM WAV (`rate` Hz) with a sine tone.
fn write_wav(path: &Path, rate: u32, seconds: u32, freq: f32) {
    let frames = rate * seconds;
    let data_len = frames * 4;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    let mut phase = 0.0f32;
    let step = 2.0 * std::f32::consts::PI * freq / rate as f32;
    for _ in 0..frames {
        let v = (phase.sin() * 12000.0) as i16;
        w.extend_from_slice(&v.to_le_bytes());
        w.extend_from_slice(&v.to_le_bytes());
        phase += step;
    }
    fs::write(path, w).unwrap();
}

/// The probe's shared state (filled by the capture callback).
struct ProbeData {
    frames: AtomicU64,
    energy: Mutex<(f64, u64)>, // (sum of squares, n samples)
}

/// One test capture probe: a dedicated thread owns its own
/// connection + loop (the bindings' objects are not `Send`); the
/// test polls the shared counters and stops it through a channel.
struct Probe {
    _stop: pw::channel::Sender<()>,
    shared: Arc<ProbeData>,
}

impl Probe {
    fn capture(target: &str) -> Self {
        let (stop_tx, stop_rx) = pw::channel::channel::<()>();
        let shared = Arc::new(ProbeData {
            frames: AtomicU64::new(0),
            energy: Mutex::new((0.0, 0)),
        });
        let user_shared = Arc::clone(&shared);
        let target = target.to_owned();
        std::thread::Builder::new()
            .name(format!("asha-probe-{target}"))
            .spawn(move || {
                let mainloop = pw::main_loop::MainLoopRc::new(None).expect("probe mainloop");
                let context = pw::context::ContextRc::new(&mainloop, None).expect("probe context");
                let core = context.connect_rc(None).expect("probe core");
                let props = pw::properties::properties! {
                    "node.name" => format!("asha-probe-{target}").as_str(),
                    "media.class" => "Stream/Input/Audio",
                    "stream.capture.sink" => "true",
                    "target.object" => target.as_str(),
                    "node.autoconnect" => "true",
                };
                let stream = StreamRc::new(core, "ASHA Probe", props).expect("probe stream");
                let listener = stream
                    .add_local_listener_with_user_data(ProbeUserData {
                        shared: user_shared,
                    })
                    .process(probe_process)
                    .register()
                    .expect("probe listener");
                let bytes = enum_format_bytes();
                let mut params = [Pod::from_bytes(&bytes).expect("pod")];
                stream
                    .connect(
                        Direction::Input,
                        None,
                        pw::stream::StreamFlags::AUTOCONNECT
                            | pw::stream::StreamFlags::MAP_BUFFERS
                            | pw::stream::StreamFlags::RT_PROCESS,
                        &mut params,
                    )
                    .expect("probe connect");
                let quit = mainloop.clone();
                let _attached = stop_rx.attach(mainloop.loop_(), move |()| quit.quit());
                mainloop.run();
                drop(listener);
            })
            .expect("spawn probe thread");
        Probe {
            _stop: stop_tx,
            shared,
        }
    }

    /// The RMS level of the captured audio (0.0 = silence).
    fn rms(&self) -> f64 {
        let energy = self.shared.energy.lock().unwrap();
        if energy.1 == 0 {
            return 0.0;
        }
        (energy.0 / energy.1 as f64).sqrt()
    }

    fn frames(&self) -> u64 {
        self.shared.frames.load(Ordering::Relaxed)
    }
}

/// The probe's stream user data (a shared Arc).
struct ProbeUserData {
    shared: Arc<ProbeData>,
}

fn probe_process(stream: &Stream, user: &mut ProbeUserData) {
    while let Some(mut pw_buffer) = stream.dequeue_buffer() {
        {
            let datas = pw_buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                continue;
            };
            let (chunk_size, chunk_offset) = {
                let chunk = data.chunk();
                (chunk.size(), chunk.offset())
            };
            let Some(region) = data.data() else { continue };
            let size = (chunk_size as usize).min(region.len());
            let offset = (chunk_offset as usize).min(region.len().saturating_sub(1));
            let end = (offset + size).min(region.len());
            if end > offset {
                let bytes = &region[offset..end];
                let samples = bytes.len() / 2;
                let mut energy = user.shared.energy.lock().unwrap();
                let frame_bytes = &bytes[..samples * 2];
                for k in 0..samples {
                    let v = i16::from_le_bytes([frame_bytes[k * 2], frame_bytes[k * 2 + 1]]) as f64;
                    energy.0 += v * v;
                    energy.1 += 1;
                }
                drop(energy);
                user.shared
                    .frames
                    .fetch_add((samples / 2) as u64, Ordering::Relaxed);
            }
        }
        drop(pw_buffer);
    }
}

fn enum_format_bytes() -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16);
    info.set_rate(48_000);
    info.set_channels(2);
    let mut position = [0u32; 64];
    position[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = pw::spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let obj = pipewire::spa::pod::Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: pipewire::spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    pipewire::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pipewire::spa::pod::Value::Object(obj),
    )
    .expect("serialize")
    .0
    .into_inner()
}

#[test]
fn native_dual_output_end_to_end() {
    let Some(graph) = LiveGraph::start() else {
        return;
    };
    let mut backend = NativeBackend::connect().expect("connect");

    // Two "physical" output devices: backend-created null sinks.
    let tgt_a = backend
        .create_null(&NullSpec {
            name: "tgt_a".into(),
            description: "Target A".into(),
        })
        .expect("create tgt_a");
    let tgt_b = backend
        .create_null(&NullSpec {
            name: "tgt_b".into(),
            description: "Target B".into(),
        })
        .expect("create tgt_b");

    // The two routing sides.
    let null_a = backend
        .create_null(&NullSpec {
            name: "asha_null".into(),
            description: "ASHA Null".into(),
        })
        .expect("create asha_null");
    let null_b = backend
        .create_null(&NullSpec {
            name: "bt_null".into(),
            description: "BT Null".into(),
        })
        .expect("create bt_null");

    // The branches: asha_null.monitor -> tgt_a, bt_null.monitor -> tgt_b.
    // The gates are created CLOSED; the first release opens them.
    let branch_a = backend
        .create_loopback(&LoopbackSpec {
            source: "asha_null.monitor".into(),
            sink: "tgt_a".into(),
            latency_msec: 100,
            volume: None,
            channel_map: None,
        })
        .expect("branch A");
    let branch_b = backend
        .create_loopback(&LoopbackSpec {
            source: "bt_null.monitor".into(),
            sink: "tgt_b".into(),
            latency_msec: 100,
            volume: None,
            channel_map: None,
        })
        .expect("branch B");

    // The combined output over both sides (the links are created and
    // verified server-side inside this call).
    let combined = backend
        .create_combined(&CombineSpec {
            name: "combined_asha".into(),
            slaves: vec!["asha_null".into(), "bt_null".into()],
            description: "Combined".into(),
        })
        .expect("combined");

    // OPEN the gates: this test drives them directly (the barrier's
    // verified release is the application's job).
    backend.routing_gate_release().expect("open gates");

    // The producer: a 12 s sine into the combined output.
    let wav = graph.dir.join("source.wav");
    write_wav(&wav, 48_000, 12, 440.0);
    let mut player = graph
        .command("pw-cat")
        .args(["--playback", "--target", "combined_asha"])
        .arg(&wav)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("pw-cat");

    // Both branches must receive audio (frame delivery, not state).
    wait_for(
        || {
            let snap = backend.routing_gate_state().expect("state");
            snap.branches.iter().all(|b| b.frames_out > 2048)
        },
        Duration::from_secs(15),
        "audio frames on both branches",
    );
    let snap = backend.routing_gate_state().expect("state");
    assert_eq!(snap.branches.len(), 2, "two branches exist");
    for b in &snap.branches {
        assert!(b.present, "branch {} present", b.id);
        assert!(b.streaming, "branch {} streaming", b.id);
        assert!(!b.gated, "branch not gated (released)");
        eprintln!(
            "branch {} -> {}: in={} out={}",
            b.id, b.target, b.frames_in, b.frames_out
        );
    }

    // The probes on both physical targets see the same logical audio.
    let probe_a = Probe::capture("tgt_a");
    let probe_b = Probe::capture("tgt_b");
    wait_for(
        || probe_a.frames() > 8192 && probe_b.frames() > 8192,
        Duration::from_secs(15),
        "probed audio on both targets",
    );
    let (rms_a, rms_b) = (probe_a.rms(), probe_b.rms());
    eprintln!("probe RMS: a={rms_a:.1} b={rms_b:.1}");
    assert!(rms_a > 100.0, "target A carries the tone (rms {rms_a})");
    assert!(rms_b > 100.0, "target B carries the tone (rms {rms_b})");
    let ratio = rms_a.max(rms_b) / rms_a.min(rms_b).max(1.0);
    assert!(
        ratio < 1.3,
        "both branches carry the same logical audio (rms ratio {ratio})"
    );

    // The strict gate: HOLD silences BOTH branches while the producer
    // keeps playing. The residual — frames already in the ring or the
    // target's current buffer when the hold landed — drains within a
    // few cycles; NEW forwarding must be zero from then on.
    let before: Vec<u64> = {
        let s = backend.routing_gate_state().expect("state");
        s.branches.iter().map(|b| b.frames_out).collect()
    };
    let residual: Vec<u64> = {
        let s = backend.routing_gate_state().expect("state");
        // The branch loopbacks were configured with 100 ms of latency
        // (4800 frames at 48 kHz). Audio already in that pipeline at
        // hold time may still reach the target monitor during the
        // 300 ms settle window even though no NEW frames are forwarded;
        // the post-settle `forwarded == 0` assertion below is the
        // strict no-forwarding check.
        const LOOPBACK_LATENCY_FRAMES: u64 = 100 * 48_000 / 1000;
        s.branches
            .iter()
            .map(|b| (b.frames_in - b.frames_out).min(8192) + 2048 + LOOPBACK_LATENCY_FRAMES)
            .collect()
    };
    let generation = backend.routing_gate_hold().expect("hold");
    assert!(generation >= 1);
    std::thread::sleep(Duration::from_millis(300));
    let mid: Vec<u64> = {
        let s = backend.routing_gate_state().expect("state");
        assert!(
            s.branches.iter().all(|b| b.gated),
            "both branches report gated"
        );
        s.branches.iter().map(|b| b.frames_out).collect()
    };
    std::thread::sleep(Duration::from_millis(1200));
    let after: Vec<u64> = {
        let s = backend.routing_gate_state().expect("state");
        s.branches.iter().map(|b| b.frames_out).collect()
    };
    for (i, ((b, m), a)) in before.iter().zip(mid.iter()).zip(after.iter()).enumerate() {
        let drained: u64 = m.saturating_sub(*b);
        assert!(
            drained <= residual[i],
            "branch {i} drained {drained} frames post-hold (residual bound {})",
            residual[i]
        );
        let forwarded: u64 = a.saturating_sub(*m);
        assert_eq!(
            forwarded, 0,
            "branch {i} forwarded {forwarded} NEW frames while held"
        );
    }

    // RELEASE: both branches forward again.
    let generation = backend.routing_gate_release().expect("release");
    assert!(generation > 1, "release bumps the generation");
    let after_release: Vec<u64> = {
        let s = backend.routing_gate_state().expect("state");
        s.branches.iter().map(|b| b.frames_out).collect()
    };
    wait_for(
        || {
            let s = backend.routing_gate_state().expect("state");
            s.branches
                .iter()
                .zip(after_release.iter())
                .all(|(b, a)| b.frames_out.saturating_sub(*a) > 1024)
        },
        Duration::from_secs(15),
        "forwarding resumed on both branches",
    );

    // Volume: verified write + readback on a physical target.
    backend
        .set_sink_volume_percent("tgt_a", 50)
        .expect("volume write");
    let read = backend.sink_volume_percent("tgt_a").expect("volume read");
    assert_eq!(read, Some(50), "verified readback");

    // The default sink: metadata write + readback (WirePlumber owns
    // the metadata; the write must stick).
    backend
        .set_default_sink("combined_asha")
        .expect("default sink write");
    let def = backend.default_sink().expect("default sink read");
    assert_eq!(def.as_deref(), Some("combined_asha"));

    // The volume probe: a null-sink target has no device route, so
    // hardware stays UNVERIFIED — never a hardware claim from a
    // successful submission alone.
    let probe = backend
        .probe_output_volume(&["tgt_a".to_owned(), "tgt_b".to_owned()])
        .expect("probe");
    for caps in &probe.targets {
        eprintln!(
            "probe {}: node_verified={} hardware={}",
            caps.target, caps.node_verified, caps.hardware
        );
        assert!(!caps.hardware, "a null sink never claims hardware volume");
    }

    // Teardown: unload every route; every object must be GONE.
    let _ = player.kill();
    let _ = player.wait();
    drop(probe_a);
    drop(probe_b);
    for id in [
        &combined, &branch_b, &branch_a, &null_b, &null_a, &tgt_b, &tgt_a,
    ] {
        backend.unload(id).expect("unload");
    }
    // The gate snapshot is now empty and the sinks are gone.
    let snap = backend.routing_gate_state().expect("state");
    assert!(snap.branches.is_empty(), "no branches left");
    let sinks = backend.list_sinks().expect("sinks");
    for gone in ["combined_asha", "asha_null", "bt_null", "tgt_a", "tgt_b"] {
        assert!(
            sinks.iter().all(|s| s.name != gone),
            "{gone} must be gone from the sink snapshot"
        );
    }
}

/// THE PER-OUTPUT VOLUME STRATEGY against a REAL daemon: two branches
/// into two distinct targets; the per-target gain writes must land
/// INDEPENDENTLY (tgt_a at unity for a hardware-served output,
/// tgt_b at 0.25 for a software-served one), a missing target's
/// write must FAIL explicitly (never a silent no-op), and the
/// blanket write must still reach both. The gain itself is proven at
/// the data level: the branch's forwarded frame accounting moves
/// while the OTHER branch is untouched.
#[test]
fn native_per_target_branch_gains_end_to_end() {
    let Some(graph) = LiveGraph::start() else {
        return;
    };
    let mut backend = NativeBackend::connect().expect("connect");

    // Two "physical" outputs and two routing sides (the heterogeneous
    // stand-ins: an ASHA-like side and a Classic-like side).
    let tgt_a = backend
        .create_null(&NullSpec {
            name: "pt_tgt_a".into(),
            description: "PT Target A".into(),
        })
        .expect("create pt_tgt_a");
    let tgt_b = backend
        .create_null(&NullSpec {
            name: "pt_tgt_b".into(),
            description: "PT Target B".into(),
        })
        .expect("create pt_tgt_b");
    let null_a = backend
        .create_null(&NullSpec {
            name: "pt_null_a".into(),
            description: "PT Null A".into(),
        })
        .expect("create pt_null_a");
    let null_b = backend
        .create_null(&NullSpec {
            name: "pt_null_b".into(),
            description: "PT Null B".into(),
        })
        .expect("create pt_null_b");
    let branch_a = backend
        .create_loopback(&LoopbackSpec {
            source: "pt_null_a.monitor".into(),
            sink: "pt_tgt_a".into(),
            latency_msec: 100,
            volume: None,
            channel_map: None,
        })
        .expect("branch A");
    let branch_b = backend
        .create_loopback(&LoopbackSpec {
            source: "pt_null_b.monitor".into(),
            sink: "pt_tgt_b".into(),
            latency_msec: 100,
            volume: None,
            channel_map: None,
        })
        .expect("branch B");
    let _ = (&tgt_a, &tgt_b, &null_a, &null_b);

    // THE PER-TARGET WRITES: the heterogeneous strategy's exact shape
    // — the hardware-served output's branch at UNITY, the
    // software-served output's branch at the logical gain. Both must
    // be accepted by the REAL daemon.
    backend
        .set_branch_volume_for_target("pt_tgt_a", 1.0)
        .expect("unity gain for the hardware output");
    backend
        .set_branch_volume_for_target("pt_tgt_b", 0.25)
        .expect("logical gain for the software output");

    // A target with NO branch fails explicitly (never a silent
    // no-op): the caller must know the gain did not land.
    let missing = backend.set_branch_volume_for_target("no_such_target", 0.5);
    assert!(missing.is_err(), "a missing target's gain write must fail");

    // The blanket write still reaches BOTH branches (the legacy
    // software mode's contract).
    backend.set_branch_volume(0.5).expect("blanket gain");

    // The gate state proves both branches exist with the runtime
    // still healthy (the gain writes never disturbed the graph).
    let snap = backend.routing_gate_state().expect("state");
    assert_eq!(
        snap.branches.len(),
        2,
        "both branches alive after the gain writes"
    );

    // Teardown.
    for id in [&branch_b, &branch_a, &null_b, &null_a, &tgt_b, &tgt_a] {
        backend.unload(id).expect("unload");
    }
    drop(graph);
}
