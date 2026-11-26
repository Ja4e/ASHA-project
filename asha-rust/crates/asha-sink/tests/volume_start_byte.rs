// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! a regression: the ACP Start volume byte end to end.
//!
//! The C++ oracle (`Side.cxx:511-513`): every Start reads the
//! configured volume for its ear (`Config::LeftVolume()/RightVolume()`,
//! default -64 = wire byte 0xC0) and writes
//! `{START, G722_16KHZ, 0, (uint8_t)m_volume, (uint8_t)otherstate}`.
//! The Rust sink previously hardcoded -60 (0xC4) and never read the
//! configured volumes. These tests inspect the
//! volume that reaches the transport Start call and the serialized
//! payload byte, not just the config parser.

mod common;

use std::sync::{Arc, Mutex};

use asha_sink::config::{ArgsOutcome, SinkConfig};
use asha_sink::device::Device;
use asha_sink::gate::ForwardingGate;
use asha_sink::side::acp_start_payload;

use common::MockSideHandle;

const LEFT: &str = "left";
const RIGHT: &str = "right";

fn shared(volumes: impl FnOnce(&mut SinkConfig)) -> Arc<Mutex<SinkConfig>> {
    let mut c = SinkConfig::default();
    volumes(&mut c);
    Arc::new(Mutex::new(c))
}

#[test]
fn default_volume_is_minus_64_and_serializes_to_0xc0() {
    // Config.cxx:16-17: s_left_volume = s_right_volume = -64.
    let d = Device::new("D", Some(Arc::new(ForwardingGate::new())));
    let left = MockSideHandle::new(true, 7);
    let right = MockSideHandle::new(false, 7);
    d.add_side(LEFT, left.clone().boxed());
    d.add_side(RIGHT, right.clone().boxed());
    d.stream_start();
    assert_eq!(left.start_volumes(), vec![-64]);
    assert_eq!(right.start_volumes(), vec![-64]);
    // {START=1, G722_16KHZ=1, audiotype=0, volume 0xC0, otherstate 1}
    assert_eq!(acp_start_payload(-64, true), [0x01, 0x01, 0x00, 0xC0, 0x01]);
    assert_eq!(acp_start_payload(-64, false)[3], 0xC0);
}

#[test]
fn explicit_configured_volumes_reach_the_matching_ear() {
    let d = Device::with_config(
        "D",
        None,
        shared(|c| {
            c.left_volume = -100;
            c.right_volume = -40;
        }),
    );
    let left = MockSideHandle::new(true, 7);
    let right = MockSideHandle::new(false, 7);
    d.add_side(LEFT, left.clone().boxed());
    d.add_side(RIGHT, right.clone().boxed());
    d.stream_start();
    assert_eq!(left.start_volumes(), vec![-100]);
    assert_eq!(right.start_volumes(), vec![-40]);
    assert_eq!(acp_start_payload(-100, true)[3], 0x9C);
    assert_eq!(acp_start_payload(-40, true)[3], 0xD8);
}

#[test]
fn boundary_values_serialize_unchanged() {
    assert_eq!(acp_start_payload(0, false)[3], 0x00);
    assert_eq!(acp_start_payload(-128, false)[3], 0x80);
    let d = Device::with_config(
        "D",
        None,
        shared(|c| {
            c.left_volume = 0;
            c.right_volume = -128;
        }),
    );
    let left = MockSideHandle::new(true, 7);
    let right = MockSideHandle::new(false, 7);
    d.add_side(LEFT, left.clone().boxed());
    d.add_side(RIGHT, right.clone().boxed());
    d.stream_start();
    assert_eq!(left.start_volumes(), vec![0]);
    assert_eq!(right.start_volumes(), vec![-128]);
}

#[test]
fn runtime_volume_changes_are_visible_to_later_starts() {
    // `Device::SetStreamVolume` persists through the shared config (the
    // C++ `Config::SetConfigItem` statics), and `Side::Start` re-reads
    // it at every start — runtime and startup cannot diverge.
    let cfg = shared(|_| {});
    let d1 = Device::with_config("D", None, Arc::clone(&cfg));
    let left = MockSideHandle::new(true, 7);
    d1.add_side(LEFT, left.clone().boxed());
    d1.stream_start();
    assert_eq!(left.start_volumes(), vec![-64]);

    d1.set_stream_volume(true, -90);
    assert_eq!(left.volume_calls(), vec![-90]);
    assert_eq!(cfg.lock().unwrap().left_volume, -90);
    assert_eq!(cfg.lock().unwrap().right_volume, -64);

    // A later start (a restarted device sharing the config, exactly
    // what the C++ statics give) re-reads the configured volume.
    let d2 = Device::with_config("D", None, Arc::clone(&cfg));
    let left2 = MockSideHandle::new(true, 7);
    d2.add_side(LEFT, left2.clone().boxed());
    d2.stream_start();
    assert_eq!(left2.start_volumes(), vec![-90]);
}

