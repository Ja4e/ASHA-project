#!/usr/bin/env python3
"""Literal audit for string, boolean and None constants.

Every str/bool/None constant in asha_manager/ (tests excluded, docstrings
excluded) is assigned one category from its AST context.  Each category has a
fixed justification (CATEGORIES).  Categories marked review=True may carry
behaviour; every distinct (module, value, category) of those must have a
disposition in validation/literal_review.csv.

Usage:
  python3 -B validation/literal_audit.py --write   # regenerate literal_audit_strings.csv
  python3 -B validation/literal_audit.py --check   # exit 1 if stale or unreviewed
  python3 -B validation/literal_audit.py --summary
Numeric literals (int/float other than 0/+-1 outside config/ and tests, plus
the value-1 capacity literals in NUMERIC_CAPACITY) are classified by hand in
literal_audit_numeric.csv; --check verifies that file still matches the code.
Every other numeric, bytes and Ellipsis constant (0/+-1 outside config/, all
numbers inside config/) is classified by RESIDUAL_RULES into
literal_audit_residual.csv.
"""
import ast
import collections
import csv
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[3]  # project root
HERE = pathlib.Path(__file__).resolve().parent
PKG = ROOT / 'asha_manager'
OUT = HERE / 'literal_audit_strings.csv'
REVIEW = HERE / 'literal_review.csv'

# category -> (review needed, justification)
CATEGORIES = {
    'DIAG_LOG': (False, 'log/print/report message text or logging format; diagnostic output, no control flow'),
    'DIAG_EXCEPTION': (False, 'exception or validation message text; diagnostic, raised after the decision is made'),
    'DIAG_LABEL': (False, 'thread/executor/timer name, repr or debug label; diagnostic identity only'),
    'UI_TEXT': (False, 'GTK user-visible text or widget/CSS identifier; presentation, not operational behaviour'),
    'UI_FLAG': (False, 'GTK widget property flag (sensitive/visible/expand/...); presentation state'),
    'CONFIG_KEY': (False, 'registered configuration key, section or leaf name; refers to a setting, is not a value'),
    'ENV_NAME': (False, 'environment variable name paired with a registered key (ENV > CLI > file) or a documented process variable'),
    'CLI_FLAG': (False, 'argparse option spelling/dest/help/metavar; the CLI catalog of registered keys'),
    'ANNOTATION': (False, 'type annotation or forward reference; no runtime value'),
    'IDENTIFIER': (False, 'Python attribute/field/module/event/class name (getattr, __slots__, __all__, subscribe, import); code identity'),
    'DATA_KEY': (False, 'key of an internal data structure (state file, event payload, snapshot dict, row); schema of the program\'s own data'),
    'DIAG_MESSAGE': (False, 'natural-language status/outcome text (returned, stored or published for display/logging); not matched against external output'),
    'FORMAT': (False, 'separator, encoding, file mode, strftime/format template or empty-string sentinel; text mechanics'),
    'INTERNAL_ENUM': (False, 'internal state/outcome/mode token produced and consumed inside the program (compared against its own values)'),
    'CHOICE_SET': (False, 'accepted values of a registered enum setting (validation choices) or config-grammar token'),
    'BOOL_STATE': (False, 'boolean state initialisation/assignment or predicate return; control-flow state, not a policy value'),
    'BOOL_LIBRARY_FLAG': (False, 'keyword flag of a library call (daemon, check, text, exist_ok, blocking, ...) fixing API semantics'),
    'BOOL_COMPARISON': (False, 'boolean in an identity/equality test or as a strict-type marker'),
    'NONE_SENTINEL': (False, 'None as absence sentinel (default, reset, return, comparison)'),
    'CONFIG_PACKAGE_VALUE': (False, 'registered default, schema bound/type or migration record inside the config package; this IS the setting definition'),
    'PROTOCOL': (True, 'external protocol/ABI identifier (D-Bus interface/property, BlueZ, PulseAudio/PipeWire, rfkill, systemd, bluetoothctl vocabulary)'),
    'COMMAND': (True, 'external command name or argv element'),
    'PATH': (True, 'filesystem path or path component'),
    'PATTERN': (True, 'regular expression or glob'),
    'MATCH': (True, 'string compared with / searched in external output (==, in, startswith, endswith, split)'),
    'DEFAULT_ARG': (True, 'function parameter default (possible second copy of a registered default)'),
    'OTHER': (True, 'residual literal with no structural context'),
}

LOG_METHODS = {'debug', 'info', 'warning', 'warn', 'error', 'exception', 'critical', 'log', 'print', 'report',
               'write', 'set_status', 'status', 'notify'}
