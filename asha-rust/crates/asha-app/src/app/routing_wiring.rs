// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! /application wiring: the session's routing backend
//! Selection (with the one-shot fallback policy and its logging), the
//! Per-call backend factory every combiner path goes through, and the
//! Routing targets' identity registry.
//!
//! This is the ONLY place the application decides which backend runs;
//! Every consumer ([`crate::app::Application`]'s combiner start,
//! Monitor, zombie and latency paths) constructs instances through
//! [`RoutingWiring::make_backend`] so the legacy and native backends
//! Share the one combiner state machine.

use std::sync::{Arc, Mutex};

use asha_audio::combiner::{Combiner, PactlProtocol, SubprocessRunner};
use asha_audio::device_registry::{ResolutionChange, ResolvedTarget, TargetSelector};
use asha_audio::pulse_subscribe::{
    EventSourceFactory, PulseEvent, PulseEventSource, PulseSubscriber,
};
use asha_audio::routing::{
    select_backend, BackendMode, FallbackPolicy, PactlBackend, RoutingBackend, RoutingMode,
    SelectionNote,
};
// [T1] PoisonPolicy brings lock_recover() into scope for the
// native-backend paths.
use asha_core::poison::PoisonPolicy;

/// The resolved session wiring (constructed once, at bootstrap).
pub struct RoutingWiring {
    /// The resolved `AUDIO.BACKEND` mode.
    pub mode: BackendMode,
    /// The resolved `AUDIO.ROUTING_MODE` .
    pub routing_mode: RoutingMode,
    /// What was selected and why (logged at bootstrap).
    pub note: SelectionNote,
    /// The per-call/per-side backend factory. The legacy backend
    /// Constructs a fresh `SubprocessRunner` per call (stateless —
    /// Wire-identical to the legacy shared runner); the native
    /// Backend hands out shared-context handles.
    pub make_backend: Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync>,
    /// Whether the session's audio events come from the NATIVE
    /// Backend (its registry listener) rather than the `pactl
    /// Subscribe` subscriber.
    pub native_events: bool,
    /// A shared-context handle to the native backend when it was
    /// selected (None on legacy): the hardware-volume bridge's
    /// transport. Same underlying connection as every factory clone.
    #[cfg(feature = "pipewire")]
    pub native_handle: Option<asha_audio::pw::NativeBackend>,
    /// Set when the selected mode REFUSED to start any backend
    /// (`native-only`/`fail` policy): audio routing stays disabled for
    /// The session — never retried in a loop.
    pub disabled: bool,
}

/// Build one legacy-backend factory closure over the shared branch
/// table and configured channel maps. Used for the selected legacy
/// backend and for the defensive degradation path when a native
/// backend violates the shared-handle/event-source contract.
fn legacy_backend_factory(
    cmd: String,
    protocol: PactlProtocol,
    map_left: String,
    map_right: String,
    branch_table: Arc<Mutex<asha_audio::routing::LegacyBranchTable>>,
) -> Box<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync> {
    Box::new(move || {
        Box::new(PactlBackend::with_branches(
            SubprocessRunner::new(cmd.clone()),
            protocol.clone(),
            &map_left,
            &map_right,
            Arc::clone(&branch_table),
        )) as Box<dyn RoutingBackend>
    })
}

