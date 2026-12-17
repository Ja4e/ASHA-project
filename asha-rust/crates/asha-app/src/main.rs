// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ASHA Manager application binary — the Rust-native entry point
//!. `python -m asha_manager` is the legacy entry; this
//! Binary owns production bootstrap, CLI parsing, configuration,
//! Logging, runtime coordination, process orchestration and shutdown
//! Without Python.

use std::process::ExitCode;

use asha_app::app::{Application, BootstrapFailure, RunOutcome};
use asha_app::cli::{Cli, CliError};

fn main() -> ExitCode {
    // Follow-up: block the termination signal set BEFORE any
    // Thread spawns — every thread inherits the block, so SIGINT/
    // SIGTERM/SIGHUP pend for the signalfd watcher instead of racing
    // Default dispositions. run falls back to the legacy
    // Libc::signal handlers when this (or the watcher) cannot start.
    let _ = asha_app::app::signal_watcher::block_shutdown_signals();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // The argparse `version` action: --version/-V prints and exits 0
    // BEFORE any parsing or configuration work (the CI smoke check
    // runs exactly this). The version is the workspace package's
    // (0.0.1 — the project's first numbered state).
    if argv.iter().any(|a| a == "--version" || a == "-V") {
        println!("asha-manager {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let cli = Cli::new();
    let args = match cli.parse(argv) {
        Ok(a) => a,
        Err(CliError(msg)) if msg == "__help__" => {
            print!("{}", cli.help());
            return ExitCode::SUCCESS;
        }
        Err(CliError(msg)) if msg == "__help_advanced__" => {
            print!("{}", cli.help_advanced());
            return ExitCode::SUCCESS;
        }
        Err(CliError(msg)) => {
            eprintln!("usage: asha-manager [options]");
            eprintln!("asha-manager: error: {msg}");
            return ExitCode::from(asha_app::app::exit_code_lock_failed() as u8);
        }
    };

    // The read-only diagnostic dump (Task 5): collected and printed
    // BEFORE any bootstrap stage — no lock taken, no bus connection,
    // no Bluetooth/PipeWire/ASHA state touched. --diagnose prints the
    // human-readable report, --diagnose-json the machine-readable one;
    // the two flags combine (JSON wins).
    let diag = args
        .get("diagnose")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let diag_json = args
        .get("diagnose_json")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if diag || diag_json {
        let d = asha_app::diagnose::Diagnostics::collect_with_cli(args.as_map());
        if diag_json {
            match serde_json::to_string_pretty(&d.to_json()) {
                Ok(rendered) => println!("{rendered}"),
                Err(e) => {
                    eprintln!("asha-manager: could not render diagnostics JSON: {e}");
                    return ExitCode::from(1);
                }
            }
        } else {
            print!("{}", d.render());
        }
        return ExitCode::SUCCESS;
    }

    // Differential-test hook: dump the parsed argument map exactly as
    // The loader receives it and exit (never a production path). Runs
    // BEFORE the __main__ guard: the dump is the parser-only view the
    // Differential test compares against Python's parse_args.
    if std::env::var_os("ASHA_CLI_DUMP").is_some() {
        let mut map: std::collections::BTreeMap<String, serde_json::Value> =
            args.as_map().clone().into_iter().collect();
        map.insert(
            "__argv__".into(),
            serde_json::json!(std::env::args().skip(1).collect::<Vec<_>>()),
        );
        match serde_json::to_string_pretty(&map) {
            Ok(rendered) => println!("{rendered}"),
            Err(e) => {
                eprintln!("asha-manager: could not render CLI dump JSON: {e}");
                return ExitCode::from(1);
            }
        }
        return ExitCode::SUCCESS;
    }

    // Cli.py's __main__ guard placement: after parse_args, before the
    // Application is constructed.
    if let Err(CliError(msg)) = asha_app::cli::validate(&args) {
        eprintln!("usage: asha-manager [options]");
        eprintln!("asha-manager: error: {msg}");
        return ExitCode::from(asha_app::app::exit_code_lock_failed() as u8);
    }

    let application = match Application::bootstrap(args.as_map()) {
        Ok(a) => a,
        Err(BootstrapFailure::Config(code, message)) => {
            eprintln!("{message}");
            return ExitCode::from(code.clamp(1, 255) as u8);
        }
        Err(BootstrapFailure::Startup(message)) => {
            eprintln!("Startup failed: {message}");
            return ExitCode::from(asha_app::app::EXIT_STARTUP_FAILED as u8);
        }
    };

    match application.run() {
        RunOutcome::Success => ExitCode::SUCCESS,
        RunOutcome::LockFailed => ExitCode::from(asha_app::app::exit_code_lock_failed() as u8),
        RunOutcome::StartupFailed(_) => ExitCode::from(asha_app::app::EXIT_STARTUP_FAILED as u8),
    }
}