UI_METHODS = {'set_label', 'set_text', 'set_title', 'set_markup', 'set_tooltip_text', 'set_tooltip_markup',
              'Label', 'Button', 'new_with_label', 'new_with_mnemonic', 'append_text', 'set_placeholder_text',
              'format_secondary_text', 'CheckButton', 'Frame', 'MessageDialog', 'add_button', 'set_subtitle',
              'set_name', 'add_class', 'remove_class', 'load_from_data', 'set_icon_name', 'from_icon_name',
              'append', 'set_wmclass', 'set_role', 'set_application_name', 'set_prgname', 'Window', 'Expander',
              'set_css_classes', 'add_css_class', 'set_secondary_text', 'set_active_id', 'ToggleButton',
              'set_icon_from_icon_name', 'new_from_icon_name', 'Dialog', 'set_decoration_layout', 'set_accel',
              'MenuItem', 'set_value_pos', 'set_digits', 'set_format', 'add_mark', 'Notebook', 'Scale',
              'SpinButton', 'set_header_func', 'LinkButton', 'set_uri', 'add_attribute', 'CellRendererText',
              'TreeViewColumn', 'set_property', 'connect', 'emit', 'get_style_context', 'set_halign', 'set_valign'}
UI_BOOL_METHODS = {'set_sensitive', 'set_visible', 'set_hexpand', 'set_vexpand', 'set_editable', 'set_resizable',
                   'set_modal', 'set_active', 'set_line_wrap', 'set_wrap', 'set_selectable', 'set_draw_value',
                   'set_keep_above', 'set_deletable', 'set_homogeneous', 'set_use_markup', 'pack_start', 'pack_end',
                   'set_expanded', 'set_numeric', 'set_can_focus', 'set_focus_on_click', 'set_show_close_button',
                   'set_decorated', 'set_skip_taskbar_hint', 'set_no_show_all', 'set_visibility', 'set_reveal_child',
                   'set_use_underline', 'set_urgency_hint', 'set_accept_focus', 'set_overwrite_mode',
                   'set_single_line_mode', 'set_justify', 'set_wrap_mode', 'set_headers_visible',
                   'set_propagate_natural_height', 'set_propagate_natural_width', 'set_show_arrow', 'set_inconsistent'}
LIB_FLAG_KW = {'daemon', 'check', 'text', 'capture_output', 'exist_ok', 'blocking', 'shell', 'universal_newlines',
               'start_new_session', 'close_fds', 'parents', 'missing_ok', 'strict', 'reverse', 'follow_symlinks',
               'ensure_ascii', 'sort_keys', 'wait', 'cancel_futures', 'block', 'flush', 'exc_info', 'stack_info',
               'required', 'recursive', 'ignore_errors', 'inherit', 'default', 'dotall', 'newline', 'encoding',
               'errors', 'mode', 'indent', 'kw_only', 'frozen', 'slots', 'eq', 'init', 'repr', 'compare', 'hash',
               'order', 'unsafe_hash', 'match_args', 'clear', 'dry_run', 'raise_on_error', 'lstrip', 'rstrip',
               'as_bytes', 'bufsize', 'preexec_fn', 'restore_signals', 'pass_fds', 'timeout', 'follow_wrapped',
               'append', 'overwrite'}
SUBPROCESS_FUNCS = {'run', 'Popen', 'check_output', 'check_call', 'call', 'spawn', 'spawn_async', 'execvp',
                    'execv', 'run_command', '_run', '_run_cmd', 'run_cmd', 'which', '_command', 'command'}
REGEX_FUNCS = {'compile', 'match', 'fullmatch', 'search', 'findall', 'finditer', 'sub', 'subn', 'split', 'escape'}
PROTOCOL_RE = re.compile(
    r'^(org\.(bluez|freedesktop)\b|/org/(bluez|freedesktop)\b|module-[a-z-]+$|Connected$|Paired$|Trusted$|Blocked$|'
    r'ServicesResolved$|UUIDs?$|Address$|Alias$|Name$|Adapter$|Powered$|Value$|Flags$|Discovering$|Pairable$|'
    r'Discoverable$|Device1$|Adapter1$|GattCharacteristic1$|GattService1$|Properties$|PropertiesChanged$|'
    r'InterfacesAdded$|InterfacesRemoved$|GetManagedObjects$|ObjectManager$|RSSI$|Class$|Icon$|Modalias$|'
    r'Connect$|Disconnect$|Pair$|CancelPairing$|RemoveDevice$|StartDiscovery$|StopDiscovery$|ReadValue$|'
    r'WriteValue$|StartNotify$|StopNotify$|RegisterAgent$|RequestDefaultAgent$|UnregisterAgent$|Get$|GetAll$|Set$|'
    r'Release$|NoInputNoOutput$|NameOwnerChanged$|Bonded$|Service$|PowerState$|org\.gnome\.|Characteristic$|'
    r'UUID$|Primary$|Includes$|Handle$|MTU$|Notifying$|Rfkill|AirplaneMode|BluetoothAirplaneMode|BluetoothHardwareAirplaneMode|'
    r'^a?[{(][asvoiubyqnxtdgh{}()]+$|^(s|o|b|u|v|y|ay|as|ao|sv|ss|oa|a\{sv\})$|^\.(GetManagedObjects|Get|GetAll)$|sink_name=|sink_properties=|slaves=|source=|sink=|latency_msec=|device\.description|'
    r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$|0000[0-9a-f]{4}-|hci\d|rfkill)')
