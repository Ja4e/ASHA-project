// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! SPA `Props` pod building and verified parsing for the native
//! backend's volume operations.
//!
//! The write side serializes one `SPA_TYPE_OBJECT_Props` pod carrying
//! `volume` (the scalar, first channel) and `channelVolumes` (the
//! per-channel linear volumes) — the same shape WirePlumber writes.
//! The read side is the verified readback: a submitted parameter is
//! never success, only a parsed answer from the node's param events
//! is.
//!
//! Percent semantics follow the pactl level the `Combiner` speaks
//! (100% = unity linear volume, 0% = silence; values above 100 are
//! amplification), so a session behaves identically on either backend.

use pipewire::spa::param::ParamType;
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{
    Object, Pod, PodObject, PodPropFlags, Property, PropertyFlags, Value, ValueArray,
};
use pipewire::spa::sys as spa_sys;
use pipewire::spa::utils::{Id, SpaTypes};

/// The `volume` prop key of a `Props` object (spa/param/props.h).
pub const PROP_VOLUME: u32 = spa_sys::SPA_PROP_volume;
/// The `channelVolumes` prop key of a `Props` object.
pub const PROP_CHANNEL_VOLUMES: u32 = spa_sys::SPA_PROP_channelVolumes;
/// The Props `mute` flag (Bool) — the pulse-pulse/pipewire mute
/// surface used by the default-sink mirroring path.
pub const PROP_MUTE: u32 = spa_sys::SPA_PROP_mute;
/// The `softVolumes` prop key: the volume applied in SOFTWARE (the
/// DSP/channelmix gain). The hardware-volume bridge pins it to unity
/// so the effective attenuation lives in the hearing aid's DSP, never
/// in the PC's sample path.
pub const PROP_SOFT_VOLUMES: u32 = spa_sys::SPA_PROP_softVolumes;
/// The `softMute` prop key: muting applied in software. Kept separate
/// from `mute` (the user-facing flag) — the bridge never touches it.
pub const PROP_SOFT_MUTE: u32 = spa_sys::SPA_PROP_softMute;
/// The `volumeStep` prop key: the hardware volume's quantum, exposed
/// READ-ONLY by the bluez5 device on a route whose `channelVolumes`
/// carry the HARDWARE flag (`1 / (hw_volume_max + 1)` — PipeWire 1.4.2
/// `bluez5-device.c` `build_route`). Its PRESENCE is the authoritative
/// signal that the transport's hardware-volume surface is active
/// under PipeWire — the P0 source-verified detection basis for the
/// PipeWire-mediated path.
pub const PROP_VOLUME_STEP: u32 = spa_sys::SPA_PROP_volumeStep;

/// One parsed `Props` pod: the volumes plus the prop flags observed
/// on `channelVolumes` (the `HARDWARE` bit is the hardware-mixer
/// marker SPA uses).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedVolumes {
    /// The per-channel linear volumes; empty when the pod carries
    /// only the scalar.
    pub channel: Vec<f32>,
    /// The scalar `volume` when present.
    pub scalar: Option<f32>,
    /// True when the `channelVolumes` property carried the SPA
    /// `HARDWARE` flag (a route's hardware mixer volume).
    pub hardware: bool,
    /// The `mute` flag when the pod carries it (False when absent —
    /// an absent flag means not muted).
    pub muted: bool,
    /// The `softVolumes` array when the pod carries it (the DSP-side
    /// gain). `None` = the property was absent (audioconvert then
    /// falls back to applying channelVolumes in software — the state
    /// the unity guard corrects).
    pub soft: Option<Vec<f32>>,
    /// The read-only `volumeStep` when the pod carries it (Float):
    /// the hardware volume's quantum on a HARDWARE-flagged route.
    /// `None` = absent (either a plain software volume surface, or a
    /// route that does not expose the step). Present TOGETHER with
    /// `hardware: true` it identifies a PipeWire-owned transport
    /// hardware-volume surface.
    pub volume_step: Option<f32>,
}

