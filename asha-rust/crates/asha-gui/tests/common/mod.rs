// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared fakes for the integration tests.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use asha_config::{ConfigLoader, ConfigResolver};
use asha_gui::{ConnectedDevice, DeviceSource, GattReadiness, GattWriter, GuiServices};
use serde_json::{json, Map, Value};

/// A resolver over the registered defaults plus `file` overrides.
pub fn resolver(file: Value) -> ConfigResolver {
    let map: Map<String, Value> = file.as_object().cloned().unwrap_or_default();
    ConfigResolver::new(
        ConfigLoader::new(
            Some(HashMap::new()),
            Some("ASHA_GUI_TEST_NO_ENV".to_owned()),
            Some(map),
            None,
        )
        .expect("loader"),
    )
}

pub fn defaults_resolver() -> ConfigResolver {
    resolver(json!({}))
}

pub fn dev(mac: &str, name: &str, dtype: &str) -> ConnectedDevice {
    ConnectedDevice {
        mac: mac.into(),
        name: name.into(),
        dtype: dtype.into(),
    }
}

/// Devices the test can change.
#[derive(Default)]
pub struct FakeDevices {
    pub list: Mutex<Vec<ConnectedDevice>>,
    pub volumes: Mutex<Vec<(String, String)>>,
}

impl DeviceSource for FakeDevices {
    fn connected(&self) -> Vec<ConnectedDevice> {
        self.list.lock().unwrap().clone()
    }
    fn set_volume(&self, mac: &str, volume: &str) {
        self.volumes
            .lock()
            .unwrap()
            .push((mac.into(), volume.into()));
    }
}

/// Called before each write with the MAC being written.
pub type WriteHook = Box<dyn Fn(&str) + Send>;

/// A scripted GATT writer.
#[derive(Default)]
pub struct FakeWriter {
    /// mac -> result for every write (default: confirmed).
    pub results: Mutex<HashMap<String, Result<bool, String>>>,
    pub writes: Mutex<Vec<(String, String, String)>>,
    /// Called before each write (disconnect a device mid-request, ...).
    pub hook: Mutex<Option<WriteHook>>,
}

impl GattWriter for FakeWriter {
    fn write_manual_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        volume: &str,
        _timeout: f64,
    ) -> Result<bool, String> {
        if let Some(hook) = &*self.hook.lock().unwrap() {
            hook(mac);
        }
        self.writes
            .lock()
            .unwrap()
            .push((mac.into(), uuid.into(), volume.into()));
        self.results
            .lock()
            .unwrap()
            .get(mac)
            .cloned()
            .unwrap_or(Ok(true))
    }
    fn backend_name(&self) -> String {
        "FakeWriter".into()
    }
}

/// GUI services over plain state.
pub struct FakeServices {
    pub devices: Arc<FakeDevices>,
    pub latencies: Mutex<(i64, i64)>,
    pub accept: AtomicBool,
    pub applied: Mutex<Vec<(i64, i64)>>,
    pub readiness: Mutex<Option<GattReadiness>>,
    pub volume: Mutex<String>,
    pub opened: Mutex<u32>,
    pub closed: Mutex<u32>,
}

impl FakeServices {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            devices: Arc::new(FakeDevices::default()),
            latencies: Mutex::new((34, 0)),
            accept: AtomicBool::new(true),
            applied: Mutex::new(vec![]),
            readiness: Mutex::new(Some(GattReadiness {
                text: "Ready: manual GATT can be triggered".into(),
                ready: true,
            })),
            volume: Mutex::new("0xe0".into()),
            opened: Mutex::new(0),
            closed: Mutex::new(0),
        })
    }
}

impl GuiServices for FakeServices {
    fn connected_devices(&self) -> Vec<ConnectedDevice> {
        self.devices.connected()
    }
    fn latencies(&self) -> (i64, i64) {
        *self.latencies.lock().unwrap()
    }
    fn apply_latency_pair(&self, a: i64, b: i64) -> bool {
        self.applied.lock().unwrap().push((a, b));
        let ok = self.accept.load(Ordering::SeqCst);
        if ok {
            *self.latencies.lock().unwrap() = (a, b);
        }
        ok
    }
    fn latency_defaults(&self) -> (i64, i64) {
        (50, 60)
    }
    fn configured_gatt_volume(&self) -> String {
        self.volume.lock().unwrap().clone()
    }
    fn gatt_readiness(&self) -> Option<GattReadiness> {
        self.readiness.lock().unwrap().clone()
    }
    fn window_opened(&self) {
        *self.opened.lock().unwrap() += 1;
    }
    fn window_closed(&self) {
        *self.closed.lock().unwrap() += 1;
    }
}
