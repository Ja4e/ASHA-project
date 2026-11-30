// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the native systemd1 D-Bus client for the startup service
//! Preflight — the replacement direction the audit verified
//! (zbus 5, already a workspace dependency; no new crates).
//!
//! The operations map 1:1 onto what `systemctl is-active` /
//! `systemctl --no-ask-password start` actually do:
//!
//! * status: `org.freedesktop.systemd1.Manager.GetUnit(unit)` → the
//!   unit object path, then `org.freedesktop.DBus.Properties.Get`
//!   for `ActiveState`/`SubState` on `org.freedesktop.systemd1.Unit`;
//!   the ActiveState string IS the `is-active` stdout vocabulary, so
//!   the registry classification sets apply unchanged.
//! * start: `Manager.StartUnit(unit, "fail")` — the same call
//!   systemctl makes (`--no-ask-password` never prompts on D-Bus;
//!   polkit authorization is identical: an authorization failure
//!   surfaces as a D-Bus `AccessDenied` error, which the caller maps
//!   onto the existing sudo escalation policy).
//!
//! Fallback policy (the table):
//!
//! | outcome | category | fallback? |
//! |---|---|---|
//! | connect to the bus fails | `Connect` (caller passes None) | yes — the command path |
//! | `org.freedesktop.systemd1` not owned | `NameAbsent` | yes (the command path) |
//! | method error (definite) | `MethodError`/`NoSuchUnit` | no |
//! | `AccessDenied` | `AccessDenied` | status: abort; start: the command path WITH the existing sudo policy |
//! | deadline elapses after dispatch | `DispatchUncertain` | NEVER (a state-changing re-run could duplicate the operation) |
//!
//! Every call runs under the caller's deadline on a watchdog thread:
//! A blocking zbus call that outlives the budget reports
//! `DispatchUncertain` (the worker thread is left to the zbus reply
//! Timeout — it is detached by design and documented here).
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use zbus::zvariant::OwnedObjectPath;

/// The service name systemd owns on the system bus.
const SYSTEMD1_NAME: &str = "org.freedesktop.systemd1";
/// The manager object.
const SYSTEMD1_PATH: &str = "/org/freedesktop/systemd1";
/// The manager interface.
const SYSTEMD1_MANAGER_IFACE: &str = "org.freedesktop.systemd1.Manager";
/// The unit property interface.
const SYSTEMD1_UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";

/// The outcome category of a native systemd1 operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemdError {
    /// `org.freedesktop.systemd1` is not owned on the connected bus
    /// (no systemd D-Bus service) — transport stage.
    NameAbsent,
    /// The unit is not loaded (definite negative).
    NoSuchUnit,
    /// A polkit/permission denial.
    AccessDenied,
    /// The call was dispatched but its outcome is unknown (the
    /// Deadline elapsed, the connection was lost, or the worker
    /// Failed). State-changing callers must NOT re-run it.
    DispatchUncertain(String),
    /// A definite method-reply error.
    MethodError(String),
}

impl std::fmt::Display for SystemdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NameAbsent => write!(f, "org.freedesktop.systemd1 not owned on the bus"),
            Self::NoSuchUnit => write!(f, "no such unit"),
            Self::AccessDenied => write!(f, "access denied"),
            Self::DispatchUncertain(what) => write!(f, "{what} uncertain after dispatch"),
            Self::MethodError(e) => write!(f, "method error: {e}"),
        }
    }
}

/// A method-reply error classified by name (and, for the mock's
/// Marker text, message).
fn classify_reply_error(name: Option<&str>, msg: Option<&str>) -> SystemdError {
    let name = name.unwrap_or_default();
    let msg = msg.unwrap_or_default();
    if name.ends_with("AccessDenied") || msg.contains("AccessDenied") {
        SystemdError::AccessDenied
    } else if name.ends_with("NoSuchUnit") || msg.contains("NoSuchUnit") {
        SystemdError::NoSuchUnit
    } else if name.ends_with("ServiceUnknown") || name.ends_with("NameHasNoOwner") {
        SystemdError::NameAbsent
    } else {
        SystemdError::MethodError(format!("{name}{msg}").trim().to_owned())
    }
}

fn map_zbus_error(e: zbus::Error) -> SystemdError {
    match e {
        zbus::Error::MethodError(name, msg, _) => {
            classify_reply_error(Some(name.as_str()), msg.as_deref())
        }
        zbus::Error::FDO(fdo) => {
            let msg = fdo.to_string();
            classify_reply_error(None, Some(&msg))
        }
        other => SystemdError::MethodError(format!("{other}")),
    }
}

