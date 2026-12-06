"""Direct-worker daemon policy: source inventory plus actual owner/start consumers."""
import ast
from dataclasses import FrozenInstanceError
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock,patch
import threading
import pytest
from asha_manager.config.settings import ThreadSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config,bootstrap_settings
from test_dbus_proxy_architecture import _GLibTestBase

ROOT=Path(__file__).resolve().parents[1]
CALLS=[]
for path in sorted(ROOT.rglob('*.py')):
    if 'tests' in path.parts:continue
    for node in ast.walk(ast.parse(path.read_text())):
        if isinstance(node,ast.Call) and isinstance(node.func,ast.Attribute) and isinstance(node.func.value,ast.Name) and node.func.value.id=='threading' and node.func.attr=='Thread':
            CALLS.append((str(path.relative_to(ROOT)),node))
WORKERS=[(p,n) for p,n in CALLS if p!='app/application.py']

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('path,node',WORKERS,ids=[f'{p}:{n.lineno}' for p,n in WORKERS])
def test_every_actual_worker_thread_creation_expression_consumes_cached_policy(path,node,enabled):
    # Execute the production constructor expression, not a hand-copied list of kwargs.
    # No targets run; separate tests below exercise complete start methods/wiring.
    policy=ThreadSettings.from_config(config({'APP':{'USE_DAEMON_THREADS':enabled}}))
    owner=Mock(_thread_settings=policy)
    factory=Mock()
    scope=dict(self=owner,threading=SimpleNamespace(Thread=factory),target=Mock(),
               stop=threading.Event(),loop=Mock(),mac='address',name='worker',dtype='primary')
    eval(compile(ast.Expression(node),path,'eval'),scope)
    assert factory.call_args.kwargs['daemon'] is enabled
    assert 'target' in factory.call_args.kwargs


def test_inventory_watchdog_and_executor_boundaries_are_explicit():
    assert len(WORKERS)==16  # 13 established workers + the asha-stream-ctl engine worker + the forwarding-gate coordinator loop + the bluetoothctl pool's concurrent child spawn
    watchdog=[n for p,n in CALLS if p=='app/application.py']
    # Two construction sites since SD-1: the forced-exit watchdog itself and
    # its best-effort stderr diagnostic helper (bounded join in the owner).
    assert len(watchdog)==2
    by_name={}
    for n in watchdog:
        name=next(k for k in n.keywords if k.arg=='name')
        by_name[name.value.value]=n  # ast.Constant -> str
    assert set(by_name)=={'shutdown-watchdog','shutdown-watchdog-diagnostic'}
    for n in by_name.values():
        daemon=next(k.value for k in n.keywords if k.arg=='daemon')
        assert isinstance(daemon,ast.Constant) and daemon.value is True
    for p in ROOT.rglob('*.py'):
        if 'tests' in p.parts:continue
        for n in ast.walk(ast.parse(p.read_text())):
            if isinstance(n,ast.Call) and isinstance(n.func,ast.Name) and n.func.id=='ThreadPoolExecutor':
                assert not any(k.arg in ('daemon','thread_settings') for k in n.keywords)


@pytest.mark.parametrize('enabled',[False,True])
def test_real_scanner_start_uses_injected_policy_for_both_producers(enabled):
    from asha_manager.bluetooth import scanner
    from test_scanner_profiles import make
    _,base,_=make()
    with patch.object(scanner,'ThreadPoolExecutor'):
        m=scanner.BluetoothScanner(base.settings,SimpleNamespace(event_bus=Mock(),re_new=Mock(),re_chg=Mock()),
            Mock(),['target'],[],Mock(),thread_settings=ThreadSettings(enabled))
    with patch.object(scanner.threading,'Thread') as factory:
        assert m.start() is True
    assert factory.call_count==2
    assert all(c.kwargs['daemon'] is enabled for c in factory.call_args_list)


@pytest.mark.parametrize('enabled',[False,True])
def test_real_connection_monitor_and_health_start_use_injected_policy(enabled):
    from asha_manager.bluetooth.connection_monitor import ConnectionMonitor
    from asha_manager.core.health import HealthMonitor
    from asha_manager.config.settings import ConnectionMonitorSettings,HealthMonitorSettings
    cfg=config({'APP':{'USE_DAEMON_THREADS':enabled}})
    policy=bootstrap_settings('thread_settings',cfg)
    monitors=[ConnectionMonitor(ConnectionMonitorSettings(),Mock(),Mock(),Mock(),Mock(),thread_settings=policy),
              HealthMonitor(HealthMonitorSettings(interval=1,join_timeout=0),Mock(),Mock(),Mock(),Mock(),Mock(),Mock(),thread_settings=policy)]
    cfg._loader._file_data['APP']['USE_DAEMON_THREADS']=not enabled
    for m in monitors:
        with patch('threading.Thread') as factory:assert m.start() is True
        assert factory.call_args.kwargs['daemon'] is enabled
        assert m._thread_settings is policy


