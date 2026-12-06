"""Audio/post-connect capacities and readiness counts with inert collaborators."""
from contextlib import ExitStack
from types import SimpleNamespace
from unittest.mock import Mock, patch, call
import pytest
from asha_manager.bluetooth import manager as module, scanner, connector
from asha_manager.config.settings import ConnectionWorkerSettings
from asha_manager.config.loader import ConfigValidator, ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield


def make(values):
    cfg = config({'APP': values})
    settings = bootstrap_settings('bt_manager_settings', cfg)
    context = SimpleNamespace(logger=Mock(), runtime=Mock(), event_bus=Mock(), mode_override=None, config=cfg)
    with ExitStack() as stack:
        for name in ('GattManager','AshaMonitor','ConnectionMonitor'):
            stack.enter_context(patch.object(module,name))
        pools = stack.enter_context(patch.object(module,'ThreadPoolExecutor',side_effect=lambda **kw: Mock()))
        stack.enter_context(patch.object(scanner,'ThreadPoolExecutor'))
        owner = module.BluetoothManager(context,Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),settings,Mock(),
            scanner_settings=bootstrap_settings('scanner_settings',cfg),
            connector_settings=bootstrap_settings('connector_settings',cfg))
    return cfg,settings,owner,pools

@pytest.mark.parametrize('audio,tail', [(2,3),(4,7)])
def test_manager_executor_arguments_and_connector_shared_ownership(audio,tail):
    cfg,settings,owner,pools = make({'AUDIO_START_POOL_SIZE':audio,'POST_CONNECT_POOL_SIZE':tail})
    assert pools.call_args_list == [call(max_workers=audio,thread_name_prefix='audio-start'),
                                   call(max_workers=tail,thread_name_prefix='post-connect')]
    assert owner.connector._post_connect_executor is owner._post_connect_executor
    assert not owner.connector._owns_post_connect_executor
    force_fields(settings, audio_start_pool_size=99); force_fields(settings, post_connect_pool_size=99)
    owner.connector._audio_start_submitter()
    owner._audio_start_executor.submit.assert_called_once_with(owner._maybe_start_audio)
    assert owner._audio_start_pool_size == audio and owner._post_connect_pool_size == tail

@pytest.mark.parametrize('workers', [2,6])
def test_direct_connector_fallback_pool_and_shutdown_ownership(workers):
    settings = _settings(post_connect_pool_size=workers)
    with patch.object(connector,'ThreadPoolExecutor') as pool:
        owner = make_connector(settings)
        force_fields(settings, post_connect_pool_size=99)
        pool.assert_called_once_with(max_workers=workers,thread_name_prefix='post-connect')
        assert owner._owns_post_connect_executor
        owner.close()
        pool.return_value.shutdown.assert_called_once_with(wait=False,cancel_futures=True)

@pytest.mark.parametrize('minimum,counts,expected', [
    ((2,3),(1,3),False), ((2,3),(2,2),False), ((2,3),(2,3),True),
    ((2,3),(3,4),True), ((0,0),(0,0),True), ((0,2),(0,2),True), ((2,0),(2,0),True)])
@pytest.mark.parametrize('already_running',[False,True])
def test_real_readiness_gate_uses_captured_thresholds(minimum,counts,expected,already_running):
    cfg,settings,owner,_ = make({'AUDIO_START_MIN_PRIMARY':minimum[0],'AUDIO_START_MIN_SECONDARY':minimum[1]})
    force_fields(settings, audio_start_min_primary=99); force_fields(settings, audio_start_min_secondary=99)
    owner.device_manager.primary_count.return_value = counts[0]
    owner.device_manager.secondary_count.return_value = counts[1]
    owner.audio_combiner.is_running.return_value = already_running
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')): owner._maybe_start_audio()
    assert owner.audio_combiner.start.call_count == int(expected and not already_running)

@pytest.mark.parametrize('key,bad', [('AUDIO_START_POOL_SIZE',0),('AUDIO_START_POOL_SIZE',33),
    ('POST_CONNECT_POOL_SIZE',0),('POST_CONNECT_POOL_SIZE',65),
    ('AUDIO_START_MIN_PRIMARY',-1),('AUDIO_START_MIN_SECONDARY',-1),
    ('AUDIO_START_POOL_SIZE',2.5),('POST_CONNECT_POOL_SIZE',2.5),
    ('AUDIO_START_MIN_PRIMARY',1.5),('AUDIO_START_MIN_SECONDARY',1.5)])
def test_source_domains_rejected_preflight_and_capture(key,bad):
    cfg = config({'APP':{key:bad}})
    assert any('APP.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectionWorkerSettings.capture(bootstrap_settings('bt_manager_settings',cfg))

@pytest.mark.parametrize('field',['audio_start_pool_size','post_connect_pool_size','audio_start_min_primary','audio_start_min_secondary'])
def test_bad_direct_count_before_manager_resources(field):
    settings = bootstrap_settings('bt_manager_settings',config()); force_fields(settings, **{field: True})
    with patch.object(module,'ThreadPoolExecutor') as pools, patch.object(module,'GattManager') as gatt:
        with pytest.raises(ValueError):
            module.BluetoothManager(SimpleNamespace(logger=Mock()),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),settings,Mock())
    pools.assert_not_called(); gatt.assert_not_called()


def test_precedence_overlay_and_session_restart():
    cfg = config({'APP':{'AUDIO_START_MIN_PRIMARY':2}},['--app-audio-start-min-primary=3'])
    with patch.dict('os.environ',{'ASHA_APP_AUDIO_START_MIN_PRIMARY':'4'}): old = ConnectionWorkerSettings.from_config(cfg)
    assert old.audio_start_min_primary == 4
    assert ConnectionWorkerSettings.from_config(cfg).audio_start_min_primary == 3
    overlay = SessionConfig(cfg); overlay.set('APP.AUDIO_START_MIN_PRIMARY',5)
    assert ConnectionWorkerSettings.from_config(overlay).audio_start_min_primary == 5
    assert old.audio_start_min_primary == 4
    handler = ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in ('APP.AUDIO_START_POOL_SIZE','APP.POST_CONNECT_POOL_SIZE','APP.AUDIO_START_MIN_PRIMARY','APP.AUDIO_START_MIN_SECONDARY'):
        assert handler.classify(key) == 'session_restart'

