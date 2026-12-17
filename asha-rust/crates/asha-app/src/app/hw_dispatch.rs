// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! THE PER-OUTPUT SERIALIZED HARDWARE EXECUTION (P0.2) + the
//! identity-preserving dispatchers (P0.1).
//!
//! Two protocol paths, ONE discipline:
//!
//! * **Identity end-to-end (P0.1)** — every dispatched write carries
//!   its [`HardwareOpId`] into the lane job, through the worker
//!   thread, and back to the controller as
//!   `(HardwareOpId, HardwareWriteResult)`. The controller NEVER
//!   reconstructs a completion from the CURRENT pending operation
//!   (that was the defect: an old completion could confirm a newer
//!   request). The engine's strict exact-match gate does the rest:
//!   superseded / generation-mismatched / wrong-protocol / removed
//!   completions are rejected with zero side effects.
//!
//! * **Physical write ordering (P0.2)** — every physical output has
//!   its OWN serialized lane ([`OutputWriteSerializer`]): writes to
//!   the same output execute in REQUEST order on one worker thread
//!   (a delayed request-A write can no longer land after request-B
//!   and leave the device at A's level). DIFFERENT outputs run on
//!   DIFFERENT lanes concurrently — no global Bluetooth mutex. A
//!   queued-but-not-started job is DISCARDED when a newer request
//!   supersedes it (the newest request must be the last word); an
//!   already-running job cannot be cancelled — it finishes, its
//!   stale completion is rejected by the identity gate, and the
//!   newest request executes after it (the reconciliation rule).
//!   Lane invalidation (connection-generation change, device
//!   removal) drains the queue as [`HardwareWriteResult::Cancelled`].
//!
//! * **ASHA** ([`AshaOutputDispatcher`]): the sink is an
//!   `asha_<hisync>` surface; the write goes through the SAME
//!   retrying GATT writer the hardware-volume bridge uses. The
//!   pair's left/right members both receive the same byte through
//!   the SAME lane (the pair is ONE logical output surface — the
//!   existing pair-synchronization requirement).
//!
//! * **Classic A2DP / LE Audio** ([`MediaTransportOutputDispatcher`]):
//!   a BlueZ `org.bluez.MediaTransport1.Volume` property write,
//!   permitted ONLY when the transport is acquired by THIS
//!   application (checked at EXECUTION time inside the lane). An
//!   ownership refusal resolves as
//!   [`HardwareWriteResult::OwnershipRefused`] — the transport is
//!   never stolen from PipeWire.
//!
//! There is NO second volume authority here: the lane executes the
//! actions the strategy engine computed — nothing else.

use asha_core::poison::PoisonPolicy;
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use asha_audio::output_strategy::{HardwareOpId, HardwareWriteResult, OutputAction};

use crate::app::combined_output::HardwareDispatcher;
use crate::logging::Logger;

mod serializer;
pub use serializer::OutputWriteSerializer;

/// Resolve one sink name to the MACs of the devices whose audio
/// routes into it (the lifecycle registry's GATT-verified ASHA
/// identities: `asha_<hisync>` is spelled by every identity of that
/// pair).
pub type SinkMacResolver = Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>;

/// THE COMPLETION CONTRACT (P0.1): the dispatcher reports the EXACT
/// ORIGINAL operation identity plus the protocol verdict. The
/// controller matches it against the outstanding operation through
/// the engine's strict gate — an old completion can never confirm a
/// newer request.
pub type DispatchCompletion = Arc<dyn Fn(&HardwareOpId, &HardwareWriteResult) + Send + Sync>;

/// One real ASHA GATT volume write: the retrying writer contract
/// (true = CONFIRMED), the same one the hardware-volume bridge and
/// the coordinator's `write_volume` use.
pub type GattVolumeWrite = Arc<dyn Fn(&str, u8) -> bool + Send + Sync>;

/// One BlueZ MediaTransport volume property READ (the device's
/// transport `Volume`; None = the transport carries no Volume
/// property — the remote does not implement absolute volume).
pub type TransportRead = Arc<dyn Fn(&str) -> Result<Option<i32>, TransportError> + Send + Sync>;

/// One BlueZ MediaTransport volume property WRITE (Err = BlueZ
/// refused: not acquired by us, no transport, ...).
pub type TransportWrite = Arc<dyn Fn(&str, i32) -> Result<(), TransportError> + Send + Sync>;

