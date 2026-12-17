// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mock BlueZ D-Bus interface objects (mock_gatt.rs).

use super::*;

// ---------------------------------------------------------------------
// org.bluez.Device1
// ---------------------------------------------------------------------

pub struct MockDevice {
    pub(super) state: SharedState,
    pub(super) path: String,
    pub(super) conn: Option<zbus::Connection>,
}

#[interface(name = "org.bluez.Device1")]
impl MockDevice {
    async fn connect(&self) -> zbus::fdo::Result<()> {
        let connect_hold;
        let behavior;
        {
            let mut state = asha_core::poison::fail_with(self.state.lock(), || {
                zbus::fdo::Error::Failed(
                    "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
                )
            })?;
            state.calls.push((self.path.clone(), "Connect".into()));
            let active = state
                .connect_in_flight
                .entry(self.path.clone())
                .or_insert(0);
            *active += 1;
            let active_now = *active;
            let max_entry = state
                .connect_max_in_flight
                .entry(self.path.clone())
                .or_insert(0);
            if active_now > *max_entry {
                *max_entry = active_now;
            }
            connect_hold = state.connect_holds.remove(&self.path);
            behavior = state.connect_behavior.get(&self.path).cloned();
            if state.vanish_on_connect.remove(&self.path) {
                // The real BlueZ race: the object existed at pair-gate time
                // but is gone when the connect executes.
                let prefix = format!("{}/", self.path);
                state
                    .objects
                    .retain(|k, _| k != &self.path && !k.starts_with(&prefix));
                if let Some(active) = state.connect_in_flight.get_mut(&self.path) {
                    *active = active.saturating_sub(1);
                }
                // BlueZ reports this as a Failed error carrying the
                // br-connection-device-not-available marker text (the
                // Python connector's BTP.DEVICE_NOT_AVAILABLE_MARKER).
                return Err(zbus::fdo::Error::Failed(
                    "br-connection-device-not-available: the device is not available".to_owned(),
                ));
            }
            if let Some((message, link_up)) = state.connect_error.remove(&self.path) {
                if link_up {
                    if let Some(props) = state
                        .objects
                        .get_mut(&self.path)
                        .and_then(|ifaces| ifaces.get_mut("org.bluez.Device1"))
                    {
                        props.insert("Connected".to_owned(), ov(true));
                    }
                }
                if let Some(active) = state.connect_in_flight.get_mut(&self.path) {
                    *active = active.saturating_sub(1);
                }
                return Err(zbus::fdo::Error::Failed(message));
            }
        }
        let result: Result<(), String> = if let Some(rx) = connect_hold {
            match rx.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(msg)) => Err(msg),
                Err(_) => Err("connect hold dropped".to_owned()),
            }
        } else {
            match behavior {
                Some(MethodBehavior::Error(msg)) => Err(msg),
                Some(MethodBehavior::Hang) => {
                    std::future::pending::<()>().await;
                    Ok(())
                }
                Some(MethodBehavior::Ok) | None => Ok(()),
            }
        };
        let mut state = self.state.lock().unwrap();
        if let Some(active) = state.connect_in_flight.get_mut(&self.path) {
            *active = active.saturating_sub(1);
        }
        drop(state);
        result.map_err(zbus::fdo::Error::Failed)
    }

    fn disconnect(&self) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "Disconnect".into()));
    }

    fn remove(&self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "Remove".into()));
        let prefix = format!("{}/", self.path);
        self.state
            .lock()
            .unwrap()
            .objects
            .retain(|k, _| k != &self.path && !k.starts_with(&prefix));
        Ok(())
    }

    async fn pair(&self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "Pair".into()));
        let behavior = self
            .state
            .lock()
            .unwrap()
            .pair_behavior
            .get(&self.path)
            .cloned()
            .unwrap_or(MethodBehavior::Ok);
        match behavior {
            MethodBehavior::Ok => {
                // A successful BlueZ Pair establishes the link and
                // records the bond. Emit the property changes so the
                // monitor sees the same transition a real daemon
                // reports.
                if let Some(props) = self
                    .state
                    .lock()
                    .unwrap()
                    .objects
                    .get_mut(&self.path)
                    .and_then(|ifaces| ifaces.get_mut("org.bluez.Device1"))
                {
                    props.insert("Paired".to_owned(), ov(true));
                    props.insert("Connected".to_owned(), ov(true));
                }
                if let Some(conn) = &self.conn {
                    let changed: std::collections::HashMap<&str, Value<'_>> =
                        std::collections::HashMap::from([
                            ("Paired", Value::Bool(true)),
                            ("Connected", Value::Bool(true)),
                        ]);
                    if let Ok(msg) = zbus::Message::signal(
                        self.path.as_str(),
                        "org.freedesktop.DBus.Properties",
                        "PropertiesChanged",
                    )
                    .and_then(|b| {
                        b.build(&(
                            "org.bluez.Device1".to_owned(),
                            changed,
                            Vec::<String>::new(),
                        ))
                    }) {
                        let _ = conn.send(&msg).await;
                    }
                }
                Ok(())
            }
            MethodBehavior::Error(msg) => Err(zbus::fdo::Error::Failed(msg)),
            // A hang parks the TASK, never the runtime worker thread
            // (a thread-blocked interface method starves the whole
            // bus harness).
            MethodBehavior::Hang => {
                std::future::pending::<()>().await;
                Ok(())
            }
        }
    }

    #[zbus(property)]
    fn address(&self) -> String {
        self.string_prop("Address")
    }

    #[zbus(property)]
    fn name(&self) -> String {
        self.string_prop("Name")
    }

    #[zbus(property)]
    fn alias(&self) -> String {
        self.string_prop("Alias")
    }

    #[zbus(property)]
    fn connected(&self) -> bool {
        self.bool_prop("Connected")
    }

    #[zbus(property)]
    fn services_resolved(&self) -> bool {
        self.bool_prop("ServicesResolved")
    }

    #[zbus(property)]
    fn paired(&self) -> bool {
        self.bool_prop("Paired")
    }

    #[zbus(property)]
    fn rssi(&self) -> i16 {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.Device1"))
            .and_then(|props| props.get("RSSI"))
            .and_then(|v| v.downcast_ref::<i16>().ok())
            .unwrap_or(0)
    }

    // Setters: the standard Properties.Set path, each emitting the
    // PropertiesChanged signal (zbus does this automatically for
    // property setters).
    #[zbus(property)]
    fn set_connected(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("Connected", val)
    }

    #[zbus(property)]
    fn set_services_resolved(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("ServicesResolved", val)
    }

    #[zbus(property)]
    fn set_trusted(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("Trusted", val)
    }

    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.bool_prop("Trusted")
    }

    #[zbus(property)]
    fn set_paired(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.set_prop("Paired", val)
    }
}