impl ParsedVolumes {
    /// The effective per-channel volumes (the array, else the scalar
    /// repeated once).
    pub fn effective(&self) -> Vec<f32> {
        if !self.channel.is_empty() {
            self.channel.clone()
        } else {
            self.scalar.map(|v| vec![v]).unwrap_or_default()
        }
    }
}

/// Serialize one `Props` pod carrying `channel_volumes`.
///
/// `volume` (the scalar) is written as the first channel, matching
/// the shape the reference session manager produces.
/// The Props pod carrying the volumes AND the mute flag (the
/// mirroring path's write shape: volumes preserved, mute set).
pub fn props_pod_with_mute(channel_volumes: &[f32], muted: bool) -> Vec<u8> {
    let scalar = channel_volumes.first().copied().unwrap_or(1.0);
    let obj = Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![
            Property {
                key: PROP_VOLUME,
                flags: PropertyFlags::empty(),
                value: Value::Float(scalar),
            },
            Property {
                key: PROP_CHANNEL_VOLUMES,
                flags: PropertyFlags::empty(),
                value: Value::ValueArray(ValueArray::Float(channel_volumes.to_vec())),
            },
            Property {
                key: PROP_MUTE,
                flags: PropertyFlags::empty(),
                value: Value::Bool(muted),
            },
        ],
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .expect("serialize Props")
        .0
        .into_inner()
}

pub fn props_pod(channel_volumes: &[f32]) -> Vec<u8> {
    let scalar = channel_volumes.first().copied().unwrap_or(1.0);
    let obj = Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![
            Property {
                key: PROP_VOLUME,
                flags: PropertyFlags::empty(),
                value: Value::Float(scalar),
            },
            Property {
                key: PROP_CHANNEL_VOLUMES,
                flags: PropertyFlags::empty(),
                value: Value::ValueArray(ValueArray::Float(channel_volumes.to_vec())),
            },
        ],
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .expect("serialize Props")
        .0
        .into_inner()
}

/// The hardware-volume bridge's PUBLICATION pod: `channelVolumes`
/// carries the CONFIRMED aid volume (linear) marked with the SPA
/// `HARDWARE` flag (the documented "this volume is implemented in
/// hardware" marker the pulse layer maps to its hw-volume semantics),
/// and `softVolumes` pins the DSP gain at UNITY — the software
/// attenuation guard. `mute` is carried through unchanged (the
/// user-facing flag lives on the same Props object; the aid has no
/// mute characteristic and the node-level mute stays a node concern).
pub fn hardware_props_pod(channel_volumes: &[f32], muted: bool) -> Vec<u8> {
    let channels = channel_volumes.len().max(1);
    let scalar = channel_volumes.first().copied().unwrap_or(1.0);
    let obj = Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![
            Property {
                key: PROP_VOLUME,
                flags: PropertyFlags::empty(),
                value: Value::Float(scalar),
            },
            Property {
                key: PROP_CHANNEL_VOLUMES,
                flags: PropertyFlags::HARDWARE,
                value: Value::ValueArray(ValueArray::Float(channel_volumes.to_vec())),
            },
            Property {
                key: PROP_SOFT_VOLUMES,
                flags: PropertyFlags::empty(),
                value: Value::ValueArray(ValueArray::Float(vec![1.0; channels])),
            },
            Property {
                key: PROP_MUTE,
                flags: PropertyFlags::empty(),
                value: Value::Bool(muted),
            },
        ],
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .expect("serialize Props")
        .0
        .into_inner()
}

