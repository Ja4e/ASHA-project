# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Shared registry data for the documentation validation tools.

Loads the CANONICAL registry (asha-rust/crates/asha-config/src/
registry.json, canonical since plan stage B1) plus the frozen CLI
surface and the configurability matrix. Stdlib only; imports nothing
from the legacy asha_manager package — the tools in this directory are retained developer
tooling and must outlive the legacy Python package (plan stage C4,
registry-independence drills B3-a/B3-b).
"""
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REGISTRY_JSON = ROOT / 'asha-rust' / 'crates' / 'asha-config' / 'src' / 'registry.json'
CLI_SURFACE = ROOT / 'tools' / 'cli_surface.json'
MATRIX = ROOT / 'tools' / 'configurability_matrix.csv'


class Option:
    """One registry option: the fields the wiki tools consume (the
    registry entries carry the same names)."""

    __slots__ = ('key', 'default', 'source_keys', 'cli_dest', 'cli_flag', 'env_name',
                 'canonical_key', 'canonical_cli_dest', 'canonical_cli_flag',
                 'canonical_env_name')

    def __init__(self, entry):
        for field in self.__slots__:
            setattr(self, field, entry[field])


def load_data():
    """The parsed registry.json document."""
    return json.loads(REGISTRY_JSON.read_text(encoding='utf-8'))


def configuration_options():
    """The options in registry order — the drop-in for the historical
    `asha_manager.config.settings.configuration_options` import."""
    return [Option(entry) for entry in load_data()['options']]


def alias_ids():
    """Registered ids that are compatibility aliases of another setting."""
    return load_data()['alias_ids']


def status_by_id():
    """{registered id: special status} for the 18 non-plain entries."""
    return load_data()['status']


def canonical_name(registered_id):
    """The canonical hierarchical name of a registered id."""
    return load_data()['canonical'][registered_id]


def compatibility_keys():
    """{legacy alias id: registered target id}."""
    return load_data()['compatibility_keys']


def file_aliases():
    """{registered id: older nested JSON spelling}."""
    return load_data()['file_aliases']


def cli_surface():
    """The frozen CLI flag surface (sorted list; see cli_surface.json)."""
    return json.loads(CLI_SURFACE.read_text(encoding='utf-8'))['flags']
