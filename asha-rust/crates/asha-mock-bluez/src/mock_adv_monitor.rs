// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mock BlueZ D-Bus interface objects (mock_adv_monitor.rs).

use super::*;

pub struct MockAdvMonitorManager {
    pub(super) state: SharedState,
    /// Registered advertisement monitors: (path, the Type property the
    /// monitor object reported back to us).
    pub registered: Arc<Mutex<Vec<(String, String)>>>,
}

#[interface(name = "org.bluez.AdvertisementMonitorManager1")]
impl MockAdvMonitorManager {
    async fn register_monitor(
        &mut self,
        path: zbus::zvariant::ObjectPath<'_>,
        _options: HashMap<String, OwnedValue>,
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
            "AdvMonitorManager1".into(),
            format!("RegisterMonitor:{path}"),
        ));
        // BlueZ inspects the monitor object before accepting it: read
        // its Type property and record what it reported.
        let props = zbus::Proxy::new(
            conn,
            sender,
            path.clone(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let reply = props
            .call_method("Get", &("org.bluez.AdvertisementMonitor1", "Type"))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let ty: String = reply
            .body()
            .deserialize::<zbus::zvariant::Value<'_>>()
            .ok()
            .and_then(|v| v.downcast_ref::<String>().ok())
            .unwrap_or_default();
        asha_core::poison::fail_with(self.registered.lock(), || {
            zbus::fdo::Error::Failed(
                "mock bus state poisoned — refusing to serve possibly torn state".to_string(),
            )
        })?
        .push((path.to_string(), ty));
        Ok(())
    }

    fn unregister_monitor(&mut self, path: zbus::zvariant::ObjectPath<'_>) {
        asha_core::poison::recover(self.state.lock()).calls.push((
            "AdvMonitorManager1".into(),
            format!("UnregisterMonitor:{path}"),
        ));
        self.registered
            .lock()
            .unwrap()
            .retain(|(p, _)| p != &path.to_string());
    }
}
