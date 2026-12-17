// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The TYPED reason a `Device1.Connect` failed, and what each reason
//! means for the retry that follows.
//!
//! Until now every caller saw the same flattened `Failed(<rendered
//! text>)`: the initial connect retried after one fixed delay whatever
//! happened, and the reconnect worker's `try_connect` was a bool. Two
//! very different situations were treated like a refusal:
//!
//! * **`NotReady`** — the ADAPTER is off / not ready. No attempt can
//!   succeed until it is powered; retrying only burns the attempt budget
//!   (and, with the worker, pushes a device that is merely waiting for
//!   Bluetooth toward "dormant"). The right response is to wait for the
//!   adapter, not to count a failure.
//! * **`InProgress`** — an earlier `Connect` is still resolving. Another
//!   one only stacks on it; a short wait is right.
//!
//! The classification uses the D-Bus error NAME (a stable API
//! identifier) and, for BlueZ's generic `Failed`, the stable management
//! reason strings it carries — taken from the typed error, never from a
//! re-parsed rendering.

use crate::gatt::CallFailure;

/// Why a connect attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectFailureKind {
    /// The device object is gone (BlueZ dropped it).
    Vanished,
    /// An earlier attempt is still in flight (`org.bluez.Error.InProgress`).
    InProgress,
    /// The adapter is not ready / powered (`org.bluez.Error.NotReady`).
    NotReady,
    /// The local host cancelled or aborted the attempt
    /// (`le-connection-abort-by-local`, `br-connection-canceled`, …):
    /// something on this side (a scan, another operation) interrupted
    /// it, so a quick retry is appropriate.
    AbortedLocally,
    /// The Connect reply deadline passed.
    Timeout,
    /// Refused or failed for any other reason (page timeout, auth, …).
    Refused,
}

/// A classified connect failure: the kind plus the original text for
/// logs (the text is for people; control flow uses the kind).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectFailure {
    pub kind: ConnectFailureKind,
    pub detail: String,
}

impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.detail)
    }
}

/// Classify from a D-Bus error NAME and its DESCRIPTION (kept separate).
pub fn classify_error(name: &str, description: &str) -> ConnectFailureKind {
    let desc = description.to_ascii_lowercase();
    if name.ends_with(".InProgress") || desc.contains("in progress") {
        return ConnectFailureKind::InProgress;
    }
    if name.ends_with(".NotReady") || desc.contains("not ready") {
        return ConnectFailureKind::NotReady;
    }
    if desc.contains("abort-by-local")
        || desc.contains("aborted-by-local")
        || desc.contains("connection-canceled")
        || name.ends_with(".Canceled")
    {
        return ConnectFailureKind::AbortedLocally;
    }
    ConnectFailureKind::Refused
}

/// Classify a failed D-Bus call from its typed form.
pub fn classify_call_failure(failure: &CallFailure) -> ConnectFailureKind {
    use zbus::DBusError;
    match failure {
        CallFailure::Timeout => ConnectFailureKind::Timeout,
        CallFailure::Zbus(zbus::Error::MethodError(name, description, _)) => {
            classify_error(name.as_str(), description.as_deref().unwrap_or(""))
        }
        CallFailure::Zbus(zbus::Error::FDO(e)) => {
            classify_error(e.name().as_str(), e.description().unwrap_or(""))
        }
        CallFailure::Zbus(_) => ConnectFailureKind::Refused,
    }
}

/// What to do before the next attempt after a failure of `kind`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RetryWait {
    /// Wait this many seconds, then retry.
    Delay(f64),
    /// Wait for the ADAPTER to be powered (event-driven), then retry
    /// without spending an attempt.
    AdapterPower,
}