ENV_RE = re.compile(r'^(ASHA_[A-Z0-9_]+|HOME|XDG_[A-Z_]+|DISPLAY|WAYLAND_DISPLAY|DBUS_SESSION_BUS_ADDRESS|PATH|USER|'
                    r'LANG|LC_ALL|PULSE_SERVER|PIPEWIRE_[A-Z_]+|GDK_BACKEND|NO_AT_BRIDGE|PYTHON[A-Z_]*|SUDO_USER|'
                    r'LOGNAME|SHELL|TERM|GTK_[A-Z_]+|SSH_[A-Z_]+|TMPDIR|RUNTIME_DIRECTORY)$')
FORMAT_RE = re.compile(r'^(|\s+|[,;:|=./\-_\\]\s?|utf-?8|ascii|latin-?1|replace|ignore|strict|surrogateescape|'
                       r'r|w|a|rb|wb|ab|r\+|w\+|x|%[-0-9.]*[sdfrx]|%\(\w+\)s|\{\}|\{\d?\}|[-0-9.%]*[sdf]|'
                       r'%Y-%m-%d.*|%H:%M:%S.*|\.\d?f|\.tmp|\.bak|\.lock|0x|0X|0x%02x|%02x|%02X|x|hex|big|little)$')
PATH_RE = re.compile(r'^(/|~|\./|\.\./)|\.(json|lock|state|log|sock|pid|conf|py|txt|service)$|^/sys/|/proc/')
IDENT_RE = re.compile(r'^[A-Za-z_][A-Za-z0-9_]*$')


def load_config_keys():
    sys.dont_write_bytecode = True  # importing the package must not leave __pycache__
    sys.path.insert(0, str(ROOT))
    from asha_manager.config.defaults import DEFAULTS
    from asha_manager.config.schema import CONFIG_SCHEMA
    keys, parts = set(CONFIG_SCHEMA), set()

    def walk(prefix, node):
        for k, v in node.items():
            full = f'{prefix}.{k}' if prefix else k
            parts.add(k)
            if isinstance(v, dict):
                keys.add(full)
                walk(full, v)
            else:
                keys.add(full)
    walk('', DEFAULTS)
    for k in list(keys):
        parts.update(k.split('.'))
    return keys, parts


def load_identifiers():
    idents = set()
    for p in PKG.rglob('*.py'):
        if 'tests' in p.parts:
            continue
        for n in ast.walk(ast.parse(p.read_text())):
            if isinstance(n, ast.Attribute):
                idents.add(n.attr)
            elif isinstance(n, ast.Name):
                idents.add(n.id)
            elif isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                idents.add(n.name)
            elif isinstance(n, ast.arg):
                idents.add(n.arg)
            elif isinstance(n, ast.keyword) and n.arg:
                idents.add(n.arg)
            elif isinstance(n, ast.alias):
                idents.add((n.asname or n.name).split('.')[-1])
    return idents


def produced_strings():
    """String values that appear somewhere outside a comparison (produced by the program)."""
    out = set()
    for p in PKG.rglob('*.py'):
        if 'tests' in p.parts:
            continue
        tree = ast.parse(p.read_text())
        parent = {c: n for n in ast.walk(tree) for c in ast.iter_child_nodes(n)}
        for n in ast.walk(tree):
            if isinstance(n, ast.Constant) and isinstance(n.value, str):
                par = parent.get(n)
                if isinstance(par, (ast.Tuple, ast.List, ast.Set)):
                    par = parent.get(par)
                if not isinstance(par, (ast.Compare, ast.MatchValue)):
                    out.add(n.value)
    return out


def call_name(node):
    f = node.func
    if isinstance(f, ast.Attribute):
        return f.attr
    if isinstance(f, ast.Name):
        return f.id
    return ''


def receiver(node):
    f = node.func
    if isinstance(f, ast.Attribute):
        try:
            return ast.unparse(f.value)
        except Exception:
            return ''
    return ''


