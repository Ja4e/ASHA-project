"""Compatibility re-exports for the moved application assembly.

Application assembly used to live in this module.  ``core`` is the
foundation layer of the dependency direction

    application composition -> subsystem services -> stable contracts

so the concrete Bluetooth/audio/process/GUI construction now belongs to
the application-owned composition module ``asha_manager/app/wiring.py``
(the previous review confirmed the violation: this foundation module
eagerly imported ``..bluetooth``, ``..audio``, ``..process`` and even the
GUI manager for application-wide assembly).

Every documented import path keeps working: importing
``Bootstrap``/``NullAudioCombiner`` from here still resolves, lazily, to
the very same object as ``asha_manager.app.wiring``'s (enforced by
tests/test_architecture_boundaries.py).  This module deliberately has NO
module-level subsystem import: it must not drag the application graph into
a process that imports it, and ``core`` must not depend on the application
layer even for a compatibility shim.  New code should import from
``asha_manager.app.wiring`` directly.
"""

# F822: the names resolve lazily through module __getattr__ (PEP 562);
# star-import and hasattr semantics are covered by tests/test_xt_perf_regressions.py.
__all__ = ["Bootstrap", "NullAudioCombiner"]  # noqa: F822

# Names the moved implementation re-exports here for compatibility.
_LAZY_FROM_WIRING = frozenset(
    {"Bootstrap", "NullAudioCombiner", "_gatt_get", "_save_config"}
)


def __getattr__(name):
    """PEP 562: resolve a compatibility name on first access."""
    if name in _LAZY_FROM_WIRING:
        from ..app import wiring  # first access only; see module docstring

        value = getattr(wiring, name)
    elif name == "os":
        # Historical patch targets spelled ``core.bootstrap.os``; the
        # implementation's own patch targets now live on app.wiring.
        import os

        value = os
    else:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    globals()[name] = value  # cache so later lookups skip __getattr__ entirely
    return value


def __dir__():
    return sorted(set(__all__) | _LAZY_FROM_WIRING | {"os"})
