from collections.abc import Iterator


class ServiceContainer:
    """Simple service locator / container."""

    def __init__(self):
        self._services = {}

    def register(self, name: str, service):
        if name in self._services:
            raise ValueError(f"Service '{name}' already registered")
        self._services[name] = service

    def get(self, name: str):
        return self._services[name]

    def has(self, name: str) -> bool:
        return name in self._services

    def iterate_services(self) -> Iterator:
        """Public iterator over all registered services."""
        return iter(self._services.values())

    def shutdown(self, logger=None):
        for service in reversed(self._services.values()):
            stop = getattr(service, "stop", None)
            if callable(stop):
                try:
                    stop()
                except Exception:
                    if logger is not None:
                        logger.exception(
                            "Failed to stop service %s",
                            type(service).__name__,
                        )
