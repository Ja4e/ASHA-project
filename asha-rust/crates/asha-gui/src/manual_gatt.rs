// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Independent GTK GATT requests (`bluetooth/manual_gatt.py`): no
//! automatic-ASHA timing/settings reuse.
//!
//! One worker serializes writes; a newer click supersedes unsent
//! repetitions (an already submitted D-Bus write cannot be undone
//! remotely). Dual-device contract: every device is addressed by MAC
//! identity, results and errors are per device, one device's failure
//! never hides another's, a removed device is skipped instead of
//! receiving a stale write, and the aggregate is `completed` only when
//! every device's writes succeeded. Indeterminate failures are never
//! retried automatically.

use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use asha_core::events::{Event, GattOperation, RequestId};
use asha_core::poison::PoisonPolicy;
use asha_core::EventBus;

use crate::services::{ConnectedDevice, DeviceSource, GattReadiness, GattWriter};
use crate::settings::{render_template, valid_volume, ManualGattSettings, ManualGattTexts};

/// `GattOutcome`.
pub mod outcome {
    pub const NOT_ATTEMPTED: &str = "NOT_ATTEMPTED";
    pub const BACKEND_CONFIRMED: &str = "BACKEND_CONFIRMED";
    pub const UNCONFIRMED: &str = "UNCONFIRMED";
}

/// A cancellable wait (`threading.Event`).
#[derive(Default)]
struct Cancel {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl Cancel {
    fn set(&self) {
        *self.flag.lock_recover() = true;
        self.cv.notify_all();
    }
    fn is_set(&self) -> bool {
        *self.flag.lock_recover()
    }
    /// `Event.wait(timeout)`: true when set (before or during the wait).
    fn wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut flag = self.flag.lock_recover();
        while !*flag {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            flag = self
                .cv
                .wait_timeout(flag, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        true
    }
}

type Job = Box<dyn FnOnce() + Send>;

struct State {
    pending: Option<Arc<Cancel>>,
    accepting: bool,
    closed: bool,
}

pub struct ManualGattController {
    settings: ManualGattSettings,
    texts: ManualGattTexts,
    writer: Arc<dyn GattWriter>,
    devices: Arc<dyn DeviceSource>,
    events: Arc<EventBus>,
    state: Arc<Mutex<State>>,
    tx: Mutex<Option<Sender<Job>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

#[allow(clippy::too_many_arguments)]
fn publish_status(
    events: &EventBus,
    request_id: i64,
    volume: &str,
    state: &str,
    message: &str,
    outcome: &str,
    mac: &str,
    name: &str,
) {
    events.publish(&Event::ManualGattResult {
        request_id,
        volume: volume.to_owned(),
        state: state.to_owned(),
        message: message.to_owned(),
        outcome: outcome.to_owned(),
        mac: mac.to_owned(),
        device_name: name.to_owned(),
    });
}

#[allow(clippy::too_many_arguments)]
fn report(
    events: &EventBus,
    outcome: &str,
    request_id: i64,
    operation: &str,
    mac: &str,
    uuid: &str,
    backend: &str,
    elapsed: f64,
    repetition: i64,
    requested_value: &str,
    message: &str,
) {
    tracing::debug!(
        target: "gatt",
        "[GATT-OUTCOME] source=gtk-manual operation={operation} request={request_id} mac={mac} \
         uuid={uuid} backend={backend} elapsed={elapsed:.6} repetition={repetition} \
         outcome={outcome} detail={message}"
    );
    events.publish(&Event::GattOperationResult(GattOperation {
        outcome: outcome.to_owned(),
        request_id: Some(RequestId::Num(request_id)),
        source: "gtk-manual".to_owned(),
        operation: operation.to_owned(),
        mac: mac.to_owned(),
        uuid: uuid.to_owned(),
        backend: backend.to_owned(),
        elapsed,
        repetition,
        requested_value: requested_value.to_owned(),
        read_value: None,
        message: message.to_owned(),
    }));
}

impl ManualGattController {
    pub fn new(
        settings: ManualGattSettings,
        texts: ManualGattTexts,
        writer: Arc<dyn GattWriter>,
        devices: Arc<dyn DeviceSource>,
        events: Arc<EventBus>,
    ) -> Self {
        let (tx, rx) = channel::<Job>();
        let spawned = std::thread::Builder::new()
            .name("gtk-gatt".to_owned())
            .spawn(move || {
                for job in rx {
                    job();
                }
            });
        let worker = match spawned {
            Ok(worker) => Some(worker),
            Err(e) => {
                tracing::error!("[MANUAL-GATT] could not spawn worker thread: {e}");
                None
            }
        };
        let tx = if worker.is_some() { Some(tx) } else { None };
        Self {
            settings,
            texts,
            writer,
            devices,
            events,
            state: Arc::new(Mutex::new(State {
                pending: None,
                accepting: false, // open only after the Bluetooth startup barrier
                closed: false,
            })),
            tx: Mutex::new(tx),
            worker: Mutex::new(worker),
        }
    }

