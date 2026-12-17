// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA Manager application library — the Rust-native application
//! layer stabilized in . The `asha-manager`
//! binary (main.rs) is a thin entry over this library; integration
//! tests import the same code the binary runs.

pub mod app;
pub mod cli;
pub mod config;
pub mod coordinator;
pub mod delays;
pub mod diagnose;
pub mod logging;
pub mod pair_trust;
pub mod persistence;
pub mod ring;
pub mod sink;
pub mod sink_restart;

pub use app::{Application, BootstrapFailure, RunOutcome};
