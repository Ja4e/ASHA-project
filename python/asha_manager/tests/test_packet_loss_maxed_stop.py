"""P: the packet-loss "maxed out" stop uses the sinks PL.AFFECT_SINK selects.

``PacketLossAdjuster.feed`` must stop reporting adjustments once every
sink that PL.AFFECT_SINK affects is at PL.MAX_LATENCY:

* ``asha`` -> the ASHA latency at the ceiling;
* ``bt``   -> the BT latency at the ceiling;
* ``both`` -> both latencies at the ceiling.

Before the fix the stop required ASHA *and* BT to be maxed, which only
the ``both`` mode can ever satisfy (the other flag is never set in a
single-sink mode), so in ``asha`` (the default) and ``bt`` mode every loss
burst at the ceiling still counted as an adjustment: reproduced as
asha 5/5, bt 5/5, both 0/5 adjustments for five loss events.

Real PacketLossAdjuster built from the real bootstrap settings expression;
no audio I/O.  Defaults and the meaning of every PL setting are unchanged.
"""
from unittest.mock import Mock, patch

import pytest
from test_configuration_rewiring import bootstrap_settings, config

from asha_manager.audio.packet_loss import PacketLossAdjuster

MAX = 40
STEP = 5
LOSS_EVENTS = 5


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def make(affect_sink):
    cfg = config({'PL': {
        'ENABLED': True, 'DETECTION_MODE': 'simple', 'THRESHOLD': 1,
        'COOLDOWN': 0., 'MAX_LATENCY': MAX, 'STEP': STEP,
        'AFFECT_SINK': affect_sink}})
    return PacketLossAdjuster(
        bootstrap_settings('packet_loss_settings', cfg), Mock(), Mock(), Mock())


def feed_losses(m):
    """Baseline sample, then LOSS_EVENTS samples that each add a drop."""
    m.feed({'ring_drop': 0, 'adapt_drop': 0, 'silence': 0})
    return sum(bool(m.feed({'ring_drop': n, 'adapt_drop': 0, 'silence': 0}))
               for n in range(1, LOSS_EVENTS + 1))


# --- at the ceiling: no further adjustments -------------------------------

@pytest.mark.parametrize('affect_sink,asha_lat,bt_lat', [
    ('asha', MAX, 10),   # only ASHA is affected; BT latency is irrelevant
    ('bt', 10, MAX),     # only BT is affected; ASHA latency is irrelevant
    ('both', MAX, MAX),
])
def test_affected_sinks_at_ceiling_stop_adjusting(affect_sink, asha_lat, bt_lat):
    m = make(affect_sink)
    # The adjuster learns "at the ceiling" from compute_new, as in the
    # manager's LatencyAdjusted path: nothing left to raise.
    assert m.compute_new(asha_lat, bt_lat) == (asha_lat, bt_lat)

    assert feed_losses(m) == 0
    assert m._adjustment_count == 0


# --- below the ceiling: adjustments continue ------------------------------

@pytest.mark.parametrize('affect_sink,asha_lat,bt_lat,unaffected_maxed', [
    # An unaffected sink flagged at the ceiling must not stop the affected one.
    ('asha', MAX - 2 * STEP, MAX, '_maxed_out_bt'),
    ('bt', MAX, MAX - 2 * STEP, '_maxed_out_asha'),
    # 'both' keeps adjusting while at least one sink can still rise.
    ('both', MAX, MAX - 2 * STEP, None),
])
def test_affected_sink_below_ceiling_still_adjusts(
        affect_sink, asha_lat, bt_lat, unaffected_maxed):
    m = make(affect_sink)
    new = m.compute_new(asha_lat, bt_lat)
    assert new != (asha_lat, bt_lat), "an affected sink was still raised"
    if unaffected_maxed is not None:
        setattr(m, unaffected_maxed, True)

    assert feed_losses(m) == LOSS_EVENTS
    assert m._adjustment_count == LOSS_EVENTS

