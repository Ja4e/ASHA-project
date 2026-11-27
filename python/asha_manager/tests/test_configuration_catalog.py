"""All registered settings have a CLI path with the documented precedence."""
import json
from unittest.mock import patch
import pytest
from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from asha_manager.config.settings import configuration_options, configuration_source_keys

OPTIONS = list(configuration_options())

def nested(key, value):
    result = {}
    branch = result
    parts = key.split('.')
    for part in parts[:-1]:
        branch = branch.setdefault(part, {})
    branch[parts[-1]] = value
    return result


def alternatives(default):
    if isinstance(default, bool): return True, False, True
    if isinstance(default, int): return 12, 0, 14
    if isinstance(default, float): return 12.5, 0.0, 14.5
    if isinstance(default, list): return ['file'], [], ['env', 'a,b']
    if isinstance(default, dict): return {'file':'one'}, {}, {'env':'two'}
    return 'file-value', '', 'env-value'


@pytest.mark.parametrize('option', OPTIONS, ids=lambda o:o.key)
def test_every_setting_cli_and_precedence(option):
    parser = build_cli_parser()
    file_value, cli_value, env_value = alternatives(option.default)
    if option.key in ('ENV.PRI_O_KEY', 'ENV.SEC_O_KEY'):
        # These names now validate at loader construction; exercise distinct
        # valid values here, with rejected empty names covered in their suite.
        file_value, cli_value, env_value = 'FILE_NAMES', 'CLI_NAMES', 'ENV_NAMES'
    action = parser._option_string_actions[option.cli_flag]
    if action.choices:
        file_value, cli_value, env_value = action.choices[0], action.choices[-1], action.choices[0]
    if isinstance(option.default, bool):
        flag = option.cli_flag if cli_value else '--no-' + option.cli_flag[2:]
        argv = [flag]
    else:
        value = json.dumps(cli_value) if isinstance(cli_value, (dict,list)) else str(cli_value)
        argv = [option.cli_flag + '=' + value]
    args = vars(parser.parse_args(argv))
    with patch.dict('os.environ', {}, clear=True):
        config = ConfigResolver(ConfigLoader(args, file_data=nested(option.key,file_value)), DEFAULTS)
        assert config.get(option.key, type(option.default)) == cli_value
        empty = ConfigResolver(ConfigLoader(vars(parser.parse_args([])), file_data=nested(option.key,file_value)), DEFAULTS)
        assert empty.get(option.key, type(option.default)) == file_value
        base = ConfigResolver(ConfigLoader(vars(parser.parse_args([]))), DEFAULTS)
        canonical = configuration_source_keys(option.key)[0]
        expected_default = DEFAULTS
        for part in canonical.split('.'):
            expected_default = expected_default[part]
        assert base.get(option.key, type(option.default)) == expected_default
        raw_env = json.dumps(env_value) if isinstance(env_value,(dict,list,bool)) else str(env_value)
        with patch.dict('os.environ', {option.env_name:raw_env}):
            env_config = ConfigResolver(ConfigLoader(args, file_data=nested(option.key,file_value)), DEFAULTS)
            assert env_config.get(option.key, type(option.default)) == env_value
            # Namespace selection is construction-cached, unlike ordinary raw
            # resolver reads. Verify both the old snapshot and fresh resolution.
            assert config.get(option.key, type(option.default)) == (
                cli_value if option.key in ('ENV.PREFIX', 'ENV.PRI_O_KEY', 'ENV.SEC_O_KEY') else env_value)


def test_legacy_and_canonical_aliases_share_destination_last_cli_wins():
    parser = build_cli_parser()
    with patch.dict('os.environ', {}, clear=True):
        for argv, expected in [(['--lat1','50','--audio-lat1','60'],60),
                               (['--audio-lat1','60','--lat1','50'],50)]:
            config=ConfigResolver(ConfigLoader(vars(parser.parse_args(argv))), DEFAULTS)
            assert config.get('AUDIO.LAT1',int)==expected
            assert config.get('AUDIO.LAT1',int,cli_key='lat1')==expected


def test_false_env_beats_true_cli_even_for_gtk_alias():
    parser=build_cli_parser()
    config=ConfigResolver(ConfigLoader(vars(parser.parse_args(['--gtk-ui']))),DEFAULTS)
    with patch.dict('os.environ',{'ASHA_GTK_ENABLED':'false'},clear=True):
        assert config.get('GTK.ENABLED',bool) is False


def test_nested_gatt_file_alias_shared_by_gui_and_automatic_consumers():
    from asha_manager.app.wiring import _gatt_get
    file_data={'GATT': {'Volume': {'Value':'0xD0'},'VOLUME_VALUE':'0xE0'}}
    with patch.dict('os.environ',{},clear=True):
        resolver=ConfigResolver(ConfigLoader({},file_data=file_data),DEFAULTS)
        assert resolver.get('GATT.VOLUME_VALUE',str)=='0xD0'
        assert _gatt_get(resolver,'GATT.Volume.Value','GATT.VOLUME_VALUE',str,'0xff',
                         'ASHA_GATT_VOLUME_VALUE','gatt_volume_value')=='0xD0'
        resolver=ConfigResolver(ConfigLoader({'gatt_volume_value':'0xC0'},file_data=file_data),DEFAULTS)
        assert resolver.get('GATT.VOLUME_VALUE',str)=='0xC0'
        with patch.dict('os.environ',{'ASHA_GATT_VOLUME_VALUE':'0xB0'}):
            assert resolver.get('GATT.VOLUME_VALUE',str)=='0xB0'


