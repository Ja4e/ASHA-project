// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The one volume choke point .
//!
//! The field report: the GUI's volume choice never survived — every
//! Restart re-applied `ASHA.SINK_VOLUME` (the registry default -64)
//! And the static `GATT.VOLUME_VALUE`, because
//! * the GUI's manual GATT write bypassed the coordinator deps, so
//!   the running sink never heard the `VOLUME` sync,
//! * a sink SPAWN always used the configured startup value (the
//!   python original's `requested_volume` holder — the runtime
//!   "last GUI volume" that feeds the launch profile — was ported
//!   as `asha-core`'s `requested_volume` module but never wired),
//! * nothing persisted the value (the lock state file's volumes map
//!   only fed the GUI display cache; `PERSIST.VOLUMES_ENABLED` had
//!   no restore side).
//!
//! [`VolumeSync::applied`] is the single entry every confirmed
//! Volume write flows through (the coordinator's post-connect write
//! And the GUI's manual write): it syncs the running sink, arms the
//! Next spawn's `--volume`, primes the coordinator's post-connect
//! Re-assert, and persists the value as `ASHA.SINK_VOLUME` (the
//! Canonical `ASHA.VOLUME.SINK.SINK_VOLUME` path, the latency save's
//! Atomic machinery) so the NEXT manager start seeds from it.

use asha_core::poison::PoisonPolicy;
use std::sync::{Arc, Mutex};

use crate::coordinator::Coordinator;
use crate::logging::Logger;
use crate::persistence::{save_volume_to_config, VolumePersistenceSettings};
use crate::sink::AshaProcessManager;

pub struct VolumeSync {
    sink: Arc<AshaProcessManager>,
    /// Set once after the coordinator exists (the coordinator's own
    /// Deps hold this sync: the construction order is
    /// Sink -> VolumeSync -> coordinator -> attach).
    coordinator: std::sync::OnceLock<Arc<Coordinator>>,
    persist: VolumePersistenceSettings,
    /// The value the config file currently holds (dedup: an applied
    /// Volume equal to it skips the write).
    persisted: Mutex<Option<i64>>,
    logger: Logger,
}

impl VolumeSync {
    /// Build the session's volume state: the sink spawn override, the
    /// Coordinator's post-connect re-assert and the persistence
    /// Baseline all start from the configured startup volume
    /// (`ASHA.SINK_VOLUME` under `ASHA.STARTUP_VOLUME_ENABLED`; None
    /// When the startup volume is disabled — no volume is forced on a
    /// Fresh session).
    pub fn new(
        sink: Arc<AshaProcessManager>,
        persist: VolumePersistenceSettings,
        logger: Logger,
    ) -> Arc<Self> {
        let startup = sink.startup_volume();
        let configured = sink.launch.sink_volume;
        sink.set_volume_override(startup);
        Arc::new(Self {
            sink,
            coordinator: std::sync::OnceLock::new(),
            persisted: Mutex::new(Some(configured)),
            persist,
            logger,
        })
    }

    /// Attach the coordinator (once, after it is constructed): its
    /// Post-connect re-assert is seeded with the configured startup
    /// Volume from here.
    pub fn attach(&self, coordinator: Arc<Coordinator>) {
        if let Some(startup) = self.sink.startup_volume() {
            coordinator.seed_volume(Some(startup));
        } else {
            coordinator.seed_volume(None);
        }
        let _ = self.coordinator.set(coordinator);
    }