class Classifier:
    def __init__(self, path, tree, keys, parts, idents, produced):
        self.path, self.tree, self.keys, self.parts = path, tree, keys, parts
        self.idents, self.produced = idents, produced
        self.sections = {k.split('.')[0] for k in keys}
        self.config_pkg = 'config' in path.parts
        self.parent = {}
        for n in ast.walk(tree):
            for c in ast.iter_child_nodes(n):
                self.parent[c] = n
        self.docstrings = set()
        for n in ast.walk(tree):
            if isinstance(n, (ast.Module, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)) and n.body:
                first = n.body[0]
                if isinstance(first, ast.Expr) and isinstance(first.value, ast.Constant) and isinstance(first.value.value, str):
                    self.docstrings.add(first.value)
        self.annotations = set()
        for n in ast.walk(tree):
            anns = []
            if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)):
                anns.append(n.returns)
                a = n.args
                for arg in a.args + a.kwonlyargs + a.posonlyargs + [a.vararg, a.kwarg]:
                    if arg is not None:
                        anns.append(arg.annotation)
            elif isinstance(n, ast.AnnAssign):
                anns.append(n.annotation)
            for ann in anns:
                if ann is not None:
                    for c in ast.walk(ann):
                        self.annotations.add(c)
        self.defaults = set()
        for n in ast.walk(tree):
            if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
                for d in n.args.defaults + [d for d in n.args.kw_defaults if d is not None]:
                    for c in ast.walk(d):
                        self.defaults.add(c)

    def ancestors(self, node):
        while node in self.parent:
            node = self.parent[node]
            yield node

    def enclosing_call(self, node):
        """(call, role) of the nearest Call whose argument subtree holds node; role = kw name or 'argN'/'func'."""
        child = node
        for anc in self.ancestors(node):
            if isinstance(anc, ast.Call):
                if child is anc.func:
                    return anc, 'func'
                for i, a in enumerate(anc.args):
                    if a is child:
                        return anc, f'arg{i}'
                for kw in anc.keywords:
                    if kw.value is child:
                        return anc, kw.arg or '**'
                return anc, '?'
            if isinstance(anc, (ast.stmt,)):
                return None, None
            child = anc
        return None, None

    def in_raise(self, node):
        for anc in self.ancestors(node):
            if isinstance(anc, ast.Raise):
                return True
            if isinstance(anc, ast.stmt):
                return False
        return False

    def classify(self, node):
        v = node.value
        if node in self.annotations:
            return 'ANNOTATION'
        if v is None:
            return 'NONE_SENTINEL'
        if isinstance(v, bool):
            return self.classify_bool(node)
        return self.classify_str(node)

    def classify_bool(self, node):
        par = self.parent.get(node)
        call, role = self.enclosing_call(node)
        if call is not None and role != 'func':
            name = call_name(call)
            if name in UI_BOOL_METHODS:
                return 'UI_FLAG'
            if role in LIB_FLAG_KW or name in ('field', 'dataclass', 'Thread', 'Event', 'makedirs', 'mkdir',
                                               'shutdown', 'dumps', 'dump', 'sorted', 'sort', 'add_argument',
                                               'getboolean', 'setdefault', 'get', 'pop'):
                return 'BOOL_LIBRARY_FLAG'
        if isinstance(par, ast.Compare) or (isinstance(par, ast.Tuple) and isinstance(self.parent.get(par), ast.Compare)):
            return 'BOOL_COMPARISON'
        if node in self.defaults:
            return 'DEFAULT_ARG' if not self.config_pkg else 'CONFIG_PACKAGE_VALUE'
        if self.config_pkg and self.path.name in ('defaults.py', 'schema.py', 'migration.py'):
            return 'CONFIG_PACKAGE_VALUE'
        return 'BOOL_STATE'

    def classify_str(self, node):
        v = node.value
        par = self.parent.get(node)
        # f-string pieces take the context of the f-string
        ctx = par if isinstance(par, ast.JoinedStr) else node
        if isinstance(par, ast.FormattedValue):
            return 'FORMAT'
        if self.in_raise(node):
            return 'DIAG_EXCEPTION'
        call, role = self.enclosing_call(ctx)
        name = call_name(call) if call is not None else ''
        recv = receiver(call) if call is not None else ''
        if call is not None and role != 'func':
            if name in ('add_argument', 'add_mutually_exclusive_group', 'add_argument_group', 'ArgumentParser',
                        'set_defaults'):
                return 'CLI_FLAG'
            if name in LOG_METHODS or 'log' in recv.lower() and name not in ('get',):
                return 'DIAG_LOG'
            if name in ('Thread', 'Timer', 'ThreadPoolExecutor') or role in ('name', 'thread_name_prefix'):
                return 'DIAG_LABEL'
            if name in ('getattr', 'setattr', 'hasattr', 'delattr', 'import_module', 'subscribe', 'unsubscribe',
                        '__import__', 'namedtuple', 'field', 'attrgetter', 'spec_from_file_location',
                        'patch', 'object'):
                if role in ('arg1', 'arg0'):
                    return 'IDENTIFIER'
            if name in REGEX_FUNCS and recv in ('re', '_re', 'regex') or role == 'pattern':
                return 'PATTERN'
            if name in ('fnmatch', 'glob', 'iglob', 'rglob'):
                return 'PATTERN'
            if name in ('getenv', 'putenv', 'unsetenv') or (recv.endswith('environ') and name in ('get', 'pop', 'setdefault')):
                return 'ENV_NAME'
            if name in UI_METHODS and (recv.startswith(('Gtk', 'self.', 'w', 'label', 'button', 'dialog', 'box', 'ctx',
                                                        'style', 'self')) or name[0].isupper()):
                return 'UI_TEXT'
            if name in ('encode', 'decode', 'join', 'strftime', 'strptime', 'format', 'open', 'fdopen', 'rstrip',
                        'lstrip', 'strip', 'replace', 'ljust', 'rjust', 'center', 'pack', 'unpack', 'from_bytes',
                        'to_bytes', 'NamedTemporaryFile', 'mkstemp', 'TextIOWrapper'):
                return 'FORMAT' if not (name == 'replace' and len(v) > 3) else 'MATCH'
            if name in ('startswith', 'endswith', 'find', 'rfind', 'index', 'count', 'split', 'rsplit', 'partition',
                        'rpartition', 'removeprefix', 'removesuffix'):
                return 'MATCH' if v.strip() else 'FORMAT'
            if name in SUBPROCESS_FUNCS or recv in ('subprocess', 'shutil', 'os') and name in ('which', 'execvp', 'kill'):
                return self.external(v, default='COMMAND')
        # comparisons
        cmp_par = par
        if isinstance(cmp_par, (ast.Tuple, ast.List, ast.Set)) and isinstance(self.parent.get(cmp_par), ast.Compare):
            cmp_par = self.parent[cmp_par]
        if isinstance(cmp_par, ast.Compare) or isinstance(par, ast.MatchValue):
            if v in self.keys:
                return 'CONFIG_KEY'
            if PROTOCOL_RE.search(v):
                return 'PROTOCOL'
            if v in self.idents and IDENT_RE.match(v) and not v[:1].isupper() and self.config_pkg:
                return 'IDENTIFIER'
            return 'INTERNAL_ENUM' if v in self.produced else 'MATCH'
        if node in self.defaults:
            return 'CONFIG_PACKAGE_VALUE' if self.config_pkg else self.value_kind(v, 'DEFAULT_ARG')
        if isinstance(par, ast.Subscript) and par.slice is node or isinstance(par, ast.Dict) and node in par.keys:
            if v in self.keys or v in self.parts and v.isupper():
                return 'CONFIG_KEY'
            if ENV_RE.match(v):
                return 'ENV_NAME'
            if PROTOCOL_RE.search(v):
                return 'PROTOCOL'
            return 'DATA_KEY'
        return self.value_kind(v, 'OTHER', call=call, role=role, node=node)

    def external(self, v, default):
        if PATH_RE.search(v):
            return 'PATH'
        if PROTOCOL_RE.search(v):
            return 'PROTOCOL'
        return default

    def constant_table(self, node):
        for anc in self.ancestors(node):
            if isinstance(anc, (ast.Assign, ast.AnnAssign)):
                targets = anc.targets if isinstance(anc, ast.Assign) else [anc.target]
                return any(isinstance(t, ast.Name) and t.id.isupper() for t in targets)
            if isinstance(anc, ast.stmt):
                return False
        return False

    def value_kind(self, v, default, call=None, role=None, node=None):
        if v in self.keys or (v.isupper() and v in self.parts and len(v) > 2):
            return 'CONFIG_KEY'
        if v.endswith('.') and v[:-1].split('.')[0] in self.sections and v[:-1].replace('.', '').replace('_', '').isalnum():
            return 'CONFIG_KEY'
        if (IDENT_RE.match(v) and v in self.idents and not PROTOCOL_RE.search(v)
                and ('_' in v.strip('_') or v.startswith('_') or re.search(r'[a-z][A-Z]', v)
                     or (v[:1].isupper() and not v.isupper()) or self.config_pkg)):
            return 'IDENTIFIER'
        if ENV_RE.match(v):
            return 'ENV_NAME'
        if self.config_pkg and self.path.name in ('defaults.py', 'schema.py', 'migration.py'):
            return 'CONFIG_PACKAGE_VALUE'
        if FORMAT_RE.match(v) or re.fullmatch(r'[\W_]*(%[-0-9.]*[sdfrx][\W_]*)*', v) \
                or re.fullmatch(r'[<>^]?\d+[sdf]?', v):
            return 'FORMAT'
        if re.fullmatch(r'\s*[A-Za-z_][\w .]*[=:]\s*', v) and len(v) < 30 and not v.lstrip().startswith('-'):
            return 'FORMAT'
        if v.startswith('-') and not self.config_pkg and self.path.name != 'cli.py':
            return 'COMMAND'
        if PATH_RE.search(v) and ' ' not in v:
            return 'PATH'
        if PROTOCOL_RE.search(v):
            return 'PROTOCOL'
        if v.startswith('--') and IDENT_RE.match(v[2:].replace('-', '_')) and (self.config_pkg or self.path.name == 'cli.py'):
            return 'CLI_FLAG'
        if self.config_pkg and node is not None and self.constant_table(node):
            return 'CHOICE_SET'
        if ' ' in v.strip() and len(re.findall(r'[A-Za-z]{2,}', v)) >= 2:
            return 'DIAG_MESSAGE'
        if default == 'OTHER' and v in self.produced and IDENT_RE.match(v.replace('-', '_')) and (v.islower() or v.isupper()):
            return 'INTERNAL_ENUM'
        return default


