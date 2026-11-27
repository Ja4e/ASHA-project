"""Failure cooldown consumers with fake clocks and no wire commands."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as module
from asha_manager.config.settings import ConnectionCooldownSettings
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


def test_duration_threshold_casefold_and_success_clear_use_captured_profile():
    settings = _settings(connect_failure_cooldown=7, connect_failure_cooldown_threshold=2)
    owner = make_connector(settings)
    force_fields(settings, connect_failure_cooldown=99); force_fields(settings, connect_failure_cooldown_threshold=99)
    with patch.object(module.time,'monotonic',return_value=100), patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        owner._record_connect_failure('AA')
        assert owner.connect_failure_cooldown_remaining('aa') == 0
        owner._record_connect_failure('aa')
        assert owner.connect_failure_cooldown_remaining('AA') == 7
    with patch.object(module.time,'monotonic',return_value=104):
        assert owner.connect_failure_cooldown_remaining('AA') == 3
    with patch.object(module.time,'monotonic',return_value=108):
        assert owner.connect_failure_cooldown_remaining('AA') == 0
        assert owner._connect_failure_count('aa') == 2  # expiry does not erase history
        owner._record_connect_failure('AA')
        assert owner.connect_failure_cooldown_remaining('aa') == 7
    owner._clear_connect_failures('AA')
    assert owner._connect_failure_count('aa') == 0 and owner.connect_failure_cooldown_remaining('aa') == 0


def test_history_capacity_preserves_existing_key_then_clears_all_on_new_key():
    cfg = config({'APP':{'CONNECT_FAILURE_COOLDOWN':5,'CONNECT_FAILURE_HISTORY_MAX':10}})
    settings = bootstrap_settings('connector_settings',cfg); owner = make_connector(settings)
    force_fields(settings, connect_failure_history_max=99)
    for i in range(10): owner._record_connect_failure('mac'+str(i))
    assert len(owner._failure_counts) == len(owner._failure_last_ts) == 10
    owner._record_connect_failure('MAC0')
    assert len(owner._failure_counts) == 10 and owner._connect_failure_count('mac0') == 2
    owner._record_connect_failure('new')
    assert owner._failure_counts == {'new':1}
    assert set(owner._failure_last_ts) == {'new'}

@pytest.mark.parametrize('cooldown',[0,-1,'-2.5'])
def test_disabled_direct_cooldown_records_nothing(cooldown):
    owner = make_connector(_settings(connect_failure_cooldown=cooldown))
    owner._record_connect_failure('AA')
    assert owner.connect_failure_cooldown_remaining('AA') == 0
    assert not owner._failure_counts and not owner._failure_last_ts


def test_intentional_direct_and_configured_defaults_remain_distinct():
    assert ConnectionCooldownSettings.capture(SimpleNamespace()).connect_failure_cooldown == 0
    assert ConnectionCooldownSettings.from_config(config()).connect_failure_cooldown == 30
    assert make_connector(_settings())._connect_failure_cooldown == 0
    assert ConnectionCooldownSettings(connect_failure_history_max=1).connect_failure_history_max == 1

@pytest.mark.parametrize('field,bad',[
    ('connect_failure_cooldown',True),('connect_failure_cooldown',float('nan')),
    ('connect_failure_cooldown',float('inf')),('connect_failure_cooldown',None),
    ('connect_failure_cooldown_threshold',0),('connect_failure_cooldown_threshold',1.5),
    ('connect_failure_cooldown_threshold',True),('connect_failure_history_max',0),
    ('connect_failure_history_max',2.5),('connect_failure_history_max',100001)])
def test_invalid_direct_before_synchronization(field,bad):
    settings = _settings(**{field:bad})
    with patch.object(module.threading,'Semaphore') as semaphore:
        with pytest.raises(ValueError): make_connector(settings)
    semaphore.assert_not_called()

@pytest.mark.parametrize('key,bad',[('CONNECT_FAILURE_COOLDOWN','nan'),('CONNECT_FAILURE_COOLDOWN_THRESHOLD',2.5),
    ('CONNECT_FAILURE_HISTORY_MAX',10.5),('CONNECT_FAILURE_HISTORY_MAX',9)])
def test_source_domains_preflight(key,bad):
    cfg = config({'APP':{key:bad}})
    assert any('APP.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))


def test_precedence_overlay_and_classification():
    cfg = config({'APP':{'CONNECT_FAILURE_COOLDOWN':6}},['--app-connect-failure-cooldown=5'])
    with patch.dict('os.environ',{'ASHA_APP_CONNECT_FAILURE_COOLDOWN':'4'}): old = ConnectionCooldownSettings.from_config(cfg)
    assert old.connect_failure_cooldown == 4
    assert ConnectionCooldownSettings.from_config(cfg).connect_failure_cooldown == 5
    overlay = SessionConfig(cfg); overlay.set('APP.CONNECT_FAILURE_COOLDOWN',3)
    assert ConnectionCooldownSettings.from_config(overlay).connect_failure_cooldown == 3
    assert old.connect_failure_cooldown == 4
    with pytest.raises(FrozenInstanceError): old.connect_failure_cooldown = 2
    handler = ConfigChangeHandler(Mock(),Mock(),Mock())
    for key,_ in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