impl MockDevice {
    fn set_prop(&self, key: &str, val: impl Into<OwnedValue>) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .objects
            .get_mut(&self.path)
            .and_then(|ifaces| ifaces.get_mut("org.bluez.Device1"))
            .and_then(|props| props.insert(key.to_owned(), val.into()));
        Ok(())
    }
}

impl MockDevice {
    fn string_prop(&self, key: &str) -> String {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.Device1"))
            .and_then(|props| props.get(key))
            .and_then(|v| v.downcast_ref::<String>().ok())
            .unwrap_or_default()
    }

    fn bool_prop(&self, key: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.Device1"))
            .and_then(|props| props.get(key))
            .and_then(|v| v.downcast_ref::<bool>().ok())
            .unwrap_or(false)
    }
}

// ---------------------------------------------------------------------
// org.bluez.GattCharacteristic1
// ---------------------------------------------------------------------

pub struct MockChar {
    pub(super) state: SharedState,
    pub(super) path: String,
}

#[interface(name = "org.bluez.GattCharacteristic1")]
impl MockChar {
    async fn read_value(
        &self,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<Vec<u8>> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "ReadValue".into()));
        let behavior = self
            .state
            .lock()
            .unwrap()
            .read_behavior
            .get(&self.path)
            .cloned()
            .unwrap_or(MethodBehavior::Ok);
        match behavior {
            MethodBehavior::Ok => Ok(self
                .state
                .lock()
                .unwrap()
                .reads
                .get(&self.path)
                .cloned()
                .unwrap_or_default()),
            MethodBehavior::Error(msg) => Err(zbus::fdo::Error::Failed(msg)),
            MethodBehavior::Hang => {
                std::future::pending::<()>().await;
                Ok(Vec::new())
            }
        }
    }

    async fn write_value(
        &self,
        value: Vec<u8>,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .writes
            .push((self.path.clone(), value));
        let behavior = self
            .state
            .lock()
            .unwrap()
            .write_behavior
            .get(&self.path)
            .cloned()
            .unwrap_or(MethodBehavior::Ok);
        match behavior {
            MethodBehavior::Ok => Ok(()),
            MethodBehavior::Error(msg) => Err(zbus::fdo::Error::Failed(msg)),
            MethodBehavior::Hang => {
                std::future::pending::<()>().await;
                Ok(())
            }
        }
    }

    fn start_notify(&self) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StartNotify".into()));
    }

    fn stop_notify(&self) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StopNotify".into()));
    }

    #[zbus(property)]
    fn uuid(&self) -> String {
        self.prop_string("UUID")
    }

    #[zbus(property)]
    fn service(&self) -> String {
        self.prop_string("Service")
    }

    #[zbus(property)]
    fn flags(&self) -> Vec<String> {
        self.prop_string_list("Flags")
    }

    #[zbus(property)]
    fn value(&self) -> Vec<u8> {
        self.state
            .lock()
            .unwrap()
            .reads
            .get(&self.path)
            .cloned()
            .unwrap_or_default()
    }

    /// Setting Value emits PropertiesChanged — the notification path a
    /// real hearing aid drives from its AudioStatus characteristic.
    #[zbus(property)]
    fn set_value(&mut self, val: Vec<u8>) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .reads
            .insert(self.path.clone(), val);
        Ok(())
    }
}

