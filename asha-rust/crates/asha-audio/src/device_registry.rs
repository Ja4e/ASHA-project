// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: reliable device-name and identity tracking for the
//! Routing targets.
//!
//! The legacy behavior matched `AUDIO.TARGET1` / `AUDIO.TARGET2`
//! EXACTLY against `pactl list short sinks` (column 2). That stays
//! The default ([`TargetSelector::Name`]) — byte-compatible with
//! Every legacy test. The new selectors:
//!
//! * [`TargetSelector::Description`] — match the sink's human
//!   description (`pactl list sinks` `Description:`; PipeWire
//!   `node.description`) instead of its name.
//! * [`TargetSelector::Default`] — follow the server's default sink.
//! * [`TargetSelector::Auto`] — the ASHA-aware discovery: prefer the
//!   sink nodes the ASHA sink application registers (`asha_<hisync>`),
//!   fall back to the default sink.
//!
//! Identity semantics : a [`ResolvedTarget`] holds the CONFIGURED
//! Selection plus the CURRENT runtime name, with a generation. When
//! The resolved sink disappears (a removal event, a server restart)
//! The runtime id is INVALIDATED (stale) and the target re-resolves
//! On the next refresh — a stale numeric/name id is never reused
//! Blindly, and audio is never SILENTLY redirected: every resolution
//! CHANGE is returned to the caller (logged upstream) and only ever
//! Happens after the previous sink vanished (or was never found).

use std::time::Instant;

use crate::routing::SinkInfo;

/// How a routing target is selected (`AUDIO.TARGET1_MODE` /
/// `AUDIO.TARGET2_MODE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetSelector {
    /// Exact sink-name equality (the legacy behavior).
    Name,
    /// Sink-description equality.
    Description,
    /// Follow the server's default sink.
    Default,
    /// ASHA-aware auto discovery (`asha_*` sink nodes, then the
    /// Default sink).
    Auto,
}

impl TargetSelector {
    /// Resolve the registry spelling (`name` / `description` /
    /// `default` / `auto`).
    pub fn resolve(text: &str) -> Option<Self> {
        match text.trim() {
            "name" => Some(TargetSelector::Name),
            "description" => Some(TargetSelector::Description),
            "default" => Some(TargetSelector::Default),
            "auto" => Some(TargetSelector::Auto),
            _ => None,
        }
    }
}

/// The node-name prefix the ASHA sink application registers its
/// PipeWire sink nodes with (`asha_<hisync>`).
pub const ASHA_SINK_PREFIX: &str = "asha_";

/// What one refresh of a target's resolution concluded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolutionChange {
    /// Resolved to the same sink as before (or the first resolution).
    Resolved { name: String, first: bool },
    /// The previous sink vanished (or the server restarted) and the
    /// Selector now resolves to a DIFFERENT sink. This is the
    /// Explicit, logged redirect — it only happens after the old
    /// Sink was invalidated.
    ReResolved { from: String, to: String },
    /// The selector cannot resolve anything right now (the target is
    /// Pending; a `name` selector whose sink is absent stays
    /// Unresolved rather than redirecting).
    Unresolved { reason: String },
}

/// One routing target's identity record .
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub selector: TargetSelector,
    /// The configured value (a sink name for `name`, a description
    /// For `description`, ignored-but-kept for `default`/`auto`).
    pub requested: String,
    /// The current runtime sink name (None = unresolved/stale).
    pub resolved_name: Option<String>,
    /// Invalidated when the resolved sink disappears; bumped so a
    /// Late event for the old resolution is recognizably stale.
    pub generation: u64,
    /// When the resolution last changed.
    pub last_change: Option<Instant>,
    /// Why the record is currently invalidated (removal/restart), if
    /// It is. A record may only re-resolve to a DIFFERENT sink while
    /// This is set (the anti-redirect guard).
    invalidated_reason: Option<String>,
}

impl ResolvedTarget {
    pub fn new(selector: TargetSelector, requested: impl Into<String>) -> Self {
        ResolvedTarget {
            selector,
            requested: requested.into(),
            resolved_name: None,
            generation: 1,
            last_change: None,
            invalidated_reason: None,
        }
    }

    /// Whether the runtime id is stale (invalidated and unresolved).
    pub fn is_stale(&self) -> bool {
        self.resolved_name.is_none()
    }

    /// The effective target name for topology substitution (the
    /// Configured value when unresolved — the legacy `name` selector's
    /// Exact-match contract).
    pub fn effective_name(&self) -> String {
        self.resolved_name
            .clone()
            .unwrap_or_else(|| self.requested.clone())
    }

