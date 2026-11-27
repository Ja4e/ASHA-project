"""Drift guard: the manager's forwarding-control client is a verbatim vendored copy.

``asha_manager/process/asha_forwarding_control.py`` must stay logically identical
to the sink tree's ``native/asha_pipewire_sink/python/asha_forwarding_control.py``
(the wire protocol's source of truth).  Only the module docstring may differ.
A fix applied to one copy but not the other (as a hand-edited sweep easily does)
now fails here instead of drifting silently.
"""
import ast
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANAGER_COPY = ROOT / 'asha_manager' / 'process' / 'asha_forwarding_control.py'
SINK_COPY = ROOT / 'native' / 'asha_pipewire_sink' / 'python' / 'asha_forwarding_control.py'


def _code_without_module_docstring(path):
    tree = ast.parse(path.read_text(encoding='utf-8'))
    body = tree.body
    if body and isinstance(body[0], ast.Expr) and isinstance(getattr(body[0], 'value', None), ast.Constant) \
            and isinstance(body[0].value.value, str):
        body = body[1:]
    return ast.dump(ast.Module(body=body, type_ignores=[]))


def test_manager_copy_matches_the_vendored_sink_copy():
    assert _code_without_module_docstring(MANAGER_COPY) == _code_without_module_docstring(SINK_COPY)
