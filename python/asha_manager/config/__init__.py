"""Lazy package surface.

Every name below stays importable exactly as before (``from .config import
ConfigLoader`` still works), but the underlying submodule is only imported on
first attribute access. Previously importing any submodule of this package
executed every eager re-export here, which pulled the whole settings catalog
(and its dataclass decorations) into a process that only wanted
``defaults``. That cost ~0.55s of the startup path.
"""

import importlib

__all__ = [
    "CONFIG_SCHEMA",
    "DEFAULTS",
    "ConfigChangeHandler",
    "ConfigLoader",
    "ConfigMigration",
    "ConfigResolver",
    "ConfigValidator",
    "ConfigValue",
    "SessionConfig",
    "load_latencies_from_config",
    "save_latencies_to_config",
]

# Attribute name -> submodule that defines it.
_SUBMODULES = {
    "CONFIG_SCHEMA": ".schema",
    "ConfigChangeHandler": ".change_handler",
    "config_save": ".config_save",
    "load_latencies_from_config": ".config_save",
    "save_latencies_to_config": ".config_save",
    "DEFAULTS": ".defaults",
    "ConfigLoader": ".loader",
    "ConfigResolver": ".loader",
    "ConfigValidator": ".loader",
    "ConfigValue": ".loader",
    "ConfigMigration": ".migration",
    "SessionConfig": ".session_config",
}


def __getattr__(name):
    """PEP 562: resolve a re-exported name or a submodule on first access."""
    module = _SUBMODULES.get(name)
    if module is not None:
        loaded = importlib.import_module(module, __name__)
        # A name that IS its submodule (``config_save``) resolves to the module.
        value = loaded if module == "." + name else getattr(loaded, name)
    elif name.startswith("_") or "." in name:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    else:
        # The eager imports used to bind every submodule as an attribute
        # (``asha_manager.config.loader``); keep that working, still lazily.
        try:
            value = importlib.import_module("." + name, __name__)
        except ModuleNotFoundError as exc:
            if exc.name != f"{__name__}.{name}":
                raise
            raise AttributeError(f"module {__name__!r} has no attribute {name!r}") from None
    globals()[name] = value  # cache so later lookups skip __getattr__ entirely
    return value


def __dir__():
    """Truthful introspection view of the lazy surface.

    Everything the default module dir() would report (the module dict),
    every exported name in ``__all__`` (resolvable lazily even before first
    access), and every public submodule/pkg the resolver can bind -- listed
    without importing any of them, so ``dir()`` stays side-effect free.
    """
    import pkgutil

    names = set(globals()) | set(__all__)
    names.update(
        info.name for info in pkgutil.iter_modules(__path__)
        if not info.name.startswith("_")
    )
    return sorted(names)