    /// Re-resolve against a sink snapshot. `default_sink` is the
    /// Server's current default (None = unknown backend).
    pub fn refresh(&mut self, sinks: &[SinkInfo], default_sink: Option<&str>) -> ResolutionChange {
        let found = self.select(sinks, default_sink);
        match found {
            None => {
                if let Some(old) = self.resolved_name.take() {
                    // The previously resolved sink is gone: invalidate
                    // (stale) — the next refresh may re-resolve.
                    self.generation += 1;
                    self.last_change = Some(Instant::now());
                    self.invalidated_reason = Some("sink vanished".into());
                    return ResolutionChange::Unresolved {
                        reason: format!("sink {old:?} vanished; re-resolving"),
                    };
                }
                ResolutionChange::Unresolved {
                    reason: format!(
                        "selector {:?} found no sink (requested {:?})",
                        self.selector, self.requested
                    ),
                }
            }
            Some(name) => match self.resolved_name.clone() {
                None => {
                    self.apply(Some(name.clone()));
                    ResolutionChange::Resolved { name, first: true }
                }
                Some(old) if old == name => ResolutionChange::Resolved { name, first: false },
                Some(old) => {
                    // The `default` selector FOLLOWS the server default
                    // By design — a default move is its re-resolution.
                    // Every other selector refuses to move while the
                    // Old sink is still live: no silent redirect to an
                    // Unrelated sink (the caller logs the conflict).
                    let old_live = self.selector != TargetSelector::Default
                        && sinks.iter().any(|s| s.name == old);
                    if old_live {
                        ResolutionChange::Unresolved {
                            reason: format!(
                                "selector now matches {name:?} but {old:?} is still live; refusing to redirect"
                            ),
                        }
                    } else {
                        self.apply(Some(name.clone()));
                        ResolutionChange::ReResolved {
                            from: old,
                            to: name,
                        }
                    }
                }
            },
        }
    }

    /// Invalidate on removal/restart: the runtime id becomes stale
    /// And the generation bumps.
    /// The GUI's device dropdown pick: the requested name, the
    /// selector and the resolution all become the EXACT sink (a pick
    /// is not a hint — it is the user's choice, live). The generation
    /// bumps so the next monitor reconcile sees the change.
    pub fn set_exact(&mut self, name: &str) {
        self.selector = TargetSelector::Name;
        self.requested = name.to_owned();
        self.resolved_name = Some(name.to_owned());
        self.generation += 1;
        self.last_change = Some(Instant::now());
        self.invalidated_reason = None;
    }

    pub fn invalidate(&mut self, reason: &str) {
        if self.resolved_name.is_some() {
            self.resolved_name = None;
            self.generation += 1;
            self.last_change = Some(Instant::now());
            self.invalidated_reason = Some(reason.to_owned());
        }
    }

    fn select(&self, sinks: &[SinkInfo], default_sink: Option<&str>) -> Option<String> {
        match self.selector {
            TargetSelector::Name => sinks
                .iter()
                .find(|s| s.name == self.requested)
                .map(|s| s.name.clone()),
            TargetSelector::Description => sinks
                .iter()
                .find(|s| {
                    s.description
                        .as_deref()
                        .is_some_and(|d| d == self.requested)
                })
                .map(|s| s.name.clone()),
            TargetSelector::Default => default_sink.map(str::to_owned),
            TargetSelector::Auto => {
                // Prefer an ASHA sink node: the configured name when
                // It is one, else the first `asha_` node; the default
                // Sink is the fallback.
                if !self.requested.is_empty()
                    && self.requested.starts_with(ASHA_SINK_PREFIX)
                    && sinks.iter().any(|s| s.name == self.requested)
                {
                    return Some(self.requested.clone());
                }
                if let Some(asha) = sinks.iter().find(|s| s.name.starts_with(ASHA_SINK_PREFIX)) {
                    return Some(asha.name.clone());
                }
                default_sink.map(str::to_owned)
            }
        }
    }

