// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Settings snapshots: the registry keys this subsystem consumes, with
//! The exact registered defaults. The full 675-setting registry itself
//! Lives in `asha-config` (differentially verified against the Python
//! Implementation); these snapshots carry only what the Bluetooth
//! Subsystem reads, so no second registry exists. Environment
//! Overrides follow the registry's documented `ENV:` mapping
//! (`ASHA_<SECTION>_<KEY>`).

/// `DBUS.*` keys consumed here.
#[derive(Debug, Clone)]
pub struct DbusSettings {
    /// `DBUS.PAIR_UNKNOWN_STATE_POLICY`: `fail_closed` (default) blocks
    /// A connect when the pairing state cannot be determined;
    /// `fail_open` proceeds.
    pub pair_unknown_state_policy: PairUnknownStatePolicy,
    /// `DBUS.MISSING_OBJECT_ERROR_MARKERS`: substrings of an error name
    /// Or message meaning the object no longer exists.
    pub missing_object_error_markers: Vec<String>,
    /// `DBUS.STALE_OBJECT_ERROR_MARKERS`: additional substrings
    /// (besides MISSING) treated as stale-object evidence.
    pub stale_object_error_markers: Vec<String>,
    /// Per-call GATT timeout (`DBUS.GATT_TIMEOUT_S`, seconds).
    pub gatt_timeout_s: f64,
    /// `DBUS.CALL_TIMEOUT` (15.0): the per-call property/method
    /// Deadline.
    pub call_timeout_s: f64,
    /// `DBUS.CONNECT_TIMEOUT` (30.0): the native Connect reply
    /// Deadline.
    pub connect_timeout_s: f64,
    /// `DBUS.PAIR_TIMEOUT` (10.0): the Pair reply deadline.
    pub pair_timeout_s: f64,
    /// `DBUS.MANUAL_PAIR_WIRE_TIMEOUT` (60.0): the reply deadline for
    /// one explicit manual Pair/Connect submission.
    pub manual_pair_wire_timeout_s: f64,
    /// `DBUS.MANUAL_PAIR_RETRYABLE_ERRORS` / `_REJECTED_ERRORS` /
    /// `_ABORT_ERROR` / `_ABORT_DETAIL`: the known-outcome
    /// classification of a manual Pair/Connect failure. A failure
    /// outside these lists is an UNKNOWN outcome (the workflow fails
    /// closed).
    pub manual_pair_retryable_errors: Vec<String>,
    pub manual_pair_rejected_errors: Vec<String>,
    pub manual_pair_abort_error: String,
    pub manual_pair_abort_detail: String,
    /// `DBUS.DISCOVERY_TIMEOUT` (5.0): the StartDiscovery /
    /// StopDiscovery reply deadline.
    pub discovery_timeout_s: f64,
    /// `DBUS.POWER_OFF_TIMEOUT` (5.0): the adapter Powered=false
    /// Reply deadline (APP.DISCONNECT_ON_EXIT's power-off).
    pub power_off_timeout_s: f64,
    /// `DBUS.AGENT_WIRE_TIMEOUT` (5.0): the RegisterAgent /
    /// RequestDefaultAgent reply deadline.
    pub agent_wire_timeout_s: f64,
    /// `DBUS.ADAPTER_PROPERTY_TIMEOUT` (2.0): the adapter
    /// Powered/PowerState property read deadline.
    pub adapter_property_timeout_s: f64,
    /// `APP.DBUS_PROBE_TIMEOUT` (1.0): the authoritative Connected
    /// Property probe before GATT work.
    pub probe_timeout_s: f64,
    // ----.1: the bus identities (interface names, paths,
    // ---- the service name) — previously hardcoded constants.
    /// `DBUS.SERVICE_NAME` ("org.bluez"): the BlueZ well-known name
    /// Every proxy and signal subscription targets.
    pub service_name: String,
    /// `DBUS.DEVICE_IFACE` ("org.bluez.Device1").
    pub device_iface: String,
    /// `DBUS.ADAPTER_IFACE` ("org.bluez.Adapter1").
    pub adapter_iface: String,
    /// `DBUS.GATT_SERVICE_IFACE` ("org.bluez.GattService1").
    pub gatt_service_iface: String,
    /// `DBUS.GATT_CHAR_IFACE` ("org.bluez.GattCharacteristic1").
    pub gatt_char_iface: String,
    /// `DBUS.OBJECT_MANAGER_IFACE`
    /// ("org.freedesktop.DBus.ObjectManager").
    pub object_manager_iface: String,
    /// `DBUS.PROPERTIES_IFACE` ("org.freedesktop.DBus.Properties").
    pub properties_iface: String,
    /// `DBUS.AGENT_MANAGER_IFACE` ("org.bluez.AgentManager1").
    pub agent_manager_iface: String,
    /// `DBUS.AGENT_IFACE` ("org.bluez.Agent1").
    pub agent_iface: String,
    /// `DBUS.AGENT_MANAGER_PATH` ("/org/bluez").
    pub agent_manager_path: String,
    /// `DBUS.AGENT_PATH` ("/org/asha_manager/agent"): the object path
    /// This manager's agent serves.
    pub agent_path: String,
    /// `DBUS.AD_MANAGER_IFACE` ("org.bluez.LEAdvertisingManager1").
    pub ad_manager_iface: String,
    /// `DBUS.AD_IFACE` ("org.bluez.LEAdvertisement1").
    pub ad_iface: String,
    /// `DBUS.AD_PATH_BASE` ("/org/bluez/example/advertisement"): the
    /// Parent path for this manager's advertisement objects.
    pub ad_path_base: String,
    /// `DBUS.DEFAULT_ADAPTER` ("hci0"): the preferred adapter slot.
    pub default_adapter: String,
    /// `DBUS.SYSFS_ADAPTER_DIR` ("/sys/class/bluetooth"): where the
    /// Sysfs adapter presence check looks.
    pub sysfs_adapter_dir: String,
    /// `DBUS.SHORT_UUID_PATTERN` ("^[0-9a-f]{4}$"): the 16-bit UUID
    /// Spelling the GATT profile accepts.
    pub short_uuid_pattern: String,
    /// `DBUS.UUID_BASE_FMT` ("0000%s-0000-1000-8000-00805f9b34fb"):
    /// The 128-bit expansion format a short UUID resolves through.
    pub uuid_base_fmt: String,
    // ----.1: caches and limits.
    /// `DBUS.CACHE_MAX_SIZE` (64): the positive path-cache and
    /// Characteristic-cache capacity (the clear-on-overflow guard).
    pub cache_max_size: usize,
    /// `DBUS.PATH_MISS_LOG_INTERVAL` (30.0): the per-address rate limit
    /// For path-miss DEBUG logging (paces LOGGING only, never the
    /// Retry semantics).
    pub path_miss_log_interval_s: f64,
    /// `DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS` (2): total Connect attempts
    /// When BlueZ reports the resolved object missing (drop the stale
    /// Path, re-resolve, retry).
    pub connect_path_resolve_attempts: u32,
    // ----.1: error classification lists.
    /// `DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS`: error names whose Connect
    /// Outcome is UNKNOWN (retryable), never a confirmed failure.
    pub connect_unknown_outcome_errors: Vec<String>,
    /// `DBUS.PAIR_TIMEOUT_ERROR_MARKERS`: error markers that classify a
    /// Pair failure as a timeout.
    pub pair_timeout_error_markers: Vec<String>,
    /// `DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES`: read-failure suffixes
    /// Meaning the characteristic read timed out.
    pub gatt_read_timeout_suffixes: Vec<String>,
    /// `DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES`: read-failure
    /// Suffixes meaning the characteristic is unsupported.
    pub gatt_read_unsupported_suffixes: Vec<String>,
    /// `DBUS.AGENT_CANCEL_ERROR` ("org.bluez.Error.Canceled"): the
    /// Error the agent reports for an aborted pairing request.
    pub agent_cancel_error: String,
    // ----.1: timeouts and margins.
    /// `DBUS.ADVERTISEMENT_TIMEOUT` (10.0): the UnregisterAdvertisement
    /// Reply deadline.
    pub advertisement_timeout_s: f64,
    /// `DBUS.AGENT_PROXY_TIMEOUT` (10.0): the agent-side proxy
    /// Operation deadline.
    pub agent_proxy_timeout_s: f64,
    /// `DBUS.CONNECT_PROXY_MARGIN` (5.0): the deadline headroom added
    /// Around the Connect reply wait.
    pub connect_proxy_margin_s: f64,
    /// `DBUS.STARTUP_PROXY_MARGIN` (10.0): the deadline headroom for
    /// Startup-path proxy operations.
    pub startup_proxy_margin_s: f64,
    /// `DBUS.PAIR_PROXY_MARGIN` (5.0): the deadline headroom added
    /// Around the Pair reply wait.
    pub pair_proxy_margin_s: f64,
    /// `DBUS.INTERFACE_WAIT_TIMEOUT` (5.0): how long to wait for a
    /// Manager interface (LEAdvertisingManager1 / GattManager1) to
    /// Appear on the adapter.
    pub interface_wait_timeout_s: f64,
    /// `DBUS.INTERFACE_WAIT_POLL_INTERVAL` (0.01): the poll cadence
    /// Inside that wait.
    pub interface_wait_poll_interval_s: f64,
    /// `DBUS.WORKER_JOIN_TIMEOUT` (5.0): the D-Bus worker join budget
    /// At shutdown.
    pub worker_join_timeout_s: f64,
    /// `BTP.SERVICES_RESOLVED_POLL_INTERVAL` (0.2): the poll cadence
    /// Of the ServicesResolved wait in the DBus connect path
    /// (pool.py:56's wait loop — the BTP family key, consumed by the
    /// Rust DBus backend per the Python's own fallback chain).
    pub services_resolved_poll_interval_s: f64,
    /// `BTP.SERVICES_RESOLVED_TIMEOUT` (15.0): the deadline of the
    /// ServicesResolved wait after a fresh Connect (gatt.rs). `0` is
    /// the UNBOUNDED sentinel: no deadline and no safety poll — the
    /// wait is purely event-driven (one condvar wake per Device1
    /// PropertiesChanged), still ended by shutdown at once.
    pub services_resolved_timeout_s: f64,
    /// `BTP.CONNECT_FAILURE_RECHECK_S` (2.0): after a Connect reply
    /// says failed, how long the authoritative Connected state is
    /// re-checked before the failure is allowed to escalate
    /// (monitor.rs). `0` disables the re-check (the reply is taken at
    /// face value).
    pub connect_failure_recheck_s: f64,
    /// `BTP.CONNECT_IN_PROGRESS_RECHECK_S` (6.0): the same window for
    /// an `InProgress` reply (the settling is longer). `0` disables.
    pub connect_in_progress_recheck_s: f64,
    /// `DBUS.WAIT_SAFETY_SLICE_S` (1.0): the missed-signal safety
    /// slice of the event-driven adapter wait (monitor.rs) — every
    /// slice re-reads the authoritative Powered state in case a
    /// signal was lost. `0` = pure event-driven: no slice, no
    /// polling at all (a lost wake-up is then only healed by the
    /// NEXT signal). The default keeps the r16 pacing.
    pub wait_safety_slice_s: f64,
    // ----.1: toggles.
    /// `DBUS.AGENT` (false): register this manager's pairing agent at
    /// Startup (the backend's own gate; the application's
    /// AgentOptions remain the wiring point).
    pub agent_enabled: bool,
    /// `DBUS.AGENT_PROCEED_ON_FAILURE` (false): proceed without the
    /// Agent when registration fails (false: the failure is fatal to
    /// The startup path that required it).
    pub agent_proceed_on_failure: bool,
    /// `DBUS.POWER_CONTROL` (false): whether the backend itself manages
    /// Adapter power (Powered writes); false leaves power decisions to
    /// The application's startup preflight.
    pub power_control: bool,
    /// `DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL` (true): verify a
    /// StopDiscovery through the discovery-state signal instead of a
    /// Follow-up property read.
    pub discovery_verify_stopped_signal: bool,
    /// `DBUS.TRACE` (""): the config-file tier of the [DBUS-TRACE]
    /// Gate (same vocabulary as the ENV.DBUS_TRACE_KEY variable:
    /// "on"/"off"/"" = default).
    pub trace: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairUnknownStatePolicy {
    FailClosed,
    FailOpen,
}

impl Default for DbusSettings {
    fn default() -> Self {
        Self {
            pair_unknown_state_policy: PairUnknownStatePolicy::FailClosed,
            missing_object_error_markers: vec!["UnknownObject".to_owned()],
            // The registered default adds no stale markers beyond the
            // Missing ones.
            stale_object_error_markers: Vec::new(),
            gatt_timeout_s: 10.0,
            // DBUS.CALL/CONNECT/PAIR_TIMEOUT (defaults.py).
            call_timeout_s: 15.0,
            connect_timeout_s: 30.0,
            pair_timeout_s: 10.0,
            manual_pair_wire_timeout_s: 60.0,
            manual_pair_retryable_errors: vec!["org.bluez.Error.ConnectionAttemptFailed".to_owned()],
            manual_pair_rejected_errors: vec![
                "org.bluez.Error.AuthenticationRejected".to_owned(),
                "org.bluez.Error.AuthenticationCanceled".to_owned(),
                "org.bluez.Error.AuthenticationFailed".to_owned(),
                "org.bluez.Error.AuthenticationTimeout".to_owned(),
                "org.bluez.Error.NotReady".to_owned(),
                "org.bluez.Error.NotSupported".to_owned(),
                "org.bluez.Error.AlreadyExists".to_owned(),
                "org.freedesktop.DBus.Error.UnknownObject".to_owned(),
            ],
            manual_pair_abort_error: "org.bluez.Error.Failed".to_owned(),
            manual_pair_abort_detail: "le-connection-abort-by-local".to_owned(),
            // DBUS.DISCOVERY/POWER_OFF/AGENT_WIRE/ADAPTER_PROPERTY
            // Timeouts (defaults.py).
            discovery_timeout_s: 5.0,
            power_off_timeout_s: 5.0,
            agent_wire_timeout_s: 5.0,
            adapter_property_timeout_s: 2.0,
            probe_timeout_s: 1.0,
            //.1 identities (registry defaults).
            service_name: "org.bluez".to_owned(),
            device_iface: "org.bluez.Device1".to_owned(),
            adapter_iface: "org.bluez.Adapter1".to_owned(),
            gatt_service_iface: "org.bluez.GattService1".to_owned(),
            gatt_char_iface: "org.bluez.GattCharacteristic1".to_owned(),
            object_manager_iface: "org.freedesktop.DBus.ObjectManager".to_owned(),
            properties_iface: "org.freedesktop.DBus.Properties".to_owned(),
            agent_manager_iface: "org.bluez.AgentManager1".to_owned(),
            agent_iface: "org.bluez.Agent1".to_owned(),
            agent_manager_path: "/org/bluez".to_owned(),
            agent_path: "/org/asha_manager/agent".to_owned(),
            ad_manager_iface: "org.bluez.LEAdvertisingManager1".to_owned(),
            ad_iface: "org.bluez.LEAdvertisement1".to_owned(),
            ad_path_base: "/org/bluez/example/advertisement".to_owned(),
            default_adapter: "hci0".to_owned(),
            sysfs_adapter_dir: "/sys/class/bluetooth".to_owned(),
            short_uuid_pattern: "^[0-9a-f]{4}$".to_owned(),
            uuid_base_fmt: "0000%s-0000-1000-8000-00805f9b34fb".to_owned(),
            //.1 caches and limits (registry defaults).
            cache_max_size: 64,
            path_miss_log_interval_s: 30.0,
            connect_path_resolve_attempts: 2,
            //.1 classification lists (registry defaults).
            connect_unknown_outcome_errors: vec![
                "org.freedesktop.DBus.Error.NoReply".to_owned(),
                "org.freedesktop.DBus.Error.Timeout".to_owned(),
            ],
            pair_timeout_error_markers: vec!["NoReply".to_owned()],
            gatt_read_timeout_suffixes: vec![
                "NoReply".to_owned(),
                "Timeout".to_owned(),
                "TimedOut".to_owned(),
            ],
            gatt_read_unsupported_suffixes: vec!["NotSupported".to_owned()],
            agent_cancel_error: "org.bluez.Error.Canceled".to_owned(),
            //.1 timeouts and margins (registry defaults).
            advertisement_timeout_s: 10.0,
            agent_proxy_timeout_s: 10.0,
            connect_proxy_margin_s: 5.0,
            startup_proxy_margin_s: 10.0,
            pair_proxy_margin_s: 5.0,
            interface_wait_timeout_s: 5.0,
            interface_wait_poll_interval_s: 0.01,
            worker_join_timeout_s: 5.0,
            services_resolved_poll_interval_s: 0.2,
            services_resolved_timeout_s: 15.0,
            connect_failure_recheck_s: 2.0,
            connect_in_progress_recheck_s: 6.0,
            wait_safety_slice_s: 1.0,
            //.1 toggles (registry defaults).
            agent_enabled: false,
            agent_proceed_on_failure: false,
            power_control: false,
            discovery_verify_stopped_signal: true,
            trace: String::new(),
        }
    }
}

impl DbusSettings {
    /// Resolve every consumed DBUS.* key through the real resolver
    /// (.1): precedence ENV > CLI > file > profile >
    /// Registry default, with the registry default as the
    /// Coercion-failure fallback (never a consumer-side literal).
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let d = Self::default();
        let getf = |key: &str| {
            let registered = resolver.registry().default_of(key).cloned();
            resolver
                .get(key, TypeHint::Float, registered, None, None)
                .as_f64()
        };
        let geti = |key: &str| {
            let registered = resolver.registry().default_of(key).cloned();
            resolver
                .get(key, TypeHint::Int, registered, None, None)
                .as_i64()
        };
        let getb = |key: &str| {
            let registered = resolver.registry().default_of(key).cloned();
            resolver
                .get(key, TypeHint::Bool, registered, None, None)
                .as_bool()
        };
        let gets = |key: &str| {
            let registered = resolver.registry().default_of(key).cloned();
            resolver
                .get(key, TypeHint::Str, registered, None, None)
                .as_str()
                .map(str::to_string)
        };
        let get_list = |key: &str| {
            let registered = resolver.registry().default_of(key).cloned();
            resolver
                .get(key, TypeHint::List, registered, None, None)
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let policy = gets("DBUS.PAIR_UNKNOWN_STATE_POLICY")
            .map(|v| match v.as_str() {
                "fail_open" => PairUnknownStatePolicy::FailOpen,
                _ => PairUnknownStatePolicy::FailClosed,
            })
            .unwrap_or(PairUnknownStatePolicy::FailClosed);
        // Publish the config-file tier of the [DBUS-TRACE] gate (the
        // Resolved DBUS.TRACE) exactly once, at the manager's settings
        // Construction: the Python backend publishes the same value to
        // Its module. The env tier still wins at read time.
        if let Some(resolved) = gets("DBUS.TRACE") {
            set_trace_config(resolved);
        }
        // ENV.DBUS_TRACE_KEY: the env variable NAME the gate reads
        // (default ASHA_DBUS_TRACE; previously hardcoded).
        if let Some(name) = gets("ENV.DBUS_TRACE_KEY") {
            if !name.is_empty() {
                let _ = TRACE_ENV_KEY.set(name);
            }
        }
        Self {
            pair_unknown_state_policy: policy,
            missing_object_error_markers: get_list("DBUS.MISSING_OBJECT_ERROR_MARKERS"),
            stale_object_error_markers: get_list("DBUS.STALE_OBJECT_ERROR_MARKERS"),
            gatt_timeout_s: getf("DBUS.GATT_TIMEOUT_S")
                .unwrap_or(d.gatt_timeout_s)
                .max(0.001),
            call_timeout_s: getf("DBUS.CALL_TIMEOUT")
                .unwrap_or(d.call_timeout_s)
                .max(0.001),
            connect_timeout_s: getf("DBUS.CONNECT_TIMEOUT")
                .unwrap_or(d.connect_timeout_s)
                .max(0.001),
            pair_timeout_s: getf("DBUS.PAIR_TIMEOUT")
                .unwrap_or(d.pair_timeout_s)
                .max(0.001),
            manual_pair_wire_timeout_s: getf("DBUS.MANUAL_PAIR_WIRE_TIMEOUT")
                .unwrap_or(d.manual_pair_wire_timeout_s)
                .max(0.001),
            manual_pair_retryable_errors: get_list("DBUS.MANUAL_PAIR_RETRYABLE_ERRORS"),
            manual_pair_rejected_errors: get_list("DBUS.MANUAL_PAIR_REJECTED_ERRORS"),
            manual_pair_abort_error: gets("DBUS.MANUAL_PAIR_ABORT_ERROR")
                .unwrap_or(d.manual_pair_abort_error),
            manual_pair_abort_detail: gets("DBUS.MANUAL_PAIR_ABORT_DETAIL")
                .unwrap_or(d.manual_pair_abort_detail),
            discovery_timeout_s: getf("DBUS.DISCOVERY_TIMEOUT")
                .unwrap_or(d.discovery_timeout_s)
                .max(0.001),
            power_off_timeout_s: getf("DBUS.POWER_OFF_TIMEOUT")
                .unwrap_or(d.power_off_timeout_s)
                .max(0.001),
            agent_wire_timeout_s: getf("DBUS.AGENT_WIRE_TIMEOUT")
                .unwrap_or(d.agent_wire_timeout_s)
                .max(0.001),
            adapter_property_timeout_s: getf("DBUS.ADAPTER_PROPERTY_TIMEOUT")
                .unwrap_or(d.adapter_property_timeout_s)
                .max(0.001),
            probe_timeout_s: getf("APP.DBUS_PROBE_TIMEOUT")
                .unwrap_or(d.probe_timeout_s)
                .max(0.001),
            //.1 identities.
            service_name: gets("DBUS.SERVICE_NAME").unwrap_or(d.service_name),
            device_iface: gets("DBUS.DEVICE_IFACE").unwrap_or(d.device_iface),
            adapter_iface: gets("DBUS.ADAPTER_IFACE").unwrap_or(d.adapter_iface),
            gatt_service_iface: gets("DBUS.GATT_SERVICE_IFACE").unwrap_or(d.gatt_service_iface),
            gatt_char_iface: gets("DBUS.GATT_CHAR_IFACE").unwrap_or(d.gatt_char_iface),
            object_manager_iface: gets("DBUS.OBJECT_MANAGER_IFACE")
                .unwrap_or(d.object_manager_iface),
            properties_iface: gets("DBUS.PROPERTIES_IFACE").unwrap_or(d.properties_iface),
            agent_manager_iface: gets("DBUS.AGENT_MANAGER_IFACE").unwrap_or(d.agent_manager_iface),
            agent_iface: gets("DBUS.AGENT_IFACE").unwrap_or(d.agent_iface),
            agent_manager_path: gets("DBUS.AGENT_MANAGER_PATH").unwrap_or(d.agent_manager_path),
            agent_path: gets("DBUS.AGENT_PATH").unwrap_or(d.agent_path),
            ad_manager_iface: gets("DBUS.AD_MANAGER_IFACE").unwrap_or(d.ad_manager_iface),
            ad_iface: gets("DBUS.AD_IFACE").unwrap_or(d.ad_iface),
            ad_path_base: gets("DBUS.AD_PATH_BASE").unwrap_or(d.ad_path_base),
            default_adapter: gets("DBUS.DEFAULT_ADAPTER").unwrap_or(d.default_adapter),
            sysfs_adapter_dir: gets("DBUS.SYSFS_ADAPTER_DIR").unwrap_or(d.sysfs_adapter_dir),
            short_uuid_pattern: gets("DBUS.SHORT_UUID_PATTERN").unwrap_or(d.short_uuid_pattern),
            uuid_base_fmt: gets("DBUS.UUID_BASE_FMT").unwrap_or(d.uuid_base_fmt),
            //.1 caches and limits.
            cache_max_size: geti("DBUS.CACHE_MAX_SIZE")
                .unwrap_or(d.cache_max_size as i64)
                .max(1) as usize,
            path_miss_log_interval_s: getf("DBUS.PATH_MISS_LOG_INTERVAL")
                .unwrap_or(d.path_miss_log_interval_s)
                .max(0.0),
            connect_path_resolve_attempts: geti("DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS")
                .unwrap_or(d.connect_path_resolve_attempts as i64)
                .max(1) as u32,
            //.1 classification lists.
            connect_unknown_outcome_errors: get_list("DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS"),
            pair_timeout_error_markers: get_list("DBUS.PAIR_TIMEOUT_ERROR_MARKERS"),
            gatt_read_timeout_suffixes: get_list("DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES"),
            gatt_read_unsupported_suffixes: get_list("DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES"),
            agent_cancel_error: gets("DBUS.AGENT_CANCEL_ERROR").unwrap_or(d.agent_cancel_error),
            //.1 timeouts and margins.
            advertisement_timeout_s: getf("DBUS.ADVERTISEMENT_TIMEOUT")
                .unwrap_or(d.advertisement_timeout_s)
                .max(0.0),
            agent_proxy_timeout_s: getf("DBUS.AGENT_PROXY_TIMEOUT")
                .unwrap_or(d.agent_proxy_timeout_s)
                .max(0.0),
            connect_proxy_margin_s: getf("DBUS.CONNECT_PROXY_MARGIN")
                .unwrap_or(d.connect_proxy_margin_s)
                .max(0.0),
            startup_proxy_margin_s: getf("DBUS.STARTUP_PROXY_MARGIN")
                .unwrap_or(d.startup_proxy_margin_s)
                .max(0.0),
            pair_proxy_margin_s: getf("DBUS.PAIR_PROXY_MARGIN")
                .unwrap_or(d.pair_proxy_margin_s)
                .max(0.0),
            interface_wait_timeout_s: getf("DBUS.INTERFACE_WAIT_TIMEOUT")
                .unwrap_or(d.interface_wait_timeout_s)
                .max(0.0),
            interface_wait_poll_interval_s: getf("DBUS.INTERFACE_WAIT_POLL_INTERVAL")
                .unwrap_or(d.interface_wait_poll_interval_s)
                .max(0.001),
            worker_join_timeout_s: getf("DBUS.WORKER_JOIN_TIMEOUT")
                .unwrap_or(d.worker_join_timeout_s)
                .max(0.0),
            services_resolved_poll_interval_s: {
                // BTP family key, resolved through the same registry.
                let registered = resolver
                    .registry()
                    .default_of("BTP.SERVICES_RESOLVED_POLL_INTERVAL")
                    .cloned();
                resolver
                    .get(
                        "BTP.SERVICES_RESOLVED_POLL_INTERVAL",
                        TypeHint::Float,
                        registered,
                        None,
                        None,
                    )
                    .as_f64()
                    .unwrap_or(d.services_resolved_poll_interval_s)
                    .max(0.01)
            },
            //.1 r17: the wait bounds, each with an unbounded/0
            //.1 sentinel where the semantics allow it.
            services_resolved_timeout_s: {
                // BTP family key (registered, previously unwired).
                let registered = resolver
                    .registry()
                    .default_of("BTP.SERVICES_RESOLVED_TIMEOUT")
                    .cloned();
                // 0 = unbounded (event-only); negatives fold to it.
                resolver
                    .get(
                        "BTP.SERVICES_RESOLVED_TIMEOUT",
                        TypeHint::Float,
                        registered,
                        None,
                        None,
                    )
                    .as_f64()
                    .unwrap_or(d.services_resolved_timeout_s)
                    .max(0.0)
            },
            connect_failure_recheck_s: {
                let registered = resolver
                    .registry()
                    .default_of("BTP.CONNECT_FAILURE_RECHECK_S")
                    .cloned();
                resolver
                    .get(
                        "BTP.CONNECT_FAILURE_RECHECK_S",
                        TypeHint::Float,
                        registered,
                        None,
                        None,
                    )
                    .as_f64()
                    .unwrap_or(d.connect_failure_recheck_s)
                    .max(0.0)
            },
            connect_in_progress_recheck_s: {
                let registered = resolver
                    .registry()
                    .default_of("BTP.CONNECT_IN_PROGRESS_RECHECK_S")
                    .cloned();
                resolver
                    .get(
                        "BTP.CONNECT_IN_PROGRESS_RECHECK_S",
                        TypeHint::Float,
                        registered,
                        None,
                        None,
                    )
                    .as_f64()
                    .unwrap_or(d.connect_in_progress_recheck_s)
                    .max(0.0)
            },
            wait_safety_slice_s: getf("DBUS.WAIT_SAFETY_SLICE_S")
                .unwrap_or(d.wait_safety_slice_s)
                .max(0.0),
            //.1 toggles.
            agent_enabled: getb("DBUS.AGENT").unwrap_or(d.agent_enabled),
            agent_proceed_on_failure: getb("DBUS.AGENT_PROCEED_ON_FAILURE")
                .unwrap_or(d.agent_proceed_on_failure),
            power_control: getb("DBUS.POWER_CONTROL").unwrap_or(d.power_control),
            discovery_verify_stopped_signal: getb("DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL")
                .unwrap_or(d.discovery_verify_stopped_signal),
            trace: gets("DBUS.TRACE").unwrap_or(d.trace),
        }
    }

