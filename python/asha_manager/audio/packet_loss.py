from __future__ import annotations

import threading
import time
from collections import deque

from ..core.events import ManualLatencyChange

from ..config.settings import PacketLossSettings


class PacketLossAdjuster:
    def __init__(self, settings: PacketLossSettings, logger, runtime, event_bus):
        settings = PacketLossSettings.capture(settings)
        self.settings = settings
        self.logger = logger
        self.runtime = runtime
        self.event_bus = event_bus

        self.enabled = settings.enabled
        self.threshold = settings.threshold
        self.step = settings.step
        self.max_lat = settings.max_latency
        self.reset_on_reconnect = settings.reset_on_reconnect
        self.affect_sink = settings.affect_sink
        self.cooldown = settings.cooldown
        self.history_size = settings.history_size
        self.detection_mode = settings.detection_mode
        self.drift_limit = settings.drift_limit
        self.spike_threshold = settings.spike_threshold
        self.spike_count = settings.spike_count
        # Numeric comparisons below run per stats sample (~10-100Hz); cast
        # once here instead of float()/int() per packet. Settings are frozen
        # post-validation so the values cannot change under us.
        self._drift_limit_f = float(settings.drift_limit)
        self._spike_threshold_f = float(settings.spike_threshold)
        self._spike_count_i = int(settings.spike_count)

        # PL.SUSTAINED_LOSS_SECONDS: loss that never lets up is not a spike.
        # _loss_run_start is when the current uninterrupted run of lossy samples began
        # (None = no run); judged on the sink's cumulative totals so the rule does not
        # depend on whether a per-sample counter is a delta or a running count.
        self.sustained_loss_seconds = settings.sustained_loss_seconds
        self._loss_run_start = None
        self._last_totals = None
        self._last_sample_time = None

        self._last_stats = None
        self._consecutive = 0
        self._adjusted = False
        # None = never adjusted.  (0.0 was compared against time.monotonic(), which counts
        # from boot: within PL.COOLDOWN seconds of boot the first adjustment was suppressed.)
        self._last_adjust_time = None
        self._maxed_out_asha = False
        self._maxed_out_bt = False
        self._adjustment_count = 0
        self._hist_x = deque(maxlen=self.history_size)
        self._hist_y = deque(maxlen=self.history_size)
        self._hist_z = deque(maxlen=self.history_size)
        self._lock = threading.Lock()

        self.event_bus.subscribe("ManualLatencyChange", self._on_manual_latency_change)

    def _on_manual_latency_change(self, event: ManualLatencyChange):
        if not self.settings.reset_on_manual_adjust:
            return
        if (event.old_asha >= self.max_lat and event.new_asha < event.old_asha) or (
            event.old_bt >= self.max_lat and event.new_bt < event.old_bt
        ):
            self.reset()
            self.logger.audio("Packet loss adjuster reset due to manual latency decrease")

    def _loss_detected(self) -> bool:
        if self.detection_mode == "simple":
            return True
        x, y, z = self._hist_x, self._hist_y, self._hist_z
        if len(x) < 2 or len(y) < 2 or len(z) < 2:
            return False
        # Same math as before (float comparison): deltas are ints,
        # limits pre-cast in __init__; scalar compares, no per-packet list.
        r0 = abs(x[-1] - x[-2])
        r1 = abs(y[-1] - y[-2])
        r2 = abs(z[-1] - z[-2])
        drift = self._drift_limit_f
        if r0 < drift and r1 < drift and r2 < drift:
            return False
        spike = self._spike_threshold_f
        hits = (1 if r0 > spike else 0) + (1 if r1 > spike else 0) + (1 if r2 > spike else 0)
        return hits >= self._spike_count_i

    @property
    def is_maxed_out(self) -> bool:
        with self._lock:
            return self._maxed_out_asha or self._maxed_out_bt

    def _track_sustained_loss(self, stats: dict, now: float):
        """Maintain the uninterrupted-loss run (caller holds the lock).

        A sample is lossy when a cumulative drop total (ring overflow or adapter
        drop) rose since the previous sample.  The silence total is deliberately
        NOT loss: the sink writes silence whenever PipeWire has no audio to
        deliver, so it rises steadily while playback is merely idle.  A clean
        sample, a counter that went backwards (sink restarted) or a sample without
        totals ends the run, so only loss present in every sample for
        PL.SUSTAINED_LOSS_SECONDS counts; a spike ends with the next clean sample
        and never reaches it.
        """
        totals = (stats.get("ring_tot"), stats.get("adapt_tot"))
        prev, prev_time = self._last_totals, self._last_sample_time
        self._last_sample_time = now
        if None in totals:
            self._last_totals = None
            self._loss_run_start = None
            return
        self._last_totals = totals
        if prev is None:
            self._loss_run_start = None
            return
        if any(t > p for t, p in zip(totals, prev)):
            if self._loss_run_start is None:
                # The loss happened in the interval that ended with this sample.
                self._loss_run_start = prev_time if prev_time is not None else now
        else:
            self._loss_run_start = None

    def feed(self, stats: dict) -> bool:
        if not self.enabled:
            return False
        with self._lock:
            # Caller-owned samples must not rewrite the baseline for the next delta.
            stats = dict(stats)
            self._track_sustained_loss(stats, time.monotonic())
            if self._last_stats is None:
                self._last_stats = stats
                self._hist_x.append(stats.get("ring_drop", 0))
                self._hist_y.append(stats.get("adapt_drop", 0))
                self._hist_z.append(stats.get("silence", 0))
                return False
            ring_d = stats.get("ring_drop", 0) - self._last_stats.get("ring_drop", 0)
            adapt_d = stats.get("adapt_drop", 0) - self._last_stats.get("adapt_drop", 0)
            silence_d = stats.get("silence", 0) - self._last_stats.get("silence", 0)
            self._last_stats = stats
            total_d = ring_d + adapt_d + silence_d
            self._hist_x.append(stats.get("ring_drop", 0))
            self._hist_y.append(stats.get("adapt_drop", 0))
            self._hist_z.append(stats.get("silence", 0))
            if total_d > 0:
                if self._loss_detected():
                    self._consecutive += 1
                    self.logger.pl(
                        "Delta: ring=%d adapt=%d silence=%d (event %d/%d)",
                        ring_d,
                        adapt_d,
                        silence_d,
                        self._consecutive,
                        self.threshold,
                    )
            else:
                self._consecutive = 0

            # Stop once every sink PL.AFFECT_SINK selects is at the
            # ceiling: asha -> ASHA, bt -> BT, both -> both.  (Requiring
            # both flags in every mode never stopped the single-sink
            # modes, whose other flag is never set.)
            affected_maxed = []
            if self.affect_sink in ("asha", "both"):
                affected_maxed.append(self._maxed_out_asha)
            if self.affect_sink in ("bt", "both"):
                affected_maxed.append(self._maxed_out_bt)
            if affected_maxed and all(affected_maxed):
                return False
            if self._consecutive < self.threshold:
                return False
            now = time.monotonic()
            if self._last_adjust_time is not None and now - self._last_adjust_time < self.cooldown:
                self._consecutive = 0
                return False
            self._consecutive = 0
            self._last_adjust_time = now
            self._adjusted = True
            self._adjustment_count += 1
            return True

    def compute_new(self, cur_lat1: int, cur_lat2: int) -> tuple[int, int]:
        with self._lock:
            n1, n2 = cur_lat1, cur_lat2
            changed = False
            if self.affect_sink in ("asha", "both"):
                if n1 < self.max_lat:
                    n1 = min(n1 + self.step, self.max_lat)
                    if n1 == self.max_lat:
                        self._maxed_out_asha = True
                    else:
                        self._maxed_out_asha = False
                    changed = True
                else:
                    self._maxed_out_asha = True
            if self.affect_sink in ("bt", "both"):
                if n2 < self.max_lat:
                    n2 = min(n2 + self.step, self.max_lat)
                    if n2 == self.max_lat:
                        self._maxed_out_bt = True
                    else:
                        self._maxed_out_bt = False
                    changed = True
                else:
                    self._maxed_out_bt = True
            if not changed:
                # Only mark the sinks we actually considered
                if self.affect_sink in ("asha", "both"):
                    self._maxed_out_asha = True
                if self.affect_sink in ("bt", "both"):
                    self._maxed_out_bt = True
            return n1, n2

    def reset(self):
        with self._lock:
            self._consecutive = 0
            self._last_stats = None
            self._adjusted = False
            self._last_adjust_time = None
            self._maxed_out_asha = False
            self._maxed_out_bt = False
            self._adjustment_count = 0
            self._hist_x.clear()
            self._hist_y.clear()
            self._hist_z.clear()
            self._loss_run_start = None
            self._last_totals = None
            self._last_sample_time = None

    def should_reconnect_on_loss(self) -> bool:
        # Trigger 1 -- sustained loss (PL.SUSTAINED_LOSS_SECONDS): its own switch,
        # independent of RECONNECT_ON_LOSS.  Loss that never lets up is not
        # something a latency step can absorb.
        with self._lock:
            limit = self.sustained_loss_seconds
            if limit > 0 and self._loss_run_start is not None:
                lasted = time.monotonic() - self._loss_run_start
                if lasted >= limit:
                    self.logger.pl(
                        "Packet loss has not let up for %.0fs (limit %.0fs): "
                        "restarting the sink", lasted, limit)
                    return True
        # Trigger 2 -- repeated latency adjustments / maxed-out latency
        # (RECONNECT_ON_LOSS, RECONNECT_LOSS_COUNT, RECONNECT_WHEN_MAXED_OUT).
        if not self.settings.reconnect_on_loss:
            return False
        with self._lock:
            if self._adjustment_count >= self.settings.reconnect_loss_count:
                return True
            if self.settings.reconnect_when_maxed_out and (self._maxed_out_asha or self._maxed_out_bt):
                return True
        return False

    def should_reset_on_reconnect(self) -> bool:
        with self._lock:
            return self.reset_on_reconnect and self._adjusted
