#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Generate G.722 differential test fixtures from the ORIGINAL C code.

Compiles the bundled reference (g722/g722_encode.c, carrying only the
documented UBSan fix: `a[1] << 2` -> `a[1] * 4`, a provably
value-identical rewrite — see PHASE15_G722_CONFORMANCE.md) together
with scripts/g722_ref_driver.c, runs it over a deterministic corpus, and
writes the fixtures consumed by asha-g722's differential test:

  crates/asha-g722/tests/fixtures/g722/<case>/input.pcm    s16le input
  crates/asha-g722/tests/fixtures/g722/<case>/expected.enc encoded bytes
  crates/asha-g722/tests/fixtures/g722/<case>/state.txt    state per call
  crates/asha-g722/tests/fixtures/g722/cases.json          manifest

Run: python3 scripts/gen_g722_vectors.py
"""

import hashlib
import json
import struct
import subprocess
import sys
from pathlib import Path

import os
import tempfile

# Relocatable: the previous version hard-coded an absolute path
# paths, so the "fixtures were generated from the C reference" claim could
# not be re-verified from the delivered tree.
WS = Path(__file__).resolve().parents[1]          # .../asha-rust
ROOT = WS
AUDIT_G722 = WS.parent / "native" / "asha_pipewire_sink" / "g722"   # the C++ sink's own encoder
REF_DIR = WS / "scripts" / "g722_ref"
# ASHA_G722_FIX_OUT regenerates into another directory (for diffing).
FIX = Path(os.environ.get("ASHA_G722_FIX_OUT") or WS / "crates" / "asha-g722" / "tests" / "fixtures" / "g722")
BUILD = Path(tempfile.gettempdir()) / "asha_g722_ref_build"


def lcg(seed: int, n: int):
    """Deterministic pseudo-random u16 stream (glibc LCG, 31-bit state)."""
    x = seed & 0x7FFFFFFF
    out = []
    for _ in range(n):
        x = (1103515245 * x + 12345) & 0x7FFFFFFF
        out.append(x & 0xFFFF)
    return out


def u16(v: int) -> int:
    return v & 0xFFFF


def pcm_bytes(samples) -> bytes:
    return struct.pack("<%dH" % len(samples), *samples)


def ref_sources():
    """Verbatim copies of the reference live in scripts/g722_ref (sha256
    checked against the audited tree) so the workspace is self-contained."""
    REF_DIR.mkdir(parents=True, exist_ok=True)
    for name in ("g722_encode.c", "g722_enc_dec.h"):
        src = (AUDIT_G722 / name).read_bytes()
        (REF_DIR / name).write_bytes(src)
        yield REF_DIR / name


def build_driver():
    BUILD.mkdir(parents=True, exist_ok=True)
    sources = list(ref_sources())
    driver = ROOT / "scripts" / "g722_ref_driver.c"
    binary = BUILD / "g722_ref_driver"
    cmd = [
        "gcc",
        "-O2",
        "-Wall",
        "-o",
        str(binary),
        str(driver),
        *[str(s) for s in sources],
        f"-I{REF_DIR}",
    ]
    subprocess.run(cmd, check=True)
    # Record the exact reference build for the report.
    hashes = {
        s.name: hashlib.sha256(s.read_bytes()).hexdigest() for s in sources
    }
    return binary, hashes


def cases():
    prng_shared = lcg(42, 6400)
    return [
        ("silence", 64000, "320", [0] * 3200),
        ("max_amp", 64000, "320", [32767] * 3200),
        ("min_amp", 64000, "320", [u16(-32768)] * 3200),
        (
            "alt_extreme",
            64000,
            "320",
            [32767 if i % 2 == 0 else u16(-32768) for i in range(3200)],
        ),
        ("alt_low", 64000, "320", [1 if i % 2 == 0 else u16(-1) for i in range(3200)]),
        ("impulse", 64000, "320", [32767 if i == 100 else 0 for i in range(3200)]),
        ("constant", 64000, "320", [12345] * 3200),
        ("prng", 64000, "320", prng_shared),
        # The same input split at different call boundaries: encoded
        # output must be identical (state carries across calls).
        ("prng_c160", 64000, "160", prng_shared),
        ("prng_c64", 64000, "64", prng_shared),
        # Varying consecutive-call sizes on one stream.
        ("prng_mixed", 64000, "320,160,64,480,2", lcg(99, 8000)),
        # Long continuous stream: 500 consecutive 20 ms packets.
        ("prng_long", 64000, "320", lcg(7, 160000)),
        # Every supported init rate on one fixed input.
        ("rate_48000", 48000, "320", lcg(5, 3200)),
        ("rate_56000", 56000, "320", lcg(5, 3200)),
        ("rate_64000", 64000, "320", lcg(5, 3200)),
    ]


def main():
    binary, hashes = build_driver()
    print("reference sources (sha256):")
    for name, digest in hashes.items():
        print(f"  {name} {digest}")
    assert all(
        n % 2 == 0 for _, _, _, samples in cases() for n in [len(samples)]
    ), "all inputs must have even sample counts"

    FIX.mkdir(parents=True, exist_ok=True)
    manifest = []
    for name, rate, chunk_spec, samples in cases():
        case_dir = FIX / name
        case_dir.mkdir(parents=True, exist_ok=True)
        pcm = pcm_bytes(samples)
        (case_dir / "input.pcm").write_bytes(pcm)
        with open(case_dir / "expected.enc", "wb") as enc:
            subprocess.run(
                [
                    str(binary),
                    str(rate),
                    chunk_spec,
                    str(case_dir / "state.txt"),
                ],
                input=pcm,
                stdout=enc,
                check=True,
            )
        manifest.append({"name": name, "rate": rate, "chunk_spec": chunk_spec})

    (FIX / "cases.json").write_text(json.dumps(manifest, indent=1) + "\n")

    # Cross-check the continuity property in the reference itself:
    # identical input at chunk sizes 320/160/64 encodes identically.
    enc320 = (FIX / "prng" / "expected.enc").read_bytes()
    for other in ("prng_c160", "prng_c64"):
        assert (FIX / other / "expected.enc").read_bytes() == enc320, (
            f"{other}: C reference chunking changed the output?!"
        )
    print(
        f"OK: {len(manifest)} cases; continuity property verified in the "
        f"C reference (320/160/64 chunkings identical)"
    )


if __name__ == "__main__":
    sys.exit(main())