def load_review():
    if not REVIEW.exists():
        return {}
    with open(REVIEW, newline='') as fh:
        return {(r['module'], r['type'], r['value']): r for r in csv.DictReader(fh)}


def scan(apply_review=True):
    """Rows (module, line, col, type, value, category); review overrides applied."""
    keys, parts = load_config_keys()
    idents, produced = load_identifiers(), produced_strings()
    review = load_review() if apply_review else {}
    rows = []
    for p in sorted(PKG.rglob('*.py')):
        if 'tests' in p.parts:
            continue
        rel = p.relative_to(ROOT)
        tree = ast.parse(p.read_text())
        c = Classifier(rel, tree, keys, parts, idents, produced)
        for n in ast.walk(tree):
            if isinstance(n, ast.Constant) and (n.value is None or isinstance(n.value, (str, bool))):
                if n in c.docstrings:
                    continue
                cat = c.classify(n)
                r = review.get((str(rel), type(n.value).__name__, repr(n.value)))
                if r is not None:
                    cat = r['final_category']
                rows.append((str(rel), n.lineno, n.col_offset, type(n.value).__name__, n.value, cat))
    rows.sort(key=lambda r: (r[0], r[1], r[2]))
    return rows


DISPOSITION = {  # non-review categories -> disposition
    'DIAG_LOG': '6-diagnostic', 'DIAG_EXCEPTION': '6-diagnostic', 'DIAG_LABEL': '6-diagnostic',
    'DIAG_MESSAGE': '6-diagnostic', 'UI_TEXT': '7-presentation', 'UI_FLAG': '7-presentation',
    'CONFIG_PACKAGE_VALUE': '1-setting-definition', 'CONFIG_KEY': '4-structural', 'ENV_NAME': '4-structural',
    'CLI_FLAG': '4-structural', 'ANNOTATION': '4-structural', 'IDENTIFIER': '4-structural',
    'DATA_KEY': '4-structural', 'FORMAT': '4-structural', 'INTERNAL_ENUM': '4-structural',
    'CHOICE_SET': '4-structural', 'BOOL_STATE': '4-structural', 'BOOL_LIBRARY_FLAG': '4-structural',
    'BOOL_COMPARISON': '4-structural', 'NONE_SENTINEL': '4-structural',
}
FIELDS = ['module', 'type', 'value', 'category', 'count', 'lines', 'disposition', 'related_setting', 'justification']


