# Package facade.

# Compatibility alias maps and the DEFAULTS-backed option catalog live in
# catalog.py so the argparse table and schema builder do not pay for the
# settings dataclasses below. Re-exported here (same objects, not
# copies) so existing `from .settings import ...` call sites keep working.
from ..catalog import (  # noqa: F401  (deliberate re-exports)
    CONFIG_COMPATIBILITY_KEYS,  # noqa: F401
    FILE_ALIASES,  # noqa: F401
    CLI_ALIASES,
    ConfigOption,  # noqa: F401
    configuration_options,  # noqa: F401
    configuration_source_keys,  # noqa: F401
)
from ..defaults import DEFAULTS  # noqa: F401  (facade re-export: part of the public surface)
from ._common import (  # noqa: F401  (facade re-export)
    ASHA_CONTROL_DEFAULT_AUDIO_STATUS_ID,
    ASHA_CONTROL_DEFAULT_CONTROL_ID,
    ASHA_CONTROL_OPCODE_START,
    ASHA_CONTROL_OPCODE_STOP,
    ConnectorDelaySettings,
    DBUS_REPLY_TIMEOUT_MAX,
    DeviceNameSettings,
    OperationRetryPolicy,
    PersistentTimingRecipe,
    _BLUETOOTH_UUID,
    _DBUS_INTERFACE_NAME,
    _DBUS_OBJECT_PATH,
    _ResolvedSettings,
    _check_argv,
    _check_dbus_bus_name,
    _check_dbus_interface_name,
    _check_dbus_object_path,
    _check_display_text,
    _check_path,
    _check_text_codec,
    _check_text_list,
    _freeze_lists,
    _platform_signal,
    _seconds_in,
    config_error_exit_code,
)
from .app import (  # noqa: F401  (facade re-export)
    ApplicationRuntimeSettings,
    AshaReaderSettings,
    AshaReadinessWatchdogSettings,
    AshaRestartSuppressionSettings,
    AsyncLoopSettings,
    BluetoothConnectorSettings,
    BluetoothManagerSettings,
    HardwareProfileSettings,
    ConnectionAttemptBudgetSettings,
    ConnectionCooldownSettings,
    ConnectionDiagnosticSettings,
    ConnectionDispatchSettings,
    ConnectionFailureRemovalSettings,
    ConnectionRetrySettings,
    ConnectionTimingSettings,
    ConnectionTraceSettings,
    ConnectionWorkerSettings,
    ConnectorPreparationSettings,
    DeviceCapacitySettings,
    DfuFilterSettings,
    HealthMonitorSettings,
    LatencyPersistenceSettings,
    SessionModeSettings,
    ThreadSettings,
    _WeakSettings,
)
from .lock import (  # noqa: F401  (facade re-export)
    GuiReopenSettings,
    LockFileModeSettings,
    LockLocationSettings,
    LockPersistenceSettings,
    LockSettings,
    LockStateSettings,
    StaleLockOwnerSettings,
)
from .audio import (  # noqa: F401  (facade re-export)
    AudioCleanupSettings,
    AudioSessionSettings,
    AudioSettings,
    AudioTimingSettings,
    AudioTopologySettings,
    PacketLossSettings,
    PactlProtocolSettings,
    PersistentProcessSettings,
    PersistentProcessTemplate,
    PersistentTextSettings,
)
from .gtk import (  # noqa: F401  (facade re-export)
    GtkSettings,
    ManualGattSettings,
    ManualGattTextSettings,
    NoDeviceStartupSettings,
)
from .connect import (  # noqa: F401  (facade re-export)
    ConnectionDelaySettings,
    ControllerSettings,
    DeviceRemovalSettings,
    ManualPairingSettings,
    ReconnectBackoffSettings,
    ReconnectOperationSettings,
    RetryPolicySettings,
    ScannerSettings,
)
from .dbus import (  # noqa: F401  (facade re-export)
    AdvertisementSettings,
    AgentRegistrationSettings,
    BluetoothObjectSettings,
    BluezProtocolSettings,
    DBusDiagnosticSettings,
    DBusDiscoverySettings,
    DBusErrorPolicySettings,
    DBusLifecycleSettings,
    DBusOperationSettings,
    DBusPairStateSettings,
    DBusPathCacheSettings,
)
from .bluetoothctl import (  # noqa: F401  (facade re-export)
    AutomaticVolumeDefaults,
    BluetoothCacheSettings,
    BluetoothCliAdapterSettings,
    BluetoothManagerCoreSettings,
    BluetoothctlCommandProfile,
    BluetoothctlConnectProfile,
    BluetoothctlDeviceCommandSettings,
    BluetoothctlHousekeepingSettings,
    BluetoothctlPoolPolicy,
    BluetoothctlPoolSettings,
    BluetoothctlTransactionTiming,
    BluetoothctlWriteProtocolSettings,
    ConnectionOutcomeSettings,
    ConnectionVerificationSettings,
    ConnectorAttemptSettings,
    GattManagerSettings,
    PairBeforeConnectSettings,
    ReconnectAttemptSettings,
    SecondaryReconnectSettings,
)
from .runtime import (  # noqa: F401  (facade re-export)
    CmdSettings,
    DBusTraceSettings,
    DeviceListEnvironmentSettings,
    DiscoveryRegexSettings,
    EnvironmentNamespaceSettings,
    HelperTextSettings,
    LockHandoffSettings,
    LogColorSettings,
    LogSetupSettings,
    StartupSettings,
    ThreadRoleSettings,
)
from .asha import (  # noqa: F401  (facade re-export)
    AshaCapabilitySettings,
    AshaCleanupTimingSettings,
    AshaControlSettings,
    AshaLaunchCommandSettings,
    resolve_sink_volume,
    startup_volume_from_hex,
    AshaMonitorSettings,
    AshaParserSettings,
    AshaRecoveryEventSettings,
    AshaSinkSourceSettings,
    AshaStartupReadinessSettings,
    AshaTerminationSignalSettings,
    BuildCommandSettings,
    ConnectionMonitorSettings,
    ExistingSinkCleanupSettings,
    ForwardingHoldSettings,
    ProcessSettings,
    RAW_MIRROR_DECODE_ERRORS,
)



































































































































































































































































































