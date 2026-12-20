from dataclasses import dataclass
from typing import Any


class Event:
    """Base class for typed events. Each subclass must set `name`."""

    __slots__ = ()
    name: str = ""


@dataclass(slots=True)
class LatencyAdjusted(Event):
    name = "LatencyAdjusted"
    asha_latency: int
    bt_latency: int
    reason: str = "auto"


@dataclass(slots=True)
class AshaStats(Event):
    name = "AshaStats"
    data: dict[str, Any]


@dataclass(slots=True)
class ManualLatencyChange(Event):
    name = "ManualLatencyChange"
    old_asha: int
    old_bt: int
    new_asha: int
    new_bt: int


@dataclass(slots=True)
class UserLatencyChange(Event):
    name = "UserLatencyChange"
    asha_latency: int
    bt_latency: int


@dataclass(slots=True)
class DeviceConnected(Event):
    name = "DeviceConnected"
    mac: str


@dataclass(slots=True)
class DeviceDisconnected(Event):
    name = "DeviceDisconnected"
    mac: str
    device_name: str
    dtype: str


@dataclass(slots=True)
class DeviceReconnected(Event):
    name = "DeviceReconnected"
    mac: str


@dataclass(slots=True)
class AshaCritical(Event):
    name = "AshaCritical"
    reason: str = ""


@dataclass(slots=True)
class AshaDied(Event):
    """Published when the ASHA subprocess has unexpectedly terminated."""

    name = "AshaDied"


@dataclass(slots=True)
class AshaRestart(Event):
    name = "AshaRestart"


@dataclass(slots=True)
class GattTrigger(Event):
    name = "GattTrigger"


@dataclass(slots=True)
class ManualGattTrigger(Event):
    """Published when the GTK UI requests a manual GATT volume trigger."""
    name = "ManualGattTrigger"
    volume: str = ""
    request_id: int = 0


@dataclass(slots=True)
class ManualGattResult(Event):
    """GTK-request completion, not a device readback or audio confirmation.

    mac / device_name identify one device's per-device result row; they stay
    empty on aggregate (request-level) events.  Additive fields: legacy
    consumers keep reading state/message/request_id only."""
    name = "ManualGattResult"
    request_id: int = 0
    volume: str = ""
    state: str = ""
    message: str = ""
    outcome: str = ""  # additive; legacy state/message consumers remain valid
    mac: str = ""
    device_name: str = ""


@dataclass(slots=True)
class AshaRemoveDevice(Event):
    name = "AshaRemoveDevice"
    device_name: str


@dataclass(slots=True)
class AshaStarted(Event):
    name = "AshaStarted"


# ---- Events for session-config and GTK-lifecycle independence ----


@dataclass(slots=True)
class ConfigChanged(Event):
    """Published when a session configuration value is changed."""
    name = "ConfigChanged"
    key: str
    old_value: Any
    new_value: Any
    source: str = "unknown"
    applied_live: bool = True
    restart_backend: bool = False


@dataclass(slots=True)
class GuiReopenRequested(Event):
    """Published when a second instance requests the GUI to reopen."""
    name = "GuiReopenRequested"


@dataclass(slots=True)
class BackendRestartRequired(Event):
    """Published when a config change requires ASHA backend restart."""
    name = "BackendRestartRequired"
    reason: str = ""

@dataclass(slots=True)
class GattReadbackUpdated(Event):
    """Actual read snapshots, separate from configured/manual write values."""
    name = "GattReadbackUpdated"
    rows: tuple = ()


@dataclass(slots=True)
class GattOperationResult(Event):
    """One operation result; requested bytes and read bytes are distinct."""
    name = "GattOperationResult"
    outcome: str = ""
    request_id: int | str = 0
    source: str = ""
    operation: str = ""
    mac: str = ""
    uuid: str = ""
    backend: str = ""
    elapsed: float = 0.0
    repetition: int = 0
    requested_value: str = ""
    read_value: bytes | None = None
    message: str = ""


@dataclass(slots=True)
class GattAppliedValueUpdated(Event):
    """Last backend-confirmed writes, explicitly not device readback."""
    name = "GattAppliedValueUpdated"
    rows: tuple = ()


@dataclass(slots=True)
class AshaStreamControlState(Event):
    """Observability for the ASHA stream-control engine.

    Keeps the three state layers deliberately distinct:
      observed   the PipeWire stream state reported by the sink parser
                 ('STREAMING', 'PAUSED' or '' while unknown);
      requested  the command this engine decided to issue ('start', 'stop',
                 '' when none);
      outcome    the GATT write result for one device ('confirmed', 'failed',
                 'uncertain', 'cancelled', '' when nothing was written);
      confirmed  always '' in this application: AudioStatus notifications are
                 not subscribed, so a hearing aid's real stream state is never
                 claimed to be confirmed.
    Published when ASHA_CONTROL.REPORT_STATE_EVENTS is true; never a
    pre-condition for the writes themselves.
    """
    name = "AshaStreamControlState"
    observed: str = ""
    requested: str = ""
    outcome: str = ""
    mac: str = ""
    message: str = ""
    generation: int = 0