/// The bounds of the initial-connect retry loop, each configurable
/// (`APP.CONNECT_*`, r17). Every field carries the r16 constant as
/// its default; sentinels express the two unbounded options:
/// * `adapter_wait_budget_s <= 0` — an adapter that is not ready is
///   waited for WITHOUT any time budget (the failure never starts
///   counting on its own; only shutdown ends the wait).
/// * `in_progress_free_retries == 0` — UNBOUNDED free retries. The
///   planner cannot express "disable" (1 would still be free); a
///   user who wants InProgress to count at once sets the budget of
///   free retries via `max_retries` semantics instead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryPolicy {
    /// Total free-wait budget for a not-ready adapter
    /// (`APP.CONNECT_ADAPTER_WAIT_BUDGET_S`, default 120.0;
    /// `<= 0` unbounded).
    pub adapter_wait_budget_s: f64,
    /// Free retries for an in-flight Connect
    /// (`APP.CONNECT_IN_PROGRESS_FREE_RETRIES`, default 3;
    /// `0` unbounded).
    pub in_progress_free_retries: u32,
    /// The refusal back-off growth factor
    /// (`APP.CONNECT_REFUSED_BACKOFF_MULTIPLIER`, default 1.5;
    /// `0` disables growth: every refusal waits the base delay).
    pub refused_backoff_multiplier: f64,
    /// The refusal back-off cap as a multiple of the base delay
    /// (`APP.CONNECT_REFUSED_BACKOFF_CAP_X`, default 4.0;
    /// `0` unbounded — no cap).
    pub refused_backoff_cap_x: f64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            adapter_wait_budget_s: ADAPTER_WAIT_BUDGET_S,
            in_progress_free_retries: IN_PROGRESS_FREE_RETRIES,
            refused_backoff_multiplier: 1.5,
            refused_backoff_cap_x: 4.0,
        }
    }
}

impl RetryPolicy {
    /// Normalize the sentinel values into the loop's comparisons:
    /// budget `<= 0` becomes +inf (never exceeded), retries `0`
    /// becomes u32::MAX (never spent), cap `0` becomes +inf.
    fn normalized(self) -> Self {
        Self {
            adapter_wait_budget_s: if self.adapter_wait_budget_s <= 0.0 {
                f64::INFINITY
            } else {
                self.adapter_wait_budget_s
            },
            in_progress_free_retries: if self.in_progress_free_retries == 0 {
                u32::MAX
            } else {
                self.in_progress_free_retries
            },
            refused_backoff_multiplier: self.refused_backoff_multiplier.max(0.0),
            refused_backoff_cap_x: if self.refused_backoff_cap_x <= 0.0 {
                f64::INFINITY
            } else {
                self.refused_backoff_cap_x
            },
        }
    }

    /// The r16 planner shape: the documented constants.
    pub fn r16_defaults() -> Self {
        Self::default()
    }
}

/// The wait that follows a failure. `base_s` is the configured retry
/// delay; `consecutive` counts failures of this attempt series so far
/// (1 = the first failure). `policy` carries the r17-configurable
/// back-off shape; the r16 call shape
/// (`retry_wait(kind, base, consecutive)`) keeps the default policy.
pub fn retry_wait(kind: ConnectFailureKind, base_s: f64, consecutive: u32) -> RetryWait {
    retry_wait_with(kind, base_s, consecutive, &RetryPolicy::default())
}

/// `retry_wait` with an explicit [`RetryPolicy`].
pub fn retry_wait_with(
    kind: ConnectFailureKind,
    base_s: f64,
    consecutive: u32,
    policy: &RetryPolicy,
) -> RetryWait {
    let base = base_s.max(0.0);
    match kind {
        ConnectFailureKind::NotReady => RetryWait::AdapterPower,
        // An earlier attempt is still settling: a short fixed wait.
        ConnectFailureKind::InProgress => RetryWait::Delay(1.0_f64.min(base.max(0.5))),
        // We interrupted ourselves: retry quickly.
        ConnectFailureKind::AbortedLocally => RetryWait::Delay((base * 0.5).clamp(0.3, 1.0)),
        // The call already waited its whole deadline: the configured delay.
        ConnectFailureKind::Timeout | ConnectFailureKind::Vanished => RetryWait::Delay(base),
        // A refusal: back off a little more each time (the configured
        // multiplier, capped at the configured multiple of the base)
        // so a device that keeps refusing is not hammered.
        ConnectFailureKind::Refused => {
            let m = policy.refused_backoff_multiplier;
            if m <= 1.0 {
                // Flat refusals (0 or 1): the configured delay, always.
                return RetryWait::Delay(base);
            }
            let steps = consecutive.saturating_sub(1).min(8) as i32;
            let grown = base * m.powi(steps);
            // The unbounded-cap sentinel (`<= 0`) normalizes here too:
            // retry_wait_with is called with raw policies, not just
            // normalized planner copies.
            let cap = if policy.refused_backoff_cap_x <= 0.0 {
                f64::INFINITY
            } else {
                base * policy.refused_backoff_cap_x
            };
            RetryWait::Delay(grown.min(cap))
        }
    }
}

