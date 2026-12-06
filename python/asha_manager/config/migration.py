from ..config.defaults import DEFAULTS


def _default(section, key=None):
    """Registered default for a legacy key the old file does not carry.

    These fallbacks were literal copies of DEFAULTS. A migrated
    value is written as an explicit file value, which outranks the registered
    default, so a drifted copy would silently override it. Deep-copied so the
    migrated document never aliases DEFAULTS.
    """
    from copy import deepcopy
    return deepcopy(DEFAULTS[section] if key is None else DEFAULTS[section][key])


class ConfigMigration:
    @staticmethod
    def migrate_if_needed(data: dict) -> dict:
        if not isinstance(data, dict):
            raise ValueError(f"config root: expected object, got {type(data).__name__}: {data!r}")
        # "Devices" is the primary legacy marker; "global" is optional
        # (defensively defaulted in _migrate_legacy), so requiring both
        # caused silent skip for configs that never had a global section.
        if "Devices" in data or "global" in data:
            from copy import deepcopy
            legacy_sections = ('Devices', 'global', 'AudioCombiner', 'Reconnection',
                               'Connection_Delay', 'GTK_UI', 'Persist', 'Lock')
            for name in (*legacy_sections, 'ASHA', 'BT', 'GATT'):
                if name in data and not isinstance(data[name], dict):
                    raise ValueError(f"{name}: expected object, got {type(data[name]).__name__}: {data[name]!r}")
            for parent, child in (('Reconnection', 'Secondary'), ('AudioCombiner', 'PacketLoss_Adjust')):
                if child in data.get(parent, {}) and not isinstance(data[parent][child], dict):
                    raise ValueError(f"{parent}.{child}: expected object, got {data[parent][child]!r}")
            result = ConfigMigration._migrate_legacy(data)
            def merge(dst, src):
                for key, value in src.items():
                    if isinstance(value, dict) and isinstance(dst.get(key), dict):
                        merge(dst[key], value)
                    else:
                        dst[key] = deepcopy(value)
            # Explicit modern values win; unrelated sections survive. Never
            # mutate the caller's document. Legacy GATT alias priority is unchanged.
            merge(result, {k: v for k, v in data.items()
                           if k not in (*legacy_sections, 'Blacklist')})
            return result
        return data

    @staticmethod
    def _migrate_legacy(old: dict) -> dict:
        m = {}
        m["APP"] = {
            "PRIMARY_DEVICES": old.get("Devices", {}).get("Primary", _default('APP', 'PRIMARY_DEVICES')),
            "SECONDARY_DEVICES": old.get("Devices", {}).get("Secondary", _default('APP', 'SECONDARY_DEVICES')),
            "MAX_DEVICES": old.get("global", {}).get("Max_Devices", _default('APP', 'MAX_DEVICES')),
            "PRIORITY_PRIMARY": old.get("global", {}).get("Priority_Primary", _default('APP', 'PRIORITY_PRIMARY')),
            "SEPARATE_BOOLEAN": old.get("global", {}).get("Separate_boolean", _default('APP', 'SEPARATE_BOOLEAN')),
            "FILTER_DFU": old.get("global", {}).get("Filter_DFU", _default('APP', 'FILTER_DFU')),
            "PAIR_TRUST_ALL": old.get("global", {}).get("Pair_Trust_All", _default('APP', 'PAIR_TRUST_ALL')),
            "REMOVE_ON_TIMEOUT": old.get("global", {}).get("Remove_On_Timeout", _default('APP', 'REMOVE_ON_TIMEOUT')),
        }
        m["GATT"] = old.get("GATT", {})
        ac = old.get("AudioCombiner", {})

        # Map legacy Title_Case AudioCombiner keys to new UPPER_CASE keys.
        # The old format used Title_Case for most keys; the new format uses UPPER_CASE.
        _AUDIO_LEGACY_MAP = {
            "Lat1": "LAT1",
            "Lat2": "LAT2",
            "Sink1": "SINK1",
            "Sink2": "SINK2",
            "Target1": "TARGET1",
            "Target2": "TARGET2",
            "Desc1": "DESC1",
            "Desc2": "DESC2",
            "Desc3": "DESC3",
            "Comb": "COMB",
            "Chan1": "CHAN1",
            "Chan2": "CHAN2",
            "Monitor_Interval": "MONITOR_INTERVAL",
            "Sink_Wait_Timeout": "SINK_WAIT_TIMEOUT",
            "Sink_Poll_Interval": "SINK_POLL_INTERVAL",
            "Sink_Ttl": "SINK_TTL",
            "Join_Timeout": "JOIN_TIMEOUT",
            "Loopback_Volume": "LOOPBACK_VOLUME",
            "Pactl_Cmd": "PACTL_CMD",
            "Module_Null_Sink": "MODULE_NULL_SINK",
            "Module_Loopback": "MODULE_LOOPBACK",
            "Module_Combine_Sink": "MODULE_COMBINE_SINK",
            "Channel_Map_Left": "CHANNEL_MAP_LEFT",
            "Channel_Map_Right": "CHANNEL_MAP_RIGHT",
            "Zombie_Cleanup_Interval": "ZOMBIE_CLEANUP_INTERVAL",
        }

        m["AUDIO"] = {}
        for new_key, default_val in DEFAULTS["AUDIO"].items():
            legacy_key = None
            for lk, nk in _AUDIO_LEGACY_MAP.items():
                if nk == new_key:
                    legacy_key = lk
                    break
            if legacy_key is not None and legacy_key in ac:
                m["AUDIO"][new_key] = ac[legacy_key]
            elif new_key in ac:
                m["AUDIO"][new_key] = ac[new_key]
            else:
                m["AUDIO"][new_key] = default_val

        pl = ac.get("PacketLoss_Adjust", {})
        m["PL"] = {k: pl.get(k, v) for k, v in DEFAULTS["PL"].items()}
        reconn = old.get("Reconnection", {}).get("Secondary", {})
        m["RECONN"] = {
            "SECONDARY_ENABLED": reconn.get("Enabled", _default('RECONN', 'SECONDARY_ENABLED')),
            "SECONDARY_MODE": reconn.get("Mode", _default('RECONN', 'SECONDARY_MODE')),
            "SECONDARY_INITIAL_DELAY": reconn.get("Initial_Delay", _default('RECONN', 'SECONDARY_INITIAL_DELAY')),
            "SECONDARY_MAX_DELAY": reconn.get("Max_Delay", _default('RECONN', 'SECONDARY_MAX_DELAY')),
            "SECONDARY_MAX_ATTEMPTS": reconn.get("Max_Attempts", _default('RECONN', 'SECONDARY_MAX_ATTEMPTS')),
            "SECONDARY_BACKOFF_MULTIPLIER": reconn.get("Backoff_Multiplier", _default('RECONN', 'SECONDARY_BACKOFF_MULTIPLIER')),
        }
        delay = old.get("Connection_Delay", {})
        m["DELAY"] = {
            "CONNECTION_ENABLED": delay.get("Enabled", _default('DELAY', 'CONNECTION_ENABLED')),
            "CONNECTION_SECONDS": delay.get("Delay_Seconds", _default('DELAY', 'CONNECTION_SECONDS')),
            "ONLY_AFTER_BOTH": delay.get("Only_After_Both", _default('DELAY', 'ONLY_AFTER_BOTH')),
            "APPLY_TO": delay.get("Apply_To", _default('DELAY', 'APPLY_TO')),
            "RESET_AFTER_DISCONNECT": delay.get("Reset_After_Disconnect", _default('DELAY', 'RESET_AFTER_DISCONNECT')),
        }
        m["GTK"] = {
            "ENABLED": old.get("GTK_UI", {}).get("Enabled", _default('GTK', 'ENABLED')),
            "KEEP_ON_RECONNECT": old.get("GTK_UI", {}).get("Keep_On_Reconnect", _default('GTK', 'KEEP_ON_RECONNECT')),
        }
        m["BLACKLIST"] = old.get("Blacklist", _default('BLACKLIST'))
        m["PERSIST"] = {
            "VOLUMES_ENABLED": old.get("Persist", {}).get("Volumes", _default('PERSIST', 'VOLUMES_ENABLED')),
            "LATENCIES_ENABLED": old.get("Persist", {}).get("Latencies", _default('PERSIST', 'LATENCIES_ENABLED')),
        }
        m["ASHA"] = {
            "CRITICAL_RESTART": old.get("ASHA", {}).get("Critical_Restart", _default('ASHA', 'CRITICAL_RESTART')),
            "RESTART_ON_CRITICAL": old.get("ASHA", {}).get("Restart_On_Critical", _default('ASHA', 'RESTART_ON_CRITICAL')),
            "TIMEOUT_TEARDOWN": old.get("ASHA", {}).get("Timeout_Teardown", _default('ASHA', 'TIMEOUT_TEARDOWN')),
        }
        m["LOCK"] = {
            "MARK_RESTART_FLAG": old.get("Lock", {}).get("Mark_Restart_Flag", _default('LOCK', 'MARK_RESTART_FLAG')),
        }
        m["BT"] = {
            "DISABLE_DISCOVERABLE_MODE": old.get("BT", {}).get("Disable_Discoverable_Mode", _default('BT', 'DISABLE_DISCOVERABLE_MODE')),
        }
        return m
