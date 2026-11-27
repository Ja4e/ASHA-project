# DEFAULTS REFERENCE / MINI-WIKI
# ==============================
# This file registers factory defaults; the value below each comment IS its
# default. Normal users should override only needed keys in
# ~/.config/asha_manager/config.json, not edit Python source. Repository
# config.json is a personalized example, NOT this factory configuration.
# Use --config /path/file.json to select another installed configuration.
# Initial precedence: ENV > CLI > loaded JSON > DEFAULTS (ENV.CLI_OVER_ENV = True
# selects CLI > ENV). A registered False or zero is still a real default. Session overlays are separate runtime edits.
# JSON is nested, e.g. {"GTK":{"GATT":{"RESOLUTION_STRATEGY":"fresh_per_write"}}}.
# JSON has no comments: do not paste these comments into config.json.
#
# Every registered option has a [DOTTED.KEY] entry and canonical CLI/ENV names.
# Existing short/legacy aliases remain available: see --help / CONFIGURATION.md.
# Bool: Python True/False; JSON true/false; ENV true/false, 1/0, yes/no, on/off.
# Canonical boolean CLI: --section-option / --no-section-option.
# Lists: JSON arrays (recommended); simple CLI/ENV lists may be comma-separated.
# Command arrays are argv tokens, NOT shell scripts; keep spaces within one
# token when needed. Command matrices are arrays of argv arrays; use JSON.
# Dictionaries: JSON objects. Strings/regexes must be quoted/escaped in JSON.
# Internal protocol tokens must match the external program, not arbitrary prose.
#
# Validation notes report schema constraints, not additional safety guarantees.
# A missing schema range does NOT make zero/negative/huge values operationally
# sensible. Durations are seconds unless explicitly stated otherwise; latencies
# are milliseconds, buffer limits bytes, excerpt limits characters. Numeric
# operational settings must be finite. Prefer ordinary integer text for counts.
# Only entries marked 'numeric wrapper' accept ConfigValue syntax:
#   2.0 / "2.0" / "static:2.0" = fixed value;
#   "random:1.0,3.0" or "random:1.0-3.0" = sampled range;
#   "random:[1,2,3]" = sampled choice. Integer endpoints select integer samples;
#   use decimal endpoints for fractional seconds. All endpoints/choices must
#   satisfy that entry's range. Sampling is at the consumer's .get() call, often
#   construction time, NOT a promise of a fresh sample on every operation.
#
# Restart after ordinary config edits. No file watcher or general hot reload
# exists. GTK latency Apply/Reset is an established live path; Reset restores
# resolved startup values, not factory values or a disk reread. Changes to
# protocol names, UUIDs, process arguments and GATT strategy need restart.
# RESERVED/UNWIRED means there is no established active effect: these keys are
# retained for compatibility, not newly connected to similarly named controls.
# Budgets belong to their named operations; no single timeout governs everything.
# Bounded joins are not a quiescence guarantee. Existing shutdown-save ordering
# can race late producers (F3); this documentation does not repair that limitation.
# Backend confirmation is not physical Bluetooth/audio success or readback.
#
# Sections: CONTROLLER rfkill recovery; LOCK process/state ownership; LOG output;
# PP/BTP/CMD subprocess transport; PL packet-loss policy; AUDIO routing/latency;
# REGEX/PARSER text protocol; APP orchestration; ENV compatibility/trace controls;
# RECONN/DELAY reconnect policy; GTK/GTK_APP UI/manual GATT; BLACKLIST discovery;
# ASHA/ASHA_BUILD sink lifecycle/build; BT/SCAN/MONITOR discovery/connection;
# GATT automatic writes; ASHA_CONTROL stream Start/Stop commands; RETRY write retry
# policies; BT_CACHE enumeration; PERSIST save/restore;
# MANUAL_PAIR/STARTUP/DBUS operation budgets; SNAP diagnostics; PROCESS reserved.
# See CONFIGURATION.md for examples, alias precedence and persistence caveats.
# The registry is a pure literal structure: no function calls, subscriptions or
# f-strings, so every default is identical in every environment (see
# tests/test_registry_determinism.py). Environment-dependent resolution happens
# at consumption time (for example '{uid}' in LOCK.DIR, expanded by
# LockLocationSettings).

from typing import Any

DEFAULTS: dict[str, Any] = {

    # CONTROLLER -- Bluetooth-wide recovery/exit blocking (opt-in; kernel rfkill authoritative).
    "CONTROLLER": {

        # [CONTROLLER.OFF_ON_EXIT] True requests Bluetooth-wide rfkill blocking on terminal
        # application exit; False leaves this exit policy off. Affects all Bluetooth users, not
        # just ASHA; hardware hard blocks cannot be overridden.
        # Values: True / False.
        # CLI: --controller-off-on-exit | ENV: ASHA_CONTROLLER_OFF_ON_EXIT
        "OFF_ON_EXIT": False,

        # [CONTROLLER.RESTART_ENABLED] True enables Bluetooth-wide off/on recovery after failed
        # primary attempts while no primary is connected; False disables it. Secondary failures do
        # not count. Not a bluetooth.service or audio restart.
        # Values: True / False.
        # CLI: --controller-restart-enabled | ENV: ASHA_CONTROLLER_RESTART_ENABLED
        "RESTART_ENABLED": False,

        # [CONTROLLER.UNBLOCK_ON_FAILURE] True makes one compensating unblock request when a
        # controller recovery fails or cannot be confirmed after it already requested the
        # Bluetooth-wide soft block, so a failed recovery does not leave Bluetooth blocked. Kernel
        # state is re-observed first, only a radio that is still soft-blocked is unblocked, a
        # hardware hard block is never overridden, and the request is never repeated; a failure
        # after the unblock was requested is not compensated and the BlueZ power-on is not retried.
        # False leaves Bluetooth as the failed recovery left it. Recovery stays disabled for the
        # rest of the run either way.
        # Values: True / False.
        # CLI: --controller-unblock-on-failure | ENV: ASHA_CONTROLLER_UNBLOCK_ON_FAILURE
        "UNBLOCK_ON_FAILURE": False,

        # [CONTROLLER.UNBLOCK_ON_LATE_CANCEL] True makes the single compensating unblock of a
        # cancelled recovery also cover a shutdown that cancels it after the block and the adapter
        # off state are confirmed but before the unblock is requested (the final kernel observation
        # and cancel check), so a cancel in that last window does not leave Bluetooth blocked. It
        # follows the same rules as the earlier cancellation window: skipped when
        # CONTROLLER.OFF_ON_EXIT turns Bluetooth off anyway, kernel state re-observed first, never
        # past a hardware hard block, never repeated. False keeps the earlier behavior, where a
        # cancel in that last window leaves the block in place. Affects all Bluetooth users, not
        # just ASHA.
        # Values: True / False.
        # CLI: --controller-unblock-on-late-cancel | ENV: ASHA_CONTROLLER_UNBLOCK_ON_LATE_CANCEL
        "UNBLOCK_ON_LATE_CANCEL": False,

        # [CONTROLLER.FAILURE_THRESHOLD] Count of consecutive completed primary failures needed to
        # request recovery. Success/connected primary clears the failure run; cancellation is not a
        # failed attempt.
        # Values: integer; minimum 1; maximum 100000.
        # CLI: --controller-failure-threshold | ENV: ASHA_CONTROLLER_FAILURE_THRESHOLD
        "FAILURE_THRESHOLD": 3,

        # [CONTROLLER.MAX_RESTARTS] Maximum controller recovery cycles per application run; 0 means
        # unlimited. Still subject to primary-connected and shutdown guards.
        # Values: integer; minimum 0; maximum 100000.
        # CLI: --controller-max-restarts | ENV: ASHA_CONTROLLER_MAX_RESTARTS
        "MAX_RESTARTS": 0,  # 0 = unlimited; otherwise per application run

        # [CONTROLLER.COMMAND_TIMEOUT] Seconds allowed for each rfkill/optional GNOME control
        # command. Availability is checked before mutation; no NetworkManager fallback.
        # Values: number; minimum 0.1; maximum 60.0.
        # CLI: --controller-command-timeout | ENV: ASHA_CONTROLLER_COMMAND_TIMEOUT
        "COMMAND_TIMEOUT": 5.0,

        # [CONTROLLER.STATE_TIMEOUT] Seconds allowed to confirm authoritative kernel rfkill state
        # after a change; timeout is failure, not permission to claim success.
        # Values: number; minimum 0.1; maximum 120.0.
        # CLI: --controller-state-timeout | ENV: ASHA_CONTROLLER_STATE_TIMEOUT
        "STATE_TIMEOUT": 10.0,

        # [CONTROLLER.POLL_INTERVAL] Seconds between controller-state checks; smaller values check
        # more often without overriding STATE_TIMEOUT.
        # Values: number; minimum 0.01; maximum 2.0.
        # CLI: --controller-poll-interval | ENV: ASHA_CONTROLLER_POLL_INTERVAL
        "POLL_INTERVAL": 0.1,

        # [CONTROLLER.GDBUS_COMMAND] argv prefix for optional GNOME rfkill D-Bus calls through
        # gdbus; not the native BlueZ transport. Command availability is probed.
        # Values: list.
        # CLI: --controller-gdbus-command | ENV: ASHA_CONTROLLER_GDBUS_COMMAND
        "GDBUS_COMMAND": ["gdbus"],

        # [CONTROLLER.BUSCTL_COMMAND] argv prefix for optional GNOME rfkill D-Bus calls through
        # busctl. Direct /dev/rfkill is the non-GNOME path when available.
        # Values: list.
        # CLI: --controller-busctl-command | ENV: ASHA_CONTROLLER_BUSCTL_COMMAND
        "BUSCTL_COMMAND": ["busctl"],

        # [CONTROLLER.RFKILL_DEVICE] Kernel rfkill control device opened by controller recovery
        # for radio snapshots and, when mutations are allowed, soft-block changes; normally
        # /dev/rfkill. Read-only unless recovery needs to write. No privilege escalation.
        # Values: nonempty path without NUL; session restart required.
        # CLI: --controller-rfkill-device | ENV: ASHA_CONTROLLER_RFKILL_DEVICE
        "RFKILL_DEVICE": "/dev/rfkill",

        # [CONTROLLER.GNOME_RFKILL_SERVICE] Session-bus name of the GNOME rfkill service that controller recovery
        # probes (NameHasOwner) and, when available, uses to change airplane mode. Kernel rfkill state
        # stays authoritative.
        # Values: D-Bus well-known bus name; session restart required.
        # CLI: --controller-gnome-rfkill-service | ENV: ASHA_CONTROLLER_GNOME_RFKILL_SERVICE
        "GNOME_RFKILL_SERVICE": "org.gnome.SettingsDaemon.Rfkill",

        # [CONTROLLER.GNOME_RFKILL_PATH] Object path of the GNOME rfkill service.
        # Values: D-Bus object path; session restart required.
        # CLI: --controller-gnome-rfkill-path | ENV: ASHA_CONTROLLER_GNOME_RFKILL_PATH
        "GNOME_RFKILL_PATH": "/org/gnome/SettingsDaemon/Rfkill",

        # [CONTROLLER.GNOME_RFKILL_IFACE] Interface that owns the GNOME airplane-mode property.
        # Values: D-Bus interface name; session restart required.
        # CLI: --controller-gnome-rfkill-iface | ENV: ASHA_CONTROLLER_GNOME_RFKILL_IFACE
        "GNOME_RFKILL_IFACE": "org.gnome.SettingsDaemon.Rfkill",

        # [CONTROLLER.GNOME_AIRPLANE_PROPERTY] Boolean property read to prove GNOME availability and set to block
        # (true) or unblock (false) Bluetooth.
        # Values: D-Bus member name ([A-Za-z_][A-Za-z0-9_]*); session restart required.
        # CLI: --controller-gnome-airplane-property | ENV: ASHA_CONTROLLER_GNOME_AIRPLANE_PROPERTY
        "GNOME_AIRPLANE_PROPERTY": "BluetoothAirplaneMode",

        # [CONTROLLER.GNOME_PROPERTIES_IFACE] Properties interface whose Set method changes the GNOME property
        # (BlueZ calls use DBUS.PROPERTIES_IFACE).
        # Values: D-Bus interface name; session restart required.
        # CLI: --controller-gnome-properties-iface | ENV: ASHA_CONTROLLER_GNOME_PROPERTIES_IFACE
        "GNOME_PROPERTIES_IFACE": "org.freedesktop.DBus.Properties",
    },

    # LOCK -- Single-instance ownership and persisted lock-state; separate from config JSON.
    "LOCK": {
        # [LOCK.CLEANUP_COMMAND_TIMEOUT] Seconds per leftover audio-module unload; timeout is unconfirmed and is not retried.
        # Values: finite seconds >= 0.001; session restart required.
        # CLI: --lock-cleanup-command-timeout | ENV: ASHA_LOCK_CLEANUP_COMMAND_TIMEOUT
        "CLEANUP_COMMAND_TIMEOUT": 10.0,


        # [LOCK.DIR] Directory for the lock and state files; '{uid}' in the value expands to
        # the numeric UID once at startup (alongside '~' expansion), so the registered default
        # is the same text for every user and generated configuration artifacts stay
        # environment-independent. A relative path is relative to the working directory.
        # Bootstrap creates it (makedirs, before the lock manager exists); use a writable
        # private directory, not a shared world-writable path.
        # Values: nonempty path without NUL; session restart required.
        # CLI: --lock-dir | ENV: ASHA_LOCK_DIR
        "DIR": "/run/user/{uid}/asha_manager",

        # [LOCK.FILE] Lock filename joined to LOCK.DIR; flock on it enforces single-instance
        # ownership. Changing it can permit a separate instance, so coordinate all launchers.
        # An absolute name replaces LOCK.DIR; a name with directory parts needs an existing
        # directory. Must differ from LOCK.STATE_FILE and from the state writer's temporary file.
        # Values: file name without NUL whose final component is not empty, '.' or '..'; session restart required.
        # CLI: --lock-file | ENV: ASHA_LOCK_FILE
        "FILE": "process.lock",

        # [LOCK.STATE_FILE] State JSON filename joined to LOCK.DIR; stores PID/start identity,
        # module IDs, remembered volumes and latencies, replaced atomically through
        # STATE_FILE + LOCK.STATE_TMP_SUFFIX. Not the installed config file.
        # Values: file name without NUL whose final component is not empty, '.' or '..', different from LOCK.FILE; session restart required.
        # CLI: --lock-state-file | ENV: ASHA_LOCK_STATE_FILE
        "STATE_FILE": "process.state",

        # [LOCK.PERMS] Octal text parsed with int(text, 8), e.g. '0o600', '600' or '0600': the
        # mode for creating the lock file (the umask applies) and the exact chmod of the state
        # file. Text that cannot be parsed uses FALLBACK_PERMS and logs a warning; a parsed mode
        # must keep owner read/write. Do not expose private process state.
        # Values: octal string for a mode 0..0o777 that includes 0o600; session restart required.
        # CLI: --lock-perms | ENV: ASHA_LOCK_PERMS
        "PERMS": "0o600",

        # [LOCK.FLUSH_DELAY] Idle condition-wait timeout and sleep after a failed state write;
        # numeric wrapper sampled once per lock manager. Notification can wake the wait
        # early; this is not a guaranteed write-coalescing delay or config-save cooldown.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --lock-flush-delay | ENV: ASHA_LOCK_FLUSH_DELAY
        "FLUSH_DELAY": "random:0.05,0.2",

        # [LOCK.VERSION] Version text recorded in lock-state metadata; not an application feature
        # switch or migration engine.
        # Values: string.
        # CLI: --lock-version | ENV: ASHA_LOCK_VERSION
        "VERSION": "3.0",

        # [LOCK.MARK_RESTART_FLAG] True allows marking restart state before restart handoff; False
        # skips that flag update. Does not disable lock ownership itself.
        # Values: True / False.
        # CLI: --lock-mark-restart-flag | ENV: ASHA_LOCK_MARK_RESTART_FLAG
        "MARK_RESTART_FLAG": True,

        # [LOCK.REMOVE_ON_EXIT] True removes the lock file on release and removes state only when
        # that release also requests remove_state=True; restart handoff can retain state. False
        # keeps these files. File existence is not a held flock.
        # Values: True / False.
        # CLI: --lock-remove-on-exit | ENV: ASHA_LOCK_REMOVE_ON_EXIT
        "REMOVE_ON_EXIT": True,

        # [LOCK.FALLBACK_PERMS] Integer mode used if PERMS cannot be parsed; 0o600 in Python is 384
        # in JSON. Fallback permissions, not a retry policy.
        # Values: integer 0..511 (0o777) that keeps owner read/write (0o600); session restart required.
        # CLI: --lock-fallback-perms | ENV: ASHA_LOCK_FALLBACK_PERMS
        "FALLBACK_PERMS": 0o600,

        # [LOCK.DIR_PERMS] Integer mode applied with chmod to LOCK.DIR at every start, also when
        # the directory already exists; chmod errors (e.g. another owner) are ignored and
        # intermediate directories keep the default mode. 0o700 in Python is 448 in JSON.
        # Values: integer 0..511 (0o777) that keeps owner read/write/search (0o700); session restart required.
        # CLI: --lock-dir-perms | ENV: ASHA_LOCK_DIR_PERMS
        "DIR_PERMS": 0o700,

        # [LOCK.PID_REUSE_THRESHOLD] Seconds of tolerance when comparing the saved start time
        # with a live PID's creation time to detect PID reuse, before a previous instance may
        # receive CLEANUP.SIGNAL. The saved time is taken at lock-manager construction, after
        # interpreter start, so a smaller value can refuse a genuine stale owner.
        # Values: finite number >= 0 (negative values used to refuse every signal).
        # CLI: --lock-pid-reuse-threshold | ENV: ASHA_LOCK_PID_REUSE_THRESHOLD
        "PID_REUSE_THRESHOLD": 1.0,

        # [LOCK.FLUSH_THREAD_JOIN_TIMEOUT] Seconds to wait for the lock-state flush thread during
        # release; bounded wait does not prove every producer has stopped.
        # Values: number; minimum 0.1; maximum 60.0.
        # CLI: --lock-flush-thread-join-timeout | ENV: ASHA_LOCK_FLUSH_THREAD_JOIN_TIMEOUT
        "FLUSH_THREAD_JOIN_TIMEOUT": 2.0,

        # [LOCK.STATE_TMP_SUFFIX] Suffix for the temporary state file used before atomic
        # replacement; nonempty suffix without path separators/NUL. Empty uses .tmp.
        # Values: string.
        # CLI: --lock-state-tmp-suffix | ENV: ASHA_LOCK_STATE_TMP_SUFFIX
        "STATE_TMP_SUFFIX": ".tmp",

        # [LOCK.OWNER_CMDLINE_MARKERS] Substrings of a command-line argument that identify a previous instance
        # of this application; a recorded lock owner is signalled only if some argument contains one
        # of these or ends with one of OWNER_CMDLINE_SUFFIXES (besides the PID-reuse and executable
        # guards). Empty lists on both keys mean the owner is never signalled.
        # Values: list of nonempty NUL-free strings; session restart required.
        # CLI: --lock-owner-cmdline-markers | ENV: ASHA_LOCK_OWNER_CMDLINE_MARKERS
        "OWNER_CMDLINE_MARKERS": ["asha_manager"],

        # [LOCK.OWNER_CMDLINE_SUFFIXES] Command-line argument endings that identify a previous instance (see
        # OWNER_CMDLINE_MARKERS), e.g. a `python -m` entry point.
        # Values: list of nonempty NUL-free strings; session restart required.
        # CLI: --lock-owner-cmdline-suffixes | ENV: ASHA_LOCK_OWNER_CMDLINE_SUFFIXES
        "OWNER_CMDLINE_SUFFIXES": ["__main__.py"],

        # [LOCK.STATE_ENCODING] Text codec for reading and writing the lock-state JSON file. The written JSON
        # is ASCII-escaped, so any ASCII-compatible codec reads it back.
        # Values: Python text codec name that encodes ASCII unchanged; session restart required.
        # CLI: --lock-state-encoding | ENV: ASHA_LOCK_STATE_ENCODING
        "STATE_ENCODING": "utf-8",

        # [LOCK.GUI_REOPEN_SIGNAL] Python signal-module name sent to a lock-holding instance to
        # request GUI reopening. Supports available SIGUSR1/SIGUSR2 only; shutdown and
        # uncatchable signals reject. All cooperating instances must use the same setting.
        # Values: string.
        # CLI: --lock-gui-reopen-signal | ENV: ASHA_LOCK_GUI_REOPEN_SIGNAL
        "GUI_REOPEN_SIGNAL": "SIGUSR1",
    },

    # LOG -- Logging presentation; protocol-sensitive formats and optional colors.
    "LOG": {

        # [LOG.FORMAT] Python logging %-style record format; placeholders such as %(asctime)s,
        # %(levelname)s and %(message)s must remain valid.
        # Values: string.
        # CLI: --log-format | ENV: ASHA_LOG_FORMAT
        "FORMAT": "%(asctime)s [%(levelname)s] %(message)s",

        # [LOG.DATE_FORMAT] strftime-style timestamp format used by logging, e.g. %H:%M:%S. Changes
        # display only, not timeout clocks.
        # Values: string.
        # CLI: --log-date-format | ENV: ASHA_LOG_DATE_FORMAT
        "DATE_FORMAT": "%H:%M:%S",

        # [LOG.CMD_ERROR_PREVIEW_CHARS] Maximum characters of failed-command output included in
        # subprocess-cache error logging; not an I/O buffer size.
        # Values: integer; minimum 20; maximum 10000.
        # CLI: --log-cmd-error-preview-chars | ENV: ASHA_LOG_CMD_ERROR_PREVIEW_CHARS
        "CMD_ERROR_PREVIEW_CHARS": 200,

        # [LOG.COLOR_INFO] Terminal color for info messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-info | ENV: ASHA_LOG_COLOR_INFO
        "COLOR_INFO": "GREEN",

        # [LOG.COLOR_WARN] Terminal color for warn messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-warn | ENV: ASHA_LOG_COLOR_WARN
        "COLOR_WARN": "YELLOW",

        # [LOG.COLOR_ERR] Terminal color for err messages. Colorama Fore names: BLACK, RED, GREEN,
        # YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-err | ENV: ASHA_LOG_COLOR_ERR
        "COLOR_ERR": "RED",

        # [LOG.COLOR_DEBUG] Terminal color for debug messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-debug | ENV: ASHA_LOG_COLOR_DEBUG
        "COLOR_DEBUG": "CYAN",

        # [LOG.COLOR_CONFIG] Terminal color for config messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-config | ENV: ASHA_LOG_COLOR_CONFIG
        "COLOR_CONFIG": "MAGENTA",

        # [LOG.COLOR_ASHA] Terminal color for asha messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-asha | ENV: ASHA_LOG_COLOR_ASHA
        "COLOR_ASHA": "BLUE",

        # [LOG.COLOR_GATT] Terminal color for gatt messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-gatt | ENV: ASHA_LOG_COLOR_GATT
        "COLOR_GATT": "CYAN",

        # [LOG.COLOR_AUDIO] Terminal color for audio messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-audio | ENV: ASHA_LOG_COLOR_AUDIO
        "COLOR_AUDIO": "MAGENTA",

        # [LOG.COLOR_RECONN] Terminal color for reconn messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-reconn | ENV: ASHA_LOG_COLOR_RECONN
        "COLOR_RECONN": "MAGENTA",

        # [LOG.COLOR_DELAY] Terminal color for delay messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-delay | ENV: ASHA_LOG_COLOR_DELAY
        "COLOR_DELAY": "CYAN",

        # [LOG.COLOR_GTK] Terminal color for gtk messages. Colorama Fore names: BLACK, RED, GREEN,
        # YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-gtk | ENV: ASHA_LOG_COLOR_GTK
        "COLOR_GTK": "CYAN",

        # [LOG.COLOR_CONN_INFO] Terminal color for conn info messages. Colorama Fore names: BLACK,
        # RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-conn-info | ENV: ASHA_LOG_COLOR_CONN_INFO
        "COLOR_CONN_INFO": "BLUE",

        # [LOG.COLOR_CONN_SUCCESS] Terminal color for conn success messages. Colorama Fore names:
        # BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-conn-success | ENV: ASHA_LOG_COLOR_CONN_SUCCESS
        "COLOR_CONN_SUCCESS": "GREEN",

        # [LOG.COLOR_CONN_ERROR] Terminal color for conn error messages. Colorama Fore names:
        # BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-conn-error | ENV: ASHA_LOG_COLOR_CONN_ERROR
        "COLOR_CONN_ERROR": "RED",

        # [LOG.COLOR_CONN_WARNING] Terminal color for conn warning messages. Colorama Fore names:
        # BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-conn-warning | ENV: ASHA_LOG_COLOR_CONN_WARNING
        "COLOR_CONN_WARNING": "YELLOW",

        # [LOG.COLOR_DEV_PRIMARY] Terminal color for dev primary messages. Colorama Fore names:
        # BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-dev-primary | ENV: ASHA_LOG_COLOR_DEV_PRIMARY
        "COLOR_DEV_PRIMARY": "GREEN",

        # [LOG.COLOR_DEV_SECONDARY] Terminal color for dev secondary messages. Colorama Fore names:
        # BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-dev-secondary | ENV: ASHA_LOG_COLOR_DEV_SECONDARY
        "COLOR_DEV_SECONDARY": "YELLOW",

        # [LOG.COLOR_DEV_DEVICE] Terminal color for dev device messages. Colorama Fore names:
        # BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-dev-device | ENV: ASHA_LOG_COLOR_DEV_DEVICE
        "COLOR_DEV_DEVICE": "BLUE",

        # [LOG.COLOR_PKTLOSS] Terminal color for pktloss messages. Colorama Fore names: BLACK, RED,
        # GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE,
        # LIGHTBLACK_EX/LIGHTRED_EX/LIGHTGREEN_EX/LIGHTYELLOW_EX/LIGHTBLUE_EX/LIGHTMAGENTA_EX/LIGHTCYAN_EX/LIGHTWHITE_EX,
        # RESET. Empty/unknown names or unavailable colorama yield no color; log level is
        # unchanged.
        # Values: string.
        # CLI: --log-color-pktloss | ENV: ASHA_LOG_COLOR_PKTLOSS
        "COLOR_PKTLOSS": "YELLOW",
    },

    # PP -- Persistent CLI subprocess I/O; not native D-Bus or the ASHA sink reader.
    # The pool captures immutable source recipes before resources. Replacements and
    # partial restarts retain those sources; five timing wrappers still sample per
    # new child. Reconstruct the session to apply source changes.
    "PP": {
        # [PP.ENCODING] Text encoding for persistent-child stdin and stdout. Supported
        # canonical codecs are utf-8, ascii and iso8859-1 (their Python aliases work).
        # Default pins both directions to the reader's historical UTF-8 encoding.
        # Values: utf-8, ascii or iso8859-1, or a Python alias of one of them.
        # CLI: --pp-encoding | ENV: ASHA_PP_ENCODING
        "ENCODING": "utf-8",

        # [PP.DECODE_ERRORS] Output decoding policy. Strict output errors invalidate the transport;
        # stdin encoding is always strict.
        # Values: replace, ignore or strict.
        # CLI: --pp-decode-errors | ENV: ASHA_PP_DECODE_ERRORS
        "DECODE_ERRORS": "replace",

        # [PP.RESPONSE_DELIMITER] Complete output-line delimiter. Input command framing is
        # independently controlled by COMMAND_TERMINATOR.
        # Values: LF or CRLF only.
        # CLI: --pp-response-delimiter | ENV: ASHA_PP_RESPONSE_DELIMITER
        "RESPONSE_DELIMITER": "\n",

        # [PP.COMMAND_TERMINATOR] Terminator appended once to each command. Select only a framing
        # convention supported by the configured child executable.
        # Values: LF or CRLF.
        # CLI: --pp-command-terminator | ENV: ASHA_PP_COMMAND_TERMINATOR
        "COMMAND_TERMINATOR": "\n",


        # [PP.DRAIN_TIMEOUT] Seconds allowed to drain initial/pending interactive-child output.
        # Combined with DRAIN_MAX_LINES; does not confirm command success.
        # Values: number; minimum 0.01; maximum 10.0; numeric wrapper (see header).
        # CLI: --pp-drain-timeout | ENV: ASHA_PP_DRAIN_TIMEOUT
        "DRAIN_TIMEOUT": "random:0.3,0.7",

        # [PP.DRAIN_MAX_LINES] Stop reading more drain chunks after this many complete lines.
        # Checked between chunks, so the final chunk may cross the threshold; 0 disables draining.
        # Values: nonnegative integer, at most sys.maxsize.
        # CLI: --pp-drain-max-lines | ENV: ASHA_PP_DRAIN_MAX_LINES
        "DRAIN_MAX_LINES": 50,

        # [PP.READ_TIMEOUT] Default seconds allowed for an interactive command response unless the
        # caller supplies its own timeout.
        # Values: number; minimum 0.01; maximum 10.0; numeric wrapper (see header).
        # CLI: --pp-read-timeout | ENV: ASHA_PP_READ_TIMEOUT
        "READ_TIMEOUT": "random:4.0,6.0",

        # [PP.MAX_LINES] Maximum complete lines returned by an interactive response read;
        # 0 disables collection. Extra prefetched text is retained, not returned beyond the cap.
        # Hitting a limit does not establish device success.
        # Values: integer, 0..sys.maxsize.
        # CLI: --pp-max-lines | ENV: ASHA_PP_MAX_LINES
        "MAX_LINES": 200,

        # [PP.SELECT_TIMEOUT] Seconds per select() slice while reading/draining persistent
        # subprocess output; affects responsiveness, not the overall response budget.
        # Values: number; minimum 0.01; maximum 10.0; numeric wrapper (see header).
        # CLI: --pp-select-timeout | ENV: ASHA_PP_SELECT_TIMEOUT
        "SELECT_TIMEOUT": "random:0.03,0.08",

        # [PP.SEND_SLEEP] Seconds of post-send pacing before reading a requested response marker in
        # send(); 0 removes that sleep. Sends without a wait_for marker and send_quiet housekeeping
        # do not use this pause.
        # Values: number; minimum 0.0; maximum 10.0; numeric wrapper (see header).
        # CLI: --pp-send-sleep | ENV: ASHA_PP_SEND_SLEEP
        "SEND_SLEEP": "random:0.05,0.15",

        # [PP.TERMINATE_WAIT] Seconds for each persistent-child wait: after terminate and, on
        # timeout, again after kill. Not a combined shutdown deadline; separate from ASHA.
        # Values: number; minimum 0.0; maximum 30.0; numeric wrapper (see header).
        # CLI: --pp-terminate-wait | ENV: ASHA_PP_TERMINATE_WAIT
        "TERMINATE_WAIT": "random:1.5,3.0",

        # [PP.BUF_SIZE] Popen text-stream buffer size: 0 unbuffered request, 1 line buffering, -1
        # platform default, larger positive values requested buffer size. Pipe behavior still
        # depends on the child.
        # Values: integer -1..sys.maxsize (-1 platform default, 0 unbuffered, 1 line
        # buffering).
        # CLI: --pp-buf-size | ENV: ASHA_PP_BUF_SIZE
        "BUF_SIZE": 1,

        # [PP.CLOSE_FDS] True closes unrelated file descriptors in interactive subprocesses; False
        # permits eligible descriptor inheritance. Keep True unless intentionally coordinating fds.
        # Values: True / False.
        # CLI: --pp-close-fds | ENV: ASHA_PP_CLOSE_FDS
        "CLOSE_FDS": True,

        # [PP.PRE_SEND_DRAIN] Seconds spent draining pending output before sending an interactive
        # command; separate from initial DRAIN_TIMEOUT. 0 skips this I/O wait.
        # Values: finite nonnegative number; not a random wrapper.
        # CLI: --pp-pre-send-drain | ENV: ASHA_PP_PRE_SEND_DRAIN
        "PRE_SEND_DRAIN": 0.1,

        # [PP.READ_BUF_SIZE] Bytes requested per os.read of interactive child output; use a
        # positive practical size. Not the ASHA reader buffer.
        # Values: integer 1..sys.maxsize.
        # CLI: --pp-read-buf-size | ENV: ASHA_PP_READ_BUF_SIZE
        "READ_BUF_SIZE": 4096,
    },

    # BTP -- bluetoothctl pool transactions, readiness and command/output protocol.
    "BTP": {

        # [BTP.MAX_WORKERS] Maximum retained persistent bluetoothctl processes in the GATT pool;
        # not an in-flight concurrency cap. Frozen policy; session reconstruction required.
        # Values: integer; minimum 1; maximum 32.
        # CLI: --btp-max-workers | ENV: ASHA_BTP_MAX_WORKERS
        "MAX_WORKERS": 3,

        # [BTP.GATT_TIMEOUT] Default seconds for the pool's GATT transaction/connect phase; callers
        # may override. Also fallback readiness-wait cap when SERVICES_RESOLVED_TIMEOUT is empty.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --btp-gatt-timeout | ENV: ASHA_BTP_GATT_TIMEOUT
        "GATT_TIMEOUT": "random:6.0,10.0",

        # [BTP.SERVICES_RESOLVED_TIMEOUT] String containing seconds or a numeric wrapper; empty
        # string uses GATT_TIMEOUT. Upper bound for the pool's discovery-readiness wait, not GTK
        # cache admission. 0 skips the wait.
        # Values: string; minimum 0.0; numeric wrapper (see header); empty string allowed.
        # CLI: --btp-services-resolved-timeout | ENV: ASHA_BTP_SERVICES_RESOLVED_TIMEOUT
        "SERVICES_RESOLVED_TIMEOUT": "",

        # [BTP.SERVICES_RESOLVED_UUID_HINT] Service UUID whose presence may act as a practical
        # readiness proxy in the bluetoothctl pool; empty string disables that proxy. GTK
        # connection cache still requires actual Connected AND ServicesResolved.
        # Values: empty, a 16-bit UUID (optionally 0x) or a canonical 128-bit UUID; session restart required.
        # CLI: --btp-services-resolved-uuid-hint | ENV: ASHA_BTP_SERVICES_RESOLVED_UUID_HINT
        "SERVICES_RESOLVED_UUID_HINT": "0000fdf0-0000-1000-8000-00805f9b34fb",

        # [BTP.SELECT_TIMEOUT] Compatibility name for BTP.GATT_SELECT_TIMEOUT: the existing
        # interactive characteristic-selection send budget, not PP.SELECT_TIMEOUT's select()
        # slice. Cross-name ENV > CLI > JSON > defaults; GATT_SELECT_TIMEOUT wins same-tier ties.
        # Validated and sampled once per pool lifetime; session reconstruction required.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --btp-select-timeout | ENV: ASHA_BTP_SELECT_TIMEOUT
        "SELECT_TIMEOUT": "random:0.5,1.5",

        # [BTP.WRITE_DELAY] Seconds of pacing after a confirmed echo-mode write and before the
        # liveness echo; 0 removes that delay. Not GTK trigger timing.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --btp-write-delay | ENV: ASHA_BTP_WRITE_DELAY
        "WRITE_DELAY": "random:0.05,0.15",

        # [BTP.CONNECT_MARKER] Literal bluetoothctl output substring interpreted as connect
        # success; must match the chosen CLI's wording, not a translated UI label. Checked by the
        # connection outcome profile and by BluetoothctlPool before any child. Empty disables
        # this match (never matches) in the connector and in the pool's echo-mode GATT write
        # too. Session restart.
        # Values: NUL-free valid UTF-8 string.
        # CLI: --btp-connect-marker | ENV: ASHA_BTP_CONNECT_MARKER
        "CONNECT_MARKER": "Connection successful",

        # [BTP.ALREADY_CONNECTED_MARKER] Literal output substring accepted when a connect finds the
        # device already connected. Checked by the connection outcome profile and by
        # BluetoothctlPool before any child. Empty disables this match (never matches) in the
        # connector and in the pool's echo-mode GATT write too.
        # Session restart.
        # Values: NUL-free valid UTF-8 string.
        # CLI: --btp-already-connected-marker | ENV: ASHA_BTP_ALREADY_CONNECTED_MARKER
        "ALREADY_CONNECTED_MARKER": "already connected",

        # [BTP.IN_PROGRESS_MARKER] Output substring identifying an outstanding BlueZ Connect.
        # Enables outcome polling rather than blindly issuing another connect.
        # Values: string.
        # CLI: --btp-in-progress-marker | ENV: ASHA_BTP_IN_PROGRESS_MARKER
        "IN_PROGRESS_MARKER": "org.bluez.Error.InProgress",

        # [BTP.GATT_SELECT_TIMEOUT] Seconds allowed for interactive characteristic selection in the
        # pool; independent of write/echo budgets.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --btp-gatt-select-timeout | ENV: ASHA_BTP_GATT_SELECT_TIMEOUT
        "GATT_SELECT_TIMEOUT": "random:0.5,1.5",

        # [BTP.GATT_WRITE_TIMEOUT] Seconds allowed for interactive write-success output; an expired
        # wait does not prove the remote write did not happen.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --btp-gatt-write-timeout | ENV: ASHA_BTP_GATT_WRITE_TIMEOUT
        "GATT_WRITE_TIMEOUT": "random:2.0,4.0",

        # [BTP.WRITE_SUCCESS_MARKER] Literal write-success text required by echo-mode pool
        # transactions before the liveness echo. Not physical-volume readback.
        # Values: nonblank single-line text without NUL; session restart required.
        # CLI: --btp-write-success-marker | ENV: ASHA_BTP_WRITE_SUCCESS_MARKER
        "WRITE_SUCCESS_MARKER": "Write successful",

        # [BTP.BLUETOOTHCTL_CMD] argv executable/prefix for bluetoothctl-compatible commands used
        # by connection, discovery and CLI GATT paths. Not a shell command string. Every owner,
        # including BluetoothctlPool, applies the same argv rule.
        # Values: nonempty list of strings without NUL; first element nonempty.
        # CLI: --btp-bluetoothctl-cmd | ENV: ASHA_BTP_BLUETOOTHCTL_CMD
        "BLUETOOTHCTL_CMD": ["bluetoothctl"],

        # [BTP.ECHO_TIMEOUT] Seconds allowed for the post-write echo marker in an interactive pool
        # transaction; tests session liveness rather than reading the characteristic.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --btp-echo-timeout | ENV: ASHA_BTP_ECHO_TIMEOUT
        "ECHO_TIMEOUT": "random:4.0,6.0",

        # [BTP.MARKER_PREFIX] Prefix used to build unique echo transaction markers; choose text
        # unlikely to occur in ordinary device output.
        # Values: nonblank single-line text without NUL; session restart required.
        # CLI: --btp-marker-prefix | ENV: ASHA_BTP_MARKER_PREFIX
        "MARKER_PREFIX": "__ASHA_GATT_WRITE_OK_",

        # [BTP.GATT_METHOD] 'echo' uses persistent interactive sessions, write-success text and an
        # echo marker. 'returncode' runs a one-shot script and uses process exit status; zero exit
        # is weaker evidence. Does not select GTK D-Bus cache strategy.
        # Values: 'echo' or 'returncode'; session restart required.
        # CLI: --btp-gatt-method | ENV: ASHA_BTP_GATT_METHOD
        "GATT_METHOD": "echo",

        # [BTP.CIRCUIT_THRESHOLD] Count of consecutive failed pool GATT transactions that opens its
        # circuit breaker. Frozen positive count; session reconstruction required.
        # Not controller rfkill recovery threshold.
        # Values: positive platform-sized integer.
        # CLI: --btp-circuit-threshold | ENV: ASHA_BTP_CIRCUIT_THRESHOLD
        "CIRCUIT_THRESHOLD": 5,

        # [BTP.CIRCUIT_COOLDOWN] Seconds an open pool circuit refuses transactions before allowing
        # a caller-initiated trial; no automatic resend of an uncertain write.
        # Frozen policy; session reconstruction.
        # Values: finite nonnegative seconds.
        # CLI: --btp-circuit-cooldown | ENV: ASHA_BTP_CIRCUIT_COOLDOWN
        "CIRCUIT_COOLDOWN": 30.0,

        # [BTP.KILL_WAIT_TIMEOUT] Seconds to wait for a killed returncode-mode bluetoothctl process
        # during final cleanup.
        # Values: number; minimum 0.1; maximum 60.0.
        # CLI: --btp-kill-wait-timeout | ENV: ASHA_BTP_KILL_WAIT_TIMEOUT
        "KILL_WAIT_TIMEOUT": 5.0,

        # [BTP.HK_SETTLE] Seconds of output quiescence that can end connect-preparation
        # housekeeping reads early.
        # Values: number; minimum 0.0; maximum 10.0.
        # CLI: --btp-hk-settle | ENV: ASHA_BTP_HK_SETTLE
        "HK_SETTLE": 0.4,

        # [BTP.PAIRED_MARKER] Literal info-output substring indicating Paired=yes for housekeeping;
        # keep consistent with the CLI protocol.
        # Values: string.
        # CLI: --btp-paired-marker | ENV: ASHA_BTP_PAIRED_MARKER
        "PAIRED_MARKER": "Paired: yes",

        # [BTP.BONDED_MARKER] Literal info-output substring indicating Bonded=yes; helps avoid
        # destructive/unnecessary pairing work on existing bonds.
        # Values: string.
        # CLI: --btp-bonded-marker | ENV: ASHA_BTP_BONDED_MARKER
        "BONDED_MARKER": "Bonded: yes",

        # [BTP.TRUSTED_MARKER] Literal info-output substring indicating Trusted=yes; gates trust
        # housekeeping.
        # Values: string.
        # CLI: --btp-trusted-marker | ENV: ASHA_BTP_TRUSTED_MARKER
        "TRUSTED_MARKER": "Trusted: yes",

        # [BTP.DISCOVERABLE_OFF_MARKER] Literal controller-output substring confirming discoverable
        # mode is off during housekeeping.
        # Values: string.
        # CLI: --btp-discoverable-off-marker | ENV: ASHA_BTP_DISCOVERABLE_OFF_MARKER
        "DISCOVERABLE_OFF_MARKER": "Discoverable: no",

        # [BTP.PAIRABLE_OFF_MARKER] Literal controller-output substring confirming pairable mode is
        # off during housekeeping.
        # Values: string.
        # CLI: --btp-pairable-off-marker | ENV: ASHA_BTP_PAIRABLE_OFF_MARKER
        "PAIRABLE_OFF_MARKER": "Pairable: no",

        # [BTP.SERVICES_RESOLVED_POLL_INTERVAL] Seconds between bluetoothctl info polls while
        # waiting for service discovery; the wait cap is separate.
        # Values: number; minimum 0.01; maximum 10.0.
        # CLI: --btp-services-resolved-poll-interval | ENV:
        # ASHA_BTP_SERVICES_RESOLVED_POLL_INTERVAL
        "SERVICES_RESOLVED_POLL_INTERVAL": 0.2,

        # [BTP.DEVICE_NOT_AVAILABLE_MARKER] Literal missing-device evidence during connector
        # connect classification and shared CLI verification. Overrides positive verification
        # text; does not turn an uncertain timeout into observed device absence.
        # Values: nonblank UTF-8 string without NUL; verification markers must not overlap.
        # CLI: --btp-device-not-available-marker | ENV: ASHA_BTP_DEVICE_NOT_AVAILABLE_MARKER
        "DEVICE_NOT_AVAILABLE_MARKER": "not available",

        # [BTP.CONNECT_CMD] Interactive connect verb, followed by MAC; used by the bluetoothctl pool,
        # connector and secondary reconnect. Change only for a compatible replacement CLI.
        # Values: nonblank single-line text without NUL.
        # CLI: --btp-connect-cmd | ENV: ASHA_BTP_CONNECT_CMD
        "CONNECT_CMD": "connect",

        # [BTP.SHOW_CMD] Read-only controller-state query used before discoverable/pairable
        # housekeeping. Output must match the configured state markers.
        # Separate from BT.SHOW_CMD, the manager's one-shot initialization/power query.
        # Values: nonblank single-line UTF-8 text without NUL; session reconstruction.
        # CLI: --btp-show-cmd | ENV: ASHA_BTP_SHOW_CMD
        "SHOW_CMD": "show",

        # [BTP.INFO_CMD] Interactive device-info verb, followed by MAC; output must still match
        # configured markers/regexes.
        # Values: string.
        # CLI: --btp-info-cmd | ENV: ASHA_BTP_INFO_CMD
        "INFO_CMD": "info",

        # [BTP.PAIR_CMD] Interactive pairing verb used by CLI housekeeping, followed by MAC;
        # separate from native manual Pair budgets.
        # Values: string.
        # CLI: --btp-pair-cmd | ENV: ASHA_BTP_PAIR_CMD
        "PAIR_CMD": "pair",

        # [BTP.TRUST_CMD] Interactive trust verb, followed by MAC; does not itself establish a
        # connection.
        # Values: string.
        # CLI: --btp-trust-cmd | ENV: ASHA_BTP_TRUST_CMD
        "TRUST_CMD": "trust",

        # [BTP.DISCOVERABLE_OFF_CMD] Full interactive command line to disable discoverability
        # during eligible post-connect housekeeping.
        # Values: string.
        # CLI: --btp-discoverable-off-cmd | ENV: ASHA_BTP_DISCOVERABLE_OFF_CMD
        "DISCOVERABLE_OFF_CMD": "discoverable off",

        # [BTP.PAIRABLE_OFF_CMD] Full interactive command line to disable pairability during
        # eligible post-connect housekeeping.
        # Values: string.
        # CLI: --btp-pairable-off-cmd | ENV: ASHA_BTP_PAIRABLE_OFF_CMD
        "PAIRABLE_OFF_CMD": "pairable off",

        # [BTP.GATT_SELECT_ATTR_CMD] Interactive characteristic-selection verb, followed by UUID.
        # Custom one-shot SCRIPT_TEMPLATE is independent.
        # Values: string.
        # CLI: --btp-gatt-select-attr-cmd | ENV: ASHA_BTP_GATT_SELECT_ATTR_CMD
        "GATT_SELECT_ATTR_CMD": "gatt.select-attribute",

        # [BTP.GATT_WRITE_CMD] Interactive write verb, followed by configured hex value. Changing
        # it does not change UUID selection or retry policy.
        # Values: string.
        # CLI: --btp-gatt-write-cmd | ENV: ASHA_BTP_GATT_WRITE_CMD
        "GATT_WRITE_CMD": "gatt.write",

        # [BTP.ECHO_CMD] Interactive liveness-echo verb, followed by a generated marker; required
        # by pool echo mode.
        # Values: string.
        # CLI: --btp-echo-cmd | ENV: ASHA_BTP_ECHO_CMD
        "ECHO_CMD": "echo",

        # [BTP.EXIT_CMD] Final one-shot command when GATT.SCRIPT_TEMPLATE equals its canonical
        # default (including an explicitly identical value). Custom templates remain untouched.
        # Literal single-line text, not a format string. Cached profile; session reconstruction.
        # Values: string.
        # CLI: --btp-exit-cmd | ENV: ASHA_BTP_EXIT_CMD
        "EXIT_CMD": "exit",
    },

    # CMD -- Shared cached subprocess helper; per-call overrides take priority.
    "CMD": {

        # [CMD.DEFAULT_TIMEOUT] Default seconds for cached subprocess commands when no
        # per-operation override is supplied; sampled once per immutable command policy.
        # Also normalized for direct cached_cmd use; not a global Bluetooth timeout.
        # Values: number; minimum 0.1; maximum 300.0; numeric wrapper (see header).
        # CLI: --cmd-default-timeout | ENV: ASHA_CMD_DEFAULT_TIMEOUT
        "DEFAULT_TIMEOUT": "random:8.0,12.0",

        # [CMD.DEFAULT_TTL] Allowed age in seconds for successful results within one command-policy
        # owner. 0 bypasses reuse/storage and invalidates that command's older result.
        # Per-call TTLs override it. A fresh attempt invalidates the old result, even on failure.
        # Values: finite nonnegative number.
        # CLI: --cmd-default-ttl | ENV: ASHA_CMD_DEFAULT_TTL
        "DEFAULT_TTL": 0.0,

        # [CMD.CACHE_MAX_SIZE] Maximum successful results retained per command-policy owner.
        # LRU eviction counts entries, not bytes or active subprocess calls; no cross-owner reuse.
        # Policy release allows its cache to be reclaimed. Not a Bluetooth device limit.
        # Values: integer; minimum 1; maximum 100000.
        # CLI: --cmd-cache-max-size | ENV: ASHA_CMD_CACHE_MAX_SIZE
        "CACHE_MAX_SIZE": 256,

        # [CMD.MERGE_STDERR] True merges stderr into captured command output; False discards stderr
        # to DEVNULL (it is not returned separately). This can affect marker parsing and failure
        # diagnostics.
        # Values: True / False.
        # CLI: --cmd-merge-stderr | ENV: ASHA_CMD_MERGE_STDERR
        "MERGE_STDERR": True,

        # [CMD.ENCODING] Text codec for the output of one-shot helper commands: cached commands,
        # bluetoothctl connect and GATT scripts, controller busctl/gdbus, the CLI property reader,
        # the --enable-bluetooth service/rfkill commands and the build revision check. Empty uses
        # the locale's preferred encoding (the historical behavior). Not the persistent
        # bluetoothctl child (PP.ENCODING), the scanner (SCAN.ENCODING) or ASHA output (PARSER.ENCODING).
        # Values: empty or a Python text codec name; session restart required.
        # CLI: --cmd-encoding | ENV: ASHA_CMD_ENCODING
        "ENCODING": "",

        # [CMD.DECODE_ERRORS] Decoding error policy for the same helper-command output. strict
        # (historical) makes undecodable output a command failure; ignore drops and replace
        # substitutes bad bytes.
        # Values: strict, ignore, replace, backslashreplace or surrogateescape; session restart required.
        # CLI: --cmd-decode-errors | ENV: ASHA_CMD_DECODE_ERRORS
        "DECODE_ERRORS": "strict",
    },

    # CLEANUP -- Existing ASHA process discovery/cleanup identifiers.
    "CLEANUP": {

        # [CLEANUP.SIGNAL] Stale-process cleanup signal, normally SIGTERM: sent once to each
        # existing same-user sink found before a new launch, and to a previous application
        # instance that passes every lock identity guard. Separate from the owned-session
        # SHUTDOWN/TERMINATE/FORCE_KILL signals. Resolved once per owner; unknown, empty or
        # numeric names are rejected before effects (they previously fell back to SIGTERM).
        # A delivered signal is not proof of exit.
        # Values: case-insensitive signal.Signals name (aliases such as SIGIOT allowed).
        # CLI: --cleanup-signal | ENV: ASHA_CLEANUP_SIGNAL
        "SIGNAL": "SIGTERM",

        # [CLEANUP.PROC_NAME] Exact psutil process name that also receives CLEANUP.SIGNAL in the
        # pre-launch sweep (same real UID only, never this application). The sweep runs only
        # after a process executing the sink binary itself was found; exit is then confirmed by
        # binary identity only. Empty disables name matching. An overly broad name can target
        # unrelated processes.
        # Values: string without NUL.
        # CLI: --cleanup-proc-name | ENV: ASHA_CLEANUP_PROC_NAME
        "PROC_NAME": "asha_pipewire_sink",
    },

    # PL -- Packet-loss policy: detection, adjustment and reconnect gates.
    "PL": {

        # [PL.ENABLED] True feeds packet-loss adjustment policy; False disables automatic
        # loss-driven adjustment. Does not enable/disable manual latency edits.
        # Values: True / False.
        # CLI: --pl-enabled | ENV: ASHA_PL_ENABLED
        "ENABLED": False,

        # [PL.THRESHOLD] Qualifying loss-event count before an adjustment opportunity, subject to
        # cooldown. Counts samples/events, not raw dropped packets.
        # Values: integer; minimum 1; maximum 100.
        # CLI: --pl-threshold | ENV: ASHA_PL_THRESHOLD
        "THRESHOLD": 3,

        # [PL.STEP] Milliseconds added to each selected sink latency at a qualifying adjustment,
        # capped by MAX_LATENCY.
        # Values: integer; minimum 1; maximum 500.
        # CLI: --pl-step | ENV: ASHA_PL_STEP
        "STEP": 5,

        # [PL.MAX_LATENCY] Millisecond ceiling for automatic upward adjustment; not a universal
        # ceiling replacing GTK's latency range.
        # Values: integer; minimum 0; maximum 500.
        # CLI: --pl-max-latency | ENV: ASHA_PL_MAX_LATENCY
        "MAX_LATENCY": 200,

        # [PL.RESET_ON_RECONNECT] True permits resetting the adjuster's loss history/state after
        # reconnect when it has adjusted; False keeps that history. Distinct from
        # AUDIO.RESET_LATENCY_ON_RECONNECT.
        # Values: True / False.
        # CLI: --pl-reset-on-reconnect | ENV: ASHA_PL_RESET_ON_RECONNECT
        "RESET_ON_RECONNECT": True,

        # [PL.AFFECT_SINK] 'asha' adjusts LAT1; 'bt' adjusts LAT2; 'both' adjusts both. Audio
        # combiner must support applying the result.
        # Values: string; choices 'asha', 'bt', 'both'.
        # CLI: --pl-affect-sink | ENV: ASHA_PL_AFFECT_SINK
        "AFFECT_SINK": "asha",

        # [PL.COOLDOWN] Minimum seconds between qualifying adjustment opportunities; numeric
        # wrapper sampled for the adjuster. Not a connection retry interval.
        # Values: number; minimum 0.0; maximum 300.0; numeric wrapper (see header).
        # CLI: --pl-cooldown | ENV: ASHA_PL_COOLDOWN
        "COOLDOWN": "random:2.0,4.0",

        # [PL.HISTORY_SIZE] Number of samples retained per ring-drop/adapter-drop/silence history.
        # Simple mode permits 0 (no retained history); drift_spike requires at least 2 and
        # rejects smaller capacities before startup. Histories are capacity, not an averaging window.
        # Values: nonnegative platform-sized integer; drift_spike minimum 2.
        # CLI: --pl-history-size | ENV: ASHA_PL_HISTORY_SIZE
        "HISTORY_SIZE": 50,

        # [PL.DRIFT_LIMIT] Counter-delta threshold: drift_spike rejects a sample if all three
        # absolute history deltas are below this value. Counts, not percentages.
        # Values: finite nonnegative counter delta; fractional values supported.
        # CLI: --pl-drift-limit | ENV: ASHA_PL_DRIFT_LIMIT
        "DRIFT_LIMIT": 6,

        # [PL.SPIKE_THRESHOLD] In drift_spike mode, a channel's counter delta must be strictly
        # greater than this count to be a spike.
        # Values: finite nonnegative counter delta; fractional values supported.
        # CLI: --pl-spike-threshold | ENV: ASHA_PL_SPIKE_THRESHOLD
        "SPIKE_THRESHOLD": 20,

        # [PL.SPIKE_COUNT] Minimum number of three channels exceeding SPIKE_THRESHOLD in one
        # comparison. Zero disables the spike-channel requirement, retaining the drift/aggregate
        # gates. Not consecutive time samples.
        # Values: integer in 0..3.
        # CLI: --pl-spike-count | ENV: ASHA_PL_SPIKE_COUNT
        "SPIKE_COUNT": 2,

        # [PL.RECONNECT_ON_LOSS] True enables reconnect consideration from qualifying adjustment
        # counts or the maxed-out policy; False disables both reconnect-on-loss branches.
        # Values: True / False.
        # CLI: --pl-reconnect-on-loss | ENV: ASHA_PL_RECONNECT_ON_LOSS
        "RECONNECT_ON_LOSS": False,

        # [PL.RECONNECT_LOSS_COUNT] Qualifying adjustment-opportunity count triggering reconnect
        # consideration. Not individual packets, nor a count of confirmed physical latency changes.
        # Values: positive platform-sized integer.
        # CLI: --pl-reconnect-loss-count | ENV: ASHA_PL_RECONNECT_LOSS_COUNT
        "RECONNECT_LOSS_COUNT": 3,

        # [PL.SUSTAINED_LOSS_SECONDS] Seconds of uninterrupted packet loss (every stats sample reports
        # new ring or adapter drops) after which the ASHA sink is restarted. This is a trigger of its own:
        # it does not depend on RECONNECT_ON_LOSS. Short spikes never reach it and keep using the latency
        # adjustment; idle silence is not loss. 0 disables it.
        # Values: number; minimum 0.0; maximum 86400.0.
        # CLI: --pl-sustained-loss-seconds | ENV: ASHA_PL_SUSTAINED_LOSS_SECONDS
        "SUSTAINED_LOSS_SECONDS": 5.0,

        # [PL.RECONNECT_WHEN_MAXED_OUT] True also permits reconnect when a selected latency has
        # reached its ceiling, but only when RECONNECT_ON_LOSS is enabled; False leaves the count
        # policy alone.
        # Values: True / False.
        # CLI: --pl-reconnect-when-maxed-out | ENV: ASHA_PL_RECONNECT_WHEN_MAXED_OUT
        "RECONNECT_WHEN_MAXED_OUT": False,

        # [PL.DETECTION_MODE] 'simple' accepts positive aggregate loss deltas without drift/spike
        # filtering; 'drift_spike' requires history, drift and simultaneous spike-channel tests.
        # Both retain threshold/cooldown gates.
        # Values: string; choices 'simple', 'drift_spike'.
        # CLI: --pl-detection-mode | ENV: ASHA_PL_DETECTION_MODE
        "DETECTION_MODE": "drift_spike",

        # [PL.RESET_ON_MANUAL_ADJUST] True resets loss/maxed-out history when a manual change
        # lowers a latency that was at/above the configured maximum; False keeps history. Not every
        # manual edit resets it.
        # Values: True / False.
        # CLI: --pl-reset-on-manual-adjust | ENV: ASHA_PL_RESET_ON_MANUAL_ADJUST
        "RESET_ON_MANUAL_ADJUST": True,
    },

    # AUDIO -- Audio-server sinks, loopbacks, channels, latency and module protocol.
    "AUDIO": {

        # [AUDIO.LAT1] ASHA-side loopback latency in milliseconds. The configured value is resolved
        # once per session and seeds startup, GTK Reset and the connect reset; valid saved state may
        # restore the running value when persistence is enabled. GTK Apply changes the running
        # latency live when the combiner is active.
        # Values: integer; minimum 0; maximum 500.
        # CLI: --audio-lat1 | ENV: ASHA_AUDIO_LAT1
        "LAT1": 34,

        # [AUDIO.LAT2] Secondary Bluetooth-side loopback latency in milliseconds; 0 is permitted.
        # Same configured/running-value and restoration rules as LAT1.
        # Values: integer; minimum 0; maximum 500.
        # CLI: --audio-lat2 | ENV: ASHA_AUDIO_LAT2
        "LAT2": 0,

        # [AUDIO.SINK1] Name of the ASHA-side null sink the combiner creates; its monitor feeds
        # the loopback into TARGET1.
        # Values: 1..128 letters, digits, "_", "." or "-" (PulseAudio sink-name characters); SINK1, SINK2 and COMB all different and none equal to TARGET1/TARGET2; session restart required.
        # CLI: --audio-sink1 | ENV: ASHA_AUDIO_SINK1
        "SINK1": "asha_null",

        # [AUDIO.SINK2] Name of the secondary-side null sink the combiner creates.
        # Values: 1..128 letters, digits, "_", "." or "-" (PulseAudio sink-name characters); SINK1, SINK2 and COMB all different and none equal to TARGET1/TARGET2; session restart required.
        # CLI: --audio-sink2 | ENV: ASHA_AUDIO_SINK2
        "SINK2": "bt_null",

        # [AUDIO.TARGET1] Existing server sink that receives the ASHA-side loopback; choose the sink
        # exported by your ASHA process. Matched exactly against `pactl list short sinks`.
        # Values: existing sink name of 1..255 characters without whitespace, quotes, backslash or control characters; session restart required.
        # CLI: --audio-target1 | ENV: ASHA_AUDIO_TARGET1
        "TARGET1": "asha_sink",

        # [AUDIO.TARGET2] Existing server sink for the secondary Bluetooth output; use the real sink
        # name, not the displayed description. Matched exactly.
        # Values: existing sink name of 1..255 characters without whitespace, quotes, backslash or control characters; session restart required.
        # CLI: --audio-target2 | ENV: ASHA_AUDIO_TARGET2
        "TARGET2": "bt_sink",

        # [AUDIO.DESC1] Human-readable description of the ASHA-side null sink (sent quoted in
        # sink_properties, so spaces are kept).
        # Values: 1..128 characters, not blank, without quotes, backslash or control characters (spaces allowed); session restart required.
        # CLI: --audio-desc1 | ENV: ASHA_AUDIO_DESC1
        "DESC1": "ASHA Null",

        # [AUDIO.DESC2] Human-readable description of the secondary-side null sink.
        # Values: 1..128 characters, not blank, without quotes, backslash or control characters (spaces allowed); session restart required.
        # CLI: --audio-desc2 | ENV: ASHA_AUDIO_DESC2
        "DESC2": "BT Null",

        # [AUDIO.DESC3] Human-readable description of the combined virtual sink.
        # Values: 1..128 characters, not blank, without quotes, backslash or control characters (spaces allowed); session restart required.
        # CLI: --audio-desc3 | ENV: ASHA_AUDIO_DESC3
        "DESC3": "Combined",

        # [AUDIO.COMB] Name of the combined sink the combiner creates and selects as default;
        # separate from DESC3.
        # Values: 1..128 letters, digits, "_", "." or "-" (PulseAudio sink-name characters); SINK1, SINK2 and COMB all different and none equal to TARGET1/TARGET2; session restart required.
        # CLI: --audio-comb | ENV: ASHA_AUDIO_COMB
        "COMB": "combined_asha",

        # [AUDIO.CHAN1] ASHA-side routing: 'left' passes CHANNEL_MAP_LEFT to the loopback, 'right'
        # CHANNEL_MAP_RIGHT, 'both' passes no channel map.
        # Values: both, left or right; session restart required.
        # CLI: --audio-chan1 | ENV: ASHA_AUDIO_CHAN1
        "CHAN1": "both",

        # [AUDIO.CHAN2] Secondary-side routing with the same meanings as CHAN1.
        # Values: both, left or right; session restart required.
        # CLI: --audio-chan2 | ENV: ASHA_AUDIO_CHAN2
        "CHAN2": "both",

        # [AUDIO.MONITOR_INTERVAL] Seconds between audio-combiner maintenance passes; numeric
        # wrapper is resolved for the running component.
        # Values: number; minimum 0.1; maximum 60.0; numeric wrapper (see header).
        # CLI: --audio-monitor-interval | ENV: ASHA_AUDIO_MONITOR_INTERVAL
        "MONITOR_INTERVAL": "random:0.8,1.5",

        # [AUDIO.SINK_WAIT_TIMEOUT] Seconds allowed to wait for a target sink to appear before
        # setup gives up that wait.
        # Values: number; minimum 0.1; maximum 60.0; numeric wrapper (see header).
        # CLI: --audio-sink-wait-timeout | ENV: ASHA_AUDIO_SINK_WAIT_TIMEOUT
        "SINK_WAIT_TIMEOUT": "random:15.0,25.0",

        # [AUDIO.SINK_POLL_INTERVAL] Seconds between target-sink presence checks during setup;
        # independent from monitor cadence.
        # Values: number; minimum 0.01; maximum 10.0; numeric wrapper (see header).
        # CLI: --audio-sink-poll-interval | ENV: ASHA_AUDIO_SINK_POLL_INTERVAL
        "SINK_POLL_INTERVAL": "random:0.3,0.7",

        # [AUDIO.SINK_TTL] Seconds to cache sink-list command results; affects how quickly topology
        # changes are observed.
        # Values: number; minimum 0.1; maximum 60.0; numeric wrapper (see header).
        # CLI: --audio-sink-ttl | ENV: ASHA_AUDIO_SINK_TTL
        "SINK_TTL": "random:1.5,3.0",

        # [AUDIO.LOOPBACK_VOLUME] Optional volume argument for each loopback. Empty (default) omits it:
        # PulseAudio's module-loopback and newer PipeWire reject a 'volume' key and
        # current PipeWire ignores it. Not a GATT byte value.
        # Values: empty, or 1..16 letters, digits, ".", "%", "+" or "-"; session restart required.
        # CLI: --audio-loopback-volume | ENV: ASHA_AUDIO_LOOPBACK_VOLUME
        "LOOPBACK_VOLUME": "",

        # [AUDIO.PACTL_CMD] Executable name/path for pactl; one string executable, with operation
        # arguments supplied separately. Used by the audio combiner and the lock's leftover-module
        # cleanup. Requires a compatible audio server.
        # Values: nonempty string without NUL; session restart required.
        # CLI: --audio-pactl-cmd | ENV: ASHA_AUDIO_PACTL_CMD
        "PACTL_CMD": "pactl",

        # [AUDIO.MODULE_NULL_SINK] Audio-server module name for each null sink; internal protocol
        # token, normally module-null-sink.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-module-null-sink | ENV: ASHA_AUDIO_MODULE_NULL_SINK
        "MODULE_NULL_SINK": "module-null-sink",

        # [AUDIO.MODULE_LOOPBACK] Module name used to route each null-sink monitor to its real
        # target.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-module-loopback | ENV: ASHA_AUDIO_MODULE_LOOPBACK
        "MODULE_LOOPBACK": "module-loopback",

        # [AUDIO.MODULE_COMBINE_SINK] Module name used for the aggregate sink; server must support
        # the configured module and parameters.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-module-combine-sink | ENV: ASHA_AUDIO_MODULE_COMBINE_SINK
        "MODULE_COMBINE_SINK": "module-combine-sink",

        # [AUDIO.CHANNEL_MAP_LEFT] Channel map passed to the loopback for 'left' routing, duplicating the
        # left channel by default.
        # Values: 1..32 comma-separated channel positions of a-z, 0-9 and "-"; session restart required.
        # CLI: --audio-channel-map-left | ENV: ASHA_AUDIO_CHANNEL_MAP_LEFT
        "CHANNEL_MAP_LEFT": "front-left,front-left",

        # [AUDIO.CHANNEL_MAP_RIGHT] Channel map passed to the loopback for 'right' routing, duplicating the
        # right channel by default.
        # Values: 1..32 comma-separated channel positions of a-z, 0-9 and "-"; session restart required.
        # CLI: --audio-channel-map-right | ENV: ASHA_AUDIO_CHANNEL_MAP_RIGHT
        "CHANNEL_MAP_RIGHT": "front-right,front-right",

        # [AUDIO.JOIN_TIMEOUT] Seconds to wait for audio monitor shutdown; does not promise that an
        # unresponsive thread has exited.
        # Values: number; minimum 0.1; maximum 60.0; numeric wrapper (see header).
        # CLI: --audio-join-timeout | ENV: ASHA_AUDIO_JOIN_TIMEOUT
        "JOIN_TIMEOUT": "random:1.5,3.0",

        # [AUDIO.SAVE_ON_APPLY] True requests JSON saving after changed combiner latency, including
        # automatic changes; False suppresses these apply-triggered saves. Persistence gates still
        # apply; final shutdown save is a separate path.
        # Values: True / False; session restart required.
        # CLI: --audio-save-on-apply | ENV: ASHA_AUDIO_SAVE_ON_APPLY
        "SAVE_ON_APPLY": True,

        # [AUDIO.RESET_LATENCY_ON_RECONNECT] True resets latency on EVERY DeviceConnected event,
        # including initial/additional connections, not only reconnection. False keeps the current
        # latencies on those events. Resets to the configured LAT1/LAT2.
        # Values: True / False; session restart required.
        # CLI: --audio-reset-latency-on-reconnect | ENV: ASHA_AUDIO_RESET_LATENCY_ON_RECONNECT
        "RESET_LATENCY_ON_RECONNECT": False,

        # [AUDIO.ENABLED] True uses the real audio combiner; False uses the unsupported/null
        # latency backend and hides ordinary GTK latency controls. Manual GTK GATT remains
        # independent.
        # Values: True / False; session restart required.
        # CLI: --audio-enabled | ENV: ASHA_AUDIO_ENABLED
        "ENABLED": True,

        # [AUDIO.ZOMBIE_CLEANUP_INTERVAL] Seconds between checks for stale application audio
        # modules; not a process-kill or radio-recovery interval.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --audio-zombie-cleanup-interval | ENV: ASHA_AUDIO_ZOMBIE_CLEANUP_INTERVAL
        "ZOMBIE_CLEANUP_INTERVAL": 30.0,

        # [AUDIO.DEFAULT_SINK_TTL] Seconds to cache the audio server's default-sink query; 0 forces
        # a fresh query.
        # Values: integer 0..int(threading.TIMEOUT_MAX).
        # CLI: --audio-default-sink-ttl | ENV: ASHA_AUDIO_DEFAULT_SINK_TTL
        "DEFAULT_SINK_TTL": 0,

        # [AUDIO.PACTL_LOAD_MODULE] argv tokens for loading a module; module name and parameters
        # are appended by the caller.
        # Values: nonempty list of nonblank strings without NUL; session restart required.
        # CLI: --audio-pactl-load-module | ENV: ASHA_AUDIO_PACTL_LOAD_MODULE
        "PACTL_LOAD_MODULE": ["load-module"],

        # [AUDIO.PACTL_UNLOAD_MODULE] argv tokens for unloading a module; its numeric ID is
        # appended.
        # Values: list.
        # CLI: --audio-pactl-unload-module | ENV: ASHA_AUDIO_PACTL_UNLOAD_MODULE
        "PACTL_UNLOAD_MODULE": ["unload-module"],

        # [AUDIO.PACTL_LIST_SHORT_SINKS] argv tokens for a machine-readable short sink listing;
        # parser expects compatible pactl output.
        # Values: nonempty list of nonblank strings without NUL; session restart required.
        # CLI: --audio-pactl-list-short-sinks | ENV: ASHA_AUDIO_PACTL_LIST_SHORT_SINKS
        "PACTL_LIST_SHORT_SINKS": ["list", "short", "sinks"],

        # [AUDIO.PACTL_LIST_SHORT_MODULES] argv tokens for the short module listing used to
        # find/manage application modules.
        # Values: nonempty list of nonblank strings without NUL; session restart required.
        # CLI: --audio-pactl-list-short-modules | ENV: ASHA_AUDIO_PACTL_LIST_SHORT_MODULES
        "PACTL_LIST_SHORT_MODULES": ["list", "short", "modules"],

        # [AUDIO.PACTL_GET_DEFAULT_SINK] argv tokens for querying the current default sink
        # identifier.
        # Values: nonempty list of nonblank strings without NUL; session restart required.
        # CLI: --audio-pactl-get-default-sink | ENV: ASHA_AUDIO_PACTL_GET_DEFAULT_SINK
        "PACTL_GET_DEFAULT_SINK": ["get-default-sink"],

        # [AUDIO.PACTL_SET_DEFAULT_SINK] argv tokens for selecting a default sink; sink identifier
        # is appended.
        # Values: nonempty list of nonblank strings without NUL; session restart required.
        # CLI: --audio-pactl-set-default-sink | ENV: ASHA_AUDIO_PACTL_SET_DEFAULT_SINK
        "PACTL_SET_DEFAULT_SINK": ["set-default-sink"],

        # [AUDIO.PACTL_GET_SINK_VOLUME] argv tokens for retrieving server sink volume;
        # REGEX.VOLUME_PERCENT parses the output.
        # Values: nonempty list of nonblank strings without NUL; session restart required.
        # CLI: --audio-pactl-get-sink-volume | ENV: ASHA_AUDIO_PACTL_GET_SINK_VOLUME
        "PACTL_GET_SINK_VOLUME": ["get-sink-volume"],

        # [AUDIO.PACTL_SET_SINK_VOLUME] argv tokens for setting server sink volume; unrelated to
        # Bluetooth characteristic writes.
        # Values: nonempty list of nonblank strings without NUL; session restart required.
        # CLI: --audio-pactl-set-sink-volume | ENV: ASHA_AUDIO_PACTL_SET_SINK_VOLUME
        "PACTL_SET_SINK_VOLUME": ["set-sink-volume"],

        # [AUDIO.PACTL_SINK_PARAM_SOURCE] Module parameter name for the loopback's input source;
        # wire syntax token.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-source | ENV: ASHA_AUDIO_PACTL_SINK_PARAM_SOURCE
        "PACTL_SINK_PARAM_SOURCE": "source",

        # [AUDIO.PACTL_SINK_PARAM_SINK] Module parameter name for the loopback's destination sink.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-sink | ENV: ASHA_AUDIO_PACTL_SINK_PARAM_SINK
        "PACTL_SINK_PARAM_SINK": "sink",

        # [AUDIO.PACTL_SINK_PARAM_LATENCY_MSEC] Module parameter name for requested loopback
        # latency, expressed in milliseconds.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-latency-msec | ENV:
        # ASHA_AUDIO_PACTL_SINK_PARAM_LATENCY_MSEC
        "PACTL_SINK_PARAM_LATENCY_MSEC": "latency_msec",

        # [AUDIO.PACTL_SINK_PARAM_VOLUME] Module parameter name for loopback gain; value comes from
        # LOOPBACK_VOLUME.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-volume | ENV: ASHA_AUDIO_PACTL_SINK_PARAM_VOLUME
        "PACTL_SINK_PARAM_VOLUME": "volume",

        # [AUDIO.PACTL_SINK_PARAM_CHANNEL_MAP] Module parameter name for the channel-map string
        # used by left/right routing.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-channel-map | ENV: ASHA_AUDIO_PACTL_SINK_PARAM_CHANNEL_MAP
        "PACTL_SINK_PARAM_CHANNEL_MAP": "channel_map",

        # [AUDIO.PACTL_SINK_PARAM_SINK_NAME] Module parameter name assigning a virtual sink its
        # server identifier; also matched by zombie-module cleanup.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-sink-name | ENV: ASHA_AUDIO_PACTL_SINK_PARAM_SINK_NAME
        "PACTL_SINK_PARAM_SINK_NAME": "sink_name",

        # [AUDIO.PACTL_SINK_PARAM_SLAVES] Combine-module parameter name for its member sinks; not a
        # command to mutate members in-place.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-slaves | ENV: ASHA_AUDIO_PACTL_SINK_PARAM_SLAVES
        "PACTL_SINK_PARAM_SLAVES": "slaves",

        # [AUDIO.PACTL_SINK_PARAM_DESCRIPTION] Property key assigning the human-readable sink
        # description.
        # Values: one token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-description | ENV: ASHA_AUDIO_PACTL_SINK_PARAM_DESCRIPTION
        "PACTL_SINK_PARAM_DESCRIPTION": "device.description",

        # [AUDIO.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX] Suffix appended to a sink identifier to
        # obtain its monitor source, normally '.monitor'.
        # Values: nonempty token of letters, digits, "_", "." or "-"; session restart required.
        # CLI: --audio-pactl-sink-param-source-monitor-suffix | ENV:
        # ASHA_AUDIO_PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX
        "PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX": ".monitor",

        # [AUDIO.PACTL_SINK_PARAM_VOLUME_SUFFIX] Suffix appended to percentage volume text passed
        # to pactl, normally '%'.
        # Values: 0..8 characters of letters, digits, "%", "." or "-" (empty allowed); session restart required.
        # CLI: --audio-pactl-sink-param-volume-suffix | ENV:
        # ASHA_AUDIO_PACTL_SINK_PARAM_VOLUME_SUFFIX
        "PACTL_SINK_PARAM_VOLUME_SUFFIX": "%",
    },

    # REGEX -- Python regexes; capture layout matters as well as syntax.
    "REGEX": {

        # [REGEX.RING_PATTERN] Python regex parsing ASHA ring/drop/silence statistics and optional
        # RSSI captures. Preserve the expected capture ordering; malformed groups can break
        # monitoring even if the regex compiles.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-ring-pattern | ENV: ASHA_REGEX_RING_PATTERN
        "RING_PATTERN": (
            r"Ring Occupancy:\s*(\d+)\s+High:\s*(\d+)\s+Ring Dropped:\s*(\d+)\s+Total:\s*(\d+)\s+"
            r"Adapter Dropped:\s*(\d+)\s+Total:\s*(\d+)\s+Silence:\s*(\d+)\s+Total:\s*(\d+)"
            r"(?:\s+Rssi:\s*(\d+),\s*(\d+))?"
        ),

        # [REGEX.DFU_PATTERN] Independent automatic DFU exclusion identity, used only when
        # APP.FILTER_DFU is true. Default matches a standalone DFU token case-insensitively;
        # Python Unicode word boundaries treat letters/digits/underscore as word characters.
        # Values: nonempty Python regex; cached at construction, session reconstruction.
        # CLI: --regex-dfu-pattern | ENV: ASHA_REGEX_DFU_PATTERN
        "DFU_PATTERN": r"(?i)\bDFU\b",

        # [REGEX.DEVICE_PATTERN] Regex shared by scanner records and BluetoothCache device lists;
        # address is capture group 1 and name group 3 (at least three groups required).
        # Scanner grammar is cached in DiscoveryRegexSettings; cache has its own captured
        # compiled pattern. Empty application input is rejected. Session reconstruction.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-device-pattern | ENV: ASHA_REGEX_DEVICE_PATTERN
        "DEVICE_PATTERN": r"^Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) (.*)$",

        # [REGEX.NEW_PATTERN] Regex for new-device scan lines; scanner reads MAC group 1 and name
        # group 3. Frozen DiscoveryRegexSettings requires at least three groups. Empty selects
        # the canonical default; session reconstruction is required.
        # Values: string; must compile as a Python regex; at least 3 capture groups.
        # CLI: --regex-new-pattern | ENV: ASHA_REGEX_NEW_PATTERN
        "NEW_PATTERN": r"^\[NEW\] Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) (.*)$",

        # [REGEX.CHG_PATTERN] Regex for scan name-change lines. Frozen DiscoveryRegexSettings
        # requires at least three groups: address 1, name 3. Empty selects the canonical
        # default; malformed syntax/layout rejected in preflight. Session reconstruction.
        # Values: string; must compile as a Python regex; at least 3 capture groups.
        # CLI: --regex-chg-pattern | ENV: ASHA_REGEX_CHG_PATTERN
        "CHG_PATTERN": r"^\[CHG\] Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) Name: (.*)$",

        # [REGEX.MAC_PATTERN] Connector address-admission regex, cached in DiscoveryRegexSettings.
        # Existing match (not fullmatch) semantics remain; empty selects canonical default.
        # Does not change BlueZ identity rules or prove connection. Session reconstruction.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-mac-pattern | ENV: ASHA_REGEX_MAC_PATTERN
        "MAC_PATTERN": r"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$",

        # [REGEX.CRIT_PATTERN] Regex recognizing critical ASHA output; a match can kill/restart the
        # sink via existing policy. Broadening this pattern can cause destructive false positives.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-crit-pattern | ENV: ASHA_REGEX_CRIT_PATTERN
        "CRIT_PATTERN": (
            r"(Connected: false|Assertion !m_sock|InProgress|NoReply|"
            r"Timeout was reached|Failed: Not connected|Removing Sink)"
        ),

        # [REGEX.READY_PATTERN] Regex recognizing ASHA readiness-related output; parser event
        # classification and APP.TIMEOUT_QS watchdog are separate from GTK GATT readiness.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-ready-pattern | ENV: ASHA_REGEX_READY_PATTERN
        "READY_PATTERN": r"(Connection Ready Callback Set|Properties read callback)",

        # [REGEX.REMOVE_PATTERN] Regex capturing a removed-device description from ASHA output;
        # retain its capture group.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-remove-pattern | ENV: ASHA_REGEX_REMOVE_PATTERN
        "REMOVE_PATTERN": r"Removing bluetooth device\s+(.+)",

        # [REGEX.VOLUME_PERCENT] Regex extracting percentage volume from pactl output; group 1 must
        # contain the numeric percentage.
        # Values: Python regex with at least one capture group; session restart required.
        # CLI: --regex-volume-percent | ENV: ASHA_REGEX_VOLUME_PERCENT
        "VOLUME_PERCENT": r"Volume:.*?(\d+)%",

        # [REGEX.GATT_UUID_SHORT_PATTERN] Regex validating four-hex-digit short UUIDs in the
        # bluetoothctl pool; full UUIDs use the separate long pattern.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-gatt-uuid-short-pattern | ENV: ASHA_REGEX_GATT_UUID_SHORT_PATTERN
        "GATT_UUID_SHORT_PATTERN": r"^[0-9a-fA-F]{4}$",

        # [REGEX.GATT_UUID_LONG_PATTERN] Regex validating 128-bit hyphenated UUID text in the pool;
        # not an arbitrary characteristic name.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-gatt-uuid-long-pattern | ENV: ASHA_REGEX_GATT_UUID_LONG_PATTERN
        "GATT_UUID_LONG_PATTERN": (
            r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}"
            r"-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"
        ),

        # [REGEX.GATT_VALUE_PATTERN] Regex validating CLI GATT hexadecimal value text, optionally
        # prefixed 0x. Validation is not a physical range/volume guarantee.
        # Values: string; must compile as a Python regex.
        # CLI: --regex-gatt-value-pattern | ENV: ASHA_REGEX_GATT_VALUE_PATTERN
        "GATT_VALUE_PATTERN": r"^(0[xX])?[0-9a-fA-F]+$",
    },

    # PARSER -- ASHA output framing/markers; automatic GATT fires on STREAMING only.
    "PARSER": {
        # [PARSER.ENCODING] ASHA output codec. The delimiter is encoded with the same codec;
        # complete frames are decoded once. The startup readiness reader
        # (incrementally, so a split character is reassembled) and the DEBUG raw-output mirror
        # (always with replacement) decode with it too.
        # Values: utf-8, ascii or iso8859-1, including aliases.
        # CLI: --parser-encoding | ENV: ASHA_PARSER_ENCODING
        "ENCODING": "utf-8",


        # [PARSER.LINE_DELIM] Line separator for ASHA stream parsing, normally newline. Must match
        # the child output framing.
        # Values: string.
        # CLI: --parser-line-delim | ENV: ASHA_PARSER_LINE_DELIM
        "LINE_DELIM": "\n",

        # [PARSER.DECODE_ERRORS] Python codec error policy: 'ignore' drops bad bytes, 'replace'
        # inserts replacement characters, 'strict' raises. Also supported: backslashreplace,
        # surrogateescape, surrogatepass. Arbitrary registered handlers are not supported.
        # Also applies to the startup readiness reader, where strict makes
        # undecodable output fail that start.
        # Values: string.
        # CLI: --parser-decode-errors | ENV: ASHA_PARSER_DECODE_ERRORS
        "DECODE_ERRORS": "ignore",

        # [PARSER.RAW_MIRROR_DECODE_ERRORS] Decode error handler of the DEBUG raw-output mirror of the ASHA
        # child ([SINK-OUTPUT] lines, PARSER.ENCODING). Separate from PARSER.DECODE_ERRORS: 'strict' is
        # refused because a diagnostic copy must never stop the reader thread.
        # Values: one of ignore, replace, backslashreplace, surrogateescape; session restart required.
        # CLI: --parser-raw-mirror-decode-errors | ENV: ASHA_PARSER_RAW_MIRROR_DECODE_ERRORS
        "RAW_MIRROR_DECODE_ERRORS": "replace",

        # [PARSER.REMOVE_MARKER] Literal ASHA removal marker used to classify device-removal output
        # and rearm automatic GATT state.
        # Values: string.
        # CLI: --parser-remove-marker | ENV: ASHA_PARSER_REMOVE_MARKER
        "REMOVE_MARKER": "Removing bluetooth device",

        # [PARSER.RING_MARKER] Literal marker identifying statistics lines before regex extraction.
        # Values: string.
        # CLI: --parser-ring-marker | ENV: ASHA_PARSER_RING_MARKER
        "RING_MARKER": "Ring Occupancy:",

        # [PARSER.READY_MARKER] Literal properties-read completion marker; used by the ASHA output
        # parser, not a D-Bus property name.
        # Values: string.
        # CLI: --parser-ready-marker | ENV: ASHA_PARSER_READY_MARKER
        "READY_MARKER": "Properties read callback",

        # [PARSER.STATE_MARKER] Literal state-change marker in sink output; recognized STREAMING
        # transitions may trigger the automatic GATT one-shot.
        # Values: string.
        # CLI: --parser-state-marker | ENV: ASHA_PARSER_STATE_MARKER
        "STATE_MARKER": "on_change_state",

        # [PARSER.PAUSED_MARKER] Literal child token normalized to the internal PAUSED event.
        # Must not equal/contain STREAMING_MARKER (or vice versa). PAUSED never fires auto GATT.
        # Values: string.
        # CLI: --parser-paused-marker | ENV: ASHA_PARSER_PAUSED_MARKER
        "PAUSED_MARKER": "PAUSED",

        # [PARSER.STREAMING_MARKER] Literal child token normalized to the internal STREAMING
        # event used by automatic GATT gating, even when the configured child token differs.
        # Values: string.
        # CLI: --parser-streaming-marker | ENV: ASHA_PARSER_STREAMING_MARKER
        "STREAMING_MARKER": "STREAMING",

        # [PARSER.CONNECTED_FALSE_MARKER] Literal output token that rearms the state-change GATT
        # one-shot after disconnection; not a substitute for native Device1 readiness.
        # Values: string.
        # CLI: --parser-connected-false-marker | ENV: ASHA_PARSER_CONNECTED_FALSE_MARKER
        "CONNECTED_FALSE_MARKER": "Connected: false",

        # [PARSER.STATE_NEW_PREFIX] Literal prefix before the NEW state token in single-line state
        # transitions, normally 'new: '. Preserve spacing required by the child protocol.
        # Values: string.
        # CLI: --parser-state-new-prefix | ENV: ASHA_PARSER_STATE_NEW_PREFIX
        "STATE_NEW_PREFIX": "new: ",
    },

    # APP -- Application policy, capacity, scheduling and service-specific budgets.
    "APP": {

        # [APP.AUDIO_START_MIN_PRIMARY] Minimum connected primary count for the audio-start
        # readiness policy; count, not a global connection cap. 0 removes this count requirement
        # where checked.
        # Values: integer 0..sys.maxsize.
        # CLI: --app-audio-start-min-primary | ENV: ASHA_APP_AUDIO_START_MIN_PRIMARY
        "AUDIO_START_MIN_PRIMARY": 1,

        # [APP.AUDIO_START_MIN_SECONDARY] Minimum connected secondary count for audio-start
        # readiness policy; selection mode still matters. 0 removes this count requirement where
        # checked.
        # Values: integer 0..sys.maxsize.
        # CLI: --app-audio-start-min-secondary | ENV: ASHA_APP_AUDIO_START_MIN_SECONDARY
        "AUDIO_START_MIN_SECONDARY": 1,

        # [APP.TRACE_STALE_AFTER] Seconds after which a retained connect trace is considered stale
        # for diagnostics; does not cancel an active connection by itself.
        # Values: number; minimum 0.001.
        # CLI: --app-trace-stale-after | ENV: ASHA_APP_TRACE_STALE_AFTER
        "TRACE_STALE_AFTER": 300.0,

        # [APP.CONFIG_PATH] Installed JSON configuration path; '~' expands to the user home.
        # --config/--app-config-path selects another file; ASHA_APP_CONFIG_PATH wins. No automatic
        # ./config.json discovery.
        # Values: string.
        # CLI: --app-config-path | ENV: ASHA_APP_CONFIG_PATH
        "CONFIG_PATH": "~/.config/asha_manager/config.json",

        # [APP.CONFIG_ENCODING] Text codec for reading and saving the JSON configuration file. Like
        # APP.CONFIG_PATH, the value used to read the file comes from ENV/CLI (a value inside the file
        # cannot select how the file itself is read); saves use the resolved value.
        # Values: Python text codec name; session restart required.
        # CLI: --app-config-encoding | ENV: ASHA_APP_CONFIG_ENCODING
        "CONFIG_ENCODING": "utf-8",

        # [APP.POST_CONNECT_POOL_SIZE] Worker count for post-connect tails such as
        # trust/pair/readiness housekeeping; separate from connection admission limits.
        # Values: integer; minimum 1; maximum 64.
        # CLI: --app-post-connect-pool-size | ENV: ASHA_APP_POST_CONNECT_POOL_SIZE
        "POST_CONNECT_POOL_SIZE": 4,

        # [APP.AUDIO_START_POOL_SIZE] Worker count for deferred audio startup; more workers do not
        # bypass existing readiness/state guards.
        # Values: integer; minimum 1; maximum 32.
        # CLI: --app-audio-start-pool-size | ENV: ASHA_APP_AUDIO_START_POOL_SIZE
        "AUDIO_START_POOL_SIZE": 1,

        # [APP.CONNECT_PROC_KILL_WAIT] Seconds of grace between terminate and kill when cleaning up
        # a live bluetoothctl connect client after the connection outcome.
        # Values: number; minimum 0.0; maximum 30.0.
        # CLI: --app-connect-proc-kill-wait | ENV: ASHA_APP_CONNECT_PROC_KILL_WAIT
        "CONNECT_PROC_KILL_WAIT": 0.4,

        # [APP.PRE_CONNECT_POLL_INTERVAL] Seconds per interruptible pre-connect delay slice;
        # affects shutdown/cancellation responsiveness.
        # Values: number; minimum 0.001; maximum 1.0.
        # CLI: --app-pre-connect-poll-interval | ENV: ASHA_APP_PRE_CONNECT_POLL_INTERVAL
        "PRE_CONNECT_POLL_INTERVAL": 0.05,

        # [APP.DBUS_PROBE_TIMEOUT] Seconds for the authoritative Connected property probe used in
        # connection-outcome classification.
        # Values: number; minimum 0.1; maximum 60.0.
        # CLI: --app-dbus-probe-timeout | ENV: ASHA_APP_DBUS_PROBE_TIMEOUT
        "DBUS_PROBE_TIMEOUT": 1.0,

        # [APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD] Definitive consecutive failure count that
        # activates per-address cooldown; uncertainty/cancellation is not automatically a
        # definitive failure.
        # Values: integer; minimum 1; maximum 100.
        # CLI: --app-connect-failure-cooldown-threshold | ENV:
        # ASHA_APP_CONNECT_FAILURE_COOLDOWN_THRESHOLD
        "CONNECT_FAILURE_COOLDOWN_THRESHOLD": 1,

        # [APP.CONNECT_FAILURE_HISTORY_MAX] Maximum per-address failure-history entries retained
        # for cooldown bookkeeping; not the number of allowed connected devices.
        # Values: integer; minimum 10; maximum 100000.
        # CLI: --app-connect-failure-history-max | ENV: ASHA_APP_CONNECT_FAILURE_HISTORY_MAX
        "CONNECT_FAILURE_HISTORY_MAX": 512,

        # [APP.CONNECT_RAW_SNIPPET_CHARS] Character limit for raw bluetoothctl output excerpts in
        # connect-retry diagnostics.
        # Values: integer; minimum 20; maximum 10000.
        # CLI: --app-connect-raw-snippet-chars | ENV: ASHA_APP_CONNECT_RAW_SNIPPET_CHARS
        "CONNECT_RAW_SNIPPET_CHARS": 120,

        # [APP.SECONDARY_SINGLE_DEVICE_MAX] Effective secondary cap when
        # SECONDARY_SINGLE_DEVICE_MODE=True; substitutes for SECONDARY_MAX_CONNECTIONS. The global
        # MAX_DEVICES reservation cap still applies. Zero removes only this secondary cap,
        # including in single-device mode. Frozen DeviceCapacitySettings; session reconstruction.
        # Values: exact integer; minimum 0; maximum 16.
        # CLI: --app-secondary-single-device-max | ENV: ASHA_APP_SECONDARY_SINGLE_DEVICE_MAX
        "SECONDARY_SINGLE_DEVICE_MAX": 1,

        # [APP.EXIT_CODE_STARTUP_FAILED] Process exit status for startup exceptions; integer
        # 0..255, normally nonzero for failure.
        # Values: integer; minimum 0; maximum 255.
        # CLI: --app-exit-code-startup-failed | ENV: ASHA_APP_EXIT_CODE_STARTUP_FAILED
        "EXIT_CODE_STARTUP_FAILED": 1,

        # [APP.EXIT_CODE_FORCED_SHUTDOWN] Exit status used by forced shutdown/watchdog termination;
        # normally nonzero.
        # Values: integer; minimum 0; maximum 255.
        # CLI: --app-exit-code-forced-shutdown | ENV: ASHA_APP_EXIT_CODE_FORCED_SHUTDOWN
        "EXIT_CODE_FORCED_SHUTDOWN": 1,

        # [APP.REPO_URL] Git repository cloned (GIT_CMD + URL + CLONE_DIR) only when ASHA.SINK_SOURCE
        # is 'external' (the default), ASHA.AUTO_BUILD is on, the sink binary is missing and
        # CLONE_DIR does not exist; an existing checkout is never re-cloned or re-pointed. Empty is
        # accepted (a needed clone then fails). Not used when ASHA.SINK_SOURCE is 'internal'. Trust
        # the repository before compiling/running it.
        # Values: string without NUL; session restart required.
        # CLI: --app-repo-url | ENV: ASHA_APP_REPO_URL
        "REPO_URL": "https://github.com/thewierdnut/asha_pipewire_sink.git",

        # [APP.CLONE_DIR] Local ASHA source/checkout directory of the 'external' sink source
        # (ASHA.SINK_SOURCE), also used to locate the sink binary
        # CLONE_DIR/BUILD_SUBDIR/EXECUTABLE_NAME even with AUTO_BUILD off; '~' expands to home once
        # at startup; a relative path uses the working directory. Not used when ASHA.SINK_SOURCE is
        # 'internal' (see ASHA_BUILD.INTERNAL_DIR).
        # Values: string without NUL; session restart required.
        # CLI: --app-clone-dir | ENV: ASHA_APP_CLONE_DIR
        "CLONE_DIR": "~/asha_pipewire_sink",

        # [APP.EXPECTED_COMMIT] Known-good commit of the sink source. Required (nonempty) when
        # ASHA.AUTO_BUILD is on and ASHA.SINK_SOURCE is 'external', checked before startup; with
        # VERIFY_COMMIT it must equal the stripped GIT_REV_PARSE_CMD output exactly (the full hash
        # for the default command; no surrounding whitespace). With ASHA.SINK_SOURCE 'internal' it
        # is optional: when set and VERIFY_COMMIT is on it is compared with the stripped content of
        # the bundled source's commit manifest (ASHA_BUILD.SOURCE_COMMIT_FILE); empty skips that
        # comparison because the bundled source ships with this application. It is never checked
        # out, and an existing binary is not verified.
        # Values: string without NUL; session restart required.
        # CLI: --app-expected-commit | ENV: ASHA_APP_EXPECTED_COMMIT
        "EXPECTED_COMMIT": "",

        # [APP.VERIFY_COMMIT] True compares the checkout revision with EXPECTED_COMMIT before a build
        # and refuses to build on mismatch; False builds without that comparison. Does not
        # authenticate arbitrary source code.
        # Values: True / False; session restart required.
        # CLI: --app-verify-commit | ENV: ASHA_APP_VERIFY_COMMIT
        "VERIFY_COMMIT": True,

        # [APP.MAX_DEVICES] Global connected/reserved device cap across primary and secondary
        # roles; secondary-specific limits cannot exceed this effective global capacity.
        # Values: integer; minimum 1; maximum 16.
        # CLI: --app-max-devices | ENV: ASHA_APP_MAX_DEVICES
        "MAX_DEVICES": 2,

        # [APP.PRIORITY_PRIMARY] Stable primary-first ordering within known-device enumeration
        # batches only. False preserves backend order. No capacity reservation, preemption,
        # live-event reordering, or manual-control effect. Existing name/admission rules remain.
        # Frozen ScannerSettings; session reconstruction. Activates historical True default.
        # Values: True / False.
        # CLI: --app-priority-primary | ENV: ASHA_APP_PRIORITY_PRIMARY
        "PRIORITY_PRIMARY": True,

        # [APP.SEPARATE_BOOLEAN] Unsupported historical separation policy: no operation is defined.
        # False preserves existing behavior. True is explicitly rejected by configuration
        # preflight before startup side effects, per user decision; no feature/alias is invented.
        # Values: False only (True unsupported).
        # CLI: --app-separate-boolean | ENV: ASHA_APP_SEPARATE_BOOLEAN
        "SEPARATE_BOOLEAN": False,

        # [APP.FILTER_DFU] Independent automatic DFU admission gate. True rejects names matching
        # REGEX.DFU_PATTERN in scanner dispatch, connector and secondary reconnect admission.
        # Default identity chosen by user: standalone DFU token, case-insensitive. False skips
        # this gate only; explicit BLACKLIST entries still apply. Manual controls independent.
        # Frozen DfuFilterSettings; session reconstruction required. Activates old default True.
        # Values: True / False.
        # CLI: --app-filter-dfu | ENV: ASHA_APP_FILTER_DFU
        "FILTER_DFU": True,

        # [APP.PRE_CONNECT_DELAY] Seconds of interruptible wait before an admitted connect attempt;
        # separate from the post-connection DELAY group.
        # Values: number; minimum 0.0; maximum 60.0; numeric wrapper (see header).
        # CLI: --app-pre-connect-delay | ENV: ASHA_APP_PRE_CONNECT_DELAY
        "PRE_CONNECT_DELAY": "random:1.5,2.5",

        # [APP.RETRY_DELAY] Seconds between existing connection retry attempts; does not create
        # extra retries or authorize GATT write repetition.
        # Values: number; minimum 0.0; maximum 300.0; numeric wrapper (see header).
        # CLI: --app-retry-delay | ENV: ASHA_APP_RETRY_DELAY
        "RETRY_DELAY": "random:0.4,1.0",

        # [APP.DEFAULT_RETRY_INTERVAL] RESERVED/UNWIRED: no established generic retry consumer. Use
        # the actual APP/RECONN/BTP operation-specific controls.
        # Values: number.
        # CLI: --app-default-retry-interval | ENV: ASHA_APP_DEFAULT_RETRY_INTERVAL
        "DEFAULT_RETRY_INTERVAL": 0.0,

        # [APP.MAX_TIMEOUT] USER-DEFERRED/UNWIRED numeric wrapper. User declined introducing an
        # initial-connection deadline; preserve unlimited initial waiting for configured devices.
        # No application-wide deadline consumes this value; service-specific budgets unchanged.
        # Values: string; minimum 0.0; numeric wrapper (see header).
        # CLI: --app-max-timeout | ENV: ASHA_APP_MAX_TIMEOUT
        "MAX_TIMEOUT": "random:600,1200",

        # [APP.CONNECT_ATTEMPT_TIMEOUT] Seconds budget for connection attempts. Sync CLI retries
        # use it per iteration; async CLI shares an outer budget; native D-Bus Connect has its own
        # wire deadline/margin.
        # Values: number; minimum 0.1; maximum 300.0; numeric wrapper (see header).
        # CLI: --app-connect-attempt-timeout | ENV: ASHA_APP_CONNECT_ATTEMPT_TIMEOUT
        "CONNECT_ATTEMPT_TIMEOUT": "random:25.0,45.0",

        # [APP.TIMEOUT_QS] Seconds for the ASHA reader's readiness-progress watchdog once armed;
        # properties/state progress clears it. Not the GTK write timeout. Nonpositive values
        # retain immediate-expiry behavior once armed, not disablement.
        # Values: finite seconds.
        # CLI: --app-timeout-qs | ENV: ASHA_APP_TIMEOUT_QS
        "TIMEOUT_QS": 30,

        # [APP.DEBUG] True enables DEBUG logging globally; False uses INFO. DBUS.TRACE can
        # separately promote or suppress detailed D-Bus traces.
        # Values: True / False.
        # CLI: --app-debug | ENV: ASHA_APP_DEBUG
        "DEBUG": False,

        # [APP.CONNECT_MAX_RETRIES] Maximum existing connect retry iterations; use a positive
        # count. Does not apply to the manual Pair button or authorize uncertain WriteValue
        # retries.
        # Values: signed platform-sized integer (-sys.maxsize-1..sys.maxsize); a total
        # loop-iteration count, so 0 or negative runs the automatic connect loops zero times
        # (manual pairing is unaffected).
        # CLI: --app-connect-max-retries | ENV: ASHA_APP_CONNECT_MAX_RETRIES
        "CONNECT_MAX_RETRIES": 2,

        # [APP.MAIN_LOOP_TICK] Seconds between main application housekeeping ticks; not GTK's
        # event-loop polling interval.
        # Values: number; minimum 0.01; maximum 30.0.
        # CLI: --app-main-loop-tick | ENV: ASHA_APP_MAIN_LOOP_TICK
        "MAIN_LOOP_TICK": 0.5,

        # [APP.JOIN_TIMEOUT] RESERVED/UNWIRED: no general application join consumer. Named service
        # join timeouts remain independent.
        # Values: number.
        # CLI: --app-join-timeout | ENV: ASHA_APP_JOIN_TIMEOUT
        "JOIN_TIMEOUT": 2.0,

        # [APP.PAIR_TRUST_ALL] Automatic Pair/Trust of devices admitted by name. True: after a
        # matching device connects, pair it unless paired/bonded and set Trusted unless trusted, and
        # --manual-pairing submits Pair for unbonded devices. False: no automatic Pair and no
        # Trusted=true (--manual-pairing submits Connect instead); connection and discovery are
        # otherwise unchanged, so pair a new device yourself first. Names are not identity: a nearby
        # device can advertise a matching name; APP.PAIR_TRUST_MACS can limit True to listed MACs.
        # The GTK manual Pair action is separate.
        # Values: True / False.
        # CLI: --app-pair-trust-all | ENV: ASHA_APP_PAIR_TRUST_ALL
        "PAIR_TRUST_ALL": True,

        # [APP.PAIR_TRUST_MACS] Optional MAC allowlist for automatic Pair/Trust when
        # PAIR_TRUST_ALL is true. Empty applies it to every admitted device (names are not
        # identity: a nearby device can advertise a matching name); non-empty pairs/trusts only
        # listed MACs after connect, and --manual-pairing submits Pair only for listed MACs.
        # Other admitted devices still connect, without automatic Pair or Trusted=true.
        # Values: list of MAC strings XX:XX:XX:XX:XX:XX; case-insensitive; empty = no restriction.
        # CLI: --app-pair-trust-macs | ENV: ASHA_APP_PAIR_TRUST_MACS
        "PAIR_TRUST_MACS": [],

        # [APP.REMOVE_ON_TIMEOUT] True permits existing failed-connect removal cleanup where
        # eligible; False preserves the BlueZ device object/bond. Removal is destructive and
        # skipped during cancellation/shutdown.
        # Values: True / False.
        # CLI: --app-remove-on-timeout | ENV: ASHA_APP_REMOVE_ON_TIMEOUT
        "REMOVE_ON_TIMEOUT": False,

        # [APP.PRIMARY_DEVICES] List of configured primary device-name match strings, not
        # characteristic UUIDs. Name matching is discovery policy, not proof of a stable Bluetooth
        # identity. Copied into frozen DeviceNameSettings for manager/connector; scanner and
        # controller recovery guard hold independent immutable tuples. Session reconstruction.
        # Values: list of strings; matching remains case-sensitive substring matching.
        # CLI: --app-primary-devices | ENV: ASHA_APP_PRIMARY_DEVICES
        "PRIMARY_DEVICES": [],

        # [APP.SECONDARY_DEVICES] List of configured secondary device-name match strings;
        # global/secondary caps and role filters still apply. Copied into frozen DeviceNameSettings;
        # scanner owns a tuple. Session reconstruction; empty list is authoritative.
        # Values: list of strings; matching remains case-sensitive substring matching.
        # CLI: --app-secondary-devices | ENV: ASHA_APP_SECONDARY_DEVICES
        "SECONDARY_DEVICES": [],

        # [APP.POLL_DEVICES_ENABLED] True enables all scanner-owned automatic discovery and
        # dispatch. False disables native discovery startup, known-device enumeration, scan-line
        # workers and automatic callbacks. Manual controls remain independent. Captured at
        # construction; session reconstruction required. Scope explicitly chosen by the user.
        # Values: True / False.
        # CLI: --app-poll-devices-enabled | ENV: ASHA_APP_POLL_DEVICES_ENABLED
        "POLL_DEVICES_ENABLED": True,

        # [APP.SECONDARY_MAX_CONNECTIONS] Secondary cap when single-device mode is off; 0 removes
        # the secondary-specific cap, NOT global MAX_DEVICES.
        # Values: integer; minimum 0; maximum 16.
        # CLI: --app-secondary-max-connections | ENV: ASHA_APP_SECONDARY_MAX_CONNECTIONS
        "SECONDARY_MAX_CONNECTIONS": 0,

        # [APP.SECONDARY_SINGLE_DEVICE_MODE] True uses SECONDARY_SINGLE_DEVICE_MAX as the secondary
        # cap; False uses SECONDARY_MAX_CONNECTIONS.
        # Values: True / False.
        # CLI: --app-secondary-single-device-mode | ENV: ASHA_APP_SECONDARY_SINGLE_DEVICE_MODE
        "SECONDARY_SINGLE_DEVICE_MODE": True,

        # [APP.ALLOW_MAC_REPLACEMENT] True allows existing tracked-device replacement logic when a
        # matching device changes address; False disables that policy. Not arbitrary MAC guessing
        # or identity migration.
        # Values: True / False.
        # CLI: --app-allow-mac-replacement | ENV: ASHA_APP_ALLOW_MAC_REPLACEMENT
        "ALLOW_MAC_REPLACEMENT": True,

        # [APP.USE_DAEMON_THREADS] Daemon choice for explicit application workers, including
        # GTK/GLib loop hosts. False keeps Python alive until these workers finish.
        # Watchdog remains daemon-only; executor and library-internal threads are unchanged.
        # Cached at construction; requires session reconstruction.
        # Values: True / False.
        # CLI: --app-use-daemon-threads | ENV: ASHA_APP_USE_DAEMON_THREADS
        "USE_DAEMON_THREADS": True,

        # [APP.EXIT_CODE_LOCK_FAILED] Exit status when single-instance lock acquisition fails; not
        # proof the other instance is malfunctioning.
        # Values: integer 0..255.
        # CLI: --app-exit-code-lock-failed | ENV: ASHA_APP_EXIT_CODE_LOCK_FAILED
        "EXIT_CODE_LOCK_FAILED": 2,

        # [APP.EXIT_CODE_NO_DEVICES] Exit status when GTK is disabled and BOTH configured primary
        # and secondary name lists are empty. Startup-only, after validation but before OS/radio,
        # worker or service setup. Never triggered by an empty discovery result; GTK/manual mode
        # remains available. Frozen NoDeviceStartupSettings; new session required.
        # Values: exact integer 0..255.
        # CLI: --app-exit-code-no-devices | ENV: ASHA_APP_EXIT_CODE_NO_DEVICES
        "EXIT_CODE_NO_DEVICES": 3,

        # [APP.EXIT_CODE_SUCCESS] Exit status for normal successful completion/shutdown,
        # conventionally 0.
        # Values: integer 0..255.
        # CLI: --app-exit-code-success | ENV: ASHA_APP_EXIT_CODE_SUCCESS
        "EXIT_CODE_SUCCESS": 0,

        # [APP.EXIT_CODE_CONFIG_ERROR] Exit status when configuration cannot be loaded/validated
        # and when --enable-bluetooth startup fails. Before the file is read only CLI/ENV can set
        # it; afterwards the full configuration. A missing, unconvertible or out-of-range value
        # falls back to 4 (the invalid value itself is reported), so a configuration error never
        # exits 0. Direct regex-parser construction keeps 4. Session restart.
        # Values: integer; minimum 1; maximum 255.
        # CLI: --app-exit-code-config-error | ENV: ASHA_APP_EXIT_CODE_CONFIG_ERROR
        "EXIT_CODE_CONFIG_ERROR": 4,

        # [APP.CLEAN_STATE] True suppresses the automatic STREAMING-triggered GATT one-shot; False
        # allows it subject to other gates. Does NOT mean erase configuration, bonds or all saved
        # state. Frozen SessionModeSettings; session restart.
        # Values: True / False.
        # CLI: --app-clean-state | ENV: ASHA_APP_CLEAN_STATE
        "CLEAN_STATE": False,

        # [APP.PAIR_MODE] True selects the application's pairing/discoverability setup path; False
        # uses normal setup. Separate from an individual GTK manual Pair request. bluetoothctl
        # backend: initialization runs BT.PAIR_INIT_COMMANDS instead of BT.NORMAL_AGENT_CMD. With
        # BT.USE_DBUS=True initialization returns before these commands, so it has no effect.
        # Session restart.
        # Values: True / False.
        # CLI: --app-pair-mode | ENV: ASHA_APP_PAIR_MODE
        "PAIR_MODE": False,

        # [APP.DISABLE_ADVERTISEMENT] True suppresses the application's LE advertisement; False
        # permits registration when supported, at start and when discovery resumes after
        # controller recovery. Does not disable ordinary device scanning. Session restart.
        # Values: True / False.
        # CLI: --app-disable-advertisement | ENV: ASHA_APP_DISABLE_ADVERTISEMENT
        "DISABLE_ADVERTISEMENT": False,

        # [APP.RESET_ON_FAILURE] True: a failed primary connect attempt before ASHA has started
        # requests an application restart (not an adapter reset); False never does. Distinct
        # from threshold-driven CONTROLLER rfkill cycling. Session restart.
        # Values: True / False.
        # CLI: --app-reset-on-failure | ENV: ASHA_APP_RESET_ON_FAILURE
        "RESET_ON_FAILURE": False,

        # [APP.ENABLE_BLUETOOTH] True runs the one-time Bluetooth enable step at startup, the same
        # as the --enable-bluetooth switch. With DBUS.AGENT true it prepares the OS before logging
        # starts (bluetooth service, rfkill soft block) and powers the adapter on after Agent1
        # registration; with DBUS.AGENT false it runs the explicit enable and adapter-readiness
        # check. It may start the bluetooth service and, only after a permission error, rerun a
        # STARTUP helper as `sudo -- <argv>`. A failure exits with APP.EXIT_CODE_CONFIG_ERROR.
        # False (default) does none of this. --enable-bluetooth sets True from the command line.
        # Session restart.
        # Values: True / False.
        # CLI: --app-enable-bluetooth | ENV: ASHA_APP_ENABLE_BLUETOOTH
        "ENABLE_BLUETOOTH": False,

        # [APP.MANUAL_PAIRING] True turns on the manual pairing workflow, the same as the
        # --manual-pairing switch: before each connect it waits MANUAL_PAIR.INITIAL_DELAY, then
        # submits at most one Pair (unbonded device allowed by APP.PAIR_TRUST_ALL and
        # APP.PAIR_TRUST_MACS) or Connect per address per session; existing bonds are kept.
        # Requires the native D-Bus backend (BT.USE_DBUS true): startup stops with an error
        # otherwise. False (default) uses the ordinary connect path. --manual-pairing sets True
        # from the command line. Session restart.
        # Values: True / False.
        # CLI: --app-manual-pairing | ENV: ASHA_APP_MANUAL_PAIRING
        "MANUAL_PAIRING": False,

        # [APP.LOUDNESS] True prefers configured class volume over remembered per-MAC volume on
        # existing effective-volume paths; False permits per-device selection. Not a universal
        # maximum-volume command. Resolved once for connector, GATT and reconnect; session restart.
        # Values: True / False.
        # CLI: --app-loudness | ENV: ASHA_APP_LOUDNESS
        "LOUDNESS": False,

        # [APP.PRIMARY_ONLY] True restricts selection to primary role; False permits other roles
        # subject to other flags. Avoid combining with SECONDARY_ONLY: when both are true
        # secondary-only wins (decided once at startup). Session restart.
        # Values: True / False.
        # CLI: --app-primary-only | ENV: ASHA_APP_PRIMARY_ONLY
        "PRIMARY_ONLY": False,

        # [APP.SECONDARY_ONLY] True restricts selection to secondary role; False permits primary
        # selection subject to other flags. Takes precedence if both role-only flags are true.
        # Session restart.
        # Values: True / False.
        # CLI: --app-secondary-only | ENV: ASHA_APP_SECONDARY_ONLY
        "SECONDARY_ONLY": False,

        # [APP.RECONNECT] True enables the application's existing primary-loss/ASHA-critical
        # restart policy; False disables that policy. Secondary worker reconnection has its own
        # RECONN.SECONDARY_ENABLED gate.
        # Values: True / False.
        # CLI: --app-reconnect | ENV: ASHA_APP_RECONNECT
        "RECONNECT": False,

        # [APP.DISCONNECT_ON_EXIT] True disconnects devices at final exit (not a partial restart)
        # by running BT.AGENT_OFF_CMD and BT.POWER_OFF_CMD, with the bluetoothctl backend or when
        # DBUS.AGENT/DBUS.POWER_CONTROL enable the optional lifecycle. With BT.USE_DBUS=True and
        # that lifecycle off it has no effect. Independent from Bluetooth-wide rfkill and ASHA
        # child persistence. Session restart.
        # Values: True / False.
        # CLI: --app-disconnect-on-exit | ENV: ASHA_APP_DISCONNECT_ON_EXIT
        "DISCONNECT_ON_EXIT": False,

        # [APP.CONFIG_TMP_SUFFIX] Temporary-file suffix used by atomic config saving; not the
        # lock-state temporary suffix.
        # Values: string.
        # CLI: --app-config-tmp-suffix | ENV: ASHA_APP_CONFIG_TMP_SUFFIX
        "CONFIG_TMP_SUFFIX": ".tmp",

        # [APP.JSON_INDENT] Number of spaces used for saved configuration JSON indentation; affects
        # readability, not runtime setting semantics.
        # Values: integer.
        # CLI: --app-json-indent | ENV: ASHA_APP_JSON_INDENT
        "JSON_INDENT": 2,

        # [APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART] True suppresses recursive ASHA restart
        # handling while partial restart is already active; False removes that suppression guard.
        # Values: True / False.
        # CLI: --app-suppress-restart-during-partial-restart | ENV:
        # ASHA_APP_SUPPRESS_RESTART_DURING_PARTIAL_RESTART
        "SUPPRESS_RESTART_DURING_PARTIAL_RESTART": True,

        # [APP.RECONNECT_POOL_MAX_WORKERS] Secondary reconnect executor worker count; positive
        # integer, independent from foreground connection workers.
        # Values: integer 1..sys.maxsize.
        # CLI: --app-reconnect-pool-max-workers | ENV: ASHA_APP_RECONNECT_POOL_MAX_WORKERS
        "RECONNECT_POOL_MAX_WORKERS": 4,

        # [APP.MAX_CONCURRENT_CONNECT_ATTEMPTS] Maximum simultaneously admitted connection
        # attempts, enforced by the connection semaphore; distinct from total connected-device
        # capacity.
        # Values: integer; minimum 1; maximum 32.
        # CLI: --app-max-concurrent-connect-attempts | ENV:
        # ASHA_APP_MAX_CONCURRENT_CONNECT_ATTEMPTS
        "MAX_CONCURRENT_CONNECT_ATTEMPTS": 2,

        # [APP.CONNECT_FAILURE_COOLDOWN] Seconds to defer another attempt for an address after its
        # failure threshold is reached; 0 removes this cooldown interval.
        # Values: finite number up to threading.TIMEOUT_MAX; negative values act as 0.
        # CLI: --app-connect-failure-cooldown | ENV: ASHA_APP_CONNECT_FAILURE_COOLDOWN
        "CONNECT_FAILURE_COOLDOWN": 30.0,

        # [APP.CONNECT_WORKER_POOL_SIZE] Worker count for connection tasks; semaphore and
        # device-slot limits still constrain concurrency.
        # Values: integer; minimum 1; maximum 64.
        # CLI: --app-connect-worker-pool-size | ENV: ASHA_APP_CONNECT_WORKER_POOL_SIZE
        "CONNECT_WORKER_POOL_SIZE": 4,

        # [APP.SCAN_THREAD_JOIN_TIMEOUT] Seconds to wait for scanner threads on stop; separate from
        # the scan subprocess wait budget.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-scan-thread-join-timeout | ENV: ASHA_APP_SCAN_THREAD_JOIN_TIMEOUT
        "SCAN_THREAD_JOIN_TIMEOUT": 5.0,

        # [APP.READER_THREAD_JOIN_TIMEOUT] Seconds for a bounded ASHA output-reader join; timeout
        # does not prove the reader has exited or final state is quiescent.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-reader-thread-join-timeout | ENV: ASHA_APP_READER_THREAD_JOIN_TIMEOUT
        "READER_THREAD_JOIN_TIMEOUT": 2.0,

        # [APP.PARSER_MAX_BUF_SIZE] ASHA input byte threshold checked after appending a chunk.
        # Overflow keeps the trailing ceil(limit/2) bytes and clears pending two-line state.
        # Data/partial characters can be discarded; this is not a peak allocation bound.
        # Values: positive platform-sized integer; encoded delimiter must fit retained tail.
        # CLI: --app-parser-max-buf-size | ENV: ASHA_APP_PARSER_MAX_BUF_SIZE
        "PARSER_MAX_BUF_SIZE": 65536,

        # [APP.PROCESSED_TTL] Seconds before scanner processed-address entries expire; 0 keeps them
        # until explicit clearing/size eviction rather than time expiration.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-processed-ttl | ENV: ASHA_APP_PROCESSED_TTL
        "PROCESSED_TTL": 0.0,

        # [APP.SETCAP_TIMEOUT] Seconds allowed for the optional setcap subprocess; applies only
        # when capabilities setup is requested.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-setcap-timeout | ENV: ASHA_APP_SETCAP_TIMEOUT
        "SETCAP_TIMEOUT": 10.0,

        # [APP.SAVE_CONFIG_COOLDOWN] Seconds between successful recurring automatic JSON saves; 0
        # disables throttling. Suppressed saves are not timer-queued. Explicit apply/reset and
        # final saves bypass cooldown, subject to persistence gates.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-save-config-cooldown | ENV: ASHA_APP_SAVE_CONFIG_COOLDOWN
        "SAVE_CONFIG_COOLDOWN": 1.0,

        # [APP.HEALTH_CHECK_INTERVAL] Captured seconds between internal health-report checks.
        # Zero/negative disables this service (historical behavior). Positive intervals wait
        # before each pass; collection duration is additional. Not Bluetooth retries/discovery.
        # Values: finite seconds -threading.TIMEOUT_MAX..threading.TIMEOUT_MAX (zero or
        # negative disables); session reconstruction required.
        # CLI: --app-health-check-interval | ENV: ASHA_APP_HEALTH_CHECK_INTERVAL
        "HEALTH_CHECK_INTERVAL": 30.0,

        # [APP.ENABLE_ASYNC_LOOP] True uses the supplied shared asyncio service for compatible
        # connection paths; False uses supported synchronous paths. Does not disable service
        # creation/startup or request another GTK/GLib loop.
        # Values: True / False.
        # CLI: --app-enable-async-loop | ENV: ASHA_APP_ENABLE_ASYNC_LOOP
        "ENABLE_ASYNC_LOOP": True,

        # [APP.ASYNC_LOOP_JOIN_TIMEOUT] Captured seconds allowed to join the shared asyncio
        # worker. Zero is nonblocking; timeout detaches public handles but retains the retiring
        # worker and refuses a replacement while it lives. Executor work is not forcibly killed.
        # Values: finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.
        # CLI: --app-async-loop-join-timeout | ENV: ASHA_APP_ASYNC_LOOP_JOIN_TIMEOUT
        "ASYNC_LOOP_JOIN_TIMEOUT": 2.0,

        # [APP.ASYNC_EXECUTOR_JOIN_TIMEOUT] Captured seconds allowed for the shared asyncio
        # loop's default-executor drain during loop teardown. A cancelled asyncio.to_thread
        # coroutine leaves its blocking function running in an executor thread that cannot be
        # interrupted; the drain waits for it, and without a bound the loop thread outlives
        # APP.ASYNC_LOOP_JOIN_TIMEOUT ("remains owned") and close() is deferred past it. After
        # the bound the drain is abandoned and the loop is closed anyway (close never waits);
        # an abandoned thread still runs to completion and is joined at interpreter exit, so
        # production teardown stays capped by the shutdown watchdog as before. 0 skips the
        # drain entirely. Keep at or below APP.ASYNC_LOOP_JOIN_TIMEOUT so stop() can still
        # join the loop thread; a very large value approximates the previous unbounded wait.
        # Values: finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.
        # CLI: --app-async-executor-join-timeout | ENV: ASHA_APP_ASYNC_EXECUTOR_JOIN_TIMEOUT
        "ASYNC_EXECUTOR_JOIN_TIMEOUT": 1.0,

        # [APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT] Captured seconds allowed, during shared asyncio
        # loop teardown, for tasks that outlived run_forever() to finish after their cancellation
        # is delivered. loop.stop() can leave a task pending with its wakeup queued behind the
        # stop callback; closing the loop there strands the task and its later collection logs
        # "Task was destroyed but it is pending!". The drain cancels the stragglers and re-runs
        # the loop within this bound so cancellations land; it needs no executor progress (an
        # awaited executor future cancels directly), so the wait returns as soon as the tasks
        # end. Tasks still pending after the bound are detached with their destroy-pending log
        # suppressed. 0 skips the drain entirely. Keep the combined teardown budget
        # (ASYNC_EXECUTOR_JOIN_TIMEOUT plus this) at or below APP.ASYNC_LOOP_JOIN_TIMEOUT.
        # Values: finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.
        # CLI: --app-async-task-cancel-drain-timeout | ENV: ASHA_APP_ASYNC_TASK_CANCEL_DRAIN_TIMEOUT
        "ASYNC_TASK_CANCEL_DRAIN_TIMEOUT": 0.5,

        # [APP.ASHA_MONITOR_SELECT_TIMEOUT] Seconds per select() wait in the running ASHA reader;
        # wakeup fd/stop checks provide responsiveness. Separate from startup-reader
        # ASHA.SELECT_TIMEOUT.
        # Values: number > 0 up to threading.TIMEOUT_MAX.
        # CLI: --app-asha-monitor-select-timeout | ENV: ASHA_APP_ASHA_MONITOR_SELECT_TIMEOUT
        "ASHA_MONITOR_SELECT_TIMEOUT": 0.5,

        # [APP.ASHA_MONITOR_READ_BUF_SIZE] Bytes per os.read of the running ASHA
        # output reader/drain and its wakeup pipe; use a positive practical size.
        # Separate from ASHA.READ_BUF_SIZE used by the startup PTY marker reader.
        # Values: integer 1..sys.maxsize.
        # CLI: --app-asha-monitor-read-buf-size | ENV: ASHA_APP_ASHA_MONITOR_READ_BUF_SIZE
        "ASHA_MONITOR_READ_BUF_SIZE": 4096,

        # [APP.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT] Seconds allowed for the ASHA monitor's
        # lifecycle worker join; separate from its output-reader join.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-asha-monitor-lifecycle-join-timeout | ENV:
        # ASHA_APP_ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT
        "ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT": 5.0,

        # [APP.SCANNER_MAX_PROCESSED_SIZE] Maximum scanner processed-address bookkeeping entries;
        # bounded eviction is separate from PROCESSED_TTL.
        # Values: integer 0..sys.maxsize.
        # CLI: --app-scanner-max-processed-size | ENV: ASHA_APP_SCANNER_MAX_PROCESSED_SIZE
        "SCANNER_MAX_PROCESSED_SIZE": 1000,

        # [APP.SCANNER_SELECT_TIMEOUT] Seconds per select() wait for scan-process output; affects
        # cancellation responsiveness, not BlueZ discovery duration.
        # Values: number > 0 up to threading.TIMEOUT_MAX.
        # CLI: --app-scanner-select-timeout | ENV: ASHA_APP_SCANNER_SELECT_TIMEOUT
        "SCANNER_SELECT_TIMEOUT": 0.5,

        # [APP.SCANNER_READ_BUF_SIZE] Bytes read per scan-output chunk; use a positive practical
        # integer. Not an ASHA audio buffer.
        # Values: integer 1..sys.maxsize.
        # CLI: --app-scanner-read-buf-size | ENV: ASHA_APP_SCANNER_READ_BUF_SIZE
        "SCANNER_READ_BUF_SIZE": 4096,

        # [APP.SCANNER_PROC_WAIT_TIMEOUT] Seconds to wait for owned scan subprocess termination;
        # not the scanner-thread join timeout.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-scanner-proc-wait-timeout | ENV: ASHA_APP_SCANNER_PROC_WAIT_TIMEOUT
        "SCANNER_PROC_WAIT_TIMEOUT": 2.0,

        # [APP.CONNECT_SEMAPHORE_TIMEOUT] Seconds allowed to wait for an available
        # connection-attempt semaphore slot.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --app-connect-semaphore-timeout | ENV: ASHA_APP_CONNECT_SEMAPHORE_TIMEOUT
        "CONNECT_SEMAPHORE_TIMEOUT": 5.0,

        # [APP.CONNECT_ASYNC_TIMEOUT_BUFFER] Extra seconds added to the outer wait on an
        # asynchronous connect future; not extra on-air retry time.
        # Values: number 0..threading.TIMEOUT_MAX; APP.CONNECT_ATTEMPT_TIMEOUT + this buffer
        # must also stay within threading.TIMEOUT_MAX.
        # CLI: --app-connect-async-timeout-buffer | ENV: ASHA_APP_CONNECT_ASYNC_TIMEOUT_BUFFER
        "CONNECT_ASYNC_TIMEOUT_BUFFER": 2.0,

        # [APP.HEALTH_JOIN_TIMEOUT] Captured seconds allowed to join the internal health worker.
        # Zero is nonblocking. Timeout retains worker ownership and refuses a replacement while
        # it is alive; this budget cannot interrupt an in-progress health collection callback.
        # Values: finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.
        # CLI: --app-health-join-timeout | ENV: ASHA_APP_HEALTH_JOIN_TIMEOUT
        "HEALTH_JOIN_TIMEOUT": 2.0,

        # [APP.SHUTDOWN_JOIN_TIMEOUT] RESERVED/STORED ONLY: application reads this value but owns
        # no corresponding join to consume it. It is NOT a global shutdown deadline and does not
        # fix final-save races.
        # Values: number.
        # CLI: --app-shutdown-join-timeout | ENV: ASHA_APP_SHUTDOWN_JOIN_TIMEOUT
        "SHUTDOWN_JOIN_TIMEOUT": 30.0,

        # [APP.SHUTDOWN_WATCHDOG_TIMEOUT] Captured seconds for the separately armed shutdown
        # watchdog before forced exit; finite nonpositive values preserve the disable behavior.
        # Not an aggregate deadline covering cleanup before the watchdog is armed. Watchdog
        # remains daemon-only. The forced-exit diagnostic on stderr is best-effort and bounded:
        # a stalled diagnostic stream can delay the exit by at most 2 s (or half this timeout,
        # whichever is smaller) but can never prevent it (SD-1). Frozen application policy;
        # session reconstruction required.
        # Values: finite number <= threading.TIMEOUT_MAX.
        # CLI: --app-shutdown-watchdog-timeout | ENV: ASHA_APP_SHUTDOWN_WATCHDOG_TIMEOUT
        "SHUTDOWN_WATCHDOG_TIMEOUT": 30.0,
    },

    # ENV -- Environment compatibility and trace tokens; not a second resolver.
    "ENV": {

        # [ENV.PRI_O_KEY] Absolute compatibility environment name for APP.PRIMARY_DEVICES.
        # Canonical APP primary ENV wins; selected variable then beats CLI/JSON (with
        # ENV.CLI_OVER_ENV true, CLI beats both ENV names). Existing
        # comma-separated/JSON string-list grammar. Captured by loader; new session required.
        # Name nonempty, without NUL/= or surrounding whitespace. Manual controls independent.
        # Values: string.
        # CLI: --env-pri-o-key | ENV: ASHA_ENV_PRI_O_KEY
        "PRI_O_KEY": "PRI_O",

        # [ENV.SEC_O_KEY] Absolute compatibility environment name for APP.SECONDARY_DEVICES.
        # Canonical APP secondary ENV wins; selected variable then beats CLI/JSON (with
        # ENV.CLI_OVER_ENV true, CLI beats both ENV names). Existing
        # comma-separated/JSON string-list grammar. Captured by loader; new session required.
        # Name nonempty, without NUL/= or surrounding whitespace. Manual controls independent.
        # Values: string.
        # CLI: --env-sec-o-key | ENV: ASHA_ENV_SEC_O_KEY
        "SEC_O_KEY": "SEC_O",

        # [ENV.DELAY_SECONDS_KEY] Environment-variable name used for connection-delay seconds,
        # normally ASHA_DELAY_CONNECTION_SECONDS. This explicit compatibility name is used instead
        # of the canonical ASHA_DELAY_CONNECTION_SECONDS lookup when customized.
        # Values: string.
        # CLI: --env-delay-seconds-key | ENV: ASHA_ENV_DELAY_SECONDS_KEY
        "DELAY_SECONDS_KEY": "ASHA_DELAY_CONNECTION_SECONDS",

        # [ENV.TRUTHY_VALUES] Nonempty list of case-insensitive tokens that explicitly enable the
        # D-Bus trace gate at INFO level. Scalar tokens (numbers, booleans) are compared as text;
        # tokens must not be blank (a blank token would match an unset trace value). A token also
        # in FALSY_VALUES counts as truthy. Does not replace the generic boolean parser's tokens.
        # Values: nonempty list of nonblank scalar tokens; session restart required.
        # CLI: --env-truthy-values | ENV: ASHA_ENV_TRUTHY_VALUES
        "TRUTHY_VALUES": ["1", "true", "yes", "on"],

        # [ENV.FALSY_VALUES] Nonempty list of case-insensitive tokens suppressing D-Bus trace
        # lines. Scalar tokens are compared as text; tokens must not be blank. TRUTHY_VALUES wins
        # for a token in both lists. Other/empty trace values use default DEBUG-level tracing.
        # Values: nonempty list of nonblank scalar tokens; session restart required.
        # CLI: --env-falsy-values | ENV: ASHA_ENV_FALSY_VALUES
        "FALSY_VALUES": ["0", "false", "no", "off"],

        # [ENV.PREFIX] Prefix for canonical environment overrides, captured once when the
        # loader is constructed. Bootstrap anchor ASHA_ENV_PREFIX always retains its name.
        # Resolution: anchor ENV > CLI > JSON > direct-construction fallback > DEFAULTS.
        # Empty string selects unprefixed canonical names. Explicit ENV.*_KEY names remain
        # absolute (including delay, tracing and restart handoff); they are not renamed.
        # Values: literal string without NUL or =; random/static wrappers unsupported.
        # Changes require a new loader/session; they do not retarget a running loader.
        # CLI: --env-prefix | ENV: ASHA_ENV_PREFIX
        "PREFIX": "ASHA_",

        # [ENV.GATT_VOLUME_OVERRIDE_KEY] Absolute environment name for the automatic primary AND
        # secondary volume-default override. Unset leaves class defaults unchanged; set requires
        # one hex byte (optional 0x); both configured class values are still checked against the
        # same grammar. Existing per-device/loudness selection remains authoritative;
        # manual GTK values/prefill are independent. Frozen AutomaticVolumeDefaults at session
        # construction; no operational ENV reads, live refresh, extra writes or retries.
        # Values: string.
        # CLI: --env-gatt-volume-override-key | ENV: ASHA_ENV_GATT_VOLUME_OVERRIDE_KEY
        "GATT_VOLUME_OVERRIDE_KEY": "ASHA_GATT_VOLUME_OVERRIDE",

        # [ENV.DBUS_TRACE_KEY] Environment-variable name that supplies DBUS.TRACE from the
        # environment, normally ASHA_DBUS_TRACE (then the canonical name is not consulted).
        # Customizes trace logging only, not D-Bus execution/retries.
        # Values: nonempty environment name without NUL or =; session restart required.
        # CLI: --env-dbus-trace-key | ENV: ASHA_ENV_DBUS_TRACE_KEY
        "DBUS_TRACE_KEY": "ASHA_DBUS_TRACE",

        # [ENV.LOCK_FD_KEY] Environment name carrying an inherited lock descriptor number. acquire()
        # removes it and ENV.LOCK_PATH_KEY from the environment and adopts the descriptor only
        # when both were set, it refers to this instance's lock file (same device and inode) and
        # it holds or can take the exclusive flock. Nothing in this application sets it; an
        # external launcher must use the same name.
        # Values: nonempty environment name without NUL or '=', different from ENV.LOCK_PATH_KEY; session restart required.
        # CLI: --env-lock-fd-key | ENV: ASHA_ENV_LOCK_FD_KEY
        "LOCK_FD_KEY": "_ASHA_LOCK_FD",

        # [ENV.LOCK_PATH_KEY] Environment name that must accompany ENV.LOCK_FD_KEY for a lock
        # handoff; acquire() removes it. Only its presence is checked: the value is not compared,
        # because the descriptor is verified against this instance's own lock path.
        # Values: nonempty environment name without NUL or '=', different from ENV.LOCK_FD_KEY; session restart required.
        # CLI: --env-lock-path-key | ENV: ASHA_ENV_LOCK_PATH_KEY
        "LOCK_PATH_KEY": "_ASHA_LOCK_PATH",

        # [ENV.CLI_OVER_ENV] Which source wins when a setting is given both on the command line and
        # in the environment. False keeps ENV > CLI > JSON > DEFAULTS; True selects
        # CLI > ENV > JSON > DEFAULTS. Only those two tiers swap: file and default fallbacks,
        # aliases, coercion and validation are unchanged, and the winning raw value is coerced
        # and validated exactly as before. Captured once when the loader is constructed. This
        # setting and ENV.PREFIX always resolve ENV > CLI > JSON; a file-only value cannot change
        # how the config file itself is located (APP.CONFIG_PATH, APP.CONFIG_ENCODING).
        # Values: True / False.
        # CLI: --env-cli-over-env | ENV: ASHA_ENV_CLI_OVER_ENV
        "CLI_OVER_ENV": False,
    },

    # RECONN -- Secondary reconnection; multiplicative, not additive backoff.
    "RECONN": {

        # [RECONN.SECONDARY_ENABLED] True enables secondary-loss background reconnect management;
        # False disables that policy. Also gates the connector's post-connect secondary GATT volume
        # write. Independent from APP.RECONNECT primary/ASHA restart handling.
        # Values: True / False; session restart required.
        # CLI: --reconn-secondary-enabled | ENV: ASHA_RECONN_SECONDARY_ENABLED
        "SECONDARY_ENABLED": True,

        # [RECONN.SECONDARY_MODE] 'constant' reuses INITIAL_DELAY; 'incremental' multiplies the
        # previous delay by BACKOFF_MULTIPLIER and caps it. Other strings use INITIAL_DELAY *
        # multiplier**attempts (also capped); 'exponential' is a descriptive choice for that
        # branch, not a schema-enforced enum. Captured in frozen ReconnectBackoffSettings;
        # capped exponential math avoids intermediate overflow. Session reconstruction.
        # Values: string.
        # CLI: --reconn-secondary-mode | ENV: ASHA_RECONN_SECONDARY_MODE
        "SECONDARY_MODE": "incremental",

        # [RECONN.SECONDARY_INITIAL_DELAY] Seconds waited before the first reconnect cycle and each
        # constant-mode cycle; use a nonnegative duration.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --reconn-secondary-initial-delay | ENV: ASHA_RECONN_SECONDARY_INITIAL_DELAY
        "SECONDARY_INITIAL_DELAY": 5.0,

        # [RECONN.SECONDARY_MAX_DELAY] Seconds ceiling applied when growing reconnect delays. The
        # initial wait itself is INITIAL_DELAY; choose a cap at least that large.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --reconn-secondary-max-delay | ENV: ASHA_RECONN_SECONDARY_MAX_DELAY
        "SECONDARY_MAX_DELAY": 60.0,

        # [RECONN.SECONDARY_MAX_ATTEMPTS] Maximum outer reconnect cycles; 0 performs none, NOT
        # unlimited. Each cycle may contain RETRY_ATTEMPTS inner tries.
        # Values: integer 0..sys.maxsize.
        # CLI: --reconn-secondary-max-attempts | ENV: ASHA_RECONN_SECONDARY_MAX_ATTEMPTS
        "SECONDARY_MAX_ATTEMPTS": 10,

        # [RECONN.SECONDARY_BACKOFF_MULTIPLIER] Factor multiplying reconnect delay in growing
        # modes, not an additive number of seconds. Typically >=1; larger factors reach MAX_DELAY
        # sooner.
        # Values: finite number >= 0.
        # CLI: --reconn-secondary-backoff-multiplier | ENV:
        # ASHA_RECONN_SECONDARY_BACKOFF_MULTIPLIER
        "SECONDARY_BACKOFF_MULTIPLIER": 1.5,

        # [RECONN.SECONDARY_RETRY_ATTEMPTS] Inner connection tries within one secondary reconnect
        # cycle; zero preserves no inner tries (not unlimited). Captured as an exact
        # nonnegative integer. Separate from manual Pair and GATT write repetition.
        # Values: integer 0..sys.maxsize.
        # CLI: --reconn-secondary-retry-attempts | ENV: ASHA_RECONN_SECONDARY_RETRY_ATTEMPTS
        "SECONDARY_RETRY_ATTEMPTS": 2,

        # [RECONN.APPLY_GATT_ON_RECONNECT] True requests the configured secondary
        # characteristic/value after a confirmed secondary reconnect; False skips that
        # reconnect-time write. Not the GTK manual enable flag.
        # Values: True / False.
        # CLI: --reconn-apply-gatt-on-reconnect | ENV: ASHA_RECONN_APPLY_GATT_ON_RECONNECT
        "APPLY_GATT_ON_RECONNECT": True,

        # [RECONN.PARTIAL_RESTART_CLEAR_DEVICES] True clears the application device registry during
        # partial restart; False keeps it. Clearing the registry is not equivalent to deleting
        # BlueZ bonds.
        # Values: True / False.
        # CLI: --reconn-partial-restart-clear-devices | ENV:
        # ASHA_RECONN_PARTIAL_RESTART_CLEAR_DEVICES
        "PARTIAL_RESTART_CLEAR_DEVICES": True,

        # [RECONN.PARTIAL_RESTART_CLEAR_PROCESSED] True clears scanner processed-address
        # bookkeeping during partial restart so discovery can reconsider entries; False retains it.
        # Values: True / False.
        # CLI: --reconn-partial-restart-clear-processed | ENV:
        # ASHA_RECONN_PARTIAL_RESTART_CLEAR_PROCESSED
        "PARTIAL_RESTART_CLEAR_PROCESSED": True,

        # [RECONN.TOTAL_TIMEOUT] Seconds budget for the secondary CLI reconnect operation; async
        # path shares it across retries. Native D-Bus Connect uses its own budget.
        # Values: number > 0 up to threading.TIMEOUT_MAX; this + RECONN.ASYNC_TIMEOUT_BUFFER
        # must also stay within threading.TIMEOUT_MAX.
        # CLI: --reconn-total-timeout | ENV: ASHA_RECONN_TOTAL_TIMEOUT
        "TOTAL_TIMEOUT": 30.0,

        # [RECONN.ASYNC_TIMEOUT_BUFFER] Extra seconds on the caller's future-result wait for
        # asynchronous secondary reconnection; not permission for another wire attempt.
        # Values: number 0..threading.TIMEOUT_MAX; RECONN.TOTAL_TIMEOUT + this buffer must
        # also stay within threading.TIMEOUT_MAX.
        # CLI: --reconn-async-timeout-buffer | ENV: ASHA_RECONN_ASYNC_TIMEOUT_BUFFER
        "ASYNC_TIMEOUT_BUFFER": 5.0,
    },

    # DELAY -- Post-connection delay gate, independent from pre-connect pacing.
    "DELAY": {

        # [DELAY.CONNECTION_ENABLED] True enables the post-connection delay gate; False explicitly
        # disables it. Historical positive-seconds ENV/CLI shorthand enables only when no explicit
        # enable value was supplied.
        # Values: True / False.
        # CLI: --delay-connection-enabled | ENV: ASHA_DELAY_CONNECTION_ENABLED
        "CONNECTION_ENABLED": False,

        # [DELAY.CONNECTION_SECONDS] Seconds the connection-delay gate stays active; 0 has no
        # positive waiting interval. Uses ENV.DELAY_SECONDS_KEY for the custom environment
        # spelling. Monotonic expiry is observed on gate queries; no timer thread is created.
        # Not APP.PRE_CONNECT_DELAY.
        # Values: number; minimum 0.
        # CLI: --delay-connection-seconds | ENV: ASHA_DELAY_CONNECTION_SECONDS
        "CONNECTION_SECONDS": 5.0,

        # [DELAY.ONLY_AFTER_BOTH] True starts this delay only after at least one primary AND one
        # secondary are registered; False allows it without both classes. Can prevent delay
        # activation in role-only mode.
        # Values: True / False.
        # CLI: --delay-only-after-both | ENV: ASHA_DELAY_ONLY_AFTER_BOTH
        "ONLY_AFTER_BOTH": True,

        # [DELAY.APPLY_TO] 'all' accepts both triggering roles; 'primary' only primary; 'secondary'
        # only secondary. Does not change which devices are otherwise eligible to connect.
        # Values: string; choices 'all', 'primary', 'secondary'.
        # CLI: --delay-apply-to | ENV: ASHA_DELAY_APPLY_TO
        "APPLY_TO": "all",

        # [DELAY.RESET_AFTER_DISCONNECT] True clears the current delay deadline on an eligible
        # disconnect so a later connection can arm it again; False leaves the existing delay state
        # alone.
        # Values: True / False.
        # CLI: --delay-reset-after-disconnect | ENV: ASHA_DELAY_RESET_AFTER_DISCONNECT
        "RESET_AFTER_DISCONNECT": True,
    },

    # GTK -- UI and independent manual GATT controls; default GLib context only.
    "GTK": {
        # [GTK.GATT_ROW_MAX_WIDTH] Maximum manual-GATT row width in logical pixels; preserves the
        # centered, responsive layout.
        # Values: positive integer; restart required.
        # CLI: --gtk-gatt-row-max-width | ENV: ASHA_GTK_GATT_ROW_MAX_WIDTH
        "GATT_ROW_MAX_WIDTH": 480,
        # [GTK.GATT_ONLY_TITLE] Alternate title when latency controls are hidden and WINDOW_TITLE
        # still equals the factory title.
        # Values: string; restart required.
        # CLI: --gtk-gatt-only-title | ENV: ASHA_GTK_GATT_ONLY_TITLE
        "GATT_ONLY_TITLE": "ASHA GATT Control",
        "GATT": {

            # [GTK.GATT.ALLOW] True enables manual GTK GATT requests; False rejects/disables them.
            # Independent from GATT.ALLOW, APP.CLEAN_STATE and audio-combiner enable.
            # Values: True / False.
            # CLI: --gtk-gatt-allow | ENV: ASHA_GTK_GATT_ALLOW
            "ALLOW": True,

            # [GTK.GATT.VOLUME_ID] Characteristic UUID for manual writes to primary devices; full
            # 128-bit UUID, or a supported four-hex-digit short UUID on native D-Bus. Not inferred
            # from device name. Cache mode prefetches this UUID; restart after edits.
            # Values: string.
            # CLI: --gtk-gatt-volume-id | ENV: ASHA_GTK_GATT_VOLUME_ID
            "VOLUME_ID": "00e4ca9e-ab14-41e4-8823-f9e70c7e91df",

            # [GTK.GATT.VOLUME_SEC_ID] Characteristic UUID for manual secondary writes; independent
            # from automatic GATT.VOLUME_SEC_ID. Cache mode prefetches both manual UUIDs; restart
            # after edits.
            # Values: string.
            # CLI: --gtk-gatt-volume-sec-id | ENV: ASHA_GTK_GATT_VOLUME_SEC_ID
            "VOLUME_SEC_ID": "00e4ca9e-ab14-41e4-8823-f9e70c7e91df",

            # [GTK.GATT.VOLUME_VALUE] Manual controller fallback hex value for an empty request,
            # e.g. '0xff'. The editable GTK entry initially uses resolved automatic
            # GATT.VOLUME_VALUE instead. Intent/backend confirmation is not physical-volume
            # readback. Must be one hex byte (optional 0x); an invalid value now fails preflight and
            # controller construction instead of the first empty request. Session restart.
            # Values: string; one hex byte, e.g. '0xE0'.
            # CLI: --gtk-gatt-volume-value | ENV: ASHA_GTK_GATT_VOLUME_VALUE
            "VOLUME_VALUE": "0xff",

            # [GTK.GATT.TRIGGER_MODE] 'fixed' waits TRIGGER_DURATION before every manual
            # repetition; 'increment' waits duration * repetition number (1,2,...). Default fixed +
            # 0 seconds sends without a configured pre-write delay. Frozen ManualGattSettings;
            # session restart.
            # Values: string; choices 'fixed', 'increment'.
            # CLI: --gtk-gatt-trigger-mode | ENV: ASHA_GTK_GATT_TRIGGER_MODE
            "TRIGGER_MODE": "fixed",

            # [GTK.GATT.TRIGGER_DURATION] Seconds of configured pre-write delay for each manual
            # repetition, interpreted by TRIGGER_MODE; 0 removes that delay. Not a D-Bus timeout.
            # Must be finite. Session restart.
            # Values: number; minimum 0; maximum 60.
            # CLI: --gtk-gatt-trigger-duration | ENV: ASHA_GTK_GATT_TRIGGER_DURATION
            "TRIGGER_DURATION": 0.0,

            # [GTK.GATT.FREQUENCY_INT] Manual repetitions per selected device, NOT Hz. 1 means one
            # write. Further repetitions stop after an unconfirmed result; this does not authorize
            # retrying a timeout.
            # Values: integer; minimum 1; maximum 100.
            # CLI: --gtk-gatt-frequency-int | ENV: ASHA_GTK_GATT_FREQUENCY_INT
            "FREQUENCY_INT": 1,

            # [GTK.GATT.RESOLUTION_STRATEGY] 'fresh_per_write' (default) obtains a fresh
            # managed-object snapshot before EACH GTK write, resolves selected
            # Device1/UUID/ownership, and never consumes the manual connection cache.
            # 'connection_scoped_cache' asynchronously prefetches configured manual UUID paths only
            # after Connected AND ServicesResolved; repeated clicks use a validated cached path
            # without per-click enumeration. Requires BT.USE_DBUS=True and functioning existing
            # D-Bus/GLib notifications; validation rejects bluetoothctl mode. Cache entries have a
            # backend epoch plus monotonic per-device generation; delayed connection-A replies
            # cannot populate connection B. Clear on disconnect/readiness loss, address/ownership
            # changes, relevant GATT additions/removals, Device1 removal, adapter loss, BlueZ owner
            # change, reinitialization/close, or cached-write exception. Qualifying lifecycle
            # events can populate again. Cache miss/not-ready/stale entry sends NO write: no hidden
            # fresh fallback and no click-triggered resolution loop. Either mode submits at most
            # one WriteValue per repetition and never automatically repeats an uncertain write. A
            # remote disconnect after admission remains possible. Restart to change strategy/UUIDs.
            # Automatic ASHA GATT policy and GTK window lifecycle are unaffected.
            # Values: string; choices 'connection_scoped_cache', 'fresh_per_write'.
            # CLI: --gtk-gatt-resolution-strategy | ENV: ASHA_GTK_GATT_RESOLUTION_STRATEGY
            "RESOLUTION_STRATEGY": "fresh_per_write",

            # [GTK.GATT.WRITE_TIMEOUT] Seconds for each manual backend write call. A timeout is
            # unconfirmed, not proof nothing reached the device; never automatically resend it.
            # Values: number; minimum 0.1; maximum 60.
            # CLI: --gtk-gatt-write-timeout | ENV: ASHA_GTK_GATT_WRITE_TIMEOUT
            "WRITE_TIMEOUT": 4.0,

            # [GTK.GATT.READ_TIMEOUT] Seconds for the retained manual read API when called
            # programmatically. The GTK volume UI does NOT issue ReadValue/readback or use this as
            # confirmation of physical volume.
            # Values: number; minimum 0.1; maximum 60.
            # CLI: --gtk-gatt-read-timeout | ENV: ASHA_GTK_GATT_READ_TIMEOUT
            "READ_TIMEOUT": 4.0,
        },

        # [GTK.ENABLED] True enables the GTK control UI when GTK is available; False keeps normal
        # startup headless. Headless startup with both target lists empty exits using
        # APP.EXIT_CODE_NO_DEVICES before resources. Does not imply audio/Bluetooth success.
        # Values: True / False.
        # CLI: --gtk-enabled | ENV: ASHA_GTK_ENABLED
        "ENABLED": False,

        # [GTK.WIDGET_CREATE_TIMEOUT] Seconds a worker may wait for GTK widget/window creation
        # acknowledgement; do not confuse with a wire-operation budget.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --gtk-widget-create-timeout | ENV: ASHA_GTK_WIDGET_CREATE_TIMEOUT
        "WIDGET_CREATE_TIMEOUT": 5.0,

        # [GTK.WIDGET_POLL_INTERVAL] Seconds between checks while waiting for widget creation; UI
        # work remains on the default GLib context.
        # Values: number > 0 up to threading.TIMEOUT_MAX.
        # CLI: --gtk-widget-poll-interval | ENV: ASHA_GTK_WIDGET_POLL_INTERVAL
        "WIDGET_POLL_INTERVAL": 0.05,

        # [GTK.RESTART_CLOSE_TIMEOUT] Seconds allowed for acknowledging GUI closure during restart
        # handling; KEEP_ON_RECONNECT can preserve the window instead.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --gtk-restart-close-timeout | ENV: ASHA_GTK_RESTART_CLOSE_TIMEOUT
        "RESTART_CLOSE_TIMEOUT": 3.0,

        # [GTK.THREAD_JOIN_TIMEOUT] Seconds allowed for the GUI manager's bounded thread
        # shutdown/join path. Does not move GTK onto a competing GLib context.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --gtk-thread-join-timeout | ENV: ASHA_GTK_THREAD_JOIN_TIMEOUT
        "THREAD_JOIN_TIMEOUT": 3.0,

        # [GTK.UI_POLL_INTERVAL] Seconds for the GUI manager's existing service-loop/event checks;
        # not a new Bluetooth polling mechanism.
        # Values: number > 0 up to threading.TIMEOUT_MAX.
        # CLI: --gtk-ui-poll-interval | ENV: ASHA_GTK_UI_POLL_INTERVAL
        "UI_POLL_INTERVAL": 0.1,

        # [GTK.KEEP_ON_RECONNECT] True keeps the window during ASHA restart/reconnect handling;
        # False permits existing restart-driven close behavior. Ordinary DeviceDisconnected is not
        # itself a window-close instruction.
        # Values: True / False.
        # CLI: --gtk-keep-on-reconnect | ENV: ASHA_GTK_KEEP_ON_RECONNECT
        "KEEP_ON_RECONNECT": False,

        # [GTK.WINDOW_TITLE] Human-readable GTK window title; not the desktop application ID or a
        # device-selection string.
        # Values: string.
        # CLI: --gtk-window-title | ENV: ASHA_GTK_WINDOW_TITLE
        "WINDOW_TITLE": "ASHA Latency Control",

        # [GTK.RESTART_BUTTON_LABEL] Label of the button that closes and recreates the GTK window.
        # Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-restart-button-label | ENV: ASHA_GTK_RESTART_BUTTON_LABEL
        "RESTART_BUTTON_LABEL": "Restart GUI",

        # [GTK.DEVICES_NONE_TEXT] Device-list text shown while no device is connected. Display
        # text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-devices-none-text | ENV: ASHA_GTK_DEVICES_NONE_TEXT
        "DEVICES_NONE_TEXT": "Devices: none",

        # [GTK.DEVICES_PREFIX] Text placed before the comma-separated "name (type)" list of
        # connected devices. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-devices-prefix | ENV: ASHA_GTK_DEVICES_PREFIX
        "DEVICES_PREFIX": "Devices: ",

        # [GTK.APPLY_BUTTON_LABEL] Label of the button that applies the two latency values
        # (latency controls only). Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-apply-button-label | ENV: ASHA_GTK_APPLY_BUTTON_LABEL
        "APPLY_BUTTON_LABEL": "Apply",

        # [GTK.RESET_BUTTON_LABEL] Label of the button that restores the resolved startup
        # latencies (latency controls only). Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-reset-button-label | ENV: ASHA_GTK_RESET_BUTTON_LABEL
        "RESET_BUTTON_LABEL": "Reset to startup",

        # [GTK.RESET_BUTTON_TOOLTIP] Tooltip of the reset button; the button restores the resolved
        # startup configuration either way. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-reset-button-tooltip | ENV: ASHA_GTK_RESET_BUTTON_TOOLTIP
        "RESET_BUTTON_TOOLTIP": "Restore resolved startup configuration (ENV/CLI/file), not factory defaults",

        # [GTK.LATENCY_HEADING] Heading above the two latency spin buttons (latency controls
        # only); the values stay milliseconds. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-latency-heading | ENV: ASHA_GTK_LATENCY_HEADING
        "LATENCY_HEADING": "Latency Settings (ms)",

        # [GTK.GATT_VOLUME_HEADING] Heading above the manual GATT volume entry; the entry still
        # accepts one hex byte. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-volume-heading | ENV: ASHA_GTK_GATT_VOLUME_HEADING
        "GATT_VOLUME_HEADING": "GATT Volume (hex)",

        # [GTK.GATT_TRIGGER_LABEL] Label of the button that sends the manual GATT volume write.
        # Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-trigger-label | ENV: ASHA_GTK_GATT_TRIGGER_LABEL
        "GATT_TRIGGER_LABEL": "Trigger GATT",

        # [GTK.GATT_INVALID_PLACEHOLDER] Placeholder of the volume entry when the configured
        # automatic volume is not one hex byte. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-invalid-placeholder | ENV: ASHA_GTK_GATT_INVALID_PLACEHOLDER
        "GATT_INVALID_PLACEHOLDER": "Invalid configured volume",

        # [GTK.GATT_VOLUME_TOOLTIP] Tooltip of the volume entry while it shows the configured
        # automatic value. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-volume-tooltip | ENV: ASHA_GTK_GATT_VOLUME_TOOLTIP
        "GATT_VOLUME_TOOLTIP": "Configured automatic ASHA volume (GATT.VOLUME_VALUE); not write confirmation",

        # [GTK.GATT_MIXED_PLACEHOLDER] Placeholder of the volume entry when connected devices last
        # applied different values. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-mixed-placeholder | ENV: ASHA_GTK_GATT_MIXED_PLACEHOLDER
        "GATT_MIXED_PLACEHOLDER": "Different device values",

        # [GTK.GATT_UNREADABLE_PLACEHOLDER] Placeholder of the volume entry when a last-applied
        # value cannot be shown. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-unreadable-placeholder | ENV: ASHA_GTK_GATT_UNREADABLE_PLACEHOLDER
        "GATT_UNREADABLE_PLACEHOLDER": "Read unavailable",

        # [GTK.GATT_APPLIED_TOOLTIP_HEADER] First tooltip line above the per-device last-applied
        # values; it does not change what is reported. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-applied-tooltip-header | ENV: ASHA_GTK_GATT_APPLIED_TOOLTIP_HEADER
        "GATT_APPLIED_TOOLTIP_HEADER": "Last applied (backend-confirmed, not readback):",

        # [GTK.GATT_READY_TEXT] Status line shown while manual GATT writes can be triggered (Bluetooth started,
        # manual GATT allowed, at least one device connected). Display text only; readiness is
        # decided by the controller, not by this text.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-ready-text | ENV: ASHA_GTK_GATT_READY_TEXT
        "GATT_READY_TEXT": "Ready: manual GATT can be triggered",

        # [GTK.GATT_BUSY_TEXT] Readiness line while Bluetooth startup, restart or shutdown blocks manual GATT
        # writes. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-busy-text | ENV: ASHA_GTK_GATT_BUSY_TEXT
        "GATT_BUSY_TEXT": "Not ready: Bluetooth startup/restart/shutdown in progress",

        # [GTK.GATT_SETTINGS_ERROR_PREFIX] Readiness prefix when the manual GATT settings are invalid; shown as
        # '<prefix>: <validation error>'. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-settings-error-prefix | ENV: ASHA_GTK_GATT_SETTINGS_ERROR_PREFIX
        "GATT_SETTINGS_ERROR_PREFIX": "Not ready",

        # [GTK.GATT_DISABLED_TEXT] Readiness line when GTK.GATT.ALLOW is false. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-disabled-text | ENV: ASHA_GTK_GATT_DISABLED_TEXT
        "GATT_DISABLED_TEXT": "Not ready: manual GATT is disabled",

        # [GTK.GATT_NO_DEVICES_TEXT] Readiness line when no device is connected. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-no-devices-text | ENV: ASHA_GTK_GATT_NO_DEVICES_TEXT
        "GATT_NO_DEVICES_TEXT": "Not ready: no connected devices",

        # [GTK.GATT_UNAVAILABLE_TEXT] Readiness line when the window has no manual GATT controller. Display
        # text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-unavailable-text | ENV: ASHA_GTK_GATT_UNAVAILABLE_TEXT
        "GATT_UNAVAILABLE_TEXT": "Not ready: manual GATT controller unavailable",

        # [GTK.GATT_ENTRY_INVALID_TEXT] Readiness line when the controller is ready but the volume entry does
        # not hold one hex byte. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-entry-invalid-text | ENV: ASHA_GTK_GATT_ENTRY_INVALID_TEXT
        "GATT_ENTRY_INVALID_TEXT": "Not ready: enter one hex byte",

        # [GTK.GATT_EMPTY_ENTRY_STATUS] Status after the trigger button is pressed with an empty volume entry;
        # nothing is queued. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-empty-entry-status | ENV: ASHA_GTK_GATT_EMPTY_ENTRY_STATUS
        "GATT_EMPTY_ENTRY_STATUS": "Enter a hex volume value",

        # [GTK.GATT_INVALID_ENTRY_STATUS] Status after the trigger button is pressed with an entry that is not one
        # hex byte; nothing is queued. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-invalid-entry-status | ENV: ASHA_GTK_GATT_INVALID_ENTRY_STATUS
        "GATT_INVALID_ENTRY_STATUS": "Enter one hex byte, e.g. 0xE0",

        # [GTK.GATT_QUEUED_TEMPLATE] Status after a request is queued. {volume} is replaced by the entered
        # value; write {{ and }} for literal braces. Display text only.
        # Values: NUL-free UTF-8 text whose only str.format fields are {volume}; session restart required.
        # CLI: --gtk-gatt-queued-template | ENV: ASHA_GTK_GATT_QUEUED_TEMPLATE
        "GATT_QUEUED_TEMPLATE": "Queued: {volume}",

        # [GTK.GATT_INVALID_VOLUME_STATUS] Request status when the controller rejects a volume that is not one hex
        # byte. Display text only; the one-byte check itself is fixed.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-invalid-volume-status | ENV: ASHA_GTK_GATT_INVALID_VOLUME_STATUS
        "GATT_INVALID_VOLUME_STATUS": "Volume must be one hex byte, e.g. 0xE0",

        # [GTK.GATT_DISABLED_STATUS] Request status when GTK.GATT.ALLOW is false; nothing is written. Display
        # text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-disabled-status | ENV: ASHA_GTK_GATT_DISABLED_STATUS
        "GATT_DISABLED_STATUS": "GTK GATT is disabled",

        # [GTK.GATT_NO_DEVICES_STATUS] Request status when no device is connected; nothing is written. Display
        # text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-no-devices-status | ENV: ASHA_GTK_GATT_NO_DEVICES_STATUS
        "GATT_NO_DEVICES_STATUS": "No connected devices",

        # [GTK.GATT_BUSY_STATUS] Request status when Bluetooth startup, restart or shutdown refuses the
        # request; nothing is written. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-busy-status | ENV: ASHA_GTK_GATT_BUSY_STATUS
        "GATT_BUSY_STATUS": "Bluetooth startup/restart/shutdown in progress",

        # [GTK.GATT_SUPERSEDED_STATUS] Request status when a newer request cancels unsent repetitions; writes
        # already sent are not undone. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-superseded-status | ENV: ASHA_GTK_GATT_SUPERSEDED_STATUS
        "GATT_SUPERSEDED_STATUS": "Unsent GTK GATT writes canceled",

        # [GTK.GATT_DISCONNECTED_STATUS] Failure detail when a device disconnects before its write; shown as
        # '<prefix>: <this text>: <address>'. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-disconnected-status | ENV: ASHA_GTK_GATT_DISCONNECTED_STATUS
        "GATT_DISCONNECTED_STATUS": "Device disconnected before GTK GATT write",

        # [GTK.GATT_UNCONFIRMED_STOP_STATUS] Failure detail when the backend does not confirm a write; the remaining
        # repetitions are stopped and never retried. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-unconfirmed-stop-status | ENV: ASHA_GTK_GATT_UNCONFIRMED_STOP_STATUS
        "GATT_UNCONFIRMED_STOP_STATUS": "Write not confirmed; remaining repetitions stopped",

        # [GTK.GATT_COMPLETED_TEMPLATE] Request status after every write was confirmed. {volume} is the written
        # value and {written} the number of confirmed writes; {{ and }} give literal braces.
        # Display text only.
        # Values: NUL-free UTF-8 text whose only str.format fields are {volume} and {written}; session restart required.
        # CLI: --gtk-gatt-completed-template | ENV: ASHA_GTK_GATT_COMPLETED_TEMPLATE
        "GATT_COMPLETED_TEMPLATE": "Completed: {volume} ({written} write(s))",

        # [GTK.GATT_BOOKKEEPING_ERROR_PREFIX] Failure prefix when the backend confirmed the write but local bookkeeping
        # failed; shown as '<prefix>: <error>'. Display text only; the outcome classification
        # is fixed.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-bookkeeping-error-prefix | ENV: ASHA_GTK_GATT_BOOKKEEPING_ERROR_PREFIX
        "GATT_BOOKKEEPING_ERROR_PREFIX": "Backend confirmed; bookkeeping error",

        # [GTK.GATT_NOT_ATTEMPTED_PREFIX] Failure prefix when the failing write was never sent; shown as
        # '<prefix>: <error>'. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-not-attempted-prefix | ENV: ASHA_GTK_GATT_NOT_ATTEMPTED_PREFIX
        "GATT_NOT_ATTEMPTED_PREFIX": "Not attempted",

        # [GTK.GATT_UNCONFIRMED_PREFIX] Failure prefix when a write was sent but not confirmed; shown as
        # '<prefix>: <error>'. Display text only.
        # Values: NUL-free UTF-8 text (may be empty); session restart required.
        # CLI: --gtk-gatt-unconfirmed-prefix | ENV: ASHA_GTK_GATT_UNCONFIRMED_PREFIX
        "GATT_UNCONFIRMED_PREFIX": "Write not confirmed",

        # [GTK.WINDOW_WIDTH] Requested initial window width in logical pixels. Content can require
        # more space; this does not change the centered manual-GATT row's 480-pixel maximum.
        # Values: integer -1..2147483647 (2**31-1); -1 leaves the width unset (GTK natural
        # size).
        # CLI: --gtk-window-width | ENV: ASHA_GTK_WINDOW_WIDTH
        "WINDOW_WIDTH": 300,

        # [GTK.WINDOW_HEIGHT] Requested initial window height in logical pixels; natural widget
        # sizes/layout may require more than this hint.
        # Values: integer -1..2147483647 (2**31-1); -1 leaves the height unset (GTK natural
        # size).
        # CLI: --gtk-window-height | ENV: ASHA_GTK_WINDOW_HEIGHT
        "WINDOW_HEIGHT": 200,

        # [GTK.LATENCY_MIN] Lower GTK latency-control bound in milliseconds; must not exceed
        # LATENCY_MAX. Only relevant when the real combiner's controls are shown.
        # Values: integer; minimum 0; maximum 500.
        # CLI: --gtk-latency-min | ENV: ASHA_GTK_LATENCY_MIN
        "LATENCY_MIN": 0,

        # [GTK.LATENCY_MAX] Upper GTK latency-control bound in milliseconds; must be at least
        # LATENCY_MIN. Distinct from packet-loss adjustment ceiling.
        # Values: integer; minimum 0; maximum 500.
        # CLI: --gtk-latency-max | ENV: ASHA_GTK_LATENCY_MAX
        "LATENCY_MAX": 500,

        # [GTK.LATENCY_STEP] Positive integer millisecond increment for the GTK latency control;
        # zero is invalid.
        # Values: integer 1..2147483647 (2**31-1).
        # CLI: --gtk-latency-step | ENV: ASHA_GTK_LATENCY_STEP
        "LATENCY_STEP": 1,

        # [GTK.MARGIN] Outer widget margin in logical pixels; use a nonnegative integer. 0 removes
        # the configured margin.
        # Values: integer 0..2147483647 (2**31-1).
        # CLI: --gtk-margin | ENV: ASHA_GTK_MARGIN
        "MARGIN": 10,

        # [GTK.LAYOUT_SPACING] Logical-pixel spacing between layout items; 0 permits no extra
        # spacing. Does not change the GATT row's width cap.
        # Values: integer; minimum 0; maximum 100.
        # CLI: --gtk-layout-spacing | ENV: ASHA_GTK_LAYOUT_SPACING
        "LAYOUT_SPACING": 10,

        # [GTK.GATT_VOLUME_ENTRY_MAX_LEN] Maximum characters in the editable manual hex-value
        # entry, including any 0x prefix. This is a text limit, not an allowed physical volume
        # range.
        # Values: integer; minimum 1; maximum 128.
        # CLI: --gtk-gatt-volume-entry-max-len | ENV: ASHA_GTK_GATT_VOLUME_ENTRY_MAX_LEN
        "GATT_VOLUME_ENTRY_MAX_LEN": 10,

        # [GTK.WINDOW_READY_POLL_SLICE] Seconds per event-wait slice while waiting for the
        # window-ready condition; keeps waiting bounded/responsive.
        # Values: number; minimum 0.005; maximum 1.0.
        # CLI: --gtk-window-ready-poll-slice | ENV: ASHA_GTK_WINDOW_READY_POLL_SLICE
        "WINDOW_READY_POLL_SLICE": 0.1,
    },

    # GTK_APP -- Desktop application identity.
    "GTK_APP": {

        # [GTK_APP.APPLICATION_ID] GTK application identifier, normally a stable reverse-DNS name.
        # Changing it affects desktop/application identity, not BlueZ service identity.
        # Values: GLib application ID: at least two dot-separated elements of A-Z a-z 0-9 _ -,
        # no element starting with a digit, at most 255 characters; session restart required.
        # CLI: --gtk-app-application-id | ENV: ASHA_GTK_APP_APPLICATION_ID
        "APPLICATION_ID": "com.asha.manager",
    },

    # [BLACKLIST] Name substrings rejected by connector admission, e.g. the DFU adapter name.
    # Captured in frozen DeviceNameSettings; does not suppress native discovery/enumeration.
    # Empty list removes name exclusions; an empty-string entry matches every name (legacy).
    # APP.FILTER_DFU is an independent active gate, not an alias. Session reconstruction required.
    # Values: list.
    # CLI: --blacklist | ENV: ASHA_BLACKLIST
    "BLACKLIST": ["AudioStream Adapter DFU"],

    # ASHA -- External sink process options; no global timeout policy is invented.
    "ASHA": {

        # [ASHA.STARTUP_DELAY] Seconds of fallback settling after spawning the sink when no
        # startup-ready marker is configured; the child is then checked once for exit. Not proof
        # the remote GATT service is ready. Captured by AshaProcessManager; session restart.
        # Values: finite seconds; minimum 0; maximum platform threading.TIMEOUT_MAX.
        # CLI: --asha-startup-delay | ENV: ASHA_ASHA_STARTUP_DELAY
        "STARTUP_DELAY": 0.5,

        # [ASHA.STARTUP_READY_MARKER] Literal, case-sensitive child-output substring to wait for
        # during startup, matched across read boundaries; empty string uses STARTUP_DELAY instead.
        # Choose an actual message from the configured sink executable.
        # Values: string.
        # CLI: --asha-startup-ready-marker | ENV: ASHA_ASHA_STARTUP_READY_MARKER
        "STARTUP_READY_MARKER": "",

        # [ASHA.STARTUP_READY_TIMEOUT] Seconds to wait for a nonempty STARTUP_READY_MARKER.
        # Existing code warns and proceeds if the marker is not observed by this timeout; this is
        # not confirmed readiness or a strict startup-failure deadline. Nonpositive values warn and
        # proceed without reading. Select slices are not clipped, so the wait can exceed this by up
        # to one ASHA.SELECT_TIMEOUT slice. Running monitor TIMEOUT_QS is separate.
        # Values: finite seconds.
        # CLI: --asha-startup-ready-timeout | ENV: ASHA_ASHA_STARTUP_READY_TIMEOUT
        "STARTUP_READY_TIMEOUT": 10.0,

        # [ASHA.TERMINATE_GRACE] RESERVED/STORED ONLY: loaded into process settings but no current
        # termination operation consumes this generic grace value. SHUTDOWN_GRACE_TIMEOUT and
        # TERMINATE_WAIT_TIMEOUT are the active distinct budgets.
        # Values: number.
        # CLI: --asha-terminate-grace | ENV: ASHA_ASHA_TERMINATE_GRACE
        "TERMINATE_GRACE": 1.0,

        # [ASHA.TERMINATE_POLL] RESERVED/STORED ONLY: no current termination poll consumes this
        # value. KILL_POLL_INTERVAL is a separate active process-cleanup setting.
        # Values: number.
        # CLI: --asha-terminate-poll | ENV: ASHA_ASHA_TERMINATE_POLL
        "TERMINATE_POLL": 0.1,

        # [ASHA.SELECT_TIMEOUT] Seconds per select() slice while waiting for the startup-ready
        # marker on the startup output (PTY or pipe per ASHA.USE_PTY); not the running output
        # monitor's APP.ASHA_MONITOR_SELECT_TIMEOUT.
        # Values: finite seconds; minimum 0; maximum platform threading.TIMEOUT_MAX.
        # CLI: --asha-select-timeout | ENV: ASHA_ASHA_SELECT_TIMEOUT
        "SELECT_TIMEOUT": 0.1,

        # [ASHA.READ_BUF_SIZE] Bytes per startup marker-wait os.read (PTY or pipe); positive
        # integer up to platform sys.maxsize. Use plain integer/decimal-integer text for exact
        # boundary handling; fractional/scientific coercion and generic session overlays can lose
        # precision. Running monitor uses its own APP.ASHA_MONITOR_READ_BUF_SIZE.
        # Values: integer; minimum 1; maximum platform sys.maxsize.
        # CLI: --asha-read-buf-size | ENV: ASHA_ASHA_READ_BUF_SIZE
        "READ_BUF_SIZE": 1024,

        # [ASHA.ARGS] Base argv tokens passed to the external sink. Defaults request threaded
        # buffering, 2M PHY and sink-specific timeout 200; option meanings/units belong to that
        # executable, not Python's operation timeouts.
        # Values: list of NUL-free argv strings; text sources take a JSON array or comma list.
        # CLI: --asha-args | ENV: ASHA_ASHA_ARGS
        "ARGS": ["--buffer_algorithm", "threaded", "--phy2m", "--timeout", "200"],

        # [ASHA.EXTRA_ARGS] Additional argv tokens appended after ARGS; empty list adds none.
        # Validate against the installed sink's supported command-line interface.
        # Values: list of NUL-free argv strings.
        # CLI: --asha-extra-args | ENV: ASHA_ASHA_EXTRA_ARGS
        "EXTRA_ARGS": [],

        # [ASHA.SINK_VOLUME] Stream volume passed to the launched sink as the two separate
        # subprocess arguments ["--volume", "<value>"] (never a shell string). The documented
        # sink CLI range is -128..0 with help text "Stream volume from -128 to 0
        # [Default: -64]"; the registered default -64 therefore reproduces the sink's own
        # default byte exactly. Encoding verified against the actual sink source
        # (asha_pipewire_sink, asha/Config.cxx and asha/Side.cxx, master 9ced203): the CLI
        # value is parsed with ReadInt(-128, 0) into int8_t s_left_volume/s_right_volume
        # (default -64) and written to the ASHA Volume characteristic as
        # m_char.volume.Command({(uint8_t)m_volume}) -- ordinary signed 8-bit two's
        # complement, i.e. unsigned_byte = signed_volume & 0xFF: -128 -> 0x80, -100 -> 0x9C,
        # -64 -> 0xC0, -60 -> 0xC4, -1 -> 0xFF, 0 -> 0x00 (the --volume argument
        # rejects values > 0; only the sink's runtime stream-volume setter clamps them to 0).
        # The sink's argv loop applies each option occurrence in order and the last
        # --volume wins, so the automatic tokens are emitted BEFORE ASHA.ARGS and
        # ASHA.EXTRA_ARGS: an explicit --volume token there keeps precedence over this
        # setting, preserving existing launch behavior. This argument sets the initial
        # stream volume at sink launch; the manager does not adjust the volume of an
        # already-running sink (the sink itself reacts to system volume changes through
        # PipeWire). It is unrelated to GATT.VOLUME_VALUE, GTK manual writes and
        # ASHA_CONTROL.VOLUME (the Start payload byte). Every launch, restart and
        # relaunch rebuilds the argv through the same profile, so the effective value
        # applies on each subsequent launch. Session restart.
        # This decimal setting is the original spelling of the startup volume. When
        # ASHA.STARTUP_VOLUME_VALUE is set in any source (ENV, CLI, user JSON or hardware
        # profile) that hexadecimal setting decides instead; ASHA.STARTUP_VOLUME_ENABLED=false
        # suppresses the automatic --volume argument altogether (either spelling).
        # Values: integer -128..0 (booleans rejected).
        # CLI: --asha-sink-volume | ENV: ASHA_ASHA_SINK_VOLUME
        "SINK_VOLUME": -64,

        # [ASHA.STARTUP_VOLUME_ENABLED] True (the default) launches the sink with the configured
        # startup volume, exactly as before: --volume <value> is added to the sink argv at process
        # creation. False adds no --volume argument from configuration, so the sink starts with
        # its own default (-64, the same byte as the registered default). A volume the user
        # requested through the GTK GATT volume entry still feeds later launches, and an explicit
        # --volume in ASHA.ARGS / ASHA.EXTRA_ARGS still applies; neither is the configured
        # startup volume. Never touches the GATT volume characteristic, per-device volumes, the
        # Start payload byte (ASHA_CONTROL.VOLUME) or the volume of an already-running sink.
        # Values: True / False; session restart required.
        # CLI: --asha-startup-volume-enabled | ENV: ASHA_ASHA_STARTUP_VOLUME_ENABLED
        "STARTUP_VOLUME_ENABLED": True,

        # [ASHA.STARTUP_VOLUME_VALUE] Startup volume as one ASHA volume byte in hexadecimal
        # ('0xC0', '0xc0' or 'C0'; one or two hex digits). The byte is the sink's signed 8-bit
        # two's-complement encoding (0x80 = -128 ... 0xFF = -1, 0x00 = 0) and is passed to the sink
        # as the DECIMAL integer it decodes to (0xC0 -> '--volume -64'): the sink parses --volume
        # with std::stoi in -128..0, so a hexadecimal token would be misread and a positive value
        # is rejected. Values 0x01..0x7F (positive, outside the sink's range), anything that is
        # not 1-2 hex digits, negative or non-text values are configuration errors; nothing is
        # clamped. The default 0xC0 is the previous behavior (-64, the sink's own default).
        # When this setting is set in any source it takes precedence over ASHA.SINK_VOLUME.
        # Values: hexadecimal string 0x00 or 0x80..0xFF; session restart required.
        # CLI: --asha-startup-volume-value | ENV: ASHA_ASHA_STARTUP_VOLUME_VALUE
        "STARTUP_VOLUME_VALUE": "0xC0",

        # [ASHA.VOLUME_BYTE_BASE] Numeric base used to decode one requested ASHA
        # volume byte string (the byte a user requests through the GTK GATT volume
        # entry, recorded by RequestedVolumeState) into the signed --volume value
        # fed to the launched sink on the second session onward. The registered
        # default 16 decodes the manual-GATT hex grammar exactly (core.requested_volume
        # hex_to_volume: int(hex_str, 16)); the canonical recorded spelling is
        # produced with ASHA.VOLUME_BYTE_FORMAT and the decode itself is parameterized
        # by ASHA.VOLUME_BYTE_SIGN_BOUNDARY and ASHA.VOLUME_BYTE_MODULUS. A value the
        # configured base cannot decode is never fatal: the holder keeps the
        # configured launch value and logs the skipped override. Session restart.
        # Values: integer 2..36 (Python int() base domain; booleans rejected).
        # CLI: --asha-volume-byte-base | ENV: ASHA_ASHA_VOLUME_BYTE_BASE
        "VOLUME_BYTE_BASE": 16,

        # [ASHA.VOLUME_BYTE_SIGN_BOUNDARY] Sign boundary of the requested-volume byte
        # decode: recorded byte values >= this boundary are decoded negative by
        # subtracting ASHA.VOLUME_BYTE_MODULUS (the signed 8-bit two's-complement
        # rule: default 128 means bytes 0x80..0xFF decode to -128..-1, 0x00..0x7F to
        # 0..127, exactly matching the sink encoding unsigned_byte = signed_volume &
        # 0xFF). Boundary 256 never subtracts and decodes the byte unsigned. Session
        # restart.
        # Values: integer 0..65536 (<= VOLUME_BYTE_MODULUS; booleans rejected).
        # CLI: --asha-volume-byte-sign-boundary | ENV:
        # ASHA_ASHA_VOLUME_BYTE_SIGN_BOUNDARY
        "VOLUME_BYTE_SIGN_BOUNDARY": 128,

        # [ASHA.VOLUME_BYTE_MODULUS] Two's-complement modulus of the requested-volume
        # byte decode: the value subtracted from byte values at or above
        # ASHA.VOLUME_BYTE_SIGN_BOUNDARY (default 256 turns 0x80..0xFF into
        # -128..-1, the exact inverse of the sink's unsigned_byte = signed_volume &
        # 0xFF encoding; see defaults for ASHA.SINK_VOLUME). Session restart.
        # Values: integer 2..65536 (booleans rejected).
        # CLI: --asha-volume-byte-modulus | ENV: ASHA_ASHA_VOLUME_BYTE_MODULUS
        "VOLUME_BYTE_MODULUS": 256,

        # [ASHA.VOLUME_BYTE_FORMAT] Canonical spelling of one requested ASHA volume
        # byte everywhere it surfaces: the GATT one-shot script's volume token, the
        # outcome reports and the sink-launch log all show this one form (default
        # '0x%02X', the historical spelling, e.g. 0xC0). One zero-padded hex
        # directive with an optional 0x/0X prefix; the manual-GATT grammar accepts
        # the produced spelling back. Session restart.
        # Values: text matching an optional 0x/0X prefix plus one %0N x/X directive
        # (e.g. '0x%02X', '0x%02x', '%02X').
        # CLI: --asha-volume-byte-format | ENV: ASHA_ASHA_VOLUME_BYTE_FORMAT
        "VOLUME_BYTE_FORMAT": "0x%02X",

        # [ASHA.TERMINATE_SIGNAL] Signal for process termination/escalation, normally SIGTERM;
        # separate from graceful SHUTDOWN_SIGNAL. Used by the manager's terminate() and the
        # monitor's shutdown escalation. Resolved once at construction; unknown, empty or numeric
        # names are rejected before effects (they previously fell back silently).
        # Values: case-insensitive signal.Signals name (aliases such as SIGIOT allowed).
        # CLI: --asha-terminate-signal | ENV: ASHA_ASHA_TERMINATE_SIGNAL
        "TERMINATE_SIGNAL": "SIGTERM",

        # [ASHA.FORCE_KILL_SIGNAL] Signal used for forced cleanup, normally SIGKILL; also the
        # monitor's final shutdown escalation. Force killing cannot promise final child output or
        # remote Bluetooth cleanup. Validated and resolved like TERMINATE_SIGNAL.
        # Values: case-insensitive signal.Signals name.
        # CLI: --asha-force-kill-signal | ENV: ASHA_ASHA_FORCE_KILL_SIGNAL
        "FORCE_KILL_SIGNAL": "SIGKILL",

        # [ASHA.KILL_SETTLE_DELAY] Additional replacement-start pause after startup cleanup has
        # observed the old ASHA process gone. Zero disables; not an exit/readiness proof.
        # No old process or refused cleanup means no pause; terminal shutdown is unaffected.
        # Frozen cleanup profile; session reconstruction. Activates historical 1-second default.
        # Values: finite nonnegative seconds <= threading.TIMEOUT_MAX.
        # CLI: --asha-kill-settle-delay | ENV: ASHA_ASHA_KILL_SETTLE_DELAY
        "KILL_SETTLE_DELAY": 1.0,

        # [ASHA.CRITICAL_RESTART] True enables device teardown after a critical ASHA output
        # condition; False skips that teardown branch. The current critical handler still kills the
        # failed sink; RESTART_ON_CRITICAL controls restart publication separately.
        # Values: True / False.
        # CLI: --asha-critical-restart | ENV: ASHA_ASHA_CRITICAL_RESTART
        "CRITICAL_RESTART": True,

        # [ASHA.RESTART_ON_CRITICAL] True publishes existing ASHA restart handling for
        # critical/terminal conditions; False suppresses those publications where gated. Not a
        # universal switch preventing all timeout/reconnect actions.
        # Values: True / False.
        # CLI: --asha-restart-on-critical | ENV: ASHA_ASHA_RESTART_ON_CRITICAL
        "RESTART_ON_CRITICAL": True,

        # [ASHA.RESTART_SINK_ON_STREAMING_TRANSITION] True schedules a restart of the
        # managed asha_pipewire_sink process through the existing AshaMonitor restart
        # path (AshaRestart event -> existing lifecycle owner; the Bluetooth connection
        # and the hearing aids are never touched) when the sink's own output reports a
        # PAUSED -> STREAMING transition. The resume right after the FIRST PAUSED
        # report of a sink process never triggers: every process generation,
        # including each restart replacement, gets that startup transition free, so a
        # replacement's own init/resume reports cannot cause an uncontrolled restart
        # chain. Repeated PAUSED reports do not re-arm anything; STREAMING -> PAUSED,
        # STREAMING -> STREAMING, GATT write outcomes, packet-loss counters and
        # scanner rediscovery never trigger. Duplicate reports while a request is
        # pending or a restart is in progress coalesce into the running restart, and
        # no request can launch a replacement after application shutdown has begun.
        # False (the default) preserves the historical behavior exactly.
        # Values: True / False.
        # CLI: --asha-restart-sink-on-streaming-transition | ENV:
        # ASHA_ASHA_RESTART_SINK_ON_STREAMING_TRANSITION
        "RESTART_SINK_ON_STREAMING_TRANSITION": False,

        # [ASHA.RESTART_SINK_MIN_PAUSE_SECONDS] Minimum duration (seconds) the
        # reported PAUSED state must have held before a PAUSED -> STREAMING
        # transition schedules the sink restart. The pause interval starts at
        # the FIRST PAUSED report of the interval and ends at the resume, so
        # the measured duration always covers the whole pause; repeated PAUSED
        # reports never re-arm it. The startup resume (the transition right
        # after the first PAUSED report of a sink process) stays exempt: it is
        # consumed as the startup transition regardless of this value. Short
        # pauses below the minimum are stream flapping; restarting over them
        # churns the audio transport (field log 2026-10-15: sub-second pauses
        # restarted the sink twice in seven seconds). 0.0 restores the
        # historical behavior where every qualifying transition triggers.
        # Values: 0.0 .. 3600.0 seconds.
        # CLI: --asha-restart-sink-min-pause-seconds | ENV:
        # ASHA_ASHA_RESTART_SINK_MIN_PAUSE_SECONDS
        "RESTART_SINK_MIN_PAUSE_SECONDS": 30.0,

        # [ASHA.TIMEOUT_TEARDOWN] True tears down devices when the ASHA readiness-progress watchdog
        # expires; False skips that device teardown. Timeout still terminates the current failed
        # sink/restarts through existing handling.
        # Values: True / False.
        # CLI: --asha-timeout-teardown | ENV: ASHA_ASHA_TIMEOUT_TEARDOWN
        "TIMEOUT_TEARDOWN": True,

        # [ASHA.AUTO_BUILD] True permits clone-or-seed/verify/configure/build when the sink binary is
        # missing (an existing binary is used as is); with ASHA.SINK_SOURCE 'external' it also
        # requires APP.EXPECTED_COMMIT, checked before startup. False (the default) requires a usable
        # prebuilt executable. Uses the APP source/pin settings (external) or the bundled source
        # (internal) and the ASHA_BUILD tool commands.
        # Values: True / False; session restart required.
        # CLI: --asha-auto-build | ENV: ASHA_ASHA_AUTO_BUILD
        "AUTO_BUILD": False,

        # [ASHA.SINK_SOURCE] Which copy of the asha_pipewire_sink source the manager locates, builds
        # and launches. 'external' (the default) is the outside repository: APP.CLONE_DIR is cloned
        # from APP.REPO_URL when ASHA.AUTO_BUILD needs it, exactly as before. 'internal' is the copy
        # of the sink bundled with this application (ASHA_BUILD.SOURCE_DIR, the customized sink that
        # carries the forwarding gate and the STREAM/RESTART control commands used by
        # FORWARDING_HOLD): it is copied into ASHA_BUILD.INTERNAL_DIR and built there, never cloned
        # from the network. Switching the value only changes which tree is used; the other tree is
        # left untouched.
        # Values: external / internal; session restart required.
        # CLI: --asha-sink-source | ENV: ASHA_ASHA_SINK_SOURCE
        "SINK_SOURCE": "external",

        # [ASHA.AUTO_SETCAP] True permits the configured setcap action on the sink binary; False
        # skips it. May require privileges; never grant capabilities to untrusted binaries.
        # Values: True / False.
        # CLI: --asha-auto-setcap | ENV: ASHA_ASHA_AUTO_SETCAP
        "AUTO_SETCAP": False,

        # [ASHA.CMAKE_ARGS] argv appended to ASHA_BUILD.CMAKE_CMD in the build directory; default
        # '..' configures from its parent checkout. Not a shell command.
        # Values: list.
        # CLI: --asha-cmake-args | ENV: ASHA_ASHA_CMAKE_ARGS
        "CMAKE_ARGS": [".."],

        # [ASHA.MAKE_ARGS] argv appended to ASHA_BUILD.MAKE_CMD, e.g. ['-j2']; empty uses tool
        # defaults.
        # Values: list.
        # CLI: --asha-make-args | ENV: ASHA_ASHA_MAKE_ARGS
        "MAKE_ARGS": [],

        # [ASHA.SETCAP_CMD] argv prefix for capability setup, with executable path appended.
        # Default requests cap_net_raw=ep through sudo; only used when AUTO_SETCAP is true.
        # Values: list.
        # CLI: --asha-setcap-cmd | ENV: ASHA_ASHA_SETCAP_CMD
        "SETCAP_CMD": ["sudo", "/usr/sbin/setcap", "cap_net_raw=ep"],

        # [ASHA.WRAPPER_CMD] argv prefix prepended to sink execution; default stdbuf -oL requests
        # line buffering. Empty list disables wrapper; does not guarantee child flush behavior.
        # Null/empty-string entries are dropped (legacy normalization). A missing wrapper is a
        # startup failure; unlike SCAN.WRAPPER_CMD there is no unwrapped fallback.
        # Values: list of NUL-free argv strings.
        # CLI: --asha-wrapper-cmd | ENV: ASHA_ASHA_WRAPPER_CMD
        "WRAPPER_CMD": ["stdbuf", "-oL"],

        # [ASHA.USE_PTY] True opens a PTY for sink stdin/stdout/stderr; False uses stdout/stderr
        # pipes. A failed PTY launch is a startup failure, not an automatic switch to pipe mode.
        # Child buffering and EOF behavior differ.
        # Values: True / False.
        # CLI: --asha-use-pty | ENV: ASHA_ASHA_USE_PTY
        "USE_PTY": True,

        # [ASHA.USE_PROCESS_GROUP] True launches an owned new session/process group and
        # signals that group during graceful/forced cleanup. False neither creates a group
        # nor signals one: cleanup is PID-only. Pre-existing/unowned processes are PID-only.
        # Descendants are included only in group mode. Requires a fresh process manager.
        # Values: True / False.
        # CLI: --asha-use-process-group | ENV: ASHA_ASHA_USE_PROCESS_GROUP
        "USE_PROCESS_GROUP": True,

        # [ASHA.CLOSE_FDS] True closes unrelated descriptors in spawned sink processes; False
        # permits eligible descriptor inheritance. Owned PTY/pipe descriptors still follow
        # subprocess wiring.
        # Values: True / False.
        # CLI: --asha-close-fds | ENV: ASHA_ASHA_CLOSE_FDS
        "CLOSE_FDS": True,

        # [ASHA.KILL_EXISTING_DEADLINE] Captured seconds for the existing-sink polling phase
        # after its cleanup signal, before a new launch. Sleeps are clipped to remaining time;
        # enumeration/signalling are not bounded by this budget. Zero skips waiting, not checks.
        # Values: finite number in 0..threading.TIMEOUT_MAX; session reconstruction required.
        # CLI: --asha-kill-existing-deadline | ENV: ASHA_ASHA_KILL_EXISTING_DEADLINE
        "KILL_EXISTING_DEADLINE": 10.0,

        # [ASHA.KILL_POLL_INTERVAL] Captured seconds between existing-process, termination and
        # owned-descendant checks. Deadline-based loops clip each sleep to remaining time.
        # Values: finite positive number <= threading.TIMEOUT_MAX; session reconstruction.
        # CLI: --asha-kill-poll-interval | ENV: ASHA_ASHA_KILL_POLL_INTERVAL
        "KILL_POLL_INTERVAL": 0.2,

        # [ASHA.KILL_RETRY_COUNT] Captured maximum existence checks before forced termination
        # escalation. Zero skips polling and escalates immediately after the first signal.
        # Not repeated Bluetooth requests; fractional values are rejected.
        # Values: nonnegative platform-sized integer; session reconstruction required.
        # CLI: --asha-kill-retry-count | ENV: ASHA_ASHA_KILL_RETRY_COUNT
        "KILL_RETRY_COUNT": 10,

        # [ASHA.TERMINATE_WAIT_TIMEOUT] Captured seconds a duplicate terminate caller waits for
        # the current cleanup owner. Timeout returns without competing cleanup/escalation;
        # it does not prove process exit. Also the monitor's terminate-stage exit-wait budget.
        # Zero makes these waits nonblocking.
        # Values: finite number in 0..threading.TIMEOUT_MAX; session reconstruction required.
        # CLI: --asha-terminate-wait-timeout | ENV: ASHA_ASHA_TERMINATE_WAIT_TIMEOUT
        "TERMINATE_WAIT_TIMEOUT": 3.0,

        # [ASHA.POST_SIGKILL_WAIT_TIMEOUT] Captured seconds for the final child wait/reap,
        # whether polling found it gone or forced escalation was attempted. Zero is nonblocking.
        # Also the monitor's final escalation exit-wait and separate reap budget. A timeout
        # does not prove child/group exit. These are per-phase, not whole-cleanup deadlines.
        # Values: finite number in 0..threading.TIMEOUT_MAX; session reconstruction required.
        # CLI: --asha-post-sigkill-wait-timeout | ENV: ASHA_ASHA_POST_SIGKILL_WAIT_TIMEOUT
        "POST_SIGKILL_WAIT_TIMEOUT": 2.0,

        # [ASHA.PERSIST_ON_EXIT] False (default) requests graceful owned-sink shutdown, bounded
        # drain and termination escalation on terminal application exit. True intentionally leaves
        # the ASHA child running and records detachment while releasing Python-owned resources.
        # Partial restarts are separate. Both modes request reader stop/join, but joins are
        # bounded; neither is a final-state quiescence guarantee. This controls process survival,
        # NOT JSON saving or volume persistence. Captured once by the ASHA monitor; a process
        # manager without a settings carrier also means false.
        # Values: boolean; session restart required.
        # CLI: --asha-persist-on-exit | ENV: ASHA_ASHA_PERSIST_ON_EXIT
        "PERSIST_ON_EXIT": False,

        # [ASHA.DRAIN_SELECT_CAP] Maximum seconds per select() slice while draining final sink
        # output; bounds each wait, not the total drain duration.
        # Values: number > 0 up to threading.TIMEOUT_MAX.
        # CLI: --asha-drain-select-cap | ENV: ASHA_ASHA_DRAIN_SELECT_CAP
        "DRAIN_SELECT_CAP": 0.2,

        # [ASHA.SHUTDOWN_SIGNAL] First graceful nonpersistent-exit signal, normally SIGINT (handled
        # by the sink). Escalation uses TERMINATE_SIGNAL then FORCE_KILL_SIGNAL. Validated and
        # resolved like TERMINATE_SIGNAL; empty is rejected (it previously meant SIGINT).
        # Values: case-insensitive signal.Signals name.
        # CLI: --asha-shutdown-signal | ENV: ASHA_ASHA_SHUTDOWN_SIGNAL
        "SHUTDOWN_SIGNAL": "SIGINT",

        # [ASHA.SHUTDOWN_GRACE_TIMEOUT] Seconds to allow the sink to exit after SHUTDOWN_SIGNAL
        # before escalation. Not a global application deadline. Zero checks exit once, then
        # escalates.
        # Values: finite seconds in 0..threading.TIMEOUT_MAX.
        # CLI: --asha-shutdown-grace-timeout | ENV: ASHA_ASHA_SHUTDOWN_GRACE_TIMEOUT
        "SHUTDOWN_GRACE_TIMEOUT": 5.0,

        # [ASHA.READER_DRAIN_TIMEOUT] Total seconds the monitor may consume final child output
        # after graceful shutdown request before stopping that drain, even without EOF.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --asha-reader-drain-timeout | ENV: ASHA_ASHA_READER_DRAIN_TIMEOUT
        "READER_DRAIN_TIMEOUT": 8.0,
    },

    # ASHA_BUILD -- External build commands/paths; use trusted sources and tools.
    "ASHA_BUILD": {
        # [ASHA_BUILD.LOCK_TIMEOUT] Total seconds to acquire the nonblocking build lock.
        # Values: finite seconds >= 0.001; expiry aborts without configure/build or retry.
        # CLI: --asha-build-lock-timeout | ENV: ASHA_ASHA_BUILD_LOCK_TIMEOUT
        "LOCK_TIMEOUT": 300.0,

        # [ASHA_BUILD.LOCK_POLL_INTERVAL] Seconds between busy-lock acquisition probes;
        # each sleep is bounded by the remaining LOCK_TIMEOUT budget.
        # Values: finite seconds >= 0.001; session restart required.
        # CLI: --asha-build-lock-poll-interval | ENV: ASHA_ASHA_BUILD_LOCK_POLL_INTERVAL
        "LOCK_POLL_INTERVAL": 0.1,

        # [ASHA_BUILD.CLONE_TIMEOUT] Seconds for one repository clone; timeout aborts this build without retry.
        # Values: finite seconds >= 0.001; session restart required.
        # CLI: --asha-build-clone-timeout | ENV: ASHA_ASHA_BUILD_CLONE_TIMEOUT
        "CLONE_TIMEOUT": 600.0,

        # [ASHA_BUILD.REVISION_TIMEOUT] Seconds for the revision verification command; timeout aborts without building.
        # Values: finite seconds >= 0.001; session restart required.
        # CLI: --asha-build-revision-timeout | ENV: ASHA_ASHA_BUILD_REVISION_TIMEOUT
        "REVISION_TIMEOUT": 30.0,

        # [ASHA_BUILD.CONFIGURE_TIMEOUT] Seconds for one build configuration command; timeout prevents the build command.
        # Values: finite seconds >= 0.001; session restart required.
        # CLI: --asha-build-configure-timeout | ENV: ASHA_ASHA_BUILD_CONFIGURE_TIMEOUT
        "CONFIGURE_TIMEOUT": 300.0,

        # [ASHA_BUILD.BUILD_TIMEOUT] Seconds for one build command; timeout aborts without retry or setcap.
        # Values: finite seconds >= 0.001; session restart required.
        # CLI: --asha-build-build-timeout | ENV: ASHA_ASHA_BUILD_BUILD_TIMEOUT
        "BUILD_TIMEOUT": 1800.0,


        # [ASHA_BUILD.EXECUTABLE_NAME] Filename of the external ASHA sink executable within
        # CLONE_DIR/BUILD_SUBDIR; must match the produced binary and name a file (nonempty final
        # component other than '.'/'..'), checked before startup.
        # Values: string without NUL; session restart required.
        # CLI: --asha-build-executable-name | ENV: ASHA_ASHA_BUILD_EXECUTABLE_NAME
        "EXECUTABLE_NAME": "asha_pipewire_sink",

        # [ASHA_BUILD.BUILD_SUBDIR] Build-directory name relative to APP.CLONE_DIR. Default
        # 'build'; changing it changes executable/build-lock locations; empty uses CLONE_DIR itself.
        # Values: string without NUL; session restart required.
        # CLI: --asha-build-build-subdir | ENV: ASHA_ASHA_BUILD_BUILD_SUBDIR
        "BUILD_SUBDIR": "build",

        # [ASHA_BUILD.BUILD_LOCK_FILE] Filename for serializing concurrent builds inside the build
        # directory; separate from the running application's process lock. Must name a file when
        # ASHA.AUTO_BUILD is on.
        # Values: string without NUL; session restart required.
        # CLI: --asha-build-build-lock-file | ENV: ASHA_ASHA_BUILD_BUILD_LOCK_FILE
        "BUILD_LOCK_FILE": "build.lock",

        # [ASHA_BUILD.BUILD_LOCK_PERMS] Integer permissions for creating the build lock (applied only
        # when the file is created, subject to the umask); 0o600 in Python = 384 in JSON. Keep
        # private to the build owner.
        # Values: integer; minimum 0; maximum 511; session restart required.
        # CLI: --asha-build-build-lock-perms | ENV: ASHA_ASHA_BUILD_BUILD_LOCK_PERMS
        "BUILD_LOCK_PERMS": 0o600,

        # [ASHA_BUILD.SOURCE_DIR] The sink source bundled with this application, used only when
        # ASHA.SINK_SOURCE is 'internal': when ASHA.AUTO_BUILD is on, the binary is missing and
        # ASHA_BUILD.INTERNAL_DIR does not exist, this tree is copied into INTERNAL_DIR (atomically,
        # via a temporary sibling directory) and built there. The default
        # 'native/asha_pipewire_sink' is resolved relative to the installation root (the parent
        # directory of the installed asha_manager package), not the working directory; '~' expands
        # to home; an absolute path is used as is. It must name an existing directory in 'internal'
        # mode (there is no network fallback for the internal source). Seeding requires a readable
        # manifest (ASHA_BUILD.SOURCE_COMMIT_FILE) regardless of APP.VERIFY_COMMIT (identity, not
        # comparison). Not used when ASHA.SINK_SOURCE is 'external'.
        # Values: string without NUL; session restart required.
        # CLI: --asha-build-source-dir | ENV: ASHA_ASHA_BUILD_SOURCE_DIR
        "SOURCE_DIR": "native/asha_pipewire_sink",

        # [ASHA_BUILD.SOURCE_COMMIT_FILE] Name of the commit manifest inside ASHA_BUILD.SOURCE_DIR
        # (the full hash of the sink commit the bundled copy was taken from); with
        # ASHA.SINK_SOURCE 'internal', a nonempty APP.EXPECTED_COMMIT must equal its stripped
        # content when APP.VERIFY_COMMIT is on. Must name a file (nonempty final component other
        # than '.'/'..') when ASHA.AUTO_BUILD is on and ASHA.SINK_SOURCE is 'internal'.
        # Values: string without NUL; session restart required.
        # CLI: --asha-build-source-commit-file | ENV: ASHA_ASHA_BUILD_SOURCE_COMMIT_FILE
        "SOURCE_COMMIT_FILE": "VENDORED_COMMIT",

        # [ASHA_BUILD.INTERNAL_DIR] Local directory of the 'internal' sink source
        # (ASHA.SINK_SOURCE): the bundled source is copied here and built in
        # INTERNAL_DIR/BUILD_SUBDIR, and the binary is INTERNAL_DIR/BUILD_SUBDIR/EXECUTABLE_NAME even
        # with AUTO_BUILD off. A separate tree from APP.CLONE_DIR, so the external checkout and the
        # internal build never overwrite each other; '~' expands to home once at startup; a relative
        # path uses the working directory. Not used when ASHA.SINK_SOURCE is 'external'.
        # Values: string without NUL; session restart required.
        # CLI: --asha-build-internal-dir | ENV: ASHA_ASHA_BUILD_INTERNAL_DIR
        "INTERNAL_DIR": "~/.local/share/asha_manager/asha_pipewire_sink",

        # [ASHA_BUILD.GIT_CMD] argv prefix for source checkout acquisition, normally
        # ['git','clone']; repository URL and destination are appended.
        # Values: list.
        # CLI: --asha-build-git-cmd | ENV: ASHA_ASHA_BUILD_GIT_CMD
        "GIT_CMD": ["git", "clone"],

        # [ASHA_BUILD.GIT_REV_PARSE_CMD] argv used to read checked-out commit identity, normally
        # git rev-parse HEAD; output must be comparable to EXPECTED_COMMIT.
        # Values: list.
        # CLI: --asha-build-git-rev-parse-cmd | ENV: ASHA_ASHA_BUILD_GIT_REV_PARSE_CMD
        "GIT_REV_PARSE_CMD": ["git", "rev-parse", "HEAD"],

        # [ASHA_BUILD.CMAKE_CMD] argv prefix for the configure tool; ASHA.CMAKE_ARGS are appended
        # in the build directory.
        # Values: list.
        # CLI: --asha-build-cmake-cmd | ENV: ASHA_ASHA_BUILD_CMAKE_CMD
        "CMAKE_CMD": ["cmake"],

        # [ASHA_BUILD.MAKE_CMD] argv prefix for the build tool; ASHA.MAKE_ARGS are appended. Choose
        # tools compatible with the generated build files.
        # Values: list.
        # CLI: --asha-build-make-cmd | ENV: ASHA_ASHA_BUILD_MAKE_CMD
        "MAKE_CMD": ["make"],
    },

    # BT -- Bluetooth setup/protocol and advertisement; inactive aliases marked.
    "BT": {
        # [BT.AD_LEGACY_ADVERTISING] Boolean exported in the advertisement's
        # LegacyAdvertising property. Preserves the historical True default;
        # whether a daemon supports/honors this extension is daemon-dependent.
        # Values: True / False; cached with the advertisement profile; restart required.
        # CLI: --bt-ad-legacy-advertising | ENV: ASHA_BT_AD_LEGACY_ADVERTISING
        "AD_LEGACY_ADVERTISING": True,


        # [BT.AD_INTERFACE_WAIT_TIMEOUT] Seconds advertisement setup may wait for the existing
        # native D-Bus interface. Does not create a new bus or permit use before Agent1 readiness.
        # Values: number; minimum 0.001.
        # CLI: --bt-ad-interface-wait-timeout | ENV: ASHA_BT_AD_INTERFACE_WAIT_TIMEOUT
        "AD_INTERFACE_WAIT_TIMEOUT": 5.0,

        # [BT.USE_DBUS] True selects native BlueZ D-Bus backend; False selects bluetoothctl
        # backend. GTK connection_scoped_cache requires True. GTK/default GLib context owns its
        # existing event delivery; this is not a second-loop switch.
        # Values: True / False.
        # CLI: --bt-use-dbus | ENV: ASHA_BT_USE_DBUS
        "USE_DBUS": False,

        # [BT.PAIR_BEFORE_CONNECT] True makes the normal connection paths pair an
        # unpaired device BEFORE any Connect() is issued: the authoritative BlueZ
        # Paired/Bonded state is read first, an already paired/bonded device skips
        # Pair() entirely, an unpaired device is paired and the outcome awaited
        # definitively, and only a confirmed paired/bonded state proceeds to the
        # ordinary connection request. A Pair that fails, times out, is rejected
        # or remains unresolved never issues Connect(); an unknown pairing state
        # follows DBUS.PAIR_UNKNOWN_STATE_POLICY (fail_closed is the default: no
        # Pair, no Connect). False (the default) preserves the existing
        # connect-first behavior. Both supported backends implement the gate: the
        # D-Bus backend through its existing pair_device() contract, the
        # bluetoothctl backend through an info/pair/info verification sequence.
        # The explicit --manual-pairing workflow keeps precedence when both are
        # enabled (its own pair-or-connect semantics run; the gate does not
        # duplicate a Pair). Not applied to the GATT poke/pool write scripts whose
        # GATT.SCRIPT_TEMPLATE embeds a connect verb: those run only for devices
        # that already connected through a gated path, so their embedded connect
        # targets an already-paired device. Pairing permission is a different
        # concept (APP.PAIR_TRUST_ALL / APP.PAIR_TRUST_MACS) and is not changed by
        # this key. Session bookkeeping that records paired=True is not consulted:
        # the gate always reads the authoritative BlueZ state.
        # Values: True / False.
        # CLI: --bt-pair-before-connect | ENV: ASHA_BT_PAIR_BEFORE_CONNECT
        "PAIR_BEFORE_CONNECT": False,

        # [BT.INIT_POLL_INTERVAL] Seconds between powered-state checks in ordinary bluetoothctl
        # backend initialization; explicit --enable-bluetooth preflight has separate settings.
        # The last sleep is clipped to the INIT_POWERED_TIMEOUT deadline. Captured once per session.
        # Values: finite seconds > 0 up to threading.TIMEOUT_MAX (zero busy-looped; negative
        # made time.sleep raise).
        # CLI: --bt-init-poll-interval | ENV: ASHA_BT_INIT_POLL_INTERVAL
        "INIT_POLL_INTERVAL": 1.0,

        # [BT.INIT_POWERED_TIMEOUT] Seconds cap for ordinary CLI initialization to observe
        # Powered=yes; distinct from DBUS.STARTUP_TIMEOUT used by explicit preflight. Zero checks
        # once. Expiry logs a warning and startup continues. Captured once per session.
        # Values: finite seconds 0..threading.TIMEOUT_MAX.
        # CLI: --bt-init-powered-timeout | ENV: ASHA_BT_INIT_POWERED_TIMEOUT
        "INIT_POWERED_TIMEOUT": 30.0,

        # [BT.DISABLE_DISCOVERABLE_MODE] 'all' runs pool discoverable/pairable-off housekeeping
        # after either role connects; 'primary' only after primary. Other strings (e.g. 'none')
        # skip it. No schema enum is imposed; native/no-pool paths differ.
        # Values: string.
        # CLI: --bt-disable-discoverable-mode | ENV: ASHA_BT_DISABLE_DISCOVERABLE_MODE
        "DISABLE_DISCOVERABLE_MODE": "all",

        # [BT.POWERED_ON_MARKER] Literal show-output substring interpreted as adapter powered on by
        # CLI initialization, normally 'Powered: yes'. Native preflight reads properties instead.
        # Values: nonblank single-line text without NUL (a blank marker matched any output).
        # CLI: --bt-powered-on-marker | ENV: ASHA_BT_POWERED_ON_MARKER
        "POWERED_ON_MARKER": "Powered: yes",

        # [BT.INIT_COMMANDS] Matrix of argv commands for ordinary CLI initialization, executed in
        # order. Defaults unblock Bluetooth then power it on. Native Agent1/preflight ordering is
        # separate; do not use shell syntax. An empty matrix runs no command. Captured once per
        # session as immutable tuples.
        # Values: list of nonempty argv lists; each argv starts with a nonblank program name; no NUL.
        # CLI: --bt-init-commands | ENV: ASHA_BT_INIT_COMMANDS
        "INIT_COMMANDS": [
            ["rfkill", "unblock", "bluetooth"],
            ["bluetoothctl", "power", "on"],
        ],

        # [BT.PAIR_INIT_COMMANDS] Matrix of argv commands for CLI pair-mode initialization;
        # defaults enable discoverability and a KeyboardDisplay agent. Not the GTK single-request
        # Pair operation. An empty matrix runs no command. Captured once per session.
        # Values: list of nonempty argv lists; each argv starts with a nonblank program name; no NUL.
        # CLI: --bt-pair-init-commands | ENV: ASHA_BT_PAIR_INIT_COMMANDS
        "PAIR_INIT_COMMANDS": [
            ["bluetoothctl", "discoverable", "on"],
            ["bluetoothctl", "agent", "KeyboardDisplay"],
        ],

        # [BT.NORMAL_AGENT_CMD] argv for normal CLI agent setup outside pair mode; empty list skips
        # this optional command. Does not control native DBUS.AGENT registration.
        # Values: argv list; empty skips; otherwise a nonblank program name first, no NUL.
        # CLI: --bt-normal-agent-cmd | ENV: ASHA_BT_NORMAL_AGENT_CMD
        "NORMAL_AGENT_CMD": ["bluetoothctl", "agent", "on"],

        # [BT.PAIRABLE_ON_CMD] argv enabling pairability during CLI initialization; empty list
        # skips it. May expose pairing opportunities to nearby devices.
        # Values: argv list; empty skips; otherwise a nonblank program name first, no NUL.
        # CLI: --bt-pairable-on-cmd | ENV: ASHA_BT_PAIRABLE_ON_CMD
        "PAIRABLE_ON_CMD": ["bluetoothctl", "pairable", "on"],

        # [BT.ADAPTER_PATH] Compatibility name for DBUS.ADAPTER_PATH. Across both names resolve
        # ENV > CLI > JSON > defaults; DBUS wins same-tier ties. Validated/captured adapter
        # identity; session reconstruction required. No second adapter is created.
        # Values: string.
        # CLI: --bt-adapter-path | ENV: ASHA_BT_ADAPTER_PATH
        "ADAPTER_PATH": "/org/bluez/hci0",

        # [BT.AD_MANAGER_IFACE] Compatibility name for DBUS.AD_MANAGER_IFACE, used for native
        # advertisement registration/unregistration. Cross-name ENV > CLI > JSON > defaults;
        # DBUS wins same-tier ties. Validated snapshot; session reconstruction required.
        # Values: string.
        # CLI: --bt-ad-manager-iface | ENV: ASHA_BT_AD_MANAGER_IFACE
        "AD_MANAGER_IFACE": "org.bluez.LEAdvertisingManager1",

        # [BT.AD_TYPE] BlueZ LE advertisement Type: 'peripheral' (connectable) or
        # 'broadcast' (nonconnectable). Validated as a two-value enum; actual controller
        # support and acceptance are determined by the peer during registration.
        # Values: peripheral / broadcast; captured profile; session restart required.
        # CLI: --bt-ad-type | ENV: ASHA_BT_AD_TYPE
        "AD_TYPE": "peripheral",

        # [BT.AD_LOCAL_NAME] LocalName advertised by the application, not a filter for
        # hearing-device names. Requires advertisement enabled and accepted by BlueZ.
        # Values: string.
        # CLI: --bt-ad-local-name | ENV: ASHA_BT_AD_LOCAL_NAME
        "AD_LOCAL_NAME": "ASHA Stream",

        # [BT.AD_INCLUDES] List of BlueZ advertisement Includes tokens, default ['tx-power'];
        # supported values depend on adapter SupportedIncludes. Empty list requests none;
        # unsupported tokens may fail registration. The 'local-name' include is rejected
        # because this profile always exports a LocalName property. NUL/blank tokens rejected.
        # Values: list.
        # CLI: --bt-ad-includes | ENV: ASHA_BT_AD_INCLUDES
        "AD_INCLUDES": ["tx-power"],

        # [BT.AD_PATH_BASE] Compatibility name for DBUS.AD_PATH_BASE, the exported advertisement
        # object-path base. Cross-name ENV > CLI > JSON > defaults; DBUS wins same-tier ties.
        # Validated frozen advertisement profile; session reconstruction required.
        # Values: string.
        # CLI: --bt-ad-path-base | ENV: ASHA_BT_AD_PATH_BASE
        "AD_PATH_BASE": "/org/bluez/example/advertisement",

        # [BT.REMOVE_CMD] bluetoothctl removal verb followed by MAC; removes device/bond state when
        # a removal policy is explicitly invoked. Not a disconnect synonym. One argv element;
        # captured once by the bluetoothctl backend.
        # Values: nonblank single-line text without NUL.
        # CLI: --bt-remove-cmd | ENV: ASHA_BT_REMOVE_CMD
        "REMOVE_CMD": "remove",

        # [BT.DISCONNECT_CMD] bluetoothctl disconnect verb followed by MAC; keeps pairing/bond
        # state unlike remove. One argv element; captured once by the bluetoothctl backend.
        # Values: nonblank single-line text without NUL.
        # CLI: --bt-disconnect-cmd | ENV: ASHA_BT_DISCONNECT_CMD
        "DISCONNECT_CMD": "disconnect",

        # [BT.AGENT_OFF_CMD] argv for CLI agent-off shutdown/fallback handling; not native Agent1
        # unregister itself. Existing fallback sequencing is preserved. Runs on full shutdown only.
        # Values: argv list; empty skips; otherwise a nonblank program name first, no NUL.
        # CLI: --bt-agent-off-cmd | ENV: ASHA_BT_AGENT_OFF_CMD
        "AGENT_OFF_CMD": ["bluetoothctl", "agent", "off"],

        # [BT.POWER_OFF_CMD] argv for CLI power-off shutdown/fallback handling. Native
        # DBUS.POWER_CONTROL is a separate policy and does not erase existing fallback commands.
        # Runs on full shutdown only.
        # Values: argv list; empty skips; otherwise a nonblank program name first, no NUL.
        # CLI: --bt-power-off-cmd | ENV: ASHA_BT_POWER_OFF_CMD
        "POWER_OFF_CMD": ["bluetoothctl", "power", "off"],

        # [BT.PAIRABLE_OFF_CMD] argv for CLI pairability-off cleanup; does not itself disconnect
        # all devices. Runs on full (not partial-restart) shutdown of the bluetoothctl backend.
        # Values: argv list; empty skips; otherwise a nonblank program name first, no NUL.
        # CLI: --bt-pairable-off-cmd | ENV: ASHA_BT_PAIRABLE_OFF_CMD
        "PAIRABLE_OFF_CMD": ["bluetoothctl", "pairable", "off"],

        # [BT.VERIFY_CONNECTED_CMD] Read-only bluetoothctl-compatible verification verb, followed
        # by MAC. Uses the captured positive/negative/missing-marker profile; normally info.
        # A custom peer must implement this read-only contract; syntax checks cannot prove that.
        # Values: nonblank UTF-8 string without NUL.
        # CLI: --bt-verify-connected-cmd | ENV: ASHA_BT_VERIFY_CONNECTED_CMD
        "VERIFY_CONNECTED_CMD": "info",

        # [BT.SHOW_CMD] bluetoothctl controller-info verb used by initialization/power observation;
        # must return compatible marker text. One argv element after BTP.BLUETOOTHCTL_CMD; the old
        # silent 'show' substitution for an empty value is gone.
        # Values: nonblank single-line text without NUL.
        # CLI: --bt-show-cmd | ENV: ASHA_BT_SHOW_CMD
        "SHOW_CMD": "show",

        # [BT.CONNECTED_MARKER] Literal positive Connected output substring for CLI verification.
        # Success also requires absence of negative and missing-device markers. Native D-Bus
        # checks boolean Device1 state instead. This does not establish GATT readiness.
        # Values: nonblank UTF-8 string without NUL; verification markers must not overlap.
        # CLI: --bt-connected-marker | ENV: ASHA_BT_CONNECTED_MARKER
        "CONNECTED_MARKER": "Connected: yes",

        # [BT.CONNECTED_NOT_MARKER] Literal negative Connected substring in CLI verification.
        # Positive+negative output is unconfirmed, never accepted as connected. Native D-Bus
        # booleans remain authoritative; this is not the ASHA-log Connected:false re-arm marker.
        # Values: nonblank UTF-8 string without NUL; verification markers must not overlap.
        # CLI: --bt-connected-not-marker | ENV: ASHA_BT_CONNECTED_NOT_MARKER
        "CONNECTED_NOT_MARKER": "Connected: no",

        # [BT.AD_THREAD_JOIN_TIMEOUT] Seconds allowed for the advertisement thread to join on stop;
        # does not guarantee BlueZ has completed every remote cleanup step.
        # Values: finite number >= 0.
        # CLI: --bt-ad-thread-join-timeout | ENV: ASHA_BT_AD_THREAD_JOIN_TIMEOUT
        "AD_THREAD_JOIN_TIMEOUT": 2.0,
    },

    # SCAN -- Discovery stream and known-device enumeration; owned subprocess cleanup.
    "SCAN": {

        # [SCAN.ENCODING] Text codec for scanner subprocess output, not its scan command. Decoder
        # state is per child; split multibyte characters are reassembled across reads.
        # Values: utf-8, ascii or iso8859-1, including codec aliases.
        # CLI: --scan-encoding | ENV: ASHA_SCAN_ENCODING
        "ENCODING": "utf-8",

        # [SCAN.DECODE_ERRORS] Standard scanner output decoding policy. Default ignore
        # preserves malformed-byte handling; strict fails the current stream and uses
        # normal owned cleanup/backoff. No incomplete final record is dispatched.
        # Values: ignore, replace, strict, backslashreplace, surrogateescape or surrogatepass.
        # CLI: --scan-decode-errors | ENV: ASHA_SCAN_DECODE_ERRORS
        "DECODE_ERRORS": "ignore",

        # [SCAN.LINE_DELIM] Text delimiter separating scanner records. A delimiter may cross
        # reads. Record whitespace is still stripped.
        # Values: nonempty text encodable in SCAN.ENCODING.
        # CLI: --scan-line-delim | ENV: ASHA_SCAN_LINE_DELIM
        "LINE_DELIM": "\n",

        # [SCAN.MAX_LINE_CHARS] Maximum decoded characters per scanner record, excluding
        # delimiter. Zero preserves historically unlimited records. Oversized records are
        # discarded through their next delimiter; never dispatch a truncated suffix.
        # Retained tail bound: this limit plus at most len(LINE_DELIM)-1 characters;
        # current read/decode allocations are separate, not a total memory bound.
        # Values: integer 0..sys.maxsize; 0 = unlimited.
        # CLI: --scan-max-line-chars | ENV: ASHA_SCAN_MAX_LINE_CHARS
        "MAX_LINE_CHARS": 0,

        # [SCAN.RESTART_DELAY] Interruptible seconds before restarting a failed/exited scan
        # process, after owned child/pipe cleanup. Stop wakes the delay; not a controller
        # power-cycle delay. Zero preserves immediate retry.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --scan-restart-delay | ENV: ASHA_SCAN_RESTART_DELAY
        "RESTART_DELAY": 1.0,

        # [SCAN.ON_CMD] Compatibility alias consumed through SCAN.COMMAND. At each source tier
        # COMMAND wins if both are supplied; ENV outranks CLI/file across both spellings.
        # Values: string.
        # CLI: --scan-on-cmd | ENV: ASHA_SCAN_ON_CMD
        "ON_CMD": "scan on",

        # [SCAN.COMMAND] Interactive command line starting scan, normally 'scan on'. Canonical
        # spelling ahead of ON_CMD within the same source tier. Supported repeatable profile:
        # scan on/off/le/bredr only; arbitrary verbs and multiline commands are rejected.
        # Values: string.
        # CLI: --scan-command | ENV: ASHA_SCAN_COMMAND
        "COMMAND": "scan on",

        # [SCAN.DBUS_POLL_INTERVAL] Compatibility fallback for known-device enumeration cadence
        # in direct/minimal wiring when poll_interval is None or numeric zero. Production's
        # registered SCAN.POLL_INTERVAL wins; not an independent application/native poll timer.
        # Validated but inactive in production (SCAN.POLL_INTERVAL minimum is 0.1).
        # Values: number > 0 and <= threading.TIMEOUT_MAX; session restart required.
        # CLI: --scan-dbus-poll-interval | ENV: ASHA_SCAN_DBUS_POLL_INTERVAL
        "DBUS_POLL_INTERVAL": 2.0,

        # [SCAN.POLL_INTERVAL] Seconds between known-device enumeration passes feeding connection
        # admission. BT_CACHE.TTL can reuse results, so polls do not always cause a new external
        # query.
        # Values: number; minimum 0.1; maximum 300.0.
        # CLI: --scan-poll-interval | ENV: ASHA_SCAN_POLL_INTERVAL
        "POLL_INTERVAL": 2.0,

        # [SCAN.WRAPPER_CMD] argv prefix for interactive scan process, default stdbuf -oL to reduce
        # child output buffering. Empty list disables the wrapper; piping alone may not make the
        # child flush. One unwrapped fallback occurs only for ENOENT before Popen succeeds;
        # permission/resource failures and subsequent pipe/read failures retain the wrapper.
        # Values: list.
        # CLI: --scan-wrapper-cmd | ENV: ASHA_SCAN_WRAPPER_CMD
        "WRAPPER_CMD": ["stdbuf", "-oL"],
    },

    # MONITOR -- Registered-device connection-health checks; not discovery.
    "MONITOR": {

        # [MONITOR.LOSS_CONFIRMATION_CHECKS] Consecutive non-confirming read-only status
        # checks required within one pass before local device removal/publication. A connected
        # result stops confirmation. Backend False may mean unknown, not proven disconnection.
        # No delay between checks; does not retry Pair, Connect or writes. Default preserves 2.
        # Values: positive platform-sized integer; session reconstruction required.
        # CLI: --monitor-loss-confirmation-checks | ENV: ASHA_MONITOR_LOSS_CONFIRMATION_CHECKS
        "LOSS_CONFIRMATION_CHECKS": 2,

        # [MONITOR.ACTIVE_SLEEP] Seconds between connection-monitor passes while any
        # primary/secondary remains registered; backend reads are additionally gated by CHECK_TTL.
        # Values: number > 0 up to threading.TIMEOUT_MAX.
        # CLI: --monitor-active-sleep | ENV: ASHA_MONITOR_ACTIVE_SLEEP
        "ACTIVE_SLEEP": 10.0,

        # [MONITOR.IDLE_SLEEP] Seconds between connection-monitor passes when no devices are
        # registered; does not start discovery itself.
        # Values: number > 0 up to threading.TIMEOUT_MAX.
        # CLI: --monitor-idle-sleep | ENV: ASHA_MONITOR_IDLE_SLEEP
        "IDLE_SLEEP": 1.0,

        # [MONITOR.CHECK_TTL] Seconds before rechecking a recently verified-connected address; 0
        # removes this per-device reuse interval. A reported disconnect is rechecked before
        # removal.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --monitor-check-ttl | ENV: ASHA_MONITOR_CHECK_TTL
        "CHECK_TTL": 5.0,

        # [MONITOR.JOIN_TIMEOUT] Seconds allowed for the connection-monitor thread join during
        # stop; independent from audio/reader joins.
        # Values: number 0..threading.TIMEOUT_MAX.
        # CLI: --monitor-join-timeout | ENV: ASHA_MONITOR_JOIN_TIMEOUT
        "JOIN_TIMEOUT": 5.0,
    },

    # GATT -- Automatic writes, separate from GTK.GATT and its connection cache.
    "GATT": {

        # [GATT.ALLOW] True permits the automatic state-change GATT sequence subject to STREAMING,
        # live-sink, devices and clean-state/one-shot gates. False suppresses that automatic
        # sequence; manual GTK ALLOW is independent. Frozen GattManagerSettings; session restart.
        # Values: True / False.
        # CLI: --gatt-allow | ENV: ASHA_GATT_ALLOW
        "ALLOW": True,

        # [GATT.VOLUME_ID] Primary automatic characteristic UUID. Existing nested JSON
        # GATT.Volume.ID alias wins over flat spelling within JSON only; ENV/CLI override both. Not
        # the independent GTK manual UUID.
        # Values: string.
        # CLI: --gatt-volume-id | ENV: ASHA_GATT_VOLUME_ID
        "VOLUME_ID": "00e4ca9e-ab14-41e4-8823-f9e70c7e91df",

        # [GATT.VOLUME_VALUE] Primary automatic hex write value, default '0xff'; also initial
        # editable GTK entry text. Nested JSON GATT.Volume.Value has file-tier priority. Physical
        # meaning belongs to the target characteristic. Checked at preflight/bootstrap even when
        # the ENV.GATT_VOLUME_OVERRIDE_KEY override replaces it; not stripped. Session restart.
        # Values: one hex byte 00..FF: two hex digits (either case), optional 0x/0X prefix.
        # CLI: --gatt-volume-value | ENV: ASHA_GATT_VOLUME_VALUE
        "VOLUME_VALUE": "0xff",

        # [GATT.VOLUME_SEC_ID] Secondary automatic characteristic UUID; also used by existing
        # secondary reconnect-write policy. Nested JSON GATT.Volume_Sec.ID has file-tier priority.
        # Values: 16-bit, 32-bit or canonical 128-bit Bluetooth UUID.
        # CLI: --gatt-volume-sec-id | ENV: ASHA_GATT_VOLUME_SEC_ID
        "VOLUME_SEC_ID": "00e4ca9e-ab14-41e4-8823-f9e70c7e91df",

        # [GATT.VOLUME_SEC_VALUE] Secondary automatic hex write value; per-device/loudness
        # selection can override on existing effective-volume paths. Nested GATT.Volume_Sec.Value
        # has file-tier priority. Checked at preflight/bootstrap even when the
        # ENV.GATT_VOLUME_OVERRIDE_KEY override replaces it; not stripped. Session restart.
        # Values: one hex byte 00..FF: two hex digits (either case), optional 0x/0X prefix.
        # CLI: --gatt-volume-sec-value | ENV: ASHA_GATT_VOLUME_SEC_VALUE
        "VOLUME_SEC_VALUE": "0xff",

        # [GATT.TRIGGER_MODE] 'increment' waits duration * repetition number; other values such as
        # 'fixed'/'constant' use a constant wait in automatic sequence code. Unlike GTK's enum,
        # automatic mode is not restricted to two strings, but a blank, multiline or NUL-bearing
        # value is rejected at preflight. Frozen GattManagerSettings; session restart.
        # Values: string; nonblank single line.
        # CLI: --gatt-trigger-mode | ENV: ASHA_GATT_TRIGGER_MODE
        "TRIGGER_MODE": "increment",

        # [GATT.TRIGGER_DURATION] Nonnegative seconds of pre-write waiting; 0 adds no delay.
        # Increment mode with 0.3 and three writes waits 0.3, 0.6, 0.9 seconds (1.8 total plus
        # write time); fixed mode waits 0.3 each. In increment mode duration * FREQUENCY_INT must
        # not exceed the platform wait maximum. Frozen GattManagerSettings; session restart.
        # Values: number 0..threading.TIMEOUT_MAX; in increment mode TRIGGER_DURATION x
        # FREQUENCY_INT must also stay within threading.TIMEOUT_MAX.
        # CLI: --gatt-trigger-duration | ENV: ASHA_GATT_TRIGGER_DURATION
        "TRIGGER_DURATION": 0.3,

        # [GATT.FREQUENCY_INT] Automatic repetitions per device, NOT Hertz. Default 3; 0 performs
        # no sequence iterations (use ALLOW=False for the explicit enable gate). An unconfirmed
        # result stops later repetitions. Independent from GTK manual count. Session restart.
        # Values: integer; minimum 0.
        # CLI: --gatt-frequency-int | ENV: ASHA_GATT_FREQUENCY_INT
        "FREQUENCY_INT": 3,

        # [GATT.PER_DEVICE_VOLUME] True allows remembered per-MAC volume on existing
        # effective-volume paths; False uses class-configured values instead. APP.LOUDNESS can
        # prioritize class value; this switch does not erase remembered values or alter explicit
        # GTK writes. DeviceManager still stores set_vol values when False; only get_vol's
        # remembered-volume lookup is disabled. Frozen DeviceCapacitySettings; session restart.
        # Values: True / False.
        # CLI: --gatt-per-device-volume | ENV: ASHA_GATT_PER_DEVICE_VOLUME
        "PER_DEVICE_VOLUME": True,

        # [GATT.MAX_CONCURRENT] Worker limit for the batch GATT executor; not the global connection
        # semaphore or a promise that every automatic state-change thread uses this pool. Out-of-range
        # values are rejected, not clamped. Session restart.
        # Values: integer; minimum 1; maximum 32.
        # CLI: --gatt-max-concurrent | ENV: ASHA_GATT_MAX_CONCURRENT
        "MAX_CONCURRENT": 3,

        # [GATT.BATCH_TIMEOUT] Seconds to wait for a GATT batch; expiry signals cancellation and
        # cancels pending futures. In-flight remote writes cannot be rolled back. Session restart.
        # Values: number; minimum 0.1; maximum 600.0.
        # CLI: --gatt-batch-timeout | ENV: ASHA_GATT_BATCH_TIMEOUT
        "BATCH_TIMEOUT": 15.0,

        # [GATT.BATCH_PER_CALL_TIMEOUT] Default seconds supplied to individual batch operations;
        # numeric wrapper sampled once per session for the batcher (preflight validates the
        # wrapper domain without sampling). Separate from one-shot script and manual GTK budgets.
        # Values: number; minimum 0.1; maximum 60.0; numeric wrapper (see header).
        # CLI: --gatt-batch-per-call-timeout | ENV: ASHA_GATT_BATCH_PER_CALL_TIMEOUT
        "BATCH_PER_CALL_TIMEOUT": "random:2.0,4.0",

        # [GATT.BLUETOOTHCTL_TIMEOUT] Seconds allowed for the automatic state-change one-shot
        # bluetoothctl script subprocess. Timeout is unconfirmed and does not authorize a repeat.
        # Session restart.
        # Values: number; minimum 0.1; maximum 120.0.
        # CLI: --gatt-bluetoothctl-timeout | ENV: ASHA_GATT_BLUETOOTHCTL_TIMEOUT
        "BLUETOOTHCTL_TIMEOUT": 10.0,

        # [GATT.FAIL_MARKERS] List of output substrings classifying automatic CLI pokes as failed
        # even when bluetoothctl exits 0; entries are lowercased and matched case-insensitively.
        # An explicit empty list removes those text checks and weakens failure detection; blank
        # entries are rejected. Not readback. Session restart.
        # Values: list of nonblank strings.
        # CLI: --gatt-fail-markers | ENV: ASHA_GATT_FAIL_MARKERS
        "FAIL_MARKERS": [
            "failed to write",
            "not connected",
            "unable to connect",
            "failed to connect",
            "connection refused",
            "operation failed",
        ],

        # [GATT.FAIL_LOG_EXCERPT_CHARS] Character limit for flattened failed-GATT output excerpts
        # in diagnostics. Rejected (not clamped) outside the range. Session restart.
        # Values: integer; minimum 20; maximum 10000.
        # CLI: --gatt-fail-log-excerpt-chars | ENV: ASHA_GATT_FAIL_LOG_EXCERPT_CHARS
        "FAIL_LOG_EXCERPT_CHARS": 300,

        # [GATT.SCRIPT_TEMPLATE] stdin script with exactly three %s placeholders filled by MAC,
        # characteristic UUID and value, in that order. Used by automatic one-shot/pool returncode
        # paths. Keep verbs consistent with the CLI; editing BTP verbs does not rewrite a custom
        # template.
        # Values: string.
        # CLI: --gatt-script-template | ENV: ASHA_GATT_SCRIPT_TEMPLATE
        "SCRIPT_TEMPLATE": "connect %s\ngatt.select-attribute %s\ngatt.write %s\nexit\n",
    },

    # ASHA_CONTROL -- ASHA AudioControlPoint Start/Stop writes, driven by the
    # observed asha_pipewire_sink PipeWire stream state (opcodes 0x01/0x02).
    # The retry behaviour of these writes lives in the RETRY section
    # (RETRY.START_*, RETRY.STOP_*); the volume trigger is a different
    # operation with its own policy (RETRY.VOLUME_*) and is never used here.
    "ASHA_CONTROL": {

        # [ASHA_CONTROL.ENABLED] True lets the observed ASHA sink stream state issue
        # ASHA AudioControlPoint commands: the transition to the sink's STREAMING state
        # writes the protocol Start command, the transition to PAUSED writes Stop, per
        # connected device. False (the default) disables every automatic
        # PipeWire-triggered Start/Stop write; manual GTK GATT volume and the automatic
        # volume trigger are independent of this switch. A write outcome never feeds
        # back into stream detection either way. The sink keeps owning the LE CoC audio
        # transport; a Start written while that transport is closed is reported as a
        # failed write attempt, not hidden. Session restart.
        # Values: True / False.
        # CLI: --asha-control-enabled | ENV: ASHA_ASHA_CONTROL_ENABLED
        "ENABLED": False,

        # [ASHA_CONTROL.START_DISPATCH_ENABLED] True lets the observed transition to
        # the sink's STREAMING state write the ASHA Start command to each connected
        # device, when ASHA_CONTROL.ENABLED is also True. False suppresses every
        # automatic Start write while leaving the Stop dispatch, the volume trigger
        # and ASHA.RESTART_SINK_ON_STREAMING_TRANSITION fully independent. The
        # sink's FIRST reported STREAMING of a reader session (the startup resume
        # after the initial PAUSED report) never writes Start either way: it is a
        # stream-creation artifact, not a user-facing resume. A write outcome never
        # feeds back into stream detection. Session restart.
        # Values: True / False.
        # CLI: --asha-control-start-dispatch-enabled | ENV:
        # ASHA_ASHA_CONTROL_START_DISPATCH_ENABLED
        "START_DISPATCH_ENABLED": True,

        # [ASHA_CONTROL.STOP_DISPATCH_ENABLED] True lets the observed transition to
        # the sink's PAUSED state write the ASHA Stop command to each connected
        # device, when ASHA_CONTROL.ENABLED is also True. False suppresses every
        # automatic Stop write while leaving the Start dispatch, the volume trigger
        # and ASHA.RESTART_SINK_ON_STREAMING_TRANSITION fully independent. A write
        # outcome never feeds back into stream detection. Session restart.
        # Values: True / False.
        # CLI: --asha-control-stop-dispatch-enabled | ENV:
        # ASHA_ASHA_CONTROL_STOP_DISPATCH_ENABLED
        "STOP_DISPATCH_ENABLED": True,

        # [ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS] Minimum duration (seconds) the
        # reported PAUSED state must hold before the Stop command is written
        # to the hearing aids. The stop dispatch is deferred for this long;
        # if the stream resumes (PAUSED -> STREAMING) before the deadline
        # elapses, the Stop is discarded and never sent, and the measured
        # PAUSED -> STREAMING duration was shorter than the minimum. A pause
        # that holds dispatches its Stop at the deadline. Repeated PAUSED
        # reports never re-arm the deadline, and the session-baseline rules
        # (the initial PAUSED before any observed STREAMING and the first
        # STREAMING of a reader session) still apply unchanged. Rapid
        # PAUSED/STREAMING flapping therefore no longer churns the aid's
        # AudioControlPoint or lands a stale Stop on a freshly resumed
        # stream (field log 2026-10-15). 0.0 dispatches immediately (the
        # historical behavior).
        # Values: 0.0 .. 3600.0 seconds.
        # CLI: --asha-control-stop-min-pause-seconds | ENV:
        # ASHA_ASHA_CONTROL_STOP_MIN_PAUSE_SECONDS
        "STOP_MIN_PAUSE_SECONDS": 30.0,

        # [ASHA_CONTROL.STOP_FLAG_REARM] Lifecycle of the ASHA-CONTROL stop flag
        # (the engine's outstanding 'stop' desire plus its deferred
        # STOP_MIN_PAUSE_SECONDS window arm). 'per-pause-episode' (the default)
        # re-arms the flag every time a pause episode enters the minimum-pause
        # window: every qualifying pause of a connection session is decided on
        # its own merits and may dispatch its own Stop, and the flag is
        # released whenever the observed state moves on without a new command
        # (a short-pause discard or a resume without a Start dispatch).
        # 'once-per-session' arms the flag at most once per connection session
        # (a new sink reader session resets it): after the first window entry
        # -- fired or discarded -- later pauses of the same session no longer
        # re-arm the flag; the legacy pre-release semantics retained as an
        # explicit rollback/field-diagnostic mode. In both modes repeated
        # PAUSED reports of the same pause never re-arm the deadline or the
        # flag, session boundaries and shutdown discard a pending deferral,
        # and 0.0 STOP_MIN_PAUSE_SECONDS bypasses the flag entirely (no
        # window, immediate dispatch). The GATT one-shot volume trigger and
        # ASHA.RESTART_SINK_ON_STREAMING_TRANSITION are independent of this
        # key. Session restart.
        # Values: per-pause-episode / once-per-session.
        # CLI: --asha-control-stop-flag-rearm | ENV:
        # ASHA_ASHA_CONTROL_STOP_FLAG_REARM
        "STOP_FLAG_REARM": "per-pause-episode",

        # [ASHA_CONTROL.RESTART_AFTER_STOP] True runs the coordinated stream
        # recovery (the same operation as FORWARDING_HOLD.AUTO_RECOVER and the
        # explicit request_stream_recovery: acknowledged forwarding hold when
        # FORWARDING_HOLD.ENABLED, ASHA Stop, ASHA Start, release only after the
        # restart is confirmed) once an ordinary pause-driven ASHA Stop dispatch
        # finished with EVERY targeted device's write acknowledged. A failed,
        # uncertain, cancelled or superseded Stop never restarts, and neither does
        # the recovery's own Stop, so a failing restart cannot loop. One restart
        # per Stop dispatch, however many devices it covered. Needs
        # ASHA_CONTROL.ENABLED and both dispatch switches. Independent of
        # ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED. False (the default)
        # preserves the historical behavior exactly. Session restart.
        # Values: True / False.
        # CLI: --asha-control-restart-after-stop | ENV:
        # ASHA_ASHA_CONTROL_RESTART_AFTER_STOP
        "RESTART_AFTER_STOP": False,

        # [ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED] True runs the same
        # coordinated stream recovery as soon as the sink reports PAUSED right
        # after STREAMING, in place of the ordinary pause-driven Stop (the
        # recovery contains its own Stop) and without waiting for
        # ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS. Only a real STREAMING -> PAUSED
        # transition counts: the first PAUSED of a reader session (no STREAMING
        # observed yet), a repeated PAUSED report and every other transition
        # never restart. A new STREAMING -> PAUSED while an earlier recovery is
        # still running supersedes it (the older one stops without releasing the
        # gate). Needs ASHA_CONTROL.ENABLED and both dispatch switches; without
        # them the ordinary pause handling applies. Independent of
        # ASHA_CONTROL.RESTART_AFTER_STOP. False (the default) preserves the
        # historical behavior exactly. Session restart.
        # Values: True / False.
        # CLI: --asha-control-restart-on-streaming-to-paused | ENV:
        # ASHA_ASHA_CONTROL_RESTART_ON_STREAMING_TO_PAUSED
        "RESTART_ON_STREAMING_TO_PAUSED": False,

        # [ASHA_CONTROL.CONTROL_ID] ASHA AudioControlPoint characteristic UUID (the
        # official ASHA GATT service assignment; the same value the sink's own
        # documentation prints for the control point). Start and Stop are written here
        # with the ASHA-required Write-with-response semantics the existing backends
        # already use. Values are sent as raw bytes; this is not the volume
        # characteristic and not the GTK manual UUID.
        # Values: 16-bit, 32-bit or canonical 128-bit Bluetooth UUID.
        # CLI: --asha-control-control-id | ENV: ASHA_ASHA_CONTROL_CONTROL_ID
        "CONTROL_ID": "f0d4de7e-4a88-476c-9d9f-1937b0996cc0",

        # [ASHA_CONTROL.AUDIO_STATUS_ID] ASHA AudioStatus characteristic UUID, kept for
        # documentation and future status handling. This application does not subscribe
        # to AudioStatus notifications, so a completed Start or Stop write is reported
        # as a written command, never as a confirmed hearing-aid stream state; the
        # distinction is stated in every published outcome. Session restart.
        # Values: 16-bit, 32-bit or canonical 128-bit Bluetooth UUID.
        # CLI: --asha-control-audio-status-id | ENV: ASHA_ASHA_CONTROL_AUDIO_STATUS_ID
        "AUDIO_STATUS_ID": "38663f1a-e711-4cac-b641-326b56404837",

        # [ASHA_CONTROL.OPCODE_START] Opcode byte of the ASHA AudioControlPoint Start
        # command (the first payload byte the engine writes to CONTROL_ID). The
        # registered default 1 is the official ASHA Start opcode; the value is
        # written verbatim as one byte, so a field firmware that deviates from the
        # specification can be served without a code change. Session restart.
        # Values: integer 0..255 (booleans rejected).
        # CLI: --asha-control-opcode-start | ENV:
        # ASHA_ASHA_CONTROL_OPCODE_START
        "OPCODE_START": 1,

        # [ASHA_CONTROL.OPCODE_STOP] Opcode byte of the ASHA AudioControlPoint Stop
        # command (the whole single-byte Stop payload the engine writes to
        # CONTROL_ID). The registered default 2 is the official ASHA Stop opcode;
        # the value is written verbatim as one byte. Session restart.
        # Values: integer 0..255 (booleans rejected).
        # CLI: --asha-control-opcode-stop | ENV:
        # ASHA_ASHA_CONTROL_OPCODE_STOP
        "OPCODE_STOP": 2,

        # [ASHA_CONTROL.VOLUME_BASE] Numeric base used to decode the registered
        # ASHA_CONTROL.VOLUME hex byte string into the Start payload's volume byte.
        # The registered default 16 reproduces the manual-GATT hex grammar exactly
        # (VOLUME "0x00" -> payload byte 0x00); the owner-profile validation rejects
        # any VOLUME/base combination that does not decode (invalid before any
        # resource is created). Session restart.
        # Values: integer 2..36 (Python int() base domain; booleans rejected); must also
        # decode ASHA_CONTROL.VOLUME (the default "0x00" decodes under 16 and 34..36).
        # CLI: --asha-control-volume-base | ENV:
        # ASHA_ASHA_CONTROL_VOLUME_BASE
        "VOLUME_BASE": 16,

        # [ASHA_CONTROL.CODEC] Codec ID byte of the ASHA Start command payload. 1 is
        # the mandatory G.722 at 16 kHz codec; 0 is reserved by the protocol. The value
        # is written verbatim; the aid rejects unsupported codecs with an AudioStatus
        # error this application does not read. Session restart.
        # Values: integer 1..255.
        # CLI: --asha-control-codec | ENV: ASHA_ASHA_CONTROL_CODEC
        "CODEC": 1,

        # [ASHA_CONTROL.AUDIO_TYPE] Audio-type byte of the ASHA Start command payload:
        # 0 unknown, 1 ringtone, 2 phonecall, 3 media. Written verbatim. Session
        # restart.
        # Values: integer 0..3.
        # CLI: --asha-control-audio-type | ENV: ASHA_ASHA_CONTROL_AUDIO_TYPE
        "AUDIO_TYPE": 3,

        # [ASHA_CONTROL.VOLUME] Volume byte of the ASHA Start command payload: the
        # ASHA attenuation level as one signed byte (-128 muted, -48..0 dB as
        # -128..0). Written verbatim; it does not read or write the Volume
        # characteristic and is unrelated to GATT.VOLUME_VALUE. Session restart.
        # Values: one hex byte 00..FF: two hex digits (either case), optional 0x/0X
        # prefix; the byte is reinterpreted as the protocol's signed value.
        # CLI: --asha-control-volume | ENV: ASHA_ASHA_CONTROL_VOLUME
        "VOLUME": "0x00",

        # [ASHA_CONTROL.OTHER_STATE] Otherstate byte of the ASHA Start command payload.
        # 'auto' derives it per write: 1 when more than one device is connected, else
        # 0. 'connected' always writes 1, 'not_connected' always writes 0. Session
        # restart.
        # Values: 'auto', 'connected', 'not_connected'.
        # CLI: --asha-control-other-state | ENV: ASHA_ASHA_CONTROL_OTHER_STATE
        "OTHER_STATE": "auto",

        # [ASHA_CONTROL.WRITE_TIMEOUT] Seconds allowed for one AudioControlPoint write.
        # Expiry is an unconfirmed outcome: the remote state is unknown, the attempt is
        # reported honestly, and any repeat follows RETRY.START_*/RETRY.STOP_*
        # ON_UNCERTAIN, never an automatic immediate resend. Session restart.
        # Values: number 0.1..60.0.
        # CLI: --asha-control-write-timeout | ENV: ASHA_ASHA_CONTROL_WRITE_TIMEOUT
        "WRITE_TIMEOUT": 10.0,

        # [ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT] True re-issues the current desired
        # Start command for a device that disconnected and connected again while the
        # observed sink stream stayed STREAMING. False (the default) is conservative:
        # after a device-level interruption this application waits for the next real
        # PipeWire state transition instead of resuming on its own, so a deliberate
        # stop is never undone. Either way the retry policies stay bounded by the
        # generation checks; no duplicate commands are issued for one transition.
        # Session restart.
        # Values: True / False.
        # CLI: --asha-control-retrigger-after-reconnect | ENV:
        # ASHA_ASHA_CONTROL_RETRIGGER_AFTER_RECONNECT
        "RETRIGGER_AFTER_RECONNECT": False,

        # [ASHA_CONTROL.REPORT_STATE_EVENTS] True publishes an AshaStreamControlState
        # event whenever the observed sink stream state or the issued command changes,
        # keeping the observed PipeWire state, the requested command and the write
        # outcome as separate fields (confirmed aid state is always reported as absent
        # because AudioStatus is not subscribed). False silences those events; the
        # writes themselves are unaffected. Session restart.
        # Values: True / False.
        # CLI: --asha-control-report-state-events | ENV:
        # ASHA_ASHA_CONTROL_REPORT_STATE_EVENTS
        "REPORT_STATE_EVENTS": True,

        # [ASHA_CONTROL.WORKER_JOIN_TIMEOUT] Seconds allowed for the engine's own
        # worker-thread join when stream control shuts down (Application.shutdown
        # terminal path and backend restarts). Expiry only logs: a worker still
        # finishing a bounded GATT write is abandoned like every other join in the
        # project, and shutdown continues. The same lifecycle knob class as
        # DBUS.WORKER_JOIN_TIMEOUT, MONITOR.JOIN_TIMEOUT and the scanner join
        # timeout; a wait bound, never a deadline for the in-flight write itself
        # (that remains ASHA_CONTROL.WRITE_TIMEOUT). Session restart.
        # Values: number 0..60.0; 0 does not wait for the worker.
        # CLI: --asha-control-worker-join-timeout | ENV:
        # ASHA_ASHA_CONTROL_WORKER_JOIN_TIMEOUT
        "WORKER_JOIN_TIMEOUT": 5.0,
    },

    # FORWARDING_HOLD -- Coordination between the ASHA stream-control engine and the
    # asha_pipewire_sink forwarding gate.  The sink exposes ONE local control socket
    # (default $XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock, its own
    # --control_socket option) whose HOLD/RELEASE commands stop or resume audio
    # delivery to the hearing aids while the virtual PipeWire sink stays active and
    # the media player keeps playing.  When this group is enabled, the engine asks
    # the sink to hold forwarding BEFORE it writes an ASHA Stop command, keeps the
    # gate held while the stream is stopped or recovering, and releases it only
    # after an ASHA Start dispatch was acknowledged by every targeted device.  The
    # feature never pauses the player, never deactivates or recreates the PipeWire
    # stream, and never creates a second sink or control socket.  With a sink that
    # implements the STREAM/RESTART control commands (the internal, bundled sink --
    # see ASHA.SINK_SOURCE) the restart runs through the sink's OWN lifecycle (ACP
    # Stop, then ACP Start with the AudioStatus acknowledgement awaited, encoder
    # and sequence reset) and readiness is that acknowledgement: STREAM reports
    # STREAMING with a stream generation newer than the one seen before the stop.
    # With a gate-only sink the Start is written through ASHA_CONTROL and readiness
    # is only the Start write completing with response; that limitation is
    # documented, not hidden (RESTART_VIA).

    "FORWARDING_HOLD": {

        # [FORWARDING_HOLD.ENABLED] Master switch.  False (the default) preserves the
        # historical behaviour exactly: the engine never contacts the sink's control
        # socket and every other key of this group is inert.  True enables the
        # hold-before-stop coordination described above, including the explicit
        # stream-recovery request path (a Start dispatch issued without waiting for
        # a PipeWire playback-state transition).  Requires ASHA_CONTROL.ENABLED for
        # the coordinated operations to exist; the coordinator itself still starts
        # so the recovery request can report why it cannot run.  Session restart.
        # Values: True / False.
        # CLI: --forwarding-hold-enabled | ENV: ASHA_FORWARDING_HOLD_ENABLED
        "ENABLED": False,

        # [FORWARDING_HOLD.SOCKET_PATH] Path of the sink's control socket.  Empty
        # (the default) resolves to the sink's default location,
        # $XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock.  Use the same value the
        # sink was started with (its control_socket startup option) when it was
        # overridden there; "none" on the sink side disables its control interface,
        # and with no socket this feature reports every request as unavailable under
        # the configured failure policy.  Session restart.
        # Values: filesystem path (empty = the sink's default location).
        # CLI: --forwarding-hold-socket-path | ENV: ASHA_FORWARDING_HOLD_SOCKET_PATH
        "SOCKET_PATH": "",

        # [FORWARDING_HOLD.REQUEST_TIMEOUT] Per-request bound (seconds) for one
        # HOLD/RELEASE/STATE exchange with the control socket, including the
        # connect attempt.  A request that exceeds the bound is reported as not
        # acknowledged (the sink side may still have executed it; the local gate
        # knowledge is reset to unknown and the connection dropped, so the next
        # request starts clean).  Session restart.
        # Values: 0.1 .. 60.0 seconds.
        # CLI: --forwarding-hold-request-timeout | ENV:
        # ASHA_FORWARDING_HOLD_REQUEST_TIMEOUT
        "REQUEST_TIMEOUT": 5.0,

        # [FORWARDING_HOLD.ON_HOLD_FAILURE] Deliberate failure policy for a hold
        # that the sink did not acknowledge before a Stop dispatch: 'abort' (the
        # default) skips that stop dispatch and reports it failed -- audio keeps
        # flowing to the aids instead of running into a stream that is being closed,
        # and no silent assumption of "forwarding held" ever occurs.  'proceed'
        # writes the Stop command anyway after logging the failed hold (deliberate
        # opt-in for setups where stopping the ASHA stream matters more than the
        # forwarding guarantee).  Either way the request failure itself is always
        # logged with its cause.  Session restart.
        # Values: abort / proceed.
        # CLI: --forwarding-hold-on-hold-failure | ENV:
        # ASHA_FORWARDING_HOLD_ON_HOLD_FAILURE
        "ON_HOLD_FAILURE": "abort",

        # [FORWARDING_HOLD.ENGAGE] Which stop dispatches arm the hold:
        # 'recovery' (the default) holds only around the explicit stream-recovery
        # operation (request_stream_recovery), leaving the ordinary pause-driven
        # stop/start cycle exactly as it was; 'all-stops' additionally arms the hold
        # before EVERY stop dispatch (including the pause-driven one), releasing
        # after each acknowledged Start.  'all-stops' requires ASHA_CONTROL.ENABLED
        # and ASHA_CONTROL.START_DISPATCH_ENABLED (validated at startup): with no
        # Start dispatch the gate would stay held after every resume.  Session
        # restart.
        # Values: recovery / all-stops.
        # CLI: --forwarding-hold-engage | ENV: ASHA_FORWARDING_HOLD_ENGAGE
        "ENGAGE": "recovery",

        # [FORWARDING_HOLD.RELEASE_ON_SHUTDOWN] True (the default) performs one
        # best-effort release at shutdown when the last sink-acknowledged state is
        # held-by-us AND the sink reports the ASHA stream ready (STREAMING): the
        # manager is leaving, and a gate left held would keep a healthy sink muted
        # with nobody left to release it.  A stream that is not confirmed ready is
        # never opened at shutdown (a failed or unfinished recovery keeps the gate
        # held, as everywhere else).  False keeps the gate exactly as it is
        # (deliberate choice for setups where an external controller owns the gate
        # between manager runs).  A release that the sink does not acknowledge is
        # logged and never retried.  Session restart.
        # Values: True / False.
        # CLI: --forwarding-hold-release-on-shutdown | ENV:
        # ASHA_FORWARDING_HOLD_RELEASE_ON_SHUTDOWN
        "RELEASE_ON_SHUTDOWN": True,

        # [FORWARDING_HOLD.RECONNECT_COOLDOWN] Minimum interval (seconds) between
        # real connect attempts to the control socket after a failure.  Connections
        # are established lazily per operation (there is no background polling), so
        # the cooldown only paces repeated operations against a dead or missing
        # socket instead of allowing a tight connect loop.  0 disables the pacing
        # entirely.  Session restart.
        # Values: 0.0 .. 3600.0 seconds.
        # CLI: --forwarding-hold-reconnect-cooldown | ENV:
        # ASHA_FORWARDING_HOLD_RECONNECT_COOLDOWN
        "RECONNECT_COOLDOWN": 2.0,

        # [FORWARDING_HOLD.WORKER_JOIN_TIMEOUT] Shutdown join bound (seconds) for
        # the coordinator's private request loop, the same lifecycle knob class as
        # every other component join timeout.  The release-before-stop of the loop
        # itself is bounded by REQUEST_TIMEOUT, not by this value.  Session restart.
        # Values: number 0..60.0; 0 does not wait for the loop.
        # CLI: --forwarding-hold-worker-join-timeout | ENV:
        # ASHA_FORWARDING_HOLD_WORKER_JOIN_TIMEOUT
        "WORKER_JOIN_TIMEOUT": 3.0,

        # [FORWARDING_HOLD.RESTART_VIA] How the ASHA stream is restarted and how
        # readiness is confirmed.  'native' asks the sink to restart the stream
        # through its own lifecycle (control command RESTART: ACP Stop on every
        # side, then ACP Start with the AudioStatus acknowledgement awaited, encoder
        # and sequence counter reset) and confirms readiness with STREAM (state
        # STREAMING and a stream generation newer than the one observed at the
        # hold); no Start is written from Python, so there is never a duplicate
        # Start.  'gatt' keeps the Start dispatch of the ASHA_CONTROL engine and
        # treats an acknowledged Start write as readiness (the weaker signal; for
        # sinks that only have the forwarding gate).  'auto' (the default) uses
        # 'native' when the sink answers STREAM and 'gatt' otherwise.  'native'
        # against a sink without stream control fails the hold under
        # ON_HOLD_FAILURE.  Session restart.
        # Values: auto / native / gatt.
        # CLI: --forwarding-hold-restart-via | ENV: ASHA_FORWARDING_HOLD_RESTART_VIA
        "RESTART_VIA": "auto",

        # [FORWARDING_HOLD.READY_MODE] How readiness is OBSERVED while the
        # gate is held.  'events' (the default) subscribes to the sink's
        # persistent stream-state event protocol (SUBSCRIBE on a dedicated
        # control-socket connection): the manager waits for the sink's own
        # STREAMING notification with a stream generation newer than the
        # baseline taken at the hold -- no periodic polling, no timed
        # queries.  A sink that cannot answer SUBSCRIBE (an older sink
        # binary) fails the readiness wait explicitly; it never silently
        # falls back to polling.  'poll' is the explicit legacy mode: the
        # manager queries STREAM every READY_POLL_INTERVAL seconds; select
        # it only for sinks without the event protocol (the choice is
        # reported in the log).  Session restart.
        # Values: events / poll.
        # CLI: --forwarding-hold-ready-mode | ENV: ASHA_FORWARDING_HOLD_READY_MODE
        "READY_MODE": "events",

        # [FORWARDING_HOLD.READY_TIMEOUT] Longest wait (seconds) for the sink to
        # report the restarted stream ready before the recovery attempt is given up.
        # A timeout never releases the gate: forwarding stays held until a later
        # attempt succeeds (AUTO_RECOVER or another explicit request).  Session
        # restart.
        # Values: 0.5 .. 600.0 seconds.
        # CLI: --forwarding-hold-ready-timeout | ENV: ASHA_FORWARDING_HOLD_READY_TIMEOUT
        "READY_TIMEOUT": 20.0,

        # [FORWARDING_HOLD.READY_POLL_INTERVAL] DEPRECATED for readiness: only
        # the explicit legacy READY_MODE='poll' queries STREAM this often
        # (each query is bounded by REQUEST_TIMEOUT); the default event-driven
        # readiness never polls and ignores this value.  Kept for existing
        # configurations and tests.  Session restart.
        # Values: 0.05 .. 10.0 seconds.
        # CLI: --forwarding-hold-ready-poll-interval | ENV:
        # ASHA_FORWARDING_HOLD_READY_POLL_INTERVAL
        "READY_POLL_INTERVAL": 0.25,

        # [FORWARDING_HOLD.AUTO_RECOVER] True runs the stream recovery automatically
        # when the ASHA stream is left closed while PipeWire is still STREAMING --
        # the case where no playback-state transition will ever arrive: a Start
        # dispatch of the ASHA_CONTROL engine that ended failed or unconfirmed while
        # the observed state is still STREAMING, or a recovery attempt that did not
        # reach readiness.  Each recovery is scheduled AUTO_RECOVER_DELAY seconds
        # later, only if nothing newer has happened meanwhile, and at most
        # AUTO_RECOVER_MAX_ATTEMPTS times per episode (an episode ends with a
        # confirmed start or the next real playback transition).  False (the
        # default) never recovers on its own; request_stream_recovery remains
        # available.  Needs FORWARDING_HOLD.ENABLED and the ASHA_CONTROL start and
        # stop dispatch.  Session restart.
        # Values: True / False.
        # CLI: --forwarding-hold-auto-recover | ENV: ASHA_FORWARDING_HOLD_AUTO_RECOVER
        "AUTO_RECOVER": False,

        # [FORWARDING_HOLD.AUTO_RECOVER_DELAY] Seconds an automatic recovery waits
        # after the triggering event, so a transient failure can settle and a newer
        # playback transition can supersede it.  Session restart.
        # Values: 0.0 .. 3600.0 seconds.
        # CLI: --forwarding-hold-auto-recover-delay | ENV:
        # ASHA_FORWARDING_HOLD_AUTO_RECOVER_DELAY
        "AUTO_RECOVER_DELAY": 3.0,

        # [FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS] Automatic recovery attempts per
        # episode; after the last one the gate stays held and the failure is logged
        # (nothing retries unboundedly).  Session restart.
        # Values: integer 1..100.
        # CLI: --forwarding-hold-auto-recover-max-attempts | ENV:
        # ASHA_FORWARDING_HOLD_AUTO_RECOVER_MAX_ATTEMPTS
        "AUTO_RECOVER_MAX_ATTEMPTS": 3,
    },

    # RETRY -- Independent retry policies for the three GATT write operations that
    # support one: the automatic volume trigger poke (RETRY.VOLUME_*), the ASHA Start
    # command (RETRY.START_*) and the ASHA Stop command (RETRY.STOP_*). Each policy is
    # independent from configuration through runtime: changing one never changes the
    # other two. Counting: the initial attempt is not a retry; MAX_RETRIES = N means
    # one initial attempt plus at most N additional attempts; UNLIMITED = true removes
    # the numeric cap while the operation stays valid. Every policy stops on
    # cancellation, shutdown, device removal and an obsolete desired state, and none
    # ever busy-loops: each additional attempt waits DELAY_S seconds.
    "RETRY": {

        # [RETRY.VOLUME_ENABLED] True retries a failed automatic volume-trigger poke
        # per RETRY.VOLUME_MAX_RETRIES/UNLIMITED. False (the default) preserves the
        # established behaviour exactly: a poke that did not complete ends that
        # device's sequence and nothing is retried. Session restart.
        # Values: True / False.
        # CLI: --retry-volume-enabled | ENV: ASHA_RETRY_VOLUME_ENABLED
        "VOLUME_ENABLED": False,

        # [RETRY.VOLUME_MAX_RETRIES] Additional attempts allowed after the initial
        # volume poke when RETRY.VOLUME_ENABLED is true and VOLUME_UNLIMITED is false;
        # 0 means the initial poke only. A failed poke writes the same configured
        # volume value again (a level, not a step). Session restart.
        # Values: integer 0..100000.
        # CLI: --retry-volume-max-retries | ENV: ASHA_RETRY_VOLUME_MAX_RETRIES
        "VOLUME_MAX_RETRIES": 0,

        # [RETRY.VOLUME_UNLIMITED] True removes the VOLUME_MAX_RETRIES cap while the
        # trigger stays valid and the operation is not cancelled. Explicitly distinct
        # from VOLUME_MAX_RETRIES = 0 (initial attempt only) and from VOLUME_ENABLED =
        # false (no retry at all). Session restart.
        # Values: True / False.
        # CLI: --retry-volume-unlimited | ENV: ASHA_RETRY_VOLUME_UNLIMITED
        "VOLUME_UNLIMITED": False,

        # [RETRY.VOLUME_DELAY_S] Seconds waited before each additional volume poke;
        # 0 retries immediately. Never a busy loop. Session restart.
        # Values: number 0..60.0.
        # CLI: --retry-volume-delay-s | ENV: ASHA_RETRY_VOLUME_DELAY_S
        "VOLUME_DELAY_S": 0.5,

        # [RETRY.VOLUME_ON_UNCERTAIN] What a poke with an uncertain remote outcome may
        # do: 'never' stops the sequence (the volume value may already have been
        # applied remotely; a blind repeat is not authorized by default), 'retry'
        # explicitly authorizes repeating the same level write after the normal delay.
        # Session restart.
        # Values: 'never', 'retry'.
        # CLI: --retry-volume-on-uncertain | ENV: ASHA_RETRY_VOLUME_ON_UNCERTAIN
        "VOLUME_ON_UNCERTAIN": "never",

        # [RETRY.START_ENABLED] True retries a failed ASHA Start write per
        # RETRY.START_MAX_RETRIES/UNLIMITED. False attempts Start once per transition.
        # Independent from RETRY.VOLUME_* and RETRY.STOP_*. Session restart.
        # Values: True / False.
        # CLI: --retry-start-enabled | ENV: ASHA_RETRY_START_ENABLED
        "START_ENABLED": True,

        # [RETRY.START_MAX_RETRIES] Additional attempts allowed after the initial Start
        # write when RETRY.START_ENABLED is true and START_UNLIMITED is false; 0 means
        # the initial write only. Session restart.
        # Values: integer 0..100000.
        # CLI: --retry-start-max-retries | ENV: ASHA_RETRY_START_MAX_RETRIES
        "START_MAX_RETRIES": 3,

        # [RETRY.START_UNLIMITED] True removes the START_MAX_RETRIES cap while the
        # Start operation stays valid (desired state unchanged, device connected, not
        # shutting down) and the attempt sequence is not cancelled. Explicitly distinct
        # from START_MAX_RETRIES = 0 and from START_ENABLED = false. Still obeys every
        # safety rule: cancellation, shutdown, device removal, obsolete desired state,
        # and the configured delay. Session restart.
        # Values: True / False.
        # CLI: --retry-start-unlimited | ENV: ASHA_RETRY_START_UNLIMITED
        "START_UNLIMITED": False,

        # [RETRY.START_DELAY_S] Seconds waited before each additional Start attempt;
        # 0 retries immediately. Never a busy loop. Session restart.
        # Values: number 0..60.0.
        # CLI: --retry-start-delay-s | ENV: ASHA_RETRY_START_DELAY_S
        "START_DELAY_S": 0.5,

        # [RETRY.START_ON_UNCERTAIN] What a Start write with an uncertain remote
        # outcome may do: 'never' leaves the attempt unconfirmed (repeating Start is
        # protocol-safe, but the default does not assume that), 'retry' explicitly
        # authorizes repeating the same Start command after the normal delay. Session
        # restart.
        # Values: 'never', 'retry'.
        # CLI: --retry-start-on-uncertain | ENV: ASHA_RETRY_START_ON_UNCERTAIN
        "START_ON_UNCERTAIN": "never",

        # [RETRY.STOP_ENABLED] True retries a failed ASHA Stop write per
        # RETRY.STOP_MAX_RETRIES/UNLIMITED. False attempts Stop once per transition.
        # Independent from RETRY.VOLUME_* and RETRY.START_*. Session restart.
        # Values: True / False.
        # CLI: --retry-stop-enabled | ENV: ASHA_RETRY_STOP_ENABLED
        "STOP_ENABLED": True,

        # [RETRY.STOP_MAX_RETRIES] Additional attempts allowed after the initial Stop
        # write when RETRY.STOP_ENABLED is true and STOP_UNLIMITED is false; 0 means
        # the initial write only. Session restart.
        # Values: integer 0..100000.
        # CLI: --retry-stop-max-retries | ENV: ASHA_RETRY_STOP_MAX_RETRIES
        "STOP_MAX_RETRIES": 3,

        # [RETRY.STOP_UNLIMITED] True removes the STOP_MAX_RETRIES cap while the Stop
        # operation stays valid (desired state unchanged, device connected, not
        # shutting down) and the attempt sequence is not cancelled. Explicitly distinct
        # from STOP_MAX_RETRIES = 0 and from STOP_ENABLED = false. Still obeys every
        # safety rule: cancellation, shutdown, device removal, obsolete desired state,
        # and the configured delay. Session restart.
        # Values: True / False.
        # CLI: --retry-stop-unlimited | ENV: ASHA_RETRY_STOP_UNLIMITED
        "STOP_UNLIMITED": False,

        # [RETRY.STOP_DELAY_S] Seconds waited before each additional Stop attempt;
        # 0 retries immediately. Never a busy loop. Session restart.
        # Values: number 0..60.0.
        # CLI: --retry-stop-delay-s | ENV: ASHA_RETRY_STOP_DELAY_S
        "STOP_DELAY_S": 0.5,

        # [RETRY.STOP_ON_UNCERTAIN] What a Stop write with an uncertain remote outcome
        # may do: 'never' leaves the attempt unconfirmed, 'retry' explicitly
        # authorizes repeating the same Stop command after the normal delay. Session
        # restart.
        # Values: 'never', 'retry'.
        # CLI: --retry-stop-on-uncertain | ENV: ASHA_RETRY_STOP_ON_UNCERTAIN
        "STOP_ON_UNCERTAIN": "never",
    },

    # REMOVAL -- Optional policies for removing a hearing device from BlueZ
    # (org.bluez.Adapter1.RemoveDevice through the project's existing Bluetooth
    # backend; no parallel D-Bus implementation). Every policy is independent,
    # and every policy defaults to false: an ordinary disconnection never
    # removes a device by default, and enabling one policy never enables
    # another. A policy-driven removal addresses the one device that failed
    # (by its actual MAC identity); other devices are never removed for it.
    # After a policy-driven removal the device is marked intentionally removed
    # for the running session, so the scanner does not rediscover-and-reconnect
    # it into a reconnect/pair/remove loop; restarting the application clears
    # that mark. A removal never blocks GTK or the event loop (it runs on the
    # worker that already owns the failure) and never prevents shutdown: a
    # failed removal is logged and shutdown continues. Removal after an
    # ambiguous D-Bus outcome or transient adapter unavailability does not
    # happen: only the explicitly configured classifications below remove,
    # and the backend's own error handling (existing timeouts, stale-object
    # markers) governs each call. After removal the device is unpaired:
    # the next connection attempt must follow the pairing policy
    # (BT.PAIR_BEFORE_CONNECT or an explicit manual pairing workflow).
    "REMOVAL": {

        # [REMOVAL.ON_EXIT] True removes every connected hearing device from
        # BlueZ during terminal application shutdown (after sessions are
        # cancelled, before the backend is torn down; one bounded call per
        # device, failures logged, shutdown unaffected). False (the default)
        # preserves the existing exit behavior exactly. Not run by partial
        # restarts. Independent from ASHA.PERSIST_ON_EXIT (the sink process
        # lifecycle) and from LOCK.REMOVE_ON_EXIT (the lock file).
        # Values: True / False.
        # CLI: --removal-on-exit | ENV: ASHA_REMOVAL_ON_EXIT
        "ON_EXIT": False,

        # [REMOVAL.ON_ASHA_FAILURE] True removes the session's devices from
        # BlueZ when an unrecoverable ASHA session failure is declared
        # (AshaCritical: monitor timeout, packet-loss stop, process critical
        # exit or process death), before the existing restart request runs.
        # False (the default) preserves the existing restart-only behavior.
        # The removal covers the devices of the failed session; a healthy
        # device is not spared because the failure is session-wide, and the
        # intentionally-removed mark keeps the post-restart scanner from
        # immediately re-pairing the same failure loop.
        # Values: True / False.
        # CLI: --removal-on-asha-failure | ENV: ASHA_REMOVAL_ON_ASHA_FAILURE
        "ON_ASHA_FAILURE": False,

        # [REMOVAL.ON_CONNECT_FAILURE] True removes a device from BlueZ when a
        # connection attempt ends in the connector's terminal
        # device-not-available classification (the device object is gone from
        # BlueZ: removed elsewhere, adapter powered off, stale path) -- the
        # failure class the project already treats as permanent. False (the
        # default) leaves the device paired and discoverable. Ambiguous
        # outcomes (timeouts, InProgress, other failures) never take this
        # policy; they belong to ON_RETRY_EXHAUSTED when that is enabled.
        # Values: True / False.
        # CLI: --removal-on-connect-failure | ENV: ASHA_REMOVAL_ON_CONNECT_FAILURE
        "ON_CONNECT_FAILURE": False,

        # [REMOVAL.ON_RETRY_EXHAUSTED] True removes a device from BlueZ when a
        # full connection attempt -- one initial try plus the configured
        # APP.CONNECT_MAX_RETRIES additional tries -- ends without a
        # connection and without a permanent classification. False (the
        # default) preserves the existing cooldown/retry behavior. The
        # existing APP.REMOVE_ON_TIMEOUT switch keeps its independent meaning;
        # this policy adds the retry-exhausted class, and both may run for the
        # same failed attempt (the second remove is an idempotent no-op).
        # Values: True / False.
        # CLI: --removal-on-retry-exhausted | ENV: ASHA_REMOVAL_ON_RETRY_EXHAUSTED
        "ON_RETRY_EXHAUSTED": False,

        # [REMOVAL.ON_UNEXPECTED_DISCONNECT] True removes a device from BlueZ
        # when the connection monitor reports an unexpected device loss while
        # the application keeps running. False (the default) preserves the
        # existing reconnect behavior. Explicit teardown paths (application
        # shutdown, the ASHA sink's own device-removal report, stale-MAC
        # replacement) are not "unexpected" and never take this policy; nor do
        # devices that a removal policy already marked intentionally removed.
        # Values: True / False.
        # CLI: --removal-on-unexpected-disconnect |
        # ENV: ASHA_REMOVAL_ON_UNEXPECTED_DISCONNECT
        "ON_UNEXPECTED_DISCONNECT": False,
    },

    # BT_CACHE -- Known-device enumeration cache, NOT the GTK characteristic cache.
    "BT_CACHE": {

        # [BT_CACHE.FETCH_WAIT_TIMEOUT] Seconds a caller waits for another caller's in-progress
        # known-device fetch; expiry returns the last successful result, even if expired, or an
        # empty result. Only overlapping callers wait; the scanner's enumeration worker, the one
        # production caller, never overlaps itself. Only the bluetoothctl backend (BT.USE_DBUS
        # false) uses it; not a native GATT cache lifetime.
        # Values: number > 0 (minimum 0.001) up to threading.TIMEOUT_MAX; session restart required.
        # CLI: --bt-cache-fetch-wait-timeout | ENV: ASHA_BT_CACHE_FETCH_WAIT_TIMEOUT
        "FETCH_WAIT_TIMEOUT": 10.0,

        # [BT_CACHE.DEVICES_COMMAND] bluetoothctl command appended to BTP.BLUETOOTHCTL_CMD as one
        # argument to list known devices: 'devices' (default), or 'paired-devices' on BlueZ 5.64
        # and older. Rows must match REGEX.DEVICE_PATTERN. With bluetoothctl itself one argument
        # cannot carry a filter such as 'devices Paired'; an unknown command exits nonzero and
        # counts as a failed fetch. Only the bluetoothctl backend (BT.USE_DBUS false) uses it.
        # Values: nonblank UTF-8 string without NUL; session restart required.
        # CLI: --bt-cache-devices-command | ENV: ASHA_BT_CACHE_DEVICES_COMMAND
        "DEVICES_COMMAND": "devices",

        # [BT_CACHE.TTL] Seconds to reuse a successful known-device enumeration, including a valid
        # empty result. 0 disables time-based reuse. A failed fetch is never reused as success (see
        # NEGATIVE_TTL). Only the bluetoothctl backend (BT.USE_DBUS false) uses it; discovery
        # stream behavior is separate.
        # Values: finite number >= 0; session restart required.
        # CLI: --bt-cache-ttl | ENV: ASHA_BT_CACHE_TTL
        "TTL": 5.0,

        # [BT_CACHE.NEGATIVE_TTL] Seconds to return an empty result without rerunning a failed
        # known-device fetch (timeout, launch failure or nonzero exit of the devices command); 0
        # allows immediate retry. Failure is distinct from a successful empty device list. Only the
        # bluetoothctl backend (BT.USE_DBUS false) uses it.
        # Values: finite number >= 0; session restart required.
        # CLI: --bt-cache-negative-ttl | ENV: ASHA_BT_CACHE_NEGATIVE_TTL
        "NEGATIVE_TTL": 2.0,
    },

    # PERSIST -- Save/restoration gates; process survival uses ASHA.PERSIST_ON_EXIT.
    "PERSIST": {

        # [PERSIST.VOLUMES_ENABLED] True saves/restores per-device remembered volumes through
        # lock-state persistence; False disables that persistence. Does not forbid explicit
        # in-session manual writes.
        # Values: True / False.
        # CLI: --persist-volumes-enabled | ENV: ASHA_PERSIST_VOLUMES_ENABLED
        "VOLUMES_ENABLED": True,

        # [PERSIST.LATENCIES_ENABLED] True allows latency save/restoration through existing
        # state/config paths; False gates them, including explicit/final JSON saves. Valid saved
        # state may replace resolved startup latency; invalid/missing state does not.
        # Values: True / False.
        # CLI: --persist-latencies-enabled | ENV: ASHA_PERSIST_LATENCIES_ENABLED
        "LATENCIES_ENABLED": True,

        # [PERSIST.CONFIG_LOCK] True uses the config-save .lock/flock protocol; False skips that
        # lock-file acquisition only. Atomic replace/fsync remain; no transaction spans audio,
        # session overlay and JSON.
        # Values: True / False.
        # CLI: --persist-config-lock | ENV: ASHA_PERSIST_CONFIG_LOCK
        "CONFIG_LOCK": True,
    },

    # MANUAL_PAIR -- One Pair request; no retries, bond removal or agent takeover.
    "MANUAL_PAIR": {

        # [MANUAL_PAIR.INITIAL_DELAY] Seconds before the manual Pair operation with
        # --manual-pairing, default 3.54; replaces APP.PRE_CONNECT_DELAY in the connector's
        # interruptible settle wait. 0 removes this delay. One Pair request only: no automatic
        # retries, device removal or default-agent takeover.
        # Values: number 0.0..threading.TIMEOUT_MAX; session restart required.
        # CLI: --manual-pair-initial-delay | ENV: ASHA_MANUAL_PAIR_INITIAL_DELAY
        "INITIAL_DELAY": 3.54,

        # [MANUAL_PAIR.LOCK_POLL_INTERVAL] Seconds per interruptible wait while acquiring the
        # manual-pair request lock; cancellation is checked between waits. Not a Pair retry
        # interval.
        # Values: number 0.001..threading.TIMEOUT_MAX; session restart required.
        # CLI: --manual-pair-lock-poll-interval | ENV: ASHA_MANUAL_PAIR_LOCK_POLL_INTERVAL
        "LOCK_POLL_INTERVAL": 0.1,
    },

    # STARTUP -- Explicit Bluetooth-enable preflight operation budgets.
    "STARTUP": {

        # [STARTUP.COMMAND_TIMEOUT] Seconds per OS/service setup command in explicit Bluetooth
        # enable preflight; applies to the STARTUP.SERVICE_STATUS_CMD, SERVICE_START_CMD and
        # RFKILL_UNBLOCK_CMD helpers, not every command in the application.
        # Values: number 0.001..threading.TIMEOUT_MAX; session restart required.
        # CLI: --startup-command-timeout | ENV: ASHA_STARTUP_COMMAND_TIMEOUT
        "COMMAND_TIMEOUT": 30.0,

        # [STARTUP.PROPERTY_CALL_TIMEOUT] Seconds cap for each powered-state property call during
        # preflight, further bounded by remaining overall readiness time.
        # Values: number 0.001..2147483.647 (D-Bus INT_MAX milliseconds); session restart required.
        # CLI: --startup-property-call-timeout | ENV: ASHA_STARTUP_PROPERTY_CALL_TIMEOUT
        "PROPERTY_CALL_TIMEOUT": 2.0,

        # [STARTUP.RFKILL_SYSFS_DIR] Kernel rfkill class directory read by --enable-bluetooth to
        # find Bluetooth radios (rfkill*/type, name, soft, hard); normally /sys/class/rfkill. Read
        # only, never written and never run under sudo. Not the /dev/rfkill control device.
        # Values: nonempty path without NUL; session restart required.
        # CLI: --startup-rfkill-sysfs-dir | ENV: ASHA_STARTUP_RFKILL_SYSFS_DIR
        "RFKILL_SYSFS_DIR": "/sys/class/rfkill",

        # [STARTUP.SERVICE_STATUS_CMD] argv that reports the Bluetooth service state during
        # --enable-bluetooth. Its stdout and exit status must follow `systemctl is-active`:
        # active/activating/reloading continue, inactive or failed (exit 0 or 3) request
        # SERVICE_START_CMD, anything else aborts. An empty list skips the service check and start
        # (hosts without systemd, or bluetoothd managed elsewhere). Runs unprivileged, with LC_ALL=C.
        # Values: list of NUL-free argv strings, empty or with a nonblank executable; session restart required.
        # CLI: --startup-service-status-cmd | ENV: ASHA_STARTUP_SERVICE_STATUS_CMD
        "SERVICE_STATUS_CMD": ["systemctl", "is-active", "bluetooth.service"],

        # [STARTUP.SERVICE_START_CMD] argv that starts the Bluetooth service when
        # SERVICE_STATUS_CMD reports inactive or failed. It runs unprivileged first; only on a
        # permission error is the same argv rerun as `sudo -- <argv>` (the sudo prefix is fixed, no
        # shell). Configure only a trusted command. Unused when SERVICE_STATUS_CMD is empty.
        # Values: list of NUL-free argv strings with a nonblank executable (required when SERVICE_STATUS_CMD is nonempty); session restart required.
        # CLI: --startup-service-start-cmd | ENV: ASHA_STARTUP_SERVICE_START_CMD
        "SERVICE_START_CMD": ["systemctl", "--no-ask-password", "start", "bluetooth.service"],

        # [STARTUP.RFKILL_UNBLOCK_CMD] argv that clears a Bluetooth soft block during
        # --enable-bluetooth, only when RFKILL_SYSFS_DIR shows one. It runs unprivileged first; only
        # on a permission error is the same argv rerun as `sudo -- <argv>` (fixed prefix, no
        # shell). Configure only a trusted command. A hard block is never overridden.
        # Values: list of NUL-free argv strings with a nonblank executable; session restart required.
        # CLI: --startup-rfkill-unblock-cmd | ENV: ASHA_STARTUP_RFKILL_UNBLOCK_CMD
        "RFKILL_UNBLOCK_CMD": ["rfkill", "unblock", "bluetooth"],

        # [STARTUP.HELPER_LOCALE] LC_ALL value for the unprivileged --enable-bluetooth helpers, so their output
        # and error text are stable for the matching below. Empty leaves the inherited locale.
        # Values: NUL-free text without = (empty inherits the environment); session restart required.
        # CLI: --startup-helper-locale | ENV: ASHA_STARTUP_HELPER_LOCALE
        "HELPER_LOCALE": "C",

        # [STARTUP.PERMISSION_ERROR_MARKERS] Case-insensitive substrings of a failed helper's stderr that mean
        # it lacked permission; only then is the same argv rerun as `sudo -- <argv>` (the prefix is
        # fixed). Empty never escalates.
        # Values: list of nonempty NUL-free strings; session restart required.
        # CLI: --startup-permission-error-markers | ENV: ASHA_STARTUP_PERMISSION_ERROR_MARKERS
        "PERMISSION_ERROR_MARKERS": ["permission denied", "operation not permitted", "access denied", "interactive authentication required", "authentication is required", "not authorized", "not permitted"],

        # [STARTUP.SERVICE_ACTIVE_STATES] SERVICE_STATUS_CMD stdout values (exit 0) that mean the service is
        # running; nothing is started.
        # Values: list of nonempty NUL-free strings, disjoint from the other state lists; session restart required.
        # CLI: --startup-service-active-states | ENV: ASHA_STARTUP_SERVICE_ACTIVE_STATES
        "SERVICE_ACTIVE_STATES": ["active"],

        # [STARTUP.SERVICE_TRANSITION_STATES] SERVICE_STATUS_CMD stdout values meaning the service is changing
        # state; startup continues to the adapter wait without a start request.
        # Values: list of nonempty NUL-free strings, disjoint from the other state lists; session restart required.
        # CLI: --startup-service-transition-states | ENV: ASHA_STARTUP_SERVICE_TRANSITION_STATES
        "SERVICE_TRANSITION_STATES": ["activating", "reloading"],

        # [STARTUP.SERVICE_STARTABLE_STATES] SERVICE_STATUS_CMD stdout values meaning the service is stopped;
        # SERVICE_START_CMD is requested when the exit status is in SERVICE_STARTABLE_EXIT_CODES.
        # Any other state aborts (no blind elevated start).
        # Values: list of nonempty NUL-free strings, disjoint from the other state lists; empty never starts; session restart required.
        # CLI: --startup-service-startable-states | ENV: ASHA_STARTUP_SERVICE_STARTABLE_STATES
        "SERVICE_STARTABLE_STATES": ["inactive", "failed"],

        # [STARTUP.SERVICE_STARTABLE_EXIT_CODES] SERVICE_STATUS_CMD exit statuses accepted with a startable state
        # (`systemctl is-active` exits 3 when inactive).
        # Values: list of integers 0..255; empty never starts; session restart required.
        # CLI: --startup-service-startable-exit-codes | ENV: ASHA_STARTUP_SERVICE_STARTABLE_EXIT_CODES
        "SERVICE_STARTABLE_EXIT_CODES": [0, 3],
    },

    # DBUS -- Native transport, Agent1, budgets, observer and wire identifiers.
    "DBUS": {

        # [DBUS.TRACE] Trace gate string: empty/unrecognized -> DEBUG-level trace, truthy ENV
        # tokens -> INFO-level trace, falsy tokens -> suppress trace. Does not change wire
        # behavior. ENV.DBUS_TRACE_KEY controls the trace environment name. Resolved once per
        # D-Bus proxy.
        # Values: string; session restart required.
        # CLI: --dbus-trace | ENV: ASHA_DBUS_TRACE
        "TRACE": "",

        # [DBUS.ADDRESS_PARSE_WINDOW] Characters after a quoted "Address" key searched for the MAC
        # value when the property observer parses GetManagedObjects output from busctl, dbus-send
        # or gdbus; minimum 17 fits a MAC. Affects path resolution, not only diagnostics.
        # Values: integer >= 17; session restart required.
        # CLI: --dbus-address-parse-window | ENV: ASHA_DBUS_ADDRESS_PARSE_WINDOW
        "ADDRESS_PARSE_WINDOW": 200,

        # [DBUS.PATH_LOG_DEVICE_LIMIT] Maximum device entries included in path-resolution
        # diagnostic output; 0 omits the entry preview. Not a device-capacity limit.
        # Values: integer >= 0; session restart required.
        # CLI: --dbus-path-log-device-limit | ENV: ASHA_DBUS_PATH_LOG_DEVICE_LIMIT
        "PATH_LOG_DEVICE_LIMIT": 6,

        # [DBUS.CONNECT_PROXY_MARGIN] Extra seconds for the proxy caller beyond native Connect's
        # reply deadline; the caller still waits at least CALL_TIMEOUT. Not an extra connection
        # attempt.
        # Values: number >= 0, with CONNECT_TIMEOUT + margin within threading.TIMEOUT_MAX; session restart required.
        # CLI: --dbus-connect-proxy-margin | ENV: ASHA_DBUS_CONNECT_PROXY_MARGIN
        "CONNECT_PROXY_MARGIN": 5.0,

        # [DBUS.PAIR_PROXY_MARGIN] Extra seconds for the proxy caller beyond the automatic Pair reply
        # deadline (PAIR_TIMEOUT, or the caller's own timeout): the caller waits max(CALL_TIMEOUT,
        # deadline + margin), so it observes Pair instead of giving up at CALL_TIMEOUT. Not an
        # extra Pair attempt. The default keeps the default caller wait at 15 s.
        # Values: number >= 0, with PAIR_TIMEOUT + margin within threading.TIMEOUT_MAX; session restart required.
        # CLI: --dbus-pair-proxy-margin | ENV: ASHA_DBUS_PAIR_PROXY_MARGIN
        "PAIR_PROXY_MARGIN": 5.0,

        # [DBUS.STARTUP_PROXY_MARGIN] Extra seconds for the proxy caller beyond the native
        # startup/readiness budget (DBUS.STARTUP_TIMEOUT); not a poll interval.
        # Values: number >= 0, with STARTUP_TIMEOUT + margin within threading.TIMEOUT_MAX; session restart required.
        # CLI: --dbus-startup-proxy-margin | ENV: ASHA_DBUS_STARTUP_PROXY_MARGIN
        "STARTUP_PROXY_MARGIN": 10.0,

        # [DBUS.AGENT_PROXY_TIMEOUT] Seconds allowed for the caller to await Agent1 setup through
        # the proxy; separate from, and at least, the registration reply deadline
        # (AGENT_WIRE_TIMEOUT), so that reply is never abandoned.
        # Values: number 0.001..threading.TIMEOUT_MAX, >= AGENT_WIRE_TIMEOUT; session restart required.
        # CLI: --dbus-agent-proxy-timeout | ENV: ASHA_DBUS_AGENT_PROXY_TIMEOUT
        "AGENT_PROXY_TIMEOUT": 10.0,

        # [DBUS.AGENT_WIRE_TIMEOUT] Seconds for native Agent1 registration calls. Failure prevents
        # continuing past the registration barrier when native agent mode is requested.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); DBUS.AGENT_PROXY_TIMEOUT
        # must be at least this value; session restart required.
        # CLI: --dbus-agent-wire-timeout | ENV: ASHA_DBUS_AGENT_WIRE_TIMEOUT
        "AGENT_WIRE_TIMEOUT": 5.0,

        # [DBUS.MANUAL_PAIR_PROXY_TIMEOUT] Seconds allowed for the manual Pair proxy result;
        # dedicated budget, not the normal automatic pair timeout, and at least
        # MANUAL_PAIR_WIRE_TIMEOUT. Unknown outcome must not trigger another Pair automatically.
        # Values: number 0.001..threading.TIMEOUT_MAX, >= MANUAL_PAIR_WIRE_TIMEOUT; session restart required.
        # CLI: --dbus-manual-pair-proxy-timeout | ENV: ASHA_DBUS_MANUAL_PAIR_PROXY_TIMEOUT
        "MANUAL_PAIR_PROXY_TIMEOUT": 65.0,

        # [DBUS.MANUAL_PAIR_WIRE_TIMEOUT] Seconds native manual Pair may wait for its reply; pair
        # may remain remotely in progress after a local timeout. No automatic repeat/removal.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); DBUS.MANUAL_PAIR_PROXY_TIMEOUT
        # must be at least this value; session restart required.
        # CLI: --dbus-manual-pair-wire-timeout | ENV: ASHA_DBUS_MANUAL_PAIR_WIRE_TIMEOUT
        "MANUAL_PAIR_WIRE_TIMEOUT": 60.0,

        # [DBUS.ADAPTER_PROPERTY_TIMEOUT] Seconds for native adapter-property operations; separate
        # from explicit startup preflight per-property cap.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); session restart required.
        # CLI: --dbus-adapter-property-timeout | ENV: ASHA_DBUS_ADAPTER_PROPERTY_TIMEOUT
        "ADAPTER_PROPERTY_TIMEOUT": 2.0,

        # [DBUS.DISCOVERY_TIMEOUT] Seconds for native start/stop discovery operations; not the
        # scanner's overall lifetime.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); session restart required.
        # CLI: --dbus-discovery-timeout | ENV: ASHA_DBUS_DISCOVERY_TIMEOUT
        "DISCOVERY_TIMEOUT": 5.0,

        # [DBUS.POWER_OFF_TIMEOUT] Seconds for native adapter power-off request; a missing reply is
        # not proof the adapter stayed on.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); session restart required.
        # CLI: --dbus-power-off-timeout | ENV: ASHA_DBUS_POWER_OFF_TIMEOUT
        "POWER_OFF_TIMEOUT": 5.0,

        # [DBUS.ADVERTISEMENT_TIMEOUT] Seconds for native advertisement registration/unregistration
        # operations.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); session restart required.
        # CLI: --dbus-advertisement-timeout | ENV: ASHA_DBUS_ADVERTISEMENT_TIMEOUT
        "ADVERTISEMENT_TIMEOUT": 10.0,

        # [DBUS.ASYNC_WIRE_TIMEOUT_CAP] Maximum seconds for ordinary native asynchronous calls
        # and native Device1 property reads using the default wire budget; operation-specific
        # overrides retain their own deadlines.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); session restart required.
        # CLI: --dbus-async-wire-timeout-cap | ENV: ASHA_DBUS_ASYNC_WIRE_TIMEOUT_CAP
        "ASYNC_WIRE_TIMEOUT_CAP": 10.0,

        # [DBUS.ASYNC_WIRE_BUDGET_FRACTION] Fraction of the available call budget used as the
        # default wire timeout, also bounded by ASYNC_WIRE_TIMEOUT_CAP. Leaves caller-side
        # completion room; no extra retries.
        # Values: number 0.01..1.0; session restart required.
        # CLI: --dbus-async-wire-budget-fraction | ENV: ASHA_DBUS_ASYNC_WIRE_BUDGET_FRACTION
        "ASYNC_WIRE_BUDGET_FRACTION": 0.8,


        # [DBUS.AGENT] True enables the owned native BlueZ Agent1 registration barrier before BlueZ
        # work: --enable-bluetooth then only prepares the OS, the native backend and the
        # bluetoothctl pool defer BlueZ contact, and the lifecycle registers Agent1 first. False
        # omits that owned-agent mode. Registration failure is fatal to that startup path, not
        # bypassed by AGENT_PROCEED_ON_FAILURE.
        # Values: boolean; session restart required.
        # CLI: --dbus-agent | ENV: ASHA_DBUS_AGENT
        "AGENT": False,

        # [DBUS.AGENT_PROCEED_ON_FAILURE] Unsupported True is rejected during configuration
        # validation and direct lifecycle construction, before transport/Agent1 side effects.
        # Native Agent1 registration success remains mandatory when agent mode is requested.
        # Values: False only; no safe fallback implementation exists.
        # CLI: --dbus-agent-proceed-on-failure | ENV: ASHA_DBUS_AGENT_PROCEED_ON_FAILURE
        "AGENT_PROCEED_ON_FAILURE": False,

        # [DBUS.POWER_CONTROL] True enables native adapter power control where the existing
        # lifecycle supports it (Powered=false on disconnect); False avoids that native power-off
        # policy. Explicit preflight and the existing CLI shutdown fallback remain separate paths.
        # Values: boolean; session restart required.
        # CLI: --dbus-power-control | ENV: ASHA_DBUS_POWER_CONTROL
        "POWER_CONTROL": False,

        # [DBUS.SERVICE_NAME] D-Bus well-known service name for BlueZ, normally org.bluez, used by
        # startup, advertisement, the native backend, controller recovery and the CLI property
        # reader. Change only for a compatible test/fork service; not an adapter path.
        # Values: D-Bus bus name; session restart required.
        # CLI: --dbus-service-name | ENV: ASHA_DBUS_SERVICE_NAME
        "SERVICE_NAME": "org.bluez",

        # [DBUS.ADAPTER_PATH] Active native adapter object path, e.g. /org/bluez/hci0; change to an
        # actually exported adapter. BT.ADAPTER_PATH is a compatibility name; DBUS wins same-tier
        # ties, with ENV > CLI > JSON > defaults across both names.
        # Values: string.
        # CLI: --dbus-adapter-path | ENV: ASHA_DBUS_ADAPTER_PATH
        "ADAPTER_PATH": "/org/bluez/hci0",

        # [DBUS.AD_MANAGER_IFACE] Native advertisement-manager interface name, normally
        # org.bluez.LEAdvertisingManager1; must match BlueZ's wire API.
        # Values: string.
        # CLI: --dbus-ad-manager-iface | ENV: ASHA_DBUS_AD_MANAGER_IFACE
        "AD_MANAGER_IFACE": "org.bluez.LEAdvertisingManager1",

        # [DBUS.AD_PATH_BASE] Object-path prefix used for exporting application advertisements.
        # Concatenating a nonnegative integer index must yield a valid D-Bus object path;
        # this is not a filesystem path.
        # Values: string.
        # CLI: --dbus-ad-path-base | ENV: ASHA_DBUS_AD_PATH_BASE
        "AD_PATH_BASE": "/org/bluez/example/advertisement",

        # [DBUS.AD_IFACE] Interface for advertisement properties and exported Release.
        # The runtime export class is compiled from the immutable profile, not import-bound.
        # Must be a valid D-Bus interface, distinct from DBUS.PROPERTIES_IFACE.
        # Normally org.bluez.LEAdvertisement1; custom names require a compatible peer.
        # Values: string.
        # CLI: --dbus-ad-iface | ENV: ASHA_DBUS_AD_IFACE
        "AD_IFACE": "org.bluez.LEAdvertisement1",

        # [DBUS.CALL_TIMEOUT] Default seconds a caller waits for an ordinary native proxy call,
        # absent a more specific budget (connect, automatic and manual Pair, Agent1 and startup
        # have their own), and the floor of the connect and automatic Pair caller waits. Also the
        # base of the default reply deadline (times ASYNC_WIRE_BUDGET_FRACTION, capped by
        # ASYNC_WIRE_TIMEOUT_CAP).
        # Values: number 0.1..threading.TIMEOUT_MAX; session restart required.
        # CLI: --dbus-call-timeout | ENV: ASHA_DBUS_CALL_TIMEOUT
        "CALL_TIMEOUT": 15.0,

        # [DBUS.STARTUP_TIMEOUT] Overall seconds for explicit --enable-bluetooth adapter-readiness
        # preflight; probes/set attempts are bounded within it. Does not repeatedly power the radio
        # during normal runtime.
        # Values: number; minimum 0.1; maximum 120.0.
        # CLI: --dbus-startup-timeout | ENV: ASHA_DBUS_STARTUP_TIMEOUT
        "STARTUP_TIMEOUT": 20.0,  # explicit --enable-bluetooth readiness budget

        # [DBUS.STARTUP_POLL_INTERVAL] Seconds between explicit preflight readiness observations;
        # distinct from CLI BT.INIT_POLL_INTERVAL.
        # Values: number; minimum 0.01; maximum 2.0.
        # CLI: --dbus-startup-poll-interval | ENV: ASHA_DBUS_STARTUP_POLL_INTERVAL
        "STARTUP_POLL_INTERVAL": 0.2,

        # [DBUS.CONNECT_TIMEOUT] Seconds for the native Connect reply deadline; the caller waits
        # max(CALL_TIMEOUT, this + CONNECT_PROXY_MARGIN). Not permission to retry an uncertain
        # GATT write.
        # Values: number 0.1..300.0; session restart required.
        # CLI: --dbus-connect-timeout | ENV: ASHA_DBUS_CONNECT_TIMEOUT
        "CONNECT_TIMEOUT": 30.0,  # native Connect reply deadline; caller gets +5s

        # [DBUS.WORKER_JOIN_TIMEOUT] Seconds allowed to join the native proxy worker, and then its
        # GLib loop thread, at shutdown; 0 only checks. Does not guarantee all remote calls
        # completed.
        # Values: number 0..threading.TIMEOUT_MAX; session restart required.
        # CLI: --dbus-worker-join-timeout | ENV: ASHA_DBUS_WORKER_JOIN_TIMEOUT
        "WORKER_JOIN_TIMEOUT": 5.0,

        # [DBUS.PAIR_TIMEOUT] Default reply deadline in seconds for the ordinary/automatic pairing
        # API when no caller override is given. Its caller waits max(CALL_TIMEOUT, deadline +
        # PAIR_PROXY_MARGIN), so Pair may run for its whole deadline. GTK manual Pair uses
        # dedicated MANUAL_PAIR_* budgets instead.
        # Values: number 0.001..2147483.647 (dbus-python reply limit); session restart required.
        # CLI: --dbus-pair-timeout | ENV: ASHA_DBUS_PAIR_TIMEOUT
        "PAIR_TIMEOUT": 10.0,

        # [DBUS.PAIR_UNKNOWN_STATE_POLICY] What automatic pairing (pair_device, run after a matching
        # device connects) does when a Device1 Paired or Bonded read fails or times out, so the
        # pairing state is unknown. 'fail_closed': no Pair and a warning; Paired=True still skips Pair
        # when only Bonded is unreadable. 'fail_open': the earlier behaviour, Pair as if unpaired (also
        # when Paired=True and only Bonded is unreadable), which can remove and recreate an existing
        # bond. Read values and a missing Bonded property (BlueZ "No such property") are unaffected.
        # Values: string; choices 'fail_closed', 'fail_open'; session restart required.
        # CLI: --dbus-pair-unknown-state-policy | ENV: ASHA_DBUS_PAIR_UNKNOWN_STATE_POLICY
        "PAIR_UNKNOWN_STATE_POLICY": "fail_closed",

        # [DBUS.MAINLOOP_START_DELAY] Seconds of settle delay after starting the proxy-owned GLib
        # loop in applicable headless wiring. GTK uses its existing default context, not another
        # competing loop.
        # Values: number 0.0..5.0; session restart required.
        # CLI: --dbus-mainloop-start-delay | ENV: ASHA_DBUS_MAINLOOP_START_DELAY
        "MAINLOOP_START_DELAY": 0.05,

        # [DBUS.INTERFACE_WAIT_TIMEOUT] Default seconds allowed for the worker-created native
        # interface to appear; advertisement has its own consumer wait override.
        # Values: number 0.1..300.0; session restart required.
        # CLI: --dbus-interface-wait-timeout | ENV: ASHA_DBUS_INTERFACE_WAIT_TIMEOUT
        "INTERFACE_WAIT_TIMEOUT": 5.0,

        # [DBUS.INTERFACE_WAIT_POLL_INTERVAL] Seconds between checks for native-interface
        # construction completion.
        # Values: number 0.001..1.0; session restart required.
        # CLI: --dbus-interface-wait-poll-interval | ENV: ASHA_DBUS_INTERFACE_WAIT_POLL_INTERVAL
        "INTERFACE_WAIT_POLL_INTERVAL": 0.01,

        # [DBUS.PATH_MISS_LOG_INTERVAL] Seconds between repeated no-Device1 diagnostic messages for
        # an address in the native backend; 0 removes that log rate limit, not lookup filtering.
        # Values: number 0.0..3600.0; session restart required.
        # CLI: --dbus-path-miss-log-interval | ENV: ASHA_DBUS_PATH_MISS_LOG_INTERVAL
        "PATH_MISS_LOG_INTERVAL": 30.0,

        # [DBUS.CACHE_MAX_SIZE] Bound on the native address-to-device and automatic characteristic
        # caches and on the CLI property reader's path, adapter and sweep caches, each cleared
        # wholesale when exceeded. NOT a capacity/TTL setting for GTK's separate connection-scoped
        # cache.
        # Values: integer 1..100000; session restart required.
        # CLI: --dbus-cache-max-size | ENV: ASHA_DBUS_CACHE_MAX_SIZE
        "CACHE_MAX_SIZE": 64,

        # [DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS] Maximum Connect attempts within one native Connect
        # operation. Only when BlueZ reports the resolved device object missing (UnknownObject) is
        # the path re-resolved and Connect repeated, up to this many attempts in total; 1 disables
        # re-resolution. Success, any other error, a timeout or a device that no longer resolves
        # ends the operation. Not retries of GTK WriteValue after an uncertain response.
        # Values: integer 1..10; session restart required.
        # CLI: --dbus-connect-path-resolve-attempts | ENV: ASHA_DBUS_CONNECT_PATH_RESOLVE_ATTEMPTS
        "CONNECT_PATH_RESOLVE_ATTEMPTS": 2,

        # [DBUS.PATH_NEG_TTL] Seconds a failed device-path lookup is cached by the CLI property
        # observer; 0 removes negative-cache duration. Not GTK connection-cache lifetime.
        # Values: number 0.0..300.0; session restart required.
        # CLI: --dbus-path-neg-ttl | ENV: ASHA_DBUS_PATH_NEG_TTL
        "PATH_NEG_TTL": 10.0,

        # [DBUS.PROP_SWEEP_RETRY_SECS] Seconds of backoff after a failed full ObjectManager
        # property sweep in the CLI property observer.
        # Values: number 0.0..300.0; session restart required.
        # CLI: --dbus-prop-sweep-retry-secs | ENV: ASHA_DBUS_PROP_SWEEP_RETRY_SECS
        "PROP_SWEEP_RETRY_SECS": 5.0,

        # [DBUS.PROP_READ_TIMEOUT] Seconds per property-observer subprocess read; does not control
        # native manual characteristic writes.
        # Values: number 0.1..60.0; session restart required.
        # CLI: --dbus-prop-read-timeout | ENV: ASHA_DBUS_PROP_READ_TIMEOUT
        "PROP_READ_TIMEOUT": 1.5,

        # [DBUS.PROP_SNIPPET_CHARS] Character limit for raw/error property-observer log snippets.
        # Values: integer 20..10000; session restart required.
        # CLI: --dbus-prop-snippet-chars | ENV: ASHA_DBUS_PROP_SNIPPET_CHARS
        "PROP_SNIPPET_CHARS": 200,

        # [DBUS.SYSFS_ADAPTER_DIR] Filesystem directory enumerated for adapter discovery by the
        # property observer; normally /sys/class/bluetooth. Not a D-Bus object path.
        # Values: nonempty path without NUL; session restart required.
        # CLI: --dbus-sysfs-adapter-dir | ENV: ASHA_DBUS_SYSFS_ADAPTER_DIR
        "SYSFS_ADAPTER_DIR": "/sys/class/bluetooth",

        # [DBUS.DEFAULT_ADAPTER] Adapter name, normally hci0, that the property observer always
        # tries: first when SYSFS_ADAPTER_DIR does not list it, otherwise in sorted order; also the
        # adapter of mac_to_object_path() when none is given. Not proof that hardware exists.
        # Values: D-Bus object-path element ([A-Za-z0-9_]+); session restart required.
        # CLI: --dbus-default-adapter | ENV: ASHA_DBUS_DEFAULT_ADAPTER
        "DEFAULT_ADAPTER": "hci0",

        # [DBUS.DEVICE_PATH_FMT] %-format BlueZ Device1 object-path layout used by the CLI property
        # reader: the first %s is the adapter (DEFAULT_ADAPTER or a SYSFS_ADAPTER_DIR entry), the
        # second the address with ':' replaced by '_' in upper case. The same layout recognizes
        # device paths in GetManagedObjects output and extracts their adapter. Paths built from it
        # are only guesses; the ObjectManager Address match stays authoritative.
        # Values: string with exactly two %s slots and no other % directive that renders a valid D-Bus object path; session restart required.
        # CLI: --dbus-device-path-fmt | ENV: ASHA_DBUS_DEVICE_PATH_FMT
        "DEVICE_PATH_FMT": "/org/bluez/%s/dev_%s",

        # [DBUS.PROP_TOOL_ORDER] Fallback order of the CLI property-reader tools; each entry names
        # the command syntax and output parser (busctl, dbus-send or gdbus). Tools left out are
        # never run; an empty list disables the CLI reader (reads report unobservable and callers
        # fall back to the bluetoothctl poll).
        # Values: list of distinct names from busctl, dbus-send, gdbus (may be empty); session restart required.
        # CLI: --dbus-prop-tool-order | ENV: ASHA_DBUS_PROP_TOOL_ORDER
        "PROP_TOOL_ORDER": ["busctl", "dbus-send", "gdbus"],

        # [DBUS.PROP_BUSCTL_COMMAND] argv prefix for the busctl-syntax property-reader tool; the
        # reader appends --system and the call arguments. Availability is probed on PATH with its
        # first element. Not the controller-recovery busctl (CONTROLLER.BUSCTL_COMMAND).
        # Values: list of NUL-free argv strings with a nonblank executable; session restart required.
        # CLI: --dbus-prop-busctl-command | ENV: ASHA_DBUS_PROP_BUSCTL_COMMAND
        "PROP_BUSCTL_COMMAND": ["busctl"],

        # [DBUS.PROP_DBUS_SEND_COMMAND] argv prefix for the dbus-send-syntax property-reader tool;
        # the reader appends --system --print-reply and the call arguments. Availability is probed
        # on PATH with its first element.
        # Values: list of NUL-free argv strings with a nonblank executable; session restart required.
        # CLI: --dbus-prop-dbus-send-command | ENV: ASHA_DBUS_PROP_DBUS_SEND_COMMAND
        "PROP_DBUS_SEND_COMMAND": ["dbus-send"],

        # [DBUS.PROP_GDBUS_COMMAND] argv prefix for the gdbus-syntax property-reader tool; the reader
        # appends call --system and the call arguments. Availability is probed on PATH with its
        # first element. Not the controller-recovery gdbus (CONTROLLER.GDBUS_COMMAND).
        # Values: list of NUL-free argv strings with a nonblank executable; session restart required.
        # CLI: --dbus-prop-gdbus-command | ENV: ASHA_DBUS_PROP_GDBUS_COMMAND
        "PROP_GDBUS_COMMAND": ["gdbus"],

        # [DBUS.DEVICE_IFACE] BlueZ device interface wire name, normally org.bluez.Device1: device
        # selection by Address, Connected/ServicesResolved reads and device calls in the native
        # backend, connected-device checks in controller recovery, and CLI property reads.
        # Values: D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.
        # CLI: --dbus-device-iface | ENV: ASHA_DBUS_DEVICE_IFACE
        "DEVICE_IFACE": "org.bluez.Device1",

        # [DBUS.ADAPTER_IFACE] BlueZ adapter interface wire name, normally org.bluez.Adapter1, used
        # for adapter state, power and discovery by startup, the native backend and controller
        # recovery.
        # Values: D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.
        # CLI: --dbus-adapter-iface | ENV: ASHA_DBUS_ADAPTER_IFACE
        "ADAPTER_IFACE": "org.bluez.Adapter1",

        # [DBUS.GATT_SERVICE_IFACE] BlueZ GATT service interface wire name, normally
        # org.bluez.GattService1; used to verify characteristic-service-device ownership during
        # native characteristic resolution.
        # Values: D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.
        # CLI: --dbus-gatt-service-iface | ENV: ASHA_DBUS_GATT_SERVICE_IFACE
        "GATT_SERVICE_IFACE": "org.bluez.GattService1",

        # [DBUS.GATT_CHAR_IFACE] BlueZ characteristic interface wire name, normally
        # org.bluez.GattCharacteristic1, for native UUID lookup and characteristic operations.
        # Values: D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.
        # CLI: --dbus-gatt-char-iface | ENV: ASHA_DBUS_GATT_CHAR_IFACE
        "GATT_CHAR_IFACE": "org.bluez.GattCharacteristic1",

        # [DBUS.OBJECT_MANAGER_IFACE] D-Bus ObjectManager interface wire name for GetManagedObjects
        # and interface add/remove notifications in the native backend, controller recovery and
        # the CLI property reader.
        # Values: D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.
        # CLI: --dbus-object-manager-iface | ENV: ASHA_DBUS_OBJECT_MANAGER_IFACE
        "OBJECT_MANAGER_IFACE": "org.freedesktop.DBus.ObjectManager",

        # [DBUS.AGENT_MANAGER_IFACE] BlueZ agent-manager interface wire name, normally
        # org.bluez.AgentManager1, used by the native backend to register and unregister the
        # application's Agent1 (DBUS.AGENT). Change only with a compatible test/fork service.
        # Values: D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.
        # CLI: --dbus-agent-manager-iface | ENV: ASHA_DBUS_AGENT_MANAGER_IFACE
        "AGENT_MANAGER_IFACE": "org.bluez.AgentManager1",

        # [DBUS.AGENT_MANAGER_PATH] Object path of the BlueZ agent manager that RegisterAgent and
        # UnregisterAgent are sent to, normally /org/bluez (BlueZ agent API). Change only with a
        # compatible test/fork service.
        # Values: D-Bus object path; session restart required.
        # CLI: --dbus-agent-manager-path | ENV: ASHA_DBUS_AGENT_MANAGER_PATH
        "AGENT_MANAGER_PATH": "/org/bluez",

        # [DBUS.AGENT_PATH] Object path at which the application exports its Agent1 and registers it
        # with BlueZ (DBUS.AGENT). Must not collide with another object exported on the same
        # connection.
        # Values: D-Bus object path other than /; session restart required.
        # CLI: --dbus-agent-path | ENV: ASHA_DBUS_AGENT_PATH
        "AGENT_PATH": "/org/asha_manager/agent",

        # [DBUS.AGENT_CAPABILITY] IO capability sent with RegisterAgent. It changes which pairing
        # requests BlueZ sends: the exported agent has no authorization policy and cancels every
        # PIN, passkey, confirmation and authorization request, so capabilities other than
        # NoInputNoOutput make such pairings fail instead of using just-works.
        # Values: DisplayOnly, DisplayYesNo, KeyboardOnly, NoInputNoOutput or KeyboardDisplay; session restart required.
        # CLI: --dbus-agent-capability | ENV: ASHA_DBUS_AGENT_CAPABILITY
        "AGENT_CAPABILITY": "NoInputNoOutput",

        # [DBUS.AGENT_IFACE] Interface name under which the application's agent methods (Release,
        # RequestPinCode, ... Cancel) are exported, normally org.bluez.Agent1. BlueZ calls this
        # interface; change only with a compatible test/fork service.
        # Values: D-Bus interface name, not an org.freedesktop.DBus.* standard interface; session restart required.
        # CLI: --dbus-agent-iface | ENV: ASHA_DBUS_AGENT_IFACE
        "AGENT_IFACE": "org.bluez.Agent1",

        # [DBUS.MANUAL_PAIR_RETRYABLE_ERRORS] D-Bus error names that make a native manual Pair/Connect attempt
        # retryable (the next manual submission may try again) instead of suspending submissions.
        # Values: list of D-Bus error names (dotted, like an interface name); empty never matches; session restart required.
        # CLI: --dbus-manual-pair-retryable-errors | ENV: ASHA_DBUS_MANUAL_PAIR_RETRYABLE_ERRORS
        "MANUAL_PAIR_RETRYABLE_ERRORS": ["org.bluez.Error.ConnectionAttemptFailed"],

        # [DBUS.MANUAL_PAIR_ABORT_ERROR] D-Bus error name that, together with MANUAL_PAIR_ABORT_DETAIL in the error
        # message, marks a locally aborted LE connection as retryable during native manual pairing.
        # Values: D-Bus error name, or empty to disable this rule; session restart required.
        # CLI: --dbus-manual-pair-abort-error | ENV: ASHA_DBUS_MANUAL_PAIR_ABORT_ERROR
        "MANUAL_PAIR_ABORT_ERROR": "org.bluez.Error.Failed",

        # [DBUS.MANUAL_PAIR_ABORT_DETAIL] Substring of the MANUAL_PAIR_ABORT_ERROR message that marks a locally
        # aborted LE connection (BlueZ reason text). Case-sensitive.
        # Values: NUL-free text, or empty to disable this rule; session restart required.
        # CLI: --dbus-manual-pair-abort-detail | ENV: ASHA_DBUS_MANUAL_PAIR_ABORT_DETAIL
        "MANUAL_PAIR_ABORT_DETAIL": "le-connection-abort-by-local",

        # [DBUS.MANUAL_PAIR_REJECTED_ERRORS] D-Bus error names that end a native manual Pair/Connect attempt as
        # rejected (definitive failure). Names in neither list suspend further submissions as an
        # unresolved outcome.
        # Values: list of D-Bus error names (dotted, like an interface name); empty never matches; disjoint from MANUAL_PAIR_RETRYABLE_ERRORS; session restart required.
        # CLI: --dbus-manual-pair-rejected-errors | ENV: ASHA_DBUS_MANUAL_PAIR_REJECTED_ERRORS
        "MANUAL_PAIR_REJECTED_ERRORS": ["org.bluez.Error.AuthenticationRejected", "org.bluez.Error.AuthenticationCanceled", "org.bluez.Error.AuthenticationFailed", "org.bluez.Error.AuthenticationTimeout", "org.bluez.Error.NotReady", "org.bluez.Error.NotSupported", "org.bluez.Error.AlreadyExists", "org.freedesktop.DBus.Error.UnknownObject"],

        # [DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS] D-Bus error names after which a native Connect outcome is unknown
        # (reply timeout, connect still in progress): the attempt is reported as a timeout instead
        # of a definitive failure, so it is not retried immediately.
        # Values: list of D-Bus error names (dotted, like an interface name); empty never matches; session restart required.
        # CLI: --dbus-connect-unknown-outcome-errors | ENV: ASHA_DBUS_CONNECT_UNKNOWN_OUTCOME_ERRORS
        "CONNECT_UNKNOWN_OUTCOME_ERRORS": ["org.freedesktop.DBus.Error.NoReply", "org.freedesktop.DBus.Error.Timeout", "org.bluez.Error.InProgress"],

        # [DBUS.DISCOVERY_IN_PROGRESS_ERRORS] D-Bus error names from StartDiscovery meaning BlueZ still holds a
        # discovery session for this client: the next scanner poll sends StopDiscovery and then StartDiscovery
        # instead of repeating StartDiscovery.
        # Values: list of D-Bus error names (dotted, like an interface name); empty never matches; session restart required.
        # CLI: --dbus-discovery-in-progress-errors | ENV: ASHA_DBUS_DISCOVERY_IN_PROGRESS_ERRORS
        "DISCOVERY_IN_PROGRESS_ERRORS": ["org.bluez.Error.InProgress"],

        # [DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL] True: an adapter Discovering=false signal does not by itself
        # release the discovery session; the next scanner poll reads Discovering and sends StopDiscovery then
        # StartDiscovery only if discovery really stopped. BlueZ emits that signal for our own StopDiscovery and
        # it arrives after the following StartDiscovery succeeded, so False restarts discovery on every poll.
        # False: the signal always releases the session (StopDiscovery then StartDiscovery on the next poll).
        # Values: boolean; session restart required.
        # CLI: --dbus-discovery-verify-stopped-signal | ENV: ASHA_DBUS_DISCOVERY_VERIFY_STOPPED_SIGNAL
        "DISCOVERY_VERIFY_STOPPED_SIGNAL": True,

        # [DBUS.MISSING_OBJECT_ERROR_MARKERS] Substrings of a D-Bus error name or message meaning the object no
        # longer exists; a cached device/characteristic path is then dropped and resolved again.
        # Values: list of nonempty NUL-free strings; empty never matches (cached paths are kept); session restart required.
        # CLI: --dbus-missing-object-error-markers | ENV: ASHA_DBUS_MISSING_OBJECT_ERROR_MARKERS
        "MISSING_OBJECT_ERROR_MARKERS": ["UnknownObject"],

        # [DBUS.STALE_OBJECT_ERROR_MARKERS] Additional substrings (besides MISSING_OBJECT_ERROR_MARKERS) of a GATT
        # write error name or message that make the characteristic path stale and allow one
        # re-resolution.
        # Values: list of nonempty NUL-free strings; empty never matches; session restart required.
        # CLI: --dbus-stale-object-error-markers | ENV: ASHA_DBUS_STALE_OBJECT_ERROR_MARKERS
        "STALE_OBJECT_ERROR_MARKERS": ["DoesNotExist"],

        # [DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES] D-Bus error-name endings that report a native GATT read as
        # unsupported (no readback) rather than failed.
        # Values: list of nonempty NUL-free strings; empty never matches; session restart required.
        # CLI: --dbus-gatt-read-unsupported-error-suffixes | ENV: ASHA_DBUS_GATT_READ_UNSUPPORTED_ERROR_SUFFIXES
        "GATT_READ_UNSUPPORTED_ERROR_SUFFIXES": ["NotSupported"],

        # [DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES] D-Bus error-name endings that report a native GATT read as a
        # timeout.
        # Values: list of nonempty NUL-free strings; empty never matches; session restart required.
        # CLI: --dbus-gatt-read-timeout-error-suffixes | ENV: ASHA_DBUS_GATT_READ_TIMEOUT_ERROR_SUFFIXES
        "GATT_READ_TIMEOUT_ERROR_SUFFIXES": ["NoReply", "Timeout", "TimedOut"],

        # [DBUS.PAIR_TIMEOUT_ERROR_MARKERS] Substrings of a worker Pair error name or message that report the Pair
        # as timed out (per-call reply deadline) instead of re-raising the D-Bus error.
        # Values: list of nonempty NUL-free strings; empty never matches; session restart required.
        # CLI: --dbus-pair-timeout-error-markers | ENV: ASHA_DBUS_PAIR_TIMEOUT_ERROR_MARKERS
        "PAIR_TIMEOUT_ERROR_MARKERS": ["NoReply"],

        # [DBUS.AGENT_CANCEL_ERROR] D-Bus error name returned by the exported agent for every authorization
        # request (the authorization policy is deliberately unimplemented), normally
        # org.bluez.Error.Canceled. BlueZ treats it as a user cancel.
        # Values: D-Bus error name; session restart required.
        # CLI: --dbus-agent-cancel-error | ENV: ASHA_DBUS_AGENT_CANCEL_ERROR
        "AGENT_CANCEL_ERROR": "org.bluez.Error.Canceled",

        # [DBUS.PROPERTIES_IFACE] D-Bus Properties interface wire name for BlueZ property
        # reads/changes (startup, native backend, controller recovery, CLI property reader) and the
        # advertisement export's GetAll method. Change only with a compatible service; standard
        # D-Bus wiring still expects its protocol. The GNOME rfkill integration uses
        # CONTROLLER.GNOME_PROPERTIES_IFACE instead.
        # Values: D-Bus interface name, distinct from the other BlueZ interfaces; session restart required.
        # CLI: --dbus-properties-iface | ENV: ASHA_DBUS_PROPERTIES_IFACE
        "PROPERTIES_IFACE": "org.freedesktop.DBus.Properties",

        # [DBUS.UUID_BASE_FMT] %-format string with one %s slot expanding a short UUID accepted by
        # SHORT_UUID_PATTERN into the Bluetooth base UUID for native characteristic lookup; full
        # UUID inputs are not rewritten. The expansion must be the lowercase canonical 128-bit form
        # BlueZ reports; the standard base is 0000xxxx-0000-1000-8000-00805f9b34fb.
        # Values: format string with one %s slot; session restart required.
        # CLI: --dbus-uuid-base-fmt | ENV: ASHA_DBUS_UUID_BASE_FMT
        "UUID_BASE_FMT": "0000%s-0000-1000-8000-00805f9b34fb",

        # [DBUS.SHORT_UUID_PATTERN] Regex deciding which lowercase UUID inputs are expanded through
        # UUID_BASE_FMT; default accepts exactly four hexadecimal characters. Every representative
        # input it accepts (1-8 hex digits, a 0x form, a full UUID) must expand to a canonical
        # UUID; a pattern that matches nothing disables expansion.
        # Values: Python regex; session restart required.
        # CLI: --dbus-short-uuid-pattern | ENV: ASHA_DBUS_SHORT_UUID_PATTERN
        "SHORT_UUID_PATTERN": r"^[0-9a-f]{4}$",
    },

    # SNAP -- Diagnostic thread-role labels; no scheduling/ownership changes.
    "SNAP": {

        # [SNAP.THREAD_ROLE_MAP] Opaque dictionary mapping exact Python thread names to diagnostic
        # role descriptions. Keys inside this object are data, not separately registered
        # configuration options; names/labels can be customized without changing scheduling.
        # Values: dictionary.
        # CLI: --snap-thread-role-map | ENV: ASHA_SNAP_THREAD_ROLE_MAP
        "THREAD_ROLE_MAP": {
            "scanner-enumerate": "Bluetooth discovery: known-device enumeration poll",
            "scanner-scanline": "Bluetooth discovery: bluetoothctl scan-line parser",
            "async-loop": "shared asyncio event loop",
            "asha-reader": "ASHA subprocess output reader/health monitor",
            "MainThread": "process main thread",
        },

        # [SNAP.GATT_SEQ_PREFIX] Thread-name prefix recognized as an automatic per-device GATT
        # sequence in snapshots; classification only, not the thread's creation name.
        # Values: string.
        # CLI: --snap-gatt-seq-prefix | ENV: ASHA_SNAP_GATT_SEQ_PREFIX
        "GATT_SEQ_PREFIX": "gatt-seq-",

        # [SNAP.GATT_SEQ_ROLE] Diagnostic label shown for thread names matching GATT_SEQ_PREFIX.
        # Values: string.
        # CLI: --snap-gatt-seq-role | ENV: ASHA_SNAP_GATT_SEQ_ROLE
        "GATT_SEQ_ROLE": "GATT state-change per-device poke sequence",

        # [SNAP.POOL_EXECUTOR_PREFIX] Thread-name prefix recognized as an executor worker in
        # snapshots; does not set worker count.
        # Values: string.
        # CLI: --snap-pool-executor-prefix | ENV: ASHA_SNAP_POOL_EXECUTOR_PREFIX
        "POOL_EXECUTOR_PREFIX": "ThreadPoolExecutor",

        # [SNAP.POOL_EXECUTOR_ROLE] Diagnostic role description for names matching
        # POOL_EXECUTOR_PREFIX.
        # Values: string.
        # CLI: --snap-pool-executor-role | ENV: ASHA_SNAP_POOL_EXECUTOR_ROLE
        "POOL_EXECUTOR_ROLE": "thread pool worker",

        # [SNAP.EMPTY_NAME_ROLE] Diagnostic label used when a thread has no usable name.
        # Values: string.
        # CLI: --snap-empty-name-role | ENV: ASHA_SNAP_EMPTY_NAME_ROLE
        "EMPTY_NAME_ROLE": "unknown",

        # [SNAP.UNCLASSIFIED_ROLE] Diagnostic fallback label when no exact-name/prefix rule
        # matches.
        # Values: string.
        # CLI: --snap-unclassified-role | ENV: ASHA_SNAP_UNCLASSIFIED_ROLE
        "UNCLASSIFIED_ROLE": "unclassified",
    },

    # PROCESS -- Approved cleanup-budget compatibility names plus deferred reap controls.
    "PROCESS": {

        # [PROCESS.REAP_MAX_ITER] RESERVED/UNWIRED: no corresponding iteration-based reap loop
        # consumes this setting. Existing process waits have their own budgets.
        # Values: integer.
        # CLI: --process-reap-max-iter | ENV: ASHA_PROCESS_REAP_MAX_ITER
        "REAP_MAX_ITER": 50,

        # [PROCESS.REAP_SLEEP] RESERVED/UNWIRED: no corresponding reap-loop sleep consumes this
        # value; not an alias for ASHA.KILL_POLL_INTERVAL.
        # Values: number.
        # CLI: --process-reap-sleep | ENV: ASHA_PROCESS_REAP_SLEEP
        "REAP_SLEEP": 0.01,

        # [PROCESS.FORCE_KILL_TIMEOUT] User-approved compatibility name for ASHA.POST_SIGKILL_WAIT_TIMEOUT.
        # Existing ASHA post-kill/final-reap wait budget (including failed-start cleanup), not a
        # delay before killing or a global cleanup deadline. Cross-name ENV > CLI > JSON > defaults;
        # ASHA wins same-tier ties. Frozen cleanup snapshot; session reconstruction required.
        # Does not change signals, escalation order, scanner waits or deferred reap algorithms.
        # Values: number 0..threading.TIMEOUT_MAX (validated with the
        # ASHA.POST_SIGKILL_WAIT_TIMEOUT domain).
        # CLI: --process-force-kill-timeout | ENV: ASHA_PROCESS_FORCE_KILL_TIMEOUT
        "FORCE_KILL_TIMEOUT": 2.0,

        # [PROCESS.SCAN_WAIT_TIMEOUT] User-approved compatibility name for APP.SCANNER_PROC_WAIT_TIMEOUT.
        # Explicit values feed the existing scan-child termination AND post-kill waits, not joins.
        # Cross-name ENV > CLI > JSON; APP wins same-tier ties. With neither explicitly set,
        # effective default is canonical APP's 2 seconds. Retained 5 below is historical catalog
        # metadata, not an additional/default timer. Frozen scanner policy; new session required.
        # Values: number 0..threading.TIMEOUT_MAX (validated with the
        # APP.SCANNER_PROC_WAIT_TIMEOUT domain).
        # CLI: --process-scan-wait-timeout | ENV: ASHA_PROCESS_SCAN_WAIT_TIMEOUT
        "SCAN_WAIT_TIMEOUT": 5.0,
    },

    "HARDWARE_PROFILES": {
        # [HARDWARE_PROFILES.ENABLED] True discovers the machine's Wi-Fi (PCI) and USB Bluetooth
        # hardware through Linux sysfs, matches it against the profile definitions in
        # HARDWARE_PROFILES.CONFIG_PATH and applies the matching profile's settings BELOW the
        # user's own configuration: ENV > CLI > the user's JSON > the profile > registry defaults.
        # A missing profile file or no matching profile changes nothing; malformed or invalid
        # definitions are a configuration error. False (the default) performs no hardware
        # discovery and reads no profile file. This switch, HARDWARE_PROFILES.CONFIG_PATH and
        # the settings that locate configuration (APP.CONFIG_*, ENV.*) cannot be set by a profile.
        # Values: True / False; session restart required.
        # CLI: --hardware-profiles-enabled | ENV: ASHA_HARDWARE_PROFILES_ENABLED
        "ENABLED": False,

        # [HARDWARE_PROFILES.CONFIG_PATH] Profile definition file. Empty (the default) is
        # hardware_profiles.json in the directory of the application configuration file
        # (APP.CONFIG_PATH, normally ~/.config/asha_manager/). '~' expands to the user home; a
        # relative path is taken relative to that same directory, never the working directory.
        # With HARDWARE_PROFILES.ENABLED a missing file is created (with its parent directories)
        # as an inert {"profiles": {}}; an existing file is never overwritten.
        # Values: string path; session restart required.
        # CLI: --hardware-profiles-config-path | ENV: ASHA_HARDWARE_PROFILES_CONFIG_PATH
        "CONFIG_PATH": "",

        # [HARDWARE_PROFILES.CACHE_ENABLED] True (the default) keeps the discovered hardware
        # inventory (not the selected profile) in HARDWARE_PROFILES.CACHE_PATH and, at the next start,
        # re-validates it against the current sysfs (every entry's identifiers, class, driver binding
        # and interface relationships) instead of re-running the full discovery. Any difference,
        # an unsupported or malformed cache or a validation that cannot be completed causes fresh
        # discovery and a rewritten cache; a cache that cannot be read or written never prevents
        # startup. Only used when HARDWARE_PROFILES.ENABLED is true and at least one profile is
        # defined. False performs fresh discovery every time and neither reads nor writes the cache.
        # This switch and HARDWARE_PROFILES.CACHE_PATH cannot be set by a profile.
        # Values: True / False; session restart required.
        # CLI: --hardware-profiles-cache-enabled | ENV: ASHA_HARDWARE_PROFILES_CACHE_ENABLED
        "CACHE_ENABLED": True,

        # [HARDWARE_PROFILES.CACHE_PATH] Hardware inventory cache file. Empty (the default) is
        # hardware_inventory_cache.json in the directory of the application configuration file
        # (APP.CONFIG_PATH, normally ~/.config/asha_manager/). '~' expands to the user home; a
        # relative path is taken relative to that same directory, never the working directory.
        # Missing parent directories are created when the cache is written.
        # Values: string path; session restart required.
        # CLI: --hardware-profiles-cache-path | ENV: ASHA_HARDWARE_PROFILES_CACHE_PATH
        "CACHE_PATH": "",
    },
}
