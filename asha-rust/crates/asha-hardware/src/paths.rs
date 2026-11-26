// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Path resolution shared by the files this package keeps beside the
//! application configuration.
//!
//! Port of `asha_manager/hardware/paths.py`.

use std::path::{Path, PathBuf};

/// Deterministic location: empty `configured` → `default_name` in the
/// directory of the application configuration file; `~` expands; a
/// relative path is relative to that directory, never the working
/// directory.
pub fn resolve_beside_config(
    configured: &str,
    app_config_path: &str,
    default_name: &str,
) -> PathBuf {
    let base = config_dir(app_config_path);
    if configured.is_empty() {
        return base.join(default_name);
    }
    let expanded = expand_home(configured);
    let path = Path::new(&expanded);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        normalize(&base.join(path))
    }
}

fn config_dir(app_config_path: &str) -> PathBuf {
    let expanded = expand_home(app_config_path);
    let absolute = if Path::new(&expanded).is_absolute() {
        PathBuf::from(&expanded)
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(&expanded)
    };
    absolute
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn expand_home(path: &str) -> String {
    if path == "~" {
        return std::env::var("HOME").unwrap_or_else(|_| path.to_owned());
    }
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) {
            return format!("{home}/{rest}");
        }
    }
    path.to_owned()
}

/// Lexical `.`/`..` normalization (no filesystem access — the file may
/// not exist yet).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        use std::path::Component;
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_configured_uses_the_config_directory() {
        let resolved = resolve_beside_config("", "/etc/app/config.json", "default.json");
        assert_eq!(resolved, PathBuf::from("/etc/app/default.json"));
    }

    #[test]
    fn relative_is_relative_to_the_config_directory_not_cwd() {
        let resolved = resolve_beside_config("sub/x.json", "/etc/app/config.json", "d.json");
        assert_eq!(resolved, PathBuf::from("/etc/app/sub/x.json"));
        let dotted = resolve_beside_config("../x.json", "/etc/app/config.json", "d.json");
        assert_eq!(dotted, PathBuf::from("/etc/x.json"));
    }

    #[test]
    fn absolute_paths_pass_through() {
        let resolved = resolve_beside_config("/var/lib/x.json", "/etc/app/config.json", "d.json");
        assert_eq!(resolved, PathBuf::from("/var/lib/x.json"));
    }
}
