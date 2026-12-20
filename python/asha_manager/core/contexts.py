from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from ..config.loader import ConfigResolver
    from ..logger import LazyLogger
    from .event_bus import EventBus
    from .state import RuntimeState


@dataclass(slots=True)
class BluetoothContext:
    config: ConfigResolver
    logger: LazyLogger
    runtime: RuntimeState
    event_bus: EventBus
    mode_override: str | None = None


@dataclass(slots=True)
class AudioContext:
    logger: LazyLogger
    runtime: RuntimeState
    event_bus: EventBus
