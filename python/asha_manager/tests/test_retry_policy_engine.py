#!/usr/bin/env python3
"""Regression tests for the shared retry engine (bluetooth/retry_policy.py).

Pinned contracts (RETRY.* counting semantics, defaults.py is the doc):
* the initial attempt is NOT a retry: MAX_RETRIES=N runs at most N+1 attempts;
* disabled retries run the initial attempt only, whatever the other fields say;
* UNLIMITED is explicit and distinct from 0: no numeric cap while the
  operation stays valid;
* an uncertain remote outcome is repeated only when the operation's policy
  explicitly opted in with ON_UNCERTAIN='retry';
* cancellation (before a retry or during the delay) ends the loop with
  'cancelled' and never schedules another write;
* every additional attempt waits DELAY_S, interruptibly (no busy loop).
"""
import os
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth.retry_policy import (
    FINAL_CANCELLED,
    FINAL_CONFIRMED,
    FINAL_FAILED,
    FINAL_UNCERTAIN,
    AttemptResult,
    execute_with_retries,
)
from asha_manager.config.settings import OperationRetryPolicy


def policy(**over):
    base = dict(enabled=True, max_retries=2, unlimited=False, delay_s=0.0,
                on_uncertain='never')
    base.update(over)
    return OperationRetryPolicy(**base)


class TestCountingSemantics(unittest.TestCase):
    def test_initial_attempt_is_not_a_retry(self):
        attempts = []

        def perform(n):
            attempts.append(n)
            return AttemptResult(FINAL_FAILED)

        outcome, used = execute_with_retries(perform, policy(max_retries=3))
        self.assertEqual(outcome, FINAL_FAILED)
        self.assertEqual(used, 4)  # 1 initial + 3 additional
        self.assertEqual(attempts, [1, 2, 3, 4])

    def test_max_retries_zero_runs_initial_attempt_only(self):
        outcome, used = execute_with_retries(
            lambda n: AttemptResult(FINAL_FAILED), policy(max_retries=0))
        self.assertEqual((outcome, used), (FINAL_FAILED, 1))

    def test_disabled_policy_ignores_max_retries_and_unlimited(self):
        outcome, used = execute_with_retries(
            lambda n: AttemptResult(FINAL_FAILED),
            policy(enabled=False, max_retries=5, unlimited=True))
        self.assertEqual((outcome, used), (FINAL_FAILED, 1))

    def test_unlimited_keeps_retrying_until_cancelled(self):
        attempts = []
        calls = threading.Event()

        def cancelled():
            return len(attempts) >= 5

        def perform(n):
            attempts.append(n)
            calls.set()
            return AttemptResult(FINAL_FAILED)

        outcome, used = execute_with_retries(perform, policy(unlimited=True),
                                             cancelled=cancelled)
        # The unlimited loop is only bounded by the cancellation check: after
        # the 5th attempt the predicate fires and the loop ends as cancelled,
        # never scheduling a 6th write.
        self.assertEqual(outcome, FINAL_CANCELLED)
        self.assertEqual(used, 5)
        self.assertEqual(attempts, [1, 2, 3, 4, 5])

    def test_unlimited_distinct_from_zero(self):
        p_zero = policy(max_retries=0, unlimited=False)
        p_unlim = policy(max_retries=0, unlimited=True)
        self.assertEqual(p_zero.additional_attempts(), 0)
        self.assertIsNone(p_unlim.additional_attempts())

    def test_confirmed_on_retry_n(self):
        attempts = []

        def perform(n):
            attempts.append(n)
            return AttemptResult(FINAL_FAILED if n < 3 else FINAL_CONFIRMED)

        outcome, used = execute_with_retries(perform, policy(max_retries=3))
        self.assertEqual((outcome, used), (FINAL_CONFIRMED, 3))
        self.assertEqual(attempts, [1, 2, 3])


