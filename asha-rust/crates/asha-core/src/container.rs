// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Simple service locator (`core/container.py`).

use std::any::Any;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[derive(Debug, thiserror::Error)]
pub enum ContainerError {
    #[error("Service '{0}' already registered")]
    AlreadyRegistered(String),
}

/// A service that exposes a `stop`: wrap any closure when registering
/// (`Stoppable::new(|| ...)`). `shutdown` calls them in reverse
/// registration order; a failing `stop` is logged and never stops the
/// shutdown (Python: a callable `stop` attribute).
pub struct Stoppable {
    stop_fn: Box<dyn Fn() + Send + Sync>,
}

impl Stoppable {
    pub fn new<F: Fn() + Send + Sync + 'static>(stop: F) -> Box<Self> {
        Box::new(Self {
            stop_fn: Box::new(stop),
        })
    }

    fn stop(&self) {
        (self.stop_fn)();
    }
}

pub struct ServiceContainer {
    services: Vec<(&'static str, Box<dyn Any + Send + Sync>)>,
    by_name: HashMap<&'static str, usize>,
}

impl Default for ServiceContainer {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceContainer {
    pub fn new() -> Self {
        Self {
            services: Vec::new(),
            by_name: HashMap::new(),
        }
    }

    pub fn register(
        &mut self,
        name: &'static str,
        service: Box<dyn Any + Send + Sync>,
    ) -> Result<(), ContainerError> {
        if self.by_name.contains_key(name) {
            return Err(ContainerError::AlreadyRegistered(name.to_string()));
        }
        self.by_name.insert(name, self.services.len());
        self.services.push((name, service));
        Ok(())
    }

    /// The service registered under `name`, downcast to `T`.
    pub fn get<T: Any>(&self, name: &str) -> Option<&T> {
        let index = *self.by_name.get(name)?;
        self.services
            .get(index)
            .and_then(|(_, service)| service.downcast_ref::<T>())
    }

    pub fn has(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// Call `stop` on every stoppable service in reverse registration
    /// order; a failing `stop` is logged and never stops the shutdown.
    pub fn shutdown(&self) {
        for (name, service) in self.services.iter().rev() {
            if let Some(stoppable) = service.downcast_ref::<Stoppable>() {
                // Intentional localized recovery (containment::exempt_scope):
                // a panicking `stop` is logged and the shutdown continues —
                // this panic is HANDLED, so a process-wide panic-termination
                // policy (the sink's containment) must not exit for it.
                let _exempt = crate::containment::exempt_scope();
                if let Err(panic) = catch_unwind(AssertUnwindSafe(|| stoppable.stop())) {
                    tracing::error!("Failed to stop service {name}: {panic:?}");
                }
            } else {
                tracing::debug!("Service {name} has no stop; skipped");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn register_get_has() {
        let mut c = ServiceContainer::new();
        assert!(!c.has("runtime"));
        c.register("runtime", Box::new(42u32)).unwrap();
        assert!(c.has("runtime"));
        assert_eq!(c.get::<u32>("runtime"), Some(&42));
        assert_eq!(c.get::<u32>("missing"), None);
        assert!(c.get::<u64>("runtime").is_none(), "wrong type fails");
        let err = c.register("runtime", Box::new(1u32)).unwrap_err();
        assert!(err.to_string().contains("already registered"));
    }

    #[test]
    fn shutdown_runs_in_reverse_order_and_isolates_failures() {
        let mut c = ServiceContainer::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let a = {
            let order = Arc::clone(&order);
            Stoppable::new(move || order.lock().unwrap().push("a"))
        };
        let b = {
            let order = Arc::clone(&order);
            Stoppable::new(move || order.lock().unwrap().push("b"))
        };
        let exploding = Stoppable::new(|| panic!("boom"));
        c.register("a", a).unwrap();
        c.register("explode", exploding).unwrap();
        c.register("b", b).unwrap();
        c.shutdown();
        assert_eq!(
            *order.lock().unwrap(),
            vec!["b".to_string(), "a".to_string()]
        );
    }
}
