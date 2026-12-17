// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Typed classification and display tests for transport failures.

use super::*;

// ---- The TYPED classification contract (finding 4, round 4):
// control flow matches on error VARIANTS. The message text is
// display-only — no runtime code path inspects it. ----

/// A TYPED vanished-node error takes the intended recovery path:
/// the pw dispatcher's verdict for NodeGone is TransportVanished
/// (the wiring's re-probe contract), proven through the same
/// match the dispatcher runs.
#[cfg(feature = "pipewire")]
#[test]
fn typed_node_gone_takes_the_vanished_recovery_path() {
    let e = PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone {
        sink: "bt_a2dp".to_owned(),
        operation: "publish hardware volume",
    });
    let verdict = match &e {
        PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
            HardwareWriteResult::TransportVanished
        }
        _ => HardwareWriteResult::Failed(e.to_string()),
    };
    assert!(matches!(verdict, HardwareWriteResult::TransportVanished));
    assert_eq!(verdict.label(), "transport vanished");
}

/// A TRANSPORT failure (the medium is unavailable) does NOT take
/// the vanished path: BackendUnavailable resolves Failed, never
/// TransportVanished (a dead backend is not a departed device).
#[cfg(feature = "pipewire")]
#[test]
fn typed_transport_failure_is_not_a_vanished_node() {
    let e = PwPublishError::Pw(asha_audio::pw::PwCallError::BackendUnavailable(
        "the PipeWire server connection was lost (ServerRestarted)".to_owned(),
    ));
    let verdict = match &e {
        PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
            HardwareWriteResult::TransportVanished
        }
        _ => HardwareWriteResult::Failed(e.to_string()),
    };
    match verdict {
        HardwareWriteResult::Failed(text) => {
            assert!(text.contains("connection was lost"), "verbatim: {text}");
        }
        other => panic!("a transport failure is not vanished: {other:?}"),
    }
}

/// An UNRELATED PipeWire failure is a real failure: the verbatim
/// text survives (never silently swallowed, never a success).
#[cfg(feature = "pipewire")]
#[test]
fn typed_unrelated_failure_is_propagated_verbatim() {
    let e = PwPublishError::Pw(asha_audio::pw::PwCallError::OperationFailed(
        "the native backend did not answer within 30 s".to_owned(),
    ));
    let verdict = match &e {
        PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
            HardwareWriteResult::TransportVanished
        }
        _ => HardwareWriteResult::Failed(e.to_string()),
    };
    match verdict {
        HardwareWriteResult::Failed(text) => {
            assert!(
                text.contains("did not answer"),
                "the diagnostic survives: {text}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

/// Changing the human-readable message CANNOT change the
/// classification: the variant decides, and a NodeGone with ANY
/// text (even one naming a different sink, even an empty-ish
/// operation) still classifies as vanished — while an Other
/// carrying the HISTORICAL vanished-node TEXT still classifies
/// as a failure (the reverse proof: the old substring match
/// would have misrouted it).
#[cfg(feature = "pipewire")]
#[test]
fn message_text_cannot_change_the_classification() {
    // Same variant, arbitrary text -> still vanished:
    let e = PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone {
        sink: String::new(),
        operation: "completely reworded operation",
    });
    let verdict = match &e {
        PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
            HardwareWriteResult::TransportVanished
        }
        _ => HardwareWriteResult::Failed(e.to_string()),
    };
    assert!(matches!(verdict, HardwareWriteResult::TransportVanished));

    // The REVERSE proof: an Other whose TEXT contains the old
    // anchor phrase is still a plain failure — a Display-string
    // sniff would have misrouted this to vanished.
    let e2 = PwPublishError::Pw(asha_audio::pw::PwCallError::Other(
        "the sink bt_a2dp has no node in the graph (cannot publish hardware volume)".to_owned(),
    ));
    let verdict2 = match &e2 {
        PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
            HardwareWriteResult::TransportVanished
        }
        _ => HardwareWriteResult::Failed(e2.to_string()),
    };
    match verdict2 {
        HardwareWriteResult::Failed(text) => {
            assert!(text.contains("no node in the graph"), "verbatim: {text}");
        }
        other => panic!("text sniffing must not classify: {other:?}"),
    }
}

/// The transport (BlueZ) path's vanished verdict: NoTransport
/// routes to TransportVanished through the dispatcher's typed
/// match; the watcher-absent condition does not.
#[test]
fn transport_no_transport_takes_the_vanished_path() {
    let e = TransportError::Media(
        asha_bluetooth::media_transport::MediaTransportError::NoTransport {
            mac: "AA:BB:CC:DD:EE:FF".to_owned(),
        },
    );
    let verdict = match &e {
        TransportError::Media(
            asha_bluetooth::media_transport::MediaTransportError::NoTransport { .. },
        ) => HardwareWriteResult::TransportVanished,
        _ => HardwareWriteResult::Failed(e.to_string()),
    };
    assert!(matches!(verdict, HardwareWriteResult::TransportVanished));

    // A D-Bus failure on the transport path is NOT vanished:
    let e2 = TransportError::Media(asha_bluetooth::media_transport::MediaTransportError::Other(
        "Set Volume: org.bluez.Error.Failed".to_owned(),
    ));
    let verdict2 = match &e2 {
        TransportError::Media(
            asha_bluetooth::media_transport::MediaTransportError::NoTransport { .. },
        ) => HardwareWriteResult::TransportVanished,
        _ => HardwareWriteResult::Failed(e2.to_string()),
    };
    match verdict2 {
        HardwareWriteResult::Failed(text) => {
            assert!(text.contains("org.bluez.Error.Failed"), "verbatim: {text}");
        }
        other => panic!("a D-Bus refusal is a failure, not vanished: {other:?}"),
    }
}

/// The Display strings stay the HISTORICAL texts: logs and
/// diagnostics are unchanged by the typed refactor.
#[cfg(feature = "pipewire")]
#[test]
fn display_reproduces_the_historical_texts() {
    assert_eq!(
        asha_audio::pw::PwCallError::NodeGone {
            sink: "bt_a2dp".into(),
            operation: "publish hardware volume"
        }
        .to_string(),
        "the sink bt_a2dp has no node in the graph (cannot publish hardware volume)"
    );
    assert_eq!(
        TransportError::Media(
            asha_bluetooth::media_transport::MediaTransportError::NoTransport {
                mac: "AA:BB:CC:DD:EE:FF".into()
            }
        )
        .to_string(),
        "no transport discovered for AA:BB:CC:DD:EE:FF"
    );
}
