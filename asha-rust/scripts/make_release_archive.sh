#!/bin/bash
# Build a CLEAN release archive (Task 4): source + docs, then REFUSE
# to publish if the cleanliness validator rejects it. Excludes are
# RECURSIVE (zip -x globs match at any depth).
set -eu
OUT="${1:?usage: make_release_archive.sh <out.zip> [tree-root]}"
ROOT="${2:-.}"
HERE="$(cd "$(dirname "$0")" && pwd)"
CHECK="$HERE/check_archive_clean.py"

# The excludes are PRECISE paths, never broad name patterns: the
# historical `-x "*/original/*"` was meant for local pre-edit backup
# dirs but silently swallowed the REAL source module
# crates/asha-gui/src/original/host_original.rs (the r20 packaging
# defect). Backup dirs must be named uniquely (e.g. *.orig/) and
# excluded by exact suffix; a live source directory is never
# excluded by name alone.
#
# Every exclude has BOTH a root-level and a nested spelling: zip -x
# patterns are matched against the archive path, and `*/.git/*` does
# NOT match the root `.git/` tree when the archive is built from `.`
# (the r20 release-qualification defect). The same applies to root
# `target/`, `core`, and `__pycache__` artifacts.
( cd "$ROOT" && zip -qr "$OUT" . \
    -x ".git/*" -x "*/.git/*" -x ".git" -x "*/.git" \
    -x "target/*" -x "*/target/*" \
    -x "core" -x "*/core" -x "core.*" -x "*/core.*" -x "*.core" -x "*/*.core" \
    -x "*.crash" -x "*/.crash" \
    -x "*.rlib" -x "*.o" -x "*.a" -x "*.d" \
    -x ".cache/*" -x "*/.cache/*" -x ".pytest_cache/*" -x "*/.pytest_cache/*" \
    -x "__pycache__/*" -x "*/__pycache__/*" -x "*.pyc" -x "*.pyo" \
    -x "*.profraw" -x "*.profdata" \
    -x "*.log" -x "*/*.log" \
    -x "dist/*" -x "dist" -x "*/dist/*" -x "*/dist" \
    -x ".flatpak-builder/*" -x ".flatpak-builder" -x "*/.flatpak-builder/*" -x "*/.flatpak-builder" \
    -x "*.deb" -x "*/*.deb" -x "*.rpm" -x "*/*.rpm" \
    -x "*.AppImage" -x "*/*.AppImage" -x "*.snap" -x "*/*.snap" \
    -x "*.mo" -x "*/*.mo" \
    -x "*.orig/*" -x "*.orig" -x "*.rej" -x "*.bak" )

echo "built $OUT ($(du -h "$OUT" | cut -f1)) — validating…"
python3 "$CHECK" "$OUT"
echo "PUBLISH-READY: $OUT"
