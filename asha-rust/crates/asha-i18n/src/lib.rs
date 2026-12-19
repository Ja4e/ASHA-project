// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The gettext (PO/MO) translation tooling — zero dependencies, one
//! purpose: make every user-visible string of ASHA Manager
//! translatable through ordinary `.po` files, without pulling a
//! crate (no `gettext-rs`, no `i18n-embed`): the release binaries
//! stay self-contained (a packaging requirement — AppImage/snap
//! environments vary), and the file formats are small, stable and
//! fully specified.
//!
//! # The formats, deliberately minimal
//!
//! * **PO** (portable object): the translator-facing text file.
//!   `xgettext`-shaped entries — `msgid ""` / `msgid_plural` /
//!   `msgstr[0..]`, `msgid` continuation lines, `#:` source refs and
//!   `#.` translator comments pass through untouched (they are
//!   documentation, not data). This crate parses the subset every
//!   real-world PO uses: quoted strings with `\n` `\"` `\\` `\t`
//!   escapes and line continuations.
//! * **MO** (machine object): the compiled binary form GNU gettext
//!   loads at runtime. Hash tables are optional in the format and
//!   omitted here — both writing and reading use the linear table
//!   (the spec's `n == 0` layout), which every gettext tool also
//!   accepts; lookups in this crate are a HashMap anyway.
//!
//! # Lookup policy (documented, single behavior)
//!
//! `Catalog::lookup` is the whole runtime surface: exact
//! `msgid` → `msgstr` with **no** fuzzy matching, no context (`msgctxt`)
//! in v0.0.1 (the GUI has no colliding strings; adding it later is a
//! compatible addition), and **no fallback chain** — the caller holds
//! the source string as the fallback. A missing translation therefore
//! costs nothing and shows the English original, which is exactly
//! what a half-finished `.po` should do.

use std::collections::HashMap;

// ---------------------------------------------------------------------------
// PO parsing
// ---------------------------------------------------------------------------

/// One PO entry as it round-trips through the tooling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoEntry {
    /// The `#:` source references and `#.` comments, verbatim
    /// (preserved when compiling so `msgunfmt`-style tools still see
    /// provenance).
    pub comments: Vec<String>,
    /// `msgid` — the source string (the lookup key).
    pub msgid: String,
    /// `msgid_plural`, when the entry is plural-aware.
    pub msgid_plural: Option<String>,
    /// The translations: one `msgstr` or the `msgstr[N]` family.
    pub msgstr: Vec<String>,
}

/// Parse a `.po` (or `.pot`) file into entries. Syntax errors are
/// lenient the way gettext tools are: an unterminated quote or a
/// stray line outside an entry ends the entry and parsing resumes at
/// the next `msgid` — a translator's half-saved file never hides the
/// rest of the catalog.
pub fn parse_po(text: &str) -> Vec<PoEntry> {
    let mut out = Vec::new();
    let mut cur: Option<PoEntry> = None;
    // (field being read, buffer of unescaped content so far)
    let mut field: Option<Field> = None;
    let mut buf = String::new();
    // Comment lines that precede their entry's `msgid` (the normal
    // `#:` / `#.` placement) — attached when the entry opens.
    let mut pending_comments: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            // A blank line separates entries: pending comments belong
            // to the NEXT entry, not the finished one.
            flush_field(&mut cur, &mut field, &mut buf);
            finish_entry(&mut cur, &mut out);
            pending_comments.clear();
            continue;
        }
        if line.starts_with('#') {
            // A comment/blank line ends the current string field
            // (continuations are always adjacent) but NOT the entry.
            flush_field(&mut cur, &mut field, &mut buf);
            if line.starts_with("#:") || line.starts_with("#.") {
                pending_comments.push(raw.trim_end().to_string());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("msgid_plural ") {
            flush_field(&mut cur, &mut field, &mut buf);
            field = Some(Field::MsgIdPlural);
            buf.push_str(&unquote(rest));
            continue;
        }
        if let Some(rest) = line.strip_prefix("msgid ") {
            flush_field(&mut cur, &mut field, &mut buf);
            finish_entry(&mut cur, &mut out);
            cur = Some(PoEntry {
                comments: std::mem::take(&mut pending_comments),
                ..PoEntry::default()
            });
            field = Some(Field::MsgId);
            buf.push_str(&unquote(rest));
            continue;
        }
        if let Some(rest) = line.strip_prefix("msgstr") {
            flush_field(&mut cur, &mut field, &mut buf);
            // `msgstr "…"` or `msgstr[2] "…"`: drop the optional
            // `[N]` index, then the rest is a quoted literal.
            let rest = rest.trim_start();
            let rest = rest.strip_prefix('[').map_or(rest, |after| {
                after.split_once(']').map_or(after, |x| x.1).trim_start()
            });
            field = Some(Field::MsgStr);
            buf.push_str(&unquote(rest));
            continue;
        }
        if line.starts_with('"') {
            // A continuation of whichever string field is open.
            // A continuation of whichever string field is open; a
            // stray continuation outside an entry is skipped (lenient).
            if field.is_some() {
                buf.push_str(&unquote(line));
            }
            continue;
        }
        if line == "}" {
            // The obsolete-entry `#}` closer — harmless to see.
            continue;
        }
        // Unknown keyword line: end the current field, keep going.
        flush_field(&mut cur, &mut field, &mut buf);
    }
    flush_field(&mut cur, &mut field, &mut buf);
    finish_entry(&mut cur, &mut out);
    out
}

