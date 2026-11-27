"""Housekeeping command/state/budget consumers with fake transports and time."""
from dataclasses import FrozenInstanceError,fields
from unittest.mock import Mock,patch
import pytest
from asha_manager.config.settings import BluetoothctlHousekeepingSettings
from asha_manager.config.loader import ConfigValidator,ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.bluetoothctl import pool as module
from test_bluetoothctl_command_profile import make
from test_configuration_rewiring import config,bootstrap_settings
from test_bluetooth_startup import Clock
from test_configuration_rewiring import force_fields

MAC='AA:BB:CC:DD:EE:FF'
@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('key,marker,commands',[
 ('PAIRED_MARKER','paired-custom',['info '+MAC,'trust '+MAC]),
 ('BONDED_MARKER','bonded-custom',['info '+MAC,'trust '+MAC]),
 ('TRUSTED_MARKER','trusted-custom',['info '+MAC,'pair '+MAC]),
 ('DISCOVERABLE_OFF_MARKER','invisible-custom',['controller-state','pairable off']),
 ('PAIRABLE_OFF_MARKER','notpairable-custom',['controller-state','discoverable off']),
])
def test_each_custom_marker_controls_real_mutation_skipping_and_is_copied(key,marker,commands):
    cfg,settings,pool=make({'BTP':{key:marker,'SHOW_CMD':'controller-state'}})
    force_fields(settings, **{key.lower(): 'changed'});cfg._loader._file_data['BTP'][key]='changed'
    proc=Mock();proc.send_quiet.return_value=marker;pool._pool.append(proc)
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('operational lookup')):
        if key in ('PAIRED_MARKER','BONDED_MARKER','TRUSTED_MARKER'):pool.trust_and_pair(MAC)
        else:pool.disable_discoverable_pairable()
    assert [c.args[0] for c in proc.send_quiet.call_args_list]==commands
    proc.close.assert_not_called()


def test_show_and_both_off_markers_skip_all_controller_mutations():
    _,_,pool=make({'BTP':{'SHOW_CMD':'inspect controller','DISCOVERABLE_OFF_MARKER':'hidden=1','PAIRABLE_OFF_MARKER':'accept=0'}})
    proc=Mock();proc.send_quiet.return_value='hidden=1\naccept=0';pool._pool.append(proc)
    pool.disable_discoverable_pairable()
    proc.send_quiet.assert_called_once()
    assert proc.send_quiet.call_args.args[0]=='inspect controller'

@pytest.mark.parametrize('settle',[0.,.075,3.])
def test_quiescence_reaches_housekeeping_and_read_only_info_calls(settle):
    _,settings,pool=make({'BTP':{'HK_SETTLE':settle,'GATT_TIMEOUT':'static:0.5'}})
    force_fields(settings, hk_settle=9)
    proc=Mock();proc.send_quiet.return_value='response'
    assert pool._hk(proc,'query','test')[1]
    assert pool._poll_services_resolved(proc,MAC,[])[1]
    for c in proc.send_quiet.call_args_list:
        assert c.kwargs['settle']==settle and c.kwargs['cap']==.5


def test_cleanup_wait_budget_reaches_actual_failed_returncode_cleanup():
    _,settings,pool=make({'BTP':{'KILL_WAIT_TIMEOUT':.31,'GATT_METHOD':'returncode'}})
    force_fields(settings, kill_wait_timeout=9)
    proc=Mock();proc.communicate.side_effect=RuntimeError('fake pipe error');proc.poll.return_value=None
    with patch.object(module.subprocess,'Popen',return_value=proc) as spawn:
        assert pool.execute(MAC,'1234','ff') is False
    spawn.assert_called_once();proc.communicate.assert_called_once()
    proc.kill.assert_called_once();proc.wait.assert_called_once_with(timeout=.31)


