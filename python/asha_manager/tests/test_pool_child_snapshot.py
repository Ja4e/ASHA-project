"""Pool-lifetime source capture with per-child sampling, no native commands."""
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from unittest.mock import Mock,patch
import pytest
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.settings import PersistentProcessTemplate
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.bluetooth.bluetoothctl import pool as pool_module
from asha_manager.process import persistent as pp
from test_configuration_rewiring import config,bootstrap_settings
from test_persistent_profiles import Wire
from test_configuration_rewiring import force_fields

BASE=dict(DRAIN_TIMEOUT=.04,SELECT_TIMEOUT=.02,READ_TIMEOUT=.1,SEND_SLEEP=0.,
          TERMINATE_WAIT=.03,PRE_SEND_DRAIN=0.)
@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield

def make(values=None,argv=None,agent=True):
    cfg=config({'PP':dict(BASE,**(values or {})), 'BTP':{'BLUETOOTHCTL_CMD':argv or ['fake-bt','--plain']},'DBUS':{'AGENT':agent}})
    settings=bootstrap_settings('pool_settings',cfg)
    pool=pool_module.BluetoothctlPool(settings,cfg,Mock())
    return cfg,settings,pool

@pytest.mark.parametrize('key,value',[
    ('BUF_SIZE',4096),('CLOSE_FDS',False),('DRAIN_TIMEOUT',.07),('SELECT_TIMEOUT',.03),
    ('READ_TIMEOUT',.17),('SEND_SLEEP',.08),('TERMINATE_WAIT',.11),('MAX_LINES',2),
    ('DRAIN_MAX_LINES',3),('PRE_SEND_DRAIN',.05),('READ_BUF_SIZE',7),
    ('ENCODING','ascii'),('DECODE_ERRORS','ignore'),('RESPONSE_DELIMITER','\r\n'),('COMMAND_TERMINATOR','\r\n')])
def test_every_pp_key_survives_mutation_replacement_and_partial_restart(key,value):
    cfg,settings,pool=make({key:value})
    cfg._loader._file_data['PP'][key]='invalid-after-capture'
    force_fields(settings, bluetoothctl_cmd=settings.bluetoothctl_cmd + ('--mutated',))  # frozen carrier: tuple replacement
    with patch.dict('os.environ',{'ASHA_PP_'+key:'invalid-too'}),patch.object(ConfigResolver,'get',side_effect=AssertionError('operational lookup')),patch.object(ConfigResolver,'get_cv',side_effect=AssertionError('operational wrapper lookup')),patch.object(pool_module,'PersistentProcess',side_effect=lambda *a,**k:Mock()) as spawn:
        pool._pop()  # empty checkout
        assert not pool.execute('AA:BB:CC:DD:EE:FF','1234','ff')  # echo replacement; fail safely
        pool.start()
        pool.close_all(permanent=False)
        pool.start()
    assert spawn.call_count==8  # checkout + echo + two fills of three
    for call in spawn.call_args_list:
        assert call.args[:2]==(['fake-bt','--plain'],None)
        snapshot=call.kwargs['settings']
        owner=snapshot.text if key in ('ENCODING','DECODE_ERRORS','RESPONSE_DELIMITER','COMMAND_TERMINATOR') else snapshot
        assert getattr(owner,key.lower())==value
        assert call.kwargs['stop_event'] is pool._stop_event