#[test]
fn positive_runtime_volume_clamps_to_zero() {
    // `Side::SetStreamVolume`: the range is -128..0, positive clamps
    // to 0.
    let d = Device::new("D", None);
    let left = MockSideHandle::new(true, 7);
    d.add_side(LEFT, left.clone().boxed());
    d.set_stream_volume(true, 5);
    assert_eq!(left.volume_calls(), vec![0]);
    d.stream_start();
    assert_eq!(left.start_volumes(), vec![0]);
}

#[test]
fn cli_volume_argument_reaches_the_start_byte() {
    // `--volume -100` sets both ears (the C++ "volume" config key);
    // the manager launches the sink with exactly this flag.
    let mut c = SinkConfig::default();
    let argv = vec!["--volume".to_string(), "-100".to_string()];
    assert!(matches!(c.read_args(&argv), ArgsOutcome::Ok));
    assert_eq!(c.left_volume, -100);
    assert_eq!(c.right_volume, -100);

    let d = Device::with_config("D", None, Arc::new(Mutex::new(c)));
    let left = MockSideHandle::new(true, 7);
    d.add_side(LEFT, left.clone().boxed());
    d.stream_start();
    assert_eq!(left.start_volumes(), vec![-100]);
    assert_eq!(acp_start_payload(-100, false)[3], 0x9C);
}

#[test]
fn invalid_volume_values_are_rejected_by_the_config_parser() {
    for bad in ["1", "-129", ""] {
        let mut c = SinkConfig::default();
        let argv = vec!["--volume".to_string(), bad.to_string()];
        assert!(
            matches!(c.read_args(&argv), ArgsOutcome::Error(_)),
            "volume {bad:?} must be rejected (range -128..0)"
        );
    }
}

#[test]
fn per_ear_cli_arguments_reach_the_start_byte() {
    let mut c = SinkConfig::default();
    let argv = vec![
        "--left_volume".to_string(),
        "-90".to_string(),
        "--right_volume".to_string(),
        "-50".to_string(),
    ];
    assert!(matches!(c.read_args(&argv), ArgsOutcome::Ok));
    let d = Device::with_config("D", None, Arc::new(Mutex::new(c)));
    let left = MockSideHandle::new(true, 7);
    let right = MockSideHandle::new(false, 7);
    d.add_side(LEFT, left.clone().boxed());
    d.add_side(RIGHT, right.clone().boxed());
    d.stream_start();
    assert_eq!(left.start_volumes(), vec![-90]);
    assert_eq!(right.start_volumes(), vec![-50]);
}

#[test]
fn config_write_round_trips_every_persisted_key() {
    // -7: `Config::Write` emits reconnect, control_socket
    // and both RSSI thresholds; the Rust round-trip must not lose them.
    let mut c = SinkConfig::default();
    let argv = vec![
        "--reconnect".to_string(),
        "--control_socket".to_string(),
        "/tmp/x.sock".to_string(),
        "--rssi_paired".to_string(),
        "-70".to_string(),
        "--rssi_unpaired".to_string(),
        "-60".to_string(),
    ];
    assert!(matches!(c.read_args(&argv), ArgsOutcome::Ok));
    let text = c.write();
    for expected in [
        "reconnect\n",
        "control_socket /tmp/x.sock\n",
        "rssi_paired -70\n",
        "rssi_unpaired -60\n",
    ] {
        assert!(
            text.contains(expected),
            "write() lost {expected:?} in:\n{text}"
        );
    }
    // And the written form parses back to the same values (only keys
    // get the `--` prefix; values like -64 stay verbatim).
    let mut c2 = SinkConfig::default();
    let pairs: Vec<String> = text
        .lines()
        .flat_map(|l| {
            let mut it = l.split_whitespace();
            let key = format!("--{}", it.next().unwrap_or(""));
            let mut v = vec![key];
            v.extend(it.map(str::to_string));
            v
        })
        .collect();
    assert!(
        matches!(c2.read_args(&pairs), ArgsOutcome::Ok),
        "from {text}"
    );
    assert!(c2.reconnect);
    assert_eq!(c2.control_socket, "/tmp/x.sock");
    assert_eq!(c2.rssi_paired, -70);
    assert_eq!(c2.rssi_unpaired, -60);
}