def test_poll_spacing_and_clipped_last_sleep_use_captured_value():
    _,settings,pool=make({'BTP':{'SERVICES_RESOLVED_POLL_INTERVAL':.07}})
    force_fields(settings, services_resolved_poll_interval=9)
    clock=Clock();proc=Mock();proc.send_quiet.return_value='ServicesResolved: no'
    pool._pool.append(proc);pool.dbus_property_reader=Mock(return_value=False)
    with patch.object(module.time,'monotonic',side_effect=clock.now),patch.object(module.time,'sleep',side_effect=clock.sleep) as sleep:
        assert pool.wait_services_resolved(MAC,timeout=.1) is False
    assert [c.args[0] for c in sleep.call_args_list]==pytest.approx([.07,.03])
    assert clock.t==pytest.approx(.1)
    assert proc.send_quiet.call_count==3

@pytest.mark.parametrize('field',tuple(BluetoothctlHousekeepingSettings.CONFIG_KEYS))
def test_frozen_source_isolation_pending_overlay_and_restart(field):
    cfg,settings,pool=make()
    old=getattr(pool._housekeeping,field)
    replacement=old+.1 if field in BluetoothctlHousekeepingSettings.TIMING_DOMAINS else old+' custom'
    force_fields(settings, **{field: replacement})
    assert getattr(pool._housekeeping,field)==old
    with pytest.raises(FrozenInstanceError):setattr(pool._housekeeping,field,replacement)
    session=SessionConfig(cfg);session.set(BluetoothctlHousekeepingSettings.CONFIG_KEYS[field],replacement)
    assert getattr(BluetoothctlHousekeepingSettings.from_config(session),field)==replacement
    assert getattr(pool._housekeeping,field)==old
    with patch.object(module,'PersistentProcess'):
        pool.close_all(permanent=False);pool.start()
    assert getattr(pool._housekeeping,field)==old

BAD=[(name,v) for name in BluetoothctlHousekeepingSettings.CONFIG_KEYS if name not in BluetoothctlHousekeepingSettings.TIMING_DOMAINS for v in ('',' ','bad\0','\ud800')]
BAD += [(name,v) for name in BluetoothctlHousekeepingSettings.TIMING_DOMAINS for v in (-1,True,'nan','inf')]
BAD += [('services_resolved_poll_interval',0),('kill_wait_timeout',0),('hk_settle',11)]
@pytest.mark.parametrize('field,value',BAD)
def test_bad_profile_rejects_before_resources(field,value):
    cfg=config({'BTP':{field.upper():value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('pool_settings',cfg)
    with patch.object(module.threading,'Lock') as lock,patch.object(module,'PersistentProcess') as proc:
        with pytest.raises(ValueError):module.BluetoothctlPool(settings,cfg,Mock())
        lock.assert_not_called();proc.assert_not_called()


def test_show_precedence_default_and_housekeeping_classifications():
    cfg=config({'BTP':{'SHOW_CMD':'file-show'},'DBUS':{'AGENT':True}},argv=['--btp-show-cmd=cli-show'])
    with patch.dict('os.environ',{'ASHA_BTP_SHOW_CMD':'env-show'}):
        settings=bootstrap_settings('pool_settings',cfg)
        with patch.object(module,'PersistentProcess'):pool=module.BluetoothctlPool(settings,cfg,Mock())
    proc=Mock();proc.send_quiet.return_value='Discoverable: no\nPairable: no';pool._pool.append(proc)
    pool.disable_discoverable_pairable()
    assert proc.send_quiet.call_args.args[0]=='env-show'
    assert bootstrap_settings('pool_settings',config()).show_cmd=='show'
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in (*BluetoothctlHousekeepingSettings.CONFIG_KEYS.values(),'BTP.SHOW_CMD'):
        assert classifier.classify(key)=='session_restart'
    for f in fields(BluetoothctlHousekeepingSettings):
        assert getattr(BluetoothctlHousekeepingSettings(),f.name)==f.default

