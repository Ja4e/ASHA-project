"""Approved selection-budget alias reaches sends; never the PP polling slice."""
from unittest.mock import Mock,patch
import threading
import pytest
from asha_manager.config.settings import BluetoothctlTransactionTiming
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.bluetoothctl import pool as module
from test_configuration_rewiring import config,bootstrap_settings
from test_bluetoothctl_command_profile import make
from test_configuration_rewiring import force_fields

ALIAS='BTP.SELECT_TIMEOUT';CANONICAL='BTP.GATT_SELECT_TIMEOUT'
@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('file_data,argv,environment,expected',[
    ({'SELECT_TIMEOUT':'static:0.11'},[],{},'static:0.11'),
    ({'SELECT_TIMEOUT':'static:0.11','GATT_SELECT_TIMEOUT':'static:0.22'},[],{},'static:0.22'),
    ({'GATT_SELECT_TIMEOUT':'static:0.22'},['--btp-select-timeout=static:0.33'],{},'static:0.33'),
    ({},['--btp-gatt-select-timeout=static:0.44','--btp-select-timeout=static:0.33'],{},'static:0.44'),
    ({},['--btp-select-timeout=static:0.33','--btp-gatt-select-timeout=static:0.44'],{},'static:0.44'),
    ({},['--btp-gatt-select-timeout=static:0.44'],{'ASHA_BTP_SELECT_TIMEOUT':'static:0.55'},'static:0.55'),
    ({'SELECT_TIMEOUT':'static:0.11'},[],{'ASHA_BTP_GATT_SELECT_TIMEOUT':'static:0.66','ASHA_BTP_SELECT_TIMEOUT':'static:0.55'},'static:0.66'),
    ({'SELECT_TIMEOUT':'static:0.11','GATT_SELECT_TIMEOUT':'random:0.5,1.5'},[],{},'random:0.5,1.5'),
])
def test_cross_name_tiers_and_same_tier_canonical_priority(file_data,argv,environment,expected):
    with patch.dict('os.environ',environment):
        cfg=config({'BTP':file_data},argv)
        assert cfg.get(ALIAS,str)==cfg.get(CANONICAL,str)==expected
        assert cfg.get_raw(ALIAS)==cfg.get_raw(CANONICAL)==expected

@pytest.mark.parametrize('value',[0,.19,1.31])
def test_alias_changes_only_actual_characteristic_selection_and_is_cached(value):
    cfg,settings,owner=make({'BTP':{'SELECT_TIMEOUT':f'static:{value}','GATT_TIMEOUT':'static:2','GATT_WRITE_TIMEOUT':'static:3','ECHO_TIMEOUT':'static:4','WRITE_DELAY':'static:0'},'PP':{'SELECT_TIMEOUT':'static:0.07'}})
    # The carrier has no select_timeout field: the alias resolves into gatt_select_timeout.
    force_fields(settings, gatt_select_timeout='static:9')
    cfg._loader._file_data['BTP']['SELECT_TIMEOUT']='static:7'
    child=Mock();child.send.side_effect=[owner._connect_marker,'',owner._write_success_marker,owner._marker_prefix+'1'];owner._pool.append(child)
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late config read')):
        assert owner.execute('AA:BB:CC:DD:EE:FF','1234','ff')
    assert [c.kwargs['timeout'] for c in child.send.call_args_list]==[2,value,3,4]
    assert child.send.call_args_list[1].args[0]=='gatt.select-attribute 1234'
    assert owner._child_template.sample().select_timeout==.07
    assert BluetoothctlTransactionTiming.from_config(cfg).gatt_select_timeout==7


def test_preflight_no_draw_and_single_pool_sample_even_after_partial_reopen():
    data={'BTP':{'SELECT_TIMEOUT':'random:0.2,0.6','GATT_TIMEOUT':'static:2','GATT_WRITE_TIMEOUT':'static:3','ECHO_TIMEOUT':'static:4','WRITE_DELAY':'static:0','SERVICES_RESOLVED_TIMEOUT':''},'DBUS':{'AGENT':True},'PP':{'DRAIN_TIMEOUT':.01,'SELECT_TIMEOUT':.01,'READ_TIMEOUT':.01,'SEND_SLEEP':0,'TERMINATE_WAIT':.01}}
    cfg=config(data);settings=bootstrap_settings('pool_settings',cfg)
    with patch('asha_manager.config.loader.random.uniform',return_value=.4) as draw:
        BluetoothctlTransactionTiming.from_config(cfg,sample=False);draw.assert_not_called()
        owner=module.BluetoothctlPool(settings,cfg,Mock())
        draw.assert_called_once_with(.2,.6)
        with patch.object(module,'PersistentProcess'):
            owner.close_all(permanent=False);owner.start()
        assert owner._gatt_select_timeout==.4
        draw.assert_called_once_with(.2,.6)

@pytest.mark.parametrize('bad',['static:-1','static:nan','static:inf','random:[0.1,-1]','random:2,1',str(threading.TIMEOUT_MAX*2),''])
def test_invalid_recipe_rejected_before_resources(bad):
    cfg=config({'BTP':{'SELECT_TIMEOUT':bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('pool_settings',cfg)
    with patch.object(module.threading,'Lock') as lock,patch.object(module,'PersistentProcess') as child:
        with pytest.raises(ValueError):module.BluetoothctlPool(settings,cfg,Mock())
        lock.assert_not_called();child.assert_not_called()


def test_custom_prefix_overlay_and_conflict_diagnostics():
    cfg=config({'ENV':{'PREFIX':'AID_'},'BTP':{'SELECT_TIMEOUT':'static:0.2','GATT_SELECT_TIMEOUT':'static:0.3'}})
    errors,warnings=ConfigValidator.file_diagnostics(cfg._loader._file_data)
    assert not errors and any('canonical BTP.GATT_SELECT_TIMEOUT wins within JSON' in w for w in warnings)
    with patch.dict('os.environ',{'AID_BTP_SELECT_TIMEOUT':'static:0.4','ASHA_BTP_GATT_SELECT_TIMEOUT':'static:9'}):
        assert cfg.get(CANONICAL,str)=='static:0.4'
        snapshot=BluetoothctlTransactionTiming.from_config(cfg)
        session=SessionConfig(cfg);session.set(ALIAS,'static:0.5')
        assert BluetoothctlTransactionTiming.from_config(session).gatt_select_timeout==.5
        session.set(CANONICAL,'static:0.6');session.set(ALIAS,'static:0.7')
        assert session.get(ALIAS,str)==session.get(CANONICAL,str)=='static:0.6'
        assert snapshot.gatt_select_timeout==.4
    assert CONFIG_SCHEMA[ALIAS]==CONFIG_SCHEMA[CANONICAL]
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    assert classifier.classify(ALIAS)==classifier.classify(CANONICAL)=='session_restart'

