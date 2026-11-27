"""Process-wide text codec for one-shot helper-command output.

CMD.ENCODING / CMD.DECODE_ERRORS apply to every short-lived text-mode helper
subprocess: cached commands, bluetoothctl connect and GATT scripts, controller
busctl/gdbus, the CLI property reader, the --enable-bluetooth service/rfkill
commands and the build revision check. Those owners are constructed in many
places (several by direct callers and tests), so, like
bluetooth.dbus_property.configure(), the composition root (app.wiring,
re-exported by the core.bootstrap shim) publishes one validated
snapshot here before any worker or helper runs, and each call site reads it.

The historical pair (locale encoding, strict) yields empty ``popen_kwargs()``,
so default subprocess calls are unchanged.
"""
from ..config.settings import HelperTextSettings

_CURRENT = HelperTextSettings()


def configure(settings):
    """Publish one validated HelperTextSettings snapshot (built by bootstrap)."""
    global _CURRENT
    if not isinstance(settings, HelperTextSettings):
        raise TypeError('helper_text.configure() requires a HelperTextSettings snapshot')
    _CURRENT = settings
    return settings


def current():
    """The published snapshot (the registry defaults until configure())."""
    return _CURRENT


def reset():
    """Restore the registry defaults (test seam)."""
    global _CURRENT
    _CURRENT = HelperTextSettings()

