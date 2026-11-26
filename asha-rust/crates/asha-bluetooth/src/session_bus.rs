// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the native session-bus client for the controller's GNOME
//! Airplane-mode integration — the audit-verified replacement for the
//! `gdbus`/`busctl` subprocess pair (zbus 5, already a workspace
//! Dependency).
//!
//! Two operations, mapping 1:1 onto what the tools did:
//!
//! * `org.freedesktop.DBus.NameHasOwner <service>` — the GNOME
//!   availability probe (a plain method call on the bus daemon
//!   itself; a `false` reply is a VALID negative answer, never a
//!   fallback trigger);
//! * `org.freedesktop.DBus.Properties.Set` of the airplane-mode
//!   boolean on the GNOME rfkill service — the same property write
//!   `gdbus call... org.freedesktop.DBus.Properties.Set` performed.
//!
//! Every call runs under the caller's deadline on a watchdog thread;
//! An outcome that outlives the budget reports `DispatchUncertain`
//! (the caller must never re-run a dispatched property write).
use std::sync::mpsc::RecvTimeoutError;
use std::time::Instant;

use zbus::zvariant::Value;

/// The outcome category of a session-bus call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusCallError {
    /// A polkit/permission denial.
    AccessDenied,
    /// The deadline elapsed (or the worker failed) — the operation
    /// May have been dispatched.
    DispatchUncertain(String),
    /// A definite method-reply error.
    MethodError(String),
}

impl std::fmt::Display for BusCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccessDenied => write!(f, "access denied"),
            Self::DispatchUncertain(what) => write!(f, "{what} uncertain after dispatch"),
            Self::MethodError(e) => write!(f, "method error: {e}"),
        }
    }
}

fn map_zbus_error(e: zbus::Error) -> BusCallError {
    let text = e.to_string();
    if text.contains("AccessDenied") {
        return BusCallError::AccessDenied;
    }
    BusCallError::MethodError(text)
}

fn bounded_call<T: Send + 'static>(
    what: &'static str,
    deadline: Instant,
    f: impl FnOnce() -> zbus::Result<T> + Send + 'static,
) -> Result<T, BusCallError> {
    let (tx, rx) = std::sync::mpsc::channel::<zbus::Result<T>>();
    std::thread::Builder::new()
        .name(format!("asha-sessbus-{what}"))
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|e| BusCallError::DispatchUncertain(format!("{what} spawn: {e}")))?;
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(BusCallError::DispatchUncertain(what.to_owned()));
    }
    match rx.recv_timeout(left) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(map_zbus_error(e)),
        Err(RecvTimeoutError::Timeout) => Err(BusCallError::DispatchUncertain(what.to_owned())),
        Err(RecvTimeoutError::Disconnected) => Err(BusCallError::DispatchUncertain(format!(
            "{what} worker failed"
        ))),
    }
}

/// The native session-bus client. Owns its zbus connection and the
/// Runtime keeping it alive.
pub struct SessionBus {
    conn: zbus::blocking::Connection,
    _runtime: tokio::runtime::Runtime,
}

impl SessionBus {
    /// Connect to the session bus, or the given address (the test
    /// Hook). `Err` is the TRANSPORT stage: the caller's documented
    /// Fallback is the gdbus/busctl command path.
    pub fn connect(address: Option<&str>) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| format!("session-bus runtime: {e}"))?;
        let builder = match address {
            Some(addr) => zbus::connection::Builder::address(addr),
            None => zbus::connection::Builder::session(),
        }
        .map_err(|e| format!("bus address: {e}"))?;
        let async_conn = runtime
            .block_on(builder.build())
            .map_err(|e| format!("{e}"))?;
        let conn = zbus::blocking::Connection::from(async_conn);
        Ok(Self {
            conn,
            _runtime: runtime,
        })
    }

    /// `org.freedesktop.DBus.NameHasOwner` — the availability probe.
    /// `Ok(false)` is a valid negative answer, not an error.
    pub fn name_has_owner(&self, name: &str, deadline: Instant) -> Result<bool, BusCallError> {
        let conn = self.conn.clone();
        let name = name.to_owned();
        bounded_call("NameHasOwner", deadline, move || {
            let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
            let bus_name = zbus::names::BusName::try_from(name.as_str()).map_err(|e| {
                zbus::Error::FDO(zbus::fdo::Error::Failed(format!("name: {e}")).into())
            })?;
            dbus.name_has_owner(bus_name)
                .map_err(|e| zbus::Error::FDO(e.into()))
        })
    }

    /// `org.freedesktop.DBus.Properties.Set` of a boolean property —
    /// The airplane-mode write. STATE-CHANGING:
    /// `DispatchUncertain` must never be re-run by the caller.
    pub fn set_bool_property(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        property: &str,
        value: bool,
        deadline: Instant,
    ) -> Result<(), BusCallError> {
        let conn = self.conn.clone();
        let destination = destination.to_owned();
        let path = path.to_owned();
        let interface = interface.to_owned();
        let property = property.to_owned();
        bounded_call("Properties.Set", deadline, move || {
            let props = zbus::blocking::fdo::PropertiesProxy::builder(&conn)
                .destination(destination.as_str())?
                .path(path.as_str())?
                .build()?;
            let iface: zbus::names::InterfaceName<'_> =
                interface.as_str().try_into().map_err(|e| {
                    zbus::Error::FDO(zbus::fdo::Error::Failed(format!("iface: {e}")).into())
                })?;
            props
                .set(iface, property.as_str(), Value::Bool(value))
                .map_err(|e| zbus::Error::FDO(e.into()))
        })
    }
}