/// Parse a `Props` pod into [`ParsedVolumes`].
///
/// `None` when the pod is not a `Props` object or carries no volume
/// property at all — the caller must treat that as "volume state
/// unknown", never as success.
pub fn parse_props(pod: &Pod) -> Option<ParsedVolumes> {
    let obj: &PodObject = pod.try_into().ok()?;
    if obj.type_() != SpaTypes::ObjectParamProps {
        return None;
    }
    let mut channel = None;
    let mut hardware = false;
    let mut muted = false;
    let mut soft = None;
    let mut volume_step = None;
    if let Some(prop) = obj.find_prop(Id(PROP_CHANNEL_VOLUMES)) {
        hardware = prop.flags().contains(PodPropFlags::HARDWARE);
        channel = read_float_array(prop.value());
    }
    let scalar = obj
        .find_prop(Id(PROP_VOLUME))
        .and_then(|prop| read_float(prop.value()));
    if let Some(prop) = obj.find_prop(Id(PROP_MUTE)) {
        muted = read_bool(prop.value()).unwrap_or(false);
    }
    if let Some(prop) = obj.find_prop(Id(PROP_SOFT_VOLUMES)) {
        soft = read_float_array(prop.value());
    }
    if let Some(prop) = obj.find_prop(Id(PROP_VOLUME_STEP)) {
        volume_step = read_float(prop.value());
    }
    if channel.is_none() && scalar.is_none() {
        return None;
    }
    Some(ParsedVolumes {
        channel: channel.unwrap_or_default(),
        scalar,
        hardware,
        muted,
        soft,
        volume_step,
    })
}

/// The `props` object nested inside a `Route` param (or any object
/// param), parsed as volumes — the hardware-mixer surface of a
/// device's active route. `None` when no nested `Props` with volumes
/// exists.
pub fn parse_route_props(pod: &Pod) -> Option<ParsedVolumes> {
    let obj: &PodObject = pod.try_into().ok()?;
    for prop in obj.props() {
        // A route's volume surface is the nested Props object; the
        // route's own other properties (index, profile, ...) are not
        // Props objects and parse to None.
        if let Some(parsed) = parse_props(prop.value()) {
            return Some(parsed);
        }
    }
    None
}

/// Read one scalar `Bool` pod (the `downcast_as` shape of the older
/// bindings is gone in 0.10; the typed getter is `get_bool`). A
/// non-Bool pod reads as None — the Props `mute` is always a Bool.
fn read_bool(pod: &Pod) -> Option<bool> {
    pod.get_bool().ok()
}

fn read_float(pod: &Pod) -> Option<f32> {
    let raw = pod.as_raw_ptr();
    unsafe {
        if (*raw).type_ != spa_sys::SPA_TYPE_Float {
            return None;
        }
        let body = raw.cast::<spa_sys::spa_pod_float>();
        Some((*body).value)
    }
}

/// Read one `Float` array pod (the `channelVolumes` shape).
fn read_float_array(pod: &Pod) -> Option<Vec<f32>> {
    let raw = pod.as_raw_ptr();
    unsafe {
        if (*raw).type_ != spa_sys::SPA_TYPE_Array {
            return None;
        }
        let arr = raw.cast::<spa_sys::spa_pod_array>();
        if (*arr).body.child.type_ != spa_sys::SPA_TYPE_Float {
            return None;
        }
        let child_size = (*arr).body.child.size as usize;
        if child_size != std::mem::size_of::<f32>() {
            return None;
        }
        // Layout: spa_pod header (8) + array body (8) + elements; the
        // pod's `size` covers body + elements.
        let body_size = std::mem::size_of::<spa_sys::spa_pod_array_body>();
        let data_len = ((*raw).size as usize).checked_sub(body_size)?;
        let n = data_len / child_size;
        if n == 0 || data_len % child_size != 0 {
            return None;
        }
        let data_off = std::mem::size_of::<spa_sys::spa_pod>() + body_size;
        let base = arr.cast::<u8>().add(data_off) as *const f32;
        let slice = std::slice::from_raw_parts(base, n);
        Some(slice.to_vec())
    }
}

