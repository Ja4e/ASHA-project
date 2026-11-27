"""Sustained packet loss asks for a sink restart; spikes keep the latency adjustment.

Real PacketLossAdjuster fed the sink's real stats shape (per-second ``*_drop``
plus cumulative ``*_tot``), driven by a fake clock; no audio/radio I/O.
"""
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.audio.packet_loss import PacketLossAdjuster
from asha_manager.config.settings import PacketLossSettings

LIMIT = 5.0


def make(**values):
    base = dict(enabled=True, detection_mode='simple', threshold=1, cooldown=0.0,
                reconnect_on_loss=True, reconnect_loss_count=10_000,
                sustained_loss_seconds=LIMIT)
    base.update(values)
    return PacketLossAdjuster(PacketLossSettings(**base), Mock(), Mock(), Mock())


class Sink:
    """Feeds one stats sample per fake second, like the native sink."""

    def __init__(self, adjuster):
        self.adjuster, self.now, self.total = adjuster, 1000.0, 0
        self.idle_silence = 0

    def second(self, dropped):
        self.now += 1.0
        self.total += dropped
        self.silence = getattr(self, 'silence', 0) + self.idle_silence
        stats = dict(occ=3, high=9, ring_drop=dropped, ring_tot=self.total,
                     adapt_drop=0, adapt_tot=0, silence=self.idle_silence, silence_tot=self.silence)
        with patch('asha_manager.audio.packet_loss.time.monotonic', return_value=self.now):
            self.adjuster.feed(stats)
            return self.adjuster.should_reconnect_on_loss()

    def seconds_until_restart(self, dropped_per_second, horizon=120):
        for t in range(1, horizon + 1):
            if self.second(dropped_per_second):
                return t
        return None


def test_loss_that_never_lets_up_restarts_the_sink():
    t = Sink(make()).seconds_until_restart(5)
    assert t is not None and LIMIT <= t <= LIMIT + 2


def test_a_single_dropped_packet_per_second_still_counts_as_consistent():
    assert Sink(make()).seconds_until_restart(1) is not None


def test_a_spike_never_restarts_the_sink():
    sink = Sink(make())
    for _ in range(3):                       # three separate 4 s bursts (< the limit)
        for _ in range(4):
            assert not sink.second(50)
        for _ in range(60):
            assert not sink.second(0)


def test_one_clean_second_restarts_the_clock():
    sink = Sink(make())
    for _ in range(int(LIMIT) - 2):
        assert not sink.second(3)
    assert not sink.second(0)
    for _ in range(int(LIMIT) - 2):
        assert not sink.second(3)


def test_zero_disables_the_sustained_rule():
    assert Sink(make(sustained_loss_seconds=0.0)).seconds_until_restart(5) is None


def test_sustained_rule_is_its_own_trigger_not_tied_to_reconnect_on_loss():
    t = Sink(make(reconnect_on_loss=False)).seconds_until_restart(5)
    assert t is not None and LIMIT <= t <= LIMIT + 2


def test_count_policy_still_needs_reconnect_on_loss():
    adjuster = make(reconnect_on_loss=False, sustained_loss_seconds=0.0, reconnect_loss_count=1)
    adjuster._adjustment_count = 5
    assert not adjuster.should_reconnect_on_loss()
    adjuster.settings = PacketLossSettings(enabled=True, reconnect_on_loss=True, reconnect_loss_count=1,
                                           sustained_loss_seconds=0.0)
    assert adjuster.should_reconnect_on_loss()


def test_idle_silence_is_not_loss():
    # PipeWire has nothing to play: the sink streams silence every second and the
    # silence total rises without a single dropped packet.  Must never restart.
    sink = Sink(make())
    sink.idle_silence = 100
    for _ in range(600):
        assert not sink.second(0)


def test_loss_is_still_seen_while_silence_is_also_rising():
    sink = Sink(make())
    sink.idle_silence = 100
    assert sink.seconds_until_restart(3) is not None


def test_sustained_rule_does_not_depend_on_the_adjustment_path():
    # Steady loss never triggers a latency adjustment (the sink's *_drop values
    # are already per-second; the adjuster looks at their change) -- yet it must
    # still be recognised as consistent loss.
    adjuster = make(detection_mode='drift_spike')
    sink = Sink(adjuster)
    assert sink.seconds_until_restart(40) is not None
    assert adjuster._adjustment_count == 0


def test_restart_decision_clears_with_reset():
    adjuster = make()
    sink = Sink(adjuster)
    assert sink.seconds_until_restart(5) is not None
    adjuster.reset()
    assert not adjuster.should_reconnect_on_loss()


def test_counters_going_backwards_end_the_run():
    adjuster = make()
    sink = Sink(adjuster)
    for _ in range(int(LIMIT) - 2):
        assert not sink.second(5)
    sink.total = 0                            # the sink restarted: totals begin again
    assert not sink.second(0)
    for _ in range(int(LIMIT) - 2):
        assert not sink.second(5)


def test_samples_without_totals_make_no_judgement():
    adjuster = make()
    for t in range(1, 200):
        with patch('asha_manager.audio.packet_loss.time.monotonic', return_value=1000.0 + t):
            adjuster.feed({'ring_drop': 5, 'adapt_drop': 0, 'silence': 0})
            assert not adjuster.should_reconnect_on_loss()


def test_monitor_publishes_the_restart_for_sustained_loss():
    from asha_manager.bluetooth.asha_monitor import AshaMonitor
    from asha_manager.core.events import AshaCritical
    monitor = AshaMonitor.__new__(AshaMonitor)
    monitor.event_bus = Mock()
    monitor.logger = Mock()
    monitor.runtime = Mock()
    monitor.packet_loss = SimpleNamespace(
        feed=lambda data: False, should_reconnect_on_loss=lambda: True, reset=Mock())
    assert monitor._on_stats({'ring_tot': 1}) is True
    published = [c.args[0] for c in monitor.event_bus.publish.call_args_list]
    assert any(isinstance(e, AshaCritical) and e.reason == 'packet_loss' for e in published)