def aggregate(rows):
    review = load_review()
    groups = collections.OrderedDict()
    for mod, line, col, typ, val, cat in rows:
        k = (mod, typ, repr(val), cat)
        groups.setdefault(k, []).append(line)
    out, missing = [], []
    for (mod, typ, val, cat), lines in groups.items():
        r = review.get((mod, typ, val))
        if r is not None:
            disp, rel, why = r['disposition'], r['related_setting'], r['reason']
        elif CATEGORIES[cat][0]:
            missing.append((mod, lines[0], val, cat))
            disp, rel, why = 'UNREVIEWED', '', ''
        else:
            disp, rel, why = DISPOSITION[cat], '', ''  # category justification: CATEGORIES
        out.append(dict(module=mod, type=typ, value=val, category=cat, count=len(lines),
                        lines=' '.join(map(str, sorted(set(lines)))), disposition=disp,
                        related_setting=rel, justification=why))
    return out, missing


def render(out):
    import io
    buf = io.StringIO()
    w = csv.DictWriter(buf, fieldnames=FIELDS, lineterminator='\n')
    w.writeheader()
    w.writerows(out)
    return buf.getvalue()


NUMERIC = HERE / 'literal_audit_numeric.csv'
# value-1 literals outside the 0/+-1 rule that the numeric audit classifies
NUMERIC_CAPACITY = (
    ('asha_manager/bluetooth/backend/dbus.py', 'q = queue.Queue(maxsize=1)'),
    ('asha_manager/bluetooth/gatt_readback.py', "self._executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix='gtk-readback')"),
    ('asha_manager/bluetooth/manual_gatt.py', "self._executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix='gtk-gatt')"),
)