// The percent<->linear mapping lives in routing.rs (always
// compiled — the application layer needs it without the pipewire
// feature). Re-exported here for the pod tests' convenience.
pub use crate::routing::{linear_to_percent, percent_to_linear};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn props_pod_round_trips_channel_volumes() {
        let bytes = props_pod(&[0.5, 0.5]);
        let pod = Pod::from_bytes(&bytes).expect("valid pod");
        let parsed = parse_props(pod).expect("parses");
        assert_eq!(parsed.channel, vec![0.5, 0.5]);
        assert_eq!(parsed.scalar, Some(0.5));
        assert!(!parsed.hardware);
        assert_eq!(parsed.effective(), vec![0.5, 0.5]);
    }

    #[test]
    fn props_pod_single_channel() {
        let bytes = props_pod(&[1.0]);
        let pod = Pod::from_bytes(&bytes).expect("valid pod");
        let parsed = parse_props(pod).expect("parses");
        assert_eq!(parsed.effective(), vec![1.0]);
    }

    #[test]
    fn parse_rejects_non_props_pods() {
        // An EnumFormat object: not a Props object, must not parse.
        let obj = Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::EnumFormat.as_raw(),
            properties: Vec::new(),
        };
        let bytes = PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
            .expect("serialize")
            .0
            .into_inner();
        let pod = Pod::from_bytes(&bytes).expect("valid pod");
        assert!(parse_props(pod).is_none());
    }

    #[test]
    fn route_props_finds_nested_props() {
        // A Route param object whose "props" property is a nested
        // Props object with channelVolumes.
        let nested = Object {
            type_: SpaTypes::ObjectParamProps.as_raw(),
            id: ParamType::Props.as_raw(),
            properties: vec![Property {
                key: PROP_CHANNEL_VOLUMES,
                flags: pipewire::spa::pod::PropertyFlags::HARDWARE,
                value: Value::ValueArray(ValueArray::Float(vec![0.7, 0.7])),
            }],
        };
        let route = Object {
            type_: SpaTypes::ObjectParamRoute.as_raw(),
            id: ParamType::Route.as_raw(),
            properties: vec![Property {
                key: 1,
                flags: PropertyFlags::empty(),
                value: Value::Object(nested),
            }],
        };
        let bytes =
            PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(route))
                .expect("serialize")
                .0
                .into_inner();
        let pod = Pod::from_bytes(&bytes).expect("valid pod");
        let parsed = parse_route_props(pod).expect("nested props found");
        assert!(parsed.hardware);
        assert_eq!(parsed.effective(), vec![0.7, 0.7]);
    }

    #[test]
    fn hardware_pod_carries_guard_and_flag() {
        // The bridge's publication shape, BYTE-VERIFIED: channelVolumes
        // (the mapped linear), softVolumes = UNITY (the software
        // attenuation guard) and the mute flag carried unchanged. The
        // HARDWARE flag lives on the channelVolumes PROPERTY's flags —
        // parse_props surfaces it as `hardware` (the pulse layer's
        // hw-volume marker on the WRITE shape).
        let bytes = hardware_props_pod(&[0.5, 0.5], false);
        let pod = Pod::from_bytes(&bytes).expect("valid pod");
        let parsed = parse_props(pod).expect("props parsed");
        assert!(
            parsed.hardware,
            "the channelVolumes must carry the HARDWARE flag"
        );
        assert_eq!(parsed.effective(), vec![0.5, 0.5]);
        assert_eq!(
            parsed.soft.as_deref(),
            Some(&[1.0f32, 1.0][..]),
            "softVolumes must be pinned at unity (the software gain guard)"
        );
        assert!(!parsed.muted);
    }

    #[test]
    fn hardware_pod_mute_preserves_guard() {
        let bytes = hardware_props_pod(&[0.25, 0.25], true);
        let pod = Pod::from_bytes(&bytes).expect("valid pod");
        let parsed = parse_props(pod).expect("props parsed");
        assert!(parsed.muted, "mute is carried through the publication");
        assert!(
            parsed
                .soft
                .as_deref()
                .unwrap()
                .iter()
                .all(|v| (*v - 1.0).abs() < 1e-6),
            "muting must not touch the unity software gain"
        );
    }

    #[test]
    fn percent_mapping_is_linear() {
        assert_eq!(percent_to_linear(0), 0.0);
        assert_eq!(percent_to_linear(100), 1.0);
        assert_eq!(percent_to_linear(150), 1.5);
        assert_eq!(linear_to_percent(1.0), 100);
        assert_eq!(linear_to_percent(0.5), 50);
        assert_eq!(linear_to_percent(0.0), 0);
    }
}
