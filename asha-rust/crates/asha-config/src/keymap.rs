// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The compatibility keymap: registered ids <-> canonical hierarchical
//! names, spelling resolution order, and canonical-path JSON editing.
//!
//! Port of `config/keymap.py`; the only reader of the generated
//! `CANONICAL` table, exactly as in Python.

use serde_json::{Map, Value};

use crate::registry::REGISTRY;

/// The registry id for either spelling; names the layer does not know are
/// returned unchanged.
pub fn registered_id(name: &str) -> &str {
    if REGISTRY.canonical.contains_key(name) {
        return name;
    }
    primary_id_by_canonical(name).unwrap_or(name)
}

/// The canonical hierarchical name for either spelling (unknown names are
/// returned unchanged).
pub fn canonical_name(name: &str) -> &str {
    REGISTRY.canonical.get(name).map_or(name, |s| s.as_str())
}

fn primary_id_by_canonical(canonical: &str) -> Option<&str> {
    REGISTRY
        .options
        .iter()
        .find(|o| o.canonical_key == canonical && !REGISTRY.alias_ids.contains(&o.key))
        .map(|o| o.key.as_str())
}

pub fn is_registered(name: &str) -> bool {
    REGISTRY.canonical.contains_key(name) || REGISTRY.option(name).is_some()
}

pub fn is_canonical_name(name: &str) -> bool {
    REGISTRY.options.iter().any(|o| o.canonical_key == name)
}

/// Every spelling of one setting, in source-resolution order: canonical
/// hierarchical name, registered id, aliases. Unknown names resolve to
/// themselves.
pub fn spellings(name: &str) -> Vec<String> {
    let rid = registered_id(name);
    if !REGISTRY.canonical.contains_key(rid) {
        return vec![rid.to_string()];
    }
    // SCAN.COMMAND keeps its retained alternate SCAN.ON_CMD.
    if rid == "SCAN.COMMAND" {
        return vec![
            "BLUETOOTH.DISCOVERY.SCAN.COMMAND".to_string(),
            "SCAN.COMMAND".to_string(),
            "SCAN.ON_CMD".to_string(),
        ];
    }
    REGISTRY
        .option(rid)
        .map(|o| o.source_keys.clone())
        .unwrap_or_else(|| vec![rid.to_string()])
}

/// Pinned runtime-edit classification (`live` / `backend_restart` /
/// `session_restart`), or `None` for a name the layer does not know.
pub fn change_class(name: &str) -> Option<&str> {
    REGISTRY
        .pinned_change_class
        .get(registered_id(name))
        .and_then(|v| v.as_str())
}

/// Name the canonical setting(s) behind every registered id in an
/// error/warning text, appending them once, in order of appearance.
/// Text without a registered id, or already carrying the suffix, passes
/// through unchanged.
pub fn rewrite_message(text: &str) -> String {
    if text.contains("[canonical: ") {
        return text.to_string();
    }
    // Longest-registered-id-first matching, mirroring the compiled
    // alternation ordered by descending length with word boundaries
    // (?<![A-Za-z0-9_.]id(?![A-Za-z0-9_]).
    let mut ids: Vec<&String> = REGISTRY
        .canonical
        .iter()
        .filter(|(id, canon)| id.as_str() != canon.as_str())
        .map(|(id, _)| id)
        .collect();
    ids.sort_by_key(|id| std::cmp::Reverse(id.len()));

    let mut seen: Vec<&str> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let mut matched = None;
        for id in &ids {
            let id_chars: Vec<char> = id.chars().collect();
            if i + id_chars.len() <= chars.len() && chars[i..i + id_chars.len()] == id_chars[..] {
                let before_ok = i == 0
                    || !chars[i - 1].is_ascii_alphanumeric()
                        && chars[i - 1] != '_'
                        && chars[i - 1] != '.';
                let end = i + id_chars.len();
                let after_ok =
                    end == chars.len() || !chars[end].is_ascii_alphanumeric() && chars[end] != '_';
                if before_ok && after_ok {
                    matched = Some(*id);
                    break;
                }
            }
        }
        if let Some(id) = matched {
            let canon = REGISTRY.canonical[id].as_str();
            if !seen.contains(&canon) {
                seen.push(canon);
            }
            i += id.chars().count();
        } else {
            i += 1;
        }
    }
    if seen.is_empty() {
        text.to_string()
    } else {
        format!("{text} [canonical: {}]", seen.join(", "))
    }
}

/// The registry defaults as the nested canonical hierarchy (values are the
/// registered defaults; alias ids never own a canonical name).
pub fn canonical_tree() -> Value {
    let mut tree = Map::new();
    for option in &REGISTRY.options {
        if REGISTRY.alias_ids.contains(&option.key) {
            continue;
        }
        let canon = &REGISTRY.canonical[&option.key];
        set_path(&mut tree, canon, option.default.clone());
    }
    Value::Object(tree)
}

/// Set `dotted` in a nested object, creating objects as needed
/// (non-object parents are replaced).
pub fn set_path(document: &mut Map<String, Value>, dotted: &str, value: Value) {
    let parts: Vec<&str> = dotted.split('.').collect();
    let mut node = document;
    for part in &parts[..parts.len() - 1] {
        if !node.get(*part).map(Value::is_object).unwrap_or(false) {
            node.insert(part.to_string(), Value::Object(Map::new()));
        }
        let Some(next) = node.get_mut(*part).and_then(Value::as_object_mut) else {
            return;
        };
        node = next;
    }
    node.insert(parts[parts.len() - 1].to_string(), value);
}

