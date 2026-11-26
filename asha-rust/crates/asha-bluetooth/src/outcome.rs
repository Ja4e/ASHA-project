// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Operation outcomes (`gatt_outcome.py`): observations, never inferred
//! device state, never a retry policy.

use std::sync::atomic::{AtomicU64, Ordering};

/// The per-attempt outcome vocabulary. `BACKEND_CONFIRMED` means the
/// D-Bus call returned success; `UNCONFIRMED` covers timeouts and
/// ambiguous results (the uncertain-write case); `READBACK_OBTAINED`
/// is a read-back confirmation; `NOT_ATTEMPTED` is the pre-write state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GattOutcome {
    NotAttempted,
    BackendConfirmed,
    Unconfirmed,
    ReadbackObtained,
}

impl GattOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAttempted => "NOT_ATTEMPTED",
            Self::BackendConfirmed => "BACKEND_CONFIRMED",
            Self::Unconfirmed => "UNCONFIRMED",
            Self::ReadbackObtained => "READBACK_OBTAINED",
        }
    }
}

/// Final outcomes of a retry sequence (`retry_policy.py`): what one
/// `perform` call reported, mapped by the caller.
pub const FINAL_CONFIRMED: &str = "confirmed";
pub const FINAL_FAILED: &str = "failed";
pub const FINAL_UNCERTAIN: &str = "uncertain";
pub const FINAL_CANCELLED: &str = "cancelled";

/// Monotonic request ids (`request_id(source)`).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn request_id(source: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("{source}-{n}")
}

/// The `[GATT-OUTCOME]` report line (`report()`): a tracing log plus
/// the returned record for the event bus.
#[derive(Debug, Clone)]
pub struct GattOperationResult {
    pub source: &'static str,
    pub operation: &'static str,
    pub request_id: String,
    pub mac: String,
    pub uuid: String,
    pub backend: String,
    pub elapsed_s: f64,
    pub repetition: u32,
    pub outcome: &'static str,
    pub message: String,
}

#[allow(clippy::too_many_arguments)]
pub fn report(
    source: &'static str,
    operation: &'static str,
    mac: &str,
    uuid: &str,
    elapsed_s: f64,
    repetition: u32,
    outcome: GattOutcome,
    message: &str,
) -> GattOperationResult {
    let result = GattOperationResult {
        source,
        operation,
        request_id: request_id(source),
        mac: mac.to_owned(),
        uuid: uuid.to_owned(),
        backend: "zbus".to_owned(),
        elapsed_s,
        repetition,
        outcome: outcome.as_str(),
        message: message.to_owned(),
    };
    tracing::debug!(
        "[GATT-OUTCOME] source={} operation={} request={} mac={} uuid={} \
         backend=zbus elapsed={:.6} repetition={} outcome={} detail={}",
        result.source,
        result.operation,
        result.request_id,
        result.mac,
        result.uuid,
        result.elapsed_s,
        result.repetition,
        result.outcome,
        result.message
    );
    result
}