class TestUncertainOutcomes(unittest.TestCase):
    def test_uncertain_never_repeats_by_default(self):
        attempts = []

        def perform(n):
            attempts.append(n)
            return AttemptResult(FINAL_UNCERTAIN, 'timeout')

        outcome, used = execute_with_retries(perform, policy(max_retries=3))
        self.assertEqual((outcome, used), (FINAL_UNCERTAIN, 1))
        self.assertEqual(attempts, [1])

    def test_uncertain_repeats_only_with_explicit_opt_in(self):
        attempts = []

        def perform(n):
            attempts.append(n)
            return AttemptResult(FINAL_UNCERTAIN)

        outcome, used = execute_with_retries(
            perform, policy(max_retries=2, on_uncertain='retry'))
        self.assertEqual((outcome, used), (FINAL_UNCERTAIN, 3))
        self.assertEqual(attempts, [1, 2, 3])

    def test_uncertain_opt_in_still_respects_budget(self):
        outcome, used = execute_with_retries(
            lambda n: AttemptResult(FINAL_UNCERTAIN),
            policy(max_retries=1, on_uncertain='retry'))
        self.assertEqual((outcome, used), (FINAL_UNCERTAIN, 2))

    def test_definitive_failure_retries_regardless_of_on_uncertain(self):
        outcome, used = execute_with_retries(
            lambda n: AttemptResult(FINAL_FAILED),
            policy(max_retries=2, on_uncertain='never'))
        self.assertEqual((outcome, used), (FINAL_FAILED, 3))


class TestCancellation(unittest.TestCase):
    def test_cancelled_before_retry_schedules_no_write(self):
        attempts = []

        def perform(n):
            attempts.append(n)
            return AttemptResult(FINAL_FAILED)

        outcome, used = execute_with_retries(perform, policy(max_retries=5),
                                             cancelled=lambda: True)
        self.assertEqual((outcome, used), (FINAL_CANCELLED, 1))
        self.assertEqual(attempts, [1])

    def test_cancelled_during_delay_ends_without_further_attempt(self):
        attempts = []
        cancel = threading.Event()

        def perform(n):
            attempts.append(n)
            # Cancel while the engine waits out the delay before retry 2.
            if n == 1:
                threading.Timer(0.02, cancel.set).start()
            return AttemptResult(FINAL_FAILED)

        started = time.monotonic()
        outcome, used = execute_with_retries(
            perform, policy(max_retries=5, delay_s=5.0),
            cancel_event=cancel)
        elapsed = time.monotonic() - started
        self.assertEqual(outcome, FINAL_CANCELLED)
        self.assertEqual(used, 1)
        self.assertEqual(attempts, [1])
        # The interruptible wait returned promptly instead of waiting out 5 s.
        self.assertLess(elapsed, 2.0)

    def test_cancel_event_set_before_delay_returns_immediately(self):
        cancel = threading.Event()
        cancel.set()
        outcome, used = execute_with_retries(
            lambda n: AttemptResult(FINAL_FAILED),
            policy(max_retries=3, delay_s=3.0), cancel_event=cancel)
        self.assertEqual((outcome, used), (FINAL_CANCELLED, 1))

    def test_confirmed_first_attempt_never_consults_cancellation(self):
        outcome, used = execute_with_retries(
            lambda n: AttemptResult(FINAL_CONFIRMED),
            policy(max_retries=3), cancelled=lambda: True)
        self.assertEqual((outcome, used), (FINAL_CONFIRMED, 1))


class TestDelaysAndValidation(unittest.TestCase):
    def test_zero_delay_does_not_wait(self):
        started = time.monotonic()
        outcome, used = execute_with_retries(
            lambda n: AttemptResult(FINAL_FAILED), policy(max_retries=2, delay_s=0.0))
        self.assertLess(time.monotonic() - started, 1.0)
        self.assertEqual(used, 3)

    def test_invalid_perform_rejected(self):
        with self.assertRaises(ValueError):
            execute_with_retries('not-callable', policy())

    def test_invalid_attempt_outcome_rejected(self):
        with self.assertRaises(ValueError):
            AttemptResult('bogus')

    def test_invalid_policy_values_rejected(self):
        with self.assertRaises(ValueError):
            policy(max_retries=-1)
        with self.assertRaises(ValueError):
            policy(on_uncertain='maybe')
        with self.assertRaises(ValueError):
            policy(delay_s=-0.1)
        with self.assertRaises(ValueError):
            policy(enabled='yes')


if __name__ == '__main__':
    unittest.main()
