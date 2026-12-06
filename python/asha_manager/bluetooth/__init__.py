"""Lazy package surface (PEP 562).

Same rationale as ``config/__init__.py`` and ``core/__init__.py``: the eager
re-exports pulled the whole subsystem -- transport backends (including the
D-Bus availability probe), the bluetoothctl pool, the cache and the manager
with everything they import -- into any process that merely imported a small
leaf module such as ``bluetooth.cache`` (measured: 41 project modules and
~365 ms cold, versus 3 modules / ~14 ms for the already-lazy ``config``
package).  Every documented import path keeps working: the underlying
submodule is only imported on first attribute access, and submodules stay
reachable as package attributes exactly as the eager imports bound them.
"""

import importlib

__all__ = ["HAS_DBUS", "BluetoothCache", "BluetoothManager", "BluetoothctlBackend", "BluetoothctlPool", "DBusBackend"]

# Attribute name -> submodule that defines it.
_SUBMODULES = {
    "HAS_DBUS": ".backend",
    "BluetoothctlBackend": ".backend",
    "DBusBackend": ".backend",
    "BluetoothctlPool": ".bluetoothctl.pool",
    "BluetoothCache": ".cache",
    "BluetoothManager": ".manager",
}

# Submodules kept OFF the package-attribute surface: binding them here would
# require optional dependencies the eager package never imported (``agent``
# needs dbus-python, and the pre-remediation ``from .backend import ...``
# surface never bound it).  Reach it with a direct submodule import
# (``import asha_manager.bluetooth.agent``) on hosts that have dbus.
_UNRESOLVED_SUBMODULES = frozenset({"agent"})


def __getattr__(name):
    """PEP 562: resolve a re-exported name or a submodule on first access."""
    module = _SUBMODULES.get(name)
    if module is not None:
        loaded = importlib.import_module(module, __name__)
        # A name that IS its submodule resolves to the module.
        value = loaded if module == "." + name else getattr(loaded, name)
    elif name.startswith("_") or "." in name:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    elif name in _UNRESOLVED_SUBMODULES:
        raise AttributeError(
            f"module {__name__!r} keeps {name!r} off its attribute surface "
            "(optional dependency); import the submodule directly"
        )
    else:
        # The eager imports used to bind every submodule as an attribute
        # (``asha_manager.bluetooth.connector``); keep that working, still lazily.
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
        if not info.name.startswith("_") and info.name not in _UNRESOLVED_SUBMODULES
    )
    return sorted(names)
