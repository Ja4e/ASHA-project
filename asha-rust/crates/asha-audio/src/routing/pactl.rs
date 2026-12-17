// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The legacy `pactl` routing backend and verified-mute error type.

use super::*;

use asha_core::poison::PoisonPolicy;

/// The legacy `pactl` backend: wraps any [`PactlRunner`] and maps each
/// [`RoutingBackend`] operation onto the SAME argv the combiner issued
/// Before (wire-compatible — the scripted-runner tests keep
/// Asserting the exact command strings). Generic over the runner so
/// Tests can wrap `&mut ScriptedRunner` while production owns a
/// `SubprocessRunner` (or creates one per dual-side thread).
///
/// Every instance carries a [`LegacyBranchTable`]: `new` gives it a
/// PRIVATE one (single-instance usage), while
/// [`PactlBackend::with_branches`] shares one across the session's
/// factory so the combiner's loopbacks and the barrier's gates meet in
/// the same table. The per-branch operations touch the backend's OWN
/// objects only — the branch's null sink (the loopback source) —
/// never the loopback targets (the user's devices).
pub struct PactlBackend<R: PactlRunner> {
    runner: R,
    protocol: PactlProtocol,
    branches: Arc<Mutex<LegacyBranchTable>>,
    /// The channel maps a live channel-selection apply recreates the
    /// loopback with (`left` / `right`; `both` omits the argument) —
    /// the same `AUDIO.CHANNEL_MAP_*` strings the combiner seeds.
    channel_maps: (String, String),
}

/// The TYPED outcome of a verified legacy-pactl mute operation (and
/// of the observed-mute listing it reads back). The classification is
/// carried by the VARIANT — no consumer matches error display text
/// (the pre-typing shape pruned "vanished" branches by `contains`
/// over the error string, which a wording change or an unrelated
/// failure carrying the same words would silently reroute).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuteVerifyError {
    /// The listing itself FAILED (pactl missing, the audio server
    /// unreachable, a non-zero exit): the sink's presence is UNKNOWN,
    /// never "gone". `verb` keeps the diagnostic context (which
    /// command failed).
    ListingFailed { verb: String },
    /// A SUCCESSFUL listing does not name the sink: it is PROVEN gone
    /// from the server graph (its route left with it). This is the
    /// only evidence on which a vanished-branch prune may act.
    SinkNotListed { sink: String },
    /// The listing answered, but the observed state disagrees with the
    /// requested one (the write did not land).
    Disagreement {
        sink: String,
        asked: bool,
        observed: bool,
    },
}

impl std::fmt::Display for MuteVerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The HISTORICAL strings, preserved verbatim: logs, the
        // combiner's error reports and the tests that assert user-
        // visible wording keep reading exactly as before.
        match self {
            MuteVerifyError::ListingFailed { verb } => {
                write!(f, "the audio server is unreachable: `{verb}` failed")
            }
            MuteVerifyError::SinkNotListed { sink } => write!(
                f,
                "set-sink-mute on '{sink}' is unverifiable: the sink is not in the \
                 server's listing"
            ),
            MuteVerifyError::Disagreement {
                sink,
                asked,
                observed,
            } => write!(
                f,
                "set-sink-mute on '{sink}' did not land (asked {}, observed {})",
                if *asked { "mute" } else { "unmute" },
                if *observed { "mute" } else { "unmute" },
            ),
        }
    }
}

impl std::error::Error for MuteVerifyError {}

