// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Thread-safe event bus with per-thread re-entrancy protection
//! (`core/event_bus.py`).
//!
//! Listeners are invoked synchronously in the publisher's thread.
//! Re-entrant publishes (a listener publishing from the SAME thread) are
//! queued and dispatched after the current publish completes, preventing
//! unbounded recursion. Cross-thread publishes remain fully synchronous
//! and independent — each thread has its own queue.

use crate::poison::PoisonPolicy;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::events::Event;

type Listener = Arc<dyn Fn(&Event) + Send + Sync>;

struct BusInner {
    listeners: Mutex<std::collections::HashMap<String, Vec<(u64, Listener)>>>,
    next_id: AtomicU64,
}

thread_local! {
    static PUBLISH_DEPTH: RefCell<usize> = const { RefCell::new(0) };
    static PENDING_QUEUE: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
}

/// Handle returned by [`EventBus::subscribe`]; dropping it (or calling
/// [`Subscription::unsubscribe`]) removes the listener, like the Python
/// closure returned by `subscribe`.
pub struct Subscription {
    bus: Arc<BusInner>,
    event: String,
    id: u64,
    unsubscribed: bool,
}

impl Subscription {
    pub fn unsubscribe(mut self) {
        self.unsubscribe_inner();
    }

    fn unsubscribe_inner(&mut self) {
        if self.unsubscribed {
            return;
        }
        self.unsubscribed = true;
        if let Ok(mut listeners) = self.bus.listeners.lock() {
            if let Some(list) = listeners.get_mut(&self.event) {
                list.retain(|(id, _)| *id != self.id);
                if list.is_empty() {
                    listeners.remove(&self.event);
                }
            }
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.unsubscribe_inner();
    }
}

pub struct EventBus {
    inner: Arc<BusInner>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(BusInner {
                listeners: Mutex::new(std::collections::HashMap::new()),
                next_id: AtomicU64::new(0),
            }),
        }
    }

    /// Subscribe to an event by its name. The returned [`Subscription`]
    /// removes the listener when dropped or explicitly unsubscribed.
    pub fn subscribe<F>(&self, event: &str, callback: F) -> Subscription
    where
        F: Fn(&Event) + Send + Sync + 'static,
    {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let mut listeners = self.inner.listeners.lock_recover();
        listeners
            .entry(event.to_string())
            .or_default()
            .push((id, Arc::new(callback)));
        drop(listeners);
        Subscription {
            bus: Arc::clone(&self.inner),
            event: event.to_string(),
            id,
            unsubscribed: false,
        }
    }

    /// Publish one typed event. Same-thread re-entrant publishes are
    /// queued and drained after the current dispatch completes; a
    /// listener that panics is logged and never aborts the dispatch.
    pub fn publish(&self, event: &Event) {
        let snapshot = self.snapshot(event.name());
        // Per-thread re-entrancy guard: only queue if THIS thread is
        // already inside a publish(). Other threads remain fully
        // synchronous. Every thread-local borrow is short-lived so a
        // listener's re-entrant publish never double-borrows.
        let already_inside = PUBLISH_DEPTH.with_borrow_mut(|depth| {
            if *depth > 0 {
                PENDING_QUEUE.with_borrow_mut(|queue| queue.push_back(event.clone()));
                true
            } else {
                *depth += 1;
                false
            }
        });
        if already_inside {
            return;
        }
        dispatch(&snapshot, event);
        // Drain any queued publishes from nested listener calls in THIS
        // thread.
        loop {
            let queued = PENDING_QUEUE.with_borrow_mut(|queue| queue.pop_front());
            let Some(queued) = queued else { break };
            let queued_snapshot = self.snapshot(queued.name());
            dispatch(&queued_snapshot, &queued);
        }
        PUBLISH_DEPTH.with_borrow_mut(|depth| *depth -= 1);
    }

    /// Number of live listeners for `event` (test/diagnostic surface).
    pub fn listener_count(&self, event: &str) -> usize {
        self.inner
            .listeners
            .lock_recover()
            .get(event)
            .map_or(0, Vec::len)
    }

    fn snapshot(&self, name: &str) -> Vec<Listener> {
        self.inner
            .listeners
            .lock_recover()
            .get(name)
            .map(|list| list.iter().map(|(_, cb)| Arc::clone(cb)).collect())
            .unwrap_or_default()
    }
}

