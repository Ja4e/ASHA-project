// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Thread-role classification (`snapshot.py`'s portable policy half).
//!
//! The full `snapshot.py` also enumerates live threads / asyncio tasks /
//! executor internals — Python-runtime introspection with no std-Rust
//! equivalent (std has no thread enumeration). That diagnostic half maps
//! to tokio runtime metrics in the application crate; the classifier
//! policy itself is ported here because it is pure logic with tests.

use std::collections::HashMap;

/// `ThreadRoleSettings`: the immutable classifier policy captured at
/// bootstrap (defaults below are the registered `SNAP.*` defaults).
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadRoleSettings {
    /// Exact name -> role.
    pub role_map: HashMap<String, String>,
    /// Threads whose name starts with this prefix (gatt-seq-<mac>) get
    /// the GATT role.
    pub gatt_seq_prefix: String,
    pub gatt_seq_role: String,
    pub pool_executor_prefix: String,
    pub pool_executor_role: String,
    pub empty_name_role: String,
    pub unclassified_role: String,
}

impl Default for ThreadRoleSettings {
    fn default() -> Self {
        let mut role_map = HashMap::new();
        role_map.insert("MainThread".to_string(), "main".to_string());
        role_map.insert("health-monitor".to_string(), "health".to_string());
        role_map.insert("bluetooth-monitor".to_string(), "bluetooth".to_string());
        role_map.insert("asha-monitor".to_string(), "asha".to_string());
        Self {
            role_map,
            gatt_seq_prefix: "gatt-seq-".to_string(),
            gatt_seq_role: "gatt".to_string(),
            pool_executor_prefix: "ThreadPoolExecutor-".to_string(),
            pool_executor_role: "pool".to_string(),
            empty_name_role: "unnamed".to_string(),
            unclassified_role: "unclassified".to_string(),
        }
    }
}

/// The published policy: one immutable classifier for all rows, replaced
/// only by explicit reconfiguration.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadRolePolicy {
    settings: ThreadRoleSettings,
}

impl Default for ThreadRolePolicy {
    fn default() -> Self {
        Self::new(ThreadRoleSettings::default())
    }
}

impl ThreadRolePolicy {
    pub fn new(settings: ThreadRoleSettings) -> Self {
        Self { settings }
    }

    /// Best-effort diagnostic label; exact name wins, then the GATT
    /// prefix, then the pool prefix.
    pub fn thread_role(&self, name: &str) -> &str {
        if name.is_empty() {
            return &self.settings.empty_name_role;
        }
        if let Some(role) = self.settings.role_map.get(name) {
            return role;
        }
        if name.starts_with(&self.settings.gatt_seq_prefix) {
            return &self.settings.gatt_seq_role;
        }
        if name.starts_with(&self.settings.pool_executor_prefix) {
            return &self.settings.pool_executor_role;
        }
        &self.settings.unclassified_role
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_name_wins_then_prefixes_then_unclassified() {
        let policy = ThreadRolePolicy::default();
        assert_eq!(policy.thread_role("MainThread"), "main");
        assert_eq!(policy.thread_role("gatt-seq-AA:BB"), "gatt");
        assert_eq!(policy.thread_role("gatt-seq-"), "gatt");
        assert_eq!(policy.thread_role("ThreadPoolExecutor-0_1"), "pool");
        assert_eq!(policy.thread_role("tokio-runtime-worker"), "unclassified");
        assert_eq!(policy.thread_role(""), "unnamed");
    }

    #[test]
    fn policy_is_immutable_per_snapshot() {
        let mut settings = ThreadRoleSettings::default();
        settings
            .role_map
            .insert("custom".to_string(), "mine".to_string());
        let policy = ThreadRolePolicy::new(settings);
        assert_eq!(policy.thread_role("custom"), "mine");
        // Reconfiguration builds a NEW policy; the old one keeps its rows.
        let other = ThreadRolePolicy::default();
        assert_eq!(other.thread_role("custom"), "unclassified");
    }
}
