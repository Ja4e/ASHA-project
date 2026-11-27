"""Real packet-loss policy consumers with fake clock/event bus; no audio/radio I/O."""
from dataclasses import fields, FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest
from asha_manager.audio.packet_loss import PacketLossAdjuster
from asha_manager.config.settings import PacketLossSettings
from asha_manager.config.loader import ConfigValidator, ConfigValue
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config, bootstrap_settings

KEYS=tuple('PL.'+f.name.upper() for f in fields(PacketLossSettings))

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(values=None):
    data={'ENABLED':True,'DETECTION_MODE':'simple','THRESHOLD':1,'COOLDOWN':0.}
    data.update(values or {})
    cfg=config({'PL':data})
    settings=bootstrap_settings('packet_loss_settings',cfg)
    return cfg,PacketLossAdjuster(settings,Mock(),Mock(),Mock())


def sample(a=0,b=0,c=0):return {'ring_drop':a,'adapt_drop':b,'silence':c}


def feed(m,stats,now=100.):
    with patch('asha_manager.audio.packet_loss.time.monotonic',return_value=now):return m.feed(stats)


@pytest.mark.parametrize('enabled',[False,True])
def test_enabled_controls_real_feed_not_manual_latency_math(enabled):
    _,m=make({'ENABLED':enabled})
    assert not feed(m,sample())
    assert feed(m,sample(1)) is enabled


def test_nondefault_threshold_counts_qualifying_samples_not_packet_total():
    _,m=make({'THRESHOLD':2})
    assert not feed(m,sample())
    assert not feed(m,sample(100))
    assert feed(m,sample(101))
    assert m._adjustment_count==1


@pytest.mark.parametrize('sink,expected',[('asha',(37,40)),('bt',(30,43)),('both',(37,43))])
def test_step_ceiling_and_selected_sinks_reach_compute_new(sink,expected):
    _,m=make({'AFFECT_SINK':sink,'STEP':7,'MAX_LATENCY':43})
    assert m.compute_new(30,40)==expected


def test_cooldown_gate_uses_captured_budget_and_exact_boundary():
    cfg,m=make({'COOLDOWN':2.5})
    cfg._loader._file_data['PL']['COOLDOWN']=99.
    feed(m,sample());assert feed(m,sample(1),100.)
    assert not feed(m,sample(2),102.49)
    assert feed(m,sample(3),102.5)


def test_wrapper_is_sampled_once_for_actual_profile_not_during_operations():
    cfg=config({'PL':{'COOLDOWN':'random:1.0,3.0'}})
    with patch('asha_manager.config.loader.random.uniform',return_value=1.75) as draw:
        settings=bootstrap_settings('packet_loss_settings',cfg)
        m=PacketLossAdjuster(settings,Mock(),Mock(),Mock())
        m.compute_new(10,10);m.reset();m.should_reconnect_on_loss()
    draw.assert_called_once_with(1.,3.)
    assert m.cooldown==1.75


@pytest.mark.parametrize('size',[0,1,3])
def test_simple_mode_history_retention_capacity_is_effective(size):
    _,m=make({'HISTORY_SIZE':size})
    for n in range(6):feed(m,sample(n,n,n))
    assert list(m._hist_x)==list(range(6))[-size:] if size else list(m._hist_x)==[]
    assert m._hist_x.maxlen==m._hist_y.maxlen==m._hist_z.maxlen==size


@pytest.mark.parametrize('drift,spike,count,delta,expected',[
    (6.,2.,1,(5,0,0),False), # all below drift
    (6.,2.,1,(6,0,0),True), # drift equality is allowed
    (0.,3.,1,(3,0,0),False), # spike comparison is strictly greater
    (0.,3.,1,(4,0,0),True),
    (0.,3.,2,(4,0,0),False),
    (0.,3.,2,(4,4,0),True),
    (0.,3.,3,(4,4,4),True),
    (2.5,99.,0,(3,0,0),True), # zero required spike channels is drift-only
])
def test_drift_spike_parameters_reach_actual_detector(drift,spike,count,delta,expected):
    _,m=make({'DETECTION_MODE':'drift_spike','HISTORY_SIZE':2,'DRIFT_LIMIT':drift,
              'SPIKE_THRESHOLD':spike,'SPIKE_COUNT':count})
    assert not feed(m,sample())
    assert feed(m,sample(*delta)) is expected


@pytest.mark.parametrize('enabled',[False,True])
def test_reconnect_opportunity_count_and_master_gate(enabled):
    _,m=make({'RECONNECT_ON_LOSS':enabled,'RECONNECT_LOSS_COUNT':2})
    feed(m,sample());feed(m,sample(1))
    assert not m.should_reconnect_on_loss()
    feed(m,sample(2));assert m.should_reconnect_on_loss() is enabled
    m.reset();assert not m.should_reconnect_on_loss()


@pytest.mark.parametrize('maxed_gate',[False,True])
def test_maxed_out_reconnect_branch_without_count_threshold(maxed_gate):
    _,m=make({'RECONNECT_ON_LOSS':True,'RECONNECT_LOSS_COUNT':20,
              'RECONNECT_WHEN_MAXED_OUT':maxed_gate,'MAX_LATENCY':41,'STEP':4,'AFFECT_SINK':'bt'})
    assert m.compute_new(30,40)==(30,41)
    assert m.should_reconnect_on_loss() is maxed_gate