/// Remove a leaf and any parent objects it leaves empty. Returns `true`
/// when something was removed.
pub fn remove_path(document: &mut Map<String, Value>, dotted: &str) -> bool {
    let parts: Vec<&str> = dotted.split('.').collect();
    remove_path_parts(document, &parts)
}

fn remove_path_parts(node: &mut Map<String, Value>, parts: &[&str]) -> bool {
    if parts.len() == 1 {
        return node.remove(parts[0]).is_some();
    }
    let removed = match node.get_mut(parts[0]) {
        Some(Value::Object(child)) => remove_path_parts(child, &parts[1..]),
        _ => return false,
    };
    if removed {
        // Prune this level when the child became an empty object; stop at
        // the first non-empty ancestor (Python: `if parent.get(part) == {}`).
        let child_is_empty = node
            .get(parts[0])
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty);
        if child_is_empty {
            node.remove(parts[0]);
        }
    }
    removed
}

/// Persist one setting into a JSON document at its canonical path,
/// removing the previous spellings of the same setting in the same edit so
/// a saved value can never be shadowed by an older location. Returns the
/// legacy paths that were removed.
pub fn write_canonical(document: &mut Map<String, Value>, name: &str, value: Value) -> Vec<String> {
    let rid = registered_id(name).to_string();
    let canon = canonical_name(&rid).to_string();
    let mut removed = Vec::new();
    set_path(document, &canon, value);
    let mut others = spellings(&rid);
    others.remove(0); // canonical itself
    if let Some(alias) = REGISTRY.file_aliases.get(&rid) {
        others.push(alias.clone());
    }
    for other in others {
        if other != canon && remove_path(document, &other) {
            removed.push(other);
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_spellings_address_the_same_setting() {
        assert_eq!(registered_id("APP.PRIMARY_DEVICES"), "APP.PRIMARY_DEVICES");
        assert_eq!(
            registered_id("APP.SESSION.DEVICES.PRIMARY_DEVICES"),
            "APP.PRIMARY_DEVICES"
        );
        assert_eq!(
            canonical_name("APP.PRIMARY_DEVICES"),
            "APP.SESSION.DEVICES.PRIMARY_DEVICES"
        );
        assert_eq!(canonical_name("UNKNOWN.SETTING"), "UNKNOWN.SETTING");
        assert!(is_registered("APP.PRIMARY_DEVICES"));
        assert!(!is_registered("UNKNOWN.SETTING"));
    }

    #[test]
    fn spellings_order_canonical_first() {
        assert_eq!(
            spellings("APP.PRIMARY_DEVICES"),
            vec![
                "APP.SESSION.DEVICES.PRIMARY_DEVICES".to_string(),
                "APP.PRIMARY_DEVICES".to_string(),
            ]
        );
        // SCAN.COMMAND's retained alternate.
        assert_eq!(
            spellings("SCAN.COMMAND"),
            vec![
                "BLUETOOTH.DISCOVERY.SCAN.COMMAND".to_string(),
                "SCAN.COMMAND".to_string(),
                "SCAN.ON_CMD".to_string(),
            ]
        );
        // Unknown names pass through.
        assert_eq!(spellings("NO.SUCH.KEY"), vec!["NO.SUCH.KEY".to_string()]);
    }

    #[test]
    fn change_class_is_pinned() {
        let class = change_class("APP.PRIMARY_DEVICES");
        assert!(class.is_some());
    }

    #[test]
    fn rewrite_message_appends_canonical_names() {
        // Registered ids that differ from their canonical name get the
        // canonical suffix; ids equal to their canonical name do not.
        let text = "PL.STEP requires integer";
        let rewritten = rewrite_message(text);
        assert_eq!(
            rewritten, "PL.STEP requires integer [canonical: AUDIO.PACKET_LOSS.STEP]",
            "canonical suffix appended for the legacy id"
        );
        // Idempotent when the suffix is already present.
        assert_eq!(rewrite_message(&rewritten), rewritten);
        // Text without registered ids passes through.
        assert_eq!(rewrite_message("plain text"), "plain text");
        // Every registered id differs from its canonical name, so any
        // dotted id in the text is annotated; plain words are not.
        assert_eq!(
            rewrite_message("unregistered words only"),
            "unregistered words only"
        );
    }

    #[test]
    fn canonical_tree_has_registered_defaults() {
        let tree = canonical_tree();
        assert_eq!(
            tree["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
            Value::Array(vec![])
        );
        assert_eq!(tree["AUDIO"]["LATENCY"]["LAT1"], Value::from(34));
    }

    #[test]
    fn write_canonical_replaces_legacy_paths() {
        let mut doc = Map::new();
        set_path(&mut doc, "APP.PRIMARY_DEVICES", Value::from("old"));
        let removed = write_canonical(
            &mut doc,
            "APP.PRIMARY_DEVICES",
            Value::Array(vec![Value::from("left")]),
        );
        assert_eq!(removed, vec!["APP.PRIMARY_DEVICES".to_string()]);
        assert!(doc.get("APP").unwrap().get("PRIMARY_DEVICES").is_none());
        assert_eq!(
            doc["APP"]["SESSION"]["DEVICES"]["PRIMARY_DEVICES"],
            Value::Array(vec![Value::from("left")])
        );
        // Removing the leaf prunes empty parents up to and including the
        // root key (Python remove_path: every parent left {} is deleted).
        assert!(remove_path(&mut doc, "APP.SESSION.DEVICES.PRIMARY_DEVICES"));
        assert!(doc.is_empty(), "pruned to the root: {doc:?}");
    }
}
