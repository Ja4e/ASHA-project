// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The forwarding gate (`ForwardingGate.hh`), a statement-for-statement
//! port: lock-free consistent `(held, generation)` snapshot, generation
//! bumped on every real transition (hold AND release), and a
//! send-serialization mutex making the final check + transport send
//! linearizable against `Hold()`/`Release()`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use asha_protocol::gate::Gate as GateTrait;
use asha_protocol::GateState;

/// A consistent snapshot of the gate (single atomic load, never torn).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateView {
    pub held: bool,
    pub generation: u64,
}

/// For direct, non-buffered callers of
/// [`ForwardingGate::with_open_generation`]: accept the current
/// generation instead of a specific captured one.
pub const CURRENT_GENERATION: u64 = u64::MAX;

const HELD_BIT: u64 = 1;
const GENERATION_SHIFT: u32 = 1;

/// Runtime-controllable gate for audio forwarding (see the C++ header
/// for the full contract). Holding never touches the PipeWire stream or
/// the ASHA protocol lifecycle; it only suppresses audio delivery.
pub struct ForwardingGate {
    /// Held across the final generation check and the actual send.
    /// `View()`/`Held()`/`Generation()` do NOT take it: they stay
    /// wait-free for the real-time audio callback.
    send_mutex: Mutex<()>,
    /// Layout: `(generation << 1) | held`. 63 bits of generation.
    state: AtomicU64,
}

impl Default for ForwardingGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ForwardingGate {
    pub fn new() -> Self {
        Self {
            send_mutex: Mutex::new(()),
            state: AtomicU64::new(0),
        }
    }

    /// Wait-free snapshot (acquire pairs with the CAS release).
    #[inline]
    pub fn view(&self) -> GateView {
        let s = self.state.load(Ordering::Acquire);
        GateView {
            held: (s & HELD_BIT) != 0,
            generation: s >> GENERATION_SHIFT,
        }
    }

    #[inline]
    pub fn held(&self) -> bool {
        self.view().held
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.view().generation
    }

    /// Serialize the final generation check and the transport send
    /// against `hold()`/`release()`. `fn` must be short and must not
    /// call `hold()`/`release()` recursively.
    pub fn with_open_generation(&self, expected_generation: u64, f: impl FnOnce() -> bool) -> bool {
        let _lock = self.send_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let view = self.view();
        if view.held
            || (expected_generation != CURRENT_GENERATION && expected_generation != view.generation)
        {
            return false;
        }
        f()
    }

    /// Engage the hold. Idempotent. Returns the generation after the
    /// call.
    pub fn hold(&self) -> u64 {
        let _lock = self.send_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = self.state.load(Ordering::Relaxed);
        while s & HELD_BIT == 0 {
            // open -> held: set the bit and bump the generation in one
            // step (s + 3 = +1 generation<<1 + held bit).
            match self
                .state
                .compare_exchange_weak(s, s + 3, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(cur) => s = cur,
            }
        }
        self.state.load(Ordering::Relaxed) >> GENERATION_SHIFT
    }

    /// Release the hold. Idempotent. The generation bump on release is
    /// what makes frames stamped while held unable to match again.
    pub fn release(&self) -> u64 {
        let _lock = self.send_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = self.state.load(Ordering::Relaxed);
        while s & HELD_BIT != 0 {
            match self
                .state
                .compare_exchange_weak(s, s + 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(cur) => s = cur,
            }
        }
        self.state.load(Ordering::Relaxed) >> GENERATION_SHIFT
    }
}

impl GateTrait for ForwardingGate {
    fn view(&self) -> GateState {
        let v = self.view();
        GateState {
            held: v.held,
            generation: v.generation,
        }
    }
    fn hold(&self) -> u64 {
        self.hold()
    }
    fn release(&self) -> u64 {
        self.release()
    }
}