#[derive(PartialEq, Eq, Clone, Copy)]
#[allow(clippy::enum_variant_names)] // the Msg prefix is the domain vocabulary
enum Field {
    MsgId,
    MsgIdPlural,
    MsgStr,
}

/// Append the buffered field to the open entry and clear it.
fn flush_field(cur: &mut Option<PoEntry>, field: &mut Option<Field>, buf: &mut String) {
    match field.take() {
        Some(Field::MsgId) => {
            if let Some(e) = cur.as_mut() {
                e.msgid = buf.clone();
            }
        }
        Some(Field::MsgIdPlural) => {
            if let Some(e) = cur.as_mut() {
                e.msgid_plural = Some(buf.clone());
            }
        }
        Some(Field::MsgStr) => {
            if let Some(e) = cur.as_mut() {
                e.msgstr.push(buf.clone());
            }
        }
        None => {}
    }
    buf.clear();
}

/// Close the open entry (if it has a msgid) and push it out.
fn finish_entry(cur: &mut Option<PoEntry>, out: &mut Vec<PoEntry>) {
    if let Some(e) = cur.take() {
        if !e.msgid.is_empty() {
            out.push(e);
        }
    }
}

/// Decode one quoted PO string literal (`"…"`, with the surrounding
/// quotes optional on continuation lines) into its content.
fn unquote(s: &str) -> String {
    let s = s.trim();
    let body = s
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(s);
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                // Unknown escape: keep it verbatim (gettext warns the
                // same way instead of failing).
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Render PO string content back to a quoted literal.
#[cfg(test)]
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// MO writing + the catalog
// ---------------------------------------------------------------------------

/// The loaded translation catalog: a flat `msgid → msgstr` map.
///
/// Plural entries are flattened the way GNU gettext's simple users
/// use them: the N=1 form (`msgstr[0]`) is the translation the
/// singular lookup returns. (The GUI and the log funnel have no
/// plural-forms usage in v0.0.1; the parser keeps plural data
/// available for tools.)
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    map: HashMap<String, String>,
}

impl Catalog {
    /// The empty catalog: every lookup falls through to the source
    /// string (the documented fallback).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Compile PO entries into a catalog. Entries with an empty
    /// `msgstr` are SKIPPED (an untranslated entry must not shadow
    /// the English original with an empty string — gettext's exact
    /// behavior for untranslated messages).
    pub fn from_entries(entries: &[PoEntry]) -> Self {
        let mut map = HashMap::new();
        for e in entries {
            let Some(first) = e.msgstr.first() else {
                continue;
            };
            if first.is_empty() {
                continue;
            }
            // A plural entry contributes its [0] form (see doc).
            map.insert(e.msgid.clone(), first.clone());
        }
        Catalog { map }
    }

    /// Parse PO text and compile it in one step.
    pub fn from_po_text(text: &str) -> Self {
        Self::from_entries(&parse_po(text))
    }

    /// Read a `.po` file from disk.
    pub fn from_po_file(path: &std::path::Path) -> std::io::Result<Self> {
        Ok(Self::from_po_text(&std::fs::read_to_string(path)?))
    }

