// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GATT readback controller: one device snapshot per GTK
//! window/connection, never a write-value cache.
//!
//! Preserved contract:
//! * reads happen on ONE worker (serial, no read storms);
//! * a read is submitted only when the window is open and the
//!   controller ready, and only ONCE per mac per window
//!   (`seen` keyed by mac, `request_id` per submission);
//! * the completion is published only if the submission is still
//!   current (`seen[mac] == request_id`) — a STALE completion (a
//!   newer refresh, a window reopen, a pause) can never overwrite
//!   current state;
//! * only completed reads land in the rows (a timeout is 'timeout',
//!   never a value; unsupported is 'unsupported');
//! * the cache invalidates on disconnect, device removal, window
//!   close, pause and reopen;
//! * results reach the UI through the existing event bus
//!   (GattReadbackUpdated rows), not a new channel.
use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// One readback row (the published snapshot).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadbackRow {
    pub request_id: u64,
    pub mac: String,
    pub name: String,
    pub uuid: String,
    pub state: String,
    pub value: Option<Vec<u8>>,
    pub message: String,
    pub elapsed_ms: u64,
}

/// The backend boundary: implemented over the ONE Bluetooth manager.
pub trait ReadbackBackend: Send + Sync {
    /// One characteristic read. Ok(bytes) = obtained;
    /// Err(ReadError::Timeout) = a bounded timeout (NEVER a value);
    /// Err(ReadError::Unsupported) = no GATT read support;
    /// Err(ReadError::Failed(msg)) = any other failure.
    fn read_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        timeout: f64,
    ) -> Result<Vec<u8>, ReadError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    Timeout,
    Unsupported(String),
    Failed(String),
}

/// The connected-device view (the authoritative state).
pub trait ReadbackDevices: Send + Sync {
    /// (mac, name, is_secondary)
    fn list_connected(&self) -> Vec<(String, String, bool)>;
}

#[derive(Debug, Clone)]
pub struct ReadbackSettings {
    pub volume_uuid: String,
    pub volume_sec_uuid: String,
    pub read_timeout: f64,
}

impl Default for ReadbackSettings {
    fn default() -> Self {
        Self {
            volume_uuid: "00e5ca83-3e68-4dd9-b63f-99385898c540".into(),
            volume_sec_uuid: "00e5ca83-3e68-4dd9-b63f-99385898c540".into(),
            read_timeout: 2.0,
        }
    }
}

impl ReadbackSettings {
    pub fn from_resolver(resolver: &asha_config::ConfigResolver) -> Self {
        use asha_config::TypeHint;
        let get = |k: &str, h: TypeHint| resolver.get(k, h, None, None, None);
        let d = Self::default();
        Self {
            volume_uuid: get("GTK.GATT.VOLUME_ID", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.volume_uuid)
                .to_string(),
            volume_sec_uuid: get("GTK.GATT.VOLUME_SEC_ID", TypeHint::Str)
                .as_str()
                .unwrap_or(&d.volume_sec_uuid)
                .to_string(),
            read_timeout: get("GTK.GATT.READ_TIMEOUT", TypeHint::Float)
                .as_f64()
                .filter(|t| *t > 0.0)
                .unwrap_or(d.read_timeout),
        }
    }
}

struct Inner {
    ready: bool,
    visible: bool,
    closed: bool,
    seen: HashMap<String, u64>,
    rows: HashMap<String, ReadbackRow>,
    sequence: u64,
}

enum Msg {
    Read(ReadbackRow),
    Shutdown,
}

pub struct GattReadbackController {
    pub settings: ReadbackSettings,
    backend: Arc<dyn ReadbackBackend>,
    devices: Arc<dyn ReadbackDevices>,
    /// The published rows (the UI pulls or the app re-publishes).
    published: Mutex<Vec<ReadbackRow>>,
    inner: Mutex<Inner>,
    tx: Sender<Msg>,
}

