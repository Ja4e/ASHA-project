"""Connection admission/worker settings at actual semaphore/executor call sites."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import threading
import pytest
from asha_manager.config.settings import ConnectionWorkerSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth import connector as cm, reconnect as rm
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield


def ready(owner):
    owner._reject_reason = Mock(return_value=None)
    owner.device_manager.is_connected.return_value = False
    owner.device_manager.reserve_slot.return_value = True
    owner._connection_delay.is_active.return_value = False
    owner._adopt_if_already_connected = Mock(return_value=False)
    owner._live_primary_mac = Mock(return_value=None)
    owner._connect_device = Mock(return_value=False)

@pytest.mark.parametrize('capacity', [1, 2, 5])
def test_nondefault_foreground_capacity_reaches_real_semaphore(capacity):
    settings = _settings(max_concurrent_connect_attempts=capacity, semaphore_timeout=0)
    owner = make_connector(settings); ready(owner)
    force_fields(settings, max_concurrent_connect_attempts=30)
    for _ in range(capacity): assert owner._connect_semaphore.acquire(blocking=False)
    assert not owner._connect_semaphore.acquire(blocking=False)
    assert not owner.handle_device_found('AA:BB:CC:DD:EE:FF', 'Aid')
    owner._connect_device.assert_not_called()
    owner.device_manager.release_slot.assert_called_once()
    assert not owner._connection_attempts
    for _ in range(capacity): owner._connect_semaphore.release()
    assert owner._connect_semaphore.acquire(blocking=False)
    owner._connect_semaphore.release()

@pytest.mark.parametrize('timeout', [0, .17])
def test_semaphore_wait_consumer_uses_snapshot_and_refuses_without_connect(timeout):
    settings = _settings(semaphore_timeout=timeout)
    owner = make_connector(settings); ready(owner)
    force_fields(settings, semaphore_timeout=9)
    semaphore = Mock(); semaphore.acquire.return_value = False
    owner._connect_semaphore = semaphore
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        assert not owner.handle_device_found('AA:BB:CC:DD:EE:FF', 'Aid')
    semaphore.acquire.assert_called_once_with(timeout=timeout)
    semaphore.release.assert_not_called()
    owner.device_manager.release_slot.assert_called_once()
    owner._connect_device.assert_not_called()

@pytest.mark.parametrize('workers', [1, 3, 7])
def test_reconnect_executor_construction_and_submission_use_captured_capacity(workers):
    cfg = config({'APP': {'RECONNECT_POOL_MAX_WORKERS': workers}})
    settings = bootstrap_settings('reconnect_settings', cfg)
    with patch.object(rm, 'ThreadPoolExecutor') as pool:
        owner = rm.SecondaryReconnectionManager(settings, Mock(), Mock(), Mock(), Mock())
        force_fields(settings, pool_max_workers=99)
        cfg._loader._file_data['APP']['RECONNECT_POOL_MAX_WORKERS'] = 100
        with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
            owner.start('AA', 'Aid')
        pool.assert_called_once_with(max_workers=workers)
        submitted = pool.return_value.submit.call_args.args
        assert submitted[0] == owner._worker and submitted[1:3] == ('AA', 'Aid')
        assert owner._worker_settings.pool_max_workers == workers

@pytest.mark.parametrize('field,bad', [
    ('max_concurrent_connect_attempts', 0), ('max_concurrent_connect_attempts', True),
    ('max_concurrent_connect_attempts', 1.5), ('max_concurrent_connect_attempts', 33),
    ('pool_max_workers', 0), ('pool_max_workers', False), ('pool_max_workers', 2.5),
    ('semaphore_timeout', True), ('semaphore_timeout', -1), ('semaphore_timeout', float('inf')),
])
def test_invalid_typed_profile_before_owner_resources(field,bad):
    settings = _settings()
    if field != 'pool_max_workers':
        force_fields(settings, **{field: bad})
        with patch.object(cm.threading, 'Semaphore') as semaphore:
            with pytest.raises(ValueError): make_connector(settings)
        semaphore.assert_not_called()
    else:
        settings = bootstrap_settings('reconnect_settings', config()); force_fields(settings, pool_max_workers=bad)
        with patch.object(rm, 'ThreadPoolExecutor') as executor, patch.object(rm.threading, 'Lock') as lock:
            with pytest.raises(ValueError): rm.SecondaryReconnectionManager(settings, Mock(), Mock(), Mock(), Mock())
        executor.assert_not_called(); lock.assert_not_called()

@pytest.mark.parametrize('key,bad', [('MAX_CONCURRENT_CONNECT_ATTEMPTS', 2.5),
    ('RECONNECT_POOL_MAX_WORKERS', 2.5), ('RECONNECT_POOL_MAX_WORKERS', 0),
    ('CONNECT_SEMAPHORE_TIMEOUT', 'nan'), ('CONNECT_SEMAPHORE_TIMEOUT', threading.TIMEOUT_MAX*2)])
def test_invalid_source_preflight_and_bootstrap(key,bad):
    cfg = config({'APP': {key: bad}})
    assert any('APP.'+key in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    name = 'reconnect_settings' if key == 'RECONNECT_POOL_MAX_WORKERS' else 'connector_settings'
    with pytest.raises(ValueError): ConnectionWorkerSettings.capture(bootstrap_settings(name, cfg))


def test_precedence_overlay_and_restart_classification():
    cfg = config({'APP': {'RECONNECT_POOL_MAX_WORKERS': 3}}, ['--app-reconnect-pool-max-workers=2'])
    with patch.dict('os.environ', {'ASHA_APP_RECONNECT_POOL_MAX_WORKERS': '1'}): old = ConnectionWorkerSettings.from_config(cfg)
    assert old.pool_max_workers == 1
    assert ConnectionWorkerSettings.from_config(cfg).pool_max_workers == 2
    overlay = SessionConfig(cfg); overlay.set('APP.RECONNECT_POOL_MAX_WORKERS', 5)
    assert ConnectionWorkerSettings.from_config(overlay).pool_max_workers == 5
    with pytest.raises(FrozenInstanceError): old.pool_max_workers = 3
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for key, _ in old.CONFIG_KEYS.values(): assert handler.classify(key) == 'session_restart'

