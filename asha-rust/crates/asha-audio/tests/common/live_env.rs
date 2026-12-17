// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Process-environment isolation and child cleanup for the live PipeWire
//! integration tests. Each integration test file compiles its own copy
//! of this module, so the mutex serializes the tests inside one binary
//! while every test process has its own environment.
#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// The environment is process-global, so env-mutating live tests run one
/// at a time within the binary. `LiveEnv` holds the lock until dropped,
/// restoring every touched variable (including on panic unwind).
fn serial() -> &'static Mutex<()> {
    static M: OnceLock<Mutex<()>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(()))
}

pub struct LiveEnv {
    _serial: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl LiveEnv {
    pub fn new() -> Self {
        Self {
            _serial: serial().lock().unwrap_or_else(|e| e.into_inner()),
            saved: Vec::new(),
        }
    }

    pub fn set(&mut self, key: &'static str, value: impl AsRef<OsStr>) {
        self.remember(key);
        std::env::set_var(key, value.as_ref());
    }

    pub fn remove(&mut self, key: &'static str) {
        self.remember(key);
        std::env::remove_var(key);
    }

    fn remember(&mut self, key: &'static str) {
        if !self.saved.iter().any(|(saved, _)| *saved == key) {
            self.saved.push((key, std::env::var_os(key)));
        }
    }
}

impl Drop for LiveEnv {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..).rev() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Kills and reaps a spawned child when dropped, so a failed assertion
/// unwinds without leaking the daemon or client process.
pub struct ChildGuard(Option<std::process::Child>);

impl ChildGuard {
    pub fn new(child: std::process::Child) -> Self {
        Self(Some(child))
    }

    pub fn child_mut(&mut self) -> &mut std::process::Child {
        self.0.as_mut().expect("child guard still live")
    }

    pub fn terminate(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}
