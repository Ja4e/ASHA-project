// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `lib.rs`.

//! [T1] Regression: the mock bus must apply the poison policy
//! honestly. A poisoned SharedState (some thread panicked while
//! holding it) must make the SERVING methods fail with a typed
//! fdo error — never serve torn state as a real answer — while
//! the read-only snapshot helpers stay usable (recover). This is
//! what separates the mock from a liar: callers see either a
//! consistent snapshot or an explicit error, nothing in between.
use super::*;
use std::sync::Arc;

fn poison<T: ?Sized + Send + 'static>(m: &Arc<Mutex<T>>) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let m = Arc::clone(m);
    let h = std::thread::spawn(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = m.lock().unwrap();
            panic!("poison the mock state");
        }));
    });
    h.join().expect("poisoner must not die");
    std::panic::set_hook(prev);
}

#[test]
fn poisoned_serving_methods_fail_with_typed_error() {
    let adapter = Arc::new(Mutex::new(AdapterState::default()));
    poison(&adapter);
    let mock = MockAdapter {
        state: Arc::new(Mutex::new(BusState::default())),
        adapter,
        path: "/org/bluez/hci0".to_owned(),
        advertisements: Arc::new(Mutex::new(Vec::new())),
    };
    // The fail_with policy: the guard is NOT recovered on the
    // serving path — the caller gets the typed fdo error.
    let r = mock.powered();
    assert!(
        r.is_err(),
        "a poisoned adapter must fail its property read, not serve possibly torn state"
    );
    let msg = format!("{:?}", r.unwrap_err());
    assert!(
        msg.contains("poisoned"),
        "the error must SAY the state is poisoned (got: {msg})"
    );
}

#[test]
fn poisoned_snapshot_helpers_recover_instead_of_lying() {
    // MockBus::calls is a read-only snapshot: recover() hands the
    // guard back and the caller still gets a CONSISTENT (possibly
    // empty) Vec — never a panic cascade, never a fabricated
    // entry. (BusState::default: the snapshot shape the mock's
    // own test harness reads.)
    let state: SharedState = Arc::new(Mutex::new(BusState::default()));
    poison(&state);
    let calls = BusStateReader::calls(&state);
    assert!(
        calls.is_empty(),
        "recovered snapshot is consistent, just empty"
    );
}

/// Local reader mirroring MockBus::calls for the policy test
/// (MockBus::start spawns a real dbus-daemon — heavier than the
/// policy check needs; the lock discipline is identical).
struct BusStateReader;
impl BusStateReader {
    fn calls(state: &SharedState) -> Vec<(String, String)> {
        asha_core::poison::recover(state.lock()).calls.clone()
    }
}
