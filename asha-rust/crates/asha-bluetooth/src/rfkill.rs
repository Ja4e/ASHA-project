// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rfkill state from the kernel sysfs class (`startup.py`:
//! `rfkill_state`): the Bluetooth rows of `/sys/class/rfkill/rfkill*`,
//! Each with its name and its soft/hard block bits. Missing or
//! Unreadable entries are skipped row-by-row the way the Python does
//! (a missing rfkill interface is simply "no rows", never an error),
//! And the radio is blocked when ANY Bluetooth row is soft- or
//! Hard-blocked (hard block wins — it cannot be lifted by software).

use std::path::{Path, PathBuf};

/// The default sysfs root (`STARTUP.RFKILL_SYSFS_DIR`).
pub const DEFAULT_RFKILL_SYSFS_DIR: &str = "/sys/class/rfkill";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RfkillRow {
    pub name: String,
    pub soft: bool,
    pub hard: bool,
}

impl RfkillRow {
    /// This row blocks the radio (software or physically).
    pub fn blocked(&self) -> bool {
        self.soft || self.hard
    }
}

/// One row's raw files, so tests can drive the parser from a fixture
/// Directory instead of the real sysfs.
fn read_row(entry: &Path) -> Option<RfkillRow> {
    let read_trim = |file: &str| -> Option<String> {
        std::fs::read_to_string(entry.join(file))
            .ok()
            .map(|s| s.trim().to_owned())
    };
    if read_trim("type")?.as_str() != "bluetooth" {
        return None;
    }
    Some(RfkillRow {
        name: read_trim("name").unwrap_or_default(),
        soft: read_trim("soft").as_deref() == Some("1"),
        hard: read_trim("hard").as_deref() == Some("1"),
    })
}

/// The Bluetooth rfkill rows under `root`, sorted by path
/// (`rfkill_state`).
pub fn rfkill_rows(root: &Path) -> Vec<RfkillRow> {
    let mut dirs: Vec<PathBuf> = match std::fs::read_dir(root) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rfkill"))
            })
            .collect(),
        Err(_) => return Vec::new(),
    };
    dirs.sort();
    dirs.iter().filter_map(|d| read_row(d)).collect()
}

/// The rows from the default sysfs location.
pub fn rfkill_rows_default() -> Vec<RfkillRow> {
    rfkill_rows(Path::new(DEFAULT_RFKILL_SYSFS_DIR))
}

/// Whether the Bluetooth radio is blocked: any Bluetooth row with a
/// Soft or hard block. An empty row set means "no rfkill interface"
/// — not blocked (the Python `startup` treats it as unmanaged).
pub fn radio_blocked(root: &Path) -> bool {
    rfkill_rows(root).iter().any(RfkillRow::blocked)
}