/// Total time the initial connect waits for an adapter that stays off
/// before its failures start counting like any other.
pub const ADAPTER_WAIT_BUDGET_S: f64 = 120.0;
/// Consecutive "an earlier Connect is still in flight" answers that are
/// retried without spending a retry.
pub const IN_PROGRESS_FREE_RETRIES: u32 = 3;

/// What the initial-connect loop does after a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NextStep {
    /// Wait for the adapter to be powered (event-driven), then retry
    /// immediately; report the wait with
    /// [`ConnectRetryPlanner::adapter_waited`].
    WaitForAdapter,
    /// Retry after this many seconds.
    RetryAfter(f64),
    /// The retries are spent (or a terminal condition): stop.
    GiveUp,
}

/// The retry policy of one initial-connect dispatch, as pure state so it
/// is testable without a bus: `max_retries` additional attempts after the
/// first (`APP.CONNECT_MAX_RETRIES`), each wait chosen by the failure KIND,
/// the two "not the device's fault" kinds retried for free within bounds.
#[derive(Debug, Clone)]
pub struct ConnectRetryPlanner {
    max_retries: u32,
    base_delay_s: f64,
    attempt: u32,
    consecutive: u32,
    adapter_waited_s: f64,
    in_progress_free: u32,
    /// The r17-configurable bounds (r16 constants by default).
    policy: RetryPolicy,
}

impl ConnectRetryPlanner {
    pub fn new(max_retries: u32, base_delay_s: f64) -> Self {
        Self::with_policy(max_retries, base_delay_s, RetryPolicy::default())
    }

    /// The r17 shape: the bounds come from the settings
    /// (`APP.CONNECT_ADAPTER_WAIT_BUDGET_S` etc.).
    pub fn with_policy(max_retries: u32, base_delay_s: f64, policy: RetryPolicy) -> Self {
        Self {
            max_retries,
            base_delay_s,
            attempt: 0,
            consecutive: 0,
            adapter_waited_s: 0.0,
            in_progress_free: 0,
            policy: policy.normalized(),
        }
    }

    /// Record time spent waiting for the adapter.
    pub fn adapter_waited(&mut self, seconds: f64) {
        self.adapter_waited_s += seconds.max(0.0);
    }

    /// The attempts spent so far (counted failures).
    pub fn attempts_spent(&self) -> u32 {
        self.attempt
    }

