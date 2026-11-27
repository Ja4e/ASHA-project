"""Actual unexpected reader-death path with mocked liveness and session cleanup."""
import threading
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import asha_monitor as module
from asha_manager.config.settings import AshaRestartSuppressionSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.core.events import AshaDied, AshaRestart, AshaCritical
from test_configuration_rewiring import config, bootstrap_settings
from test_asha_reader_profile import make
import test_gatt_trigger_session as fixture
from test_configuration_rewiring import force_fields

KEY='APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART'

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield

@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('partial',[False,True])
@pytest.mark.parametrize('active_restart',[False,True])
@pytest.mark.parametrize('restart_flag,reconnect',[(False,False),(True,False),(False,True),(True,True)])
def test_real_reader_death_cleanup_precedes_publication_gate_and_snapshot_isolated(enabled,partial,active_restart,restart_flag,reconnect):
    cfg,settings,owner=make({'APP':{KEY.split('.')[1]:enabled}})
    force_fields(settings, suppress_restart_during_partial=not enabled)
    cfg._loader._file_data['APP'][KEY.split('.')[1]]=not enabled
    owner._in_partial_restart=partial; owner._restarting=active_restart
    owner._restart_on_critical=restart_flag; owner._reconnect=reconnect
    owner._reader_thread=threading.current_thread()
    owner.runtime.asha_handle=(4242,Mock(),42,False)
    owner._kill_current_session=Mock()
    owner.event_bus=Mock()
    order=[]
    owner._kill_current_session.side_effect=lambda reason:order.append(('cleanup',reason))
    owner.event_bus.publish.side_effect=lambda event:order.append(('event',type(event)))
    with patch.object(module.os,'kill',side_effect=ProcessLookupError) as probe, patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        owner._read_output()
    probe.assert_called_once_with(4242,0)
    owner._kill_current_session.assert_called_once_with('process-death')
    expected=[('cleanup','process-death')]
    if not active_restart and not (enabled and partial):
        expected.append(('event',AshaDied))
        if restart_flag: expected.append(('event',AshaRestart))
        if reconnect: expected.append(('event',AshaCritical))
    assert order==expected
    assert owner._reader_thread is None  # finally cleanup still occurs

@pytest.mark.parametrize('bad',[None,0,1,'true','false'])
def test_invalid_direct_before_reader_event(bad):
    settings=bootstrap_settings('asha_monitor_settings',config())
    force_fields(settings, suppress_restart_during_partial=bad)
    with patch.object(fixture,'_monitor_settings',return_value=settings), patch.object(module.threading,'Event') as event:
        with pytest.raises(ValueError,match='SUPPRESS_RESTART_DURING_PARTIAL_RESTART'):
            fixture._make_monitor()
    event.assert_not_called()


def test_bad_source_preserves_failure_in_preflight_and_bootstrap():
    cfg=config({'APP':{KEY.split('.')[1]:'invalid'}})
    assert any(KEY in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): AshaRestartSuppressionSettings.capture(bootstrap_settings('asha_monitor_settings',cfg))


def test_precedence_overlay_frozen_default_and_classification():
    cfg=config({'APP':{KEY.split('.')[1]:False}},['--app-suppress-restart-during-partial-restart'])
    with patch.dict('os.environ',{'ASHA_'+KEY.replace('.','_'):'false'}): old=AshaRestartSuppressionSettings.from_config(cfg)
    assert old.suppress_restart_during_partial is False
    assert AshaRestartSuppressionSettings.from_config(cfg).suppress_restart_during_partial is True
    overlay=SessionConfig(cfg); overlay.set(KEY,False)
    assert AshaRestartSuppressionSettings.from_config(overlay).suppress_restart_during_partial is False
    assert old.suppress_restart_during_partial is False
    with pytest.raises(FrozenInstanceError): old.suppress_restart_during_partial=True
    assert AshaRestartSuppressionSettings.capture(SimpleNamespace()).suppress_restart_during_partial is True
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(KEY)=='session_restart'