    /// `ENV: ASHA_DBUS_PAIR_UNKNOWN_STATE_POLICY` etc.
    pub fn from_env_with_defaults() -> Self {
        let mut s = Self::default();
        if let Ok(v) = std::env::var("ASHA_DBUS_PAIR_UNKNOWN_STATE_POLICY") {
            s.pair_unknown_state_policy = match v.as_str() {
                "fail_open" => PairUnknownStatePolicy::FailOpen,
                "fail_closed" => PairUnknownStatePolicy::FailClosed,
                _ => s.pair_unknown_state_policy,
            };
        }
        if let Ok(v) = std::env::var("ASHA_DBUS_MISSING_OBJECT_ERROR_MARKERS") {
            let list: Vec<String> = v
                .split(',')
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty())
                .collect();
            if !list.is_empty() {
                s.missing_object_error_markers = list;
            }
        }
        if let Ok(v) = std::env::var("ASHA_DBUS_GATT_TIMEOUT_S") {
            if let Ok(t) = v.parse::<f64>() {
                if t > 0.0 {
                    s.gatt_timeout_s = t;
                }
            }
        }
        for (var, field) in [
            ("ASHA_DBUS_CALL_TIMEOUT", &mut s.call_timeout_s),
            ("ASHA_DBUS_CONNECT_TIMEOUT", &mut s.connect_timeout_s),
            ("ASHA_DBUS_PAIR_TIMEOUT", &mut s.pair_timeout_s),
            ("ASHA_DBUS_DISCOVERY_TIMEOUT", &mut s.discovery_timeout_s),
            ("ASHA_DBUS_POWER_OFF_TIMEOUT", &mut s.power_off_timeout_s),
            ("ASHA_DBUS_AGENT_WIRE_TIMEOUT", &mut s.agent_wire_timeout_s),
            (
                "ASHA_DBUS_ADAPTER_PROPERTY_TIMEOUT",
                &mut s.adapter_property_timeout_s,
            ),
            ("ASHA_APP_DBUS_PROBE_TIMEOUT", &mut s.probe_timeout_s),
        ] {
            if let Ok(v) = std::env::var(var) {
                if let Ok(t) = v.parse::<f64>() {
                    if t > 0.0 {
                        *field = t;
                    }
                }
            }
        }
        s
    }

