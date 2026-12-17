// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The monitor's D-Bus signal loop.

use super::*;

/// Real bluetoothd emits a large teardown burst (70+ InterfacesRemoved /
/// PropertiesChanged signals for one aid's GATT tree). zbus's broadcast
/// sender blocks the connection's socket reader when a subscription queue
/// fills, so the default 64-slot queue can deadlock the connection while
/// the monitor is awaiting a D-Bus enumeration reply.
const MONITOR_SIGNAL_QUEUE_CAPACITY: usize = 4096;

impl Monitor {
    pub(super) fn run(&self) -> zbus::Result<()> {
        // The signal loop runs on a current-thread tokio runtime so the
        // Four streams can be selected and shutdown can wake it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| zbus::Error::Failure(format!("monitor runtime: {e}")))?;
        // (self is borrowed for the thread's lifetime; the join in
        // Stop happens before the Arc can drop.)
        rt.block_on(self.signal_loop())
    }

    async fn signal_loop(&self) -> zbus::Result<()> {
        // BlueZ restart detection: watch the org.bluez name owner.
        let mut name_changes = zbus::MessageStream::for_match_rule(
            zbus::match_rule::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender("org.freedesktop.DBus")?
                .path("/org/freedesktop/DBus")?
                .interface("org.freedesktop.DBus")?
                .member("NameOwnerChanged")?
                .build(),
            &self.async_conn,
            Some(MONITOR_SIGNAL_QUEUE_CAPACITY),
        )
        .await?;

        // InterfacesAdded/InterfacesRemoved: delivered by the daemon's
        // ObjectManager, which stock bluetoothd serves at the bus ROOT
        // ("/") while the mock and some setups serve it at
        // /org/bluez — a path-bound proxy subscription would miss one
        // Of the two layouts, so these match rules are deliberately
        // PATH-UNCONSTRAINED (sender + interface + member only).
        let mut added = zbus::MessageStream::for_match_rule(
            zbus::match_rule::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(self.settings.service_name.as_str())?
                .interface(self.settings.object_manager_iface.as_str())?
                .member("InterfacesAdded")?
                .build(),
            &self.async_conn,
            Some(MONITOR_SIGNAL_QUEUE_CAPACITY),
        )
        .await?;
        let mut removed = zbus::MessageStream::for_match_rule(
            zbus::match_rule::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(self.settings.service_name.as_str())?
                .interface(self.settings.object_manager_iface.as_str())?
                .member("InterfacesRemoved")?
                .build(),
            &self.async_conn,
            Some(MONITOR_SIGNAL_QUEUE_CAPACITY),
        )
        .await?;
        // Wildcard PropertiesChanged: a proxy-scoped receive_signal
        // Would only match the proxy's own path, not every device's.
        let rule = zbus::match_rule::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(self.settings.properties_iface.as_str())?
            .member("PropertiesChanged")?
            .sender(self.settings.service_name.as_str())?
            .path_namespace("/org/bluez")?
            .build();
        let mut props_changed = zbus::MessageStream::for_match_rule(
            rule,
            &self.async_conn,
            Some(MONITOR_SIGNAL_QUEUE_CAPACITY),
        )
        .await?;

        // Initial enumeration.
        self.enumerate().await?;
        // The initial observation is the baseline (already reflected in
        // queryable state), not a transition event. Marking it reported
        // here also covers a startup with NO adapter object: a later
        // adapter appearance must emit its first AdapterPowerChanged.
        self.adapter_power_reported
            .store(true, std::sync::atomic::Ordering::SeqCst);

        // Readiness: every subscription is installed and the initial
        // Object set was published; unblock start.
        if let Some(tx) = self.ready_tx.lock_recover().take() {
            let _ = tx.send(Ok(()));
        }

        let stop = Arc::clone(&self.stop);
        loop {
            tokio::select! {
                _ = stop.notified() => break,
                Some(Ok(msg)) = name_changes.next() => {
                    let body = msg.body();
                    if let Ok((name, old, new)) =
                        body.deserialize::<(String, String, String)>()
                    {
                        // ANY owner change of the org.bluez name (gone,
                        // Back, or swapped) invalidates every cache —
                        // The Python `_bluez_owner_changed` contract.
                        // The adapter state becomes unavailable/OFF and
                        // its generation moves so pending operations and
                        // reconnect workers suspend until the new owner's
                        // authoritative adapter state is observed.
                        if name == self.settings.service_name.as_str() && old != new {
                            let epoch = self.resolver.invalidate_all();
                            self.reported_ready.lock_recover().clear();
                            let path = self.adapter.lock_recover().clone();
                            let _ = self.adapter_power.observe_properties(
                                path,
                                None,
                                "bluez-owner-changed",
                            );
                            //: the adapter state may reset with
                            // The daemon — wake any power-preflight
                            // Waiter at once.
                            self.bump_adapter_watch();
                            // r15: a BlueZ restart re-enumerates every
                            // device object — the fresh Connected /
                            // ServicesResolved state must wake the
                            // device waiters too.
                            self.bump_device_watch();
                            self.connect_gate.notify_device_event();
                            // With a new owner, re-enumerate BEFORE the
                            // Event so consumers observing the restart
                            // Already see the fresh object set; with no
                            // Owner (BlueZ gone) there is nothing to
                            // Enumerate.
                            if !new.is_empty() {
                                self.enumerate().await?;
                            }
                            self.emit(MonitorEvent::BluezRestarted {
                                epoch,
                                back: !new.is_empty(),
                            });
                        }
                    }
                }
                Some(Ok(msg)) = added.next() => {
                    let body = msg.body();
                    // InterfacesAdded carries (oa{sa{sv}}): interface
                    // Name -> property -> variant. (A flat
                    // HashMap<String, Value> would never deserialize
                    // The real BlueZ signature.)
                    if let Ok((path, ifaces)) = body
                        .deserialize::<(ObjectPath<'_>, HashMap<String, HashMap<String, Value>>)>()
                    {
                        if ifaces.contains_key(self.settings.adapter_iface.as_str()) {
                            let path = path.to_string();
                            let (is_primary, tracked_now) = {
                                let mut tracked = self.adapter.lock_recover();
                                let is_primary =
                                    tracked.is_none() || tracked.as_deref() == Some(&path);
                                if is_primary && tracked.is_none() {
                                    *tracked = Some(path.clone());
                                }
                                (is_primary, tracked.clone())
                            };
                            self.adapter_was_seen.store(
                                true,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            if is_primary {
                                let (powered, power_state, had_power) = {
                                    let props = ifaces
                                        .get(self.settings.adapter_iface.as_str());
                                    let powered = props
                                        .and_then(|p| p.get("Powered"))
                                        .and_then(|v| v.downcast_ref::<bool>().ok());
                                    let power_state = props
                                        .and_then(|p| p.get("PowerState"))
                                        .and_then(|v| v.downcast_ref::<String>().ok());
                                    (powered, power_state, self.adapter_power.state())
                                };
                                if ifaces.contains_key(self.settings.adapter_iface.as_str()) {
                                    let _ = self.adapter_power.observe_values(
                                        Some(path.clone()),
                                        powered,
                                        power_state,
                                        true,
                                        "adapter-interface-added",
                                    );
                                    if !had_power.is_ready() && self.adapter_power.is_ready() {
                                        let _ = self.enumerate().await;
                                    }
                                } else {
                                    let _ = self.adapter_power.observe_values(
                                        Some(path.clone()),
                                        None,
                                        None,
                                        true,
                                        "adapter-interface-added-no-props",
                                    );
                                }
                                //: a (re)appearing adapter can power
                                // On at once — wake the preflight waiter.
                                self.bump_adapter_watch();
                                self.emit(MonitorEvent::AdapterAdded { path: path.clone() });
                            } else {
                                tracing::debug!(
                                    "[BT-ADAPTER] additional Adapter1 object added at {path}; \
                                     keeping tracked adapter {tracked_now:?}"
                                );
                            }
                        }
                        self.handle_object_change(&path.to_string()).await;
                    }
                }
                Some(Ok(msg)) = removed.next() => {
                    let body = msg.body();
                    if let Ok((path, ifaces)) =
                        body.deserialize::<(ObjectPath<'_>, Vec<String>)>()
                    {
                        if ifaces.contains(&self.settings.adapter_iface) {
                            let path = path.to_string();
                            let (was_tracked, tracked_now) = {
                                let mut tracked = self.adapter.lock_recover();
                                let was_tracked = tracked.as_deref() == Some(path.as_str());
                                if was_tracked {
                                    *tracked = None;
                                }
                                (was_tracked, tracked.clone())
                            };
                            if was_tracked {
                                let _ = self.adapter_power.observe_properties(
                                    None,
                                    None,
                                    "adapter-interface-removed",
                                );
                                //: the tracked adapter vanished —
                                // The preflight must re-resolve the path
                                // On its next wake.
                                self.bump_adapter_watch();
                                self.emit(MonitorEvent::AdapterRemoved { path: path.clone() });
                                // If another Adapter1 object is present, fall back to
                                // it deterministically (multi-adapter systems).
                                let _ = self.enumerate().await;
                                let next = self.adapter.lock_recover().clone();
                                if let Some(next) = next {
                                    self.emit(MonitorEvent::AdapterAdded { path: next });
                                }
                            } else {
                                tracing::debug!(
                                    "[BT-ADAPTER] non-tracked Adapter1 object removed at {path}; \
                                     keeping tracked adapter {tracked_now:?}"
                                );
                            }
                        }
                        self.handle_removed(&path.to_string());
                    }
                }
                Some(Ok(msg)) = props_changed.next() => {
                    let body = msg.body();
                    if let Ok((iface, changed, invalidated)) = body
                        .deserialize::<(String, HashMap<String, Value>, Vec<String>)>()
                    {
                        if iface == self.settings.device_iface
                            // The standard battery service reports its
                            // percentage on the SAME device object: the
                            // same convergence re-read applies it.
                            || iface == "org.bluez.Battery1"
                        {
                            let path = msg
                                .header()
                                .path()
                                .map(|p| p.to_string())
                                .unwrap_or_default();
                            self.handle_device_property(&path, &changed).await;
                        } else if iface == self.settings.adapter_iface {
                            let path = msg
                                .header()
                                .path()
                                .map(|p| p.to_string())
                                .unwrap_or_default();
                            let tracked = self.adapter.lock_recover().clone();
                            // Only signals for the currently tracked
                            // Adapter1 object may mutate power state.
                            // A late signal from an already-removed
                            // adapter path must not resurrect it;
                            // presence is re-established only through
                            // InterfacesAdded/enumeration.
                            let is_tracked = tracked.as_deref() == Some(path.as_str());
                            if is_tracked {
                                let before = self.adapter_power.state();
                                let transition = self.adapter_power.observe_signal(
                                    path.clone(),
                                    &changed,
                                    &invalidated,
                                    "adapter-properties-changed",
                                );
                                // Discovering flip or power restoration:
                                // wake event-driven waiters and forward
                                // the internal scanner event.
                                self.bump_adapter_watch();
                                if !before.is_ready() && self.adapter_power.is_ready() {
                                    // Refresh the device object tree BEFORE
                                    // (re)dispatching recovery work: BlueZ
                                    // may have re-exported devices with
                                    // the adapter power-on.
                                    let _ = self.enumerate().await;
                                } else if transition.changed && !transition.new.state.is_ready() {
                                    self.connect_gate.notify_device_event();
                                }
                                self.emit(MonitorEvent::AdapterPropertiesChanged { path });
                            } else {
                                tracing::debug!(
                                    "[BT-ADAPTER] ignoring PropertiesChanged on \
                                     non-tracked adapter path {path} (tracked={tracked:?})"
                                );
                            }
                        }
                    }
                }
                else => break,
            }
        }
        Ok(())
    }

    /// Full `GetManagedObjects` pass (initial + post-restart).
    async fn enumerate(&self) -> zbus::Result<()> {
        let objects = match self.resolver.managed_objects_async().await {
            Ok(o) => o,
            Err(e) => {
                // Stock bluetoothd serves the ObjectManager at "/" —
                // If NEITHER probe path answered, the monitor is blind:
                // No device can ever be seen. This was a silent warn
                // Before; the manager's startup log now surfaces the
                // Last failure too (see last_enumeration_error).
                tracing::warn!(
                    "GetManagedObjects failed on every ObjectManager path (\"/\" and \
                     \"/org/bluez\"): {e} — the monitor sees no devices; discovery \
                     signals alone cannot classify candidates"
                );
                *self.last_enumeration_error.lock_recover() = Some(e.to_string());
                return Ok(());
            }
        };
        *self.last_enumeration_error.lock_recover() = None;
        self.absorb(&objects);
        Ok(())
    }
}