/// The transport ACQUISITION state for a device (the watcher's
/// ownership verdict): Ok(true) = this application holds the
/// acquire (writes permitted), Ok(false) = someone else does
/// (PipeWire; writes must NOT be attempted), Err = unknown.
pub type TransportOwnership = Arc<dyn Fn(&str) -> Result<bool, TransportError> + Send + Sync>;

/// The lane progress callback: `(sink, queued, busy)` after every
/// lane transition (the engine's queue state; the GUI diagnostics
/// read it).
pub type LaneProgress = Arc<dyn Fn(&str, usize, bool) + Send + Sync>;

/// The shared TRANSPORT DISPATCH REGISTRY (P1.1/P1.2): the live
/// sink→MAC table and the watcher's transport operations, read by the
/// routed dispatcher's closures AT DISPATCH TIME and refreshed by the
/// watcher on every discovery pass. One slot, no stale captures: a
/// device that arrives/departs is dispatchable (or honestly
/// unresolvable) on the very next action.
#[derive(Default)]
pub struct TransportDispatchRegistry {
    /// sink name -> the device's MAC (the watcher's table).
    macs: BTreeMap<String, String>,
    /// The installed operations (None until the watcher starts).
    ops: Option<(TransportRead, TransportWrite, TransportOwnership)>,
}

impl TransportDispatchRegistry {
    /// The MACs a sink resolves to (0 or 1 for transports — the
    /// single-device surface, unlike the ASHA pair).
    pub fn macs_of(&self, sink: &str) -> Vec<String> {
        self.macs.get(sink).cloned().into_iter().collect()
    }

    /// The installed operations (the dispatcher's closures).
    pub fn operations(&self) -> Option<&(TransportRead, TransportWrite, TransportOwnership)> {
        self.ops.as_ref()
    }

    /// Record one sink→MAC mapping (the watcher's discovery pass).
    pub fn note_sink(&mut self, sink: &str, mac: &str) {
        self.macs.insert(sink.to_owned(), mac.to_owned());
    }

    /// Drop one sink's mapping (the device departed).
    pub fn forget_sink(&mut self, sink: &str) {
        self.macs.remove(sink);
    }

    /// Install/replace the transport operations (the watcher's
    /// start).
    pub fn install_operations(&mut self, ops: (TransportRead, TransportWrite, TransportOwnership)) {
        self.ops = Some(ops);
    }

    /// The current sink→MAC pairs (the departure sweep's input).
    pub fn snapshot_sinks(&self) -> Vec<(String, String)> {
        self.macs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

/// The ASHA path's dispatcher: `asha_<hisync>` sinks → the retrying
/// GATT writer, through the PER-OUTPUT SERIALIZED LANE (the pair is
/// ONE logical output — both members' writes share the lane, keeping
/// the pair's existing synchronization requirement).
pub struct AshaOutputDispatcher {
    macs_of: SinkMacResolver,
    write: GattVolumeWrite,
    serializer: Arc<OutputWriteSerializer>,
    logger: Logger,
}

impl AshaOutputDispatcher {
    pub fn new(
        macs_of: SinkMacResolver,
        write: GattVolumeWrite,
        serializer: Arc<OutputWriteSerializer>,
        logger: Logger,
    ) -> Self {
        AshaOutputDispatcher {
            macs_of,
            write,
            serializer,
            logger,
        }
    }
}

impl HardwareDispatcher for AshaOutputDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        let Some(op) = &action.op else {
            return Err("no operation identity".to_owned());
        };
        let raw = action
            .hardware_raw
            .ok_or_else(|| "no hardware raw value".to_owned())?;
        // THE DEVICE RESOLUTION: the sink's devices. Zero devices =
        // a dispatch failure (resolved FAILED by the controller, the
        // pending op never dangles).
        let macs = (self.macs_of)(&op.sink);
        if macs.is_empty() {
            return Err(format!(
                "no ASHA device maps to sink {} (the identity set has no member of that pair)",
                op.sink
            ));
        }
        // ASHA raw is the signed byte (-128..=0); the wire carries
        // the two's-complement u8.
        let byte = (raw as i8) as u8;
        let this_macs = macs.clone();
        let this_write = Arc::clone(&self.write);
        let logger = self.logger;
        let sink_for_log = op.sink.clone();
        let op_for_job = op.clone();
        self.serializer.enqueue(
            op.clone(),
            Box::new(move || {
                // Every device of the pair gets the SAME byte (the
                // pair is one logical output surface); the write is
                // CONFIRMED only when every member confirmed.
                let mut confirmed = true;
                for mac in &this_macs {
                    let ok = this_write(mac, byte);
                    logger.info(&format!(
                        "[OUTPUT-VOLUME] ASHA GATT volume write to {mac} (sink {sink_for_log}) \
                         byte {byte}: {}",
                        if ok { "confirmed" } else { "NOT confirmed" }
                    ));
                    confirmed &= ok;
                }
                if confirmed {
                    HardwareWriteResult::Confirmed
                } else {
                    HardwareWriteResult::Failed(
                        "the GATT write was not confirmed by every member of the pair".into(),
                    )
                }
            }),
        )?;
        let _ = op_for_job;
        Ok(())
    }
}

