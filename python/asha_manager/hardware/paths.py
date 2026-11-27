"""Path resolution shared by the files this package keeps beside the application configuration."""
from __future__ import annotations

import os


def resolve_beside_config(configured: str, app_config_path: str, default_name: str) -> str:
    """Deterministic location: empty -> ``default_name`` in the directory of the application
    configuration file; ``~`` expands; a relative path is relative to that directory, never the
    working directory."""
    base = os.path.dirname(os.path.abspath(os.path.expanduser(app_config_path)))
    if not configured:
        return os.path.join(base, default_name)
    path = os.path.expanduser(configured)
    return path if os.path.isabs(path) else os.path.normpath(os.path.join(base, path))
