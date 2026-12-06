// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA advertisement parser (R2 of the BlueCaster reconnection
//! investigation): recognize a hearing aid from its BLE advertisement
//! BEFORE any connection, the way BlueCaster's `advert()`
//! (le/modules/asha.rs) does.
//!
//! An ASHA hearing aid advertises a Service Data AD structure
//! (AD type 0x16) whose payload is:
//!
//! ```text
//! byte 0-1: the ASHA service's 16-bit UUID, 0xFDF0 (little-endian:
//!           0xF0 0xFD on the wire)
//! byte 2:   version
//! byte 3:   capabilities — bit 0: right ear, bit 1: binaural
//! byte 4-7: the first four bytes of the HiSyncId (little-endian)
//! ```
//!
//! What BlueZ exposes: the Device1 `ServiceData` property, a
//! `a{sv}` dict keyed by the 16-bit UUID string ("fdf0") whose value
//! is a byte array — exactly the payload after the UUID (version,
//! capabilities, HiSyncId prefix). The parser here accepts BOTH
//! shapes: the BlueZ dict value (payload WITHOUT the leading UUID,
//! as `org.bluez` reports it) and the raw over-the-air AD structure
//! (payload WITH the 0xF0 0xFD prefix), so a unit test can feed
//! either form and a future BlueZ change in either direction cannot
//! silently break recognition.
//!
//! Deliberate limitations (documented, not accidental):
//! * the advertisement identifier is NOT the complete HiSyncId —
//!   only the first four of its eight bytes are on the air. Every
//!   consumer must treat an [`AshaAdvert`] match as "probably this
//!   known aid", never as a verified identity; verification stays
//!   the GATT ReadOnlyProperties read (R1's write gate).
//! * recognition is separate from final verification: this module
//!   parses and matches; the monitor layers it onto its existing
//!   candidate classification without touching the DeviceReady gate.

use crate::bluez::PropValue;

/// The ASHA service's 16-bit UUID as BlueZ spells it in ServiceData
/// keys (lowercase, no separators).
pub const ASHA_SERVICE_DATA_KEY: &str = "fdf0";

/// The ASHA service's 16-bit UUID on the wire (little-endian bytes of
/// 0xFDF0).
pub const ASHA_SERVICE_AD_UUID: [u8; 2] = [0xF0, 0xFD];

/// The capability bits of the advertisement's capabilities byte (the
/// same bits ReadOnlyProperties byte 1 carries).
pub const ADVERT_CAP_RIGHT: u8 = 0x01;
pub const ADVERT_CAP_BINAURAL: u8 = 0x02;

/// What one hearing aid's ASHA advertisement says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AshaAdvert {
    /// The advertisement's version field (informational).
    pub version: u8,
    /// Which ear this aid is (capability bit 0).
    pub right: bool,
    /// One of a binaural pair (capability bit 1).
    pub binaural: bool,
    /// The first four bytes of the HiSyncId — the ADVERTISEMENT
    /// identifier, not the complete GATT identity.
    pub hi_sync_prefix: [u8; 4],
}

impl AshaAdvert {
    /// The prefix in the same little-endian reading the GATT identity
    /// uses: `u64::from_le_bytes(hi_sync_id)[..4] == prefix_le()`.
    pub fn prefix_le(&self) -> u32 {
        u32::from_le_bytes(self.hi_sync_prefix)
    }
}

/// Parse the Service Data payload as BlueZ reports it through
/// Device1.ServiceData: the value of the "fdf0" key, WITHOUT the
/// leading 16-bit UUID — `version, capabilities, hi_sync_prefix[4]`.
///
/// Returns None for a missing key, a non-array value, or a payload
/// shorter than six bytes. A LONGER payload is accepted (forward
/// compatibility: the spec's advertisement format may grow).
pub fn parse_service_data_value(value: &PropValue) -> Option<AshaAdvert> {
    let bytes = value.as_bytes()?;
    parse_payload(bytes)
}

/// Parse the raw over-the-air Service Data AD structure payload:
/// `UUID16 (0xF0 0xFD), version, capabilities, hi_sync_prefix[4]`.
/// Accepts the same payload WITHOUT the UUID prefix too (the BlueZ
/// dict-value shape), so both forms parse identically.
pub fn parse_payload(payload: &[u8]) -> Option<AshaAdvert> {
    // Strip the leading 16-bit UUID when present (the over-the-air
    // form). 0xF0 0xFD anywhere else in the payload is data, not a
    // prefix: only the FIRST two bytes can be the UUID.
    let body = if payload.len() >= 2 && payload[0..2] == ASHA_SERVICE_AD_UUID {
        &payload[2..]
    } else {
        payload
    };
    if body.len() < 6 {
        return None;
    }
    Some(AshaAdvert {
        version: body[0],
        right: body[1] & ADVERT_CAP_RIGHT != 0,
        binaural: body[1] & ADVERT_CAP_BINAURAL != 0,
        hi_sync_prefix: [body[2], body[3], body[4], body[5]],
    })
}