def numeric_scan():
    """[(module, line, value, source)] for the numeric audit (values unsigned, as in the CSV)."""
    out = []
    for p in sorted(PKG.rglob('*.py')):
        if 'tests' in p.parts or 'config' in p.parts:
            continue
        rel = str(p.relative_to(ROOT))
        src = p.read_text()
        lines = src.splitlines()
        tree = ast.parse(src)
        neg = {id(n.operand) for n in ast.walk(tree)
               if isinstance(n, ast.UnaryOp) and isinstance(n.op, ast.USub) and isinstance(n.operand, ast.Constant)}
        for n in ast.walk(tree):
            if isinstance(n, ast.Constant) and type(n.value) in (int, float):
                v = -n.value if id(n) in neg else n.value
                if v in (0, 1, -1):
                    continue
                out.append((rel, n.lineno, repr(n.value), lines[n.lineno - 1].strip()))
        for mod, source in NUMERIC_CAPACITY:
            if mod == rel:
                for i, text in enumerate(lines, 1):
                    if text.strip() == source:
                        out.append((rel, i, '1', source))
    return out


def numeric_problems():
    with open(NUMERIC, newline='') as fh:
        rows = list(csv.DictReader(fh))
    have = collections.Counter((r['module'], r['line'], r['value'], r['source']) for r in rows)
    want = collections.Counter((m, str(l), v, s) for m, l, v, s in numeric_scan())
    problems = []
    if have != want:
        problems.append(f'literal_audit_numeric.csv out of date: missing {list(want - have)[:3]}, '
                        f'extra {list(have - want)[:3]}')
    bad = [r for r in rows if not r['category'] or not r['reason']]
    if bad:
        problems.append(f'{len(bad)} numeric rows without category/reason')
    return problems


RESIDUAL = HERE / 'literal_audit_residual.csv'
DEFINITION_MODULES = ('asha_manager/config/defaults.py', 'asha_manager/config/schema.py')
# Every numeric, bytes and Ellipsis constant not in the numeric
# audit: 0/+-1 outside config/, all numbers inside config/, bytes, '...'.
# (module suffix or '', role prefix, value or None) -> (disposition, reason); first match wins.
RESIDUAL_RULES = (
    ('', 'bytes', None, ('4-structural', 'wake-pipe byte or line terminator')),
    ('', 'ellipsis', None, ('4-structural', 'Ellipsis in a variadic tuple[...] annotation')),
    ('bluetooth/rfkill.py', '', None, ('3-protocol-abi-invariant', 'Linux rfkill event struct/opcode ABI')),
    ('', 'kw:variant_level@', None, ('3-protocol-abi-invariant', 'D-Bus variant nesting level of a property value')),
    ('', 'call:kill', None, ('3-protocol-abi-invariant', 'POSIX signal 0: process-existence probe')),
    ('', 'call:_signal_target', None, ('3-protocol-abi-invariant', 'POSIX signal 0: process-existence probe')),
    ('bluetooth/startup.py', 'container', 0, ('3-protocol-abi-invariant', 'systemctl exit status 0 = success')),
    ('', 'kw:ttl@', 0, ('5-intentionally-fixed', 'ttl=0: a state-changing or fresh-state command result is never cached')),
    ('bluetooth/gatt_readback.py', 'kw:repetition@report', 1, ('4-structural', 'a readback is reported as a single repetition')),
    ('', 'kw:dur@_log', None, ('6-diagnostic', 'duration field of a diagnostic log record')),
    ('', 'ifexp', 1, ('4-structural', 'divisor guard for the per-try timeout; nonpositive counts keep empty-loop behaviour')),
    ('gui/gtk_manager.py', 'container', None, ('7-presentation', 'GTK constraint multiplier/constant identity (1.0 x attr + 0.0)')),
    ('config/loader.py', 'kw:batch_per_call_timeout_resolved@', None, ('4-structural', 'preflight placeholder for a sampled wrapper; the schema validates BATCH_PER_CALL_TIMEOUT')),
    ('config/defaults.py', '', None, ('1-setting-definition', 'registered default value')),
    ('config/schema.py', '', None, ('1-setting-definition', 'schema type/bound of a registered key')),
    ('config/settings/', 'index/slice', None, ('4-structural', 'sequence index or slice bound')),
    ('config/settings/', 'call:int', 8, ('4-structural', 'octal base for permission text')),
    ('config/settings/', '', None, ('1-setting-definition', 'settings-owner validation bound or default; agreement with CONFIG_SCHEMA is probed by test_residual_hardcoded')),
    ('config/catalog.py', '', None, ('1-setting-definition', 'catalog/alias-map bound or cache size; the catalog is probed against CONFIG_SCHEMA by test_residual_hardcoded')),
    ('', '', None, ('4-structural', 'index, counter, comparison, identity, initial state or sentinel value')),
)


