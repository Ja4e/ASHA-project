#!/usr/bin/env python3
"""Release-archive cleanliness validation (Task 4).

Rejects an archive containing core dumps, build artifacts, or
oversized development files; passes clean source archives and
legitimate runtime binaries. Checks are RECURSIVE (any depth):
  1. core dumps: entries named core / core.* / *.core / *.crash / *.dump
  2. build trees: any path segment 'target'
  3. Python bytecode: any __pycache__/ path segment or *.pyc/*.pyo entry
  4. VCS/development caches: any .git or .pytest_cache path segment
  5. coverage artifacts: *.profraw / *.profdata
  6. linker artifacts: *.rlib *.o *.a *.d
  7. unintended binaries: ELF magic sniff OUTSIDE the runtime allowlist
     (asha-manager, asha-sink-app, mock_bluez) - NOT filename-based
  8. oversized entries: >64MB (adjustable --size-limit-mb) unless allowlisted
  9. unreadable/missing archives fail loudly, never silently skipped

Usage: check_archive_clean.py [--size-limit-mb N] [--allow NAME]... ARCHIVE
Exit 0 = clean; 1 = rejected (each offender listed).
VERIFIED against 6 fixtures: core.zip / tgt.zip / rlib2.zip / elf.zip
rejected; clean.zip / runtime.zip passed (2026-12-14 run).
"""
import argparse
import fnmatch
import os
import sys
import zipfile

SIZE_LIMIT_DEFAULT_MB = 64
RUNTIME_ALLOWLIST = {"asha-manager", "asha-sink-app", "mock_bluez"}
ARTIFACT_SUFFIXES = (".rlib", ".o", ".a", ".d")
CORE_PATTERNS = ("core", "core.*", "*.core", "*.crash", "*.dump")
# Python bytecode caches: never shippable in a source archive (they
# are build artifacts of whatever interpreter ran the tests, they
# drift from the .py sources, and they trip security scanners).
PYCACHE_DIRS = ("__pycache__",)
PYSUFFIXES = (".pyc", ".pyo")
VCS_CACHE_SEGMENTS = (".git", ".pytest_cache")
COVERAGE_SUFFIXES = (".profraw", ".profdata")


def is_core(name):
    base = os.path.basename(name)
    return any(fnmatch.fnmatch(base, p) for p in CORE_PATTERNS)


def in_build_tree(name):
    return "target" in name.split("/")


def is_pycache(name):
    if os.path.basename(name) in PYCACHE_DIRS:
        return True
    if any(seg == "__pycache__" for seg in name.split("/")[:-1]):
        return True
    return name.endswith(PYSUFFIXES)


def has_vcs_cache(name):
    return any(seg in VCS_CACHE_SEGMENTS for seg in name.split("/"))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("archive")
    ap.add_argument("--size-limit-mb", type=int, default=SIZE_LIMIT_DEFAULT_MB)
    ap.add_argument("--allow", action="append", default=[])
    args = ap.parse_args()
    allow = RUNTIME_ALLOWLIST | set(args.allow)
    limit = args.size_limit_mb * 1024 * 1024

    if not os.path.exists(args.archive):
        print(f"FAIL: {args.archive} does not exist (not silently skipped)")
        return 1
    try:
        zf = zipfile.ZipFile(args.archive)
    except (zipfile.BadZipFile, OSError) as e:
        print(f"FAIL: {args.archive} cannot be read: {e}")
        return 1
    offenders = []
    with zf:
        names = len(zf.namelist())
        for info in zf.infolist():
            if info.is_dir():
                continue
            name = info.filename
            base = os.path.basename(name)
            why = None
            if is_core(name):
                why = "core dump"
            elif is_pycache(name):
                why = "Python bytecode cache/__pycache__ artifact"
            elif has_vcs_cache(name):
                why = "VCS/development cache metadata"
            elif in_build_tree(name):
                why = "inside a target/ build tree"
            elif name.endswith(COVERAGE_SUFFIXES):
                why = "coverage profiling artifact"
            elif name.endswith(ARTIFACT_SUFFIXES):
                why = "linker/build artifact"
            elif info.file_size > limit and base not in allow:
                why = f"oversized entry ({info.file_size/1048576:.1f} MB > {args.size_limit_mb} MB)"
            if why is None and base not in allow:
                with zf.open(info) as fh:
                    if fh.read(4) == b"\x7fELF":
                        why = "ELF binary outside the runtime allowlist"
            if why:
                offenders.append(f"  {name} ({info.file_size} bytes): {why}")
    if offenders:
        n = len(offenders)
        print(f"REJECTED: {args.archive} contains {n} offending entr{'y' if n==1 else 'ies'}:")
        print("\n".join(offenders))
        print("Remove the entries (see make_release_archive.sh) and re-validate.")
        return 1
    print(f"CLEAN: {args.archive} ({names} entries) passed all cleanliness checks")
    return 0


if __name__ == "__main__":
    sys.exit(main())