/// Extract the ASHA Service Data advert from a Device1 property map's
/// `ServiceData` (`a{sv}`), whatever else the map carries.
pub fn advert_of_service_data(
    props: &std::collections::HashMap<String, PropValue>,
) -> Option<AshaAdvert> {
    let data = props.get("ServiceData")?;
    let PropValue::Dict(entries) = data else {
        return None;
    };
    let (_key, value) = entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(ASHA_SERVICE_DATA_KEY))?;
    parse_service_data_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// The over-the-air AD payload of a binaural right aid of pair
    /// 0x2A2B2C2D: UUID 0xFDF0, version 1, caps 0x03, prefix LE.
    fn ota_advert() -> Vec<u8> {
        vec![0xF0, 0xFD, 0x01, 0x03, 0x2D, 0x2C, 0x2B, 0x2A]
    }

    /// The same advert as BlueZ's ServiceData dict value (no UUID).
    fn bluez_value() -> PropValue {
        PropValue::Bytes(vec![0x01, 0x03, 0x2D, 0x2C, 0x2B, 0x2A])
    }

    #[test]
    fn parses_the_over_the_air_structure() {
        let a = parse_payload(&ota_advert()).expect("valid OTA payload");
        assert_eq!(a.version, 1);
        assert!(a.right && a.binaural);
        assert_eq!(a.hi_sync_prefix, [0x2D, 0x2C, 0x2B, 0x2A]);
    }

    #[test]
    fn parses_the_bluez_dict_value_form() {
        // The same six bytes without the UUID prefix.
        let a = parse_payload(&[0x01, 0x03, 0x2D, 0x2C, 0x2B, 0x2A]).expect("valid");
        assert!(a.right && a.binaural);
        assert_eq!(a.prefix_le(), 0x2A2B2C2D);
        // And through the PropValue entry point.
        let a = parse_service_data_value(&bluez_value()).expect("valid");
        assert_eq!(a.hi_sync_prefix, [0x2D, 0x2C, 0x2B, 0x2A]);
    }

    #[test]
    fn left_aid_has_the_side_bit_clear() {
        let a = parse_payload(&[0xF0, 0xFD, 0x01, 0x02, 1, 2, 3, 4]).expect("valid");
        assert!(!a.right && a.binaural);
        let a = parse_payload(&[0xF0, 0xFD, 0x01, 0x00, 1, 2, 3, 4]).expect("valid");
        assert!(!a.right && !a.binaural);
    }

    #[test]
    fn malformed_advertisements_are_rejected() {
        // Empty / too short in both forms.
        assert!(parse_payload(&[]).is_none());
        assert!(parse_payload(&[0xF0]).is_none());
        assert!(parse_payload(&[0xF0, 0xFD]).is_none());
        assert!(parse_payload(&[0xF0, 0xFD, 0x01, 0x03, 0x2D]).is_none());
        assert!(parse_payload(&[0x01, 0x03]).is_none());
        // A wrong UUID prefix is treated as the no-UUID form — and
        // then fails the length check only when too short; a 6-byte
        // body with a different "prefix" still parses as data (the
        // BlueZ shape cannot be told apart by content alone).
        assert!(parse_payload(&[0x11, 0x22, 0x01, 0x03, 0x2D, 0x2C, 0x2B, 0x2A]).is_some());
        // Non-array ServiceData values.
        assert!(parse_service_data_value(&PropValue::Str("fdf0".into())).is_none());
        assert!(parse_service_data_value(&PropValue::Other).is_none());
    }

    #[test]
    fn longer_payloads_parse_forward_compatible() {
        let a = parse_payload(&[0xF0, 0xFD, 0x01, 0x03, 1, 2, 3, 4, 0xAA, 0xBB]).expect("valid");
        assert_eq!(a.hi_sync_prefix, [1, 2, 3, 4]);
    }

    #[test]
    fn extracts_from_a_device_property_map() {
        let mut props = HashMap::new();
        props.insert(
            "Address".to_owned(),
            PropValue::Str("AA:BB:CC:DD:EE:01".into()),
        );
        props.insert(
            "ServiceData".to_owned(),
            PropValue::Dict(vec![
                ("180f".to_owned(), PropValue::Bytes(vec![0x64])), // battery service, ignored
                (ASHA_SERVICE_DATA_KEY.to_owned(), bluez_value()),
            ]),
        );
        let a = advert_of_service_data(&props).expect("asha advert found");
        assert!(a.right && a.binaural);
        // Case-insensitive key match (BlueZ lowercases; be robust).
        let mut props2 = HashMap::new();
        props2.insert(
            "ServiceData".to_owned(),
            PropValue::Dict(vec![("FDF0".to_owned(), bluez_value())]),
        );
        assert!(advert_of_service_data(&props2).is_some());
        // No ServiceData, or none for fdf0.
        assert!(advert_of_service_data(&HashMap::new()).is_none());
        let mut props3 = HashMap::new();
        props3.insert(
            "ServiceData".to_owned(),
            PropValue::Dict(vec![("180f".to_owned(), PropValue::Bytes(vec![0x64]))]),
        );
        assert!(advert_of_service_data(&props3).is_none());
    }

    #[test]
    fn the_prefix_is_the_first_four_bytes_of_the_gatt_hisync_id() {
        // GATT ReadOnlyProperties: hi_sync_id = 0x000000002A2B2C2D
        // (little-endian bytes 2D 2C 2B 2A 00 00 00 00). The advert
        // carries the first four of those bytes: [2D, 2C, 2B, 2A].
        let gatt = 0x2A2B2C2Du64;
        let a = parse_payload(&ota_advert()).expect("valid");
        assert_eq!(
            a.hi_sync_prefix,
            gatt.to_le_bytes()[..4],
            "the advert prefix is the LE prefix of the GATT id"
        );
    }
}