/// Run one blocking zbus call under the deadline on a watchdog
/// Thread. On timeout the outcome is `DispatchUncertain` — the call
/// May or may not have been applied; the worker thread is detached
/// (zbus's own reply timeout eventually reaps it).
fn bounded_call<T: Send + 'static>(
    what: &'static str,
    deadline: Instant,
    f: impl FnOnce() -> zbus::Result<T> + Send + 'static,
) -> Result<T, SystemdError> {
    let (tx, rx) = std::sync::mpsc::channel::<zbus::Result<T>>();
    std::thread::Builder::new()
        .name(format!("asha-sysd-{what}"))
        .spawn(move || {
            // A panic in the worker still surfaces as an uncertain
            // Outcome (Disconnected below), never a hang.
            let _ = tx.send(f());
        })
        .map_err(|e| SystemdError::DispatchUncertain(format!("{what} spawn: {e}")))?;
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(SystemdError::DispatchUncertain(what.to_owned()));
    }
    match rx.recv_timeout(left) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(map_zbus_error(e)),
        Err(RecvTimeoutError::Timeout) => Err(SystemdError::DispatchUncertain(what.to_owned())),
        Err(RecvTimeoutError::Disconnected) => Err(SystemdError::DispatchUncertain(format!(
            "{what} worker failed"
        ))),
    }
}

/// The native systemd1 client. Owns its zbus connection and the
/// Runtime that keeps it alive (the manager's one-connection
/// Pattern; this one lives only for the preflight).
pub struct Systemd1 {
    conn: zbus::blocking::Connection,
    /// Keeps the async connection's executor alive; dropped with the
    /// Client.
    _runtime: tokio::runtime::Runtime,
}

impl Systemd1 {
    /// Connect to the system bus (or the given address — the
    /// Integration-test hook). `Err` is the TRANSPORT stage: the
    /// Caller's documented fallback is the command path.
    pub fn connect(bus_address: Option<&str>) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| format!("systemd1 runtime: {e}"))?;
        let builder = match bus_address {
            Some(addr) => zbus::connection::Builder::address(addr),
            None => zbus::connection::Builder::system(),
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

    /// The unit's `ActiveState`/`SubState` (the `is-active`
    /// Vocabulary). Read-only: a `DispatchUncertain` here is a
    /// Definite abort for the caller (conservative — no re-read).
    pub fn unit_states(
        &self,
        unit: &str,
        deadline: Instant,
    ) -> Result<(String, String), SystemdError> {
        let conn = self.conn.clone();
        let unit = unit.to_owned();
        bounded_call("GetUnit", deadline, move || {
            let manager = zbus::blocking::Proxy::new(
                &conn,
                SYSTEMD1_NAME,
                SYSTEMD1_PATH,
                SYSTEMD1_MANAGER_IFACE,
            )?;
            let path: OwnedObjectPath = manager.call("GetUnit", &(unit.clone()))?;
            let props = zbus::blocking::fdo::PropertiesProxy::builder(&conn)
                .destination(SYSTEMD1_NAME)?
                .path(path.as_str())?
                .build()?;
            let iface: zbus::names::InterfaceName<'_> = SYSTEMD1_UNIT_IFACE
                .try_into()
                .map_err(|e| zbus::fdo::Error::Failed(format!("iface: {e}")))?;
            let active: String = props
                .get(iface.clone(), "ActiveState")?
                .try_into()
                .map_err(|e| zbus::fdo::Error::Failed(format!("ActiveState: {e}")))?;
            let sub: String = props
                .get(iface, "SubState")?
                .try_into()
                .map_err(|e| zbus::fdo::Error::Failed(format!("SubState: {e}")))?;
            Ok((active, sub))
        })
    }

    /// `Manager.StartUnit(unit, "fail")` — the `--no-ask-password
    /// Start` equivalent. STATE-CHANGING: `DispatchUncertain` must
    /// Never be re-run by the caller.
    pub fn start_unit(&self, unit: &str, deadline: Instant) -> Result<(), SystemdError> {
        let conn = self.conn.clone();
        let unit = unit.to_owned();
        bounded_call("StartUnit", deadline, move || {
            let manager = zbus::blocking::Proxy::new(
                &conn,
                SYSTEMD1_NAME,
                SYSTEMD1_PATH,
                SYSTEMD1_MANAGER_IFACE,
            )?;
            let _job: OwnedObjectPath = manager.call("StartUnit", &(unit.clone(), "fail"))?;
            Ok(())
        })
    }

    /// The bounded call helper exposed for the fallback deadline
    /// Shape (tests assert the contract).
    pub fn budget_from(timeout_s: f64) -> (Instant, Duration) {
        let d = Duration::from_secs_f64(timeout_s.clamp(0.001, 3600.0));
        (Instant::now() + d, d)
    }
}

