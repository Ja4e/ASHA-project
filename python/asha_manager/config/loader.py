import copy
import json
import os
import random
import re
from typing import Any

# Precompiled patterns for ConfigValue parsing (hot path: one ConfigValue per
# get_cv read, hundreds during validation).
_RANGE_RE = re.compile(r"^\s*(-?\d+(?:\.\d+)?)\s*-\s*(-?\d+(?:\.\d+)?)\s*$")
_INT_RE = re.compile(r"[+-]?\d+\Z")


class ConfigValue:
    __slots__ = ("_int_mode", "mode", "rand_choices", "rand_max", "rand_min", "static_val")

    def __init__(self, raw: Any):
        self.mode = "static"
        self.static_val = None
        self.rand_min = None
        self.rand_max = None
        self.rand_choices = None
        self._int_mode = False
        self._parse(raw)

    @staticmethod
    def _number_or_text(value: str):
        # Preserve exact integer choices; exponent notation is floating point,
        # not a string or an integer range rounded/truncated to zero.
        try:
            return int(value)
        except ValueError:
            try:
                return float(value)
            except ValueError:
                return value

    def _parse(self, raw: Any):
        if raw is None:
            return
        if isinstance(raw, str) and raw.startswith("random:"):
            self.mode = "random"
            spec = raw[7:].strip()
            if spec.startswith("[") and spec.endswith("]"):
                inner = spec[1:-1]
                parts = [p.strip() for p in inner.split(",") if p.strip()]
                parsed = []
                for p in parts:
                    parsed.append(self._number_or_text(p))
                self.rand_choices = parsed
            else:
                m = _RANGE_RE.match(spec)
                if m:
                    p0, p1 = m.group(1), m.group(2)
                    self.rand_min = float(p0)
                    self.rand_max = float(p1)
                    self._int_mode = all(_INT_RE.match(p) for p in (p0, p1))
                else:
                    parts = spec.split(",")
                    if len(parts) == 2:
                        p0, p1 = parts[0].strip(), parts[1].strip()
                        try:
                            self.rand_min = float(p0)
                            self.rand_max = float(p1)
                        except ValueError as exc:
                            raise ValueError(f"Invalid random range: {spec}") from exc
                        self._int_mode = all(_INT_RE.match(p) for p in (p0, p1))
                    else:
                        raise ValueError(f"Invalid random range: {spec}")
        elif isinstance(raw, str) and raw.startswith("static:"):
            self.mode = "static"
            self.static_val = raw[7:].strip()
            self.static_val = self._number_or_text(self.static_val)
        else:
            self.mode = "static"
            if isinstance(raw, str):
                self.static_val = self._number_or_text(raw)
            else:
                self.static_val = raw

    def get(self) -> Any:
        if self.mode == "static":
            return self.static_val
        if self.rand_choices is not None:
            if not self.rand_choices:
                raise ValueError("Empty random choice list")
            return random.choice(self.rand_choices)
        if self.rand_min is not None and self.rand_max is not None:
            if self._int_mode:
                return random.randint(int(self.rand_min), int(self.rand_max))
            return random.uniform(self.rand_min, self.rand_max)
        return self.static_val


_PROFILE_EXCLUDED = frozenset({
    'APP.CONFIG_PATH', 'APP.CONFIG_ENCODING',
    'HARDWARE_PROFILES.ENABLED', 'HARDWARE_PROFILES.CONFIG_PATH',
    'HARDWARE_PROFILES.CACHE_ENABLED', 'HARDWARE_PROFILES.CACHE_PATH',
})


def profile_excluded(key: str) -> bool:
    """Settings a hardware profile may never supply: they decide where and how the
    configuration sources themselves are read (the ENV namespace, the config file,
    the profile file), so a profile selected by them cannot also set them."""
    return key in _PROFILE_EXCLUDED or key.startswith('ENV.')


class ConfigLoader:
    def __init__(
        self,
        cli_args: dict,
        env_prefix: str | None = None,
        file_data: dict | None = None,
        profile_data: dict | None = None,
    ):
        from .settings import EnvironmentNamespaceSettings, DeviceListEnvironmentSettings
        self._cli = cli_args
        self._file_data = file_data if file_data is not None else {}
        # Hardware-profile tier: consulted only after ENV, CLI and the user's JSON found
        # nothing for a key, so it can never override an explicit user value, and only
        # ahead of the registry defaults. Kept apart from file_data so a value's source
        # is never inferred by comparing it with its default.
        self._profile_data = profile_data if profile_data is not None else {}
        # Unresolved (None) until below: ENV.PREFIX and ENV.CLI_OVER_ENV itself
        # are looked up with the existing ENV > CLI order.
        self._cli_over_env = None
        # Reuse the normal ENV > CLI > JSON lookup for the bootstrap setting.
        # Its anchor is fixed; CUSTOM_ENV_PREFIX cannot recursively rename it.
        self._namespace = (EnvironmentNamespaceSettings() if env_prefix is None
                           else EnvironmentNamespaceSettings(env_prefix))
        self._prefix_resolved = False
        raw = self.get_raw('ENV.PREFIX')
        if raw is not None:
            self._namespace = EnvironmentNamespaceSettings(raw)
        self._prefix_resolved = True
        self._cli_over_env = self._resolve_cli_over_env()
        self._device_list_environment = DeviceListEnvironmentSettings.from_loader(self)

    def _resolve_cli_over_env(self):
        """ENV.CLI_OVER_ENV, captured once with the fixed ENV > CLI > JSON order: a
        setting cannot select its own precedence. An invalid value keeps that order;
        ConfigValidator reports it like any other boolean."""
        from .defaults import DEFAULTS
        raw = self.get_raw('ENV.CLI_OVER_ENV')
        if raw is None:
            return DEFAULTS['ENV']['CLI_OVER_ENV']
        return ConfigResolver._coerce(raw, bool) is True

    def get_raw(
        self, key: str, cli_key: str | None = None, env_key: str | None = None
    ) -> Any:
        from .catalog import CLI_ALIASES, FILE_ALIASES
        from .defaults import DEFAULTS
        from .keymap import registered_id, spellings
        # Either spelling (registered id or canonical hierarchical name) addresses the same setting.
        key = registered_id(key)
        if key == 'ENV.PREFIX' and self._prefix_resolved:
            return self._namespace.prefix
        captured_names = getattr(self, '_device_list_environment', None)
        if captured_names is not None:
            for field, selector in captured_names.CONFIG_KEYS.items():
                if key == selector:
                    return getattr(captured_names, field)
        # SCAN.ON_CMD is the retained alternate name of the existing scan
        # command. Resolve both names at each tier, never let file beat ENV.
        # Every spelling of the setting, canonical hierarchical name first (it wins within each tier),
        # then the registered id and its pre-existing alias spellings in their historical order.
        source_keys = spellings(key)
        extra_env = ()
        if key == 'DELAY.CONNECTION_SECONDS' and env_key is None:
            env_key = self.get_raw('ENV.DELAY_SECONDS_KEY') or DEFAULTS['ENV']['DELAY_SECONDS_KEY']
            if env_key == DEFAULTS['ENV']['DELAY_SECONDS_KEY']:
                # The configured absolute name is still the default one: the canonical hierarchical ENV
                # name is accepted as well. A custom absolute name keeps replacing every derived name.
                extra_env = (self._namespace.canonical_name(source_keys[0]),)
        # The one CLI-vs-ENV decision (ENV.CLI_OVER_ENV). Neither tier ever
        # yields None for a present value, so None means "not supplied here".
        # The option itself keeps ENV > CLI, so its resolved value is the one in effect.
        env_value = self._env_raw(key, source_keys, env_key, extra_env)
        cli_value = self._cli_raw(key, source_keys, cli_key, CLI_ALIASES)
        cli_first = self._cli_over_env and key != 'ENV.CLI_OVER_ENV'
        first, second = (cli_value, env_value) if cli_first else (env_value, cli_value)
        if first is not None:
            return first
        if second is not None:
            return second
        found = self._lookup_tier(self._file_data, source_keys, FILE_ALIASES)
        if found is not None or not self._profile_data or profile_excluded(key):
            return found
        return self._lookup_tier(self._profile_data, source_keys, FILE_ALIASES)

    @staticmethod
    def _lookup_tier(data, source_keys, file_aliases):
        for source in source_keys:
            for file_key in (file_aliases.get(source), source):
                if file_key is None:
                    continue
                val = data
                for part in file_key.split('.'):
                    if not isinstance(val, dict) or part not in val:
                        val = None
                        break
                    val = val[part]
                if val is not None:
                    return val
        return None

    def _env_raw(self, key, source_keys, env_key, extra_names=()):
        for name in extra_names:      # canonical ENV name first (see get_raw: only for a default absolute key)
            if name in os.environ:
                return os.environ[name]
        for source in source_keys:
            env_k = env_key if env_key is not None else self._namespace.canonical_name(source)
            if isinstance(env_k, str) and env_k in os.environ:
                return os.environ[env_k]
        # Canonical ENV wins over the selected compatibility name, including
        # an explicit empty list. Explicit caller env_key retains its old API.
        names = getattr(self, '_device_list_environment', None)
        if env_key is None and names is not None and key in names.DEVICE_KEYS:
            selected = getattr(names, names.DEVICE_KEYS[key])
            if selected in os.environ:
                return os.environ[selected]
        return None

    def _cli_raw(self, key, source_keys, cli_key, cli_aliases):
        for source in source_keys:
            ck = (cli_key if source == key else None) or cli_aliases.get(source, source.lower().replace('.', '_'))
            canonical = source.lower().replace('.', '_')
            for dest in (ck, canonical):
                if self._cli.get(dest) is not None:
                    return self._cli[dest]
        return None

    def get_environment(self, name: str):
        """Explicit compatibility-name lookup, only during settings capture."""
        return os.environ.get(name)

    def spelling_conflicts(self) -> list[str]:
        """Warnings for settings supplied under two spellings with DIFFERENT values in the ENV or CLI tier.

        Resolution is deterministic and unchanged by this check: within a tier the canonical hierarchical
        name wins over the registered id and its older aliases (keymap.spellings order). JSON-file
        conflicts are reported by ``ConfigValidator.file_diagnostics``.
        """
        from .catalog import CLI_ALIASES, configuration_options
        from .keymap import spellings
        warnings = []
        for option in configuration_options():
            if option.key == 'ENV.PREFIX':
                continue
            names = spellings(option.key)
            if len(names) < 2:
                continue
            env_values = [(self._namespace.canonical_name(s), os.environ[self._namespace.canonical_name(s)])
                          for s in names if self._namespace.canonical_name(s) in os.environ]
            cli_values = []
            for s in names:
                for dest in (CLI_ALIASES.get(s, s.lower().replace('.', '_')), s.lower().replace('.', '_')):
                    if self._cli.get(dest) is not None and all(dest != d for d, _ in cli_values):
                        cli_values.append((dest, self._cli[dest]))
            for tier, found in (('ENV', env_values), ('CLI', cli_values)):
                if len({str(v) for _, v in found}) > 1:
                    (win_name, win_value), rest = found[0], found[1:]
                    losers = ', '.join(f'{n}={v!r}' for n, v in rest if str(v) != str(win_value))
                    warnings.append(f'{tier} {win_name}={win_value!r} conflicts with {losers}; '
                                    f'canonical {option.canonical_key} wins within the {tier} tier')
        return warnings


