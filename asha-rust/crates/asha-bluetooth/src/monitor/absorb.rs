// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Applying enumerated BlueZ objects and RSSI-driven auto-connect.

use super::*;

impl Monitor {
    /// Absorb an object set: track devices, detect ASHA, fire events.
    pub(super) fn absorb(&self, objects: &ManagedObjects) {
        // Track the adapter object for lifecycle events. Multiple
        // adapters can be exported; prefer the configured default slot
        // (`DBUS.DEFAULT_ADAPTER`), keep the current tracked adapter if
        // it is still present, otherwise choose deterministically (first
        // sorted object path). The old random HashMap order could flip
        // between hci0 and hci1 across enumerations.
        let adapters = objects.objects_with(self.settings.adapter_iface.as_str());
        if !adapters.is_empty() {
            self.adapter_was_seen
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let preferred = format!("/org/bluez/{}", self.settings.default_adapter);
            let tracked = self.adapter.lock_recover().clone();
            let mut desired = adapters
                .iter()
                .find(|(p, _)| p == &preferred)
                .map(|(p, _)| p.clone());
            if desired.is_none() {
                if let Some(current) = tracked.as_ref() {
                    if adapters.iter().any(|(p, _)| p == current) {
                        desired = Some(current.clone());
                    }
                }
            }
            let desired = desired.or_else(|| adapters.iter().map(|(p, _)| p.clone()).min());
            if let Some(path) = desired {
                if adapters.len() > 1 {
                    tracing::debug!(
                        "[BT-ADAPTER] multiple adapters enumerated: {:?}; tracking {path}",
                        adapters.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>()
                    );
                }
                *self.adapter.lock_recover() = Some(path.clone());
                if let Some((_, props)) = adapters.iter().find(|(p, _)| p == &path) {
                    let powered = props.get("Powered").and_then(|v| v.as_bool());
                    let power_state = props
                        .get("PowerState")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                    let _ = self.adapter_power.observe_values(
                        Some(path),
                        powered,
                        power_state,
                        true,
                        "enumerate",
                    );
                }
            }
        } else if self
            .adapter_was_seen
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            // No adapter object in the snapshot after one was seen:
            // authoritative OFF / unavailable. Clear the tracked path so
            // path-change invalidation drops resolver caches and the
            // device pass below prunes devices from the vanished
            // adapter.
            let _ = self.adapter.lock_recover().take();
            let _ = self
                .adapter_power
                .observe_properties(None, None, "enumerate-no-adapter");
        }
        self.absorb_devices_only(objects);
    }

    /// Refresh the device object set WITHOUT re-applying adapter power
    /// state (used after an authoritative adapter power-on event when
    /// the object tree is re-read for readiness/sink recovery).
    pub(super) fn absorb_devices_only(&self, objects: &ManagedObjects) {
        // When an adapter has been observed, only devices under the
        // currently tracked adapter are authoritative; devices from a
        // previously tracked adapter path (preferred switch, fallback,
        // or removal) are pruned so stale reconnect workers cannot keep
        // targeting the old path. Standalone monitor usage on a bus
        // without any Adapter1 object preserves the historical global
        // device tracking.
        let adapter_seen = self
            .adapter_was_seen
            .load(std::sync::atomic::Ordering::Relaxed);
        let prefix = if adapter_seen {
            self.adapter
                .lock_recover()
                .as_ref()
                .map(|p| format!("{p}/"))
        } else {
            None
        };
        let mut accepted_paths = std::collections::HashSet::new();
        for (path, props) in objects.objects_with(self.settings.device_iface.as_str()) {
            if adapter_seen {
                let Some(prefix) = prefix.as_deref() else {
                    continue;
                };
                if !path.starts_with(prefix) {
                    continue;
                }
            }
            accepted_paths.insert(path.clone());
            let mut device = BluezDevice::from_managed(&path, props);
            device.characteristics =
                objects.characteristics_of(&path, &self.settings.gatt_char_iface);
            device.battery = objects.battery_of(&path);
            self.absorb_device(device);
        }
        let stale_paths: Vec<String> = self
            .devices
            .lock_recover()
            .values()
            .filter(|d| !accepted_paths.contains(&d.path))
            .map(|d| d.path.clone())
            .collect();
        for path in stale_paths {
            self.handle_removed(&path);
        }
    }

    pub(super) fn absorb_device(&self, device: BluezDevice) {
        let mac = device.mac.clone();
        let is_asha = device.is_asha();
        let name_match = device_filter_matches(&self.name_filters(), &device.alias, &device.mac);
        // R2: an ASHA Service Data advertisement is a third candidate
        // route — the device advertised the ASHA service's data, so it
        // is a hearing aid even before its GATT services resolve. It
        // widens ONLY the candidate classification; the DeviceReady
        // gate below still demands the five resolved characteristics.
        let advert_match = device.asha_advert.is_some();
        let connected = device.connected;
        let resolved = device.services_resolved;
        let rssi = device.rssi;
        let paired = device.paired;
        let path = device.path.clone();

        let known = self
            .devices
            .lock_recover()
            .insert(mac.clone(), device.clone())
            .is_some();

        // The Python scanner's dispatch filter: a device is a
        // Connection candidate when it is ASHA-verified (all five
        // Characteristics present — the mock bus and post-connect
        // Enumeration) OR its name matches the configured device
        // Filters (discovery time, before GATT resolution — the
        // Scanner's `_matches_filters`). ASHA characteristic
        // Validation still happens at readiness (below): a
        // Name-matched device never reaches DeviceReady until its
        // Services actually resolve and expose the five ASHA
        // Characteristics, so a misconfigured name can connect but is
        // Never adopted or reported to the sink.
        if !is_asha && !name_match && !advert_match {
            // Neither ASHA-verified nor a configured name nor an ASHA
            // advertiser: not a candidate, never reported.
            if known {
                self.reported_ready.lock_recover().remove(&mac);
            }
            return;
        }
        if !known {
            tracing::debug!(
                "[BT-DEVICE] Device discovered: {} ({}) path={} paired={} connected={} \
                 rssi={} services_resolved={} characteristics={} candidate={}",
                device.alias,
                mac,
                path,
                paired,
                connected,
                rssi,
                resolved,
                device.characteristics.len(),
                if is_asha {
                    "asha"
                } else if advert_match {
                    "asha-advert"
                } else {
                    "name-match"
                }
            );
            tracing::debug!(
                "[BT-DEVICE] Device properties resolved: path={} alias={:?} mac={} paired={} \
                 connected={} rssi={} services_resolved={}",
                path,
                device.alias,
                mac,
                paired,
                connected,
                rssi,
                resolved
            );
            if name_match && !is_asha {
                tracing::info!(
                    "[BT-DEVICE] ASHA candidate identified by configured name (services not \
                     yet resolved; ASHA validation happens at readiness): {} ({})",
                    device.alias,
                    mac
                );
            }
            if let Some(advert) = device.asha_advert {
                // Recognition BEFORE any connection (R2): the side and
                // the 4-byte HiSyncId prefix off the air. Explicitly a
                // PROBABLE identity — the complete HiSyncId arrives
                // only with the GATT ReadOnlyProperties read.
                tracing::info!(
                    "[BT-DEVICE] ASHA advertisement: {} ({}) is the {} side of pair {:08x}{} \
                     (advertisement identity; GATT verification at readiness)",
                    device.alias,
                    mac,
                    if advert.right { "right" } else { "left" },
                    advert.prefix_le(),
                    if advert.binaural { " (binaural)" } else { "" }
                );
            }
            self.emit(MonitorEvent::DeviceAdded(Box::new(device.clone())));
            // The RSSI-driven auto pair/connect of the original
            // Monitor: only for devices within the thresholds.
            if !connected && self.monitor_settings.auto_connect {
                self.maybe_auto_connect(&mac, rssi, paired);
            }
        } else {
            self.emit(MonitorEvent::DeviceAdded(Box::new(device.clone())));
        }

        // Readiness: connected + services resolved AND the five ASHA
        // Characteristics present (the validation gate — a
        // Name-matched device that resolves without them never becomes
        // Ready). Reported once per connection (re-armed on
        // Disconnect). A non-READY adapter never produces readiness.
        self.connect_gate.notify_device_event();
        let adapter_allows_ready = self.adapter_power.is_ready()
            || !self
                .adapter_was_seen
                .load(std::sync::atomic::Ordering::Relaxed);
        if connected && resolved && is_asha && adapter_allows_ready {
            let mut ready = self.reported_ready.lock_recover();
            if !ready.get(&mac).copied().unwrap_or(false) {
                ready.insert(mac.clone(), true);
                tracing::debug!(
                    "[BT-DEVICE] Device classified ASHA (5/5 characteristics) and ready: {} ({})",
                    device.alias,
                    mac
                );
                tracing::info!("ASHA device ready: {mac}");
                self.emit(MonitorEvent::DeviceReady(Box::new(device)));
            }
        } else if !connected {
            let was_ready = self
                .reported_ready
                .lock_recover()
                .remove(&mac)
                .unwrap_or(false);
            if was_ready {
                // Disconnect: drop the cached handles for this device.
                self.resolver.invalidate_device(&mac);
                tracing::info!("ASHA device disconnected: {mac}");
                self.emit(MonitorEvent::DeviceDisconnected {
                    mac: mac.clone(),
                    path,
                });
            }
        }
    }

    pub(super) fn maybe_auto_connect(&self, mac: &str, rssi: i16, paired: bool) {
        // 0 disables the threshold entirely.
        let threshold = if paired {
            self.monitor_settings.rssi_paired
        } else {
            self.monitor_settings.rssi_unpaired
        };
        if threshold == 0 || rssi == 0 || rssi > threshold {
            tracing::debug!(
                "[BT-DEVICE] RSSI auto-connect declined for {mac}: rssi={rssi} threshold={threshold} \
                 paired={paired} (0 threshold or rssi disables)"
            );
            return;
        }
        // The pair-before-connect gate first (fail-closed semantics).
        if self.pair_gate.gate_detail(mac) == GateVerdict::FailClosed {
            tracing::debug!(
                "[BT-DEVICE] RSSI auto-connect withheld for {mac}: pair gate fail-closed"
            );
            return;
        }
        tracing::info!(
            "[BT-DEVICE] Connection dispatched: {mac} (RSSI auto-connect: rssi={rssi} \
             threshold={threshold} paired={paired})"
        );
        if let Err(e) = self.connect_device(mac) {
            tracing::info!("[BT-DEVICE] Connection result: auto-connect for {mac} failed: {e}");
        }
    }
}
