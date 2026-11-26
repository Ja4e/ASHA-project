# Third-party licenses and notices

What license applies to each part of this repository, and the
obligations that come with it. This file is informational; the legally
binding texts are the license files referenced below.

## Overview

| Component | Location | License |
| --- | --- | --- |
| asha_manager (Rust workspace) | `asha-rust/` | AGPL-3.0-or-later — [LICENSE](../LICENSE) |
| ASHA PipeWire sink (vendored C++) | `native/asha_pipewire_sink/` | this copy AGPL-3.0-or-later; base Unlicense (public domain) — [its LICENSE](../native/asha_pipewire_sink/LICENSE) |
| G.722 encoder reference (C) | `native/asha_pipewire_sink/g722/g722_encode.c`, `asha-rust/scripts/g722_ref/g722_encode.c` | see the notice analysis below |
| Rust dependencies | `Cargo.lock` | their own licenses (not vendored; see below) |

## The vendored C++ sink

`native/asha_pipewire_sink` is a vendored copy of the upstream
[asha_pipewire_sink](https://github.com/thewierdnut/asha_pipewire_sink)
project at commit `41d7a2a7707a861a02eb94bc17516bc0a99a5e43`
(recorded in `VENDORED_COMMIT`; local modifications are documented in
`VENDORED_CHANGES.md`). The upstream base is **Unlicense** (public
domain), compatible with any license including the repository's
AGPL. This vendored copy — including the local modifications
documented in `VENDORED_CHANGES.md` — is distributed by this
repository under AGPL-3.0-or-later (see its LICENSE file, which
preserves the Unlicense text). The upstream project follows the
[ASHA specification](https://source.android.com/docs/core/connect/bluetooth/asha)
published by Google.

## The root license (AGPL-3.0-or-later) and its copyright line

The repository's own code is AGPL-3.0-or-later
([LICENSE](../LICENSE)), with the copyright line **"Copyright (C)
2026 Ja4e"** — the sole author and copyright holder. The earlier
"asha_manager contributors" collective line was replaced at the same
time as the MIT→AGPL relicense (no external contributor ever
asserted a claim, so the relicense is unilateral). Releases
published before the relicense remain available under their original
MIT terms; from the relicense on, distribution is under the GNU AGPL
v3.0 or later, which adds the source-offer obligation for
distributed binaries and the network-interaction clause (see the
LICENSE text for both).

## The G.722 encoder (important — read this before redistributing)

Two copies of `g722_encode.c` exist in the tree (the sink's vendored
copy and the differential-test reference under
`asha-rust/scripts/g722_ref/`), and the Rust implementation
(`asha-rust/crates/asha-g722`) is a byte-exact port of it. The file's
header states:

- **Steve Underwood's contributions (Copyright (C) 2005)** are placed
 by their author **in the public domain** ("I place my own
 contributions to this code in the public domain for the benefit of
 all mankind"). This is the effective license of the SpanDSP
 encoder as bundled here.
- The file is **based on** a single-channel 64 kbps G.722 codec
 **Copyright (c) CMU 1993** (Chengxiang Lu and Alex Hauptmann,
 CMU Computer Science, Speech Group).

**CMU 1993 base-code terms — verified .** The bundled file
carries the CMU copyright attribution but not the CMU notice text. The
terms of the original CMU distribution were located and cross-checked
from three independent sources that reproduce the original notice:

1. The `LICENSE` file of [libg722](https://github.com/sippy/libg722)
 (Sippy Software), which bundles the same Underwood/CMU lineage and
 carries the CMU notice verbatim.
2. A December 2004
 [asterisk-dev mailing-list post](http://lists.digium.com/pipermail/asterisk-dev/2004-December/008111.html)
 quoting the notice from the CMU FTP distribution of the codec.
3. [codec-g722](https://github.com/pschatzmann/codec-g722), another
 independent vendoring carrying the notice inline.

The notice reads:

> The Carnegie Mellon ADPCM program is Copyright (c) 1993 by Carnegie
> Mellon University. Use of this program, for any research or
> commercial purpose, is completely unrestricted. If you make use of
> or redistribute this material, we would appreciate acknowlegement
> of its origin.

I.e. Use and redistribution, including commercially, are unrestricted;
the copyright notice must be maintained (it is — in both bundled
copies), and acknowledgement of the origin is requested. This document
acknowledges it. Under these terms the G.722 sources in this
repository are redistributable with the repository. Residual caveat,
recorded honestly: The original CMU FTP server is no longer reachable,
so the notice is established from the reproductions above rather than
from CMU's primary source; projects that redistribute the same lineage
in major open-source distributions (WebRTC under BSD, FFmpeg under
LGPL) rely on the same header chain.

The porting is documented in `asha-rust/crates/asha-g722/src/lib.rs`
(what was ported, what differs).

## Rust dependencies

The workspace's Rust dependencies are consumed through crates.io and
recorded in `asha-rust/Cargo.lock`; none of their source is vendored
into this repository. A audit read the license of each
external crate from its locally cached archive; the audit
completed the record by verifying **all 171 external crates against
the live crates.io API** (every crate's declared license, cross-checked
with the cached archives' manifests — full table in the phase
evidence). Result:

- **All 171 crates declare a license; every one offers a permissive
 option** (MIT / Apache-2.0 / BSD-3-Clause / ISC / Zlib /
 Unicode-3.0 / Unlicense / LLVM-exception class). **No crate imposes
 a copyleft (GPL-family) obligation.** One crate, `r-efi` 6.0.0,
 declares `MIT OR Apache-2.0 OR LGPL-2.1-or-later` — an OR-expression
 from which the MIT option applies (and it is a UEFI-target crate
 that is not compiled into the Linux binaries anyway).
- **`cookie-factory` 0.3.3 is MIT — the "no license declared"
 finding is corrected.** The published crate's manifest
 (`Cargo.toml` and `Cargo.toml.orig` inside the archive) declares
 `license = "MIT"`, and crates.io's record for 0.3.3 states MIT; the
 upstream repository (rust-bakery/cookie-factory) carries the MIT
 text at `LICENSES/MIT.txt` ("Copyright (c) 2017-2023 Geoffroy
 Couprie"). The earlier "no license" reading came from a stale local
 index-cache snapshot that omits the license field, compounded by a
 packaging quirk: The crate's `include` list names a top-level
 `LICENSE` file that was never packaged (the license text lives at
 `LICENSES/MIT.txt` in the repository). The upstream license is
 therefore established by the manifest declaration, the crates.io
 record and the repository's license text together.
- The 22 platform-specific crates (`windows-*`, `wasm-bindgen`
 family, `wasi`, `hermit-abi`, `r-efi`, `uds_windows`, `bumpalo`)
 and `rustversion` 1.0.23 — left as "verify at release" by —
 are now verified: All MIT or MIT OR Apache-2.0 (wasi adds the
 LLVM-exception option). None is compiled into the Linux binaries
 this project ships.

A release distribution should regenerate the full attribution list
with `cargo license` or `cargo about` from the lockfile.

## Audio assets

`native/asha_pipewire_sink/sounds/` ships one source asset,
`asha_chime.wav`, used by `sounds/make_raw_files.sh` to generate the
sink's raw PCM test fixtures. It is **MIT-licensed, copyright 2026
Ja4e** (see the `sounds/LICENSE` file next to it) and was synthesized
entirely within this project — pure additive sine synthesis, no
sampled or third-party audio content. It is fully compatible with
the AGPL tree (a permissive overlay, like the MIT dependency set)
and may be redistributed, modified and reused commercially under the
MIT terms. The former CC BY-NC `ikea.mp3` (Jonathan Coulton) was
removed from the repository; the generated PCM fixtures the tests
consume are unchanged in role.

## Practical obligations when redistributing

1. Keep the root `LICENSE` (AGPL-3.0-or-later) with the workspace,
 and honor its source-offer obligation when distributing binaries
 (the exact corresponding source must be offered to recipients).
2. Keep `native/asha_pipewire_sink/LICENSE` (Unlicense) and the
 `VENDORED_COMMIT` / `VENDORED_CHANGES.md` records with the vendored
 sink.
3. Keep the `g722_encode.c` copyright headers (both copies) — they
 carry the public-domain dedication and the CMU attribution, and the
 CMU notice requires the copyright notices to be maintained.
4. Keep this file's CMU notice quotation (above) — it is the
 acknowledgement of origin the CMU notice requests.
5. Keep `sounds/LICENSE` with `sounds/asha_chime.wav` (MIT — the
 notice-preserving condition of the MIT license; the asset is
 otherwise unrestricted, including commercial reuse).
