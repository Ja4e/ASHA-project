from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth.lifecycle import BluetoothDBusLifecycle
from asha_manager.bluetooth.manager import BluetoothManager
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.schema import CONFIG_SCHEMA

class Config:
    def __init__(self, **values): self.values=values
    def get(self,key,typ,default):return self.values.get(key,default)

def lifecycle(agent=False,power=False,events=None):
    p=Mock();p.glib_mainloop_available=True
    obj=BluetoothDBusLifecycle(Config(**{'DBUS.AGENT':agent,'DBUS.POWER_CONTROL':power}),SimpleNamespace(_proxy=p),Mock())
    return obj,p

def manager(obj,use_dbus=True,disconnect=True,partial=False):
    m=BluetoothManager.__new__(BluetoothManager)
    m.dbus_lifecycle=obj;m.logger=Mock();m.backend=Mock()
    m.asha_monitor=Mock();m.asha_monitor._in_partial_restart=partial
    m.scanner=Mock();m.connection_monitor=Mock();m.gatt=Mock();m.connector=Mock()
    m._audio_start_executor=Mock();m._post_connect_executor=Mock()
    m._disconnect_on_exit=disconnect;m._use_dbus=use_dbus
    m._bt_agent_off_cmd=['bluetoothctl','agent','off'];m._bt_power_off_cmd=['bluetoothctl','power','off']
    m._bt_pairable_off_cmd=None;m._cmd_settings=None;m.stop_advertising=Mock()
    m._disable_advert=True
    return m

def test_defaults_missing_disabled():
    o=BluetoothDBusLifecycle(Config(),Mock(),Mock());o.start();o.disconnect();o.close()
    assert not o.agent and not o.power and o.proxy is None
    for k in ('AGENT','POWER_CONTROL'):
        assert DEFAULTS['DBUS'][k] is False
        assert CONFIG_SCHEMA['DBUS.'+k]['type'] is bool

@pytest.mark.parametrize('use_dbus',[False,True])
def test_disabled_preserves_existing_cli_gate(use_dbus):
    o,p=lifecycle();m=manager(o,use_dbus)
    with patch('asha_manager.bluetooth.manager.cached_cmd') as cli:m.stop()
    assert cli.call_count==(0 if use_dbus else 2)
    p.register_lifecycle_agent.assert_not_called();p.unregister_lifecycle_agent.assert_not_called();p.power_off_lifecycle.assert_not_called()

@pytest.mark.parametrize('agent,power',[(True,False),(False,True),(True,True)])
@pytest.mark.parametrize('use_dbus',[False,True])
def test_enabled_cli_and_independent_dbus_before_close(agent,power,use_dbus):
    o,p=lifecycle(agent,power);o.start();m=manager(o,use_dbus);events=[]
    p.unregister_lifecycle_agent.side_effect=lambda:events.append('unregister')
    p.power_off_lifecycle.side_effect=lambda:events.append('power')
    m.backend.stop.side_effect=lambda:events.append('close')
    with patch('asha_manager.bluetooth.manager.cached_cmd',side_effect=lambda cmd,**kw:events.append(cmd[1])):m.stop()
    assert events==['agent','power']+(['unregister'] if agent else [])+(['power'] if power else [])+['close']
    assert p.register_lifecycle_agent.call_count==int(agent)
    assert p.unregister_lifecycle_agent.call_count==int(agent)
    assert p.power_off_lifecycle.call_count==int(power)

@pytest.mark.parametrize('disconnect,partial',[(True,True),(False,True),(False,False)])
def test_excluded_shutdown_no_operations(disconnect,partial):
    o,p=lifecycle(True,True);o.start();m=manager(o,disconnect=disconnect,partial=partial)
    with patch('asha_manager.bluetooth.manager.cached_cmd') as cli:m.stop()
    cli.assert_not_called();p.unregister_lifecycle_agent.assert_not_called();p.power_off_lifecycle.assert_not_called()
    if partial:
        m.backend.stop.assert_not_called()
        assert o.proxy is p
        o.start();assert p.register_lifecycle_agent.call_count==1