    /// Read a compiled `.mo` file from disk.
    pub fn from_mo_file(path: &std::path::Path) -> std::io::Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_mo_bytes(&bytes).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "not a valid MO file")
        })
    }

    /// Look a source string up. No fuzzy matching, no chain — the
    /// caller's fallback IS the source string.
    pub fn lookup(&self, msgid: &str) -> Option<&str> {
        self.map.get(msgid).map(String::as_str)
    }

    /// Number of translated entries (diagnostics/tests).
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the catalog has any translation at all.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Deserialize the MO binary form. Returns `None` on a magic or
    /// layout mismatch (the caller decides whether that is fatal —
    /// for the GUI it never is: fall back to English).
    pub fn from_mo_bytes(bytes: &[u8]) -> Option<Self> {
        let rd = |o: usize| -> Option<u32> {
            let b = bytes.get(o..o.checked_add(4)?)?;
            Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        if rd(0)? != 0x9504_12de {
            return None;
        }
        let n = rd(8)? as usize;
        let off_orig = rd(12)? as usize;
        let off_trans = rd(16)? as usize;
        let mut map = HashMap::with_capacity(n);
        for i in 0..n {
            let o = off_orig.checked_add(i.checked_mul(8)?)?;
            let len = rd(o)? as usize;
            let pos = rd(o.checked_add(4)?)? as usize;
            let orig = bytes.get(pos..pos.checked_add(len)?)?;
            let t = off_trans.checked_add(i.checked_mul(8)?)?;
            let tlen = rd(t)? as usize;
            let tpos = rd(t.checked_add(4)?)? as usize;
            let trans = bytes.get(tpos..tpos.checked_add(tlen)?)?;
            // The empty-msgid entry carries the header (charset etc.)
            // — skip it as data.
            if orig.is_empty() {
                continue;
            }
            map.insert(
                String::from_utf8_lossy(orig).into_owned(),
                String::from_utf8_lossy(trans).into_owned(),
            );
        }
        Some(Catalog { map })
    }

    /// Serialize to the MO binary form (little-endian, no hash
    /// table). Matches what `msgfmt` accepts and produces.
    pub fn to_mo_bytes(&self) -> Vec<u8> {
        // Sorted for deterministic output (the MO spec's original
        // strings table is conventionally sorted; msgfmt does the
        // same).
        let mut pairs: Vec<(&String, &String)> = self.map.iter().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        let n = pairs.len();
        let mut out = Vec::with_capacity(28 + n * 16);
        out.extend_from_slice(&0x9504_12deu32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // revision
        out.extend_from_slice(&(n as u32).to_le_bytes());
        let table_off = 28u32;
        let orig_off = table_off;
        let trans_off = orig_off + (n as u32) * 8;
        let strings_off = trans_off + (n as u32) * 8;
        out.extend_from_slice(&orig_off.to_le_bytes());
        out.extend_from_slice(&trans_off.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // hash size (0: no table)
        out.extend_from_slice(&0u32.to_le_bytes()); // hash offset
                                                    // The string blob, computed first so the table can point at
                                                    // it. Each string is NUL-terminated (the MO spec).
        let mut blob = Vec::new();
        let mut orig_meta = Vec::with_capacity(n);
        let mut trans_meta = Vec::with_capacity(n);
        for (o, t) in &pairs {
            orig_meta.push((o.len() as u32, blob.len() as u32));
            blob.extend_from_slice(o.as_bytes());
            blob.push(0);
            trans_meta.push((t.len() as u32, blob.len() as u32));
            blob.extend_from_slice(t.as_bytes());
            blob.push(0);
        }
        for (len, pos) in orig_meta {
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(pos + strings_off).to_le_bytes());
        }
        for (len, pos) in trans_meta {
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(pos + strings_off).to_le_bytes());
        }
        out.extend_from_slice(&blob);
        out
    }
}

// ---------------------------------------------------------------------------
// Locale resolution + the global catalog
// ---------------------------------------------------------------------------

