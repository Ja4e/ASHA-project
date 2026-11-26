// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The BlueZ agent (`agent.py`): an `org.bluez.Agent1` object served
//! On the shared connection and registered with `AgentManager1`.
//!
//! Contract preserved exactly:
//! * the authorization policy defaults to the headless
//!   `TrackedDeviceAuthorizationPolicy` : the Just Works
//!   confirmation methods approve devices the manager tracks and
//!   refuse everything else — strangers never get an implicit
//!   authorization (fail-closed where it matters). With
//!   `DBUS.AGENT_AUTO_AUTHORIZE=false` no policy is installed and every
//!   decision method CANCELS the request with the configured error
//!   (`DBUS.AGENT_CANCEL_ERROR`, `org.bluez.Error.Canceled`), the
//!   original's posture;
//! * `Release` fires the registered callback (the agent is being
//!   unregistered by BlueZ, e.g. on adapter teardown or restart);
//! * `Cancel` is logged (BlueZ cancels a pending pairing request);
//! * the display methods (`DisplayPinCode`, `DisplayPasskey`) only
//!   log — no display UI is implemented, codes are never printed;
//! * `RegisterAgent`/`RequestDefaultAgent`/`UnregisterAgent` lifecycle
//!   with re-registration after a BlueZ restart; a duplicate
//!   registration is refused by the manager state, not retried
//!   blindly.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::ObjectPath;

use crate::settings::DbusSettings;

/// `DBUS.AGENT_IFACE`.
pub const AGENT_IFACE: &str = "org.bluez.Agent1";
/// `DBUS.AGENT_PATH`.
pub const AGENT_PATH: &str = "/org/asha_manager/agent";
/// `DBUS.AGENT_CAPABILITY`.
pub const AGENT_CAPABILITY: &str = "NoInputNoOutput";
/// `DBUS.AGENT_CANCEL_ERROR`.
pub const AGENT_CANCEL_ERROR: &str = "org.bluez.Error.Canceled";

/// The agent's cancel error, on the wire under the configured name
/// (`DBUS.AGENT_CANCEL_ERROR`, the registered default
/// `org.bluez.Error.Canceled`): refusing the request is the observable
/// Contract; BlueZ treats any error reply as a rejected pairing.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
pub enum AgentCancelError {
    Canceled(String),
}

/// An authorization decision (a policy implementation). The original
/// Ships none: absence of a policy cancels every request
/// (fail-closed — never an implicit authorization).
pub trait AgentPolicy: Send + Sync {
    /// `RequestPinCode(device) -> pin`.
    fn request_pin_code(&self, device: &str) -> Result<String, String>;
    /// `RequestPasskey(device) -> passkey`.
    fn request_passkey(&self, device: &str) -> Result<u32, String>;
    /// `RequestConfirmation(device, passkey)`.
    fn request_confirmation(&self, device: &str, passkey: u32) -> Result<(), String>;
    /// `RequestAuthorization(device)`.
    fn request_authorization(&self, device: &str) -> Result<(), String>;
    /// `AuthorizeService(device, uuid)`.
    fn authorize_service(&self, device: &str, uuid: &str) -> Result<(), String>;
}

/// The headless pairing policy (the field fix): approve the
/// Just Works / numeric-confirmation authorization steps for devices
/// The predicate recognizes — the manager's tracked set — and refuse
/// Everything else.
///
/// Why: an aid's ASHA GATT requires an encrypted link; when the keys
/// Are missing the aid initiates LE pairing and BlueZ forwards the
/// Confirmation to the default agent as `RequestAuthorization`
/// (capability `NoInputNoOutput` means no passkey is ever shown). A
/// Headless manager that cancels that request kills its own
/// Connection — the observed chain was cancel -> SMP "numeric
/// Comparison failed" -> ATT link dropped -> the setup side lost.
/// The devices this manager itself tracks are exactly the devices it
/// Is trying to pair with, so approving them is the operator's
/// Intent; strangers keep the original fail-closed refusal.
pub struct TrackedDeviceAuthorizationPolicy {
    /// Recognizes a BlueZ device argument (an object path such as
    /// `/org/bluez/hci0/dev_5E_89_D9_55_E0_99`).
    tracked: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl TrackedDeviceAuthorizationPolicy {
    /// A policy approving the devices `tracked` recognizes.
    pub fn new(tracked: Arc<dyn Fn(&str) -> bool + Send + Sync>) -> Self {
        Self { tracked }
    }

    /// The shared decision: tracked -> approve, else refuse (the
    /// Refusal message rides the cancel error to BlueZ).
    fn allow(&self, device: &str) -> Result<(), String> {
        if (self.tracked)(device) {
            tracing::info!(
                "[DBUS-AGENT] authorizing {device}: tracked by this manager (headless \
                 Just Works policy)"
            );
            Ok(())
        } else {
            Err(format!("device {device} is not tracked by this manager"))
        }
    }
}

impl AgentPolicy for TrackedDeviceAuthorizationPolicy {
    /// No pin source exists (capability `NoInputNoOutput` — BlueZ
    /// Never asks); refusing keeps the fail-closed posture.
    fn request_pin_code(&self, _device: &str) -> Result<String, String> {
        Err("NoInputNoOutput: no pin code source".to_string())
    }

