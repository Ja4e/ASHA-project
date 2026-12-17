// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Runtime state (`core/state.py`): the resettable shutdown/restart
//! events (Python `threading.Event`), the per-device table and the
//! session latencies, with the same two-lock split (`_lock` for
//! devices/latencies, `asha_lock` for the ASHA handle).

use crate::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

/// A resettable, waitable event (Python `threading.Event`).
#[derive(Default)]
pub struct EventFlag {
    set: Mutex<bool>,
    cv: Condvar,
}

impl EventFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self) {
        *self.set.lock_recover() = true;
        self.cv.notify_all();
    }

    pub fn clear(&self) {
        *self.set.lock_recover() = false;
    }

    pub fn is_set(&self) -> bool {
        *self.set.lock_recover()
    }

    /// Block until set or the timeout (seconds) elapses; returns whether
    /// the flag is set.
    pub fn wait_timeout(&self, timeout: std::time::Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.set.lock_recover();
        while !*guard {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (new_guard, _) = self
                .cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = new_guard;
        }
        *guard
    }
}

/// One connected device (`DeviceState`). The former battery/latency/
/// reconnect fields were removed in the 2026-10 audit: they had zero
/// readers and writers (latencies live in `RuntimeState`, battery in the
/// sink stdout parser).
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceState {
    pub mac: String,
    pub connected: bool,
    pub paired: bool,
    pub last_seen: Instant,
}

/// The ASHA subprocess handle protected by `asha_lock` (Python:
/// `asha_handle` tuple + `asha_started`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AshaHandle {
    pub pid: u32,
}

struct DevicesInner {
    devices: HashMap<String, DeviceState>,
    lat1: i64,
    lat2: i64,
}

/// Process-wide runtime state shared by every subsystem.
pub struct RuntimeState {
    pub shutdown_event: EventFlag,
    restart_requested: AtomicBool,
    devices_inner: Mutex<DevicesInner>,
    asha_inner: Mutex<AshaInner>,
}

#[derive(Default)]
struct AshaInner {
    handle: Option<AshaHandle>,
    started: bool,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeState {
    pub fn new() -> Self {
        Self {
            shutdown_event: EventFlag::new(),
            restart_requested: AtomicBool::new(false),
            devices_inner: Mutex::new(DevicesInner {
                devices: HashMap::new(),
                lat1: 0,
                lat2: 0,
            }),
            asha_inner: Mutex::new(AshaInner::default()),
        }
    }

    /// Insert or update one device and refresh `last_seen`. Only
    /// `connected`/`paired` are settable, mirroring the audit finding
    /// that no other field is ever written.
    pub fn upsert_device(
        &self,
        mac: &str,
        connected: Option<bool>,
        paired: Option<bool>,
    ) -> DeviceState {
        let mut inner = self.devices_inner.lock_recover();
        let entry = inner
            .devices
            .entry(mac.to_string())
            .or_insert_with(|| DeviceState {
                mac: mac.to_string(),
                connected: false,
                paired: false,
                last_seen: Instant::now(),
            });
        if let Some(connected) = connected {
            entry.connected = connected;
        }
        if let Some(paired) = paired {
            entry.paired = paired;
        }
        entry.last_seen = Instant::now();
        entry.clone()
    }

    pub fn remove_device(&self, mac: &str) {
        self.devices_inner.lock_recover().devices.remove(mac);
    }

    /// A snapshot of the device table (readers must never hold internals).
    pub fn devices(&self) -> Vec<DeviceState> {
        self.devices_inner
            .lock_recover()
            .devices
            .values()
            .cloned()
            .collect()
    }

    pub fn device_count(&self) -> usize {
        self.devices_inner.lock_recover().devices.len()
    }

    pub fn set_latencies(&self, lat1: i64, lat2: i64) {
        let mut inner = self.devices_inner.lock_recover();
        inner.lat1 = lat1;
        inner.lat2 = lat2;
    }

    pub fn get_latencies(&self) -> (i64, i64) {
        let inner = self.devices_inner.lock_recover();
        (inner.lat1, inner.lat2)
    }

    /// The ASHA handle + started flag, read under `asha_lock` semantics.
    pub fn asha(&self) -> (Option<AshaHandle>, bool) {
        let inner = self.asha_inner.lock_recover();
        (inner.handle.clone(), inner.started)
    }

    pub fn set_asha(&self, handle: Option<AshaHandle>, started: bool) {
        let mut inner = self.asha_inner.lock_recover();
        inner.handle = handle;
        inner.started = started;
    }

    pub fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::SeqCst);
    }

    /// Consume a pending restart request (the application main loop's
    /// `restart_requested.clear()`); `true` when one was pending.
    pub fn take_restart_request(&self) -> bool {
        self.restart_requested.swap(false, Ordering::Relaxed)
    }

    pub fn restart_requested(&self) -> bool {
        self.restart_requested.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn device_upsert_updates_and_refreshes_last_seen() {
        let state = RuntimeState::new();
        let first = state.upsert_device("AA:BB", Some(false), None);
        assert!(!first.connected && !first.paired);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = state.upsert_device("AA:BB", Some(true), Some(true));
        assert!(second.connected && second.paired);
        assert!(second.last_seen > first.last_seen);
        assert_eq!(state.device_count(), 1);
        state.remove_device("AA:BB");
        assert_eq!(state.device_count(), 0);
    }

    #[test]
    fn latencies_and_asha_lock_semantics() {
        let state = RuntimeState::new();
        state.set_latencies(34, 0);
        assert_eq!(state.get_latencies(), (34, 0));
        let (handle, started) = state.asha();
        assert!(handle.is_none() && !started);
        state.set_asha(Some(AshaHandle { pid: 42 }), true);
        let (handle, started) = state.asha();
        assert_eq!(handle, Some(AshaHandle { pid: 42 }));
        assert!(started);
    }

    #[test]
    fn event_flag_set_clear_wait() {
        let flag = EventFlag::new();
        assert!(!flag.is_set());
        assert!(!flag.wait_timeout(std::time::Duration::from_millis(10)));
        flag.set();
        assert!(flag.is_set());
        assert!(flag.wait_timeout(std::time::Duration::from_millis(10)));
        flag.clear();
        assert!(!flag.is_set());
    }

    #[test]
    fn restart_request_is_latched() {
        let state = RuntimeState::new();
        assert!(!state.restart_requested());
        state.request_restart();
        assert!(state.restart_requested());
    }

    #[test]
    fn shutdown_flag_visible_across_threads() {
        let state = Arc::new(RuntimeState::new());
        let waiter = {
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                state
                    .shutdown_event
                    .wait_timeout(std::time::Duration::from_secs(5))
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        state.shutdown_event.set();
        assert!(waiter.join().unwrap(), "waiter wakes after set");
    }
}