/// The deterministic mock systemd1 service (test-only, shared by the
/// Client tests here and the startup preflight tests).
#[cfg(test)]
pub(crate) mod mock_support {
    use super::*;
    use std::sync::{Arc, Mutex};
    use zbus::interface;

    /// The mock systemd1 service state: what GetUnit / StartUnit /
    /// Properties.Get answer.
    #[derive(Default, Clone)]
    pub(crate) struct MockBehavior {
        pub(crate) active_state: String,
        pub(crate) sub_state: String,
        pub(crate) get_unit_error: Option<String>,
        pub(crate) start_error: Option<String>,
        /// Sleep before answering (for the after-dispatch timeout).
        pub(crate) start_delay_ms: u64,
        pub(crate) get_delay_ms: u64,
    }

    #[derive(Default)]
    pub(crate) struct Recorded {
        pub(crate) get_unit: Vec<String>,
        pub(crate) start_unit: Vec<(String, String)>,
    }

    pub(crate) struct MockManager {
        state: Arc<Mutex<(MockBehavior, Recorded)>>,
    }

    #[interface(name = "org.freedesktop.systemd1.Manager")]
    impl MockManager {
        async fn get_unit(&self, name: &str) -> zbus::fdo::Result<OwnedObjectPath> {
            let (delay_ms, error) = {
                let mut guard = self.state.lock().unwrap();
                guard.1.get_unit.push(name.to_owned());
                (guard.0.get_delay_ms, guard.0.get_unit_error.clone())
            };

            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }

            if let Some(err) = error {
                // AccessDenied by name; NoSuchUnit via the marker text
                // (the client also maps the real
                // Org.freedesktop.systemd1.NoSuchUnit name).
                if err.contains("AccessDenied") {
                    return Err(zbus::fdo::Error::AccessDenied(err));
                }
                return Err(zbus::fdo::Error::Failed(format!("NoSuchUnit: {err}")));
            }

            Ok(
                OwnedObjectPath::try_from("/org/freedesktop/systemd1/unit/mock")
                    .expect("unit path"),
            )
        }

        async fn start_unit(&self, name: &str, mode: &str) -> zbus::fdo::Result<OwnedObjectPath> {
            let (delay_ms, error) = {
                let mut guard = self.state.lock().unwrap();
                guard.1.start_unit.push((name.to_owned(), mode.to_owned()));
                (guard.0.start_delay_ms, guard.0.start_error.clone())
            };

            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }

            if let Some(err) = error {
                if err.contains("AccessDenied") {
                    return Err(zbus::fdo::Error::AccessDenied(err));
                }
                return Err(zbus::fdo::Error::Failed(err));
            }