def test_real_replacement_child_launch_io_and_cleanup_use_captured_profile():
    values=dict(ENCODING='latin1',DECODE_ERRORS='strict',RESPONSE_DELIMITER='\r\n',
                COMMAND_TERMINATOR='\r\n',READ_BUF_SIZE=1,BUF_SIZE=4096,CLOSE_FDS=False,
                MAX_LINES=1,DRAIN_MAX_LINES=1,SEND_SLEEP=.06,TERMINATE_WAIT=.09)
    cfg,settings,pool=make(values)
    cfg._loader._file_data['PP'].update(ENCODING='utf-8',READ_BUF_SIZE=2048)
    force_fields(settings, bluetoothctl_cmd=('changed',))  # frozen carrier: tuple replacement
    wire=Wire();child=Mock();child.stdout.fileno.return_value=123
    with ExitStack() as stack:
        launch=stack.enter_context(patch.object(pp.subprocess,'Popen',return_value=child))
        stack.enter_context(patch.object(pp.fcntl,'fcntl',return_value=0))
        stack.enter_context(patch.object(pp.select,'select',side_effect=wire.select))
        stack.enter_context(patch.object(pp.os,'read',side_effect=wire.read))
        stack.enter_context(patch.object(pp.time,'monotonic',side_effect=wire.monotonic))
        stack.enter_context(patch.object(pp.time,'sleep',side_effect=wire.sleep))
        stack.enter_context(patch.object(ConfigResolver,'get',side_effect=AssertionError('late config')))
        stack.enter_context(patch.object(ConfigResolver,'get_cv',side_effect=AssertionError('late wrapper')))
        proc=pool._pop()  # Actual PersistentProcess, not a mocked factory
        child.stdin.write.side_effect=lambda command:wire.pending.append(b'caf\xe9\r\nsecond\r\n')
        assert proc.send('status',wait_for='café')=='café\r\n'
        child.stdin.write.assert_called_once_with('status\r\n')
        assert set(wire.read_sizes)=={1}
        assert wire.sleeps==[.06]
        assert max(wire.select_waits)<=.02
        proc.close()
        assert child.wait.call_args.kwargs['timeout']==.09
    assert launch.call_args.args==(['fake-bt','--plain'],)
    assert launch.call_args.kwargs['encoding']=='iso8859-1'
    assert launch.call_args.kwargs['bufsize']==4096
    assert launch.call_args.kwargs['close_fds'] is False


@pytest.mark.parametrize('raw,method,results',[
    ('random:1,3','randint',[1,3]),('random:0.1,0.3','uniform',[.1,.3]),
    ('random:[0.1,0.3]','choice',[.1,.3])])
def test_random_distribution_and_per_child_sampling_are_preserved(raw,method,results):
    cfg,_,pool=make({'SEND_SLEEP':raw})
    with patch('asha_manager.config.loader.random.'+method,side_effect=results) as draw:
        assert PersistentProcessTemplate.from_config(cfg)==pool._child_template
        draw.assert_not_called()  # template capture never samples
        cfg._loader._file_data['PP']['SEND_SLEEP']='static:9'
        with patch.object(pool_module,'PersistentProcess') as spawn:
            pool._pop();pool._pop()
        assert [c.kwargs['settings'].send_sleep for c in spawn.call_args_list]==results
        assert draw.call_count==2
        if method=='choice':assert draw.call_args.args==((.1,.3),)
        else:assert draw.call_args.args==((1,3) if method=='randint' else (.1,.3))


def test_mutable_configvalue_choices_cannot_change_recipe_or_next_child():
    cfg=config({'PP':dict(BASE,SEND_SLEEP='random:[0.1,0.3]')})
    original=ConfigResolver.get_cv;seen={}
    def capture(self,key,**kwargs):
        value=original(self,key,**kwargs);seen[key]=value;return value
    with patch.object(ConfigResolver,'get_cv',capture):template=PersistentProcessTemplate.from_config(cfg)
    seen['PP.SEND_SLEEP'].rand_choices[:]=[9]
    with patch('asha_manager.config.loader.random.choice',side_effect=lambda choices:choices[-1]):
        assert template.sample().send_sleep==.3
    with pytest.raises(FrozenInstanceError):template.timings=()
    recipe=dict(template.timings)['send_sleep']
    assert recipe.rand_choices==(.1,.3)
    with pytest.raises(FrozenInstanceError):recipe.rand_choices=(9,)


