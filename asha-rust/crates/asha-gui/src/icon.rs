//! The application icon (the v2 hearing-accessibility logo).
//!
//! The window + Alt-Tab icon under every supported run mode:
//! * installed packages (deb/rpm/AppImage/Flatpak/snap) put the PNGs
//!   in the standard icon-theme directories, so
//!   `set_default_icon_name` resolves through the system theme;
//! * a bare `cargo run` / unpacked tree has no theme entry — the GUI
//!   prepends the bundled `assets/icons/hicolor` search path so the
//!   icon still resolves.
pub const ICON_NAME: &str = "asha-manager";
