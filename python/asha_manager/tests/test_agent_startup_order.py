"""Strict optional-agent startup barrier; native complement in integration/."""
from types import SimpleNamespace
from unittest.mock import Mock, patch
import threading
import pytest
from test_dbus_proxy_architecture import _GLibTestBase
from test_dbus_lifecycle_optional import lifecycle, manager
from asha_manager.bluetooth.startup import prepare_bluetooth_os


class TransportOrderTests(_GLibTestBase):
    def test_enabled_constructor_is_inert_then_transport_has_no_adapter_access(self):
        class C:
            def get(self,key,typ,default,cli_key=None, env_key=None):
                if env_key is not None:
                    import os
                    if env_key in os.environ:
                        return os.environ[env_key]
                return True if key == 'DBUS.AGENT' else default
        with patch.object(self._mod.dbus, 'SystemBus', wraps=self._mod.dbus.SystemBus) as bus:
            p=self._proxy_cls(C(), Mock())
            try:
                bus.assert_not_called()
                assert p._worker is None and p._glib_loop_thread is None
                p.start_transport()
                real=p.wait_for_interface()
                assert real is not None
                assert real.adapter is None and real.device_manager is None
                assert not real._signal_matches
                assert not hasattr(real, '_lifecycle_agent')
                bus.assert_called_once()
                # The stub raises on EVERY get_object. Successful construction
                # proves there was no adapter lookup/introspection at all.
                with pytest.raises(RuntimeError, match='barrier'):
                    p.start_scan()
            finally:
                p.stop()

    def test_unstarted_optional_proxy_can_be_closed(self):
        class C:
            def get(self,key,typ,default,cli_key=None, env_key=None):
                if env_key is not None:
                    import os
                    if env_key in os.environ:
                        return os.environ[env_key]
                return True if key == 'DBUS.AGENT' else default
        p=self._proxy_cls(C(),Mock())
        p.stop();p.stop()
        assert p._worker is None and p._stopped

    def test_export_registration_completion_first_bluez_operation(self):
        # Exercise actual interface registration bookkeeping and completion,
        # with transport/export seams recorded; native test uses actual Agent1.
        import sys
        dev,_=self._make_device_obj();i=self._make_iface(dev)
        i._service_name='org.bluez';i._adapter_path='/org/bluez/hci7'
        i.bus=Mock();i.bus.get_name_owner.return_value=':1.25'
        events=[];pending=[]
        def exported(*args):
            events.append('export complete')
            return object()
        def begin(obj, iface, method, args, done, **kw):
            assert events == ['export complete']
            assert method == 'RegisterAgent'
            pending.append(done)
        i._begin_call=begin
        i.initialize_bluez=lambda: events.append('first BlueZ operation')
        with patch.dict(sys.modules, {'asha_manager.bluetooth.agent': SimpleNamespace(LifecycleAgent=exported)}):
            i.begin_register_lifecycle_agent(lambda value,error: events.append('registration complete'))
        assert events == ['export complete']
        with pytest.raises(RuntimeError,match='not completed'):
            i.complete_agent_startup()
        assert events == ['export complete']
        pending[0](True,None)
        i.complete_agent_startup()
        assert events == ['export complete','registration complete','first BlueZ operation']


def test_start_cannot_race_pending_registration():
    o,p=lifecycle(True,False);m=manager(o)
    entered=threading.Event();release=threading.Event();errors=[]
    def register():
        entered.set();assert release.wait(2)
    p.register_lifecycle_agent.side_effect=register
    def initialize():
        try: m.initialize_bluetooth()
        except Exception as exc: errors.append(exc)
    t=threading.Thread(target=initialize);t.start()
    try:
        assert entered.wait(2)
        with pytest.raises(RuntimeError,match='must complete'):m.start()
        m.scanner.start.assert_not_called()
        p.complete_agent_startup.assert_not_called()
    finally:
        release.set();t.join(2)
    assert not t.is_alive() and not errors
    m.start();m.scanner.start.assert_called_once()


@pytest.mark.parametrize('failure',[RuntimeError('failed'),TimeoutError('unknown outcome')])
def test_failed_registration_blocks_adapter_cli_initialization_and_start(failure):
    o,p=lifecycle(True,False);m=manager(o,use_dbus=False)
    p.register_lifecycle_agent.side_effect=failure
    with patch('asha_manager.bluetooth.manager.cached_cmd') as cli:
        with pytest.raises(RuntimeError,match='Bluetooth startup stopped'):m.initialize_bluetooth()
        with pytest.raises(RuntimeError,match='must complete'):m.start()
        with pytest.raises(RuntimeError,match='previously failed'):m.initialize_bluetooth()
        cli.assert_not_called()
    p.complete_agent_startup.assert_not_called();m.scanner.start.assert_not_called()
    assert p.register_lifecycle_agent.call_count==1


def test_disabled_does_not_start_or_register_agent():
    o,p=lifecycle(False,True);o.start()
    p.start_transport.assert_called_once()
    p.register_lifecycle_agent.assert_not_called()
    p.complete_agent_startup.assert_not_called()


def test_os_prerequisites_use_no_bluez_transport():
    import sys
    bus=Mock()
    with patch.dict(sys.modules,{'dbus':SimpleNamespace(SystemBus=bus)}), \
         patch('asha_manager.bluetooth.startup.rfkill_state',return_value=[{'hard':False,'soft':True}]), \
         patch('asha_manager.bluetooth.startup.ensure_bluetooth_service') as service, \
         patch('asha_manager.bluetooth.startup._setup_if_authorized') as setup:
        prepare_bluetooth_os(Mock())
        service.assert_called_once();setup.assert_called_once();bus.assert_not_called()


def test_power_readiness_is_requested_only_after_registration():
    o,p=lifecycle(True,False);o.enable_power=True;events=[]
    p.start_transport.side_effect=lambda:events.append('transport')
    p.register_lifecycle_agent.side_effect=lambda:events.append('registered')
    p.complete_agent_startup.side_effect=lambda enable:events.append(('adapter',enable))
    o.start()
    assert events==['transport','registered',('adapter',True)]

@pytest.mark.parametrize('agent',[True,False])
def test_bluetoothctl_helpers_do_not_launch_during_agent_enabled_bootstrap(agent):
    from asha_manager.bluetooth.bluetoothctl.pool import BluetoothctlPool
    from test_configuration_rewiring import config as resolved_config, bootstrap_settings
    config=resolved_config({'DBUS':{'AGENT':agent},'BTP':{'MAX_WORKERS':2}})
    settings=bootstrap_settings('pool_settings',config)
    with patch('asha_manager.bluetooth.bluetoothctl.pool.PersistentProcess') as process:
        pool=BluetoothctlPool(settings,config,Mock())
        assert process.call_count == 0      # construction never launches helpers, with or without the agent
        # The pool is populated by start(), invoked after the barrier.
        pool.start()
        assert process.call_count==2
        pool.close_all()