    /// True when the error name or message carries a missing/stale
    /// Object marker (`_error_is_missing_object`).
    pub fn is_missing_object(&self, error_name: &str, message: &str) -> bool {
        let hay = format!("{error_name} {message}");
        self.missing_object_error_markers
            .iter()
            .chain(self.stale_object_error_markers.iter())
            .any(|m| !m.is_empty() && hay.contains(m.as_str()))
    }
}

/// `BT.PAIR_BEFORE_CONNECT` gate snapshot.
#[derive(Debug, Clone, Default)]
pub struct PairGateSettings {
    pub enabled: bool,
}

impl PairGateSettings {
    pub fn from_env_with_defaults() -> Self {
        let mut s = Self::default();
        if let Ok(v) = std::env::var("ASHA_BT_PAIR_BEFORE_CONNECT") {
            s.enabled = matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "y");
        }
        s
    }
}

/// One operation retry policy snapshot, built from the registry
/// Defaults for RETRY.START_* / STOP_* / VOLUME_*.
#[derive(Debug, Clone)]
pub struct OperationRetrySettings {
    pub enabled: bool,
    pub max_retries: Option<u32>,
    pub unlimited: bool,
    pub delay_s: f64,
    pub on_uncertain: &'static str,
}

impl OperationRetrySettings {
    /// The registered defaults for the three policies: VOLUME has
    /// `MAX_RETRIES=0` (initial attempt only) by default; START/STOP
    /// Likewise start disabled — the registry documents each as
    /// Opt-in.
    pub const fn volume_default() -> Self {
        Self {
            enabled: false,
            max_retries: Some(0),
            unlimited: false,
            delay_s: 1.0,
            on_uncertain: "never",
        }
    }