    /// Decide the next step after a failure. `kind` is `None` when there
    /// was no manager to connect with.
    pub fn on_failure(&mut self, kind: Option<ConnectFailureKind>) -> NextStep {
        match kind {
            Some(ConnectFailureKind::NotReady)
                if self.adapter_waited_s < self.policy.adapter_wait_budget_s =>
            {
                return NextStep::WaitForAdapter;
            }
            Some(ConnectFailureKind::InProgress)
                if self.in_progress_free < self.policy.in_progress_free_retries =>
            {
                self.in_progress_free += 1;
                return NextStep::RetryAfter(
                    match retry_wait_with(
                        ConnectFailureKind::InProgress,
                        self.base_delay_s,
                        1,
                        &self.policy,
                    ) {
                        RetryWait::Delay(d) => d,
                        RetryWait::AdapterPower => self.base_delay_s,
                    },
                );
            }
            _ => {}
        }
        // A counted failure.
        self.consecutive += 1;
        self.attempt += 1;
        if self.attempt > self.max_retries {
            return NextStep::GiveUp;
        }
        let wait = match kind {
            Some(kind) => {
                match retry_wait_with(kind, self.base_delay_s, self.consecutive, &self.policy) {
                    RetryWait::Delay(d) => d,
                    RetryWait::AdapterPower => self.base_delay_s,
                }
            }
            None => self.base_delay_s,
        };
        NextStep::RetryAfter(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluez_error_names_classify_by_name() {
        assert_eq!(
            classify_error(
                "org.bluez.Error.InProgress",
                "Operation already in progress"
            ),
            ConnectFailureKind::InProgress
        );
        assert_eq!(
            classify_error("org.bluez.Error.NotReady", "Resource Not Ready"),
            ConnectFailureKind::NotReady
        );
        assert_eq!(
            classify_error("org.bluez.Error.Failed", "le-connection-abort-by-local"),
            ConnectFailureKind::AbortedLocally
        );
        assert_eq!(
            classify_error("org.bluez.Error.Failed", "br-connection-canceled"),
            ConnectFailureKind::AbortedLocally
        );
        assert_eq!(
            classify_error("org.bluez.Error.Failed", "br-connection-page-timeout"),
            ConnectFailureKind::Refused
        );
    }

    #[test]
    fn generic_dbus_failed_is_classified_by_its_description() {
        // A bus that wraps the BlueZ reason in a generic Failed.
        assert_eq!(
            classify_error(
                "org.freedesktop.DBus.Error.Failed",
                "Operation already in progress"
            ),
            ConnectFailureKind::InProgress
        );
        assert_eq!(
            classify_error("org.freedesktop.DBus.Error.Failed", "Resource Not Ready"),
            ConnectFailureKind::NotReady
        );
    }

    #[test]
    fn typed_call_failures_classify() {
        assert_eq!(
            classify_call_failure(&CallFailure::Timeout),
            ConnectFailureKind::Timeout
        );
        let e = zbus::fdo::Error::Failed("Operation already in progress".into());
        assert_eq!(
            classify_call_failure(&CallFailure::Zbus(zbus::Error::FDO(Box::new(e)))),
            ConnectFailureKind::InProgress
        );
        let e = zbus::fdo::Error::Failed("Resource Not Ready".into());
        assert_eq!(
            classify_call_failure(&CallFailure::Zbus(zbus::Error::FDO(Box::new(e)))),
            ConnectFailureKind::NotReady
        );
        assert_eq!(
            classify_call_failure(&CallFailure::Zbus(zbus::Error::InvalidReply)),
            ConnectFailureKind::Refused
        );
    }

    #[test]
    fn not_ready_waits_for_the_adapter_and_never_a_timer() {
        for n in 1..5 {
            assert_eq!(
                retry_wait(ConnectFailureKind::NotReady, 2.0, n),
                RetryWait::AdapterPower
            );
        }
    }

    #[test]
    fn the_wait_depends_on_the_error_kind() {
        assert_eq!(
            retry_wait(ConnectFailureKind::InProgress, 2.0, 1),
            RetryWait::Delay(1.0)
        );
        assert_eq!(
            retry_wait(ConnectFailureKind::AbortedLocally, 2.0, 1),
            RetryWait::Delay(1.0)
        );
        assert_eq!(
            retry_wait(ConnectFailureKind::AbortedLocally, 0.4, 1),
            RetryWait::Delay(0.3)
        );
        assert_eq!(
            retry_wait(ConnectFailureKind::Timeout, 2.0, 3),
            RetryWait::Delay(2.0)
        );
    }

    #[test]
    fn repeated_refusals_back_off_and_are_capped() {
        let w = |n| match retry_wait(ConnectFailureKind::Refused, 2.0, n) {
            RetryWait::Delay(d) => d,
            other => panic!("{other:?}"),
        };
        assert_eq!(w(1), 2.0);
        assert_eq!(w(2), 3.0);
        assert_eq!(w(3), 4.5);
        assert!(w(4) > w(3));
        assert_eq!(w(10), 8.0, "capped at 4x the configured delay");
        assert_eq!(w(u32::MAX), 8.0, "never overflows");
    }

    #[test]
    fn a_zero_delay_stays_zero_for_refusals() {
        assert_eq!(
            retry_wait(ConnectFailureKind::Refused, 0.0, 5),
            RetryWait::Delay(0.0)
        );
    }

    #[test]
    fn the_planner_spends_one_retry_per_refusal_and_then_gives_up() {
        let mut p = ConnectRetryPlanner::new(2, 2.0);
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::Refused)),
            NextStep::RetryAfter(2.0)
        );
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::Refused)),
            NextStep::RetryAfter(3.0)
        );
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::Refused)),
            NextStep::GiveUp
        );
        assert_eq!(p.attempts_spent(), 3);
    }

    #[test]
    fn an_adapter_that_is_off_spends_nothing_until_the_budget_is_gone() {
        let mut p = ConnectRetryPlanner::new(0, 2.0);
        // 4 x 30 s slices = the whole 120 s budget.
        for _ in 0..4 {
            assert_eq!(
                p.on_failure(Some(ConnectFailureKind::NotReady)),
                NextStep::WaitForAdapter
            );
            p.adapter_waited(30.0);
        }
        assert_eq!(p.attempts_spent(), 0, "no retry was spent while waiting");
        // Budget gone: the failure now counts, and with max_retries = 0
        // that ends the dispatch.
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::NotReady)),
            NextStep::GiveUp
        );
        assert_eq!(p.attempts_spent(), 1);
    }

    #[test]
    fn in_flight_answers_are_free_only_a_bounded_number_of_times() {
        let mut p = ConnectRetryPlanner::new(0, 2.0);
        for _ in 0..IN_PROGRESS_FREE_RETRIES {
            assert_eq!(
                p.on_failure(Some(ConnectFailureKind::InProgress)),
                NextStep::RetryAfter(1.0)
            );
        }
        assert_eq!(p.attempts_spent(), 0);
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::InProgress)),
            NextStep::GiveUp
        );
    }

    #[test]
    fn a_locally_aborted_attempt_is_retried_sooner_than_a_refusal() {
        let mut quick = ConnectRetryPlanner::new(2, 2.0);
        let mut slow = ConnectRetryPlanner::new(2, 2.0);
        let q = quick.on_failure(Some(ConnectFailureKind::AbortedLocally));
        let r = slow.on_failure(Some(ConnectFailureKind::Refused));
        match (q, r) {
            (NextStep::RetryAfter(q), NextStep::RetryAfter(r)) => assert!(q < r, "{q} < {r}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn no_manager_retries_at_the_configured_delay() {
        let mut p = ConnectRetryPlanner::new(1, 2.5);
        assert_eq!(p.on_failure(None), NextStep::RetryAfter(2.5));
        assert_eq!(p.on_failure(None), NextStep::GiveUp);
    }

    #[test]
    fn mixed_kinds_only_count_the_counted_ones() {
        let mut p = ConnectRetryPlanner::new(1, 2.0);
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::NotReady)),
            NextStep::WaitForAdapter
        );
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::InProgress)),
            NextStep::RetryAfter(1.0)
        );
        assert_eq!(p.attempts_spent(), 0);
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::Timeout)),
            NextStep::RetryAfter(2.0)
        );
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::Timeout)),
            NextStep::GiveUp
        );
    }

    // ---- r17: the configurable bounds and their unbounded sentinels. ----

    #[test]
    fn default_policy_equals_the_r16_constants() {
        let p = RetryPolicy::default();
        assert_eq!(p.adapter_wait_budget_s, 120.0);
        assert_eq!(p.in_progress_free_retries, 3);
        assert_eq!(p.refused_backoff_multiplier, 1.5);
        assert_eq!(p.refused_backoff_cap_x, 4.0);
    }

    #[test]
    fn a_zero_adapter_budget_is_unbounded_waiting() {
        // 0 (and any negative) = the never-exceeded sentinel.
        let mut p = ConnectRetryPlanner::with_policy(
            0,
            2.0,
            RetryPolicy {
                adapter_wait_budget_s: 0.0,
                ..RetryPolicy::default()
            },
        );
        // Far beyond the r16 120 s budget: still free.
        for _ in 0..100 {
            assert_eq!(
                p.on_failure(Some(ConnectFailureKind::NotReady)),
                NextStep::WaitForAdapter
            );
            p.adapter_waited(30.0);
        }
        assert_eq!(p.attempts_spent(), 0);
    }

    #[test]
    fn zero_in_progress_free_retries_is_unbounded() {
        let mut p = ConnectRetryPlanner::with_policy(
            0,
            2.0,
            RetryPolicy {
                in_progress_free_retries: 0,
                ..RetryPolicy::default()
            },
        );
        for _ in 0..1000 {
            assert_eq!(
                p.on_failure(Some(ConnectFailureKind::InProgress)),
                NextStep::RetryAfter(1.0)
            );
        }
        assert_eq!(p.attempts_spent(), 0, "an unbounded free lane never spends");
    }

    #[test]
    fn a_smaller_free_retries_budget_spends_earlier() {
        let mut p = ConnectRetryPlanner::with_policy(
            0,
            2.0,
            RetryPolicy {
                in_progress_free_retries: 1,
                ..RetryPolicy::default()
            },
        );
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::InProgress)),
            NextStep::RetryAfter(1.0)
        );
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::InProgress)),
            NextStep::GiveUp
        );
    }

    #[test]
    fn a_smaller_adapter_budget_counts_sooner() {
        let mut p = ConnectRetryPlanner::with_policy(
            0,
            2.0,
            RetryPolicy {
                adapter_wait_budget_s: 30.0,
                ..RetryPolicy::default()
            },
        );
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::NotReady)),
            NextStep::WaitForAdapter
        );
        p.adapter_waited(30.0);
        assert_eq!(
            p.on_failure(Some(ConnectFailureKind::NotReady)),
            NextStep::GiveUp
        );
    }

    #[test]
    fn the_refused_backoff_shape_follows_the_policy() {
        let pol = |m: f64, cap: f64| RetryPolicy {
            refused_backoff_multiplier: m,
            refused_backoff_cap_x: cap,
            ..RetryPolicy::default()
        };
        // Flat (multiplier 0): every refusal waits the base delay.
        for n in 1..10u32 {
            assert_eq!(
                retry_wait_with(ConnectFailureKind::Refused, 2.0, n, &pol(0.0, 4.0)),
                RetryWait::Delay(2.0)
            );
        }
        // Slower growth: ×1.25 — the third consecutive refusal waits
        // base * 1.25^2 = 3.125.
        assert_eq!(
            retry_wait_with(ConnectFailureKind::Refused, 2.0, 3, &pol(1.25, 99.0)),
            RetryWait::Delay(3.125)
        );
        // No cap (0): the growth is never clipped.
        let w = |n: u32| match retry_wait_with(ConnectFailureKind::Refused, 2.0, n, &pol(2.0, 0.0))
        {
            RetryWait::Delay(d) => d,
            other => panic!("{other:?}"),
        };
        assert_eq!(w(5), 32.0);
        // steps clamp at 8: 2 * 2^8 = 512 is the highest the
        // r16-shaped growth ever reaches (an overflow guard that
        // predates r17 and stays for every policy).
        assert_eq!(w(9), 512.0);
        assert_eq!(w(1000), 512.0);
    }

    #[test]
    fn the_default_policy_reproduces_the_r16_waits() {
        // ×1.5 capped at ×4 — the r16 refusal curve, bit for bit.
        let p = RetryPolicy::default();
        let w = |n: u32| match retry_wait_with(ConnectFailureKind::Refused, 2.0, n, &p) {
            RetryWait::Delay(d) => d,
            other => panic!("{other:?}"),
        };
        assert_eq!(w(1), 2.0);
        assert_eq!(w(2), 3.0);
        assert_eq!(w(3), 4.5);
        assert_eq!(w(10), 8.0);
    }
}