impl MockChar {
    fn prop_string(&self, key: &str) -> String {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.GattCharacteristic1"))
            .and_then(|props| props.get(key))
            .and_then(|v| v.downcast_ref::<String>().ok())
            .unwrap_or_default()
    }

    fn prop_string_list(&self, key: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .objects
            .get(&self.path)
            .and_then(|ifaces| ifaces.get("org.bluez.GattCharacteristic1"))
            .and_then(|props| props.get(key))
            .and_then(|v| {
                #[allow(clippy::unnecessary_fallible_conversions)]
                let val = Value::try_from(v.clone()).ok()?;
                match val {
                    Value::Array(a) => Some(
                        a.iter()
                            .filter_map(|e| match e {
                                Value::Str(s) => Some(s.to_string()),
                                _ => None,
                            })
                            .collect(),
                    ),
                    _ => None,
                }
            })
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------
// org.freedesktop.DBus.ObjectManager
// ---------------------------------------------------------------------

pub struct MockObjectManager {
    pub(super) state: SharedState,
}

#[interface(name = "org.freedesktop.DBus.ObjectManager")]
impl MockObjectManager {
    async fn get_managed_objects(
        &self,
    ) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> {
        let hold = {
            let mut state = asha_core::poison::recover(self.state.lock());
            state.managed_objects_hold.take()
        };
        if let Some((rx, started)) = hold {
            started.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = rx.await;
        }
        let state = asha_core::poison::recover(self.state.lock());
        let mut out = HashMap::new();
        for (path, ifaces) in &state.objects {
            let Ok(path) = OwnedObjectPath::try_from(path.as_str()) else {
                continue;
            };
            out.insert(path, ifaces.clone());
        }
        out
    }
}