impl RoutingWiring {
    /// Resolve `AUDIO.BACKEND` / `AUDIO.NATIVE_FALLBACK_POLICY` /
    /// `AUDIO.ROUTING_MODE`, run the one-shot selection and log it.
    pub fn select(
        resolver: &asha_config::ConfigResolver,
        pactl_cmd: String,
        protocol: PactlProtocol,
        logger: &crate::logging::Logger,
    ) -> Arc<Self> {
        let mode = resolver
            .get("AUDIO.BACKEND", asha_config::TypeHint::Str, None, None, None)
            .as_str()
            .and_then(BackendMode::resolve)
            .unwrap_or_else(|| {
                logger.warn(
                    "Config warning: AUDIO.BACKEND has an invalid value; using 'legacy' (choices: legacy, native-preferred, native-only)",
                );
                BackendMode::Legacy
            });
        let policy = resolver
            .get(
                "AUDIO.NATIVE_FALLBACK_POLICY",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .and_then(FallbackPolicy::resolve)
            .unwrap_or_else(|| {
                logger.warn(
                    "Config warning: AUDIO.NATIVE_FALLBACK_POLICY has an invalid value; using 'once' (choices: once, fail)",
                );
                FallbackPolicy::Once
            });
        let routing_mode = resolver
            .get("AUDIO.ROUTING_MODE", asha_config::TypeHint::Str, None, None, None)
            .as_str()
            .and_then(RoutingMode::resolve)
            .unwrap_or_else(|| {
                logger.warn(
                    "Config warning: AUDIO.ROUTING_MODE has an invalid value; using 'legacy' (choices: legacy, combined, separate)",
                );
                RoutingMode::Legacy
            });

        // The legacy backend's SHARED branch table: every instance the
        // session's factory constructs sees the same branches, so the
        // combiner's loopback creations, the barrier's routing gates
        // and the volume controller's branch gain all meet in one
        // place (a per-instance table would leave the gates blind).
        let branch_table = Arc::new(Mutex::new(asha_audio::routing::LegacyBranchTable::default()));
        // The channel maps a live channel-selection apply recreates a
        // loopback with — the same AUDIO.CHANNEL_MAP_* strings the
        // combiner's topology seeds.
        let channel_map_left = resolver
            .get(
                "AUDIO.CHANNEL_MAP_LEFT",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .unwrap_or("front-left,front-left")
            .to_owned();
        let channel_map_right = resolver
            .get(
                "AUDIO.CHANNEL_MAP_RIGHT",
                asha_config::TypeHint::Str,
                None,
                None,
                None,
            )
            .as_str()
            .unwrap_or("front-right,front-right")
            .to_owned();

        let make_legacy = {
            let cmd = pactl_cmd.clone();
            let protocol = protocol.clone();
            let branch_table = Arc::clone(&branch_table);
            let map_left = channel_map_left.clone();
            let map_right = channel_map_right.clone();
            move || {
                Box::new(PactlBackend::with_branches(
                    SubprocessRunner::new(cmd.clone()),
                    protocol.clone(),
                    &map_left,
                    &map_right,
                    Arc::clone(&branch_table),
                )) as Box<dyn RoutingBackend>
            }
        };
        // The native attempt: without the `pipewire` feature the
        // selection layer receives the explicit "not compiled in"
        // error and applies the fallback policy to it. The concrete
        // backend is CLONED BEFORE BOXING (every clone shares the one
        // context) and stashed here: the hardware-volume bridge needs
        // the backend's own typed methods (`watch_node_props`,
        // `set_node_hardware_volume`), which the trait does not carry.
        #[cfg(feature = "pipewire")]
        let native_stash: Arc<Mutex<Option<asha_audio::pw::NativeBackend>>> =
            Arc::new(Mutex::new(None));
        #[cfg(feature = "pipewire")]
        let attempt_native = || {
            // r17 (AUDIO.PIPEWIRE_CALL_TIMEOUT_S, r16: 30 s): the
            // per-call answer deadline; 0 = unbounded.
            let call_timeout_s = resolver
                .get(
                    "AUDIO.PIPEWIRE_CALL_TIMEOUT_S",
                    asha_config::TypeHint::Float,
                    None,
                    None,
                    None,
                )
                .as_f64()
                .unwrap_or(30.0)
                .max(0.0);
            asha_audio::pw::NativeBackend::connect_with_call_timeout(
                std::time::Duration::from_secs_f64(call_timeout_s),
            )
            .map(|backend| {
                *native_stash.lock_recover() = Some(backend.clone());
                Box::new(backend) as Box<dyn RoutingBackend>
            })
        };
        #[cfg(not(feature = "pipewire"))]
        let attempt_native = || {
            Err(
                "the native PipeWire backend is not compiled in (asha-app was built without the 'pipewire' feature)"
                    .to_owned(),
            )
        };

        type Factory = Box<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync>;
        // One intermediate struct (NOT a tuple): the pipewire-gated
        // native_handle field shifts no positions when the feature is
        // off.
        struct Chosen {
            note: SelectionNote,
            make_backend: Factory,
            native_events: bool,
            #[cfg(feature = "pipewire")]
            native_handle: Option<asha_audio::pw::NativeBackend>,
            disabled: bool,
        }
        let chosen = match select_backend(mode, policy, make_legacy, attempt_native).and_then(
            |(backend, note)| -> Result<Chosen, String> {
                if note.chosen == "legacy-pactl" {
                    Ok(Chosen {
                        note,
                        make_backend: legacy_backend_factory(
                            pactl_cmd.clone(),
                            protocol.clone(),
                            channel_map_left.clone(),
                            channel_map_right.clone(),
                            Arc::clone(&branch_table),
                        ),
                        native_events: false,
                        #[cfg(feature = "pipewire")]
                        native_handle: None,
                        disabled: false,
                    })
                } else {
                    // The native backend: one context, shared by
                    // every per-side instance the factory hands out.
                    let handle = backend
                        .shared_handle()
                        .ok_or_else(|| "the native backend provided no shared handle".to_owned())?;
                    // The concrete clone stashed by the attempt
                    // closure above (None only when the feature is
                    // off — this arm exists only when it is on).
                    #[cfg(feature = "pipewire")]
                    let native_handle = native_stash.lock_recover().take();
                    let shared = Arc::new(Mutex::new(handle));
                    let fallback_cmd = pactl_cmd.clone();
                    let fallback_protocol = protocol.clone();
                    let fallback_map_left = channel_map_left.clone();
                    let fallback_map_right = channel_map_right.clone();
                    let fallback_table = Arc::clone(&branch_table);
                    let make = Box::new(move || {
                        if let Some(handle) = shared.lock_recover().shared_handle() {
                            handle
                        } else {
                            tracing::error!(
                                "[WIRING] native backend could not provide a shared handle; \
                                 using a legacy pactl backend for this instance"
                            );
                            let legacy = legacy_backend_factory(
                                fallback_cmd.clone(),
                                fallback_protocol.clone(),
                                fallback_map_left.clone(),
                                fallback_map_right.clone(),
                                Arc::clone(&fallback_table),
                            );
                            legacy()
                        }
                    }) as Factory;
                    Ok(Chosen {
                        note,
                        make_backend: make,
                        native_events: true,
                        #[cfg(feature = "pipewire")]
                        native_handle,
                        disabled: false,
                    })
                }
            },
        ) {
            Ok(chosen) => chosen,
            Err(reason) => {
                logger.error(&format!("Audio routing backend refused: {reason}"));
                logger.error(
                    "Audio routing is DISABLED for this session (AUDIO.NATIVE_FALLBACK_POLICY; no automatic retry)",
                );
                Chosen {
                    note: SelectionNote {
                        chosen: "none",
                        fell_back_from: Some("native-pipewire"),
                        reason: Some(reason),
                    },
                    make_backend: legacy_backend_factory(
                        pactl_cmd.clone(),
                        protocol.clone(),
                        channel_map_left.clone(),
                        channel_map_right.clone(),
                        Arc::clone(&branch_table),
                    ),
                    native_events: false,
                    #[cfg(feature = "pipewire")]
                    native_handle: None,
                    disabled: true,
                }
            }
        };
        let note = chosen.note;

        // The selection log line (: "clear logging
        // Identifying the selected backend and fallback reason").
        match (&note.fell_back_from, &note.reason) {
            (Some(from), Some(reason)) => logger.debug(&format!(
                "[WIRING] Audio routing backend: {} (fell back from {from}: {reason})",
                note.chosen
            )),
            (None, Some(reason)) => logger.debug(&format!(
                "[WIRING] Audio routing backend: {} ({reason})",
                note.chosen
            )),
            _ => logger.info(&format!(
                "[WIRING] Audio routing backend: {} (mode {mode:?}, routing {routing_mode:?})",
                note.chosen
            )),
        }

        Arc::new(RoutingWiring {
            mode,
            routing_mode,
            note,
            make_backend: Arc::new(chosen.make_backend),
            native_events: chosen.native_events,
            #[cfg(feature = "pipewire")]
            native_handle: chosen.native_handle,
            disabled: chosen.disabled,
        })
    }
}

// ------------------------------------------------------------- the events

/// The legacy event factory: one `pactl subscribe` listener channel
/// Per caller (each side of a dual start gets its own copy).
pub struct SubscriberEvents(pub Arc<PulseSubscriber>);

impl EventSourceFactory for SubscriberEvents {
    fn source(&self) -> Box<dyn PulseEventSource> {
        Box::new(self.0.listen())
    }
}

/// The native event factory: each caller takes an event source from
/// The backend's registry listener (the `pactl subscribe`
/// Replacement).
pub struct BackendEvents {
    pub make_backend: Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync>,
}

/// The no-event source used only when a backend fails to hand out an
/// event source: the combiner then falls back to its slow safety
/// re-verification instead of panicking.
struct NoEvents;

impl PulseEventSource for NoEvents {
    fn recv_timeout(&self, bound: std::time::Duration) -> Option<PulseEvent> {
        std::thread::sleep(bound);
        None
    }
    fn try_recv(&self) -> Option<PulseEvent> {
        None
    }
}

impl EventSourceFactory for BackendEvents {
    fn source(&self) -> Box<dyn PulseEventSource> {
        match (self.make_backend)().event_source() {
            Some(source) => source,
            None => {
                tracing::error!(
                    "[WIRING] native backend provided no event source; \
                     falling back to the slow re-verify path"
                );
                Box::new(NoEvents)
            }
        }
    }
}

// ------------------------------------------------------- the target registry

/// The two routing targets' identity records (`AUDIO.TARGET1_MODE` /
/// `AUDIO.TARGET2_MODE`, ). With the default `name` selectors this
/// Is byte-compatible with the legacy exact-match behavior: an
/// Unresolved target falls back to the configured name.
pub struct TargetPair {
    pub target1: ResolvedTarget,
    pub target2: ResolvedTarget,
}

impl TargetPair {
    pub fn from_resolver(
        resolver: &asha_config::ConfigResolver,
        logger: &crate::logging::Logger,
    ) -> Self {
        let value = |key: &str, default: &str| {
            resolver
                .get(key, asha_config::TypeHint::Str, None, None, None)
                .as_str()
                .unwrap_or(default)
                .to_owned()
        };
        let selector = |key: &str| {
            let text = value(key, "name");
            match TargetSelector::resolve(&text) {
                Some(sel) => sel,
                None => {
                    logger.warn(&format!(
                        "Config warning: {key} has an invalid value '{text}'; using 'name' (choices: name, description, default, auto)"
                    ));
                    TargetSelector::Name
                }
            }
        };
        TargetPair {
            target1: ResolvedTarget::new(
                selector("AUDIO.TARGET1_MODE"),
                value("AUDIO.TARGET1", "asha_sink"),
            ),
            target2: ResolvedTarget::new(
                selector("AUDIO.TARGET2_MODE"),
                value("AUDIO.TARGET2", "bt_sink"),
            ),
        }
    }

    /// Refresh both targets against a live backend snapshot. Returns
    /// The human-readable resolution notes for the caller to log (the
    /// Explicit redirect/re-resolution trail).
    pub fn refresh(&mut self, backend: &mut dyn RoutingBackend) -> Vec<String> {
        let sinks = backend.list_sinks().unwrap_or_default();
        let needs_descriptions = matches!(self.target1.selector, TargetSelector::Description)
            || matches!(self.target2.selector, TargetSelector::Description);
        let sinks = if needs_descriptions {
            backend.describe_sinks().unwrap_or(sinks)
        } else {
            sinks
        };
        let default_sink = backend.default_sink().unwrap_or(None);
        let mut notes = Vec::new();
        for (index, target) in [&mut self.target1, &mut self.target2]
            .into_iter()
            .enumerate()
        {
            let side = index + 1;
            match target.refresh(&sinks, default_sink.as_deref()) {
                ResolutionChange::Resolved { name, first: true } => {
                    notes.push(format!("target{side} resolved to {name:?}"))
                }
                ResolutionChange::Resolved { first: false, .. } => {}
                ResolutionChange::ReResolved { from, to } => {
                    notes.push(format!("target{side} re-resolved {from:?} -> {to:?}"))
                }
                ResolutionChange::Unresolved { reason } => {
                    notes.push(format!("target{side}: {reason}"))
                }
            }
        }
        notes
    }

    /// A sink disappeared: invalidate whichever target resolved to it.
    pub fn on_sink_removed(&mut self, name: &str) {
        if self.target1.resolved_name.as_deref() == Some(name) {
            self.target1.invalidate("sink removed");
        }
        if self.target2.resolved_name.as_deref() == Some(name) {
            self.target2.invalidate("sink removed");
        }
    }

    /// The audio server restarted: every runtime id is stale.
    pub fn on_server_restarted(&mut self) {
        self.target1.invalidate("audio server restarted");
        self.target2.invalidate("audio server restarted");
    }

    /// Substitute the effective target names into the combiner's
    /// Topology (the sink the loopbacks route into).
    pub fn apply(&self, comb: &mut Combiner) {
        comb.sink1.target = self.target1.effective_name();
        comb.sink2.target = self.target2.effective_name();
    }
}
