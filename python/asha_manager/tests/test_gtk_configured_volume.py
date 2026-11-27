"""GTK prefills the resolved automatic value, not evidence of a write."""
from unittest.mock import patch
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from test_gatt_readback import make_ui


def test_prefill_automatic_file_value_not_manual_default():
    ui = make_ui()
    ui.config = ConfigResolver(ConfigLoader({}, file_data={
        'GATT': {'VOLUME_VALUE': '0xe0'},
        'GTK': {'GATT': {'VOLUME_VALUE': '0xff'}}}), DEFAULTS)
    with patch.dict('os.environ', {}, clear=True):
        # Resolved once (normally in __init__), then used per window.
        ui._configured_gatt_volume = ui.configured_gatt_volume(ui.config)
        ui._initialize_gatt_config_value()
    ui._gatt_volume_entry.set_text.assert_called_once_with('0xE0')
    assert ui._gatt_entry_initialized and not ui._gatt_entry_edited


def test_prefill_env_override_without_waiting_for_write():
    ui = make_ui()
    ui.config = ConfigResolver(ConfigLoader({}, file_data={
        'GATT': {'VOLUME_VALUE': '0xe0'}}), DEFAULTS)
    with patch.dict('os.environ', {'ASHA_GATT_VOLUME_VALUE': '0xc0'}, clear=True):
        # Resolved once (normally in __init__), then used per window.
        ui._configured_gatt_volume = ui.configured_gatt_volume(ui.config)
        ui._initialize_gatt_config_value()
    ui._gatt_volume_entry.set_text.assert_called_once_with('0xC0')


def test_invalid_config_does_not_claim_an_applied_value():
    ui = make_ui()
    ui.config = ConfigResolver(ConfigLoader({}, file_data={
        'GATT': {'VOLUME_VALUE': 'invalid'}}), DEFAULTS)
    with patch.dict('os.environ', {}, clear=True):
        # Resolved once (normally in __init__), then used per window.
        ui._configured_gatt_volume = ui.configured_gatt_volume(ui.config)
        ui._initialize_gatt_config_value()
    ui._gatt_volume_entry.set_text.assert_called_once_with('')
    ui._gatt_volume_entry.set_placeholder_text.assert_called_with('Invalid configured volume')

