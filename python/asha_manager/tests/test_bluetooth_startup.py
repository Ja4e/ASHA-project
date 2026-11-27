"""Readiness/ownership regressions. No real radio or privileged command used."""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import Mock, patch

from asha_manager.bluetooth.startup import (
    BluetoothStartupError, adapter_ready, rfkill_state, wait_until_ready, _privileged,
)
from asha_manager.bluetooth.discovery import DiscoverySession
from asha_manager.cli import build_cli_parser


class Clock:
    def __init__(self): self.t = 0
    def now(self): return self.t
    def sleep(self, seconds): self.t += seconds


class StartupTests(TestCase):
    def wait(self, read, write, **kwargs):
        c = Clock()
        return wait_until_ready(read, write, clock=c.now, sleep=c.sleep,
                                report=Mock(), timeout=1, poll_interval=.1, **kwargs)

    def test_enable_is_explicit_opt_in(self):
        self.assertFalse(build_cli_parser().parse_args([]).enable_bluetooth)
        self.assertTrue(build_cli_parser().parse_args(['--enable-bluetooth']).enable_bluetooth)

    def test_ready_requires_power_and_settled_state(self):
        for props in ({}, {'Powered': False}, {'Powered': True, 'PowerState': 'off-enabling'},
                      {'Powered': True, 'PowerState': 'off-disabling'}):
            self.assertFalse(adapter_ready(props))
        self.assertTrue(adapter_ready({'Powered': True}))  # older BlueZ
        self.assertTrue(adapter_ready({'Powered': True, 'PowerState': 'on'}))

    def test_off_enabling_waits_without_duplicate_set(self):
        read = Mock(side_effect=[{'Powered': False, 'PowerState': 'off-enabling'},
                                {'Powered': False, 'PowerState': 'off-enabling'},
                                {'Powered': True, 'PowerState': 'on'}])
        write = Mock()
        self.wait(read, write)
        write.assert_not_called()

    def test_failed_set_followed_by_enabling_then_on_is_success(self):
        read = Mock(side_effect=[{'Powered': False, 'PowerState': 'off'},
                                {'Powered': False, 'PowerState': 'off-enabling'},
                                {'Powered': True, 'PowerState': 'on'}])
        write = Mock(side_effect=RuntimeError('Busy'))
        self.wait(read, write)
        write.assert_called_once()

    def test_set_success_is_not_readiness(self):
        read = Mock(return_value={'Powered': False, 'PowerState': 'off'})
        write = Mock()
        with self.assertRaises(BluetoothStartupError): self.wait(read, write)
        write.assert_called_once()

    def test_blocked_state_times_out_without_power_spam(self):
        read = Mock(return_value={'Powered': False, 'PowerState': 'off-blocked'})
        write = Mock()
        with self.assertRaisesRegex(BluetoothStartupError, 'off-blocked'): self.wait(read, write)
        write.assert_not_called()

    def test_unreadable_is_not_false_success(self):
        write = Mock()
        with self.assertRaisesRegex(BluetoothStartupError, 'unavailable'):
            self.wait(Mock(side_effect=RuntimeError('unavailable')), write)
        write.assert_not_called()

    def test_transient_unavailable_recovers(self):
        write = Mock()
        self.wait(Mock(side_effect=[RuntimeError('unavailable'), {'Powered': True}]), write)
        write.assert_not_called()

    def test_subsequent_off_does_not_repeat_power_request(self):
        write = Mock()
        read = Mock(side_effect=lambda budget: {'Powered': False, 'PowerState': 'off'})
        with self.assertRaises(BluetoothStartupError): self.wait(read, write)
        write.assert_called_once()

    def test_rfkill_only_reads_bluetooth(self):
        with TemporaryDirectory() as tmp:
            for n, kind in enumerate(['bluetooth', 'wlan']):
                d=Path(tmp)/('rfkill'+str(n));d.mkdir()
                for k,v in dict(type=kind,name='radio'+str(n),soft='1',hard='0').items():
                    (d/k).write_text(v)
            self.assertEqual(rfkill_state(tmp),[{'name':'radio0','soft':True,'hard':False}])

    def test_privilege_helper_does_not_use_shell_or_launch_root_python(self):
        with patch('asha_manager.bluetooth.startup.os.geteuid', return_value=1000), \
             patch('asha_manager.bluetooth.startup.subprocess.run') as run:
            _privileged(['rfkill','unblock','bluetooth'])
        run.assert_called_once_with(['sudo','--','rfkill','unblock','bluetooth'],check=True,timeout=30)


