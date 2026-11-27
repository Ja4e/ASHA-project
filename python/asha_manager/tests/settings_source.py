"""Source text of the settings package, wherever its code currently lives.

``asha_manager.config.settings`` is a package.  Tests that pin what its source
contains (an import, a default expression) read it through here so they keep
working as classes move out of ``__init__.py`` into domain modules.
"""
from pathlib import Path

import asha_manager.config.settings as _settings


def settings_package_source():
    init = Path(_settings.__file__).resolve()
    files = [init] + sorted(p for p in init.parent.glob('*.py') if p != init)
    return '\n'.join(p.read_text(encoding='utf-8') for p in files)