/// The Classic A2DP / LE Audio path's dispatcher: MediaTransport
/// `Volume` property writes, permitted only for transports THIS
/// application acquired. Ownership is checked INSIDE the lane job at
/// EXECUTION time (the honest verdict when the write would run, not
/// a stale enqueue-time snapshot); the readback verifies the write
/// where the protocol supports it.
pub struct MediaTransportOutputDispatcher {
    macs_of: SinkMacResolver,
    read: TransportRead,
    write: TransportWrite,
    ownership: TransportOwnership,
    /// (min, max) raw clamp per category — AVRCP 0..=127, VCS
    /// 0..=255 (the strategy engine already quantized to the
    /// device's own scale; the clamp is the protocol's last line).
    bounds: (i32, i32),
    serializer: Arc<OutputWriteSerializer>,
    logger: Logger,
}

impl MediaTransportOutputDispatcher {
    pub fn new(
        macs_of: SinkMacResolver,
        read: TransportRead,
        write: TransportWrite,
        ownership: TransportOwnership,
        bounds: (i32, i32),
        serializer: Arc<OutputWriteSerializer>,
        logger: Logger,
    ) -> Self {
        MediaTransportOutputDispatcher {
            macs_of,
            read,
            write,
            ownership,
            bounds,
            serializer,
            logger,
        }
    }
}

impl HardwareDispatcher for MediaTransportOutputDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        let Some(op) = &action.op else {
            return Err("no operation identity".to_owned());
        };
        let raw = action
            .hardware_raw
            .ok_or_else(|| "no hardware raw value".to_owned())?;
        let macs = (self.macs_of)(&op.sink);
        let Some(mac) = macs.first() else {
            return Err(format!(
                "no transport device maps to sink {} (the watcher has no transport for it)",
                op.sink
            ));
        };
        let mac = mac.clone();
        let clamped = raw.clamp(self.bounds.0, self.bounds.1);
        let this_read = Arc::clone(&self.read);
        let this_write = Arc::clone(&self.write);
        let this_own = Arc::clone(&self.ownership);
        let logger = self.logger;
        let sink_for_log = op.sink.clone();
        self.serializer.enqueue(
            op.clone(),
            Box::new(move || {
                // OWNERSHIP FIRST (at EXECUTION time — requirement
                // P1.2 #6/#7/#8): a transport we do not own is an
                // EXPLICIT capability limitation — the write is not
                // attempted (never steal PipeWire's transport).
                match this_own(&mac) {
                    Ok(true) => {}
                    Ok(false) => {
                        logger.warn(&format!(
                            "[OUTPUT-VOLUME] {sink_for_log}: the transport is NOT acquired by \
                             this application (the audio server holds it) — the hardware write \
                             is not attempted; the output is reported as a capability limitation"
                        ));
                        return HardwareWriteResult::OwnershipRefused;
                    }
                    Err(e) => {
                        return HardwareWriteResult::DispatchFailed(format!(
                            "transport ownership unknown for {mac}: {e}"
                        ));
                    }
                }
                // The property-set ack is UNVERIFIED (BlueZ accepted
                // it; the remote's application is proven only by the
                // readback). Confirmed only when the read returns
                // the written value; a diverging readback is a
                // mismatch (reported honestly, never fabricated).
                match this_write(&mac, clamped) {
                    Ok(()) => match this_read(&mac) {
                        Ok(Some(readback)) if readback == clamped => HardwareWriteResult::Confirmed,
                        Ok(Some(readback)) => {
                            logger.warn(&format!(
                                "[OUTPUT-VOLUME] {sink_for_log}: transport write {clamped} read \
                                 back {readback} (the remote has not applied it)"
                            ));
                            HardwareWriteResult::ReadbackMismatch {
                                requested: clamped,
                                readback,
                            }
                        }
                        Ok(None) => {
                            logger.warn(&format!(
                                "[OUTPUT-VOLUME] {sink_for_log}: the transport lost its Volume \
                                 property mid-write"
                            ));
                            HardwareWriteResult::TransportVanished
                        }
                        Err(e) => {
                            logger.warn(&format!(
                                "[OUTPUT-VOLUME] {sink_for_log}: transport readback failed: {e}"
                            ));
                            HardwareWriteResult::Failed(format!("readback failed: {e}"))
                        }
                    },
                    Err(e) => {
                        logger.warn(&format!(
                            "[OUTPUT-VOLUME] {sink_for_log}: transport volume write to {mac} \
                             FAILED: {e}"
                        ));
                        // The TYPED verdict (finding 4): a vanished
                        // transport (the object path is gone) is
                        // TransportVanished, not a generic refusal —
                        // matched on the error VARIANT, never on the
                        // message text.
                        match &e {
                            TransportError::Media(
                                asha_bluetooth::media_transport::MediaTransportError::NoTransport {
                                    ..
                                },
                            ) => HardwareWriteResult::TransportVanished,
                            _ => HardwareWriteResult::Failed(e.to_string()),
                        }
                    }
                }
            }),
        )?;
        Ok(())
    }
}