    /// No passkey source exists (capability `NoInputNoOutput`).
    fn request_passkey(&self, _device: &str) -> Result<u32, String> {
        Err("NoInputNoOutput: no passkey source".to_string())
    }

    fn request_confirmation(&self, device: &str, _passkey: u32) -> Result<(), String> {
        self.allow(device)
    }

    fn request_authorization(&self, device: &str) -> Result<(), String> {
        self.allow(device)
    }

    fn authorize_service(&self, device: &str, _uuid: &str) -> Result<(), String> {
        self.allow(device)
    }
}

/// The served agent object.
pub struct Agent {
    policy: Mutex<Option<Arc<dyn AgentPolicy>>>,
    released: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {
        self.released.store(true, Ordering::Relaxed);
        tracing::info!("[DBUS-AGENT] Release received");
    }

    fn cancel(&self) {
        tracing::info!("[DBUS-AGENT] Cancel received");
    }

    fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentCancelError> {
        self.decision("RequestPinCode", &device.to_string(), |p| {
            p.request_pin_code(&device.to_string())
        })
    }

    fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentCancelError> {
        self.decision("RequestPasskey", &device.to_string(), |p| {
            p.request_passkey(&device.to_string())
        })
    }

    fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), AgentCancelError> {
        self.decision("RequestConfirmation", &device.to_string(), |p| {
            p.request_confirmation(&device.to_string(), passkey)
        })
    }

    fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentCancelError> {
        self.decision("RequestAuthorization", &device.to_string(), |p| {
            p.request_authorization(&device.to_string())
        })
    }

    fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        uuid: &str,
    ) -> Result<(), AgentCancelError> {
        self.decision("AuthorizeService", &device.to_string(), |p| {
            p.authorize_service(&device.to_string(), uuid)
        })
    }

    fn display_pin_code(&self, device: ObjectPath<'_>, _pincode: &str) {
        // No display UI implemented; the code is never printed.
        let _ = device;
        tracing::info!("[DBUS-AGENT] DisplayPinCode: no display UI implemented; code omitted");
    }

    fn display_passkey(&self, device: ObjectPath<'_>, _passkey: u32, _entered: u16) {
        let _ = device;
        tracing::info!("[DBUS-AGENT] DisplayPasskey: no display UI implemented; code omitted");
    }
}

impl Agent {
    /// A new agent with an optional policy: `None` keeps the
    /// Fail-closed posture of the original (every decision cancels);
    /// The manager installs the tracked-device policy by default
    /// . The returned flag is set when BlueZ sends `Release`.
    pub fn new(policy: Option<Arc<dyn AgentPolicy>>) -> (Self, Arc<AtomicBool>) {
        let released = Arc::new(AtomicBool::new(false));
        (
            Self {
                policy: Mutex::new(policy),
                released: Arc::clone(&released),
            },
            released,
        )
    }

    /// The decision path (`decision`): an absent policy cancels the
    /// Request; an installed policy's refusal cancels too (the policy
    /// Message rides the configured error).
    fn decision<T>(
        &self,
        method: &str,
        detail: &str,
        via_policy: impl FnOnce(&dyn AgentPolicy) -> Result<T, String>,
    ) -> Result<T, AgentCancelError> {
        let policy = self.policy.lock().unwrap().clone();
        match policy {
            None => {
                tracing::warn!(
                    "[DBUS-AGENT] method={method} policy not implemented; canceling request"
                );
                Err(self.canceled(detail))
            }
            Some(p) => via_policy(p.as_ref()).map_err(|msg| {
                tracing::warn!("[DBUS-AGENT] method={method} refused by policy: {msg}");
                self.canceled(detail)
            }),
        }
    }

    fn canceled(&self, detail: &str) -> AgentCancelError {
        AgentCancelError::Canceled(format!("agent policy not implemented ({detail})"))
    }
}

/// The registered agent handle: unregisters on drop.
pub struct AgentRegistration {
    conn: BlockingConnection,
    async_conn: zbus::Connection,
    path: String,
    capability: &'static str,
    /// The resolved identities the AgentManager1 proxies are built
    /// From: `DBUS.SERVICE_NAME` (the destination),
    /// `DBUS.AGENT_MANAGER_IFACE` (the interface) and
    /// `DBUS.AGENT_MANAGER_PATH` (the object path).
    settings: DbusSettings,
    registered: AtomicBool,
}

/// One registration request: the connections and the agent object to
/// serve, plus the AgentManager1 tunables (capability, default-agent
/// request, `DBUS.AGENT_WIRE_TIMEOUT`, the resolved identities).
pub struct AgentSetup<'a> {
    pub conn: BlockingConnection,
    pub async_conn: zbus::Connection,
    pub agent: Agent,
    pub path: &'a str,
    pub capability: &'static str,
    pub request_default: bool,
    pub wire_timeout_s: f64,
    pub settings: DbusSettings,
}

