// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared helpers for the asha-app integration tests.
#![allow(dead_code)]

use std::os::fd::AsRawFd;

pub mod xclose;

/// One X display is shared by EVERY process-level GUI test binary,
/// and the window-title probes (`find_window_by_title`) plus the
/// close/reopen timings are global to that display. Two test
/// processes with X activity at the same time steal each other's
/// windows and starve each other's polls. This lock serializes the
/// X-based tests ACROSS BINARIES (cargo runs test binaries in
/// parallel) through a file lock in the build's integration-test temp
/// directory (shared by every asha-app test binary, isolated from /tmp).
pub struct XSerial(std::fs::File);

impl XSerial {
    pub fn acquire() -> XSerial {
        // BSD flock (NOT std's 1.89+ record locks): flock is per
        // open-file-description, so it serializes BOTH the test
        // threads of one binary AND the parallel test binaries, and
        // it is MSRV-clean (libc has had flock forever).
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("asha-gui-x-serial.lock");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
        XSerial(f)
    }
}

impl Drop for XSerial {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}