/// The TYPED classification of a transport-path failure (finding 4):
/// the error STRINGS stay as the carriers (the closures' signature
/// is `Result<(), String>`), but control flow never sniffs free text
/// at the consumption sites — this one function maps the STABLE
/// The routed dispatcher's pw-path argument: the typed dispatcher on
/// the pipewire build, an inert placeholder otherwise (the wiring
/// passes None — pw-node actions resolve as dispatch failures).
#[cfg(feature = "pipewire")]
pub type PwDispatcherArg = Option<Arc<PipewireNodeVolumeDispatcher>>;
#[cfg(not(feature = "pipewire"))]
pub type PwDispatcherArg = Option<std::marker::PhantomData<()>>;

/// The TYPED error of the Classic/LE transport paths (finding 4):
/// the readback/write closures' own conditions plus the underlying
/// media-transport error — matched as variants, never as text.
#[derive(Debug, Clone, PartialEq)]
pub enum TransportError {
    /// No transport watcher is installed yet (the startup wiring
    /// race): the medium is unavailable.
    NoWatcher,
    /// The BlueZ-side error, typed (NoTransport = the vanished
    /// transport verdict; everything else rides Other).
    Media(asha_bluetooth::media_transport::MediaTransportError),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::NoWatcher => write!(
                f,
                "no transport watcher (the media-transport backend is not installed)"
            ),
            TransportError::Media(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<asha_bluetooth::media_transport::MediaTransportError> for TransportError {
    fn from(e: asha_bluetooth::media_transport::MediaTransportError) -> Self {
        TransportError::Media(e)
    }
}

/// The TYPED error of the PipeWire-mediated publish path (finding
/// 4): the publish closure's own preconditions are distinct variants
/// — the dispatchers match on them, never on message text.
#[cfg(feature = "pipewire")]
#[derive(Debug, Clone, PartialEq)]
pub enum PwPublishError {
    /// No native backend is wired (the legacy build / the startup
    /// race): the medium is unavailable.
    NoBackend,
    /// The route probe has not fed this sink's hardware scale yet.
    NoScale { sink: String },
    /// The registered scale is invalid (degenerate bounds): the write
    /// is refused, the previous valid volume state stands.
    InvalidScale(String),
    /// The backend call itself failed (the typed native error,
    /// including `NodeGone` — the vanished-node recovery verdict).
    Pw(asha_audio::pw::PwCallError),
}

#[cfg(feature = "pipewire")]
impl std::fmt::Display for PwPublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PwPublishError::NoBackend => write!(
                f,
                "no native backend (the PipeWire-mediated path is unavailable)"
            ),
            PwPublishError::NoScale { sink } => write!(
                f,
                "no registered hardware scale for {sink} (the route probe has not fed it)"
            ),
            PwPublishError::InvalidScale(msg) => write!(f, "{msg}"),
            PwPublishError::Pw(e) => write!(f, "{e}"),
        }
    }
}

