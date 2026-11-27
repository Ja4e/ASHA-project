"""Single explicit compatibility layer between registered ids and canonical hierarchical names.

This module is the only reader of ``hierarchy.CANONICAL``. Everything else (loader, resolver, session
overlay, validator, CLI builder, savers, change handler, docs tooling) goes through these functions,
so a setting can be addressed by either spelling and every spelling resolves to the same setting:

* registered id   ``APP.DEBUG``              (registry / settings objects / pre-hierarchy JSON, CLI, ENV)
* canonical name  ``LOGGING.LEVELS.DEBUG``   (public hierarchical spelling)

Precedence among the spellings of ONE setting inside one source tier (JSON file, CLI, ENV) is:
canonical name first, then the registered id and its pre-existing alias spellings in the order the
loader already used (``configuration_source_keys`` / ``FILE_ALIASES``). Across tiers the existing order
(ENV > CLI > JSON > defaults, or CLI > ENV with the CLI-over-ENV switch) is untouched.
"""
import re
from functools import lru_cache
from types import MappingProxyType

from .hierarchy import CANONICAL, PINNED_CHANGE_CLASS, STATUS

# ids that the loader treats as alternate spellings of another id (catalog.CONFIG_COMPATIBILITY_KEYS
# plus the SCAN.ON_CMD special case in ConfigLoader.get_raw); they never own a canonical name.
ALIAS_IDS = frozenset({
    'BT.ADAPTER_PATH', 'BT.AD_MANAGER_IFACE', 'BT.AD_PATH_BASE', 'BTP.SELECT_TIMEOUT',
    'PROCESS.SCAN_WAIT_TIMEOUT', 'PROCESS.FORCE_KILL_TIMEOUT', 'SCAN.ON_CMD',
})

CANONICAL_BY_ID = MappingProxyType(dict(CANONICAL))
PRIMARY_ID_BY_CANONICAL = MappingProxyType({
    canonical: next(i for i, c in CANONICAL.items() if c == canonical and i not in ALIAS_IDS)
    for canonical in set(CANONICAL.values())})
STATUS_BY_ID = MappingProxyType(dict(STATUS))


def registered_id(name):
    """The registry id for either spelling; names the layer does not know are returned unchanged."""
    if name in CANONICAL_BY_ID:
        return name
    return PRIMARY_ID_BY_CANONICAL.get(name, name)


def canonical_name(name):
    """The canonical hierarchical name for either spelling (unknown names are returned unchanged)."""
    return CANONICAL_BY_ID.get(name, name)


def is_registered(name):
    return name in CANONICAL_BY_ID or name in PRIMARY_ID_BY_CANONICAL


def is_canonical_name(name):
    return name in PRIMARY_ID_BY_CANONICAL


@lru_cache(maxsize=None)
def spellings(name):
    """Every spelling of one setting, in source-resolution order: canonical, registered id, aliases."""
    from .catalog import configuration_source_keys
    rid = registered_id(name)
    if rid not in CANONICAL_BY_ID:
        return (name,)
    legacy = ('SCAN.COMMAND', 'SCAN.ON_CMD') if rid == 'SCAN.COMMAND' else configuration_source_keys(rid)
    return (CANONICAL_BY_ID[rid],) + tuple(legacy)


def change_class(name):
    """Pinned runtime-edit classification, or None for a name the layer does not know."""
    return PINNED_CHANGE_CLASS.get(registered_id(name))


@lru_cache(maxsize=None)
def _id_pattern():
    ids = sorted((i for i, c in CANONICAL.items() if i != c), key=len, reverse=True)
    return re.compile(r'(?<![A-Za-z0-9_.])(' + '|'.join(re.escape(i) for i in ids) + r')(?![A-Za-z0-9_])')


def rewrite_message(text):
    """Name the canonical setting(s) behind every registered id in an error/warning text.

    Messages built by settings classes and validators embed registered ids and keep that text unchanged
    (existing logs, docs and searches still match). The canonical hierarchical names are appended once,
    in order of appearance: ``... requires integer [canonical: AUDIO.PACKET_LOSS.STEP]``. Text that has
    no registered id, or already carries the suffix, is returned as it is.
    """
    if not isinstance(text, str) or '[canonical: ' in text:
        return text
    seen = []
    for match in _id_pattern().finditer(text):
        canonical = CANONICAL_BY_ID[match.group(1)]
        if canonical not in seen:
            seen.append(canonical)
    return text + ' [canonical: ' + ', '.join(seen) + ']' if seen else text


def canonical_tree(defaults):
    """The registry defaults as the nested canonical hierarchy (values are the registered defaults)."""
    from copy import deepcopy
    from .catalog import configuration_options
    tree = {}
    for option in configuration_options():
        if option.key in ALIAS_IDS:
            continue
        parts = CANONICAL_BY_ID[option.key].split('.')
        node = tree
        for part in parts[:-1]:
            node = node.setdefault(part, {})
        node[parts[-1]] = deepcopy(option.default)
    return tree


def set_path(document, dotted, value):
    """Set ``dotted`` in a nested dict, creating objects as needed (non-object parents are replaced)."""
    parts = dotted.split('.')
    node = document
    for part in parts[:-1]:
        if not isinstance(node.get(part), dict):
            node[part] = {}
        node = node[part]
    node[parts[-1]] = value


def remove_path(document, dotted):
    """Remove a leaf and any parent objects it leaves empty. Returns True when something was removed."""
    parts = dotted.split('.')
    chain = [document]
    for part in parts[:-1]:
        child = chain[-1].get(part)
        if not isinstance(child, dict):
            return False
        chain.append(child)
    if parts[-1] not in chain[-1]:
        return False
    del chain[-1][parts[-1]]
    for part, parent in zip(reversed(parts[:-1]), reversed(chain[:-1])):
        if parent.get(part) == {}:
            del parent[part]
        else:
            break
    return True


def write_canonical(document, name, value):
    """Persist one setting into a JSON document at its canonical path.

    The previous spellings of the same setting (registered id, historical GATT spellings) are removed
    in the same edit, so a saved value can never be shadowed by - or conflict with - an older location.
    Returns the list of legacy paths that were removed.
    """
    from .catalog import FILE_ALIASES
    removed = []
    rid = registered_id(name)
    canon = canonical_name(rid)
    set_path(document, canon, value)
    for other in spellings(rid)[1:] + ((FILE_ALIASES[rid],) if rid in FILE_ALIASES else ()):
        if other != canon and remove_path(document, other):
            removed.append(other)
    return removed
