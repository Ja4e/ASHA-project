// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mock BlueZ D-Bus interface objects (mock_adapter.rs).

use super::*;

// ---------------------------------------------------------------------
// Adapter1 / AgentManager1 / GattManager1
// ---------------------------------------------------------------------

/// Adapter state the mock serves.
#[derive(Debug, Clone)]
pub struct AdapterState {
    pub powered: bool,
    pub power_state: String,
    pub discovering: bool,
    /// Fail StartDiscovery with org.bluez.Error.InProgress once the
    /// session is considered held (the in-progress recovery path).
    pub start_fails_in_progress: bool,
    /// Fail adapter property reads entirely (BlueZ gone).
    pub read_fails: bool,
}

impl Default for AdapterState {
    fn default() -> Self {
        Self {
            powered: true,
            power_state: "on".to_owned(),
            discovering: false,
            start_fails_in_progress: false,
            read_fails: false,
        }
    }
}

pub struct MockAdapter {
    pub(super) state: SharedState,
    pub(super) adapter: Arc<Mutex<AdapterState>>,
    pub(super) path: String,
    pub(super) advertisements: Arc<Mutex<Vec<String>>>,
}

#[interface(name = "org.bluez.Adapter1")]
impl MockAdapter {
    fn start_discovery(&mut self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StartDiscovery".into()));
        let mut adapter = asha_core::poison::fail_with(self.adapter.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?;
        if adapter.start_fails_in_progress && adapter.discovering {
            // BlueZ: one discovery session per client; a repeat while
            // it is held fails with InProgress.
            return Err(zbus::fdo::Error::Failed(
                "org.bluez.Error.InProgress: Operation already in progress".into(),
            ));
        }
        adapter.discovering = true;
        Ok(())
    }

    fn stop_discovery(&mut self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), "StopDiscovery".into()));
        asha_core::poison::fail_with(self.adapter.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .discovering = false;
        Ok(())
    }

    fn set_discovery_filter(
        &mut self,
        filter: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), format!("SetDiscoveryFilter:{filter:?}")));
        Ok(())
    }

    fn register_advertisement(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), format!("RegisterAdvertisement:{path}")));
        asha_core::poison::fail_with(self.advertisements.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .push(path.to_string());
        Ok(())
    }

    fn unregister_advertisement(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
    ) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push((self.path.clone(), format!("UnregisterAdvertisement:{path}")));
        self.advertisements
            .lock()
            .unwrap()
            .retain(|p| p != &path.to_string());
        Ok(())
    }

    /// BlueZ-style: after adapter removal the object is gone, so
    /// every property read answers UnknownObject.
    fn adapter_check(&self) -> zbus::fdo::Result<()> {
        if asha_core::poison::fail_with(self.adapter.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .read_fails
        {
            return Err(zbus::fdo::Error::UnknownObject(format!(
                "no adapter at {}",
                self.path
            )));
        }
        Ok(())
    }

    #[zbus(property)]
    pub(super) fn powered(&self) -> zbus::fdo::Result<bool> {
        self.adapter_check()?;
        Ok(asha_core::poison::fail_with(self.adapter.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .powered)
    }

    #[zbus(property)]
    fn set_powered(&mut self, val: bool) -> zbus::fdo::Result<()> {
        self.adapter_check()?;
        asha_core::poison::fail_with(self.adapter.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .powered = val;
        Ok(())
    }

    #[zbus(property)]
    fn power_state(&self) -> zbus::fdo::Result<String> {
        self.adapter_check()?;
        Ok(asha_core::poison::fail_with(self.adapter.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .power_state
        .clone())
    }

    #[zbus(property)]
    fn discovering(&self) -> zbus::fdo::Result<bool> {
        self.adapter_check()?;
        Ok(asha_core::poison::fail_with(self.adapter.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .discovering)
    }
}

pub struct MockAgentManager {
    pub(super) state: SharedState,
    /// Registered agents: (path, capability, sender unique name).
    pub registered: Arc<Mutex<Vec<(String, String, String)>>>,
}

#[interface(name = "org.bluez.AgentManager1")]
impl MockAgentManager {
    async fn register_agent(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        capability: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        asha_core::poison::fail_with(self.state.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .calls
        .push((
            "AgentManager1".into(),
            format!("RegisterAgent:{path}:{capability}"),
        ));
        asha_core::poison::fail_with(self.registered.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .push((path.to_string(), capability.to_owned(), sender.clone()));
        // BlueZ verifies the agent object exists by calling into it
        // (the fail-closed decision path is exercised this way).
        let proxy = zbus::Proxy::new(conn, sender.clone(), path.clone(), "org.bluez.Agent1")
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            proxy.call_method("RequestAuthorization", &(path.clone(),)),
        )
        .await;
        match reply {
            Ok(Ok(reply)) => {
                // The agent accepted (a policy is installed): fine.
                let _ = reply;
            }
            Ok(Err(_)) => {}
            Err(_) => {
                // A lost callback must fail the registration visibly
                // instead of wedging the caller forever.
                return Err(zbus::fdo::Error::Failed(format!(
                    "mock: agent callback timed out for {path}"
                )));
            }
        }
        Ok(())
    }

    fn unregister_agent(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(("AgentManager1".into(), format!("UnregisterAgent:{path}")));
        self.registered
            .lock()
            .unwrap()
            .retain(|(p, _, _)| p != &path.to_string());
    }

    fn request_default_agent(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        asha_core::poison::recover(self.state.lock()).calls.push((
            "AgentManager1".into(),
            format!("RequestDefaultAgent:{path}"),
        ));
    }
}

pub struct MockGattManager {
    pub(super) state: SharedState,
    /// Registration evidence: (path, the UUIDs the application's
    /// ObjectManager reported back to us, sender).
    pub registrations: Arc<Mutex<Vec<GattRegistration>>>,
}

#[interface(name = "org.bluez.GattManager1")]
impl MockGattManager {
    async fn register_application(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        _options: HashMap<String, OwnedValue>,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        self.state
            .lock()
            .unwrap()
            .calls
            .push(("GattManager1".into(), format!("RegisterApplication:{path}")));
        // BlueZ examines the application object tree through its
        // ObjectManager before accepting the registration: do exactly
        // that, and record what it reports.
        let proxy = zbus::Proxy::new(
            conn,
            sender.clone(),
            path.clone(),
            "org.freedesktop.DBus.ObjectManager",
        )
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let reply = proxy
            .call_method("GetManagedObjects", &())
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let objects: HashMap<
            zbus::zvariant::OwnedObjectPath,
            HashMap<String, HashMap<String, OwnedValue>>,
        > = reply
            .body()
            .deserialize()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let mut uuids = Vec::new();
        for (_, ifaces) in objects {
            if let Some(props) = ifaces.get("org.bluez.GattProfile1") {
                if let Some(v) = props.get("UUIDs") {
                    if let Ok(list) = <Vec<String> as TryFrom<zbus::zvariant::Value<'_>>>::try_from(
                        zbus::zvariant::Value::from(v.clone()),
                    ) {
                        uuids = list;
                    }
                }
            }
        }
        self.registrations
            .lock()
            .unwrap()
            .push((path.to_string(), uuids, sender.clone()));
        Ok(())
    }

    fn unregister_application(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        asha_core::poison::recover(self.state.lock()).calls.push((
            "GattManager1".into(),
            format!("UnregisterApplication:{path}"),
        ));
        self.registrations
            .lock()
            .unwrap()
            .retain(|(p, _, _)| p != &path.to_string());
    }
}