#[cfg(feature = "pipewire")]
impl std::error::Error for PwPublishError {}

#[cfg(feature = "pipewire")]
impl From<asha_audio::pw::PwCallError> for PwPublishError {
    fn from(e: asha_audio::pw::PwCallError) -> Self {
        PwPublishError::Pw(e)
    }
}

/// P3 — the node-volume publish surface: one closure publishing
/// the ENGINE's raw value on the output's PipeWire node (the wiring
/// binds it to the native backend's `set_node_hardware_volume`,
/// translating raw → linear through the REGISTERED route scale —
/// the single scale authority).
#[cfg(feature = "pipewire")]
pub type PwPublish = Arc<dyn Fn(&str, i32) -> Result<(), PwPublishError> + Send + Sync>;

/// P3 — the PIPEWIRE-MEDIATED hardware-volume dispatcher. The
/// transport owner (PipeWire) executes the hardware write; this
/// application only REQUESTS volume through the supported
/// node-volume interface. Never acquires the transport, never writes
/// BlueZ directly (the source-verified PipeWire 1.4.2 path: node
/// Props `channelVolumes` → `node_set_volume` →
/// `spa_bt_transport_set_volume` → D-Bus MediaTransport1.Volume).
///
/// The raw value is the STRATEGY ENGINE's translation into the
/// route's hardware scale (quantized by the scale the wiring
/// registered from `volumeStep`); the write publishes it on the
/// node's Props (channelVolumes, HARDWARE flag, unity softVolumes)
/// and the verification is the READBACK contract the
/// `SetNodeHardwareVolume` command already implements (channel
/// match on a live node; soft-unity on a suspended adapter).
#[cfg(feature = "pipewire")]
pub struct PipewireNodeVolumeDispatcher {
    /// The node-volume surface: publishes the ENGINE's raw value on
    /// the output's PipeWire node. The WIRING (which registered the
    /// route's scale with the engine) translates raw → the linear
    /// channel volume and publishes through the native backend's
    /// `set_node_hardware_volume` — the single scale authority, the
    /// same one the engine quantized with.
    publish: PwPublish,
    serializer: Arc<OutputWriteSerializer>,
    logger: Logger,
}

#[cfg(feature = "pipewire")]
impl PipewireNodeVolumeDispatcher {
    pub fn new(publish: PwPublish, serializer: Arc<OutputWriteSerializer>, logger: Logger) -> Self {
        PipewireNodeVolumeDispatcher {
            publish,
            serializer,
            logger,
        }
    }
}

#[cfg(feature = "pipewire")]
impl HardwareDispatcher for PipewireNodeVolumeDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        use asha_audio::output_strategy::PW_NODE_PROTOCOL;
        let Some(op) = &action.op else {
            return Err("no operation identity".to_owned());
        };
        debug_assert_eq!(op.protocol, PW_NODE_PROTOCOL);
        let raw = action
            .hardware_raw
            .ok_or_else(|| "no hardware raw value".to_owned())?;
        let publish = Arc::clone(&self.publish);
        let logger = self.logger;
        let sink = op.sink.clone();
        let raw_for_log = raw;
        self.serializer.enqueue(
            op.clone(),
            Box::new(move || match publish(&sink, raw_for_log) {
                Ok(()) => {
                    logger.info(&format!(
                        "[OUTPUT-VOLUME] {sink}: PipeWire-mediated hardware volume confirmed at \
                         raw {raw_for_log} (the transport owner executed the write)"
                    ));
                    HardwareWriteResult::Confirmed
                }
                Err(e) => {
                    logger.warn(&format!(
                        "[OUTPUT-VOLUME] {sink}: PipeWire-mediated volume publish FAILED: {e}"
                    ));
                    // A node that left the graph (device departure,
                    // PipeWire restart) is a VANISHED surface, not a
                    // generic failure — the wiring's re-probe will
                    // re-derive the capability. The TYPED match
                    // (finding 4): the verdict comes from the error
                    // VARIANT, never from the message text.
                    match &e {
                        PwPublishError::Pw(asha_audio::pw::PwCallError::NodeGone { .. }) => {
                            HardwareWriteResult::TransportVanished
                        }
                        _ => HardwareWriteResult::Failed(e.to_string()),
                    }
                }
            }),
        )?;
        Ok(())
    }
}

