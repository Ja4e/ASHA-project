"""Safe regex compilation for user-supplied patterns (B5 consolidation).

Characterization + consolidation history: ``_safe_compile`` existed twice in
production with drifted behavior until B5 unified it in
``process/stream_parser.py``.  The architecture remediation moved the single
definition here: the helper is shared by the stream parser (``process``
layer) and the settings catalog (``config`` layer), and its fatal-CLI path
exits through ``config_error_exit_code()`` -- a config-owned policy.  Owning
it inside ``config`` removes the layering violation of ``config.settings``
importing a ``process`` module while keeping one definition and one
behavior.

``process/stream_parser.py`` and ``bluetooth/manager.py`` re-export the
name so every historical import path (and the identity pins in
tests/test_safe_compile_consolidation.py) keeps working.
"""
import re
import sys

from .settings import config_error_exit_code


def _safe_compile(pattern_str: str, default_str: str, name: str, logger=None, from_cli: bool = False):
    """Compile a regex, falling back to *default_str* if *pattern_str* is invalid."""
    if not pattern_str:
        return re.compile(default_str)
    try:
        return re.compile(pattern_str)
    except re.error as e:
        if from_cli:
            print(f"FATAL: Invalid regex for {name}: {e}", file=sys.stderr)
            sys.exit(config_error_exit_code())
        if logger:
            logger.warning("Invalid regex for %s: %s. Falling back to default.", name, e)
        return re.compile(default_str)