@pytest.mark.parametrize('reset',[False,True])
def test_reconnect_reset_permission_requires_prior_adjustment(reset):
    _,m=make({'RESET_ON_RECONNECT':reset})
    assert not m.should_reset_on_reconnect()
    feed(m,sample());feed(m,sample(1))
    assert m.should_reset_on_reconnect() is reset


@pytest.mark.parametrize('reset',[False,True])
def test_manual_reset_setting_reaches_actual_subscribed_callback(reset):
    _,m=make({'RESET_ON_MANUAL_ADJUST':reset,'MAX_LATENCY':40})
    feed(m,sample());feed(m,sample(1));m.compute_new(40,40)
    event=SimpleNamespace(old_asha=40,new_asha=30,old_bt=30,new_bt=30)
    name,callback=m.event_bus.subscribe.call_args.args
    assert name=='ManualLatencyChange'
    callback(event)
    assert m._adjustment_count==(0 if reset else 1)
    assert m.is_maxed_out is (not reset)


def test_caller_mutation_cannot_rewrite_prior_counter_sample():
    _,m=make();stats=sample();assert not feed(m,stats)
    stats['ring_drop']=100
    assert feed(m,sample(1))
    assert m._adjustment_count==1


def test_source_mutation_cannot_change_any_captured_policy_field():
    _,m=make()
    source=SimpleNamespace(**{f.name:getattr(m.settings,f.name) for f in fields(PacketLossSettings)})
    captured=PacketLossAdjuster(source,Mock(),Mock(),Mock())
    for f in fields(PacketLossSettings):setattr(source,f.name,None)
    assert captured.settings==m.settings
    with pytest.raises(FrozenInstanceError):captured.settings.reconnect_on_loss=True
    feed(captured,sample());assert feed(captured,sample(1))
    with pytest.raises(ValueError):PacketLossAdjuster(source,Mock(),Mock(),Mock())


def test_reconstruction_applies_new_policy():
    cfg,m=make({'STEP':2});cfg._loader._file_data['PL']['STEP']=8
    rebuilt=PacketLossAdjuster(bootstrap_settings('packet_loss_settings',cfg),Mock(),Mock(),Mock())
    assert m.compute_new(10,20)==(12,20)
    assert rebuilt.compute_new(10,20)==(18,20)


@pytest.mark.parametrize('key,value',[
    ('THRESHOLD',0),('THRESHOLD',101),('THRESHOLD',1.5),('STEP',0),('STEP',501),
    ('MAX_LATENCY',-1),('MAX_LATENCY',501),('HISTORY_SIZE',-1),('HISTORY_SIZE',1.5),
    ('SPIKE_COUNT',-1),('SPIKE_COUNT',4),('RECONNECT_LOSS_COUNT',0),('RECONNECT_LOSS_COUNT',1.5),
    ('DRIFT_LIMIT',-1),('DRIFT_LIMIT','nan'),('SPIKE_THRESHOLD','inf'),
    ('COOLDOWN','random:1,301'),('COOLDOWN','random:3,1'),('COOLDOWN','static:-1'),
    ('AFFECT_SINK','other'),('DETECTION_MODE','other'),('ENABLED','maybe'),
])
def test_preflight_and_bootstrap_reject_invalid_profile_before_subscription(key,value):
    cfg=config({'PL':{key:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    bus=Mock()
    with pytest.raises(ValueError):PacketLossAdjuster(bootstrap_settings('packet_loss_settings',cfg),Mock(),Mock(),bus)
    bus.subscribe.assert_not_called()


@pytest.mark.parametrize('size',[0,1])
def test_incoherent_drift_history_rejected_before_deque_or_lock(size):
    cfg=config({'PL':{'HISTORY_SIZE':size,'DETECTION_MODE':'drift_spike'}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch('asha_manager.audio.packet_loss.threading.Lock') as lock:
        with pytest.raises(ValueError):bootstrap_settings('packet_loss_settings',cfg)
        lock.assert_not_called()


def test_invalid_wrapper_domain_rejected_before_sampling_direct_profile():
    with patch('asha_manager.config.loader.random.uniform') as draw:
        with pytest.raises(ValueError):PacketLossSettings(cooldown=ConfigValue('random:0,301'))
    draw.assert_not_called()


def test_session_overlay_does_not_truncate_count():
    cfg=SessionConfig(config());cfg.set('PL.SPIKE_COUNT',1.5)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):PacketLossSettings.from_config(cfg)


@pytest.mark.parametrize('key',KEYS)
def test_all_packet_loss_fields_require_session_reconstruction(key):
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_env_over_cli_reaches_real_latency_calculation():
    cfg=config(argv=['--pl-step=3'])
    with patch.dict('os.environ',{'ASHA_PL_STEP':'9'}):
        m=PacketLossAdjuster(bootstrap_settings('packet_loss_settings',cfg),Mock(),Mock(),Mock())
    assert m.compute_new(10,20)==(19,20)

