"""Shared, cancellable retry execution for the three independent GATT-write
retry policies (RETRY.VOLUME_*, RETRY.START_*, RETRY.STOP_*).

One engine, three policies.  The policies themselves are frozen
OperationRetryPolicy snapshots (config/settings); this module only EXECUTES
one against a caller-supplied operation.  It is deliberately not a second
configuration registry: every knob arrives as a frozen field, and nothing here
reads configuration.

Counting contract (documented in defaults.py and honoured verbatim):
  * the initial attempt is NOT a retry;
  * enabled + max_retries = N  -> one initial attempt plus at most N additional;
  * enabled + unlimited        -> additional attempts are not numerically capped
    while the operation stays valid (not cancelled, not shutdown, device still
    present, desired state not superseded -- all expressed by the caller's
    cancellation check);
  * disabled                   -> the initial attempt only.

Outcome vocabulary (mapped by the caller from its own outcome enums):
  * 'confirmed'  the backend accepted this write;
  * 'failed'     a definitive failure per the backend's own contract (the
                 backend logged the underlying evidence); safe to retry;
  * 'uncertain'  the remote outcome is unknown (timeout / ambiguous result).
                 Retried ONLY when the operation's policy explicitly opted in
                 with ON_UNCERTAIN='retry'; the default 'never' stops.

Safety rules implemented here (never the caller's concern):
  * every additional attempt re-checks the cancellation predicate FIRST, so an
    obsolete operation (newer desired state, shutdown, device removal) never
    issues another write;
  * the inter-attempt wait is cancel_event.wait(DELAY_S) -- interruptible,
    never a busy loop, never an unbounded sleep; a cancel during the wait
    returns immediately;
  * the loop cannot outlive the operation: cancellation ends it with
    'cancelled' and no further write is scheduled.
"""
import threading

FINAL_CONFIRMED = 'confirmed'
FINAL_FAILED = 'failed'
FINAL_UNCERTAIN = 'uncertain'
FINAL_CANCELLED = 'cancelled'

_VALID_OUTCOMES = (FINAL_CONFIRMED, FINAL_FAILED, FINAL_UNCERTAIN)


class AttemptResult:
    """What one perform() call reported, mapped by the caller from its own
    outcome enums (backend booleans, GattOutcome values, subprocess results)."""
    __slots__ = ('outcome', 'message')

    def __init__(self, outcome, message=''):
        if outcome not in _VALID_OUTCOMES:
            raise ValueError(f'attempt outcome must be one of {_VALID_OUTCOMES}, not {outcome!r}')
        self.outcome = outcome
        self.message = str(message or '')


def execute_with_retries(perform, policy, *,
                         cancelled=None,
                         cancel_event=None,
                         label='operation',
                         logger=None):
    """Run ``perform(attempt)`` until confirmed, exhausted or cancelled.

    perform      -> callable(attempt: int) -> AttemptResult.  attempt starts at
                    1 (the initial attempt) and increments across retries.
    policy       -> OperationRetryPolicy (frozen snapshot).
    cancelled    -> optional callable() -> bool re-checked before every
                    additional attempt; True ends the loop with
                    FINAL_CANCELLED and no further write.
    cancel_event -> optional threading.Event making the DELAY_S wait
                    interruptible (cancel during the wait returns at once).
    label        -> diagnostic label for the decision log lines.
    logger       -> optional logger; decision lines are DEBUG diagnostics.

    Returns (final_outcome, attempts_used).  final_outcome is one of
    confirmed / failed / uncertain / cancelled.  attempts_used counts every
    perform() call, the initial attempt included.
    """
    if not callable(perform):
        raise ValueError('perform must be callable')
    additional_budget = policy.additional_attempts()
    if cancelled is None:
        cancelled = lambda: False  # noqa: E731  (no cancellation requested)
    if cancel_event is None:
        cancel_event = threading.Event()

    attempts = 0

    def _log(fmt, *args):
        if logger is not None:
            logger.debug('[RETRY] %s: %s', label, fmt % args)

    while True:
        attempts += 1
        result = perform(attempts)
        if result.outcome == FINAL_CONFIRMED:
            if attempts > 1:
                _log('confirmed on attempt %d', attempts)
            return FINAL_CONFIRMED, attempts

        if additional_budget == 0:
            _log('%s after %d attempt(s); retries disabled or limit 0',
                 result.outcome, attempts)
            return result.outcome, attempts

        if result.outcome == FINAL_UNCERTAIN and policy.on_uncertain != 'retry':
            # The remote outcome is unknown and this operation's policy did
            # not authorize repeating an uncertain write.  Never a blind
            # resend; the caller reports the attempt honestly.
            _log('uncertain after %d attempt(s); ON_UNCERTAIN=%r stops the sequence',
                 attempts, policy.on_uncertain)
            return FINAL_UNCERTAIN, attempts

        # attempts counts the initial attempt; the allowed ADDITIONAL budget is
        # additional_budget, i.e. at most additional_budget + 1 perform() calls
        # in total.  None (unlimited) never takes this branch.
        if additional_budget is not None and attempts > additional_budget:
            _log('%s after %d attempt(s); MAX_RETRIES=%d exhausted',
                 result.outcome, attempts, additional_budget)
            return result.outcome, attempts

        if cancelled():
            _log('cancelled before retry %d (%s after %d attempt(s))',
                 attempts + 1, result.outcome, attempts)
            return FINAL_CANCELLED, attempts

        if policy.delay_s > 0 and cancel_event.wait(policy.delay_s):
            _log('cancelled during retry delay after %d attempt(s)', attempts)
            return FINAL_CANCELLED, attempts
        _log('retrying after %s outcome (next attempt %d, delay %.3fs)',
             result.outcome, attempts + 1, policy.delay_s)
