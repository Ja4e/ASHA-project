import argparse


def _config_list(value):
    from .config.loader import ConfigResolver, _COERCE_FAILED
    result = ConfigResolver._coerce(value, list)
    if result is _COERCE_FAILED:
        raise argparse.ArgumentTypeError('expected a JSON array or comma-separated list')
    return result


def build_cli_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description=("ASHA Bluetooth Manager — ENV > CLI > installed JSON > defaults"
                     " (ENV.CLI_OVER_ENV selects CLI > ENV)"),
        epilog="Start with Normal user configuration. See CONFIGURATION.md for persistence, restart requirements and compatibility aliases. No current-directory config discovery. Shown ENV names use the default ASHA_ namespace; ENV.PREFIX changes canonical names. ASHA_ENV_PREFIX is the fixed bootstrap anchor; explicit ENV.*_KEY names remain absolute.")
    p.add_argument(
        "--config", "-c", dest="config_file", default=None, help="Path to JSON config file using nested section layout."
    )
    p.add_argument("--manual-pairing", action="store_true",
                   help="Wait MANUAL_PAIR.INITIAL_DELAY seconds, revalidate, then one Pair/Connect per address per session (requires --use-dbus); preserve bonds")
    p.add_argument("--enable-bluetooth", action="store_true",
                   help="Explicitly enable Bluetooth once before launch (sudo helpers if needed); wait for adapter readiness")
    p.add_argument("--clean-state", "-cst", action="store_true", help="Skip automatic GATT operations on state change")
    p.add_argument("--reconnect", "-r", action="store_true", help="Enable automatic ASHA restart if device disconnects")
    p.add_argument("--disconnect", "-d", action="store_true", help="Power off Bluetooth (agent off, power off) on final exit")
    p.add_argument("--pair", "-p", action="store_true", help="Enable persistent pairing mode")
    p.add_argument("--disable-advertisement", "-da", action="store_true", help="Disable Bluetooth LE advertising")
    p.add_argument("--reset-on-failure", "-rof", action="store_true", help="Request an application restart when a primary connect fails before ASHA starts")
    p.add_argument("--loudness", "-l", action="store_true", help="Use configured GATT volume value")
    p.add_argument("--primary-only", "-po", action="store_true", help="Only connect to primary devices")
    p.add_argument("--secondary-only", "-so", action="store_true", help="Only connect to secondary devices")
    p.add_argument(
        "--secondary-reconnect",
        "-sr",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Enable background reconnection for secondary devices",
    )
    p.add_argument(
        "--connection-delay", "-cd", type=float, default=None, help="Connection delay in seconds (0 disables the shorthand; an explicit enable switch takes precedence)"
    )
    p.add_argument(
        "--delay-only-after-both",
        "-dob",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Only apply connection delay after both devices connected",
    )
    p.add_argument(
        "--audio-combiner",
        "-ac",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Enable audio sink combiner",
    )
    p.add_argument(
        "--gtk-ui", "-gtk", action=argparse.BooleanOptionalAction, default=None, help="Enable GTK UI (requires GTK4)"
    )
    p.add_argument(
        "--keep-gtk-on-reconnect",
        "-kgtk",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Keep GTK UI alive during reconnections",
    )
    p.add_argument(
        "--packetloss-adjust",
        "-pa",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Enable auto-adjustment of latency on packet loss",
    )
    p.add_argument(
        "--pl-reconnect-on-loss",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Enable reconnect on persistent packet loss",
    )
    p.add_argument("--pl-reconnect-loss-count", type=int, default=None, help="Number of loss events before reconnect")
    p.add_argument(
        "--pl-reconnect-when-maxed-out",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Reconnect when latency adjustments are maxed out",
    )
    p.add_argument(
        "--remove-on-timeout",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Remove device from BlueZ on connection timeout",
    )
    p.add_argument(
        "--primary-device",
        action="append",
        default=None,
        dest="primary_devices",
        help="Add a primary device name (repeatable)",
    )
    p.add_argument(
        "--secondary-device",
        action="append",
        default=None,
        dest="secondary_devices",
        help="Add a secondary device name (repeatable)",
    )

    g = p.add_argument_group("Persistence")
    g.add_argument(
        "--persist-volumes", action=argparse.BooleanOptionalAction, default=None, help="Enable volume persistence"
    )
    g.add_argument(
        "--persist-latencies", action=argparse.BooleanOptionalAction, default=None, help="Enable latency persistence"
    )
    g.add_argument(
        "--save-on-apply", action=argparse.BooleanOptionalAction, default=None, help="Save latencies to config after every applied change (GTK Apply/Reset, automatic adjustment, reconnect reset)"
    )

    g = p.add_argument_group("Lock (process singleton)")
    g.add_argument("--lock-dir", default=None, help="Directory for lock file")
    g.add_argument("--lock-file", default=None, help="Lock filename")
    g.add_argument("--lock-state-file", default=None, help="State filename (separate from lock)")
    g.add_argument("--lock-perms", default=None, help="Octal permissions")
    g.add_argument("--lock-flush-delay", default=None, help="Batched write flush delay")
    g.add_argument("--lock-version", default=None, help="Version string in state file")

    g = p.add_argument_group("PersistentProcess")
    g.add_argument("--pp-drain-timeout", default=None, help="Drain stale startup output")
    g.add_argument("--pp-drain-max-lines", type=int, default=None, help="Max lines to drain")
    g.add_argument("--pp-read-timeout", default=None, help="Read response timeout")
    g.add_argument("--pp-max-lines", type=int, default=None, help="Max output lines per read")
    g.add_argument("--pp-select-timeout", default=None, help="select() poll interval")
    g.add_argument("--pp-send-sleep", default=None, help="Delay after write before read")
    g.add_argument("--pp-terminate-wait", default=None, help="Wait for process exit")
    g.add_argument("--pp-buf-size", type=int, default=None, help="Popen buffering mode")
    g.add_argument("--pp-close-fds", action=argparse.BooleanOptionalAction, default=None, help="Close inherited FDs")

    g = p.add_argument_group("BluetoothctlPool")
    g.add_argument("--btp-max-workers", type=int, default=None, help="Pooled processes")
    g.add_argument("--btp-gatt-timeout", default=None, help="GATT sequence timeout")
    g.add_argument("--btp-select-timeout", default=None, help="Pool select() timeout")
    g.add_argument("--btp-write-delay", default=None, help="Inter-write delay")
    g.add_argument("--btp-connect-marker", default=None, help="Connection success marker")
    g.add_argument("--btp-already-connected-marker", default=None, help="Already connected marker")
    g.add_argument("--btp-gatt-select-timeout", default=None, help="gatt.select-attribute timeout")
    g.add_argument("--btp-gatt-write-timeout", default=None, help="gatt.write timeout")
    g.add_argument("--btp-write-success-marker", default=None, help="Write success marker")
    g.add_argument("--btp-bluetoothctl-cmd", default=None, help="bluetoothctl command")
    g.add_argument("--btp-echo-timeout", default=None, help="Echo marker wait timeout")
    g.add_argument(
        "--btp-gatt-method",
        default=None,
        choices=["echo", "returncode"],
        help="GATT write verification method: 'echo' (default) or 'returncode' (original one-shot subprocess)",
    )

    g = p.add_argument_group("Cached Subprocess")
    g.add_argument("--cmd-default-timeout", default=None, help="Shell command timeout")
    g.add_argument("--cmd-default-ttl", type=float, default=None, help="Cache TTL, 0 disables")
    g.add_argument("--cmd-cache-max-size", type=int, default=None, help="LRU cache size")

    g = p.add_argument_group("Cleanup")
    g.add_argument("--cleanup-signal", default=None, help="Kill signal for zombie ASHA")
    g.add_argument("--cleanup-proc-name", default=None, help="Process name to kill")

    g = p.add_argument_group("Packet Loss Adjuster")
    g.add_argument("--pl-threshold", type=int, default=None, help="Consecutive losses before adjust")
    g.add_argument("--pl-step", type=int, default=None, help="ms per adjustment")
    g.add_argument("--pl-max-latency", type=int, default=None, help="Upper latency bound")
    g.add_argument(
        "--pl-reset-on-reconnect", action=argparse.BooleanOptionalAction, default=None, help="Reset on reconnect"
    )
    g.add_argument("--pl-affect-sink", default=None, help="Which sink: asha/bt/both")
    g.add_argument("--pl-cooldown", default=None, help="Seconds between adjusts")
    g.add_argument("--pl-history-size", type=int, default=None, help="Packet loss history window size")
    g.add_argument("--pl-drift-limit", type=float, default=None, help="Drift rate threshold")
    g.add_argument("--pl-spike-threshold", type=float, default=None, help="Spike rate threshold")
    g.add_argument("--pl-spike-count", type=int, default=None, help="Spike count threshold")

    g = p.add_argument_group("Audio Combiner")
    g.add_argument("--lat1", type=int, default=None, help="ASHA loopback latency ms")
    g.add_argument("--lat2", type=int, default=None, help="BT loopback latency ms")
    g.add_argument("--sink1", default=None, help="ASHA null sink name")
    g.add_argument("--sink2", default=None, help="BT null sink name")
    g.add_argument("--target1", default=None, help="ASHA real sink target")
    g.add_argument("--target2", default=None, help="BT real sink target")
    g.add_argument("--desc1", default=None, help="ASHA sink description")
    g.add_argument("--desc2", default=None, help="BT sink description")
    g.add_argument("--desc3", default=None, help="Combined sink description")
    g.add_argument("--comb", default=None, help="Combined sink name")
    g.add_argument("--chan1", default=None, help="ASHA channel map: both/left/right")
    g.add_argument("--chan2", default=None, help="BT channel map: both/left/right")
    g.add_argument("--monitor-interval", default=None, help="Monitor loop interval")
    g.add_argument("--sink-wait-timeout", default=None, help="Sink appearance timeout")
    g.add_argument("--sink-poll-interval", default=None, help="Sink poll interval")
    g.add_argument("--sink-ttl", default=None, help="pactl list cache TTL")
    g.add_argument("--loopback-volume", default=None, help="Optional loopback volume argument; empty (default) omits it")
    g.add_argument("--pactl-cmd", default=None, help="pactl command")
    g.add_argument("--module-null-sink", default=None, help="Null sink module")
    g.add_argument("--module-loopback", default=None, help="Loopback module")
    g.add_argument("--module-combine-sink", default=None, help="Combine sink module")
    g.add_argument("--channel-map-left", default=None, help="Left channel map")
    g.add_argument("--channel-map-right", default=None, help="Right channel map")
    g.add_argument("--join-timeout", default=None, help="Monitor thread join timeout")
    g.add_argument(
        "--reset-latency-on-reconnect", action=argparse.BooleanOptionalAction, default=None, help="Reset latencies to the configured values on every device connection (first connections included)"
    )

    g = p.add_argument_group("Regex Patterns")
    g.add_argument("--re-ring-pattern", default=None, help="Ring Occupancy regex")
    g.add_argument("--re-device-pattern", default=None, help="Device line regex")
    g.add_argument("--re-new-pattern", default=None, help="[NEW] Device regex")
    g.add_argument("--re-chg-pattern", default=None, help="[CHG] Device Name regex")
    g.add_argument("--re-mac-pattern", default=None, help="MAC validation regex")
    g.add_argument("--re-crit-pattern", default=None, help="Critical error regex")
    g.add_argument("--re-ready-pattern", default=None, help="Ready state regex")
    g.add_argument("--re-remove-pattern", default=None, help="Device removal regex")

    g = p.add_argument_group("Stream Parser")
    g.add_argument("--parser-line-delim", default=None, help="Line delimiter")
    g.add_argument("--parser-decode-errors", default=None, help="decode() error mode")
    g.add_argument("--parser-remove-marker", default=None, help="Removal line marker")
    g.add_argument("--parser-ring-marker", default=None, help="Ring stats marker")
    g.add_argument("--parser-ready-marker", default=None, help="Ready callback marker")
    g.add_argument("--parser-state-marker", default=None, help="State change marker")
    g.add_argument("--parser-paused-marker", default=None, help="PAUSED state marker")
    g.add_argument("--parser-streaming-marker", default=None, help="STREAMING state marker")
    g.add_argument("--parser-connected-false-marker", default=None, help="Line marker that re-arms the GATT one-shot (default 'Connected: false')")

    g = p.add_argument_group("Log Colors")
    for c in [
        "COLOR_INFO",
        "COLOR_WARN",
        "COLOR_ERR",
        "COLOR_DEBUG",
        "COLOR_CONFIG",
        "COLOR_ASHA",
        "COLOR_GATT",
        "COLOR_AUDIO",
        "COLOR_RECONN",
        "COLOR_DELAY",
        "COLOR_GTK",
        "COLOR_CONN_INFO",
        "COLOR_CONN_SUCCESS",
        "COLOR_CONN_ERROR",
        "COLOR_CONN_WARNING",
        "COLOR_DEV_PRIMARY",
        "COLOR_DEV_SECONDARY",
        "COLOR_DEV_DEVICE",
        "COLOR_PKTLOSS",
    ]:
        g.add_argument(f"--{c.lower().replace('_', '-')}", default=None, help=f"{c} color")

    g = p.add_argument_group("Timeouts")
    g.add_argument("--gtk-widget-timeout", type=float, default=None, help="GTK widget creation timeout")
    g.add_argument("--gtk-poll-interval", type=float, default=None, help="GTK widget poll interval")
    g.add_argument("--gtk-restart-timeout", type=float, default=None, help="GTK restart close timeout")
    g.add_argument("--gtk-join-timeout", type=float, default=None, help="GTK thread join timeout")
    g.add_argument("--btpool-circuit-cooldown", type=float, default=None, help="Bluetoothctl pool circuit cooldown")
    g.add_argument("--asha-terminate-wait", type=float, default=None, help="ASHA terminate wait timeout")
    g.add_argument("--asha-post-kill-wait", type=float, default=None, help="ASHA post-SIGKILL wait timeout")
    g.add_argument("--dbus-worker-join-timeout", type=float, default=None, help="DBus worker join timeout")
    g.add_argument("--dbus-pair-timeout", type=float, default=None, help="DBus pair timeout")
    g.add_argument("--bt-ad-join-timeout", type=float, default=None, help="Bluetooth advertisement thread join timeout")
    g.add_argument("--async-loop-join-timeout", type=float, default=None, help="Async loop thread join timeout")
    g.add_argument("--lock-pid-threshold", type=float, default=None, help="Lock manager PID reuse threshold")

    g = p.add_argument_group("ASHA Startup")
    g.add_argument(
        "--wrapper-cmd",
        type=str,
        default=None,
        nargs="*",
        help="Wrapper command (default: stdbuf -oL). Use empty to disable.",
    )
    g.add_argument(
        "--auto-build",
        action=argparse.BooleanOptionalAction,
        dest="auto_build",
        default=None,
        help="Auto clone/build ASHA",
    )
    g.add_argument(
        "--auto-setcap",
        action=argparse.BooleanOptionalAction,
        dest="auto_setcap",
        default=None,
        help="Automatically run setcap after build (requires sudo)",
    )
    g.add_argument(
        "--verify-commit",
        action=argparse.BooleanOptionalAction,
        default=None,
        dest="verify_commit",
        help="Verify the cloned repository commit matches APP.EXPECTED_COMMIT before building (default: True).",
    )
    g.add_argument(
        "--allow-mac-replacement",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Allow same-name MAC replacement",
    )
    g.add_argument(
        "--secondary-max-connections", type=int, default=None, help="Max secondary connections (0 = unlimited/legacy)"
    )
    g.add_argument(
        "--delay-seconds-key",
        default=None,
        help="Env var name for connection delay (default: ASHA_DELAY_CONNECTION_SECONDS)",
    )
    g.add_argument(
        "--use-dbus",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Use BlueZ D-Bus API instead of bluetoothctl text parsing",
    )

    # Every registered setting has a canonical --section-key spelling. Keep
    # historical aliases, but never let an absent argument mask file config.
    # catalog (not settings) so --help does not import the settings dataclasses.
    from .config.catalog import configuration_options
    catalogs = {name: p.add_argument_group(name) for name in (
        'Normal user configuration', 'Advanced configuration',
        'Internal/debug tuning', 'Compatibility aliases')}
    normal = {'GTK.GATT.RESOLUTION_STRATEGY', 'APP.CONFIG_PATH', 'APP.PRIMARY_DEVICES', 'APP.SECONDARY_DEVICES',
              'APP.MAX_DEVICES', 'APP.PRIMARY_ONLY', 'APP.SECONDARY_ONLY',
              'APP.LOUDNESS', 'APP.RECONNECT', 'GTK.ENABLED', 'AUDIO.ENABLED',
              'AUDIO.LAT1', 'AUDIO.LAT2', 'AUDIO.SAVE_ON_APPLY',
              'GATT.ALLOW', 'GATT.VOLUME_VALUE', 'GATT.VOLUME_SEC_VALUE',
              'DELAY.CONNECTION_ENABLED', 'DELAY.CONNECTION_SECONDS',
              'PL.ENABLED', 'PERSIST.LATENCIES_ENABLED', 'PERSIST.VOLUMES_ENABLED',
              'ASHA.PERSIST_ON_EXIT', 'CONTROLLER.OFF_ON_EXIT', 'CONTROLLER.RESTART_ENABLED',
              'APP.PAIR_TRUST_ALL', 'APP.PAIR_TRUST_MACS', 'APP.ENABLE_BLUETOOTH', 'APP.MANUAL_PAIRING'}
    def group_for(key):
        if key in normal:
            return catalogs['Normal user configuration']
        if key.split('.')[0] in ('REGEX', 'PARSER', 'LOG', 'SNAP', 'ENV', 'PROCESS', 'CMD', 'PP', 'ASHA_BUILD'):
            return catalogs['Internal/debug tuning']
        return catalogs['Advanced configuration']
    by_dest = {action.dest: action for action in p._actions}
    for option in configuration_options():
        action = by_dest.get(option.cli_dest)
        if action is not None:
            action.default = None
            if option.cli_flag not in action.option_strings:
                for group in p._action_groups:
                    if action in group._group_actions:
                        group._group_actions.remove(action)
                catalogs['Compatibility aliases']._group_actions.append(action)
                action.help = (action.help or '') + f' [alias for {option.canonical_cli_flag}]'
            else:
                for group in p._action_groups:
                    if action in group._group_actions:
                        group._group_actions.remove(action)
                group_for(option.key)._group_actions.append(action)
        if option.cli_flag in p._option_string_actions:
            # Existing spelling already resolves to the same canonical key.
            continue
        kwargs = dict(dest=option.cli_dest, default=None,
                      help=f'{option.key}; ENV {option.env_name}; default {option.default!r}'.replace('%', '%%'))
        if option.key == 'GTK.GATT.RESOLUTION_STRATEGY':
            kwargs['help'] += '; allowed: connection_scoped_cache, fresh_per_write; restart to apply'
        if isinstance(option.default, bool):
            kwargs['action'] = argparse.BooleanOptionalAction
        elif isinstance(option.default, list):
            kwargs['type'] = _config_list
        # Older canonical spelling (--section-key): kept, listed as a compatibility alias of the
        # hierarchical flag registered below.
        catalogs['Compatibility aliases'].add_argument(option.cli_flag, **kwargs)

    # Canonical hierarchical flags: one per setting (registered compatibility-alias ids share their
    # target's flag), stored under their own dest so that, when both spellings are given, the loader
    # deterministically prefers the hierarchical one (see keymap.py). Never registered twice.
    from .config.keymap import is_registered
    from .config.catalog import CONFIG_COMPATIBILITY_KEYS
    alias_ids = set(CONFIG_COMPATIBILITY_KEYS) | {'SCAN.ON_CMD'}
    for option in configuration_options():
        if option.key in alias_ids:
            continue
        flag = option.canonical_cli_flag
        if flag in p._option_string_actions:
            raise RuntimeError(f'canonical CLI flag {flag} for {option.key} is already registered')
        kwargs = dict(dest=option.canonical_cli_dest, default=None,
                      help=(f'{option.canonical_key} (legacy {option.key}); ENV {option.canonical_env_name}; '
                            f'default {option.default!r}').replace('%', '%%'))
        if option.key == 'GTK.GATT.RESOLUTION_STRATEGY':
            kwargs['help'] += '; allowed: connection_scoped_cache, fresh_per_write; restart to apply'
        if isinstance(option.default, bool):
            kwargs['action'] = argparse.BooleanOptionalAction
        elif isinstance(option.default, list):
            kwargs['type'] = _config_list
        group_for(option.key).add_argument(flag, **kwargs)
    return p