    /// A volume byte was just APPLIED to an aid (confirmed GATT
    /// Write). Four consumers, one value:
    /// * the running sink hears `VOLUME <i8>` — its ACP-Start byte
    ///   and post-Start re-assert carry this value on every later
    ///   stream (re)start (the stdin sync);
    /// * the next sink SPAWN carries it as `--volume` — a respawn
    ///   mid-session never falls back to the stale startup value
    ///   (the launch-side twin of the stdin sync);
    /// * the coordinator's next post-connect write re-asserts it
    ///   instead of the static `GATT.VOLUME_*` — a reconnect never
    ///   undoes the user's last choice;
    /// * the value is persisted as `ASHA.SINK_VOLUME`
    ///   (`PERSIST.VOLUMES_ENABLED`) so the next manager start seeds
    ///   everything above from it.
    pub fn applied(&self, byte: u8) {
        let v = i64::from(byte as i8);
        self.logger.info(&format!(
            "Volume applied: {} (persist enabled: {})",
            byte as i8, self.persist.enabled
        ));
        self.sink.send_command(&format!("VOLUME {}", byte as i8));
        self.sink.set_volume_override(Some(v));
        if let Some(coordinator) = self.coordinator.get() {
            coordinator.note_applied_volume(byte);
        }
        if self.persist.enabled && *self.persisted.lock_recover() != Some(v) {
            match save_volume_to_config(&self.persist, &self.logger, v) {
                Ok(true) => *self.persisted.lock_recover() = Some(v),
                Ok(false) => {}
                Err(e) => self
                    .logger
                    .warn(&format!("[VOLUME] not persisted to config: {e}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::{Coordinator, CoordinatorDeps, Policy};

    /// A coordinator with inert deps: the volume paths under test
    /// (seed/note/post-connect value) never touch them.
    struct NoDeps;

    impl CoordinatorDeps for NoDeps {
        fn connect(&self, _mac: &str) -> bool {
            false
        }
        fn set_trusted(&self, _mac: &str) -> bool {
            false
        }
        fn write_volume(&self, _mac: &str, _uuid: &str, _byte: u8) -> bool {
            false
        }
        fn start_sink(&self, _mac: &str) -> bool {
            false
        }
        fn stop_sink(&self) -> bool {
            false
        }
        fn combiner_running(&self) -> bool {
            false
        }
        fn combiner_start(&self) -> bool {
            false
        }
        fn combiner_stop(&self) -> bool {
            false
        }
        fn start_secondary_reconnect(&self, _mac: &str, _name: &str) -> bool {
            false
        }
        fn request_restart(&self, _reason: &str) {}
        fn request_shutdown(&self, _reason: &str) {}
        fn log(&self, _level: u8, _message: &str) {}
    }

    fn empty_resolver() -> asha_config::resolver::ConfigResolver {
        asha_config::resolver::ConfigResolver::new(
            asha_config::loader::ConfigLoader::new(
                Some(std::collections::HashMap::new()),
                None,
                None,
                None,
            )
            .unwrap(),
        )
    }

    #[test]
    fn seed_arms_the_spawn_override_with_the_configured_startup_volume() {
        let sink = Arc::new(AshaProcessManager::new(
            &empty_resolver(),
            Logger::new("TEST"),
        ));
        let coordinator = Arc::new(Coordinator::new(
            Policy::from_resolver(&empty_resolver()),
            Arc::new(NoDeps),
            Logger::new("TEST"),
        ));
        let sync = VolumeSync::new(
            Arc::clone(&sink),
            VolumePersistenceSettings {
                enabled: false,
                config_path: "/nonexistent/volume-sync/config.json".into(),
                config_lock: false,
            },
            Logger::new("TEST"),
        );
        sync.attach(Arc::clone(&coordinator));

        // The registry default seeds everything: the next spawn's
        // Argv carries --volume -64 (both ears in the sink).
        assert_eq!(sink.startup_volume(), Some(-64));
        // (the registry default wrapper `stdbuf -oL` prefixes the
        // Argv; locate --volume positionally)
        let argv = sink.launch.command("/x", sink.volume_override());
        let vol = argv
            .iter()
            .position(|a| a == "--volume")
            .and_then(|i| argv.get(i + 1));
        assert_eq!(vol, Some(&"-64".to_string()));
        assert_eq!(coordinator.last_volume(), Some(0xC0), "-64 as a byte");
    }

    #[test]
    fn applied_volume_persists_to_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        // A file with the LEGACY flat spelling: the save migrates it
        // To the canonical cell and removes the flat key.
        std::fs::write(
            &path,
            serde_json::json!({"ASHA": {"SINK_VOLUME": -64}}).to_string(),
        )
        .unwrap();
        let sink = Arc::new(AshaProcessManager::new(
            &empty_resolver(),
            Logger::new("TEST"),
        ));
        let coordinator = Arc::new(Coordinator::new(
            Policy::from_resolver(&empty_resolver()),
            Arc::new(NoDeps),
            Logger::new("TEST"),
        ));
        let sync = VolumeSync::new(
            Arc::clone(&sink),
            VolumePersistenceSettings {
                enabled: true,
                config_path: path.to_str().unwrap().into(),
                config_lock: false,
            },
            Logger::new("TEST"),
        );
        sync.attach(Arc::clone(&coordinator));

        // The user picks -24 (0xE8): persisted, and the coordinator +
        // The next spawn carry it.
        sync.applied(0xE8);
        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["ASHA"]["VOLUME"]["SINK"]["SINK_VOLUME"], -24);
        assert!(body["ASHA"].get("SINK_VOLUME").is_none());
        let argv = sink.launch.command("/x", sink.volume_override());
        let vol = argv
            .iter()
            .position(|a| a == "--volume")
            .and_then(|i| argv.get(i + 1));
        assert_eq!(vol, Some(&"-24".to_string()));
        assert_eq!(coordinator.last_volume(), Some(0xE8));

        // Re-applying the SAME byte is a no-op on the file (the
        // Mtime-dedup contract: no churn).
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        sync.applied(0xE8);
        let after = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(
            before, after,
            "an unchanged volume must not rewrite the file"
        );
    }

    #[test]
    fn applied_syncs_override_and_coordinator_without_persisting() {
        let sink = Arc::new(AshaProcessManager::new(
            &empty_resolver(),
            Logger::new("TEST"),
        ));
        let coordinator = Arc::new(Coordinator::new(
            Policy::from_resolver(&empty_resolver()),
            Arc::new(NoDeps),
            Logger::new("TEST"),
        ));
        // Persistence disabled AND the path nonexistent: applied
        // Must not touch the filesystem.
        let sync = VolumeSync::new(
            Arc::clone(&sink),
            VolumePersistenceSettings {
                enabled: false,
                config_path: "/nonexistent/volume-sync/config.json".into(),
                config_lock: false,
            },
            Logger::new("TEST"),
        );
        sync.attach(Arc::clone(&coordinator));

        // 0xE8 = -24: the next spawn, the coordinator's re-assert and
        // The (disabled) persistence baseline all carry it.
        sync.applied(0xE8);
        let argv = sink.launch.command("/x", sink.volume_override());
        let vol = argv
            .iter()
            .position(|a| a == "--volume")
            .and_then(|i| argv.get(i + 1));
        assert_eq!(vol, Some(&"-24".to_string()));
        assert_eq!(coordinator.last_volume(), Some(0xE8));
    }
}