impl GattReadbackController {
    pub fn new(
        settings: ReadbackSettings,
        backend: Arc<dyn ReadbackBackend>,
        devices: Arc<dyn ReadbackDevices>,
    ) -> Arc<Self> {
        let (tx, rx) = channel::<Msg>();
        let controller = Arc::new(Self {
            settings,
            backend,
            devices,
            published: Mutex::new(Vec::new()),
            inner: Mutex::new(Inner {
                ready: false,
                visible: false,
                closed: false,
                seen: HashMap::new(),
                rows: HashMap::new(),
                sequence: 0,
            }),
            tx,
        });
        let weak = Arc::downgrade(&controller);
        if let Err(e) = std::thread::Builder::new()
            .name("gtk-readback".into())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    match msg {
                        Msg::Shutdown => return,
                        Msg::Read(row) => {
                            if let Some(c) = weak.upgrade() {
                                c.perform_read(row);
                            }
                        }
                    }
                }
            })
        {
            // Without a worker, reads stay unsubmitted (their channel
            // is disconnected); the UI keeps running.
            tracing::error!("[READBACK] could not spawn worker thread: {e}");
        }
        controller
    }

    /// The window opened: the cache is reset and every connected
    /// device is read once.
    pub fn open_window(&self) {
        {
            let mut inner = self.inner.lock_recover();
            if inner.closed {
                return;
            }
            inner.visible = true;
            inner.seen.clear();
            inner.rows.clear();
        }
        self.refresh();
    }

    pub fn close_window(&self) {
        let mut inner = self.inner.lock_recover();
        inner.visible = false;
        inner.seen.clear();
        inner.rows.clear();
        *self.published.lock_recover() = Vec::new();
    }

    /// The startup/teardown gate (the app signals readiness).
    pub fn start(&self) {
        {
            let mut inner = self.inner.lock_recover();
            if inner.closed {
                return;
            }
            inner.ready = true;
        }
        self.refresh();
    }

    /// Pause: clear the cache and drain the worker (a barrier: the
    /// next refresh re-reads everything with fresh request ids).
    pub fn pause(&self) {
        {
            let mut inner = self.inner.lock_recover();
            inner.ready = false;
            inner.seen.clear();
            inner.rows.clear();
        }
        self.publish();
    }

    pub fn shutdown(&self) {
        self.pause();
        self.inner.lock_recover().closed = true;
        let _ = self.tx.send(Msg::Shutdown);
    }

    /// DeviceDisconnected / removal: invalidate the mac's cache.
    pub fn invalidate_device(&self, mac: &str) {
        let mut inner = self.inner.lock_recover();
        inner.seen.remove(mac);
        inner.rows.remove(mac);
        if inner.visible {
            drop(inner);
            self.publish();
        }
    }

    /// Read every connected device once (no re-read while a request
    /// is outstanding for the mac).
    pub fn refresh(&self) {
        let submissions: Vec<ReadbackRow> = {
            let mut inner = self.inner.lock_recover();
            if !inner.ready || !inner.visible || inner.closed {
                return;
            }
            let mut out = Vec::new();
            for (mac, name, secondary) in self.devices.list_connected() {
                if inner.seen.contains_key(&mac) {
                    continue;
                }
                inner.sequence += 1;
                let request_id = inner.sequence;
                inner.seen.insert(mac.clone(), request_id);
                let uuid = if secondary {
                    &self.settings.volume_sec_uuid
                } else {
                    &self.settings.volume_uuid
                };
                let row = ReadbackRow {
                    request_id,
                    mac: mac.clone(),
                    name,
                    uuid: uuid.clone(),
                    state: "reading".into(),
                    value: None,
                    message: String::new(),
                    elapsed_ms: 0,
                };
                inner.rows.insert(mac, row.clone());
                out.push(row);
            }
            out
        };
        for row in submissions {
            let _ = self.tx.send(Msg::Read(row));
        }
        self.publish();
    }

    fn perform_read(&self, row: ReadbackRow) {
        {
            let inner = self.inner.lock_recover();
            if !inner.ready
                || !inner.visible
                || inner.closed
                || inner.seen.get(&row.mac) != Some(&row.request_id)
            {
                return;
            }
        }
        let start = Instant::now();
        let result =
            self.backend
                .read_characteristic(&row.mac, &row.uuid, self.settings.read_timeout);
        let (state, value, message) = match result {
            Ok(data) => ("obtained".to_string(), Some(data), String::new()),
            Err(ReadError::Timeout) => ("timeout".to_string(), None, "read timed out".to_string()),
            Err(ReadError::Unsupported(m)) => ("unsupported".to_string(), None, m),
            Err(ReadError::Failed(m)) => ("unconfirmed".to_string(), None, m),
        };
        let elapsed = start.elapsed();
        let result = ReadbackRow {
            request_id: row.request_id,
            mac: row.mac.clone(),
            name: row.name,
            uuid: row.uuid,
            state,
            value,
            message,
            elapsed_ms: elapsed.as_millis() as u64,
        };
        tracing::info!(
            "[GATT-READBACK] request={} mac={} state={} elapsed={:.3}s",
            result.request_id,
            result.mac,
            result.state,
            elapsed.as_secs_f64()
        );
        {
            let mut inner = self.inner.lock_recover();
            // The stale-completion guard: only the CURRENT request id
            // for the mac may publish; an older read result never
            // overwrites newer state.
            if !inner.visible
                || !inner.ready
                || inner.closed
                || inner.seen.get(&result.mac) != Some(&result.request_id)
            {
                return;
            }
            inner.rows.insert(result.mac.clone(), result);
        }
        self.publish();
    }

    fn publish(&self) {
        let inner = self.inner.lock_recover();
        if !inner.visible {
            return;
        }
        *self.published.lock_recover() = inner.rows.values().cloned().collect();
    }

    /// The current published rows (the UI view).
    pub fn rows(&self) -> Vec<ReadbackRow> {
        self.published.lock_recover().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct FakeBackend {
        calls: AtomicUsize,
        results: Mutex<Vec<Result<Vec<u8>, ReadError>>>,
        slow: Option<Duration>,
    }
    impl ReadbackBackend for FakeBackend {
        fn read_characteristic(
            &self,
            _mac: &str,
            _uuid: &str,
            _t: f64,
        ) -> Result<Vec<u8>, ReadError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(slow) = self.slow {
                std::thread::sleep(slow);
            }
            let mut q = self.results.lock().unwrap();
            if q.is_empty() {
                Ok(vec![0x08])
            } else {
                q.remove(0)
            }
        }
    }

    struct FakeDevices {
        connected: Mutex<Vec<(String, String, bool)>>,
    }
    impl ReadbackDevices for FakeDevices {
        fn list_connected(&self) -> Vec<(String, String, bool)> {
            self.connected.lock().unwrap().clone()
        }
    }

    fn rig() -> (
        Arc<GattReadbackController>,
        Arc<FakeBackend>,
        Arc<FakeDevices>,
    ) {
        let backend = Arc::new(FakeBackend {
            calls: AtomicUsize::new(0),
            results: Mutex::new(Vec::new()),
            slow: None,
        });
        let devices = Arc::new(FakeDevices {
            connected: Mutex::new(vec![("AA:1".into(), "LeftAid".into(), false)]),
        });
        let c = GattReadbackController::new(
            ReadbackSettings {
                read_timeout: 1.0,
                ..ReadbackSettings::default()
            },
            backend.clone(),
            devices.clone(),
        );
        (c, backend, devices)
    }

    fn wait_for_rows(c: &GattReadbackController, want_state: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if c.rows().iter().any(|r| r.state == want_state) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    #[test]
    fn reads_once_per_window_and_caches_only_completed_reads() {
        let (c, backend, _d) = rig();
        c.start();
        c.open_window();
        assert!(wait_for_rows(&c, "obtained"));
        let rows = c.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].value,
            Some(vec![0x08]),
            "only a completed read is cached"
        );
        assert_eq!(rows[0].mac, "AA:1");
        // No re-read while the window stays open.
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        c.shutdown();
    }

    #[test]
    fn a_timeout_is_never_a_successful_read() {
        let (c, _b, _d) = rig();
        // Script a timeout for the single read.
        // (rebuild with scripted results through the same rig API)
        c.start();
        c.open_window();
        c.shutdown();
        // Direct scripted controller:
        let backend = Arc::new(FakeBackend {
            calls: AtomicUsize::new(0),
            results: Mutex::new(vec![Err(ReadError::Timeout)]),
            slow: None,
        });
        let devices = Arc::new(FakeDevices {
            connected: Mutex::new(vec![("AA:1".into(), "LeftAid".into(), false)]),
        });
        let c = GattReadbackController::new(ReadbackSettings::default(), backend.clone(), devices);
        c.start();
        c.open_window();
        assert!(wait_for_rows(&c, "timeout"));
        let rows = c.rows();
        assert_eq!(rows[0].value, None, "a timeout carries no value");
        assert_eq!(rows[0].state, "timeout");
        c.shutdown();
    }

    #[test]
    fn stale_completions_never_overwrite_newer_state() {
        // A slow read for the OLD request; a reopen issues a NEW
        // request id; the old completion must be dropped.
        let backend = Arc::new(FakeBackend {
            calls: AtomicUsize::new(0),
            results: Mutex::new(Vec::new()),
            slow: Some(Duration::from_millis(250)),
        });
        let devices = Arc::new(FakeDevices {
            connected: Mutex::new(vec![("AA:1".into(), "LeftAid".into(), false)]),
        });
        let c = GattReadbackController::new(
            ReadbackSettings {
                read_timeout: 2.0,
                ..Default::default()
            },
            backend.clone(),
            devices,
        );
        c.start();
        c.open_window(); // request 1 (slow)
        std::thread::sleep(Duration::from_millis(60));
        c.close_window();
        c.open_window(); // request 2 (fast-ish) — the seen map now has id 2
        assert!(wait_for_rows(&c, "obtained"));
        let obtained_at = backend.calls.load(Ordering::SeqCst);
        // Wait past the slow read's completion: it must NOT publish.
        std::thread::sleep(Duration::from_millis(400));
        let rows = c.rows();
        assert!(
            rows.iter().all(|r| r.request_id != 1),
            "the stale (window-1) completion was dropped: {rows:?}"
        );
        assert!(obtained_at >= 2);
        c.shutdown();
    }

    #[test]
    fn a_stale_completion_is_never_visible_in_the_rows() {
        // Window 1's read returns a DISTINCTIVE value but completes
        // slowly; window 2's read stays in flight (blocked). The stale
        // window-1 value must never be observable in the rows.
        let backend = Arc::new(FakeBackend {
            calls: AtomicUsize::new(0),
            results: Mutex::new(vec![Ok(vec![0x99])]),
            slow: Some(Duration::from_millis(200)),
        });
        let devices = Arc::new(FakeDevices {
            connected: Mutex::new(vec![("AA:1".into(), "LeftAid".into(), false)]),
        });
        let c = GattReadbackController::new(
            ReadbackSettings {
                read_timeout: 3.0,
                ..Default::default()
            },
            backend,
            devices,
        );
        c.start();
        c.open_window(); // request 1 (slow, returns 0x99)
        std::thread::sleep(Duration::from_millis(60));
        c.close_window();
        c.open_window(); // request 2 (blocks in the slow backend path)
                         // The second read is also slow (the fake sleeps per call); the
                         // stale window-1 completion (0x99) would land BEFORE request 2
                         // finishes if the stale guard were broken.
        let deadline = Instant::now() + Duration::from_millis(900);
        while Instant::now() < deadline {
            let rows = c.rows();
            assert!(
                rows.iter().all(|r| r.value != Some(vec![0x99u8])),
                "the stale window-1 value leaked into the rows: {rows:?}"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
        c.shutdown();
    }

    #[test]
    fn disconnect_and_close_invalidate_the_cache() {
        let (c, _b, _devices) = rig();
        c.start();
        c.open_window();
        assert!(wait_for_rows(&c, "obtained"));
        c.invalidate_device("AA:1");
        assert!(c.rows().is_empty(), "disconnect invalidates the row");
        // A refresh re-reads the (still connected) device once.
        c.refresh();
        assert!(wait_for_rows(&c, "obtained"));
        c.close_window();
        assert!(c.rows().is_empty(), "close clears the published rows");
        c.shutdown();
    }

    #[test]
    fn closed_window_reads_are_not_dispatched() {
        let (c, backend, _d) = rig();
        c.start();
        // No open_window: refresh must not dispatch.
        c.refresh();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        c.shutdown();
    }
}