impl<R: PactlRunner> PactlBackend<R> {
    /// The branch table, POISON-TOLERANT: the table is plain
    /// bookkeeping data (a list plus two scalars); a panic in one
    /// caller must not cascade into panics in every later gate
    /// operation — the audio path keeps running on the last
    /// consistent contents.
    fn table(&self) -> std::sync::MutexGuard<'_, LegacyBranchTable> {
        self.branches.lock_recover()
    }

    /// The topology TRANSACTION lock handle (see
    /// [`LegacyBranchTable::txn`]). An Arc clone is taken through the
    /// table (one short access), so a guard held for a whole
    /// transaction never pins the table lock — lock order is always
    /// txn first, table second.
    fn txn_lock(&self) -> std::sync::Arc<std::sync::Mutex<()>> {
        self.branches.lock_recover().txn.clone()
    }

    pub fn new(runner: R, protocol: PactlProtocol) -> Self {
        PactlBackend {
            runner,
            protocol,
            branches: Arc::new(Mutex::new(LegacyBranchTable::default())),
            channel_maps: (
                "front-left,front-left".to_owned(),
                "front-right,front-right".to_owned(),
            ),
        }
    }

    /// The branch-aware constructor: one SHARED table (every instance
    /// the session's factory hands out sees the same branches) and
    /// the topology's channel maps.
    pub fn with_branches(
        runner: R,
        protocol: PactlProtocol,
        channel_map_left: &str,
        channel_map_right: &str,
        branches: Arc<Mutex<LegacyBranchTable>>,
    ) -> Self {
        PactlBackend {
            runner,
            protocol,
            branches,
            channel_maps: (channel_map_left.to_owned(), channel_map_right.to_owned()),
        }
    }

    /// Recover the wrapped runner (test assertions).
    pub fn into_inner(self) -> R {
        self.runner
    }

    /// The verified rollback both failure paths share: drive every
    /// branch named in `targets` to `muted`, VERIFYING each, and
    /// return whether the whole set ended verified in that state.
    /// `all_branches` is the full snapshot — when the rollback drives
    /// a branch the failed pass had left UNKNOWN, that branch counts
    /// toward the verified outcome only if it verifies here.
    fn rollback_to(
        &mut self,
        targets: &[&LegacyBranch],
        muted: bool,
        all_branches: &[LegacyBranch],
    ) -> bool {
        let mut verified_all = true;
        for branch in all_branches {
            let needs_rollback = targets.iter().any(|t| t.source == branch.source);
            if !needs_rollback {
                continue;
            }
            // A sink PROVEN absent from a successful listing needs no
            // rollback at all — its route left the graph with it, so
            // its mute state is moot (and an unmute attempt on it
            // could never verify). A sink already in the target state
            // (verified) needs none either. Only a listed sink in the
            // wrong state — or one whose state is UNKNOWN (the listing
            // itself failed) — is driven and verified.
            match self.observed_mute(&branch.source) {
                Ok(None) => continue, // proven gone: nothing to roll back
                Ok(Some(observed)) if observed == muted => continue, // already there
                _ => {}
            }
            if self.mute_sink_verified(&branch.source, muted).is_err() {
                verified_all = false;
            }
        }
        verified_all
    }

    fn argv(&self, prefix: &[String], rest: &[String]) -> Vec<String> {
        let mut argv = Vec::with_capacity(prefix.len() + rest.len());
        argv.extend(prefix.iter().cloned());
        argv.extend(rest.iter().cloned());
        argv
    }

    /// The full (non-short) `pactl list sinks` argv — the observation
    /// path (name + mute) for [`RoutingBackend::routing_gate_state`]
    /// and [`RoutingBackend::observe_sink`].
    fn list_sinks_full_argv(&self) -> Vec<String> {
        let mut full = self.protocol.list_short_sinks.clone();
        full.retain(|arg| arg != "short");
        full
    }

    /// `set-sink-mute name 1|0` through the configured protocol.
    fn mute_sink(&mut self, name: &str, muted: bool) -> Result<(), String> {
        if self.protocol.set_sink_mute.is_empty() {
            return Err("the protocol carries no set-sink-mute verb".into());
        }
        self.runner.run(&self.argv(
            &self.protocol.set_sink_mute,
            &[
                name.to_owned(),
                if muted { "1".into() } else { "0".to_owned() },
            ],
        ));
        Ok(())
    }

    /// [`Self::mute_sink`] VERIFIED: the legacy runner returns only the
    /// command's stdout (no exit status, no spawn-success signal -
    /// `pactl` refusing to run, a missing server or an unknown sink
    /// all look identical to success), so the OBSERVED mute state is
    /// the only truth a hold/release can be built on. The read-back
    /// walks the same full listing [`Self::observed_mute`] uses for
    /// the gate's state report; a mute that did not land - or a sink
    /// that left the graph - is an error, never a silent "held".
    ///
    /// The error is TYPED ([`MuteVerifyError`]): the caller that
    /// needs to distinguish "the sink is proven gone from a
    /// successful listing" (the vanished-sink prune) from "the
    /// listing itself failed" (an unreachable server) matches the
    /// VARIANT — never the error's display text.
    fn mute_sink_verified(&mut self, name: &str, muted: bool) -> Result<(), MuteVerifyError> {
        // The WRITE's own failures (a protocol without the verb) cross
        // into the typed error here — the one conversion point; the
        // runner's legacy shape reports write failures through the
        // read-back below (a command that cannot run reads as "no
        // output", which the listing's success/failure distinguishes).
        self.mute_sink(name, muted)
            .map_err(|e| MuteVerifyError::ListingFailed {
                verb: format!("set-sink-mute ({e})"),
            })?;
        match self.observed_mute(name)? {
            Some(observed) if observed == muted => Ok(()),
            Some(observed) => Err(MuteVerifyError::Disagreement {
                sink: name.to_owned(),
                asked: muted,
                observed,
            }),
            None => Err(MuteVerifyError::SinkNotListed {
                sink: name.to_owned(),
            }),
        }
    }

    /// One sink's OBSERVED state from the full listing: `Some((present,
    /// muted))` for a listed sink, `None` when it is not in the graph.
    /// The parse walks `Name:`/`Mute:` lines the same way
    /// [`RoutingBackend::describe_sinks`] walks `Name:`/`Description:`.
    fn observed_mute(&mut self, name: &str) -> Result<Option<bool>, MuteVerifyError> {
        // A FAILED listing (pactl missing, audio server unreachable,
        // non-zero exit) is an ERROR — never "the sink is gone". Only
        // a SUCCESSFUL listing that does not name the sink means
        // absent (the pre-try_run shape read a dead server as "every
        // sink vanished", which the release path then pruned for).
        let out = self
            .runner
            .try_run(&self.list_sinks_full_argv())
            .map_err(|_| MuteVerifyError::ListingFailed {
                verb: "pactl list sinks".to_owned(),
            })?;
        let mut current: Option<String> = None;
        let mut found: Option<bool> = None;
        for line in out.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("Name:") {
                current = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("Mute:") {
                let muted = rest.trim().eq_ignore_ascii_case("yes");
                if current.as_deref() == Some(name) {
                    found = Some(muted);
                }
            }
        }
        Ok(found)
    }
}