    pub fn valid_volume(volume: &str) -> bool {
        valid_volume(volume)
    }

    pub fn start(&self) {
        {
            let mut state = self.state.lock_recover();
            if !state.closed {
                state.accepting = true;
            }
        }
        self.publish_readiness();
    }

    /// Cancel unsent work and drain the current call before backend teardown.
    pub fn pause(&self) {
        {
            let mut state = self.state.lock_recover();
            state.accepting = false;
            if let Some(pending) = &state.pending {
                pending.set();
            }
            if state.closed {
                return;
            }
        }
        self.publish_readiness();
        self.barrier();
    }

    pub fn shutdown(&self) {
        self.pause();
        self.state.lock_recover().closed = true;
        self.tx.lock_recover().take();
        if let Some(worker) = self.worker.lock_recover().take() {
            let _ = worker.join();
        }
    }

    /// Block until every job queued before this call has finished.
    pub fn barrier(&self) {
        let (done_tx, done_rx) = channel::<()>();
        let sent = {
            let tx = self.tx.lock_recover();
            tx.as_ref()
                .map(|tx| {
                    tx.send(Box::new(move || {
                        let _ = done_tx.send(());
                    }) as Job)
                        .is_ok()
                })
                .unwrap_or(false)
        };
        if sent {
            let _ = done_rx.recv();
        }
    }

    /// Local readiness only; never probes the device or submits a write.
    pub fn readiness(&self) -> GattReadiness {
        let texts = &self.texts;
        {
            let state = self.state.lock_recover();
            if state.closed || !state.accepting {
                return GattReadiness {
                    text: texts.busy_text.clone(),
                    ready: false,
                };
            }
        }
        if !self.settings.allow {
            return GattReadiness {
                text: texts.disabled_text.clone(),
                ready: false,
            };
        }
        if self.devices.connected().is_empty() {
            return GattReadiness {
                text: texts.no_devices_text.clone(),
                ready: false,
            };
        }
        GattReadiness {
            text: texts.ready_text.clone(),
            ready: true,
        }
    }

    fn publish_readiness(&self) {
        let readiness = self.readiness();
        self.events.publish(&Event::ManualGattResult {
            request_id: 0,
            volume: String::new(),
            state: "readiness".to_owned(),
            message: readiness.text,
            outcome: String::new(),
            mac: String::new(),
            device_name: String::new(),
        });
    }

    /// Re-publish readiness (the device set changed).
    pub fn refresh_readiness(&self) {
        self.publish_readiness();
    }

    fn status(&self, request_id: i64, volume: &str, state: &str, message: &str, outcome: &str) {
        if outcome == outcome::NOT_ATTEMPTED {
            report(
                &self.events,
                outcome,
                request_id,
                "write",
                "",
                "",
                &self.writer.backend_name(),
                0.0,
                0,
                volume,
                message,
            );
        }
        publish_status(
            &self.events,
            request_id,
            volume,
            state,
            message,
            outcome,
            "",
            "",
        );
    }

