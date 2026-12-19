// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Keep the bundled icon theme next to the built manager binary.
//!
//! A bare `cargo build --release` produces `target/release/asha-manager`
//! outside the installed package layouts (`/usr/share/icons`,
//! AppDir's `usr/share/icons`, ...). Copying `assets/icons` to the
//! profile directory beside the binary lets the runtime search path
//! `<exe_dir>/assets/icons` resolve the window/Alt-Tab icon in that
//! development layout every time, without relying on the caller's
//! working directory.

use std::fs;
use std::path::{Path, PathBuf};

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let icons = manifest_dir.join("../../../assets/icons");
    println!("cargo:rerun-if-changed={}", icons.display());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    // OUT_DIR is <target>/<profile>/build/<crate>-<hash>/out.
    let profile_dir = out_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .unwrap_or_else(|| out_dir.ancestors().nth(3).expect("profile dir"));
    let dest = profile_dir.join("assets/icons");
    copy_tree(&icons, &dest).expect("copy bundled icon theme beside the binary");
}
