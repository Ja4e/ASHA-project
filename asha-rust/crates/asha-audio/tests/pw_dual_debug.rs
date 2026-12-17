#![cfg(feature = "pipewire")]
#[path = "common/live_env.rs"]
mod live_env;
// Direct repro of native_dual_output_end_to_end using the SAME
// backend API, but dumping the graph at each stage to find where
// tgt_a's audio goes silent. Run with the same env as the live
// tests (PATH=pw-bin, ASHA_PW_SYSROOT, ASHA_REQUIRE_LIVE_PW=1).
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use asha_audio::pw::NativeBackend;
use asha_audio::routing::{CombineSpec, LoopbackSpec, NullSpec, RoutingBackend};

const PY_PARSE: &str = r#"
import json, sys
g = json.load(sys.stdin)
nodes = {}
for o in g:
    if o.get("type") == "PipeWire:Interface:Node":
        p = o.get("info", {}).get("props", {})
        nodes[o["id"]] = p.get("node.name", "?")
lines = []
for o in g:
    if o.get("type") == "PipeWire:Interface:Link":
        i = o.get("info", {})
        a = nodes.get(i.get("output-node-id"), "?")
        b = nodes.get(i.get("input-node-id"), "?")
        lines.append(f"{a} -> {b} [{i.get('state','?')}]")
print(" | ".join(lines) if lines else "NO LINKS")
"#;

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

fn dump_graph(tag: &str) {
    let out = Command::new("pw-dump").output().expect("pw-dump");
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    // No JSON dep: count links + list node names via string scan.
    // Hand the raw JSON to python3 (no serde dep needed).
    use std::io::Write;
    let mut py = Command::new("python3")
        .arg("-c")
        .arg(PY_PARSE)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("python3");
    py.stdin.as_mut().unwrap().write_all(s.as_bytes()).unwrap();
    let res = py.wait_with_output().unwrap();
    eprintln!("[{tag}] {}", String::from_utf8_lossy(&res.stdout));
}

use pipewire as pw;
use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pipewire::spa::utils::Direction;
use pipewire::stream::StreamRc;