    /// Queue one request across every connected device. Returns `true`
    /// when queued; every refusal is reported as a status event.
    pub fn submit(&self, volume: &str, request_id: i64) -> bool {
        let texts = &self.texts;
        let volume = {
            let v = if volume.is_empty() {
                self.settings.volume_value.as_str()
            } else {
                volume
            };
            v.trim().to_owned()
        };
        if !valid_volume(&volume) {
            self.status(
                request_id,
                &volume,
                "failed",
                &texts.invalid_volume_status,
                outcome::NOT_ATTEMPTED,
            );
            return false;
        }
        if !self.settings.allow {
            self.status(
                request_id,
                &volume,
                "disabled",
                &texts.disabled_status,
                outcome::NOT_ATTEMPTED,
            );
            return false;
        }
        let snapshot = self.devices.connected();
        if snapshot.is_empty() {
            self.status(
                request_id,
                &volume,
                "skipped",
                &texts.no_devices_status,
                outcome::NOT_ATTEMPTED,
            );
            return false;
        }
        let job = {
            let mut state = self.state.lock_recover();
            if state.closed || !state.accepting {
                None
            } else {
                if let Some(pending) = &state.pending {
                    pending.set(); // newer clicks supersede unsent repetitions
                }
                let cancel = Arc::new(Cancel::default());
                state.pending = Some(Arc::clone(&cancel));
                Some(cancel)
            }
        };
        let Some(cancel) = job else {
            self.status(
                request_id,
                &volume,
                "skipped",
                &texts.busy_status,
                outcome::NOT_ATTEMPTED,
            );
            return false;
        };
        let run = Run {
            settings: self.settings.clone(),
            texts: self.texts.clone(),
            writer: Arc::clone(&self.writer),
            devices: Arc::clone(&self.devices),
            events: Arc::clone(&self.events),
        };
        let boxed: Job = Box::new(move || run.run(snapshot, volume, request_id, &cancel));
        let sent = self
            .tx
            .lock_recover()
            .as_ref()
            .map(|tx| tx.send(boxed).is_ok())
            .unwrap_or(false);
        sent
    }
}

struct Run {
    settings: ManualGattSettings,
    texts: ManualGattTexts,
    writer: Arc<dyn GattWriter>,
    devices: Arc<dyn DeviceSource>,
    events: Arc<EventBus>,
}

struct DeviceResult {
    ok: bool,
    name: String,
    detail: String,
}

impl Run {
    fn status(&self, request_id: i64, volume: &str, state: &str, message: &str, outcome: &str) {
        if outcome == outcome::NOT_ATTEMPTED {
            report(
                &self.events,
                outcome,
                request_id,
                "write",
                "",
                "",
                &self.writer.backend_name(),
                0.0,
                0,
                volume,
                message,
            );
        }
        publish_status(
            &self.events,
            request_id,
            volume,
            state,
            message,
            outcome,
            "",
            "",
        );
    }

    /// One device's per-device result row; never replaces the aggregate.
    #[allow(clippy::too_many_arguments)]
    fn device_status(
        &self,
        request_id: i64,
        volume: &str,
        mac: &str,
        name: &str,
        state: &str,
        message: &str,
        outcome: &str,
    ) {
        publish_status(
            &self.events,
            request_id,
            volume,
            state,
            message,
            outcome,
            mac,
            name,
        );
    }