/// The deterministic mock GNOME rfkill service (test-only; shared by
/// The client tests here and the controller's native-path tests).
#[cfg(test)]
pub(crate) mod mock_support {
    use crate::systemd1::mock_support::spawn_private_bus;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use zbus::interface;

    /// The mock GNOME rfkill service: owns
    /// Org.gnome.SettingsDaemon.Rfkill and exposes the
    /// BluetoothAirplaneMode property (recorded sets, scriptable
    /// Failures and delays).
    #[derive(Default)]
    pub(crate) struct GnomeState {
        pub(crate) airplane: bool,
        pub(crate) sets: Vec<bool>,
        pub(crate) set_error: Option<String>,
        pub(crate) set_delay_ms: u64,
    }

    struct MockGnome {
        state: Arc<Mutex<GnomeState>>,
    }

    #[interface(name = "org.gnome.SettingsDaemon.Rfkill")]
    impl MockGnome {
        #[zbus(property)]
        fn bluetooth_airplane_mode(&self) -> bool {
            self.state.lock().unwrap().airplane
        }

        #[zbus(property)]
        fn set_bluetooth_airplane_mode(&mut self, value: bool) -> zbus::fdo::Result<()> {
            let mut guard = self.state.lock().unwrap();
            guard.sets.push(value);
            if guard.set_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(guard.set_delay_ms));
            }
            if let Some(err) = &guard.set_error {
                if err.contains("AccessDenied") {
                    return Err(zbus::fdo::Error::AccessDenied(err.clone()));
                }
                return Err(zbus::fdo::Error::Failed(err.clone()));
            }
            guard.airplane = value;
            Ok(())
        }
    }

    pub(crate) struct MockGnomeBus {
        pub(crate) address: String,
        pub(crate) state: Arc<Mutex<GnomeState>>,
        _server: zbus::Connection,
        _daemon: std::process::Child,
        _dir: tempfile::TempDir,
    }

    fn runtime() -> &'static tokio::runtime::Runtime {
        static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
        RT.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("test runtime")
        })
    }

    impl Drop for MockGnomeBus {
        fn drop(&mut self) {
            let _ = self._daemon.kill();
            let _ = self._daemon.wait();
        }
    }

    impl MockGnomeBus {
        /// The bus with the mock GNOME service OWNING its name.
        pub(crate) fn start(state: GnomeState) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (address, daemon) = spawn_private_bus(dir.path());
            let state = Arc::new(Mutex::new(state));
            let server = {
                let gnome = MockGnome {
                    state: Arc::clone(&state),
                };
                let builder = zbus::connection::Builder::address(address.as_str())
                    .unwrap()
                    .serve_at("/org/gnome/SettingsDaemon/Rfkill", gnome)
                    .unwrap()
                    .name("org.gnome.SettingsDaemon.Rfkill")
                    .unwrap();
                runtime().block_on(builder.build()).unwrap()
            };
            Self {
                address,
                state,
                _server: server,
                _daemon: daemon,
                _dir: dir,
            }
        }

        /// A bus with no GNOME owner (the valid-negative probe).
        pub(crate) fn start_plain() -> (String, std::process::Child, tempfile::TempDir) {
            let dir = tempfile::tempdir().unwrap();
            let (address, daemon) = spawn_private_bus(dir.path());
            (address, daemon, dir)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock_support::{GnomeState, MockGnomeBus};
    use super::*;
    use std::time::Duration;

    fn budget(timeout_s: f64) -> Instant {
        Instant::now() + Duration::from_secs_f64(timeout_s.clamp(0.001, 3600.0))
    }

    #[test]
    fn connect_to_a_dead_address_is_the_transport_stage() {
        assert!(SessionBus::connect(Some("unix:path=/nonexistent/asha-session")).is_err());
    }

    #[test]
    fn name_has_owner_answers_definitively_both_ways() {
        let bus = MockGnomeBus::start(GnomeState::default());
        let client = SessionBus::connect(Some(&bus.address)).unwrap();
        assert!(client
            .name_has_owner("org.gnome.SettingsDaemon.Rfkill", budget(5.0))
            .unwrap());
        // A name nobody owns: a VALID negative, not an error.
        assert!(!client
            .name_has_owner("org.gnome.SettingsDaemon.Rfkill.Other", budget(5.0))
            .unwrap());
    }

    #[test]
    fn the_airplane_property_write_lands_and_is_recorded() {
        let bus = MockGnomeBus::start(GnomeState::default());
        let client = SessionBus::connect(Some(&bus.address)).unwrap();
        client
            .set_bool_property(
                "org.gnome.SettingsDaemon.Rfkill",
                "/org/gnome/SettingsDaemon/Rfkill",
                "org.gnome.SettingsDaemon.Rfkill",
                "BluetoothAirplaneMode",
                true,
                budget(5.0),
            )
            .unwrap();
        let guard = bus.state.lock().unwrap();
        assert!(guard.airplane);
        assert_eq!(guard.sets, vec![true]);
    }

    #[test]
    fn access_denied_and_definite_errors_are_classified() {
        let bus = MockGnomeBus::start(GnomeState {
            set_error: Some("AccessDenied: polkit".into()),
            ..Default::default()
        });
        let client = SessionBus::connect(Some(&bus.address)).unwrap();
        assert_eq!(
            client
                .set_bool_property(
                    "org.gnome.SettingsDaemon.Rfkill",
                    "/org/gnome/SettingsDaemon/Rfkill",
                    "org.gnome.SettingsDaemon.Rfkill",
                    "BluetoothAirplaneMode",
                    true,
                    budget(5.0)
                )
                .unwrap_err(),
            BusCallError::AccessDenied
        );

        let bus = MockGnomeBus::start(GnomeState {
            set_error: Some("write refused".into()),
            ..Default::default()
        });
        let client = SessionBus::connect(Some(&bus.address)).unwrap();
        assert!(matches!(
            client
                .set_bool_property(
                    "org.gnome.SettingsDaemon.Rfkill",
                    "/org/gnome/SettingsDaemon/Rfkill",
                    "org.gnome.SettingsDaemon.Rfkill",
                    "BluetoothAirplaneMode",
                    true,
                    budget(5.0)
                )
                .unwrap_err(),
            BusCallError::MethodError(_)
        ));
    }

    #[test]
    fn an_unknown_object_path_is_a_definite_method_error() {
        let bus = MockGnomeBus::start(GnomeState::default());
        let client = SessionBus::connect(Some(&bus.address)).unwrap();
        assert!(matches!(
            client
                .set_bool_property(
                    "org.gnome.SettingsDaemon.Rfkill",
                    "/org/gnome/SettingsDaemon/NothingHere",
                    "org.gnome.SettingsDaemon.Rfkill",
                    "BluetoothAirplaneMode",
                    true,
                    budget(5.0)
                )
                .unwrap_err(),
            BusCallError::MethodError(_)
        ));
    }

    #[test]
    fn a_write_past_the_deadline_is_uncertain_and_dispatched_once() {
        let bus = MockGnomeBus::start(GnomeState {
            set_delay_ms: 3000,
            ..Default::default()
        });
        let client = SessionBus::connect(Some(&bus.address)).unwrap();
        assert_eq!(
            client
                .set_bool_property(
                    "org.gnome.SettingsDaemon.Rfkill",
                    "/org/gnome/SettingsDaemon/Rfkill",
                    "org.gnome.SettingsDaemon.Rfkill",
                    "BluetoothAirplaneMode",
                    true,
                    budget(0.3)
                )
                .unwrap_err(),
            BusCallError::DispatchUncertain("Properties.Set".into())
        );
        let guard = bus.state.lock().unwrap();
        assert_eq!(guard.sets.len(), 1, "dispatched exactly once — never rerun");
    }

    #[test]
    fn a_probe_on_a_plain_bus_with_no_owner_is_false() {
        let (address, mut daemon, _dir) = MockGnomeBus::start_plain();
        let client = SessionBus::connect(Some(&address)).unwrap();
        assert!(!client
            .name_has_owner("org.gnome.SettingsDaemon.Rfkill", budget(5.0))
            .unwrap());
        let _ = daemon.kill();
        let _ = daemon.wait();
    }
}
