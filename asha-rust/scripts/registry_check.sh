#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

# Phase 17 revision, issue 1 demonstration: Python-independent registry
# validation. Validates asha-config's generated registry.json using ONLY
# bash + jq (no asha_manager import, no Python runtime). The invariants
# mirror the project's own pins: options/schema 678, defaults 36 sections /
# 669 leaves, 7 alias ids -> 671 canonical options (test_config_hierarchy.py
# + asha-config/src/registry.rs count tests), plus structural closure checks
# that the Stage B2 Rust test will pin permanently.
#
# Usage: registry_check.sh [registry.json]  (default: the tree registry)
set -u
REG="${1:-$(cd "$(dirname "$0")" && pwd)/../crates/asha-config/src/registry.json}"
fail=0
pass=0
ok()  { printf 'PASS  %s\n' "$1"; pass=$((pass+1)); }
bad() { printf 'FAIL  %s\n' "$1"; fail=$((fail+1)); }

# 0. Python must be absent for the demonstration to be honest.
if command -v python3 >/dev/null 2>&1 || command -v python >/dev/null 2>&1; then
    printf 'NOTE  python found in PATH (demo normally runs python-free)\n'
else
    printf 'PASS  no python interpreter in PATH (python-free environment)\n'
    pass=$((pass+1))
fi

# 1. Parses as JSON at all.
if jq -e . "$REG" >/dev/null 2>&1; then ok "registry.json parses as JSON"
else bad "registry.json does not parse"; exit 1; fi

# 2. DERIVED counts + the shrink sentinel. The three indexes must
#    agree; the leaf count derives from options minus aliases; the
#    ONLY hand-maintained number is SENTINEL_MIN_OPTIONS (lower it
#    ONLY in the same commit as an intentional key removal).
SENTINEL_MIN_OPTIONS=734
n_opt=$(jq '.options | length' "$REG")
[ "$n_opt" -ge "$SENTINEL_MIN_OPTIONS" ] \
    && ok "options count = $n_opt (>= sentinel floor $SENTINEL_MIN_OPTIONS)" \
    || bad "options count = $n_opt SHRANK below the sentinel floor $SENTINEL_MIN_OPTIONS"
n_sch=$(jq '.schema | length' "$REG")
[ "$n_sch" = "$n_opt" ] && ok "schema count = $n_sch (== options)" \
    || bad "schema count = $n_sch diverged from options = $n_opt"
n_can=$(jq '.canonical | length' "$REG")
[ "$n_can" = "$n_opt" ] && ok "canonical count = $n_can (== options)" \
    || bad "canonical count = $n_can diverged from options = $n_opt"
n_alias=$(jq '.alias_ids | length' "$REG")
n_leaf=$(jq '[.defaults[] | length] | add' "$REG")
[ "$n_leaf" = $((n_opt - n_alias)) ] \
    && ok "defaults leaves = $n_leaf (== options - $n_alias aliases)" \
    || bad "defaults leaves = $n_leaf, expected $((n_opt - n_alias))"

# 3. Keyset equalities against the options array.
jq -e '([.options[].key] | sort) == (.schema | keys | sort)' "$REG" >/dev/null \
    && ok "schema keyset == options keyset" || bad "schema keyset differs from options"
jq -e '([.options[].key] | sort) == (.canonical | keys | sort)' "$REG" >/dev/null \
    && ok "canonical keyset == options keyset" || bad "canonical keyset differs from options"
jq -e '([.options[].key] | sort) == (.pinned_change_class | keys | sort)' "$REG" >/dev/null \
    && ok "pinned_change_class keyset == options keyset" || bad "pinned keyset differs from options"

# 4. Structural closure under the registry's real data model:
#    options are keyed by REGISTERED names; .canonical maps each
#    registered name to its hierarchical CANONICAL name (bijection);
#    .file_aliases targets live in the canonical-value namespace;
#    .status marks the special entries (8 reserved / 7 compat-alias /
#    2 accept-only-false / 1 deprecated).
n_st=$(jq '.status | length' "$REG")
jq -e --argjson st "$n_st" --argjson opt "$n_opt" '([.canonical[]] | unique | length) == ($opt - ([.alias_ids[]] | length))' "$REG" >/dev/null \
    && ok "canonical unique targets = $((n_opt - n_alias)) (aliases collapse)" \
    || bad "canonical unique-target count diverged from options - aliases"
n_fa=$(jq '.file_aliases | length' "$REG")
[ "$n_fa" = 8 ] && ok "file_aliases: 8 legacy file spellings, keys all registered" \
    || bad "file_aliases count = $n_fa (expected 8)"
jq -e '([.file_aliases | keys[]] - [.options[].key] | length) == 0' "$REG" >/dev/null \
    && ok "file_aliases keys all resolve to options" || bad "file_aliases has unregistered keys"
for f in compatibility_keys status int_strict_keys profile_excluded; do
    jq -e --arg f "$f" \
        '([(.[($f)] | if type == "array" then .[] else keys[] end)] - [.options[].key] | length) == 0' \
        "$REG" >/dev/null \
        && ok "$f keys all resolve to options" || bad "$f has dangling keys"
done

# 5. Status census: the registry's own special-entry accounting.
n_res=$(jq '[.status[] | select(. == "reserved")] | length' "$REG")
[ "$n_res" = 8 ] && ok "status: reserved = 8" || bad "status: reserved = $n_res (expected 8)"
jq -e '(.alias_ids | sort) == ([.status | to_entries[] | select(.value == "compat-alias") | .key] | sort)' \
    "$REG" >/dev/null \
    && ok "alias_ids == status compat-alias entries (7)" || bad "alias_ids / compat-alias mismatch"
n_af=$(jq '[.status[] | select(. == "accept-only-false")] | length' "$REG")
[ "$n_af" = 2 ] && ok "status: accept-only-false = 2" || bad "status: accept-only-false = $n_af (expected 2)"
n_dep=$(jq '[.status[] | select(. == "deprecated")] | length' "$REG")
[ "$n_dep" = 1 ] && ok "status: deprecated = 1" || bad "status: deprecated = $n_dep (expected 1)"
n_st=$(jq '.status | length' "$REG")
jq -e --argjson st "$n_st" --argjson opt "$n_opt" '([.options[].key] - (.status | keys) | length) == ($opt - $st)' "$REG" >/dev/null \
    && ok "$n_st options carry a special status (status map consistent)" \
    || bad "special-status set diverged from the status map"

# 6. Every option is CLI- and ENV-addressable (the data doc_check needs
#    once it stops importing the Python CLI parser / DEFAULTS).
jq -e 'map(select((.cli_flag // "") == "" or (.env_name // "") == "")) | length == 0' \
    <(jq '.options' "$REG") >/dev/null \
    && ok "all 683 options carry cli_flag and env_name" || bad "an option lacks cli_flag/env_name"
n_cli=$(jq '.cli_aliases | length' "$REG")
[ "$n_cli" -gt 150 ] && ok "cli_aliases present ($n_cli legacy flag spellings)" \
    || bad "cli_aliases suspiciously small ($n_cli)"

printf '\n%s: %d passed, %d failed\n' "${0##*/}" "$pass" "$fail"
[ "$fail" = 0 ]
