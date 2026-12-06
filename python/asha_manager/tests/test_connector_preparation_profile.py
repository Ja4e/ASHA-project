"""Real post-connect preparation phases; backend effects are mocks only."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.settings import ConnectorPreparationSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield


def tail(owner,role):
    owner._is_obsolete=Mock(return_value=False)
    owner.runtime.asha_started=True
    with patch.object(cm,'log_snapshot'), patch.object(ConfigResolver,'get',side_effect=AssertionError('late config read')):
        owner._run_post_connect_tail('AA','device',role)

@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('capability',['backend','pool','unsupported'])
def test_pair_gate_actual_backend_fallback_priority_and_source_isolation(enabled,capability):
    settings=_settings(pair_trust_all=enabled)
    owner=make_connector(settings); force_fields(settings, pair_trust_all=not enabled)
    direct=Mock(); pooled=Mock()
    owner.backend=SimpleNamespace()
    if capability=='backend': owner.backend.trust_and_pair=direct
    if capability!='unsupported': owner.backend.pool=SimpleNamespace(trust_and_pair=pooled)
    tail(owner,'secondary')
    assert direct.call_count==int(enabled and capability=='backend')
    assert pooled.call_count==int(enabled and capability=='pool')
    assert owner.logger.warning.call_count==int(enabled and capability=='unsupported')
    owner._connection_delay.start.assert_called_once()  # tail did not silently abort

@pytest.mark.parametrize('mode',['all','primary','none','custom','ALL',''])
@pytest.mark.parametrize('role',['primary','secondary'])
def test_actual_housekeeping_role_gate_is_case_sensitive_and_cached(mode,role):
    cfg=config({'BT':{'DISABLE_DISCOVERABLE_MODE':mode},'APP':{'PAIR_TRUST_ALL':False}})
    settings=bootstrap_settings('connector_settings',cfg)
    force_fields(settings, reconnect_secondary_enabled=False)
    owner=make_connector(settings)
    force_fields(settings, disable_discoverable_mode='mutated')
    cfg._loader._file_data['BT']['DISABLE_DISCOVERABLE_MODE']='mutated'
    housekeeping=Mock()
    owner.backend=SimpleNamespace(pool=SimpleNamespace(disable_discoverable_pairable=housekeeping))
    tail(owner,role)
    assert housekeeping.call_count==int(mode=='all' or mode=='primary' and role=='primary')
    owner._connection_delay.start.assert_called_once()


def test_no_pool_still_skips_housekeeping():
    owner=make_connector(_settings(pair_trust_all=False,disable_discoverable_mode='all'))
    owner.backend=SimpleNamespace()
    tail(owner,'secondary')
    owner._connection_delay.start.assert_called_once()

@pytest.mark.parametrize('guard',['shutdown','obsolete'])
def test_tail_guards_still_prevent_both_preparations(guard):
    owner=make_connector(_settings(pair_trust_all=True,disable_discoverable_mode='all'))
    owner._is_obsolete=Mock(return_value=guard=='obsolete')
    owner._shutdown_pending=guard=='shutdown'
    with patch.object(cm,'log_snapshot'):
        owner._run_post_connect_tail('AA','device','primary')
    owner.backend.trust_and_pair.assert_not_called()
    owner.backend.pool.disable_discoverable_pairable.assert_not_called()

@pytest.mark.parametrize('field,bad',[('pair_trust_all',None),('pair_trust_all',1),('pair_trust_all','false'),
    ('disable_discoverable_mode',None),('disable_discoverable_mode',True),('disable_discoverable_mode',1)])
def test_invalid_typed_before_resources(field,bad):
    with patch.object(cm.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError): make_connector(_settings(**{field:bad}))
    semaphore.assert_not_called()


def test_bad_boolean_source_preserves_invalid_conversion():
    cfg=config({'APP':{'PAIR_TRUST_ALL':'invalid'}})
    assert any('APP.PAIR_TRUST_ALL' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): ConnectorPreparationSettings.capture(bootstrap_settings('connector_settings',cfg))


def test_precedence_overlay_frozen_defaults_and_classification():
    cfg=config({'APP':{'PAIR_TRUST_ALL':False},'BT':{'DISABLE_DISCOVERABLE_MODE':'none'}},
        ['--app-pair-trust-all','--bt-disable-discoverable-mode=primary'])
    with patch.dict('os.environ',{'ASHA_APP_PAIR_TRUST_ALL':'false','ASHA_BT_DISABLE_DISCOVERABLE_MODE':'all'}):
        old=ConnectorPreparationSettings.from_config(cfg)
    assert (old.pair_trust_all,old.disable_discoverable_mode)==(False,'all')
    cli=ConnectorPreparationSettings.from_config(cfg)
    assert (cli.pair_trust_all,cli.disable_discoverable_mode)==(True,'primary')
    overlay=SessionConfig(cfg); overlay.set('APP.PAIR_TRUST_ALL',False); overlay.set('BT.DISABLE_DISCOVERABLE_MODE','none')
    fresh=ConnectorPreparationSettings.from_config(overlay)
    assert (fresh.pair_trust_all,fresh.disable_discoverable_mode)==(False,'none')
    assert old.disable_discoverable_mode=='all'
    with pytest.raises(FrozenInstanceError): old.pair_trust_all=True
    default=ConnectorPreparationSettings.capture(SimpleNamespace())
    assert default.pair_trust_all is True and default.disable_discoverable_mode=='all'
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key,_ in old.CONFIG_KEYS.values(): assert handler.classify(key)=='session_restart'

