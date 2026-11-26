// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! b regression: the app-side ASHA Start payload, byte for
//! byte against the Python oracle
//! (`AshaControlSettings.start_payload`):
//! `(opcode_start, codec, audio_type, int(volume, volume_base),
//! other_state)` with the registry defaults `(1, 1, 3, "0x00"/16 → 0,
//! auto)` and `_other_state` deriving 'auto' from the live session.
//! The previous Rust code scaled a mis-coerced fallback (8/16×255=127)
//! and hardcoded other_state 0.

use asha_app::app::stream_control::{derive_other_state, python_int, StreamControlSettings};

fn s(volume: &str, base: i64) -> StreamControlSettings {
    StreamControlSettings {
        volume: volume.into(),
        volume_base: base,
        ..Default::default()
    }
}

#[test]
fn default_payload_matches_the_python_oracle() {
    // Python defaults: (1, 1, 3, int("0x00", 16)=0, other_state).
    let d = StreamControlSettings::default();
    assert_eq!(d.opcode_start, 1);
    assert_eq!(d.opcode_stop, 2);
    assert_eq!(d.codec, 1);
    assert_eq!(d.audio_type, 3);
    assert_eq!(d.volume, "0x00");
    assert_eq!(d.volume_base, 16);
    assert_eq!(d.write_timeout, 10.0);
    assert_eq!(d.start_payload(0), vec![0x01, 0x01, 0x03, 0x00, 0x00]);
    assert_eq!(d.start_payload(1), vec![0x01, 0x01, 0x03, 0x00, 0x01]);
    assert_eq!(d.stop_payload(), vec![0x02]);
}

#[test]
fn decimal_and_hexadecimal_configuration_decode_like_python_int() {
    assert_eq!(s("128", 10).start_payload(0)[3], 128);
    assert_eq!(s("0xFF", 16).start_payload(0)[3], 255);
    assert_eq!(s("ff", 16).start_payload(0)[3], 255);
    assert_eq!(s("10", 16).start_payload(0)[3], 16);
    // 0o777 = 511: decodes, then clamps into one byte (invalid-config
    // edge; Python leaves this to the writer).
    assert_eq!(s("777", 8).start_payload(0)[3], 255);
    // Python int() quirks.
    assert_eq!(python_int(" 1_0 ", 16), Some(16));
    assert_eq!(python_int("-64", 16), Some(-100));
    assert_eq!(python_int("+7", 10), Some(7));
    assert_eq!(python_int("zz", 10), None);
    assert_eq!(python_int("0x10", 10), None); // prefix must match the base
    assert_eq!(python_int("", 16), None);
    assert_eq!(python_int("10", 1), None); // base outside 2..=36
}

#[test]
fn other_state_modes_match_the_python_controller() {
    assert_eq!(derive_other_state("connected", 0), 1);
    assert_eq!(derive_other_state("not_connected", 3), 0);
    assert_eq!(derive_other_state("auto", 0), 0);
    assert_eq!(derive_other_state("auto", 1), 1);
    assert_eq!(derive_other_state("auto", 2), 1);
}

#[test]
fn full_payload_uses_every_configured_byte() {
    let mut st = s("0x80", 16);
    st.other_state = "connected".into();
    assert_eq!(st.start_payload(1), vec![0x01, 0x01, 0x03, 0x80, 0x01]);
    st.codec = 2;
    st.audio_type = 0;
    st.opcode_start = 5;
    assert_eq!(st.start_payload(0), vec![0x05, 0x02, 0x00, 0x80, 0x00]);
}

#[test]
fn undecodable_volume_falls_back_to_the_default_byte() {
    // The Python schema rejects undecodable strings at validation; the
    // Rust payload path decodes them to the default byte (0) instead
    // of the old scaled value.
    assert_eq!(s("zz", 10).start_payload(0)[3], 0);
}

#[test]
fn engine_enable_matrix_produces_the_same_payload() {
    // ASHA_CONTROL.ENABLED / FORWARDING_HOLD.ENABLED gate engine
    // construction (app wiring); any engine that IS constructed reads
    // these same settings, so the payload is identical in every
    // combination.
    for enabled in [true, false] {
        let st = StreamControlSettings {
            enabled,
            ..Default::default()
        };
        assert_eq!(st.start_payload(0), vec![0x01, 0x01, 0x03, 0x00, 0x00]);
        assert_eq!(st.start_payload(1), vec![0x01, 0x01, 0x03, 0x00, 0x01]);
    }
}