    pub const fn start_default() -> Self {
        Self {
            enabled: false,
            max_retries: Some(0),
            unlimited: false,
            delay_s: 1.0,
            on_uncertain: "never",
        }
    }

    pub const fn stop_default() -> Self {
        Self {
            enabled: false,
            max_retries: Some(0),
            unlimited: false,
            delay_s: 1.0,
            on_uncertain: "never",
        }
    }

    /// `ENV: ASHA_RETRY_<POLICY>_<KEY>` (e.g.
    /// `ASHA_RETRY_VOLUME_MAX_RETRIES`).
    pub fn from_env_with_defaults(base: Self, policy_prefix: &str) -> Self {
        let mut s = base;
        let key = |k: &str| format!("ASHA_RETRY_{policy_prefix}_{k}");
        if let Ok(v) = std::env::var(key("ENABLED")) {
            s.enabled = matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "y");
        }
        if let Ok(v) = std::env::var(key("MAX_RETRIES")) {
            if let Ok(n) = v.parse::<u32>() {
                s.max_retries = Some(n);
            }
        }
        if let Ok(v) = std::env::var(key("UNLIMITED")) {
            s.unlimited = matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "y");
        }
        if let Ok(v) = std::env::var(key("DELAY_S")) {
            if let Ok(d) = v.parse::<f64>() {
                if d >= 0.0 {
                    s.delay_s = d;
                }
            }
        }
        if let Ok(v) = std::env::var(key("ON_UNCERTAIN")) {
            if v == "retry" {
                s.on_uncertain = "retry";
            } else if v == "never" {
                s.on_uncertain = "never";
            }
        }
        s
    }

    /// Convert to the engine's frozen policy.
    pub fn to_policy(&self) -> crate::retry::RetryPolicy {
        crate::retry::RetryPolicy {
            enabled: self.enabled && !self.unlimited,
            max_retries: if self.unlimited {
                None
            } else {
                self.max_retries
            },
            delay_s: self.delay_s,
            on_uncertain: if self.on_uncertain == "retry" {
                crate::retry::UncertainRetry::Retry
            } else {
                crate::retry::UncertainRetry::Never
            },
        }
    }
}