    fn apply(&mut self, name: Option<String>) {
        self.resolved_name = name;
        self.generation += 1;
        self.last_change = Some(Instant::now());
        self.invalidated_reason = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sinks() -> Vec<SinkInfo> {
        vec![
            SinkInfo {
                name: "alsa_output.pci-0000_00_1f.3".into(),
                description: Some("Built-in Audio Analog Stereo".into()),
            },
            SinkInfo {
                name: "asha_112233".into(),
                description: Some("Left Hearing Aid".into()),
            },
            SinkInfo {
                name: "bluez_sink.11_22_33".into(),
                description: Some("Right Hearing Aid".into()),
            },
        ]
    }

    #[test]
    fn set_exact_takes_the_users_pick_immediately() {
        // The GUI dropdown's pick: the selector becomes Name, the
        // requested AND resolved values are the pick, and the
        // generation bumps so the reconcile sees the change.
        let mut t = ResolvedTarget::new(TargetSelector::Auto, "asha_sink");
        t.set_exact("bluez_output.2C_53");
        assert!(matches!(t.selector, TargetSelector::Name));
        assert_eq!(t.requested, "bluez_output.2C_53");
        assert_eq!(t.effective_name(), "bluez_output.2C_53");
        assert!(t.invalidated_reason.is_none());
    }

    #[test]
    fn name_selector_keeps_exact_match_semantics() {
        let mut t = ResolvedTarget::new(TargetSelector::Name, "asha_sink");
        let sinks = sinks();
        match t.refresh(&sinks, None) {
            ResolutionChange::Unresolved { reason } => {
                assert!(reason.contains("no sink"));
            }
            other => panic!("unexpected {other:?}"),
        }
        // A non-matching name never redirects.
        assert!(t.is_stale());
        let mut t = ResolvedTarget::new(TargetSelector::Name, "asha_112233");
        match t.refresh(&sinks, None) {
            ResolutionChange::Resolved { name, first } => {
                assert_eq!(name, "asha_112233");
                assert!(first);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(t.effective_name(), "asha_112233");
    }

    #[test]
    fn description_selector_resolves_the_runtime_name() {
        let mut t = ResolvedTarget::new(TargetSelector::Description, "Right Hearing Aid");
        match t.refresh(&sinks(), None) {
            ResolutionChange::Resolved { name, .. } => assert_eq!(name, "bluez_sink.11_22_33"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn default_selector_follows_the_server_default() {
        let mut t = ResolvedTarget::new(TargetSelector::Default, "");
        match t.refresh(&sinks(), Some("alsa_output.pci-0000_00_1f.3")) {
            ResolutionChange::Resolved { name, .. } => {
                assert_eq!(name, "alsa_output.pci-0000_00_1f.3")
            }
            other => panic!("unexpected {other:?}"),
        }
        // The default moving IS a legitimate re-resolution (the old
        // Default is not "live" anymore from this selector's view).
        match t.refresh(&sinks(), Some("bluez_sink.11_22_33")) {
            ResolutionChange::ReResolved { from, to } => {
                assert_eq!(from, "alsa_output.pci-0000_00_1f.3");
                assert_eq!(to, "bluez_sink.11_22_33");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn auto_selector_prefers_asha_nodes() {
        let mut t = ResolvedTarget::new(TargetSelector::Auto, "asha_sink");
        match t.refresh(&sinks(), Some("alsa_output.pci-0000_00_1f.3")) {
            ResolutionChange::Resolved { name, .. } => assert_eq!(name, "asha_112233"),
            other => panic!("unexpected {other:?}"),
        }
        // No asha nodes: the default sink is the fallback.
        let only_builtin = vec![sinks()[0].clone()];
        match t.refresh(&only_builtin, Some("alsa_output.pci-0000_00_1f.3")) {
            ResolutionChange::ReResolved { from, to } => {
                assert_eq!(from, "asha_112233");
                assert_eq!(to, "alsa_output.pci-0000_00_1f.3");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn removal_invalidates_and_allows_re_resolution() {
        let mut t = ResolvedTarget::new(TargetSelector::Name, "asha_112233");
        assert!(matches!(
            t.refresh(&sinks(), None),
            ResolutionChange::Resolved { .. }
        ));
        t.invalidate("sink removed");
        assert!(t.is_stale());
        // Re-appears under the same name: a first resolution again.
        assert!(matches!(
            t.refresh(&sinks(), None),
            ResolutionChange::Resolved { .. }
        ));
        // Vanishes without an explicit invalidate: the refresh itself
        // Reports it and invalidates.
        let empty: Vec<SinkInfo> = vec![];
        match t.refresh(&empty, None) {
            ResolutionChange::Unresolved { reason } => assert!(reason.contains("vanished")),
            other => panic!("unexpected {other:?}"),
        }
        assert!(t.is_stale());
    }

    #[test]
    fn a_live_resolution_is_never_silently_redirected() {
        let mut t = ResolvedTarget::new(TargetSelector::Auto, "");
        assert!(matches!(
            t.refresh(&sinks(), Some("alsa_output.pci-0000_00_1f.3")),
            ResolutionChange::Resolved { .. }
        ));
        // A NEW asha node takes the discovery's first slot while ours
        // Is still live: refused.
        let mut more = sinks();
        more.insert(
            0,
            SinkInfo {
                name: "asha_99".into(),
                description: None,
            },
        );
        match t.refresh(&more, None) {
            ResolutionChange::Unresolved { reason } => {
                assert!(reason.contains("refusing to redirect"))
            }
            other => panic!("unexpected {other:?}"),
        }
        // Only after our node vanished does the new one take over.
        let ours_gone: Vec<SinkInfo> = more
            .into_iter()
            .filter(|s| s.name != "asha_112233")
            .collect();
        match t.refresh(&ours_gone, None) {
            ResolutionChange::ReResolved { to, .. } => assert_eq!(to, "asha_99"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn selector_spellings_resolve() {
        assert_eq!(TargetSelector::resolve("name"), Some(TargetSelector::Name));
        assert_eq!(
            TargetSelector::resolve("description"),
            Some(TargetSelector::Description)
        );
        assert_eq!(
            TargetSelector::resolve("default"),
            Some(TargetSelector::Default)
        );
        assert_eq!(TargetSelector::resolve("auto"), Some(TargetSelector::Auto));
        assert_eq!(TargetSelector::resolve("wildcard"), None);
    }
}