#[ignore = "diagnostic tool for the null-sink monitor investigation; run with --ignored + live env"]
#[test]
fn dual_output_stage_dump() {
    let Some(graph) = live::LiveGraph::start() else {
        panic!("no live graph");
    };
    let mut backend = NativeBackend::connect().expect("connect");
    for spec in [
        NullSpec {
            name: "tgt_a".into(),
            description: "A".into(),
        },
        NullSpec {
            name: "tgt_b".into(),
            description: "B".into(),
        },
        NullSpec {
            name: "asha_null".into(),
            description: "ASHA".into(),
        },
        NullSpec {
            name: "bt_null".into(),
            description: "BT".into(),
        },
    ] {
        backend.create_null(&spec).expect("create null");
    }
    dump_graph("after nulls");
    backend
        .create_loopback(&LoopbackSpec {
            source: "asha_null.monitor".into(),
            sink: "tgt_a".into(),
            latency_msec: 100,
            volume: None,
            channel_map: None,
        })
        .expect("branch A");
    backend
        .create_loopback(&LoopbackSpec {
            source: "bt_null.monitor".into(),
            sink: "tgt_b".into(),
            latency_msec: 100,
            volume: None,
            channel_map: None,
        })
        .expect("branch B");
    dump_graph("after branches");
    backend
        .create_combined(&CombineSpec {
            name: "combined_asha".into(),
            slaves: vec!["asha_null".into(), "bt_null".into()],
            description: "Combined".into(),
        })
        .expect("combined");
    dump_graph("after combined");
    backend.routing_gate_release().expect("gates");

    // playback into asha_null DIRECTLY (not combined) — isolates the
    // branch path from the combined fan-out.
    let wav = graph.dir.join("direct.wav");
    write_wav(&wav, 48_000, 6, 440.0);
    let mut player = Command::new("pw-cat")
        .args(["--playback", "--target", "asha_null"])
        .arg(&wav)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("pw-cat");
    std::thread::sleep(Duration::from_secs(3));
    let snap = backend.routing_gate_state().expect("state");
    for b in &snap.branches {
        eprintln!(
            "branch {} -> {}: in={} out={}",
            b.id, b.target, b.frames_in, b.frames_out
        );
    }
    dump_graph("during direct playback");
    let _ = player.kill();
    let _ = player.wait();

    // STAGE 2: playback into COMBINED (the dual test's path). The
    // branch frame counters tell whether audio flows; the monitor
    // RMS is captured via pw-cat --record on tgt_a (same semantics
    // as the test's stream probe).
    let wav2 = graph.dir.join("combined.wav");
    write_wav(&wav2, 48_000, 10, 440.0);
    let mut player2 = Command::new("pw-cat")
        .args(["--playback", "--target", "combined_asha"])
        .arg(&wav2)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("pw-cat");
    std::thread::sleep(Duration::from_secs(2));
    // record tgt_a monitor for 3s
    let probe_path = graph.dir.join("probe_a.wav");
    let mut rec = Command::new("pw-cat")
        .args(["--record", "--target", "tgt_a"])
        .arg(&probe_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("pw-cat record");
    std::thread::sleep(Duration::from_secs(3));
    let _ = rec.kill();
    let _ = rec.wait();
    let snap2 = backend.routing_gate_state().expect("state");
    for b in &snap2.branches {
        eprintln!(
            "combined branch {} -> {}: in={} out={}",
            b.id, b.target, b.frames_in, b.frames_out
        );
    }
    // analyze probe (crude rms from i16 samples)
    let data = std::fs::read(&probe_path).unwrap_or_default();
    let i = data.windows(4).position(|w| w == b"data").unwrap_or(0);
    let raw = &data[i + 8..];
    let n = raw.len() / 2;
    let step = (n / 2000).max(1);
    let vals: Vec<i16> = (0..n)
        .step_by(step)
        .map(|k| i16::from_le_bytes([raw[k * 2], raw[k * 2 + 1]]))
        .collect();
    let rms = (vals.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>()
        / vals.len().max(1) as f64)
        .sqrt();
    eprintln!("PROBE_A_RMS_COMBINED={rms:.1} samples={n}");
    let _ = player2.kill();
    let _ = player2.wait();

    // STAGE 3: EXACT dual-test timing — playback starts, then BOTH
    // probes immediately (no settle sleep). If the immediate-probe
    // hypothesis is right, one probe lands on a wrong target.
    let wav3 = graph.dir.join("exact.wav");
    write_wav(&wav3, 48_000, 12, 440.0);
    let mut player3 = Command::new("pw-cat")
        .args(["--playback", "--target", "combined_asha"])
        .arg(&wav3)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("pw-cat");
    // immediate probes (dual test starts both right after spawn)
    let pa = graph.dir.join("exact_a.wav");
    let pb = graph.dir.join("exact_b.wav");
    let mut ra = Command::new("pw-cat")
        .args(["--record", "--target", "tgt_a"])
        .arg(&pa)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut rb = Command::new("pw-cat")
        .args(["--record", "--target", "tgt_b"])
        .arg(&pb)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(5));
    let _ = ra.kill();
    let _ = rb.kill();
    let _ = ra.wait();
    let _ = rb.wait();
    let _ = player3.kill();
    let _ = player3.wait();
    for (tag, path) in [("A", &pa), ("B", &pb)] {
        let data = std::fs::read(path).unwrap_or_default();
        let i = data.windows(4).position(|w| w == b"data").unwrap_or(0);
        let raw = &data[i + 8..];
        let n = raw.len() / 2;
        let step = (n / 2000).max(1);
        let vals: Vec<i16> = (0..n)
            .step_by(step)
            .map(|k| i16::from_le_bytes([raw[k * 2], raw[k * 2 + 1]]))
            .collect();
        let rms = (vals.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>()
            / vals.len().max(1) as f64)
            .sqrt();
        eprintln!("EXACT_TIMING_PROBE_{tag} rms={rms:.1} samples={n}");
    }
    dump_graph("after exact-timing playback");

    // STAGE 5: the ORIGINAL test's exact sequence — playback ONLY
    // into combined (asha_null never driven by a direct stream).
    // Dump the nulls' node states and probe RMS: the hypothesis is
    // asha_null stays SUSPENDED (its monitor delivers silence while
    // frames advance) because nothing ever drove it to RUNNING.
    {
        let wav5 = graph.dir.join("orig.wav");
        write_wav(&wav5, 48_000, 12, 440.0);
        let mut p5 = Command::new("pw-cat")
            .args(["--playback", "--target", "combined_asha"])
            .arg(&wav5)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ra = graph.dir.join("orig_a.wav");
        let mut rec = Command::new("pw-cat")
            .args(["--record", "--target", "tgt_a"])
            .arg(&ra)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_secs(4));
        // node states at probe time
        let out = Command::new("pw-dump").output().expect("pw-dump");
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        for name in ["asha_null", "bt_null", "tgt_a", "tgt_b", "combined_asha"] {
            // find the object with this node.name, print its state
            if let Some(i) = s.find(&format!("\"node.name\": \"{name}\"")) {
                // the state field appears in the same info object; search forward and backward
                let region = &s[i.saturating_sub(400)..(i + 600).min(s.len())];
                let st = region
                    .match_indices("\"state\"")
                    .map(|(k, _)| &region[k..k + 40])
                    .next()
                    .unwrap_or("state?");
                eprintln!("STAGE5 node {name}: {st}");
            }
        }
        let _ = rec.kill();
        let _ = rec.wait();
        let _ = p5.kill();
        let _ = p5.wait();
        let data = std::fs::read(&ra).unwrap_or_default();
        let i = data.windows(4).position(|w| w == b"data").unwrap_or(0);
        let raw = &data[i + 8..];
        let n = raw.len() / 2;
        let step = (n / 2000).max(1);
        let vals: Vec<i16> = (0..n)
            .step_by(step)
            .map(|k| i16::from_le_bytes([raw[k * 2], raw[k * 2 + 1]]))
            .collect();
        let rms = (vals.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>()
            / vals.len().max(1) as f64)
            .sqrt();
        eprintln!("STAGE5_PROBE_A rms={rms:.1} samples={n}");
    }

    // STAGE 4: the test's OWN probe (pw crate stream, verbatim
    // semantics) — if THIS one goes silent on tgt_a, the defect is
    // in the Rust stream probe path, not the audio graph.
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Mutex;
        struct PD {
            frames: AtomicU64,
            energy: Mutex<(f64, u64)>,
        }
        let run = graph.dir.clone();
        let mk_probe = |target: String| -> (pw::channel::Sender<()>, Arc<PD>) {
            let pd = Arc::new(PD {
                frames: AtomicU64::new(0),
                energy: Mutex::new((0.0, 0)),
            });
            let (tx, rx) = pw::channel::channel::<()>();
            let pd2 = Arc::clone(&pd);
            let t = target.clone();
            std::thread::spawn(move || {
                let mainloop = pw::main_loop::MainLoopRc::new(None).expect("ml");
                let context = pw::context::ContextRc::new(&mainloop, None).expect("ctx");
                let core = context.connect_rc(None).expect("core");
                let props = pw::properties::properties! {
                    "node.name" => format!("asha-probe-{t}").as_str(),
                    "media.class" => "Stream/Input/Audio",
                    "stream.capture.sink" => "true",
                    "target.object" => t.as_str(),
                    "node.autoconnect" => "true",
                };
                let stream = StreamRc::new(core, "ASHA Probe", props).expect("stream");
                struct UD {
                    shared: Arc<PD>,
                }
                let listener = stream
                    .add_local_listener_with_user_data(UD {
                        shared: Arc::clone(&pd2),
                    })
                    .process(|stream: &pw::stream::Stream, ud: &mut UD| {
                        while let Some(mut b) = stream.dequeue_buffer() {
                            if let Some(data) = b.datas_mut().first_mut() {
                                let (sz, off) = {
                                    let c = data.chunk();
                                    (c.size(), c.offset())
                                };
                                if let Some(region) = data.data() {
                                    let size = (sz as usize).min(region.len());
                                    let offset = (off as usize).min(region.len().saturating_sub(1));
                                    let end = (offset + size).min(region.len());
                                    if end > offset {
                                        let bytes = &region[offset..end];
                                        let samples = bytes.len() / 2;
                                        let mut e = ud.shared.energy.lock().unwrap();
                                        let frame_bytes = &bytes[..samples * 2];
                                        for k in 0..samples {
                                            let v = i16::from_le_bytes([
                                                frame_bytes[k * 2],
                                                frame_bytes[k * 2 + 1],
                                            ])
                                                as f64;
                                            e.0 += v * v;
                                            e.1 += 1;
                                        }
                                        ud.shared
                                            .frames
                                            .fetch_add((samples / 2) as u64, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                    })
                    .register()
                    .expect("listener");
                // S16 48k stereo format pod (verbatim from the test file)
                let bytes = enum_format_bytes();
                let mut params = [pw::spa::pod::Pod::from_bytes(&bytes).expect("pod")];
                stream
                    .connect(
                        Direction::Input,
                        None,
                        pw::stream::StreamFlags::AUTOCONNECT
                            | pw::stream::StreamFlags::MAP_BUFFERS
                            | pw::stream::StreamFlags::RT_PROCESS,
                        &mut params,
                    )
                    .expect("connect");
                let quit = mainloop.clone();
                let _attached = rx.attach(mainloop.loop_(), move |()| quit.quit());
                mainloop.run();
                drop(listener);
            });
            (tx, pd)
        };
        // playback + immediate rust probes (exact dual timing)
        let wav4 = run.join("rust.wav");
        write_wav(&wav4, 48_000, 12, 440.0);
        let mut p4 = Command::new("pw-cat")
            .args(["--playback", "--target", "combined_asha"])
            .arg(&wav4)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (_rxa, pda) = mk_probe("tgt_a".into());
        let (_rxb, pdb) = mk_probe("tgt_b".into());
        let t0 = std::time::Instant::now();
        while t0.elapsed() < Duration::from_secs(8)
            && (pda.frames.load(Ordering::Relaxed) < 8192
                || pdb.frames.load(Ordering::Relaxed) < 8192)
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500));
        let ea = pda.energy.lock().unwrap();
        let rms_a = if ea.1 == 0 {
            0.0
        } else {
            (ea.0 / ea.1 as f64).sqrt()
        };
        let eb = pdb.energy.lock().unwrap();
        let rms_b = if eb.1 == 0 {
            0.0
        } else {
            (eb.0 / eb.1 as f64).sqrt()
        };
        eprintln!(
            "RUST_PROBE A: frames={} rms={rms_a:.1} | B: frames={} rms={rms_b:.1}",
            pda.frames.load(Ordering::Relaxed),
            pdb.frames.load(Ordering::Relaxed)
        );
        let _ = p4.kill();
        let _ = p4.wait();
        let _ = _rxa.send(());
        let _ = _rxb.send(());
    }
    drop(graph);
}

fn write_wav(path: &std::path::Path, rate: u32, secs: u32, freq: f64) {
    use std::fs::File;
    use std::io::Write;
    let mut f = File::create(path).unwrap();
    let n = rate * secs;
    let data_len = n * 4;
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36 + data_len).to_le_bytes()).unwrap();
    f.write_all(b"WAVE").unwrap();
    f.write_all(b"fmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&rate.to_le_bytes()).unwrap();
    f.write_all(&(rate * 4).to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_len.to_le_bytes()).unwrap();
    for i in 0..n {
        let v =
            (12000.0 * (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin()) as i16;
        f.write_all(&v.to_le_bytes()).unwrap();
        f.write_all(&v.to_le_bytes()).unwrap();
    }
}

// The live-graph harness (a minimal copy of the test file's own).
mod live {
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::live_env::{ChildGuard, LiveEnv};

    pub struct LiveGraph {
        pub dir: PathBuf,
        _root: tempfile::TempDir,
        _env: LiveEnv,
        children: Vec<ChildGuard>,
    }
    impl LiveGraph {
        pub fn start() -> Option<LiveGraph> {
            let mut env_guard = LiveEnv::new();
            let tempdir = tempfile::Builder::new()
                .prefix("asha-dbg.")
                .tempdir()
                .unwrap();
            let dir = tempdir.path().to_path_buf();
            let run = dir.join("run");
            fs::create_dir_all(&run).unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
            let bus = format!("unix:path={}", run.join("bus").display());
            let mut env: Vec<(String, String)> = vec![
                ("XDG_RUNTIME_DIR".into(), run.display().to_string()),
                ("DBUS_SESSION_BUS_ADDRESS".into(), bus.clone()),
            ];
            if let Ok(root) = std::env::var("ASHA_PW_SYSROOT") {
                let root = PathBuf::from(root);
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
                env.push((
                    "WIREPLUMBER_CONFIG_DIR".into(),
                    root.join("usr/share/wireplumber").display().to_string(),
                ));
                env.push((
                    "WIREPLUMBER_MODULE_DIR".into(),
                    root.join("usr/lib/x86_64-linux-gnu/wireplumber-0.5")
                        .display()
                        .to_string(),
                ));
                env.push((
                    "WIREPLUMBER_DATA_DIR".into(),
                    root.join("usr/share/wireplumber").display().to_string(),
                ));
                env.push((
                    "LD_LIBRARY_PATH".into(),
                    root.join("usr/lib/x86_64-linux-gnu").display().to_string(),
                ));
            }
            let mut children = Vec::new();
            let spawn = |prog: &str, args: &[&str], log: &str| -> ChildGuard {
                let mut c = Command::new(prog);
                c.args(args)
                    .envs(env.iter().cloned())
                    .stdin(Stdio::null())
                    .stdout(Stdio::null());
                c.stderr(fs::File::create(dir.join(log)).unwrap());
                ChildGuard::new(c.spawn().unwrap_or_else(|e| panic!("spawn {prog}: {e}")))
            };
            children.push(spawn(
                "dbus-daemon",
                &["--session", "--nofork", &format!("--address={bus}")],
                "dbus.log",
            ));
            wait_for(|| run.join("bus").exists(), Duration::from_secs(10), "bus");
            children.push(spawn("pipewire", &[], "pipewire.log"));
            wait_for(
                || run.join("pipewire-0").exists(),
                Duration::from_secs(10),
                "pw socket",
            );
            children.push(spawn("wireplumber", &[], "wireplumber.log"));
            // WP readiness: fixed settle (its clients register
            // asynchronously; the original test checks the dump for
            // the WirePlumber client names).
            std::thread::sleep(Duration::from_secs(4));
            env_guard.set("XDG_RUNTIME_DIR", run.as_os_str());
            env_guard.remove("PIPEWIRE_REMOTE");
            if let Ok(root) = std::env::var("ASHA_PW_SYSROOT") {
                let root = PathBuf::from(root);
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
    }
    impl Drop for LiveGraph {
        fn drop(&mut self) {
            for c in self.children.iter_mut().rev() {
                c.terminate();
            }
        }
    }
    pub fn wait_for<F: Fn() -> bool>(f: F, to: Duration, what: &str) {
        let t = Instant::now();
        while !f() {
            if t.elapsed() > to {
                panic!("timeout waiting for {what}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