def _role(node, parent):
    par = parent.get(node)
    gp = parent.get(par)
    if isinstance(par, (ast.Subscript, ast.Slice)):
        return 'index/slice'
    if isinstance(par, ast.AugAssign):
        return 'counter'
    if isinstance(par, ast.Compare):
        return 'compare'
    if isinstance(par, ast.BinOp):
        return 'arithmetic'
    if isinstance(par, ast.Call):
        return 'call:' + (call_name(par) or '')
    if isinstance(par, ast.keyword) and isinstance(gp, ast.Call):
        return f'kw:{par.arg}@{call_name(gp) or ""}'
    for kind, name in ((ast.Return, 'return'), ((ast.Assign, ast.AnnAssign), 'assign'), (ast.arguments, 'param-default'),
                       ((ast.Tuple, ast.List, ast.Set, ast.Dict), 'container'), (ast.IfExp, 'ifexp')):
        if isinstance(par, kind):
            return name
    return 'other'


def residual_scan():
    """[(module, line, role, value_repr, disposition, reason)] for constants no other audit covers."""
    capacity = {(m, s) for m, s in NUMERIC_CAPACITY}
    out = []
    for p in sorted(PKG.rglob('*.py')):
        if 'tests' in p.parts:
            continue
        rel = str(p.relative_to(ROOT))
        src = p.read_text()
        lines = src.splitlines()
        tree = ast.parse(src)
        parent = {c: n for n in ast.walk(tree) for c in ast.iter_child_nodes(n)}
        for n in ast.walk(tree):
            if not isinstance(n, ast.Constant) or type(n.value) in (str, bool, type(None)):
                continue
            node = parent[n] if isinstance(parent.get(n), ast.UnaryOp) else n
            value = n.value
            if type(value) in (int, float):
                if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
                    value = -value
                if 'config' not in p.parts and value not in (0, 1, -1):
                    continue
                if (rel, lines[n.lineno - 1].strip()) in capacity:
                    continue
                role = _role(node, parent)
            else:
                role = 'bytes' if isinstance(value, bytes) else 'ellipsis'
            for mod, prefix, val, verdict in RESIDUAL_RULES:
                if (rel.endswith(mod) or (mod.endswith('/') and ('/' + mod) in ('/' + rel))) and role.startswith(prefix) and (val is None or (type(value) in (int, float) and value == val)):
                    break
            out.append((rel, n.lineno, role, repr(value), *verdict))
    out.sort()
    return out


def render_residual(rows):
    import io
    buf = io.StringIO()
    w = csv.writer(buf, lineterminator='\n')
    w.writerow(['module', 'line', 'role', 'value', 'disposition', 'reason'])
    w.writerows(rows)
    return buf.getvalue()


def main(argv):
    rows = scan()
    out, missing = aggregate(rows)
    text = render(out)
    review_keys = {(r['module'], r['type'], r['value']) for r in load_review().values()}
    live_keys = {(m, t, repr(v)) for m, _, _, t, v, _ in rows}
    stale_review = sorted(review_keys - live_keys)
    residual = render_residual(residual_scan())
    if '--write' in argv:
        OUT.write_text(text)
        RESIDUAL.write_text(residual)
    if '--summary' in argv or len(argv) == 0:
        cnt = collections.Counter(r[5] for r in rows)
        for k, v in cnt.most_common():
            print(f'{v:6d} {k}')
        disp = collections.Counter()
        for r in out:
            disp[r['disposition']] += int(r['count'])
        print(dict(sorted(disp.items())))
    problems = []
    if missing:
        problems.append(f'{len(missing)} review-category literals without a disposition, e.g. {missing[:3]}')
    if stale_review:
        problems.append(f'{len(stale_review)} review entries no longer in the code, e.g. {stale_review[:3]}')
    if '--check' in argv and (not OUT.exists() or OUT.read_text() != text):
        problems.append('literal_audit_strings.csv is stale; run --write')
    if '--check' in argv:
        problems += numeric_problems()
        if not RESIDUAL.exists() or RESIDUAL.read_text() != residual:
            problems.append('literal_audit_residual.csv is stale; run --write')
    for p in problems:
        print('PROBLEM:', p)
    return 1 if problems and ('--check' in argv or '--write' in argv) else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))

