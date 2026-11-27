"""Actual startup reader with fake child, select, read and monotonic time."""
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.process import asha
from asha_manager.config.settings import AshaStartupReadinessSettings
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config,bootstrap_settings, force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield


def make(values):
    cfg=config({'ASHA':values}); settings=bootstrap_settings('process_settings',cfg)
    force_fields(settings, use_pty=False)
    owner=asha.AshaProcessManager(settings,Mock())
    owner.is_running=Mock(return_value=False); owner._auto_build=Mock(return_value=True)
    owner._get_target_path=Mock(return_value='/fake/asha'); owner.terminate=Mock()
    return cfg,settings,owner


def start(owner,chunks=(),dies=False):
    proc=Mock(pid=42); proc.stdout.fileno.return_value=17
    proc.poll.return_value=0 if dies else None
    now=[0.]; sleeps=[]; chunks=iter(chunks)
    def select(*args):
        now[0]+=args[3]
        return [17],[],[]
    def sleep(seconds): sleeps.append(seconds); now[0]+=seconds
    with ExitStack() as stack:
        stack.enter_context(patch.object(asha.subprocess,'Popen',return_value=proc))
        stack.enter_context(patch.object(asha.fcntl,'fcntl',return_value=0))
        stack.enter_context(patch.object(asha.time,'monotonic',side_effect=lambda:now[0]))
        stack.enter_context(patch.object(asha.time,'sleep',side_effect=sleep))
        poll=stack.enter_context(patch.object(asha.select,'select',side_effect=select))
        read=stack.enter_context(patch.object(asha.os,'read',side_effect=lambda *args:next(chunks,b'')))
        stack.enter_context(patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')))
        result=owner.start()
    return result,proc,now[0],sleeps,poll,read


def test_marker_spanning_chunks_and_nondefault_select_read_size_are_cached():
    cfg,settings,owner=make({'STARTUP_READY_MARKER':'CUSTOM READY','STARTUP_READY_TIMEOUT':.5,'SELECT_TIMEOUT':.07,'READ_BUF_SIZE':23})
    force_fields(settings, startup_ready_marker='mutated'); force_fields(settings, startup_ready_timeout=0)
    force_fields(settings, select_timeout=9); force_fields(settings, read_buf_size=99)
    cfg._loader._file_data['ASHA'].clear()
    result,proc,elapsed,sleeps,poll,read=start(owner,[b'CUSTOM ',b'READY'])
    assert result==(42,proc,17,False)
    assert elapsed==pytest.approx(.14) and sleeps==[]
    assert [c.args[3] for c in poll.call_args_list]==[.07,.07]
    assert [c.args for c in read.call_args_list]==[(17,23),(17,23)]
    owner.terminate.assert_not_called()

@pytest.mark.parametrize('duration,expected_polls',[(.15,2),(0,0),(-1,0)])
def test_marker_timeout_proceeds_without_confirmed_readiness_and_preserves_unclipped_select(duration,expected_polls):
    _,_,owner=make({'STARTUP_READY_MARKER':'missing','STARTUP_READY_TIMEOUT':duration,'SELECT_TIMEOUT':.1})
    result,proc,elapsed,sleeps,poll,read=start(owner)
    assert result==(42,proc,17,False) and sleeps==[]
    assert poll.call_count==expected_polls
    assert elapsed==pytest.approx(.1*expected_polls)  # .2 exceeds .15, existing behavior
    owner.logger.warning.assert_called_once()
    owner.terminate.assert_not_called()

@pytest.mark.parametrize('delay',[0,.27])
@pytest.mark.parametrize('dies',[False,True])
def test_empty_marker_uses_cached_fallback_delay_and_checks_child(delay,dies):
    _,settings,owner=make({'STARTUP_READY_MARKER':'','STARTUP_DELAY':delay})
    force_fields(settings, startup_delay=99); force_fields(settings, startup_ready_marker='mutated')
    result,proc,elapsed,sleeps,poll,read=start(owner,dies=dies)
    assert sleeps==[delay] and elapsed==delay
    poll.assert_not_called(); read.assert_not_called()
    assert (result is None)==dies
    assert owner.terminate.call_count==int(dies)


def test_marker_branch_child_death_keeps_failed_start_cleanup():
    _,_,owner=make({'STARTUP_READY_MARKER':'ready'})
    result,proc,_,_,poll,_=start(owner,dies=True)
    assert result is None
    owner.terminate.assert_called_once_with(42,proc,17,False)
    poll.assert_not_called()

@pytest.mark.parametrize('field,bad',[('startup_delay',-1),('startup_delay',True),
    ('startup_ready_marker',None),('startup_ready_timeout',float('nan')),
    ('select_timeout',-1),('select_timeout',float('inf')),
    ('read_buf_size',0),('read_buf_size',True),('read_buf_size',2.5)])
def test_invalid_direct_before_resources(field,bad):
    settings=bootstrap_settings('process_settings',config()); force_fields(settings, **{field: bad})
    with patch.object(asha.threading,'Lock') as lock:
        with pytest.raises(ValueError): asha.AshaProcessManager(settings,Mock())
    lock.assert_not_called()

@pytest.mark.parametrize('key,bad',[('STARTUP_DELAY','nan'),('STARTUP_READY_TIMEOUT','inf'),('SELECT_TIMEOUT',-1),('READ_BUF_SIZE',0)])
def test_source_preflight_and_bootstrap(key,bad):
    cfg=config({'ASHA':{key:bad}})
    assert any('ASHA.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): AshaStartupReadinessSettings.capture(bootstrap_settings('process_settings',cfg))

@pytest.mark.parametrize('name',list(AshaStartupReadinessSettings.CONFIG_KEYS))
def test_precedence_overlay_immutable_and_classification(name):
    key,hint=AshaStartupReadinessSettings.CONFIG_KEYS[name]
    json_value,cli_value,env_value,overlay_value=('json','cli','env','overlay') if hint is str else (4,3,2,1)
    cfg=config({'ASHA':{key.split('.')[1]:json_value}},['--'+key.lower().replace('.','-').replace('_','-')+'='+str(cli_value)])
    with patch.dict('os.environ',{'ASHA_'+key.replace('.','_'):str(env_value)}): old=AshaStartupReadinessSettings.from_config(cfg)
    assert getattr(old,name)==env_value
    assert getattr(AshaStartupReadinessSettings.from_config(cfg),name)==cli_value
    overlay=SessionConfig(cfg); overlay.set(key,overlay_value)
    assert getattr(AshaStartupReadinessSettings.from_config(overlay),name)==overlay_value
    assert getattr(old,name)==env_value
    with pytest.raises(FrozenInstanceError): setattr(old,name,overlay_value)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_historical_source_read_count_truncation_is_preserved():
    cfg=config({'ASHA':{'READ_BUF_SIZE':2.9}})
    assert not any('ASHA.READ_BUF_SIZE' in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    assert AshaStartupReadinessSettings.capture(bootstrap_settings('process_settings',cfg)).read_buf_size==2

