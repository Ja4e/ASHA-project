// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public device-side test double for the buffer/gate integration tests.

use super::*;

/// A device-side test double mirroring the C++ `MockTransport`: records
/// Every `send_audio`, optionally blocking inside the call for
/// Deterministic synchronization.
pub struct MockTransport {
    inner: Mutex<MockTransportInner>,
    cv: Condvar,
    pub send_count: std::sync::atomic::AtomicI32,
    pub starts: std::sync::atomic::AtomicI32,
    pub stops: std::sync::atomic::AtomicI32,
    ///: the LOCAL-only error-path re-syncs (the escalation
    /// Writes nothing on the wire — this counter proves it).
    pub local_stops: std::sync::atomic::AtomicI32,
    pub result: std::sync::atomic::AtomicBool,
    ///: the CoC reconnects run by the zombie escalation.
    pub reconnects: std::sync::atomic::AtomicI32,
    ///: what `stream_reconnect_coc` reports (false models a
    /// Transport that cannot reconnect mid-session — mocks and
    /// Non-BlueZ backends, the ACP-fallback shape; true models the
    /// Real BluezSide re-establishing the socket).
    pub reconnect_ok: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct MockTransportInner {
    block: bool,
    waiters: i32,
    sends: Vec<i16>,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTransport {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MockTransportInner::default()),
            cv: Condvar::new(),
            send_count: std::sync::atomic::AtomicI32::new(0),
            starts: std::sync::atomic::AtomicI32::new(0),
            stops: std::sync::atomic::AtomicI32::new(0),
            local_stops: std::sync::atomic::AtomicI32::new(0),
            result: std::sync::atomic::AtomicBool::new(true),
            reconnects: std::sync::atomic::AtomicI32::new(0),
            reconnect_ok: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Frame with `marker` in `l[0]`/`r[0]` (the C++ `Frame` helper).
    pub fn frame(marker: i16) -> RawS16 {
        let mut f = RawS16::default();
        f.l[0] = marker;
        f.r[0] = marker;
        f
    }

    pub fn block(&self, b: bool) {
        let mut inner = self.inner.lock_recover();
        inner.block = b;
        self.cv.notify_all();
    }

    /// Wait until `count` senders are inside `send_audio`.
    pub fn wait_in_send(&self, count: i32, timeout_ms: u64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let mut inner = self.inner.lock_recover();
        while inner.waiters < count {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(inner, std::time::Duration::from_millis(5))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner = guard;
        }
        true
    }

    /// Real (non-silence) frames that reached the transport.
    pub fn real_sends(&self) -> Vec<i16> {
        self.inner
            .lock_recover()
            .sends
            .iter()
            .copied()
            .filter(|v| *v != 0)
            .collect()
    }

    pub fn real_send_count(&self) -> usize {
        self.real_sends().len()
    }
}

impl DeviceAudio for MockTransport {
    fn send_audio(&self, samples: &RawS16, _g: u64) -> bool {
        let mut inner = self.inner.lock_recover();
        inner.waiters += 1;
        self.cv.notify_all();
        while inner.block {
            let (guard, _) = self
                .cv
                .wait_timeout(inner, std::time::Duration::from_millis(5))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner = guard;
        }
        inner.waiters -= 1;
        inner.sends.push(samples.l[0]);
        drop(inner);
        self.send_count.fetch_add(1, Ordering::Relaxed);
        self.result.load(Ordering::Relaxed)
    }
    fn stream_start(&self) {
        self.starts.fetch_add(1, Ordering::Relaxed);
    }
    fn stream_stop(&self) {
        self.stops.fetch_add(1, Ordering::Relaxed);
    }
    fn stream_stop_local(&self) {
        //: the error-path re-sync — LOCAL only, never a wire
        // Write (the real Device lands the completed-stop state).
        self.local_stops.fetch_add(1, Ordering::Relaxed);
    }
    fn stream_reconnect_coc(&self) -> bool {
        //: the zombie escalation's CoC reconnect — recorded
        // So the ladder's timing is assertable; `reconnect_ok` scripts
        // Whether this double models a reconnecting transport.
        self.reconnects.fetch_add(1, Ordering::Relaxed);
        self.reconnect_ok.load(Ordering::Relaxed)
    }
}
