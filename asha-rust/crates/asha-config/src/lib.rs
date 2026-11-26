// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Configuration registry, compatibility keymap, tiered loader and schema
//! validator — the behavioral port of `asha_manager.config`.
//!
//! # Compatibility contract
//!
//! The registry tables (defaults, canonical hierarchical names, aliases,
//! CLI/ENV spellings, schema rules) are **generated from the live Python
//! registry** by `scripts/extract_registry.py` and embedded as
//! `registry.json`; they are identical by construction, not re-typed.
//! Existing user configuration files, environment variables and CLI flags
//! keep working unchanged.
//!
//! # Precedence
//!
//! `ENV > CLI > installed JSON > hardware profile > defaults`, or
//! `CLI > ENV ...` when `ENV.CLI_OVER_ENV` is enabled (the switch itself
//! always resolves `ENV > CLI` — a setting cannot select its own
//! precedence). Within one tier the canonical hierarchical spelling wins
//! over the registered id and its older aliases
//! ([`keymap::spellings`] order).

pub mod keymap;
pub mod loader;
pub mod registry;
pub mod resolver;
pub mod validator;
pub mod value;

pub use loader::{ConfigLoader, EnvLookup};
pub use registry::{ConfigOption, Registry, SchemaRule, TypeHint};
pub use resolver::ConfigResolver;
pub use value::ConfigValue;