            Ok(OwnedObjectPath::try_from("/org/freedesktop/systemd1/job/mock").expect("job path"))
        }
    }

    /// The unit object: ActiveState/SubState as REAL properties —
    /// Zbus's object server then answers the standard
    /// Org.freedesktop.DBus.Properties.Get for them.
    pub(crate) struct MockUnit {
        state: Arc<Mutex<(MockBehavior, Recorded)>>,
    }

    #[interface(name = "org.freedesktop.systemd1.Unit")]
    impl MockUnit {
        #[zbus(property)]
        fn active_state(&self) -> String {
            self.state.lock().unwrap().0.active_state.clone()
        }

        #[zbus(property)]
        fn sub_state(&self) -> String {
            self.state.lock().unwrap().0.sub_state.clone()
        }
    }

    /// A private dbus-daemon with the mock systemd1 served (the
    /// Established mock-bus pattern from asha-mock-bluez).
    pub(crate) struct MockBus {
        pub(crate) address: String,
        pub(crate) state: Arc<Mutex<(MockBehavior, Recorded)>>,
        _server: zbus::Connection,
        _daemon: std::process::Child,
        _dir: tempfile::TempDir,
    }

    /// The process-global test runtime (the mock-bus pattern: the
    /// Connection's executor tasks must outlive `block_on`, so the
    /// Runtime is a OnceLock static — a temporary runtime would drop
    /// The object server the moment it goes out of scope).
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

    /// A minimal private bus config with NO service directories: this
    /// Sandbox ships an activation entry for org.freedesktop.systemd1
    /// On session buses, and dbus-daemon would try (and stall) on
    /// Launching it — both for our own RequestName and for the
    /// Client's calls. A config-file bus with no servicedirs has no
    /// Activation at all, so name ownership is exactly what the mock
    /// Claims.
    pub(crate) fn spawn_private_bus(dir: &std::path::Path) -> (String, std::process::Child) {
        let socket = dir.join("bus");
        let config = dir.join("bus.conf");
        std::fs::write(
            &config,
            format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
                 \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context=\"default\">
    <allow send_destination=\"*\"/>
    <allow receive_sender=\"*\"/>
    <allow own=\"*\"/>
  </policy>
</busconfig>",
                socket.display()
            ),
        )
        .unwrap();
        let mut daemon = std::process::Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .arg("--nofork")
            .arg("--print-address=1")
            .stdout(std::process::Stdio::piped())
            // The daemon must NOT inherit our stderr: a leaked daemon
            // Holding the test pipeline's write end keeps pipes open
            // Forever.
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("dbus-daemon");
        let address = {
            use std::io::BufRead;
            let stdout = daemon.stdout.take().expect("daemon stdout");
            let mut reader = std::io::BufReader::new(stdout);
            let mut line = String::new();
            reader.read_line(&mut line).expect("bus address line");
            line.trim().to_owned()
        };
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        (address, daemon)
    }

    impl Drop for MockBus {
        fn drop(&mut self) {
            let _ = self._daemon.kill();
            let _ = self._daemon.wait();
        }
    }

    impl MockBus {
        pub(crate) fn start(behavior: MockBehavior) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (address, daemon) = spawn_private_bus(dir.path());
            let state = Arc::new(Mutex::new((behavior, Recorded::default())));
            let server = {
                let manager = MockManager {
                    state: Arc::clone(&state),
                };
                let unit = MockUnit {
                    state: Arc::clone(&state),
                };
                let builder = zbus::connection::Builder::address(address.as_str())
                    .unwrap()
                    .serve_at("/org/freedesktop/systemd1", manager)
                    .unwrap()
                    .serve_at("/org/freedesktop/systemd1/unit/mock", unit)
                    .unwrap()
                    .name(SYSTEMD1_NAME)
                    .unwrap();
                runtime().block_on(builder.build()).unwrap()
            };
            // `Builder::build` completes the connection setup, but keep
            // the fixture deterministic by waiting until the private
            // daemon reports the service name as owned before handing
            // the address to a client. This avoids a startup race where
            // the test client can observe NameAbsent immediately after
            // the mock server connection is created.
            let probe_async = runtime()
                .block_on(
                    zbus::connection::Builder::address(address.as_str())
                        .unwrap()
                        .build(),
                )
                .unwrap();
            let probe = zbus::blocking::Connection::from(probe_async);
            let dbus = zbus::blocking::fdo::DBusProxy::new(&probe).unwrap();
            let mut owned = false;
            for _ in 0..100 {
                let service_name = zbus::names::BusName::try_from(SYSTEMD1_NAME).unwrap();
                if dbus.name_has_owner(service_name).unwrap_or(false) {
                    owned = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                owned,
                "mock systemd1 service did not acquire its D-Bus name"
            );
            Self {
                address,
                state,
                _server: server,
                _daemon: daemon,
                _dir: dir,
            }
        }

        /// A bus with NO systemd1 owner (the NameAbsent scenario).
        pub(crate) fn start_empty() -> (String, std::process::Child, tempfile::TempDir) {
            let dir = tempfile::tempdir().unwrap();
            let (address, daemon) = spawn_private_bus(dir.path());
            (address, daemon, dir)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock_support::{MockBehavior, MockBus};
    use super::*;

    fn active_behavior() -> MockBehavior {
        MockBehavior {
            active_state: "active".into(),
            sub_state: "running".into(),
            ..Default::default()
        }
    }

    #[test]
    fn connect_to_a_dead_address_is_the_transport_stage() {
        assert!(Systemd1::connect(Some("unix:path=/nonexistent/asha-bus")).is_err());
    }

    #[test]
    fn active_state_is_read_natively() {
        let bus = MockBus::start(active_behavior());
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(5.0);
        assert_eq!(
            client.unit_states("bluetooth.service", deadline).unwrap(),
            ("active".to_owned(), "running".to_owned())
        );
    }

    #[test]
    fn inactive_and_transitioning_states_flow_through_the_same_read() {
        for state in ["inactive", "activating", "deactivating", "failed"] {
            let behavior = MockBehavior {
                active_state: state.into(),
                sub_state: "dead".into(),
                ..Default::default()
            };
            let bus = MockBus::start(behavior);
            let client = Systemd1::connect(Some(&bus.address)).unwrap();
            let (deadline, _) = Systemd1::budget_from(5.0);
            assert_eq!(
                client.unit_states("bluetooth.service", deadline).unwrap().0,
                state
            );
        }
    }

    #[test]
    fn missing_unit_is_a_definite_negative() {
        let bus = MockBus::start(MockBehavior {
            get_unit_error: Some("unit bluetooth.service is not loaded".into()),
            ..Default::default()
        });
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(5.0);
        assert_eq!(
            client
                .unit_states("bluetooth.service", deadline)
                .unwrap_err(),
            SystemdError::NoSuchUnit
        );
    }

    #[test]
    fn an_unowned_systemd1_name_is_the_name_absent_category() {
        let (address, mut daemon, _dir) = MockBus::start_empty();
        let client = Systemd1::connect(Some(&address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(5.0);
        assert_eq!(
            client
                .unit_states("bluetooth.service", deadline)
                .unwrap_err(),
            SystemdError::NameAbsent
        );
        let _ = daemon.kill();
        let _ = daemon.wait();
    }

    #[test]
    fn access_denied_on_the_read_is_classified() {
        let bus = MockBus::start(MockBehavior {
            get_unit_error: Some("AccessDenied: not authorized".into()),
            ..Default::default()
        });
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(5.0);
        assert_eq!(
            client
                .unit_states("bluetooth.service", deadline)
                .unwrap_err(),
            SystemdError::AccessDenied
        );
    }

    #[test]
    fn start_unit_succeeds_and_carries_the_fail_job_mode() {
        let bus = MockBus::start(active_behavior());
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(5.0);
        client.start_unit("bluetooth.service", deadline).unwrap();
        let guard = bus.state.lock().unwrap();
        assert_eq!(
            guard.1.start_unit,
            vec![("bluetooth.service".to_owned(), "fail".to_owned())]
        );
    }

    #[test]
    fn start_unit_definite_failure_and_access_denied_are_classified() {
        let bus = MockBus::start(MockBehavior {
            start_error: Some("start refused".into()),
            ..Default::default()
        });
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(5.0);
        let err = client
            .start_unit("bluetooth.service", deadline)
            .unwrap_err();
        assert!(matches!(err, SystemdError::MethodError(_)), "{err:?}");

        let bus = MockBus::start(MockBehavior {
            start_error: Some("AccessDenied: polkit".into()),
            ..Default::default()
        });
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(5.0);
        assert_eq!(
            client
                .start_unit("bluetooth.service", deadline)
                .unwrap_err(),
            SystemdError::AccessDenied
        );
    }

    #[test]
    fn start_unit_after_dispatch_timeout_is_uncertain() {
        let bus = MockBus::start(MockBehavior {
            start_delay_ms: 3000,
            ..Default::default()
        });
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(0.3);
        assert_eq!(
            client
                .start_unit("bluetooth.service", deadline)
                .unwrap_err(),
            SystemdError::DispatchUncertain("StartUnit".into())
        );
        // The call WAS dispatched (the mock recorded it): the caller
        // Must never re-run it.
        let guard = bus.state.lock().unwrap();
        assert_eq!(guard.1.start_unit.len(), 1);
    }

    #[test]
    fn a_read_after_dispatch_timeout_is_also_reported_not_swallowed() {
        let bus = MockBus::start(MockBehavior {
            get_delay_ms: 3000,
            ..Default::default()
        });
        let client = Systemd1::connect(Some(&bus.address)).unwrap();
        let (deadline, _) = Systemd1::budget_from(0.3);
        assert!(matches!(
            client
                .unit_states("bluetooth.service", deadline)
                .unwrap_err(),
            SystemdError::DispatchUncertain(_)
        ));
    }
}