def test_failures_do_not_skip_cli_or_remaining_shutdown():
    o,p=lifecycle(True,True);p.register_lifecycle_agent.side_effect=RuntimeError('register failed')
    with pytest.raises(RuntimeError, match='Bluetooth startup stopped'): o.start()
    p.unregister_lifecycle_agent.side_effect=RuntimeError('unregister failed');p.power_off_lifecycle.side_effect=RuntimeError('power failed')
    m=manager(o)
    with patch('asha_manager.bluetooth.manager.cached_cmd') as cli:m.stop()
    assert cli.call_count==2;m.backend.stop.assert_called_once();assert o.logger.warning.call_count==3


def test_registration_completes_before_initialize_and_discovery():
    o,p=lifecycle(True,False);m=manager(o);events=[]
    p.register_lifecycle_agent.side_effect=lambda:events.append('registered')
    m.scanner.start.side_effect=lambda:events.append('discovery')
    m.initialize_bluetooth();m.start()
    assert events==['registered','discovery']


def test_cli_failure_still_runs_other_paths():
    o,p=lifecycle(True,True);o.start();m=manager(o)
    with patch('asha_manager.bluetooth.manager.cached_cmd',side_effect=RuntimeError('CLI failed')) as cli:m.stop()
    assert cli.call_count==2;p.unregister_lifecycle_agent.assert_called_once();p.power_off_lifecycle.assert_called_once();m.backend.stop.assert_called_once()

from test_dbus_proxy_architecture import _GLibTestBase

class OwnershipTests(_GLibTestBase):
    def test_no_registration_no_unregister(self):
        dev,_=self._make_device_obj();i=self._make_iface(dev);i._begin_call=Mock();done=Mock()
        i.begin_unregister_lifecycle_agent(done)
        i._begin_call.assert_not_called();done.assert_called_once_with(False,None)

    def test_old_owner_not_unregistered(self):
        dev,_=self._make_device_obj();i=self._make_iface(dev);i._begin_call=Mock();done=Mock()
        i._agent_registered=True;i._agent_owner=':1.1';i._service_name='org.bluez';i.bus.get_name_owner=Mock(return_value=':1.2')
        i.begin_unregister_lifecycle_agent(done)
        i._begin_call.assert_not_called();self.assertFalse(i._agent_registered)

def test_startup_waits_for_registration_completion():
    import threading
    o,p=lifecycle(True,False);m=manager(o);entered=threading.Event();release=threading.Event()
    def register():
        entered.set();assert release.wait(2)
    p.register_lifecycle_agent.side_effect=register
    def startup():
        m.initialize_bluetooth();m.start()
    t=threading.Thread(target=startup);t.start()
    try:
        assert entered.wait(2)
        m.scanner.start.assert_not_called()
    finally:
        release.set();t.join(2)
    assert not t.is_alive();m.scanner.start.assert_called_once()


def test_owned_proxy_survives_partial_restart():
    o,p=lifecycle(True,True);o.start();o.owns_proxy=True;m=manager(o,partial=True)
    with patch('asha_manager.bluetooth.manager.cached_cmd'):m.stop()
    p.stop.assert_not_called();p.unregister_lifecycle_agent.assert_not_called();p.power_off_lifecycle.assert_not_called()
    o.start();assert p.register_lifecycle_agent.call_count==1

@pytest.mark.parametrize('glib',[True,False])
def test_cli_backend_uses_existing_proxy_abstraction(glib):
    p=Mock();p.glib_mainloop_available=glib
    o=BluetoothDBusLifecycle(Config(**{'DBUS.AGENT':True}),SimpleNamespace(),Mock())
    with patch('asha_manager.bluetooth.backend.dbus.DbusProxy',return_value=p) as factory:
        if glib:
            o.start()
        else:
            with pytest.raises(RuntimeError, match='Bluetooth startup stopped'): o.start()
        factory.assert_called_once_with(o.config,o.logger)
    if glib:
        assert o.owns_proxy and o.proxy is p
        p.register_lifecycle_agent.assert_called_once()
        o.close();p.stop.assert_called_once()
    else:
        assert o.proxy is None
        p.register_lifecycle_agent.assert_not_called();p.stop.assert_called_once()
        o.disconnect();p.unregister_lifecycle_agent.assert_not_called()