class DiscoveryTests(TestCase):
    def setUp(self):
        self.props={'Powered':False,'PowerState':'off-enabling','Discovering':False}
        self.read=Mock(side_effect=lambda:dict(self.props))
        self.start=Mock(side_effect=lambda:self.props.update(Discovering=True))
        self.stop=Mock(side_effect=lambda:self.props.update(Discovering=False))
        self.session=DiscoverySession(self.read,self.start,self.stop,Mock())

    def ready(self): self.props.update(Powered=True,PowerState='on')

    def test_not_ready_no_discovery_then_recovery(self):
        self.assertFalse(self.session.request());self.start.assert_not_called()
        self.ready()
        self.assertTrue(self.session.ensure());self.start.assert_called_once()

    def test_global_discovery_does_not_substitute_for_own_session(self):
        self.ready();self.props['Discovering']=True
        self.assertTrue(self.session.request());self.start.assert_called_once()

    def test_owned_session_does_not_repeat_start(self):
        self.ready();self.session.request()
        for _ in range(5): self.assertTrue(self.session.ensure())
        self.start.assert_called_once()

    def test_failed_start_is_not_owned_and_retried(self):
        self.ready();self.start.side_effect=RuntimeError('NotReady')
        self.assertFalse(self.session.request());self.assertFalse(self.session.owned)
        self.start.side_effect=lambda:self.props.update(Discovering=True)
        self.assertTrue(self.session.ensure());self.assertEqual(self.start.call_count,2)

    def test_power_cycle_reacquires_without_ever_powering_on(self):
        self.ready();self.session.request()
        self.props.update(Powered=False,PowerState='off',Discovering=False)
        self.session.invalidate()
        for _ in range(5): self.assertFalse(self.session.ensure())
        self.ready();self.assertTrue(self.session.ensure())
        self.assertEqual(self.start.call_count,2)

    def test_stop_prevents_reacquisition(self):
        self.ready();self.session.request();self.session.stop()
        self.session.invalidate()
        self.assertFalse(self.session.ensure());self.start.assert_called_once();self.stop.assert_called_once()

    def test_no_stop_for_another_clients_session(self):
        self.ready();self.props['Discovering']=True;self.session.stop()
        self.stop.assert_not_called()

    def test_invalidation_during_start_does_not_publish_ready(self):
        self.ready();self.start.side_effect=lambda:self.session.invalidate()
        self.assertFalse(self.session.request());self.assertFalse(self.session.owned)

    def test_transient_discovery_loss_releases_own_record_before_retry(self):
        self.ready();self.session.request()
        self.props['Discovering']=False
        self.session.invalidate(release=True)
        self.assertTrue(self.session.ensure())
        self.stop.assert_called_once();self.assertEqual(self.start.call_count,2)

    def test_unreadable_adapter_blocks_dispatch(self):
        self.ready();self.read.side_effect=RuntimeError('daemon gone')
        self.assertFalse(self.session.request());self.start.assert_not_called()


class EnableWorkflowTests(TestCase):
    def setUp(self):
        service = patch('asha_manager.bluetooth.startup.ensure_bluetooth_service')
        self.service = service.start()
        self.addCleanup(service.stop)

    def setup_workflow(self):
        from types import SimpleNamespace
        props=SimpleNamespace(GetAll=Mock(return_value={'Powered':True,'PowerState':'on'}),Set=Mock())
        bus=SimpleNamespace(get_object=Mock(return_value=object()),close=Mock())
        dbus=SimpleNamespace(SystemBus=Mock(return_value=bus),Interface=Mock(return_value=props),Boolean=bool)
        config=SimpleNamespace(get=lambda key,typ,default:default)
        return config,dbus,bus,props

    def test_soft_block_unblocked_once_and_private_bus_closed(self):
        from asha_manager.bluetooth.startup import enable_bluetooth
        cfg,dbus,bus,props=self.setup_workflow()
        with patch.dict('sys.modules',{'dbus':dbus}), \
             patch('asha_manager.bluetooth.startup._setup_if_authorized') as helper, \
             patch('asha_manager.bluetooth.startup.rfkill_state',return_value=[{'name':'hci0','soft':True,'hard':False}]):
            enable_bluetooth(cfg,report=Mock())
        self.assertEqual([c.args[0] for c in helper.call_args_list],
                         [['rfkill','unblock','bluetooth']])
        dbus.SystemBus.assert_called_once_with(private=True)
        bus.close.assert_called_once();props.Set.assert_not_called()

    def test_hard_block_fails_without_unblock_or_bus(self):
        from asha_manager.bluetooth.startup import enable_bluetooth
        cfg,dbus,bus,props=self.setup_workflow()
        with patch.dict('sys.modules',{'dbus':dbus}), \
             patch('asha_manager.bluetooth.startup._setup_if_authorized') as helper, \
             patch('asha_manager.bluetooth.startup.rfkill_state',return_value=[{'name':'hci0','soft':True,'hard':True}]):
            with self.assertRaisesRegex(BluetoothStartupError,'hardware-blocked'):
                enable_bluetooth(cfg,report=Mock())
        helper.assert_not_called()
        dbus.SystemBus.assert_not_called()

    def test_unblocked_state_does_not_issue_rfkill(self):
        from asha_manager.bluetooth.startup import enable_bluetooth
        cfg,dbus,bus,props=self.setup_workflow()
        with patch.dict('sys.modules',{'dbus':dbus}), \
             patch('asha_manager.bluetooth.startup._setup_if_authorized') as helper, \
             patch('asha_manager.bluetooth.startup.rfkill_state',return_value=[]):
            enable_bluetooth(cfg,report=Mock())
        helper.assert_not_called()

    def test_timeout_closes_temporary_bus(self):
        from asha_manager.bluetooth.startup import enable_bluetooth
        cfg,dbus,bus,props=self.setup_workflow()
        with patch.dict('sys.modules',{'dbus':dbus}), \
             patch('asha_manager.bluetooth.startup._privileged'), \
             patch('asha_manager.bluetooth.startup.rfkill_state',return_value=[]), \
             patch('asha_manager.bluetooth.startup.wait_until_ready',side_effect=BluetoothStartupError('stuck')):
            with self.assertRaisesRegex(BluetoothStartupError,'stuck'):
                enable_bluetooth(cfg,report=Mock())
        bus.close.assert_called_once()