/// Resolve the requested language tag from the environment the way
/// GTK's own `LANGUAGE` handling broadly does, but with ONE explicit
/// precedence so behavior is documentable:
///
/// 1. `ASHA_LANGUAGE` (explicit override — testing, power users),
/// 2. `LANGUAGE` (the colon-separated list desktops set),
/// 3. `LC_ALL`, `LC_MESSAGES`, `LANG` (the C precedence),
/// 4. nothing resolved → `None` → English (no catalog loaded).
///
/// Only the language subtag matters for catalog selection (`de`,
/// `de-DE` and `de_DE.UTF-8` all select the `de` catalog) — matching
/// the `po/<lang>/LC_MESSAGES/` layout the packaging installs.
pub fn resolve_language() -> Option<String> {
    for key in ["ASHA_LANGUAGE", "LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(v) = std::env::var(key) {
            // LANGUAGE is colon-separated; the first entry wins.
            let first = v.split(':').next().unwrap_or("").trim();
            if let Some(tag) = language_subtag(first) {
                return Some(tag);
            }
        }
    }
    None
}

/// Extract the language subtag from a locale specifier
/// (`de_DE.UTF-8` → `de`, `pt-BR` → `pt`, `C`/`POSIX`/`""` → None).
pub fn language_subtag(spec: &str) -> Option<String> {
    let spec = spec.trim();
    if spec.is_empty() || spec == "C" || spec == "POSIX" {
        return None;
    }
    let primary = spec
        .split(['_', '-', '.'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if primary.len() == 2 || primary.len() == 3 {
        Some(primary)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// The global catalog + the t! macro
// ---------------------------------------------------------------------------

static CATALOG: std::sync::OnceLock<Catalog> = std::sync::OnceLock::new();

/// Initialize the global catalog from the standard installed
/// location for `lang` (or skip loading when `None`). Called once at
/// startup, before any string is shown; later calls are no-ops (the
/// first catalog wins — startup order is deterministic).
///
/// The search mirrors the packaging layouts:
/// * `/usr/share/locale/<lang>/LC_MESSAGES/asha-manager.mo` (deb/rpm
///   and the Flatpak/snap equivalents),
/// * `<exe_dir>/../share/locale/…` (a relocated prefix / AppDir),
/// * `<exe_dir>/../../po/<lang>.po` (a bare build tree — developer
///   convenience: untranslated checkout still shows translations
///   without an install step).
pub fn install(lang: Option<&str>) {
    let _ = CATALOG.set(match lang {
        None => Catalog::empty(),
        Some(lang) => load_catalog(lang).unwrap_or_default(),
    });
}

fn load_catalog(lang: &str) -> Option<Catalog> {
    let rel = format!("{lang}/LC_MESSAGES/asha-manager.mo");
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    // The AppImage AppRun points here (the bundled locale tree);
    // other run modes fall through to the exe-relative paths.
    if let Ok(dir) = std::env::var("ASHA_LOCALE_DIR") {
        candidates.push(std::path::PathBuf::from(dir).join(&rel));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // installed relocatable prefix
            candidates.push(dir.join("../share/locale").join(&rel));
            // bare repo checkout: asha-rust/target/release/../..
            candidates.push(dir.join("../../po").join(format!("{lang}.po")));
        }
    }
    // system location
    candidates.push(std::path::PathBuf::from("/usr/share/locale").join(&rel));
    candidates.push(std::path::PathBuf::from("/usr/local/share/locale").join(&rel));
    for c in candidates {
        if !c.exists() {
            continue;
        }
        if c.extension().is_some_and(|e| e == "po") {
            if let Ok(cat) = Catalog::from_po_file(&c) {
                if !cat.is_empty() {
                    return Some(cat);
                }
            }
        } else if let Ok(cat) = Catalog::from_mo_file(&c) {
            if !cat.is_empty() {
                return Some(cat);
            }
        }
    }
    None
}

/// Translate through the global catalog. `Some` only when a
/// translation exists; the caller falls back to the source string.
pub fn t(msgid: &str) -> Option<&'static str> {
    CATALOG
        .get()
        .and_then(|c| c.lookup(msgid))
        .map(|s| s as &'static str)
}

/// The translator-facing one-liner: the string itself, translated or
/// not. This is what GUI code calls.
#[macro_export]
macro_rules! tr {
    ($s:expr) => {{
        let s: &str = $s;
        $crate::t(s).unwrap_or(s)
    }};
}

#[cfg(test)]
mod tests;