def test_all_literal_config_reads_have_registered_defaults():
    import ast
    from pathlib import Path
    root=Path(__file__).resolve().parents[1]
    registered={o.key for o in OPTIONS}
    missing=[]
    for path in root.rglob('*.py'):
        if 'tests' in path.parts:continue
        for node in ast.walk(ast.parse(path.read_text())):
            if not (isinstance(node,ast.Call) and isinstance(node.func,ast.Attribute)
                    and node.func.attr in ('get','get_cv','get_raw') and node.args):continue
            key=node.args[0]
            if (isinstance(key,ast.Constant) and isinstance(key.value,str)
                    and '.' in key.value and key.value.split('.')[0] in DEFAULTS
                    and key.value not in registered):
                missing.append((str(path.relative_to(root)),node.lineno,key.value))
    assert missing==[]


def test_typed_settings_use_cli_and_env_not_constructor_literals():
    from asha_manager.config.settings import ManualGattSettings, DBusOperationSettings, StartupSettings, ManualPairingSettings
    args=vars(build_cli_parser().parse_args([
        '--gtk-gatt-frequency-int','2','--dbus-agent-wire-timeout','0.7',
        '--startup-command-timeout','9','--manual-pair-initial-delay','0']))
    config=ConfigResolver(ConfigLoader(args),DEFAULTS)
    with patch.dict('os.environ',{},clear=True):
        assert ManualGattSettings.from_config(config).frequency_int==2
        assert DBusOperationSettings.from_config(config).agent_wire_timeout==.7
        assert StartupSettings.from_config(config).command_timeout==9
        assert ManualPairingSettings.from_config(config).initial_delay==0
        with patch.dict('os.environ',{'ASHA_STARTUP_COMMAND_TIMEOUT':'11'}):
            assert StartupSettings.from_config(config).command_timeout==11


@pytest.mark.parametrize('value',['nan','inf','-inf','-1','random:1,2'])
def test_new_operation_budgets_reject_invalid_values(value):
    from asha_manager.config.schema import CONFIG_SCHEMA
    from asha_manager.config.loader import ConfigValidator
    config=ConfigResolver(ConfigLoader({},file_data={'STARTUP':{'COMMAND_TIMEOUT':value}}),DEFAULTS)
    with patch.dict('os.environ',{},clear=True):
        assert any('STARTUP.COMMAND_TIMEOUT' in e for e in ConfigValidator.validate(config,CONFIG_SCHEMA))


def test_startup_timeout_reaches_subprocess_without_changing_privilege_command():
    from asha_manager.bluetooth.startup import _run_setup
    from asha_manager.config.settings import StartupSettings
    command=['systemctl','is-active','bluetooth.service']
    with patch('asha_manager.bluetooth.startup.subprocess.run') as run:
        _run_setup(command,settings=StartupSettings(command_timeout=7.5))
    assert run.call_args.args[0]==command
    assert run.call_args.kwargs['timeout']==7.5


def test_help_renders_defaults_with_percent_templates():
    text=build_cli_parser().format_help()
    assert '--gatt-volume-value' in text
    assert 'ASHA_LOG_FORMAT' in text


def test_list_canonical_and_append_alias_can_be_combined():
    parser=build_cli_parser()
    args=parser.parse_args(['--app-primary-devices','["one"]','--primary-device','two'])
    assert args.primary_devices==['one','two']
    args=parser.parse_args(['--primary-device','one','--app-primary-devices','[]'])
    assert args.primary_devices==[]


def test_explicit_zero_spacing_survives_settings_to_gui():
    from unittest.mock import Mock
    from test_lifecycle import _make_gtk_settings
    from asha_manager.gui.gtk_manager import GtkUIManager
    from asha_manager.config.session_config import SessionConfig
    from asha_manager.core.event_bus import EventBus
    from asha_manager.core.state import RuntimeState
    config=SessionConfig(ConfigResolver(ConfigLoader({}),DEFAULTS))
    ui=GtkUIManager(config,Mock(),RuntimeState(),Mock(),EventBus(),Mock(),
                    settings=_make_gtk_settings(layout_spacing=0))
    assert ui._layout_spacing==0
    ui.destroy()


def test_configuration_catalog_has_no_duplicate_cli_flags_or_destinations():
    flags=[o.cli_flag for o in OPTIONS]
    destinations=[o.cli_dest for o in OPTIONS]
    assert len(set(flags))==len(flags)
    assert len(set(destinations))==len(destinations)


@pytest.mark.parametrize('override,expected',[(None,4),('7',7)])
def test_preflight_failure_preserves_default_exit_code_and_honors_override(override,expected):
    from asha_manager.app.wiring import Bootstrap
    from asha_manager.bluetooth.startup import BluetoothStartupError
    # Supply a target so this test reaches OS preparation rather than the
    # approved headless/no-target early exit. Keep its exit-code assertions.
    env={'ASHA_DBUS_AGENT':'true','ASHA_APP_PRIMARY_DEVICES':'Test Aid'}
    if override is not None:env['ASHA_APP_EXIT_CODE_CONFIG_ERROR']=override
    args=build_cli_parser().parse_args(['--enable-bluetooth'])
    with patch.dict('os.environ',env,clear=True), \
         patch('asha_manager.app.wiring.os.path.isfile',return_value=False), \
         patch('asha_manager.bluetooth.startup.prepare_bluetooth_os',side_effect=BluetoothStartupError('test failure')):
        with pytest.raises(SystemExit) as error:
            Bootstrap.create(args)
    assert error.value.code==expected

