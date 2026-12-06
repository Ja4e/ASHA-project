// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The audio coordination layer of the ASHA manager — the Rust port
//! of the Python `asha_manager.audio` package.
//!
//! # What lives where (the Phase-9C audit)
//!
//! * **This crate** (`asha-audio`): the audio POLICY layer —
//!   [`packet_loss`] (the latency-adjustment/reconnect decision
//!   engine fed by the sink's statistics) and [`combiner`] (the pactl
//!   sink-topology state machine: null sinks, loopbacks, the combined
//!   sink, the monitor's reconciliation policy, latency application
//!   with rollback) plus [`g722`] (the codec boundary: the bit-exact
//!   G.722 encoder from `asha-g722` and the ASHA wire format).
//! * **The C++ PipeWire sink** (NOT migrated in this phase): the
//!   per-device audio DATA path — ring buffers, packet framing, the
//!   L2CAP writes, timing. It stays the single owner of audio I/O.
//! * **The Python layer** (the compatibility path, still the active
//!   implementation): the same policy layer plus its process glue
//!   (the pactl cached-command runner, the lock manager, the event
//!   bus, the executor scheduling).
//!
//! # Ownership and lifecycle boundaries
//!
//! The combiner is a single-owner state machine: every mutating call
//! takes `&mut self`, so the integration point (one thread, or one
//! lock) owns the serialization — the same discipline the Python
//! documents for its `_loopback_lock -> _lock` order. The
//! process-terminal shutdown signal ([`combiner::Combiner::
//! begin_shutdown`]) is atomic precisely so it can be set from a
//! shutdown path that does not hold the owner's lock.
//!
//! The packet-loss adjuster is internally synchronized (its feeds
//! come from the sink's stats poller while reconnect decisions are
//! read from the Bluetooth thread) with exactly the Python's
//! per-access locking. Its histories are bounded (`history_size`,
//! the Python deque's maxlen semantics).
//!
//! # Configuration
//!
//! Every knob is a registered setting (PL.* and AUDIO.* in the
//! embedded registry); the structs here carry the registry defaults
//! and the integration resolves the effective values through
//! `asha-config` exactly like the Python loader does.
//!
//! # Migration status
//!
//! The Python audio package remains the active implementation (the
//! compatibility requirement); this crate is the differentially
//! tested Rust twin. No FFI surface is exposed yet — the sink's data
//! path is still C++ and the Python glue still drives pactl.

pub mod combiner;
pub mod device_registry;
pub mod g722;
pub mod lifecycle;
pub mod output_strategy;
pub mod packet_loss;
pub mod pulse_subscribe;
#[cfg(feature = "pipewire")]
pub mod pw;
#[cfg(feature = "pipewire")]
pub mod pw_branch;
/// The GNOME-to-ASHA hardware volume bridge: mapping, per-device
/// requested/confirmed arbitration, echo suppression and the unity
/// guard. NOT feature-gated: the mapping and the state machine are
/// plain data (only the PipeWire transport lives behind the feature),
/// so tests and the app's non-pipewire builds still see them.
pub mod pw_bridge;
#[cfg(feature = "pipewire")]
pub mod pw_pod;
pub mod routing;

pub use combiner::{
    description_property, parse_module_id, short_sink_names, CombinedSink, Combiner,
    CombinerHealth, DualStartReport, DualStopReport, LatencyApplication, LatencyRejection,
    ModuleBookkeeping, MonitorDecision, PactlProtocol, PactlRunner, SideOutcome, SideReport,
    SideStopReport, Sink, StartOutcome, SubprocessRunner, Topology,
};
pub use device_registry::{ResolutionChange, ResolvedTarget, TargetSelector};
pub use g722::{
    AUDIO_PACKET_SIZE, CODEC_G722_16KHZ, CONTROL_START, CONTROL_STOP, RAW_SAMPLE_COUNT,
};
pub use lifecycle::{
    AckStatus, DeviceLifecycleEntry, DeviceLifecycleTable, LifecyclePhase, RecoveryStatus,
    RequestedState,
};
pub use packet_loss::{
    AffectSink, DetectionMode, ManualLatencyChange, MonotonicClock, PacketLossAdjuster,
    PacketLossSettings, Stats, TestClock,
};
pub use pulse_subscribe::EventSourceFactory;
pub use routing::{
    select_backend, BackendMode, CombineSpec, FallbackPolicy, ForeignModule, LoopbackSpec,
    NullSpec, PactlBackend, RoutingBackend, RoutingMode, SelectionNote, SinkInfo,
};
