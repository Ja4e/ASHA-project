"""Lazy package surface (PEP 562).

The eager re-exports pulled the sink combiner (and its PipeWire/pactl
command plumbing) plus the packet-loss adjuster into any process that
imported a small audio leaf module.  Every documented import path keeps
working; the underlying submodule is only imported on first attribute
access, and submodules stay reachable as package attributes exactly as the
eager imports bound them.
"""

import importlib

__all__ = ["AudioCombinerManager", "CombinedSink", "PacketLossAdjuster", "Sink"]

# Attribute name -> submodule that defines it.
_SUBMODULES = {
    "AudioCombinerManager": ".combiner",
    "CombinedSink": ".combiner",
    "Sink": ".combiner",
    "PacketLossAdjuster": ".packet_loss",
}


def __getattr__(name):
    """PEP 562: resolve a re-exported name or a submodule on first access."""
    module = _SUBMODULES.get(name)
    if module is not None:
        loaded = importlib.import_module(module, __name__)
        # A name that IS its submodule resolves to the module.
        value = loaded if module == "." + name else getattr(loaded, name)
    elif name.startswith("_") or "." in name:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    else:
        # The eager imports used to bind every submodule as an attribute
        # (``asha_manager.audio.combiner``); keep that working, still lazily.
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