impl<R: PactlRunner> RoutingBackend for PactlBackend<R> {
    fn id(&self) -> &'static str {
        "legacy-pactl"
    }

    fn describe(&self) -> String {
        "legacy pactl subprocess backend (program via AUDIO.PACTL_CMD, protocol from AUDIO.PACTL_*)"
            .to_owned()
    }

    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        let out = self.runner.run(&self.protocol.list_short_sinks);
        Ok(crate::combiner::short_sink_names(&out)
            .into_iter()
            .map(|name| SinkInfo {
                name,
                description: None,
            })
            .collect())
    }

    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        // The full (non-short) listing carries Name: and Description:.
        // Derived from the configured list-short argv by dropping the
        // "short" token, so a customized spelling stays consistent.
        let mut full = self.protocol.list_short_sinks.clone();
        full.retain(|arg| arg != "short");
        let out = self.runner.run(&full);
        if out.is_empty() {
            return Err("pactl list sinks returned no output".into());
        }
        let mut sinks = Vec::new();
        let mut name: Option<String> = None;
        let mut description: Option<String> = None;
        for line in out.lines() {
            // The full listing indents property lines with a tab.
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("Name:") {
                if let (Some(n), Some(d)) = (name.take(), description.take()) {
                    sinks.push(SinkInfo {
                        name: n,
                        description: Some(d),
                    });
                }
                name = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("Description:") {
                description = Some(rest.trim().to_owned());
            }
        }
        if let (Some(n), d) = (name.take(), description.take()) {
            sinks.push(SinkInfo {
                name: n,
                description: d,
            });
        }
        Ok(sinks)
    }

    fn default_sink(&mut self) -> Result<Option<String>, String> {
        let out = self.runner.run(&self.protocol.get_default_sink);
        let name = out.trim();
        if name.is_empty() {
            return Ok(None);
        }
        Ok(Some(name.to_owned()))
    }

    fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String> {
        let out = self.runner.run(&self.protocol.list_short_modules);
        let mut modules = Vec::new();
        for line in out.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 2 {
                continue;
            }
            modules.push(ForeignModule {
                id: cols[0].trim().to_owned(),
                name: cols[1].trim().to_owned(),
                argument: cols.get(2).copied().unwrap_or("").trim().to_owned(),
            });
        }
        Ok(modules)
    }

    fn create_null(&mut self, spec: &NullSpec) -> Result<String, String> {
        let argv = self.argv(
            &self.protocol.load_module,
            &[
                self.protocol.module_null_sink.clone(),
                format!("{}={}", self.protocol.param_sink_name, spec.name),
                description_property(&self.protocol.param_description, &spec.description),
            ],
        );
        let out = self.runner.run(&argv);
        parse_module_id(&out)
            .ok_or_else(|| "pactl load-module module-null-sink returned no module id".to_owned())
    }

    fn create_loopback(&mut self, spec: &LoopbackSpec) -> Result<String, String> {
        // A topology TRANSACTION: registered (and possibly born-held
        // muted) as one step against hold/release (LegacyBranchTable::txn).
        let _txn_arc = self.txn_lock();
        let _txn = _txn_arc.lock_recover();
        let mut rest = vec![
            self.protocol.module_loopback.clone(),
            // The spec carries the null-sink name; the legacy wire
            // Format appends the protocol's monitor suffix.
            format!(
                "{}={}{}",
                self.protocol.param_source, spec.source, self.protocol.source_monitor_suffix
            ),
            format!("{}={}", self.protocol.param_sink, spec.sink),
            format!("{}={}", self.protocol.param_latency_msec, spec.latency_msec),
        ];
        if let Some(volume) = &spec.volume {
            // Empty LOOPBACK_VOLUME (the default) omits the argument:
            // PulseAudio's module-loopback and newer PipeWire reject an
            // Unknown 'volume' key.
            rest.push(format!("{}={}", self.protocol.param_volume, volume));
        }
        if let Some(map) = &spec.channel_map {
            rest.push(format!("{}={}", self.protocol.param_channel_map, map));
        }
        let argv = self.argv(&self.protocol.load_module, &rest);
        let out = self.runner.run(&argv);
        match parse_module_id(&out) {
            Some(lid) => {
                // The branch registration: every per-branch operation
                // (the gate's mute, the software gain, the channel
                // selection) resolves the branch through the table.
                let was_held;
                {
                    let mut table = self.table();
                    was_held = table.held();
                    table.branches.retain(|b| b.loopback_id != lid);
                    table.branches.push(LegacyBranch {
                        source: spec.source.clone(),
                        target: spec.sink.clone(),
                        latency_msec: spec.latency_msec,
                        volume: spec.volume.clone(),
                        channel_map: spec.channel_map.clone(),
                        loopback_id: lid.clone(),
                    });
                }
                if was_held {
                    // A branch materialized while the gate is held is
                    // BORN held: without this the new route ran open
                    // until the next hold/release pass reached it (the
                    // 0% null-sink creation volume is the backstop that
                    // kept it silent, but the GATE's own invariant — a
                    // held gate mutes every branch — is restored here).
                    // VERIFIED, and a failure is FATAL to the branch:
                    // the caller opens the null sink to 100% once
                    // create returns Ok — a branch whose mute could not
                    // be verified must never reach that (it would run
                    // open under a held gate). The branch registration
                    // is rolled back and the fresh loopback unloaded:
                    // no route, no silent claim, the start reports the
                    // failure and the recovery path retries.
                    if let Err(e) = self.mute_sink_verified(&spec.source, true) {
                        {
                            let mut table = self.table();
                            table.branches.retain(|b| b.loopback_id != lid);
                        }
                        let _ = self.unload(&lid);
                        return Err(format!(
                            "branch '{}' was created under a held gate but its mute \
                             could not be verified: {e}",
                            spec.source
                        ));
                    }
                }
                Ok(lid)
            }
            None => Err("pactl load-module module-loopback returned no module id".to_owned()),
        }
    }

    fn create_combined(&mut self, spec: &CombineSpec) -> Result<String, String> {
        let argv = self.argv(
            &self.protocol.load_module,
            &[
                self.protocol.module_combine_sink.clone(),
                format!("{}={}", self.protocol.param_sink_name, spec.name),
                format!("{}={}", self.protocol.param_slaves, spec.slaves.join(",")),
                description_property(&self.protocol.param_description, &spec.description),
            ],
        );
        let out = self.runner.run(&argv);
        parse_module_id(&out)
            .ok_or_else(|| "pactl load-module module-combine-sink returned no module id".to_owned())
    }

    fn set_default_sink(&mut self, sink: &str) -> Result<(), String> {
        self.runner
            .run(&self.argv(&self.protocol.set_default_sink, &[sink.to_owned()]));
        Ok(())
    }

    fn sink_volume_percent(&mut self, sink: &str) -> Result<Option<u32>, String> {
        let argv = self.argv(&self.protocol.get_sink_volume, &[sink.to_owned()]);
        let out = self.runner.run(&argv);
        Ok(extract_volume_percent(&out).and_then(|v| v.parse().ok()))
    }

    fn set_sink_volume_percent(&mut self, sink: &str, percent: u32) -> Result<(), String> {
        let argv = self.argv(
            &self.protocol.set_sink_volume,
            &[
                sink.to_owned(),
                format!("{percent}{}", self.protocol.volume_suffix),
            ],
        );
        self.runner.run(&argv);
        Ok(())
    }

    fn unload(&mut self, id: &str) -> Result<(), String> {
        self.runner
            .run(&self.argv(&self.protocol.unload_module, &[id.to_owned()]));
        // The route is gone: the branch leaves the table (a stale
        // entry would keep the gate muting a dead sink and the
        // channel apply recreating a dead route).
        self.branches
            .lock_recover()
            .branches
            .retain(|b| b.loopback_id != id);
        Ok(())
    }

    // -- the per-branch surface (the legacy implementations) ---------

    /// HOLD: mute every branch's null sink (the loopback source) — the
    /// monitor then delivers silence while the route stays up, the
    /// legacy equivalent of the native frame gate. MUTE, not volume
    /// 0: the flag composes with the branch software gain (a release
    /// never stomps a user attenuation). Every mute is VERIFIED by
    /// read-back; a hold that did not fully land commits NOTHING (no
    /// generation bump, `held` stays false) and returns the first
    /// failure — the barrier logs it and the next hold/release can
    /// retry onto the branches that did take the mute.
    fn routing_gate_hold(&mut self) -> Result<u64, String> {
        // A topology TRANSACTION: the snapshot-mute-commit sequence is
        // atomic against branch creation (LegacyBranchTable::txn).
        let _txn_arc = self.txn_lock();
        let _txn = _txn_arc.lock_recover();
        // The INTENT publishes at transaction START, not at commit: a
        // create_loopback serialized INSIDE this window must see the
        // hold and mute its branch at creation. Committing `held` only
        // at the end left exactly that racing branch OPEN under a
        // committed hold. A failed hold rolls the intent back with its
        // mutes.
        self.table().status = GateStatus::Held; // the intent (rolled back below on failure)
        let branches: Vec<LegacyBranch> = self.table().branches.clone();
        // The rollback candidate set: a branch goes in when a mute MAY
        // have landed — either verified (the `Ok` arm) or UNKNOWN (the
        // set-sink-mute ran and the VERIFICATION failed: the audio
        // server became unreachable between the write and the listing,
        // or the read-back disagreed for a reason the listing could
        // not clarify). Treating an unverified mute as "did not
        // happen" (the pre-round-4 shape) left branch C muted forever
        // while the table said Released.
        let mut maybe_muted: Vec<&LegacyBranch> = Vec::new();
        let mut first_err = None;
        for branch in &branches {
            match self.mute_sink_verified(&branch.source, true) {
                Ok(()) => maybe_muted.push(branch),
                Err(e) => {
                    maybe_muted.push(branch); // UNKNOWN, not unchanged
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            // ROLLBACK — verified, and over EVERY branch whose mute
            // may have landed. A rollback unmute that itself cannot be
            // VERIFIED is not papered over: the gate lands in
            // Degraded (never a silent Released), the barrier logs it,
            // and the next gate operation re-verifies every branch.
            let rollback_ok = self.rollback_to(&maybe_muted, false, &branches);
            let mut table = self.table();
            table.status = if rollback_ok {
                GateStatus::Released
            } else {
                GateStatus::Degraded
            };
            return Err(format!(
                "hold failed: {e}; rollback {}verified",
                if rollback_ok { "" } else { "could NOT be " }
            ));
        }
        let mut table = self.table();
        table.generation += 1;
        table.status = GateStatus::Held;
        Ok(table.generation)
    }

    /// RELEASE: unmute every branch's null sink — the route's gain is
    /// whatever the software volume last left it at. The same
    /// verified-commit discipline as the hold: a failed UNMUTE (which
    /// would leave the audio muted with no error) is reported, and
    /// the table keeps `held=true` so the next release retries.
    fn routing_gate_release(&mut self) -> Result<u64, String> {
        // A topology TRANSACTION: the unmute-prune-commit sequence is
        // atomic against branch creation (LegacyBranchTable::txn) —
        // a create racing a release cannot be born into a gate that
        // stopped existing mid-unmute.
        let _txn_arc = self.txn_lock();
        let _txn = _txn_arc.lock_recover();
        let branches: Vec<LegacyBranch> = self.table().branches.clone();
        let mut dead: Vec<&str> = Vec::new();
        // The rollback candidate set: every branch whose unmute MAY
        // have landed — verified (the `Ok` arm) or UNKNOWN (the write
        // ran, the verification failed). The pre-round-4 shape kept
        // `held=true` and returned, leaving branches A and B AUDIBLE
        // while the gate claimed a hold.
        let mut maybe_unmuted: Vec<&LegacyBranch> = Vec::new();
        let mut first_err = None;
        for branch in &branches {
            match self.mute_sink_verified(&branch.source, false) {
                Ok(()) => maybe_unmuted.push(branch),
                // A null sink that LEFT the server graph — PROVEN by a
                // successful listing that does not name it — is not a
                // failed release: its loopback route is gone with it
                // (an unload, an audio-server rebuild). Prune the
                // branch so the table matches reality. An UNREACHABLE
                // server (`ListingFailed`, its own arm below) is NOT
                // this case: it must not prune (the sinks are
                // presumably still there and still muted). The match
                // is on the TYPED variant — a wording change or an
                // unrelated failure can never reroute this decision
                // (the pre-typing shape matched `contains` over the
                // error's display text).
                Err(MuteVerifyError::SinkNotListed { .. }) => {
                    dead.push(&branch.source);
                }
                Err(e) => {
                    maybe_unmuted.push(branch); // UNKNOWN, not unchanged
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !dead.is_empty() {
            let mut table = self.table();
            table
                .branches
                .retain(|b| !dead.contains(&b.source.as_str()));
        }
        let mut table = self.table();
        match first_err {
            Some(e) => {
                // ROLLBACK — verified re-mute of every branch the
                // release may have opened. Verified: the gate honestly
                // reports Held again. Unverifiable: Degraded, never a
                // silent "held" (the barrier retries the release and
                // the next hold/release re-verifies every branch).
                drop(table);
                let rollback_ok = self.rollback_to(&maybe_unmuted, true, &branches);
                let mut table = self.table();
                table.status = if rollback_ok {
                    GateStatus::Held
                } else {
                    GateStatus::Degraded
                };
                Err(format!(
                    "release failed: {e}; rollback {}verified",
                    if rollback_ok { "" } else { "could NOT be " }
                ))
            }
            None => {
                table.generation += 1;
                table.status = GateStatus::Released;
                Ok(table.generation)
            }
        }
    }

    /// The observed branch state: `present` = the null sink is in the
    /// server graph, `streaming` = the route is registered (the
    /// loopback exists — the legacy stream), `gated` = the null
    /// sink's OBSERVED mute flag. The frame counters stay 0 — pactl
    /// has no per-route counters.
    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        // The branch list and the generation are read under ONE lock
        // acquisition - with two, a hold/release could slip between
        // them and pair the new generation with the old branch list
        // (an inconsistent snapshot).
        let (branches, generation) = {
            let table = self.table();
            (table.branches.clone(), table.generation)
        };
        let mut reports = Vec::with_capacity(branches.len());
        for branch in &branches {
            // One listing read answers both: None = the null sink is
            // gone (not present), Some(muted) = present + the gate's
            // observed state. The typed listing failure crosses the
            // trait's String boundary HERE (one conversion point).
            let observed = self
                .observed_mute(&branch.source)
                .map_err(|e| e.to_string())?;
            reports.push(BranchReport {
                id: branch.loopback_id.clone(),
                source: branch.source.clone(),
                target: branch.target.clone(),
                present: observed.is_some(),
                streaming: observed.is_some(),
                frames_in: 0,
                frames_out: 0,
                frames_gated: 0,
                frames_starved: 0,
                frames_dropped: 0,
                gated: observed.unwrap_or(false),
                generation,
            });
        }
        Ok(RoutingGateSnapshot {
            generation,
            branches: reports,
        })
    }

    /// The branch software gain: ONE linear amplitude applied to every
    /// branch's null sink (the loopback source). The pulse CLI percent
    /// is the CUBIC display scale, so the linear converts through the
    /// cube root before it is written (`0.6` linear ≈ `84%` pulse).
    /// The loopback targets (the user's devices) are never touched —
    /// the legacy fallback that wrote them was the audible-artifact
    /// source (the Python original only ever saves/restores their
    /// original percent around the session).
    fn set_branch_volume(&mut self, linear: f32) -> Result<(), String> {
        let percent = linear_to_cubic_percent(linear.clamp(0.0, 1.0));
        let branches: Vec<LegacyBranch> = self.table().branches.clone();
        if branches.is_empty() {
            // No live branches: no audible path carries the gain — a
            // no-op, NOT a refusal (a refusal would send the caller
            // down the legacy sink-volume fallback, which writes the
            // combined sink on every slider move: the combine-module
            // rebalance is the audible artifact). The routing start
            // re-applies the percent once branches exist.
            return Ok(());
        }
        for branch in &branches {
            self.set_sink_volume_percent(&branch.source, percent)?;
        }
        Ok(())
    }

    /// The LIVE channel selection: recreate the branch's loopback with
    /// the new channel map (unload + load — the same shape a latency
    /// change takes; one brief quiet transition, no ASHA restart).
    fn set_branch_channel(&mut self, source: &str, mode: ChannelMode) -> Result<(), String> {
        let branch = {
            let table = self.table();
            table
                .branches
                .iter()
                .find(|b| b.source == source)
                .cloned()
                .ok_or_else(|| format!("no live branch routes from {source}"))?
        };
        let channel_map = match mode {
            ChannelMode::LeftOnly => Some(self.channel_maps.0.clone()),
            ChannelMode::RightOnly => Some(self.channel_maps.1.clone()),
            ChannelMode::Both => None,
        };
        let spec = LoopbackSpec {
            source: branch.source.clone(),
            sink: branch.target.clone(),
            latency_msec: branch.latency_msec,
            volume: branch.volume.clone(),
            channel_map,
        };
        // unload() deregisters the old route; create_loopback()
        // re-registers the recreated one with the new map.
        self.unload(&branch.loopback_id)?;
        self.create_loopback(&spec).map(|_| ())
    }

    /// Observe one sink's effective volume state from the full
    /// listing: the pulse percent (cubic scale) converted to the
    /// linear amplitude, the mute flag, and `hardware: false` — pactl
    /// cannot see the device-route hardware marker, so the claim is
    /// never made through it. The parse collects whole sink blocks
    /// first (`Sink #N` headers flush), then matches the name.
    fn observe_sink(&mut self, name: &str) -> Result<Option<SinkObservation>, String> {
        let out = self.runner.run(&self.list_sinks_full_argv());
        if out.is_empty() {
            return Ok(None);
        }
        // (name, muted, percent, channels) per sink block.
        let mut blocks: Vec<(String, bool, Option<u32>, usize)> = Vec::new();
        let mut current: Option<(String, bool, Option<u32>, usize)> = None;
        for line in out.lines() {
            let line = line.trim();
            if line.starts_with("Sink #") {
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
            } else if let Some(rest) = line.strip_prefix("Name:") {
                if current.is_none() {
                    current = Some((rest.trim().to_owned(), false, None, 0));
                }
            } else if let Some(block) = current.as_mut() {
                if let Some(rest) = line.strip_prefix("Mute:") {
                    block.1 = rest.trim().eq_ignore_ascii_case("yes");
                } else if let Some(rest) = line.strip_prefix("Volume:") {
                    // "Volume: front-left: 65536 / 100% / -0.00 dB, ..."
                    block.3 = rest.matches("front-").count().max(1);
                    if let Some(percent) = extract_volume_percent(rest) {
                        block.2 = percent.parse().ok();
                    }
                }
            }
        }
        if let Some(block) = current.take() {
            blocks.push(block);
        }
        Ok(blocks.into_iter().find(|(sink, _, _, _)| sink == name).map(
            |(_, muted, percent, channels)| SinkObservation {
                linear: cubic_percent_to_linear(percent.unwrap_or(100)),
                channels,
                muted,
                hardware: false,
            },
        ))
    }

    /// `set-sink-mute name 1|0` (the mirroring path's mute
    /// propagation).
    fn set_sink_mute(&mut self, name: &str, muted: bool) -> Result<(), String> {
        self.mute_sink(name, muted)
    }

    /// The LINEAR amplitude through the pulse CLI: the cubic display
    /// percent is the wire format, so the linear converts through the
    /// cube root first — the observed linear and the written linear
    /// stay the same number across the boundary.
    fn set_sink_volume_linear(&mut self, name: &str, linear: f32) -> Result<(), String> {
        let percent = linear_to_cubic_percent(linear.clamp(0.0, 1.0));
        self.set_sink_volume_percent(name, percent)
    }

    /// The legacy volume probe: `node_verified` = the sink is in the
    /// server graph (the full listing); `hardware` = false — pactl
    /// cannot verify a hardware-flagged device route, so the probe
    /// never claims it and Auto mode falls to the (now working)
    /// branch software gain.
    fn probe_output_volume(&mut self, targets: &[String]) -> Result<VolumeProbeReport, String> {
        let out = self.runner.run(&self.list_sinks_full_argv());
        let listed: Vec<String> = out
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("Name:")
                    .map(|n| n.trim().to_owned())
            })
            .collect();
        let caps = targets
            .iter()
            .map(|target| TargetVolumeCaps {
                target: target.clone(),
                node_verified: listed.iter().any(|name| name == target),
                hardware: false,
            })
            .collect();
        Ok(VolumeProbeReport { targets: caps })
    }
}