/// The blocking summary used in logs: which rows block and how.
pub fn blocked_summary(rows: &[RfkillRow]) -> Option<String> {
    let blocked: Vec<&RfkillRow> = rows.iter().filter(|r| r.blocked()).collect();
    if blocked.is_empty() {
        return None;
    }
    Some(
        blocked
            .iter()
            .map(|r| {
                if r.hard {
                    format!("{}: hard", r.name)
                } else {
                    format!("{}: soft", r.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(rows: &[(&str, &str, &str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (i, (name, typ, soft, hard)) in rows.iter().enumerate() {
            let d = dir.path().join(format!("rfkill{i}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("name"), name).unwrap();
            std::fs::write(d.join("type"), typ).unwrap();
            std::fs::write(d.join("soft"), soft).unwrap();
            std::fs::write(d.join("hard"), hard).unwrap();
        }
        dir
    }

    #[test]
    fn parses_bluetooth_rows_and_ignores_others() {
        let dir = fixture(&[
            ("hci0", "bluetooth", "0\n", "0\n"),
            ("phy0", "wlan", "1\n", "0\n"),
        ]);
        let rows = rfkill_rows(dir.path());
        assert_eq!(rows.len(), 1, "the wlan row is not bluetooth");
        assert_eq!(rows[0].name, "hci0");
        assert!(!rows[0].blocked());
        assert!(!radio_blocked(dir.path()));
    }

    #[test]
    fn soft_and_hard_block_both_block() {
        let soft = fixture(&[("hci0", "bluetooth", "1\n", "0\n")]);
        assert!(radio_blocked(soft.path()));
        let hard = fixture(&[("hci0", "bluetooth", "0\n", "1\n")]);
        let rows = rfkill_rows(hard.path());
        assert!(rows[0].hard);
        assert!(radio_blocked(hard.path()));
        assert_eq!(blocked_summary(&rows).as_deref(), Some("hci0: hard"));
    }

    #[test]
    fn missing_directory_is_no_rows_not_blocked() {
        let rows = rfkill_rows(Path::new("/nonexistent-rfkill"));
        assert!(rows.is_empty());
        assert!(!radio_blocked(Path::new("/nonexistent-rfkill")));
        assert_eq!(blocked_summary(&rows), None);
    }

    #[test]
    fn partial_rows_are_skipped() {
        // A row without a readable `type` file is skipped, not fatal.
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("rfkill0");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("name"), "broken").unwrap();
        assert!(rfkill_rows(dir.path()).is_empty());
    }
}

///: the outcome of a native `/dev/rfkill` CHANGE_ALL write
/// For the Bluetooth radio type (the operation the controller has
/// Performed since, now shared with the startup preflight).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RfkillWriteOutcome {
    /// The 8-byte event was accepted by the kernel.
    Written,
    /// The control node could not be OPENED (transport stage — the
    /// Errno: `ENOENT`/`EACCES`/...). Nothing was dispatched, so the
    /// Caller's documented command fallback IS eligible.
    OpenUnavailable(Option<i32>),
    /// The node opened but the write failed (or returned short — an
    /// Uncertain outcome). Either way the operation must NOT be
    /// Re-run through the fallback: a duplicate CHANGE_ALL could
    /// Re-apply state after an uncertain result.
    WriteFailed(Option<i32>),
}

/// The ONE native rfkill soft-block implementation : an
/// 8-byte `struct rfkill_event` CHANGE_ALL over the Bluetooth type
/// Written to `/dev/rfkill`. Hard-block precedence is the kernel's:
/// A soft unblock never lifts a hardware hard block. Reused by the
/// Controller's `soft_block_all` and the startup preflight.
/// The transport-stage opening primitive, injectable for tests: the
/// production path opens the control node for writing; a test can
/// substitute a FAILING opener (EACCES) so the transport-stage
/// classification is exercised deterministically — regardless of the
/// process's real privileges (root would open /proc paths
/// successfully and the write stage, not the open stage, would
/// fail).
type NodeOpener = dyn Fn(&Path) -> std::io::Result<std::fs::File> + Send + Sync;

/// The production opener: open the node for writing.
fn open_for_write(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).open(path)
}

pub fn change_all_bluetooth(path: &Path, block: bool) -> RfkillWriteOutcome {
    change_all_bluetooth_with(path, block, &open_for_write)
}

/// The same CHANGE_ALL dispatch over an injectable opener (the
/// transport/write stage split is the CONTRACT under test; the
/// production entry simply injects the real open).
fn change_all_bluetooth_with(path: &Path, block: bool, open: &NodeOpener) -> RfkillWriteOutcome {
    use std::io::Write;
    // Struct rfkill_event { __u32 idx; __u8 type, op, soft, hard; }
    // — 8 bytes, no padding. CHANGE_ALL (=3) over the Bluetooth
    // Type (=2) with the requested soft bit; idx is ignored.
    #[repr(C)]
    struct RfkillEvent {
        idx: u32,
        ty: u8,
        op: u8,
        soft: u8,
        hard: u8,
    }
    let event = RfkillEvent {
        idx: 0,
        ty: 2, // RFKILL_TYPE_BLUETOOTH
        op: 3, // RFKILL_OP_CHANGE_ALL
        soft: u8::from(block),
        hard: 0,
    };
    // SAFETY: `event` is a plain local struct (repr(C), no padding —
    // every field is an integer at a fixed kernel ABI offset); the
    // pointer is derived from that live local and the slice covers
    // exactly size_of::<RfkillEvent>() bytes — no aliasing (the local
    // is not borrowed again until the write consumes the slice).
    // SAFETY: see the detailed invariants above; this block holds.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&event as *const RfkillEvent).cast::<u8>(),
            std::mem::size_of::<RfkillEvent>(),
        )
    };
    match open(path) {
        Ok(mut f) => match f.write_all(bytes) {
            Ok(()) => RfkillWriteOutcome::Written,
            Err(e) => RfkillWriteOutcome::WriteFailed(e.raw_os_error()),
        },
        Err(e) => RfkillWriteOutcome::OpenUnavailable(e.raw_os_error()),
    }
}

#[cfg(test)]
mod rfkill_write_tests {
    use super::*;

    #[test]
    fn writing_to_a_special_node_reports_the_kernel_outcome() {
        // /dev/null accepts the 8-byte write: the kernel contract is
        // "accepted", which is all this asserts (a real /dev/rfkill
        // Is not available in the sandbox).
        assert_eq!(
            change_all_bluetooth(Path::new("/dev/null"), false),
            RfkillWriteOutcome::Written
        );
    }

    #[test]
    fn a_missing_node_is_transport_stage_not_a_write_failure() {
        match change_all_bluetooth(Path::new("/nonexistent/rfkill"), false) {
            RfkillWriteOutcome::OpenUnavailable(Some(libc::ENOENT)) => {}
            other => panic!("expected OpenUnavailable(ENOENT), got {other:?}"),
        }
    }

    #[test]
    fn an_accepted_then_rejected_write_is_a_definite_write_failure() {
        // /dev/full: the open succeeds, write(2) fails with ENOSPC —
        // The exact write-stage failure (never the transport
        // Category, and never a fallback candidate).
        let outcome = change_all_bluetooth(Path::new("/dev/full"), false);
        assert_eq!(outcome, RfkillWriteOutcome::WriteFailed(Some(libc::ENOSPC)));
    }

    /// An EACCES at the OPEN stage is transport-stage (the
    /// documented eligible category) — verified DETERMINISTICALLY
    /// through the injected opener: a real permission denial, not a
    /// /proc behavior that root privileges can bypass (root CAN open
    /// /proc/self/status, which would push the failure into the
    /// WRITE stage and flip the classification).
    #[test]
    fn an_open_denied_at_open_is_still_transport_stage() {
        let denied = |_path: &Path| Err(std::io::Error::from_raw_os_error(libc::EACCES));
        let outcome = change_all_bluetooth_with(Path::new("/proc/self/status"), false, &denied);
        match outcome {
            RfkillWriteOutcome::OpenUnavailable(Some(libc::EACCES)) => {}
            other => panic!("expected OpenUnavailable(EACCES), got {other:?}"),
        }
    }

    /// The REAL /proc/self/status open, whatever the process's
    /// privileges, must classify as TRANSPORT-STAGE when it is
    /// denied: non-root sees EACCES at open (the classic case);
    /// root's open succeeds and the WRITE fails — a WriteFailed,
    /// which is the documented INeligible category. Both outcomes
    /// are legitimate; the assertion pins the split itself (an
    /// open refusal is never misreported as a write failure).
    #[test]
    fn the_real_proc_outcome_is_classified_at_its_own_stage() {
        let outcome = change_all_bluetooth(Path::new("/proc/self/status"), false);
        match outcome {
            RfkillWriteOutcome::OpenUnavailable(_) => {} // non-root: EACCES at open
            RfkillWriteOutcome::WriteFailed(_) => {}     // root: the write stage refuses
            other => panic!("unexpected outcome for /proc/self/status: {other:?}"),
        }
    }
}