# Sentinel for "coercion genuinely failed" (distinct from None, which is a legitimate value)
_COERCE_FAILED = object()


def _independent(value):
    """A caller-owned copy of a list/dict value; scalars are returned unchanged.

    Resolved lists and dicts were otherwise the registry DEFAULTS objects, the
    loaded JSON data or a session-overlay value, so a consumer that changed the
    result in place silently changed every later resolution of that key.
    """
    if isinstance(value, list):
        # Fast path: flat scalar lists (command argv, device names) need only
        # a shallow copy. Only nested structures fall back to deepcopy to
        # preserve isolation of inner lists/dicts (e.g. BT.INIT_COMMANDS).
        for item in value:
            if isinstance(item, (list, dict)):
                return copy.deepcopy(value)
        return list(value)
    if isinstance(value, dict):
        for item in value.values():
            if isinstance(item, (list, dict)):
                return copy.deepcopy(value)
        return dict(value)
    return value


class ConfigResolver:
    __slots__ = ("_defaults", "_loader")

    def __init__(self, loader: ConfigLoader, defaults: dict[str, Any]):
        self._loader = loader
        self._defaults = defaults

    @property
    def hardware_profile(self):
        """The hardware-profile resolution recorded by Bootstrap, or None when profiles were off."""
        return getattr(self._loader, 'hardware_profile', None)

    def get(self, key: str, type_hint=str, default=None, cli_key: str | None = None, env_key: str | None = None) -> Any:
        from .keymap import registered_id
        key = registered_id(key)
        raw = self._loader.get_raw(key, cli_key=cli_key, env_key=env_key)
        if raw is None:
            from .catalog import configuration_source_keys
            raw = self._nested_get(self._defaults, configuration_source_keys(key)[0])
            if raw is None:
                raw = default
        result = self._coerce_key(key, raw, type_hint)
        if result is _COERCE_FAILED:
            return _independent(default)
        return _independent(result)

    @classmethod
    def _coerce_key(cls, key, raw, type_hint):
        from .keymap import registered_id
        key = registered_id(key)
        # Count/preview settings must not silently truncate fractional input.
        if type_hint is int and key in ('APP.CONNECT_MAX_RETRIES', 'APP.CONNECT_RAW_SNIPPET_CHARS', 'APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD', 'APP.CONNECT_FAILURE_HISTORY_MAX', 'APP.AUDIO_START_POOL_SIZE', 'APP.POST_CONNECT_POOL_SIZE', 'APP.AUDIO_START_MIN_PRIMARY', 'APP.AUDIO_START_MIN_SECONDARY', 'GTK.WINDOW_WIDTH', 'GTK.WINDOW_HEIGHT', 'GTK.MARGIN', 'GTK.LATENCY_MIN', 'GTK.LATENCY_MAX', 'GTK.LAYOUT_SPACING', 'GTK.GATT_VOLUME_ENTRY_MAX_LEN', 'APP.MAX_CONCURRENT_CONNECT_ATTEMPTS', 'APP.RECONNECT_POOL_MAX_WORKERS', 'APP.ASHA_MONITOR_READ_BUF_SIZE', 'APP.MAX_DEVICES', 'APP.SECONDARY_MAX_CONNECTIONS', 'APP.SECONDARY_SINGLE_DEVICE_MAX', 'APP.EXIT_CODE_LOCK_FAILED', 'APP.EXIT_CODE_SUCCESS', 'APP.EXIT_CODE_STARTUP_FAILED', 'APP.EXIT_CODE_FORCED_SHUTDOWN', 'APP.EXIT_CODE_NO_DEVICES', 'PP.BUF_SIZE', 'PP.MAX_LINES', 'PP.DRAIN_MAX_LINES', 'PP.READ_BUF_SIZE', 'BTP.MAX_WORKERS', 'BTP.CIRCUIT_THRESHOLD', 'CMD.CACHE_MAX_SIZE', 'LOG.CMD_ERROR_PREVIEW_CHARS', 'APP.PARSER_MAX_BUF_SIZE', 'ASHA.KILL_RETRY_COUNT', 'MONITOR.LOSS_CONFIRMATION_CHECKS', 'PL.THRESHOLD', 'PL.STEP', 'PL.MAX_LATENCY', 'PL.HISTORY_SIZE', 'PL.SPIKE_COUNT', 'PL.RECONNECT_LOSS_COUNT', 'APP.CONNECT_WORKER_POOL_SIZE', 'APP.SCANNER_MAX_PROCESSED_SIZE', 'APP.SCANNER_READ_BUF_SIZE', 'SCAN.MAX_LINE_CHARS', 'RECONN.SECONDARY_MAX_ATTEMPTS', 'RECONN.SECONDARY_RETRY_ATTEMPTS', 'ASHA_CONTROL.OPCODE_START', 'ASHA_CONTROL.OPCODE_STOP', 'ASHA_CONTROL.VOLUME_BASE', 'FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS', 'ASHA.VOLUME_BYTE_BASE', 'ASHA.VOLUME_BYTE_SIGN_BOUNDARY', 'ASHA.VOLUME_BYTE_MODULUS'):
            try:
                return int(str(raw))
            except (ValueError, TypeError):
                return _COERCE_FAILED
        # Preserve historical coercions elsewhere, but not integer precision loss
        # at the platform read-count boundary. Session overlays use this too.
        if type_hint is int and key == 'ASHA.READ_BUF_SIZE':
            try:
                return int(str(raw))
            except (ValueError, TypeError):
                pass
        return cls._coerce(raw, type_hint)

    def get_raw(self, key: str, cli_key: str | None = None, env_key: str | None = None) -> Any:
        """Return the resolved raw value before coercion, respecting env/CLI/file/default precedence."""
        return self._loader.get_raw(key, cli_key=cli_key, env_key=env_key)

    def get_environment(self, name: str):
        return self._loader.get_environment(name)

    def get_cv(
        self, key: str, type_hint=str, default=None, cli_key: str | None = None, env_key: str | None = None
    ) -> ConfigValue:
        return ConfigValue(self.get(key, type_hint, default, cli_key=cli_key, env_key=env_key))

    def _nested_get(self, d: dict, dotted_key: str):
        parts = dotted_key.split(".")
        for p in parts:
            if isinstance(d, dict) and p in d:
                d = d[p]
            else:
                return None
        return d

    @staticmethod
    def _coerce(val, type_hint):
        if val is None:
            return None
        if type_hint is bool:
            if isinstance(val, bool):
                return val
            if isinstance(val, (int, float)) and not isinstance(val, bool):
                return bool(val)
            if isinstance(val, str):
                lowered = val.lower()
                if lowered in ("true", "1", "yes", "on"):
                    return True
                if lowered in ("false", "0", "no", "off"):
                    return False
                return _COERCE_FAILED
            return _COERCE_FAILED
        if type_hint is int:
            # Fast path for the common case (already int); avoids str() +
            # float() double conversion per int key.
            if type(val) is int:
                return val
            if isinstance(val, float) and val.is_integer():
                return int(val)
            try:
                return int(float(str(val)))
            except Exception:
                return _COERCE_FAILED
        if type_hint is float:
            if type(val) is float:
                return val
            if type(val) is int:
                try:
                    return float(val)
                except OverflowError:
                    pass    # beyond float range: the string path below gives inf, as before
            try:
                return float(str(val))
            except Exception:
                return _COERCE_FAILED
        if type_hint is list:
            if isinstance(val, list):
                return val
            if isinstance(val, str):
                if val.lstrip().startswith('['):
                    try:
                        result = json.loads(val)
                        return result if isinstance(result, list) else _COERCE_FAILED
                    except (ValueError, TypeError):
                        return _COERCE_FAILED
                return [p.strip() for p in val.split(",") if p.strip()]
            return [val]
        if type_hint is dict:
            if isinstance(val, dict):
                return val
            if isinstance(val, str):
                try:
                    result = json.loads(val)
                    return result if isinstance(result, dict) else _COERCE_FAILED
                except (ValueError, TypeError):
                    return _COERCE_FAILED
            return _COERCE_FAILED
        return val