    fn run(&self, devices: Vec<ConnectedDevice>, volume: String, request_id: i64, cancel: &Cancel) {
        let texts = &self.texts;
        let settings = &self.settings;
        let backend = self.writer.backend_name();
        let mut written = 0i64;
        let mut outcome_now = outcome::NOT_ATTEMPTED;
        let mut results: Vec<(String, DeviceResult)> = devices
            .iter()
            .map(|d| {
                (
                    d.mac.clone(),
                    DeviceResult {
                        ok: true,
                        name: d.name.clone(),
                        detail: String::new(),
                    },
                )
            })
            .collect();
        for repeat in 1..=settings.frequency_int {
            let mut delay = settings.trigger_duration;
            if settings.trigger_mode == "increment" {
                delay *= repeat as f64;
            }
            if cancel.is_set() || (delay > 0.0 && cancel.wait(Duration::from_secs_f64(delay))) {
                self.status(
                    request_id,
                    &volume,
                    "superseded",
                    &texts.superseded_status,
                    outcome::NOT_ATTEMPTED,
                );
                return;
            }
            let pending: Vec<&ConnectedDevice> = devices
                .iter()
                .filter(|d| {
                    results
                        .iter()
                        .find(|(m, _)| *m == d.mac)
                        .is_some_and(|(_, r)| r.ok)
                })
                .collect();
            if pending.is_empty() {
                break; // every device already failed and was reported
            }
            for device in pending {
                outcome_now = outcome::NOT_ATTEMPTED;
                if cancel.is_set() {
                    self.status(
                        request_id,
                        &volume,
                        "superseded",
                        &texts.superseded_status,
                        outcome::NOT_ATTEMPTED,
                    );
                    return;
                }
                let Some(idx) = results.iter().position(|(m, _)| *m == device.mac) else {
                    continue;
                };
                if !self.devices.connected().iter().any(|d| d.mac == device.mac) {
                    let detail = format!("{}: {}", texts.disconnected_status, device.mac);
                    results[idx].1.ok = false;
                    results[idx].1.detail = detail.clone();
                    tracing::warn!("[MANUAL-GATT] {}: {detail}", device.name);
                    self.device_status(
                        request_id,
                        &volume,
                        &device.mac,
                        &device.name,
                        "failed",
                        &detail,
                        outcome::NOT_ATTEMPTED,
                    );
                    continue;
                }
                let uuid = if device.dtype == "secondary" {
                    &settings.volume_sec_id
                } else {
                    &settings.volume_id
                };
                tracing::debug!(
                    target: "gatt",
                    "[MANUAL-GATT] writing {volume} to {} repeat={repeat}/{}",
                    device.mac,
                    settings.frequency_int
                );
                let started = Instant::now();
                outcome_now = outcome::UNCONFIRMED;
                let result = self.writer.write_manual_characteristic(
                    &device.mac,
                    uuid,
                    &volume,
                    settings.write_timeout,
                );
                let elapsed = started.elapsed().as_secs_f64();
                let ok = match result {
                    Err(exc) => {
                        report(
                            &self.events,
                            outcome_now,
                            request_id,
                            "write",
                            &device.mac,
                            uuid,
                            &backend,
                            elapsed,
                            repeat,
                            &volume,
                            &exc,
                        );
                        results[idx].1.ok = false;
                        results[idx].1.detail = exc.clone();
                        self.device_status(
                            request_id,
                            &volume,
                            &device.mac,
                            &device.name,
                            "failed",
                            &format!("{}: {exc}", texts.unconfirmed_prefix),
                            outcome_now,
                        );
                        continue;
                    }
                    Ok(ok) => ok,
                };
                outcome_now = if ok {
                    outcome::BACKEND_CONFIRMED
                } else {
                    outcome::UNCONFIRMED
                };
                report(
                    &self.events,
                    outcome_now,
                    request_id,
                    "write",
                    &device.mac,
                    uuid,
                    &backend,
                    elapsed,
                    repeat,
                    &volume,
                    "",
                );
                if !ok {
                    // Includes indeterminate failures: never add an automatic retry.
                    results[idx].1.ok = false;
                    results[idx].1.detail = texts.unconfirmed_stop_status.clone();
                    self.device_status(
                        request_id,
                        &volume,
                        &device.mac,
                        &device.name,
                        "failed",
                        &format!(
                            "{}: {}",
                            texts.unconfirmed_prefix, texts.unconfirmed_stop_status
                        ),
                        outcome_now,
                    );
                    continue;
                }
                written += 1;
                self.devices.set_volume(&device.mac, &volume);
                tracing::debug!(
                    target: "gatt",
                    "[MANUAL-GATT] write completed for {} ({}): {volume}",
                    device.name,
                    device.dtype
                );
            }
        }
        let failed = results.iter().any(|(_, r)| !r.ok);
        if failed {
            let summary = results
                .iter()
                .map(|(mac, row)| {
                    let label = if row.name.is_empty() { mac } else { &row.name };
                    format!("{label}: {}", row.detail)
                })
                .collect::<Vec<_>>()
                .join("; ");
            let aggregate = if written > 0 {
                outcome::BACKEND_CONFIRMED
            } else {
                outcome_now
            };
            tracing::warn!(
                "[MANUAL-GATT] request did not complete for every device; no automatic retry: {summary}"
            );
            // The prefix stays outcome-honest: NOTHING was ever attempted
            // -> not-attempted; something completed -> bookkeeping;
            // otherwise unconfirmed.
            let prefix = if written > 0 {
                &texts.bookkeeping_error_prefix
            } else if outcome_now == outcome::NOT_ATTEMPTED {
                &texts.not_attempted_prefix
            } else {
                &texts.unconfirmed_prefix
            };
            self.status(
                request_id,
                &volume,
                "failed",
                &format!("{prefix}: {written} write(s) completed; {summary}"),
                aggregate,
            );
        } else {
            let message = render_template(
                &texts.completed_template,
                &[("volume", volume.clone()), ("written", written.to_string())],
            )
            .unwrap_or_else(|e| e);
            self.status(
                request_id,
                &volume,
                "completed",
                &message,
                outcome::BACKEND_CONFIRMED,
            );
        }
    }
}
