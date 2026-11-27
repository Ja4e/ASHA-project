"""DeviceManager.is_full: only application-managed devices occupy a slot."""
from unittest.mock import Mock

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from asha_manager.core.state import RuntimeState
from asha_manager.process.device_manager import DeviceManager


def make(max_devices=2):
    cfg = ConfigResolver(ConfigLoader({}, file_data={'APP': {'MAX_DEVICES': max_devices}}), DEFAULTS)
    return DeviceManager(cfg, Mock(), Mock(), RuntimeState())


def test_not_full_until_every_slot_is_taken():
    dm = make(2)
    assert not dm.is_full()
    dm.add('AA:00', 'Aid', 'primary', '0x00')
    assert not dm.is_full()
    dm.add('AA:01', 'Aid', 'secondary', '0x00')
    assert dm.is_full()


def test_pending_connection_holds_a_slot_and_releasing_frees_it():
    dm = make(1)
    assert dm.reserve_slot('AA:00', 'primary')
    assert dm.is_full()
    dm.release_slot('AA:00')
    assert not dm.is_full()


def test_disconnect_frees_the_slot():
    dm = make(1)
    dm.add('AA:00', 'Aid', 'primary', '0x00')
    assert dm.is_full()
    dm.remove('AA:00')
    assert not dm.is_full()