def test_prefill_and_returncode_argv_are_copied_and_never_reread():
    with patch.object(pool_module,'PersistentProcess') as spawn:
        cfg,settings,pool=make(agent=False)
        assert spawn.call_count==0          # construction no longer spawns
        pool.start()
    assert spawn.call_count==3
    cfg._loader._file_data['BTP']['BLUETOOTHCTL_CMD']=['changed']
    force_fields(settings, bluetoothctl_cmd=settings.bluetoothctl_cmd + ('--changed',))  # frozen carrier: tuple replacement
    child=Mock();child.communicate.return_value=('','');child.returncode=0
    with patch.object(pool_module.subprocess,'Popen',return_value=child) as launch:
        assert pool._execute_returncode('AA:BB:CC:DD:EE:FF','1234','ff')
        assert launch.call_args.args==(['fake-bt','--plain'],)
        launch.call_args.args[0].append('--mutated-call-argv')
        assert pool._execute_returncode('AA:BB:CC:DD:EE:FF','1234','ff')
        assert launch.call_args.args==(['fake-bt','--plain'],)


@pytest.mark.parametrize('key,value',[
    ('SELECT_TIMEOUT','random:[0.02,11]'),('SEND_SLEEP','random:2,1'),
    ('TERMINATE_WAIT','random:[]'),('READ_BUF_SIZE',0),('ENCODING','utf-16'),
    ('MAX_LINES',1.5),('CLOSE_FDS','bad'),('PRE_SEND_DRAIN',float('nan'))])
def test_invalid_pending_source_fails_before_pool_lock_or_child(key,value):
    cfg=config({'PP':{key:value},'DBUS':{'AGENT':False}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('pool_settings',cfg)
    with patch.object(pool_module.threading,'Lock') as lock,patch.object(pool_module,'PersistentProcess') as child:
        with pytest.raises((ValueError,TypeError)):pool_module.BluetoothctlPool(settings,cfg,Mock())
        lock.assert_not_called();child.assert_not_called()


@pytest.mark.parametrize('argv',[[],[''],['fake','\0'],['fake',7],'fake'])
def test_invalid_pool_argv_fails_before_resources(argv):
    cfg,settings,_=make();force_fields(settings, bluetoothctl_cmd=argv)
    with patch.object(pool_module.threading,'Lock') as lock,patch.object(pool_module,'PersistentProcess') as child:
        with pytest.raises(ValueError):pool_module.BluetoothctlPool(settings,cfg,Mock())
        lock.assert_not_called();child.assert_not_called()


def test_preflight_no_sampling_and_session_reconstruction():
    cfg=config({'PP':dict(BASE,SEND_SLEEP='random:[0.1,0.3]')})
    with patch('asha_manager.config.loader.random.choice',side_effect=AssertionError('validation sampled')):
        assert not ConfigValidator.validate(cfg,CONFIG_SCHEMA)
        original=PersistentProcessTemplate.from_config(cfg)
    session=SessionConfig(cfg);session.set('PP.SEND_SLEEP','static:0.8')
    assert PersistentProcessTemplate.from_config(session).sample().send_sleep==.8
    with patch('asha_manager.config.loader.random.choice',return_value=.1):assert original.sample().send_sleep==.1


def test_injected_profile_does_not_read_config_and_rejects_wrong_type_before_lock():
    cfg=config({'PP':BASE});profile=PersistentProcessTemplate.from_config(cfg).sample()
    with patch.object(pp.threading,'Lock') as lock:
        with pytest.raises(ValueError):pp.PersistentProcess(['fake'],cfg,Mock(),settings=object())
        lock.assert_not_called()
    assert profile.text.decoder_factory is PersistentProcessTemplate.from_config(cfg).text.decoder_factory
    first=profile.text.decoder_factory(errors='replace');second=profile.text.decoder_factory(errors='replace')
    assert first.decode(b'\xc3',final=False)==''
    assert second.decode(b'\xa9',final=False)=='�'
    assert first.decode(b'\xa9',final=False)=='é'