/// The trace gate: `ENV.DBUS_TRACE_KEY` (`ASHA_DBUS_TRACE` by default)
/// Selects the `[DBUS-TRACE]` level — `off` suppresses, `on` logs at
/// INFO, unset/anything else logs at DEBUG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceMode {
    Off,
    On,
    Default,
}

/// The resolved `ENV.DBUS_TRACE_KEY` value (the env variable
/// NAME the [DBUS-TRACE] gate reads; runtime.py:439-470). Published
/// Once at settings construction like the config tier.
static TRACE_ENV_KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The resolved `DBUS.TRACE` value (the config-file tier of the
/// [DBUS-TRACE] gate), published once at manager construction — the
/// Python backend publishes the same resolved value to its module.
/// The env tier (the variable named by `ENV.DBUS_TRACE_KEY`) still
/// Wins over it.
static TRACE_CONFIG: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Publish the resolved `DBUS.TRACE` value (called from the manager's
/// Settings construction path).
pub fn set_trace_config(resolved: String) {
    let _ = TRACE_CONFIG.set(resolved.trim().to_ascii_lowercase());
}

fn trace_config_mode() -> TraceMode {
    match TRACE_CONFIG.get().map(String::as_str) {
        Some("on") | Some("1") | Some("true") | Some("yes") => TraceMode::On,
        Some("off") | Some("0") | Some("false") | Some("no") => TraceMode::Off,
        _ => TraceMode::Default,
    }
}

pub fn trace_env_mode() -> TraceMode {
    let env_key = TRACE_ENV_KEY
        .get()
        .map(String::as_str)
        .unwrap_or("ASHA_DBUS_TRACE");
    match std::env::var(env_key)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "on" | "true" | "yes" => TraceMode::On,
        "0" | "off" | "false" | "no" => TraceMode::Off,
        // ENV unset/neutral: the config-file tier (DBUS.TRACE)
        // Decides.
        _ => trace_config_mode(),
    }
}

/// Emit a `[DBUS-TRACE]` line at the level the env gate selected.
pub fn trace(mode: TraceMode, message: &str) {
    match mode {
        TraceMode::Off => {}
        TraceMode::On => tracing::info!("[DBUS-TRACE] {message}"),
        TraceMode::Default => tracing::debug!("[DBUS-TRACE] {message}"),
    }
}