@pytest.mark.parametrize('enabled',[False,True])
def test_actual_async_bootstrap_constructor_and_start_consumes_policy(enabled):
    from asha_manager.core import async_loop
    cfg=config({'APP':{'USE_DAEMON_THREADS':enabled}})
    # Constructor expression also requires logger, supplied through bootstrap module globals.
    import asha_manager.app.wiring as bootstrap
    with patch.object(bootstrap,'logger',Mock(),create=True):m=bootstrap_settings('async_manager',cfg)
    fake_loop=Mock()
    with patch.object(async_loop.asyncio,'new_event_loop',return_value=fake_loop),patch.object(async_loop.threading,'Thread') as factory:
        assert m.start() is True
    assert factory.call_args.kwargs['daemon'] is enabled


@pytest.mark.parametrize('enabled',[False,True])
def test_actual_gatt_sequence_spawn_and_gtk_restart_thread_use_policy(enabled):
    from asha_manager.bluetooth.asha_monitor import AshaMonitor
    from asha_manager.gui.gtk_manager import GtkUIManager
    monitor=AshaMonitor.__new__(AshaMonitor)
    monitor._thread_settings=ThreadSettings(enabled)
    monitor._asha_is_running=Mock(return_value=True)
    # Constructor contract: begin_shutdown's process-terminal flag exists
    # on every __init__-built instance (default False = not shutting down).
    monitor._process_exit_pending=False
    monitor.device_manager=Mock();monitor.device_manager.list_connected.return_value=[('mac','aid','primary')]
    with patch('threading.Thread') as factory:assert monitor.fire_gatt_for_all_devices()==1
    assert factory.call_args.kwargs['daemon'] is enabled
    gui=GtkUIManager.__new__(GtkUIManager);gui._thread_settings=ThreadSettings(enabled)
    with patch('threading.Thread') as factory:gui._on_restart_ui(None)
    assert factory.call_args.kwargs['daemon'] is enabled


def test_composition_root_and_nested_owners_forward_the_same_policy():
    tree=ast.parse((ROOT/'app/wiring.py').read_text())
    owners={'ProcessLockManager','AudioCombinerManager','AsyncEventLoopManager','BluetoothManager','HealthMonitor','GtkUIManager','DBusBackend'}
    seen=set()
    for n in ast.walk(tree):
        if isinstance(n,ast.Call) and isinstance(n.func,ast.Name) and n.func.id in owners:
            value=next(k.value for k in n.keywords if k.arg=='thread_settings')
            assert isinstance(value,ast.Name) and value.id=='thread_settings'
            seen.add(n.func.id)
    assert seen==owners
    from asha_manager.bluetooth import manager
    from test_discovery_regex_profile import make_manager
    policy=ThreadSettings(False)
    original=manager.BluetoothManager
    def with_policy(*args,**kwargs):return original(*args,thread_settings=policy,**kwargs)
    with patch.object(manager,'BluetoothManager',side_effect=with_policy):_,_,m=make_manager()
    assert m.scanner._thread_settings is policy
    # Other nested owners are mocks in this fixture, so assert the actual constructor wiring.
    assert m.asha_monitor is not None and m.connection_monitor is not None
    tree=ast.parse((ROOT/'bluetooth/manager.py').read_text())
    for name in ('BluetoothScanner','AshaMonitor','ConnectionMonitor'):
        call=next(n for n in ast.walk(tree) if isinstance(n,ast.Call) and isinstance(n.func,ast.Name) and n.func.id==name)
        arg=next(k.value for k in call.keywords if k.arg=='thread_settings')
        assert ast.unparse(arg)=='self._thread_settings'


def test_factory_precedence_strict_preflight_and_immutable_direct_capture():
    cfg=config({'APP':{'USE_DAEMON_THREADS':True}},argv=['--app-use-daemon-threads'])
    with patch.dict('os.environ',{'ASHA_APP_USE_DAEMON_THREADS':'false'}):p=ThreadSettings.from_config(cfg)
    assert p.use_daemon_threads is False
    source=SimpleNamespace(use_daemon_threads=False);p=ThreadSettings.capture(source);source.use_daemon_threads=True
    assert not p.use_daemon_threads
    with pytest.raises(FrozenInstanceError):p.use_daemon_threads=True
    for bad in (None,1,'false'):
        with pytest.raises(ValueError):ThreadSettings(bad)
    cfg=config({'APP':{'USE_DAEMON_THREADS':'bad'}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch('threading.Thread') as thread:
        with pytest.raises(ValueError):ThreadSettings.from_config(cfg)
        thread.assert_not_called()
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('APP.USE_DAEMON_THREADS')=='session_restart'
    assert ThreadSettings.capture().use_daemon_threads is True


class TestProxyDaemonPolicy(_GLibTestBase):
    def exercise(self, enabled):
        cfg=config({'APP':{'USE_DAEMON_THREADS':enabled},'DBUS':{'AGENT':True}})
        # Actual backend construction forwards the resolved policy to its inert proxy.
        backend=self._mod.DBusBackend(Mock(),cfg,Mock())
        proxy=backend._proxy
        assert proxy._thread_settings.use_daemon_threads is enabled
        cfg._loader._file_data['APP']['USE_DAEMON_THREADS']=not enabled
        with patch.object(self._mod.threading,'Thread') as factory,patch.object(self._mod.time,'sleep'):
            proxy.start_transport()
        assert factory.call_count==2  # Python loop-host and proxy worker, not GLib internals
        assert all(c.kwargs['daemon'] is enabled for c in factory.call_args_list)

    def test_native_false(self):self.exercise(False)
    def test_native_true(self):self.exercise(True)