impl AgentRegistration {
    /// Serve the agent at `path` and register it with AgentManager1
    /// (optionally as the default agent). `DBUS.AGENT_WIRE_TIMEOUT`
    /// bounds both wire replies; the identities are the registry
    /// defaults (the resolved form is `register_with_timeout`).
    pub fn register(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        agent: Agent,
        path: &str,
        capability: &'static str,
        request_default: bool,
    ) -> zbus::Result<Arc<Self>> {
        // The DBUS.AGENT_WIRE_TIMEOUT default (the explicit-timeout
        // entry is register_with_timeout).
        Self::register_with_timeout(AgentSetup {
            conn,
            async_conn,
            agent,
            path,
            capability,
            request_default,
            wire_timeout_s: 5.0,
            settings: DbusSettings::default(),
        })
    }

    /// The explicit-timeout entry (`DBUS.AGENT_WIRE_TIMEOUT`), on the
    /// resolver-resolved identities (`DBUS.SERVICE_NAME` /
    /// `DBUS.AGENT_MANAGER_IFACE` / `DBUS.AGENT_MANAGER_PATH`).
    pub fn register_with_timeout(setup: AgentSetup<'_>) -> zbus::Result<Arc<Self>> {
        let AgentSetup {
            conn,
            async_conn,
            agent,
            path,
            capability,
            request_default,
            wire_timeout_s,
            settings,
        } = setup;
        // Serve the object on the shared connection. object_server
        // Lazily spawns the dispatch task, so it must be called inside
        // A runtime context.
        {
            let object_path = ObjectPath::try_from(path)?;
            zbus::block_on(async { async_conn.object_server().at(object_path, agent).await })?;
        }
        // The AgentManager1 proxy on the resolved identities
        // (DBUS.SERVICE_NAME / DBUS.AGENT_MANAGER_IFACE /
        // DBUS.AGENT_MANAGER_PATH). Owned clones: the proxy is cloned
        // Into the `GattClient::with_timeout` closure below, which
        // Demands a 'static proxy.
        let am = zbus::blocking::Proxy::new(
            &conn,
            settings.service_name.clone(),
            ObjectPath::try_from(settings.agent_manager_path.clone())?,
            settings.agent_manager_iface.clone(),
        )?;
        // RegisterAgent takes (o, s): the agent object path and the
        // Capability. DBUS.AGENT_WIRE_TIMEOUT (5.0 default) bounds the
        // Wire replies — the same thread + channel bound the property
        // Sets use.
        let wire = am.clone();
        let path_owned = path.to_owned();
        let result: Result<(), crate::gatt::CallFailure> =
            crate::gatt::GattClient::with_timeout(wire_timeout_s, move || {
                wire.call_method(
                    "RegisterAgent",
                    &(ObjectPath::try_from(path_owned.as_str())?, capability),
                )?;
                if request_default {
                    wire.call_method(
                        "RequestDefaultAgent",
                        &(ObjectPath::try_from(path_owned.as_str())?,),
                    )?;
                }
                Ok(())
            });
        result.map_err(|e| {
            tracing::warn!("[DBUS-AGENT] registration wire error: {e}");
            zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(format!("{e}"))))
        })?;
        tracing::info!("[DBUS-AGENT] registered at {path} (capability {capability})");
        Ok(Arc::new(Self {
            conn,
            async_conn,
            path: path.to_owned(),
            capability,
            settings,
            registered: AtomicBool::new(true),
        }))
    }

    /// Re-register after a BlueZ restart (the old registration died
    /// With the previous daemon).
    pub fn re_register(&self) -> zbus::Result<()> {
        if !self.registered.load(Ordering::Relaxed) {
            return Ok(());
        }
        let am = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(self.settings.agent_manager_path.clone())?,
            self.settings.agent_manager_iface.clone(),
        )?;
        // Idempotent: a still-registered agent simply succeeds (or is
        // Re-registered after the restart).
        am.call_method(
            "RegisterAgent",
            &(ObjectPath::try_from(self.path.as_str())?, self.capability),
        )?;
        am.call_method(
            "RequestDefaultAgent",
            &(ObjectPath::try_from(self.path.as_str())?,),
        )?;
        tracing::info!("[DBUS-AGENT] re-registered at {}", self.path);
        Ok(())
    }

    pub fn unregister(&self) {
        if !self.registered.swap(false, Ordering::Relaxed) {
            return;
        }
        let am = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            self.settings.agent_manager_path.as_str(),
            self.settings.agent_manager_iface.clone(),
        );
        if let Ok(am) = am {
            let _ = am.call_method(
                "UnregisterAgent",
                &(ObjectPath::try_from(self.path.as_str()).unwrap(),),
            );
        }
        if let Ok(path) = ObjectPath::try_from(self.path.as_str()) {
            let async_conn = self.async_conn.clone();
            let _ =
                zbus::block_on(async { async_conn.object_server().remove::<Agent, _>(path).await });
        }
        tracing::info!("[DBUS-AGENT] unregistered from {}", self.path);
    }
}

impl Drop for AgentRegistration {
    fn drop(&mut self) {
        self.unregister();
    }
}