fn dispatch(listeners: &[Listener], event: &Event) {
    for cb in listeners {
        // Intentional localized recovery (containment::exempt_scope): a
        // panicking listener must not take down the bus — the catch below
        // logs and continues, so a process-wide panic-termination policy
        // (the sink's containment) must not exit for it.
        let _exempt = crate::containment::exempt_scope();
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| cb(event))) {
            let reason = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            // Python logs the exception and continues with the next
            // listener; a panicking listener must not take down the bus.
            tracing::error!("Error handling event {}: {}", event.name(), reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn synchronous_dispatch_in_publisher_thread() {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(AtomicUsize::new(0));
        let _sub = {
            let count = Arc::clone(&count);
            let seen = Arc::clone(&seen);
            bus.subscribe("DeviceConnected", move |event| {
                if let Event::DeviceConnected { mac } = event {
                    assert_eq!(mac, "AA:BB");
                    count.fetch_add(1, Ordering::SeqCst);
                }
                seen.fetch_add(1, Ordering::SeqCst);
            })
        };
        bus.publish(&Event::DeviceConnected {
            mac: "AA:BB".to_string(),
        });
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unsubscribe_stops_delivery() {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let sub = {
            let count = Arc::clone(&count);
            bus.subscribe("AshaDied", move |_| {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        bus.publish(&Event::AshaDied);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        sub.unsubscribe();
        bus.publish(&Event::AshaDied);
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "no delivery after unsubscribe"
        );
        assert_eq!(bus.listener_count("AshaDied"), 0);
    }

    #[test]
    fn same_thread_reentrant_publishes_are_queued_not_recursive() {
        let bus = Arc::new(EventBus::new());
        let order = Arc::new(Mutex::new(Vec::new()));
        // A DeviceConnected listener publishes AshaStarted from the same
        // thread: it must be queued, dispatched after the outer publish,
        // not recursively inside it.
        let _keep_dc = {
            let inner_bus = Arc::clone(&bus);
            let order = Arc::clone(&order);
            bus.subscribe("DeviceConnected", move |_| {
                order.lock().unwrap().push("DeviceConnected:begin");
                inner_bus.publish(&Event::AshaStarted);
                order.lock().unwrap().push("DeviceConnected:end");
            })
        };
        let _keep_started = {
            let order = Arc::clone(&order);
            bus.subscribe("AshaStarted", move |_| {
                order.lock().unwrap().push("AshaStarted");
            })
        };
        bus.publish(&Event::DeviceConnected {
            mac: "AA".to_string(),
        });
        assert_eq!(
            *order.lock().unwrap(),
            vec![
                "DeviceConnected:begin".to_string(),
                "DeviceConnected:end".to_string(),
                "AshaStarted".to_string(),
            ]
        );
    }

    #[test]
    fn cross_thread_publishes_are_independent() {
        let bus = Arc::new(EventBus::new());
        let count = Arc::new(AtomicUsize::new(0));
        let _keep = {
            let count = Arc::clone(&count);
            bus.subscribe("AshaRestart", move |_| {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        let mut handles = Vec::new();
        for _ in 0..4 {
            let bus = Arc::clone(&bus);
            handles.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    bus.publish(&Event::AshaRestart);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(count.load(Ordering::SeqCst), 100);
    }

    #[test]
    fn panicking_listener_does_not_break_dispatch() {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let _panic_sub = bus.subscribe("AshaDied", |_| panic!("listener exploded"));
        let _ok_sub = {
            let count = Arc::clone(&count);
            bus.subscribe("AshaDied", move |_| {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        let before = std::panic::catch_unwind(|| {
            bus.publish(&Event::AshaDied);
        });
        assert!(before.is_ok(), "publish survives a panicking listener");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
