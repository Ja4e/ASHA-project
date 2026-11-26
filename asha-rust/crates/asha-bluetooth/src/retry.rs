// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The retry engine (`retry_policy.py`), ported verbatim: one engine,
//! three policies (RETRY.VOLUME_* / START_* / STOP_* in the registry),
//! executed against a caller-supplied operation.
//!
//! Counting contract (documented in the registry defaults, honored
//! here): the initial attempt is NOT a retry; `enabled + max_retries =
//! N` → one initial attempt plus at most N additional; `unlimited` →
//! not numerically capped while the operation stays valid; `disabled`
//! → the initial attempt only.
//!
//! Safety rules (never the caller's concern): every additional attempt
//! re-checks the cancellation predicate FIRST; the inter-attempt wait
//! is interruptible; cancellation ends the loop with `cancelled` and
//! no further write is scheduled. An `uncertain` outcome stops the
//! sequence unless the policy explicitly opted in with
//! `on_uncertain == retry` — a blind resend of an unknown-outcome
//! write never happens.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::outcome::{FINAL_CANCELLED, FINAL_CONFIRMED, FINAL_FAILED, FINAL_UNCERTAIN};

/// One frozen retry policy snapshot (`OperationRetryPolicy`): the
/// registry defaults arrive via [`crate::settings`].
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub enabled: bool,
    /// Additional attempts after the initial one.
    pub max_retries: Option<u32>,
    pub delay_s: f64,
    /// `never` (the registry default) or `retry`.
    pub on_uncertain: UncertainRetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncertainRetry {
    Never,
    Retry,
}

/// `OperationRetryPolicy.additional_attempts()`.
impl RetryPolicy {
    pub fn additional_attempts(&self) -> Option<u32> {
        if !self.enabled {
            return Some(0);
        }
        match self.max_retries {
            None => None, // unlimited
            Some(0) => Some(0),
            Some(n) => Some(n),
        }
    }
}

/// What one `perform` call reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptOutcome {
    Confirmed,
    Failed,
    Uncertain,
}

/// The result of the whole sequence: final outcome + attempts used
/// (every perform call, the initial attempt included).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryOutcome {
    pub final_outcome: &'static str,
    pub attempts_used: u32,
}

/// A cancellation token: checked before every additional attempt, set
/// from outside to interrupt waits (`cancel_event.set()`).
#[derive(Debug, Clone, Default)]
pub struct Cancel {
    flag: Arc<AtomicBool>,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_set(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    pub fn set(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }
}

/// `execute_with_retries` — the port. `perform(attempt)` is called
/// with the attempt number starting at 1, synchronously (the Python
/// original is synchronous; the GATT backend's blocking calls must not
/// run inside an async driver). The cancellation predicate is
/// re-checked before every additional attempt; the delay wait is
/// interruptible by `cancel`.
pub fn execute_with_retries<F>(
    mut perform: F,
    policy: &RetryPolicy,
    cancelled: &(dyn Fn() -> bool + Sync),
    cancel: &Cancel,
    label: &str,
) -> RetryOutcome
where
    F: FnMut(u32) -> (AttemptOutcome, String),
{
    let mut attempts: u32 = 0;
    let additional_budget = policy.additional_attempts();

    loop {
        attempts += 1;
        let (outcome, message) = perform(attempts);

        if outcome == AttemptOutcome::Confirmed {
            if attempts > 1 {
                tracing::debug!("[RETRY] {label}: confirmed on attempt {attempts}");
            }
            return RetryOutcome {
                final_outcome: FINAL_CONFIRMED,
                attempts_used: attempts,
            };
        }

        let final_str = match outcome {
            AttemptOutcome::Confirmed => unreachable!(),
            AttemptOutcome::Failed => FINAL_FAILED,
            AttemptOutcome::Uncertain => FINAL_UNCERTAIN,
        };

        if additional_budget == Some(0) {
            tracing::debug!(
                "[RETRY] {label}: {final_str} after {attempts} attempt(s); retries \
                 disabled or limit 0"
            );
            return RetryOutcome {
                final_outcome: final_str,
                attempts_used: attempts,
            };
        }

        if outcome == AttemptOutcome::Uncertain && policy.on_uncertain != UncertainRetry::Retry {
            // The remote outcome is unknown and this operation's policy
            // did not authorize repeating an uncertain write. Never a
            // blind resend; the caller reports the attempt honestly.
            tracing::debug!(
                "[RETRY] {label}: uncertain after {attempts} attempt(s); \
                 ON_UNCERTAIN={:?} stops the sequence",
                policy.on_uncertain
            );
            return RetryOutcome {
                final_outcome: FINAL_UNCERTAIN,
                attempts_used: attempts,
            };
        }

        // attempts counts the initial attempt; the allowed ADDITIONAL
        // budget is additional_budget, i.e. at most additional_budget+1
        // perform() calls in total. None (unlimited) never takes this
        // branch.
        if let Some(budget) = additional_budget {
            if attempts > budget {
                tracing::debug!(
                    "[RETRY] {label}: {final_str} after {attempts} attempt(s); \
                     MAX_RETRIES={budget} exhausted"
                );
                return RetryOutcome {
                    final_outcome: final_str,
                    attempts_used: attempts,
                };
            }
        }

        // Re-check the cancellation predicate BEFORE every additional
        // attempt, so an obsolete operation (newer desired state,
        // shutdown, device removal) never issues another write.
        if cancelled() || cancel.is_set() {
            tracing::debug!(
                "[RETRY] {label}: cancelled before retry {} ({} after {} attempt(s))",
                attempts + 1,
                final_str,
                attempts
            );
            return RetryOutcome {
                final_outcome: FINAL_CANCELLED,
                attempts_used: attempts,
            };
        }

        if policy.delay_s > 0.0 {
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_secs_f64(policy.delay_s);
            while std::time::Instant::now() < deadline {
                if cancelled() || cancel.is_set() {
                    tracing::debug!(
                        "[RETRY] {label}: cancelled during retry delay after {} attempt(s)",
                        attempts
                    );
                    return RetryOutcome {
                        final_outcome: FINAL_CANCELLED,
                        attempts_used: attempts,
                    };
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        tracing::debug!(
            "[RETRY] {label}: retrying after {final_str} outcome (next attempt {}, \
             delay {:.3}s): {message}",
            attempts + 1,
            policy.delay_s
        );
    }
}