class ConfigValidator:
    _MISSING = object()

    @staticmethod
    def file_diagnostics(data):
        """Structural errors and non-fatal unknown/conflicting-key warnings."""
        from .catalog import configuration_options, FILE_ALIASES, CONFIG_COMPATIBILITY_KEYS
        from .keymap import CANONICAL_BY_ID, registered_id
        keys = ({o.key for o in configuration_options()} | set(FILE_ALIASES.values())
                | set(CANONICAL_BY_ID.values()))
        errors, warnings = [], []
        if not isinstance(data, dict):
            return [f"config root: {data!r} ({type(data).__name__}); expected object"], warnings
        prefixes = {'.'.join(k.split('.')[:i]) for k in keys for i in range(1, len(k.split('.')))}
        def walk(obj, prefix=''):
            for name, value in obj.items():
                key = f"{prefix}.{name}" if prefix else name
                if key in keys:
                    continue
                if key in prefixes:
                    if not isinstance(value, dict):
                        errors.append(f"{key}: {value!r} ({type(value).__name__}); expected section object")
                    else:
                        walk(value, key)
                else:
                    warnings.append(f"{key}: {value!r} ({type(value).__name__}); unknown setting (ignored)")
        walk(data)
        def lookup(key):
            node = data
            for part in key.split('.'):
                if not isinstance(node, dict) or part not in node:
                    return ConfigValidator._MISSING
                node = node[part]
            return node
        for canonical, alias in FILE_ALIASES.items():
            x, y = lookup(canonical), lookup(alias)
            if x is not ConfigValidator._MISSING and y is not ConfigValidator._MISSING and x != y:
                warnings.append(f"{canonical}={x!r} conflicts with {alias}={y!r}; compatibility alias {alias} wins within JSON")
        for alias, canonical in CONFIG_COMPATIBILITY_KEYS.items():
            x, y = lookup(canonical), lookup(alias)
            if (x is not ConfigValidator._MISSING and y is not ConfigValidator._MISSING
                    and x is not None and y is not None and x != y):
                warnings.append(f'{canonical}={x!r} conflicts with {alias}={y!r}; canonical {canonical} wins within JSON')
        # Hierarchical canonical names: when one setting is spelled both ways in the file, the canonical
        # hierarchical path wins over every older spelling (registered id, historical GATT spelling).
        legacy_in_use = []
        for rid, canon in CANONICAL_BY_ID.items():
            if rid == canon:
                continue
            new_value = lookup(canon)
            older = [rid] + ([FILE_ALIASES[rid]] if rid in FILE_ALIASES else [])
            for spelling in older:
                old_value = lookup(spelling)
                if old_value is ConfigValidator._MISSING:
                    continue
                legacy_in_use.append((spelling, canon))
                if new_value is not ConfigValidator._MISSING and new_value != old_value:
                    warnings.append(f'{canon}={new_value!r} conflicts with legacy {spelling}={old_value!r}; '
                                    f'canonical {canon} wins within JSON')
        if legacy_in_use:
            shown = ', '.join(f'{old} -> {new}' for old, new in legacy_in_use[:8])
            more = f' (+{len(legacy_in_use) - 8} more)' if len(legacy_in_use) > 8 else ''
            warnings.append(f'{len(legacy_in_use)} setting(s) use legacy names that are still accepted; '
                            f'canonical names: {shown}{more}')
        return errors, warnings

    @staticmethod
    def validate(resolver: ConfigResolver, schema: dict[str, dict], _precomputed_diagnostics=None) -> list[str]:
        base = getattr(resolver, '_resolver', resolver)
        if _precomputed_diagnostics is not None:
            errors, _ = _precomputed_diagnostics
            # Copy to avoid mutating the caller's cached lists.
            errors = list(errors)
        else:
            errors, _ = ConfigValidator.file_diagnostics(base._loader._file_data)
        for key, rule in schema.items():
            ConfigValidator._validate_key(resolver, base, key, rule, errors)
        # Profile stages run in this fixed order: later profiles skip keys that
        # the schema loop or an earlier profile already reported.
        ConfigValidator._validate_application_profiles(resolver, schema, errors)
        ConfigValidator._validate_bluetoothctl_profiles(resolver, schema, errors)
        ConfigValidator._validate_gatt_audio_profiles(resolver, schema, errors)
        ConfigValidator._validate_runtime_profiles(resolver, schema, errors)
        ConfigValidator._validate_asha_process_profiles(resolver, schema, errors)
        ConfigValidator._validate_connection_attempt_profiles(resolver, schema, errors)
        ConfigValidator._validate_connection_session_profiles(resolver, schema, errors)
        ConfigValidator._validate_logging_and_lock_profiles(resolver, schema, errors)
        ConfigValidator._validate_device_discovery_profiles(resolver, schema, errors)
        ConfigValidator._validate_monitoring_profiles(resolver, schema, errors)
        ConfigValidator._validate_dbus_export_profiles(resolver, schema, errors)
        ConfigValidator._validate_dbus_budget_profiles(resolver, schema, errors)
        ConfigValidator._validate_dbus_diagnostic_profiles(resolver, schema, errors)
        ConfigValidator._validate_cross_setting_rules(resolver, schema, errors)
        # Reporting boundary: append the canonical hierarchical name(s) behind each registered id.
        from .keymap import rewrite_message
        return [rewrite_message(message) for message in errors]

    @staticmethod
    def validate_keys(resolver: ConfigResolver, schema: dict[str, dict], keys) -> list[str]:
        """Schema errors for just ``keys`` (registered ids), without the cross-setting rules."""
        base = getattr(resolver, '_resolver', resolver)
        errors: list[str] = []
        for key in keys:
            if key in schema:
                ConfigValidator._validate_key(resolver, base, key, schema[key], errors)
        from .keymap import rewrite_message
        return [rewrite_message(message) for message in errors]

    @staticmethod
    def _validate_key(resolver: ConfigResolver, base: ConfigResolver, key: str, rule: dict,
                      errors: list[str]) -> None:
        """Apply one schema rule to the effective (source-resolved or default) value of key."""
        hint = rule.get('type', str)
        source_options = {}
        if rule.get('env_key_setting'):
            selected = resolver.get(rule['env_key_setting'], str, None)
            if isinstance(selected, str) and selected:
                source_options['env_key'] = selected
        raw = resolver.get_raw(key, cli_key=rule.get('cli_key'), **source_options)
        effective = raw if raw is not None else base._nested_get(base._defaults, key)

        def fail(reason):
            errors.append(f"{key}: {effective!r} ({type(effective).__name__}); {reason}")
        wrapped = isinstance(effective, str) and effective.startswith(('random:', 'static:'))
        if wrapped:
            values = ConfigValidator._wrapper_values(effective, rule, fail)
        else:
            values = ConfigValidator._plain_values(resolver, key, rule, hint, effective, source_options, fail)
        if values is not None:
            ConfigValidator._check_domain(values, rule, hint, wrapped, fail)

    @staticmethod
    def _wrapper_values(effective: str, rule: dict, fail) -> list | None:
        """Endpoints/choices of a random:/static: wrapper; None after a failure (key done)."""
        if not rule.get('allow_random', False):
            fail('random:/static: syntax is not supported by this consumer')
            return None
        try:
            cv = ConfigValue(effective)
            if cv.rand_choices is not None:
                values = cv.rand_choices
                if not values:
                    raise ValueError('empty random choice list')
            elif cv.mode == 'random':
                values = [cv.rand_min, cv.rand_max]
                if cv.rand_min > cv.rand_max:
                    raise ValueError('range minimum exceeds maximum')
            else:
                values = [cv.static_val]
        except (TypeError, ValueError) as exc:
            fail(f'invalid wrapper: {exc}')
            return None
        return values

    @staticmethod
    def _plain_values(resolver: ConfigResolver, key: str, rule: dict, hint, effective, source_options: dict,
                      fail) -> list | None:
        """The coerced value of an unwrapped setting for the domain check; None ends the key.

        None is returned for an absent optional value, after a failure that stops
        this key, and after a final list rule; checks run in the original order.
        """
        if effective is None and not rule.get('required'):
            return None
        val = ConfigValidator._coerced_value(resolver, key, rule, hint, effective, source_options, fail)
        if val is ConfigValidator._MISSING:
            return None
        if hint is list and not ConfigValidator._check_list_items(rule, val, fail):
            return None
        if not ConfigValidator._check_value_rules(key, rule, val, fail):
            return None
        if rule.get('numeric_value'):
            if val == '' and rule.get('allow_empty'):
                return None
            try:
                val = float(val)
            except (ValueError, TypeError):
                fail('expected numeric timing value')
                return None
        return [val]

    @staticmethod
    def _coerced_value(resolver: ConfigResolver, key: str, rule: dict, hint, effective, source_options: dict, fail):
        """Shape check and typed resolution; ConfigValidator._MISSING after a failure."""
        if hint is str and not isinstance(effective, str) and not (rule.get('numeric_value') and not rule.get('requires_string') and isinstance(effective, (int, float))):
            fail('expected string')
            return ConfigValidator._MISSING
        if hint is list and not isinstance(effective, (str, list)):
            fail('expected list or comma-separated/JSON list string')
            return ConfigValidator._MISSING
        val = resolver.get(key, hint, ConfigValidator._MISSING, cli_key=rule.get('cli_key'), **source_options)
        if val is ConfigValidator._MISSING:
            fail(f'expected {hint.__name__}; coercion failed')
            return ConfigValidator._MISSING
        if hint in (list, dict) and not isinstance(val, hint):
            fail(f'expected {hint.__name__}')
            return ConfigValidator._MISSING
        return val

    @staticmethod
    def _check_list_items(rule: dict, val: list, fail) -> bool:
        """List item rules; False ends the key (a command-matrix, trace-token or integer rule is final)."""
        if rule.get('command_matrix'):
            if any(not isinstance(cmd, list) or not cmd or
                   any(not isinstance(arg, str) for arg in cmd) for cmd in val):
                fail('expected list of nonempty command lists containing strings')
            return False
        if rule.get('trace_tokens'):
            if any(not isinstance(item, (str, int, float, bool, type(None))) for item in val):
                fail('expected scalar trace tokens, not nested lists or objects')
            return False
        if rule.get('int_items'):
            # Integer lists (e.g. accepted exit statuses).
            low, high = rule['int_items']
            if any(type(item) is not int or not low <= item <= high for item in val):
                fail(f'expected list of integers {low}..{high}')
            return False
        if any(not isinstance(item, str) for item in val):
            fail('expected list of strings; command arguments/names cannot be objects or numbers')
            return False
        return True

    @staticmethod
    def _check_value_rules(key: str, rule: dict, val, fail) -> bool:
        """Environment-prefix, executable/argv/command, regex and UUID-format rules.

        False ends the key after a failed prefix/executable/argv/command rule; a
        failed regex or UUID format is recorded and checking continues.
        """
        if rule.get('environment_prefix'):
            from .settings import EnvironmentNamespaceSettings
            try:
                EnvironmentNamespaceSettings(val)
            except ValueError as exc:
                fail(str(exc))
                return False
        if rule.get('nonempty_executable') and (not val or '\0' in val):
            fail('expected nonempty executable without NUL')
            return False
        if rule.get('argv') and any('\0' in arg for arg in val):
            fail('expected argv without NUL')
            return False
        if rule.get('nonempty_command') and (not val or not val[0] or any('\0' in arg for arg in val)):
            fail('expected nonempty command argv without NUL')
            return False
        if rule.get('regex'):
            try:
                compiled = re.compile(val)
                # Empty NEW_PATTERN intentionally selects _safe_compile's
                # registered default; otherwise positional groups exist.
                if (val or not rule.get('empty_uses_default')) and compiled.groups < rule.get('min_groups', 0):
                    fail(f"expected at least {rule['min_groups']} capture groups; scanner reads groups 1 and 3")
            except (re.error, TypeError) as exc:
                fail(f'expected valid regular expression: {exc}')
        if key == 'DBUS.UUID_BASE_FMT':
            try:
                val % 'abcd'
            except (TypeError, ValueError) as exc:
                fail(f'expected UUID expansion format accepting one string: {exc}')
        return True

    @staticmethod
    def _check_domain(values: list, rule: dict, hint, wrapped: bool, fail) -> None:
        """Finite numeric domain (min/exclusive min/max) and choices; stops at the first domain failure."""
        import math
        for val in values:
            if wrapped or hint in (int, float) or rule.get('numeric_value'):
                if not isinstance(val, (int, float)) or (isinstance(val, float) and not math.isfinite(val)):
                    fail('expected finite numeric value/domain')
                    return
                if rule.get('min') is not None and (val < rule['min'] or
                        (rule.get('exclusive_min') and val == rule['min'])):
                    comparison = '>' if rule.get('exclusive_min') else '>='
                    fail(f"expected {comparison} {rule['min']} (all wrapper endpoints/choices must satisfy the domain)")
                    return
                if rule.get('max') is not None and val > rule['max']:
                    fail(f"expected <= {rule['max']} (all wrapper endpoints/choices must satisfy the domain)")
                    return
            if rule.get('choices') is not None and val not in rule['choices']:
                fail(f"expected one of {rule['choices']!r}")

    @staticmethod
    def _validate_application_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                       errors: list[str]) -> None:
        """Persistent-process text/template, connection delay, application runtime,
        no-device startup, device-list environment, Bluetooth object and
        automatic-volume profiles."""
        if all(key in schema for key in ('PP.ENCODING', 'PP.DECODE_ERRORS',
                                          'PP.RESPONSE_DELIMITER', 'PP.COMMAND_TERMINATOR')):
            from .settings import PersistentTextSettings
            ConfigValidator._check_profile(errors, 'Persistent text profile',
                                           lambda: PersistentTextSettings.from_config(resolver))
        if all(key in schema for key in ('ENV.DELAY_SECONDS_KEY', 'DELAY.CONNECTION_SECONDS',
                'DELAY.CONNECTION_ENABLED', 'DELAY.ONLY_AFTER_BOTH', 'DELAY.APPLY_TO',
                'DELAY.RESET_AFTER_DISCONNECT')):
            from .settings import ConnectionDelaySettings
            ConfigValidator._check_profile(errors, 'Connection delay policy',
                                           lambda: ConnectionDelaySettings.from_config(resolver))
        # Validate the complete reusable child template without random sampling.
        from .settings import PersistentProcessSettings, PersistentProcessTemplate
        from dataclasses import fields
        if all('PP.' + f.name.upper() in schema
               for f in fields(PersistentProcessSettings) if f.name != 'text'):
            ConfigValidator._check_profile(errors, 'Persistent child template',
                                           lambda: PersistentProcessTemplate.from_config(resolver))
        from .settings import ApplicationRuntimeSettings
        if all(key in schema for key, _hint in ApplicationRuntimeSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, None, lambda: ApplicationRuntimeSettings.from_config(resolver))
        from .settings import NoDeviceStartupSettings
        if all(key in schema for key in ('APP.EXIT_CODE_NO_DEVICES', 'GTK.ENABLED', 'APP.PRIMARY_DEVICES', 'APP.SECONDARY_DEVICES')):
            ConfigValidator._check_profile(errors, None, lambda: NoDeviceStartupSettings.from_config(resolver))
        from .settings import DeviceListEnvironmentSettings
        if any(key in schema for key in DeviceListEnvironmentSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, None, lambda: DeviceListEnvironmentSettings.from_config(resolver))
        from .settings import BluetoothObjectSettings, CONFIG_COMPATIBILITY_KEYS
        object_keys = tuple(BluetoothObjectSettings.CONFIG_KEYS.values())
        object_aliases = tuple(alias for alias, target in CONFIG_COMPATIBILITY_KEYS.items() if target in object_keys)
        if any(key in schema for key in (*object_keys, *object_aliases)):
            ConfigValidator._check_profile(errors, None, lambda: BluetoothObjectSettings.from_config(resolver))
        from .settings import AutomaticVolumeDefaults
        if 'ENV.GATT_VOLUME_OVERRIDE_KEY' in schema:
            ConfigValidator._check_profile(errors, None, lambda: AutomaticVolumeDefaults.from_config(resolver))

    @staticmethod
    def _validate_bluetoothctl_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                        errors: list[str]) -> None:
        """bluetoothctl transaction timing, housekeeping, command, pool and write-protocol
        profiles, then the Bluetooth CLI adapter and bluetoothctl device commands."""
        from .settings import BluetoothctlTransactionTiming
        if all(key in schema for key in BluetoothctlTransactionTiming.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Bluetoothctl transaction timing',
                                           lambda: BluetoothctlTransactionTiming.from_config(resolver, sample=False))
        from .settings import BluetoothctlHousekeepingSettings
        if all(key in schema for key in BluetoothctlHousekeepingSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Bluetoothctl housekeeping profile',
                                           lambda: BluetoothctlHousekeepingSettings.from_config(resolver))
        from .settings import BluetoothctlCommandProfile
        if all(key in schema for key in BluetoothctlCommandProfile.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Bluetoothctl command profile',
                                           lambda: BluetoothctlCommandProfile.from_config(resolver))
        from .settings import BluetoothctlPoolPolicy
        if all(key in schema for key in BluetoothctlPoolPolicy.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Bluetoothctl pool policy',
                                           lambda: BluetoothctlPoolPolicy.from_config(resolver))
        from .settings import BluetoothctlWriteProtocolSettings
        if all(key in schema for key in BluetoothctlWriteProtocolSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Bluetoothctl write protocol',
                                           lambda: BluetoothctlWriteProtocolSettings.from_config(resolver),
                                           skip_reported_key=True)
        from .settings import BluetoothCliAdapterSettings, BluetoothctlDeviceCommandSettings
        for _profile, _keys, _label in (
                (BluetoothCliAdapterSettings, [k for k, _h in BluetoothCliAdapterSettings.CONFIG_KEYS.values()],
                 'Bluetooth CLI adapter commands'),
                (BluetoothctlDeviceCommandSettings, list(BluetoothctlDeviceCommandSettings.CONFIG_KEYS.values()),
                 'bluetoothctl device commands')):
            if all(key in schema for key in _keys):
                try:
                    _profile.from_config(resolver)
                except (ValueError, TypeError) as exc:
                    # A key the schema already reported is not reported twice.
                    _key = str(exc).split(' ', 1)[0].split('[', 1)[0]
                    if not any(e.startswith(f'{_key}:') for e in errors):
                        errors.append(f'{_label}: {exc}')

    @staticmethod
    def _validate_gatt_audio_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                      errors: list[str]) -> None:
        """Automatic GATT, pactl protocol, audio topology and manual GTK GATT profiles."""
        from .settings import GattManagerSettings
        if all(key in schema for key, _hint in GattManagerSettings.CONFIG_KEYS.values()):
            try:
                # Separately owned carried fields use registered values here;
                # their own profiles validate the configured ones.
                from .defaults import DEFAULTS as _defaults
                _g = _defaults['GATT']
                GattManagerSettings.from_config(
                    resolver, volume_id=_g['VOLUME_ID'], volume_value=_g['VOLUME_VALUE'],
                    volume_sec_value=_g['VOLUME_SEC_VALUE'],
                    # Preflight never samples a random wrapper; the schema
                    # validates BATCH_PER_CALL_TIMEOUT's numeric domain.
                    batch_per_call_timeout_resolved=1.0)
            except (ValueError, TypeError) as exc:
                # A key the schema already reported is not reported twice.
                _key = str(exc).split(' ', 1)[0]
                if not any(e.startswith(f'{_key}:') for e in errors):
                    errors.append(f'Automatic GATT policy: {exc}')
        from .settings import PactlProtocolSettings
        if all(key in schema for key, _attr in PactlProtocolSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Pactl protocol',
                                           lambda: PactlProtocolSettings.from_config(resolver), skip_reported_key=True)
        from .settings import AudioTopologySettings
        if all(key in schema for key in AudioTopologySettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Audio topology',
                                           lambda: AudioTopologySettings.from_config(resolver), skip_reported_key=True)
        from .settings import ManualGattSettings
        from .defaults import DEFAULTS as _manual_defaults
        if all('GTK.GATT.' + name in schema for name in _manual_defaults['GTK']['GATT']):
            ConfigValidator._check_profile(errors, 'Manual GTK GATT policy',
                                           lambda: ManualGattSettings.from_config(resolver), skip_reported_key=True)

    @staticmethod
    def _validate_runtime_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                   errors: list[str]) -> None:
        """Reconnect backoff, worker threads, DFU filter, GTK layout, ASHA sink
        source/build, lock location/mode/handoff, known-device cache and
        stale-process cleanup profiles."""
        from .settings import ReconnectBackoffSettings
        if all(key in schema for key in ReconnectBackoffSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Reconnect backoff policy',
                                           lambda: ReconnectBackoffSettings.from_config(resolver))
        if 'APP.USE_DAEMON_THREADS' in schema:
            from .settings import ThreadSettings
            ConfigValidator._check_profile(errors, 'Worker thread policy', lambda: ThreadSettings.from_config(resolver))
        from .settings import DfuFilterSettings
        if all(key in schema for key in DfuFilterSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'DFU filter policy', lambda: DfuFilterSettings.from_config(resolver))
        from .settings import GtkSettings
        if all('GTK.' + name.upper() in schema for name in GtkSettings.LAYOUT_DOMAINS):
            ConfigValidator._check_profile(errors, 'GTK layout policy', lambda: GtkSettings.from_config(resolver))
        from .settings import AshaSinkSourceSettings
        if all(key in schema for key, _hint in AshaSinkSourceSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'ASHA sink source/build policy',
                                           lambda: AshaSinkSourceSettings.from_config(resolver))
        from .settings import LockLocationSettings, LockFileModeSettings, LockHandoffSettings
        for _profile, _label in ((LockLocationSettings, 'Lock location policy'),
                                 (LockFileModeSettings, 'Lock file mode policy'),
                                 (LockHandoffSettings, 'Lock handoff environment names')):
            if all(key in schema for key, _hint in _profile.CONFIG_KEYS.values()):
                try:
                    _profile.from_config(resolver)
                except (ValueError, TypeError) as exc:
                    # An invalid LOCK.STATE_TMP_SUFFIX is reported once, by the
                    # lock state-write policy.
                    if not str(exc).startswith('LOCK.STATE_TMP_SUFFIX'):
                        errors.append(f'{_label}: {exc}')
        from .settings import BluetoothCacheSettings
        if all(key in schema for key, _hint in BluetoothCacheSettings.CONFIG_KEYS.values()):
            try:
                BluetoothCacheSettings.from_config(resolver)
            except (ValueError, TypeError) as exc:
                # BTP.BLUETOOTHCTL_CMD and REGEX.DEVICE_PATTERN are reported by
                # their own policies, and a value the schema already rejected is
                # not reported twice.
                _key = str(exc).split(' ', 1)[0]
                if (_key not in ('BTP.BLUETOOTHCTL_CMD', 'REGEX.DEVICE_PATTERN')
                        and not any(e.startswith(f'{_key}:') for e in errors)):
                    errors.append(f'Known-device cache policy: {exc}')
        from .settings import ExistingSinkCleanupSettings, StaleLockOwnerSettings
        for _profile in (ExistingSinkCleanupSettings, StaleLockOwnerSettings):
            if all(key in schema for key, _hint in _profile.CONFIG_KEYS.values()):
                try:
                    _profile.from_config(resolver)
                except (ValueError, TypeError) as exc:
                    # Both owners resolve CLEANUP.SIGNAL identically; report once.
                    message = f'Stale-process cleanup: {exc}'
                    if message not in errors:
                        errors.append(message)

    @staticmethod
    def _validate_asha_process_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                        errors: list[str]) -> None:
        """ASHA termination signals, launch command, startup observation, recovery
        events, readiness watchdog, restart suppression and capability command."""
        from .settings import AshaTerminationSignalSettings
        if all(key in schema for key, _hint in AshaTerminationSignalSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'ASHA termination signals',
                                           lambda: AshaTerminationSignalSettings.from_config(resolver))
        from .settings import AshaLaunchCommandSettings
        if all(key in schema for key, _hint in AshaLaunchCommandSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'ASHA launch command',
                                           lambda: AshaLaunchCommandSettings.from_config(resolver))
        from .settings import AshaStartupReadinessSettings
        if all(key in schema for key, _hint in AshaStartupReadinessSettings.CONFIG_KEYS.values()):
            try:
                AshaStartupReadinessSettings.from_config(resolver)
            except (ValueError, TypeError) as exc:
                # The shared PARSER codec keys are reported once, by the
                # ASHA parser profile below.
                if not str(exc).startswith('PARSER.'):
                    errors.append(f'ASHA startup observation: {exc}')
        from .settings import AshaRecoveryEventSettings
        if all(key in schema for key in AshaRecoveryEventSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'ASHA recovery event policy',
                                           lambda: AshaRecoveryEventSettings.from_config(resolver))
        from .settings import AshaReadinessWatchdogSettings
        if 'APP.TIMEOUT_QS' in schema:
            ConfigValidator._check_profile(errors, 'ASHA readiness watchdog',
                                           lambda: AshaReadinessWatchdogSettings.from_config(resolver))
        from .settings import AshaRestartSuppressionSettings
        if 'APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART' in schema:
            ConfigValidator._check_profile(errors, 'ASHA restart suppression',
                                           lambda: AshaRestartSuppressionSettings.from_config(resolver))
        from .settings import AshaCapabilitySettings
        if all(key in schema for key in ('ASHA.AUTO_SETCAP', 'ASHA.SETCAP_CMD', 'APP.SETCAP_TIMEOUT')):
            ConfigValidator._check_profile(errors, 'ASHA capability command',
                                           lambda: AshaCapabilitySettings.from_config(resolver))
        # Stream-control payload/gating profile: the schema carries only the
        # baseline types; the UUID grammar and cross-field rules live in the
        # owner profile, so it must be built here too -- otherwise a malformed
        # ASHA_CONTROL.CONTROL_ID / AUDIO_STATUS_ID passes validation and
        # fails later as a raw traceback during service wiring (after the
        # bluetoothctl pool has already started).
        from .settings import AshaControlSettings
        if all(key in schema for key, _hint in AshaControlSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'ASHA stream control',
                                           lambda: AshaControlSettings.from_config(resolver),
                                           skip_reported_key=True)

    @staticmethod
    def _validate_connection_attempt_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                              errors: list[str]) -> None:
        """Connection dispatch, connector preparation, failure cleanup, iteration,
        delay and attempt-budget profiles."""
        from .settings import ConnectionDispatchSettings
        if 'APP.ENABLE_ASYNC_LOOP' in schema:
            ConfigValidator._check_profile(errors, 'Connection dispatch policy',
                                           lambda: ConnectionDispatchSettings.from_config(resolver))
        from .settings import ConnectorPreparationSettings
        if all(key in schema for key, _hint in ConnectorPreparationSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Connector preparation',
                                           lambda: ConnectorPreparationSettings.from_config(resolver))
        from .settings import ConnectionFailureRemovalSettings
        if 'APP.REMOVE_ON_TIMEOUT' in schema:
            ConfigValidator._check_profile(errors, 'Connection failure cleanup',
                                           lambda: ConnectionFailureRemovalSettings.from_config(resolver))
        from .settings import ConnectionRetrySettings
        if 'APP.CONNECT_MAX_RETRIES' in schema:
            ConfigValidator._check_profile(errors, 'Connection iteration policy',
                                           lambda: ConnectionRetrySettings.from_config(resolver))
        from .settings import ConnectorDelaySettings
        if all('APP.' + name.upper() in schema for name in ConnectorDelaySettings.LIMITS):
            ConfigValidator._check_profile(errors, 'Connection delay policy',
                                           lambda: ConnectorDelaySettings.from_config(resolver, sample=False))
        from .settings import ConnectionAttemptBudgetSettings
        if all(key in schema for key in ConnectionAttemptBudgetSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Connection attempt budgets',
                                           lambda: ConnectionAttemptBudgetSettings.from_config(resolver, sample=False))

    @staticmethod
    def _validate_connection_session_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                              errors: list[str]) -> None:
        """Connection timing, trace, diagnostic, cooldown, worker, outcome and
        reconnect-operation profiles."""
        from .settings import ConnectionTimingSettings
        if all('APP.' + name.upper() in schema for name in ConnectionTimingSettings.LIMITS):
            ConfigValidator._check_profile(errors, 'Connection timing policy',
                                           lambda: ConnectionTimingSettings.from_config(resolver))
        from .settings import ConnectionTraceSettings
        if 'APP.TRACE_STALE_AFTER' in schema:
            ConfigValidator._check_profile(errors, 'Connection trace policy',
                                           lambda: ConnectionTraceSettings.from_config(resolver))
        from .settings import ConnectionDiagnosticSettings
        if 'APP.CONNECT_RAW_SNIPPET_CHARS' in schema:
            ConfigValidator._check_profile(errors, 'Connection diagnostic policy',
                                           lambda: ConnectionDiagnosticSettings.from_config(resolver))
        from .settings import ConnectionCooldownSettings
        if all(key in schema for key, _hint in ConnectionCooldownSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Connection cooldown policy',
                                           lambda: ConnectionCooldownSettings.from_config(resolver))
        from .settings import ConnectionWorkerSettings
        if all(key in schema for key, _hint in ConnectionWorkerSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Connection worker policy',
                                           lambda: ConnectionWorkerSettings.from_config(resolver))
        from .settings import ConnectionOutcomeSettings
        if all(key in schema for key in ConnectionOutcomeSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Connection outcome policy',
                                           lambda: ConnectionOutcomeSettings.from_config(resolver))
        from .settings import ReconnectOperationSettings
        if all(key in schema for key in ReconnectOperationSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Reconnect operation policy',
                                           lambda: ReconnectOperationSettings.from_config(resolver))

    @staticmethod
    def _validate_logging_and_lock_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                            errors: list[str]) -> None:
        """Logging setup and colors, latency JSON persistence, GUI reopen, lock
        state-write and persistence, and thread-role profiles."""
        from .settings import LogSetupSettings
        if all(key in schema for key, _hint in LogSetupSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Logging setup policy',
                                           lambda: LogSetupSettings.from_config(resolver))
        from .settings import LogColorSettings
        if all(key in schema for key in LogColorSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Log color policy', lambda: LogColorSettings.from_config(resolver))
        from .settings import LatencyPersistenceSettings
        if all(key in schema for key, _hint, _cli in LatencyPersistenceSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Latency JSON persistence policy',
                                           lambda: LatencyPersistenceSettings.from_config(resolver))
        if 'LOCK.GUI_REOPEN_SIGNAL' in schema:
            from .settings import GuiReopenSettings
            ConfigValidator._check_profile(errors, 'GUI reopen policy', lambda: GuiReopenSettings.from_config(resolver))
        from .settings import LockStateSettings
        if all(key in schema for key, _hint, _cli in LockStateSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Lock state-write policy',
                                           lambda: LockStateSettings.validate_config(resolver))
        from .settings import LockPersistenceSettings
        if all(key in schema for key, _cli in LockPersistenceSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Lock persistence policy',
                                           lambda: LockPersistenceSettings.from_config(resolver))
        from .settings import ThreadRoleSettings
        if all(key in schema for key, _hint in ThreadRoleSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Thread-role policy',
                                           lambda: ThreadRoleSettings.from_config(resolver))

    @staticmethod
    def _validate_device_discovery_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                            errors: list[str]) -> None:
        """Controller, ASHA reader, device capacity and names, discovery regexes,
        scanner and packet-loss profiles."""
        from .settings import ControllerSettings
        if all('CONTROLLER.' + name.upper() in schema for name in ControllerSettings.__dataclass_fields__):
            ConfigValidator._check_profile(errors, 'Controller policy',
                                           lambda: ControllerSettings.from_config(resolver))
        from .settings import AshaReaderSettings
        if all(key in schema for key, _hint in AshaReaderSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'ASHA reader policy',
                                           lambda: AshaReaderSettings.from_config(resolver))
        from .settings import DeviceCapacitySettings
        if all(key in schema for key, _hint in DeviceCapacitySettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Device capacity policy',
                                           lambda: DeviceCapacitySettings.from_config(resolver))
        from .settings import DeviceNameSettings
        if all(key in schema for key in DeviceNameSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Device name policy',
                                           lambda: DeviceNameSettings.from_config(resolver))
        from .settings import DiscoveryRegexSettings
        if all(key in schema for key in DiscoveryRegexSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Discovery regex profile',
                                           lambda: DiscoveryRegexSettings.from_config(resolver))
        from .settings import ScannerSettings
        if all(key in schema for key in ScannerSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Scanner policy', lambda: ScannerSettings.from_config(resolver))
        from .settings import PacketLossSettings
        from dataclasses import fields
        if all('PL.' + f.name.upper() in schema for f in fields(PacketLossSettings)):
            ConfigValidator._check_profile(errors, 'Packet loss policy',
                                           lambda: PacketLossSettings.from_config(resolver))

    @staticmethod
    def _validate_monitoring_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                      errors: list[str]) -> None:
        """Async loop, health monitor, connection monitor, ASHA cleanup timing, ASHA
        parser and connection verification profiles."""
        if 'APP.ASYNC_LOOP_JOIN_TIMEOUT' in schema:
            from .settings import AsyncLoopSettings
            ConfigValidator._check_profile(errors, 'Async loop policy', lambda: AsyncLoopSettings.from_config(resolver))
        if all(key in schema for key in ('APP.HEALTH_CHECK_INTERVAL', 'APP.HEALTH_JOIN_TIMEOUT')):
            from .settings import HealthMonitorSettings
            ConfigValidator._check_profile(errors, 'Health monitor policy',
                                           lambda: HealthMonitorSettings.from_config(resolver))
        from .settings import ConnectionMonitorSettings
        from dataclasses import fields
        if all('MONITOR.' + f.name.upper() in schema for f in fields(ConnectionMonitorSettings)):
            ConfigValidator._check_profile(errors, 'Connection monitor policy',
                                           lambda: ConnectionMonitorSettings.from_config(resolver))
        from .settings import AshaCleanupTimingSettings
        from dataclasses import fields
        if all(AshaCleanupTimingSettings.config_key(f.name) in schema for f in fields(AshaCleanupTimingSettings)):
            ConfigValidator._check_profile(errors, 'ASHA cleanup timing',
                                           lambda: AshaCleanupTimingSettings.from_config(resolver))
        from .settings import AshaParserSettings
        if all(AshaParserSettings.config_key(name) in schema for name in AshaParserSettings.defaults()):
            try:
                AshaParserSettings.from_config(resolver)
            except (ValueError, TypeError) as exc:
                # A key the schema already rejected (e.g. an out-of-choice
                # decode handler) is reported once, by the schema check.
                _key = str(exc).split(' ', 1)[0]
                if not any(e.startswith(f'{_key}:') for e in errors):
                    errors.append(f'ASHA parser profile: {exc}')
        from .settings import ConnectionVerificationSettings
        if all(spec[0] in schema for spec in ConnectionVerificationSettings.CONFIG_FIELDS.values()):
            ConfigValidator._check_profile(errors, 'Connection verification profile',
                                           lambda: ConnectionVerificationSettings.from_config(resolver))

    @staticmethod
    def _validate_dbus_export_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                       errors: list[str]) -> None:
        """Advertisement, BlueZ protocol, Agent1 registration, helper command codec, D-Bus
        error policy and manual-GATT status text profiles."""
        # Coherent export profile validation must precede bootstrap OS/bus work.
        from .settings import AdvertisementSettings
        if all(key in schema for key in AdvertisementSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'Advertisement profile',
                                           lambda: AdvertisementSettings.from_config(resolver))
        from .settings import BluezProtocolSettings
        if all(key in schema for key in BluezProtocolSettings.CONFIG_KEYS.values()):
            try:
                BluezProtocolSettings.from_config(resolver)
            except (ValueError, TypeError) as exc:
                # A key the schema or the advertisement profile already
                # reported is not reported twice.
                _key = str(exc).split(' ', 1)[0]
                if not any(_key in e for e in errors):
                    errors.append(f'BlueZ protocol profile: {exc}')
        # Agent1 export/registration and the helper-command codec.
        # D-Bus error classification and manual-GATT status text.
        from .settings import AgentRegistrationSettings, HelperTextSettings, DBusErrorPolicySettings, ManualGattTextSettings
        for _profile, _label in ((AgentRegistrationSettings, 'Agent registration profile'),
                                 (HelperTextSettings, 'Helper command codec'),
                                 (DBusErrorPolicySettings, 'D-Bus error policy'),
                                 (ManualGattTextSettings, 'Manual GATT status text')):
            if all(key in schema for key in _profile.CONFIG_KEYS.values()):
                # noqa bearer below: the lambda is invoked synchronously by
                # _check_profile within the same loop iteration, so the loop
                # variable it binds cannot observe a later iteration's value.
                ConfigValidator._check_profile(errors, _label,
                                               lambda: _profile.from_config(resolver),  # noqa: B023
                                               skip_reported_key=True)

    @staticmethod
    def _validate_dbus_budget_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                       errors: list[str]) -> None:
        """Bluetooth startup and manual-pairing budgets, then native D-Bus operation budgets,
        which are checked against the startup timeout of a valid startup profile."""
        from .settings import DBusOperationSettings, StartupSettings, ManualPairingSettings
        _startup = None
        for _profile, _label in ((StartupSettings, 'Bluetooth startup budgets'),
                                 (ManualPairingSettings, 'Manual pairing timing')):
            _section = 'STARTUP' if _profile is StartupSettings else 'MANUAL_PAIR'
            if all(f'{_section}.{name.upper()}' in schema
                   for name in getattr(_profile, 'STARTUP_FIELDS', None) or _profile.__dataclass_fields__):
                try:
                    _built = _profile.from_config(resolver)
                except (ValueError, TypeError) as exc:
                    # A key the schema already reported is not reported twice.
                    _key = str(exc).split(' ', 1)[0]
                    if not any(e.startswith(f'{_key}:') for e in errors):
                        errors.append(f'{_label}: {exc}')
                else:
                    if _profile is StartupSettings:
                        _startup = _built
        _op_keys = [f'DBUS.{name.upper()}' for name in DBusOperationSettings.__dataclass_fields__]
        if all(key in schema for key in _op_keys):
            try:
                _op = DBusOperationSettings.from_config(resolver)
                if _startup is not None:
                    _op.check_startup_budget(_startup.startup_timeout)
            except (ValueError, TypeError) as exc:
                # A key the schema already reported is not reported twice.
                _key = str(exc).split(' ', 1)[0]
                if not any(e.startswith(f'{_key}:') for e in errors):
                    errors.append(f'Native D-Bus operation budgets: {exc}')

    @staticmethod
    def _validate_dbus_diagnostic_profiles(resolver: ConfigResolver, schema: dict[str, dict],
                                           errors: list[str]) -> None:
        """D-Bus trace gate and D-Bus path cache/diagnostic profiles."""
        from dataclasses import fields
        from .settings import DBusTraceSettings
        if all(key in schema for key in DBusTraceSettings.CONFIG_KEYS.values()):
            ConfigValidator._check_profile(errors, 'D-Bus trace gate',
                                           lambda: DBusTraceSettings.from_config(resolver), skip_reported_key=True)
        from .settings import DBusDiagnosticSettings, DBusPathCacheSettings
        for _profile, _label in ((DBusPathCacheSettings, 'D-Bus path cache policy'),
                                 (DBusDiagnosticSettings, 'D-Bus path diagnostics')):
            # Derived (init=False) fields such as the device-path regexes are not keys.
            if all(f'DBUS.{f.name.upper()}' in schema for f in fields(_profile) if f.init):
                # Same-iteration invocation as above (see the noqa note in
                # _validate_monitoring_profiles): no late-binding hazard.
                ConfigValidator._check_profile(errors, _label,
                                               lambda: _profile.from_config(resolver),  # noqa: B023
                                               skip_reported_key=True)

    @staticmethod
    def _validate_cross_setting_rules(resolver: ConfigResolver, schema: dict[str, dict],
                                      errors: list[str]) -> None:
        """Rules spanning otherwise independent keys (checked after every profile)."""
        if ('GTK.GATT.RESOLUTION_STRATEGY' in schema
                and resolver.get('GTK.GATT.RESOLUTION_STRATEGY', str) == 'connection_scoped_cache'
                and not resolver.get('BT.USE_DBUS', bool, cli_key='use_dbus')):
            errors.append('GTK.GATT.RESOLUTION_STRATEGY=connection_scoped_cache requires BT.USE_DBUS=true (--use-dbus); the bluetoothctl backend has no connection-scoped D-Bus characteristic cache')
        if 'GTK.LATENCY_MIN' in schema and 'GTK.LATENCY_MAX' in schema:
            lo = resolver.get('GTK.LATENCY_MIN', int)
            hi = resolver.get('GTK.LATENCY_MAX', int)
            if isinstance(lo, int) and isinstance(hi, int) and lo > hi:
                errors.append(f'GTK.LATENCY_MIN={lo} exceeds GTK.LATENCY_MAX={hi}; expected min <= max')

    @staticmethod
    def _check_profile(errors: list[str], label: str | None, make_profile,
                       skip_reported_key: bool = False) -> None:
        """Construct one settings profile; record the ValueError/TypeError it raises.

        The recorded message is ``"<label>: <error>"``, or the bare error text when
        label is None. With skip_reported_key, an error whose leading key (the text
        before the first space) the schema or an earlier profile already reported
        as ``"KEY: ..."`` is not recorded again. Other exceptions propagate.
        """
        try:
            make_profile()
        except (ValueError, TypeError) as exc:
            if skip_reported_key:
                _key = str(exc).split(' ', 1)[0]
                if any(e.startswith(f'{_key}:') for e in errors):
                    return
            errors.append(str(exc) if label is None else f'{label}: {exc}')