/// A dispatcher that routes by the ACTION'S CATEGORY: ASHA actions
/// to the GATT path, Classic/LE actions to the transport path, and
/// PW_NODE actions to the PipeWire-mediated path (the transport
/// owner executes those). The strategy engine already computed
/// per-output strategies; the router only picks the protocol each
/// action names. All paths share ONE serializer: the lane is per
/// OUTPUT (sink), not per protocol.
pub struct RoutedDispatcher {
    asha: Arc<AshaOutputDispatcher>,
    transport: Arc<MediaTransportOutputDispatcher>,
    /// The PipeWire-mediated path (P3): the transport owner executes
    /// the hardware write; may be ABSENT (the feature build without
    /// the pipewire backend wires None — those actions then resolve
    /// as dispatch failures, never as silent software writes).
    #[cfg(feature = "pipewire")]
    pw: Option<Arc<PipewireNodeVolumeDispatcher>>,
    /// The non-pipewire build has no pw dispatcher to carry: the
    /// field exists only to keep the constructor's argument shape
    /// stable (the wiring passes None; nothing reads it).
    #[cfg(not(feature = "pipewire"))]
    _pw: Option<std::marker::PhantomData<()>>,
    /// The transport categories that route to the transport path
    /// (Classic A2DP / LE Audio by the capability note's category).
    transport_categories: Arc<Mutex<BTreeMap<String, ()>>>,
    /// The shared serializer (one lane per OUTPUT, not per
    /// protocol — the routed action's sink names the lane).
    serializer: Arc<OutputWriteSerializer>,
}

impl RoutedDispatcher {
    pub fn new(
        asha: Arc<AshaOutputDispatcher>,
        transport: Arc<MediaTransportOutputDispatcher>,
        pw: PwDispatcherArg,
        serializer: Arc<OutputWriteSerializer>,
    ) -> Self {
        RoutedDispatcher {
            asha,
            transport,
            #[cfg(feature = "pipewire")]
            pw,
            #[cfg(not(feature = "pipewire"))]
            _pw: pw,
            transport_categories: Arc::new(Mutex::new(BTreeMap::new())),
            serializer,
        }
    }

    /// Record that one sink's outputs are TRANSPORT-served (Classic
    /// A2DP / LE Audio — the watcher's category verdict).
    pub fn note_transport_sink(&self, sink: &str) {
        self.transport_categories
            .lock_recover()
            .insert(sink.to_owned(), ());
    }

    /// A sink stopped being transport-served (device gone / the
    /// transport vanished): its actions route to the ASHA path or
    /// fail resolution — the watcher calls this on departure.
    pub fn forget_transport_sink(&self, sink: &str) {
        self.transport_categories.lock_recover().remove(sink);
    }

    /// The shared serializer (the wiring's invalidation hooks).
    pub fn serializer(&self) -> Arc<OutputWriteSerializer> {
        Arc::clone(&self.serializer)
    }

    /// P3 — the PipeWire-mediated dispatcher (None when the wiring
    /// built without it): the capability feed stores it so the
    /// probed route's scale registration reaches the publish path.
    #[cfg(feature = "pipewire")]
    pub fn pw_dispatcher(&self) -> Option<Arc<PipewireNodeVolumeDispatcher>> {
        self.pw.as_ref().map(Arc::clone)
    }
}

impl HardwareDispatcher for RoutedDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        // The CATEGORY ROUTE: the action's protocol identity (frozen
        // into the op at dispatch) names the path.
        let protocol = action
            .op
            .as_ref()
            .map(|op| op.protocol.as_str())
            .unwrap_or("");
        if protocol == asha_audio::output_strategy::PW_NODE_PROTOCOL {
            // P3 — the PipeWire-mediated path: PipeWire owns and
            // executes the transport operation. An absent wiring is
            // an EXPLICIT dispatch failure (the honest verdict —
            // never a fallback write through another path).
            #[cfg(feature = "pipewire")]
            {
                self.pw
                    .as_ref()
                    .ok_or_else(|| {
                        "the PipeWire-mediated path is not wired (no native backend)".to_owned()
                    })?
                    .dispatch(action)
            }
            #[cfg(not(feature = "pipewire"))]
            {
                Err("the PipeWire-mediated path is not wired (no native backend)".to_owned())
            }
        } else if matches!(protocol, "avrcp" | "vcs") {
            self.transport.dispatch(action)
        } else {
            self.asha.dispatch(action)
        }
    }
}

#[cfg(test)]
mod transport_failure_tests;
