"""Confirmations, not ReadValue or configured defaults, initialize the GUI."""
from unittest.mock import Mock
from asha_manager.bluetooth.gatt_applied import GattAppliedValueController
from asha_manager.core.events import GattOperationResult
from test_manual_gtk_gatt import make, MAC
from test_gatt_readback import make_ui, deliver


def setup():
    manual, backend, devices, _ = make()
    rows=[]
    manual.events.subscribe('GattAppliedValueUpdated',lambda e: rows.append(e.rows))
    controller=GattAppliedValueController(manual.config,backend,devices,manual.events,Mock())
    return manual,backend,devices,controller,rows


def write_event(manual, value='0xE0', outcome='BACKEND_CONFIRMED', operation='write', uuid=None):
    uuid=uuid or manual.config.get('GTK.GATT.VOLUME_ID',str,'')
    manual.events.publish(GattOperationResult(outcome=outcome,operation=operation,
        source='asha-streaming',mac=MAC,uuid=uuid,requested_value=value))


def test_automatic_write_after_failed_read_would_fill_without_any_read():
    m,b,d,c,rows=setup();ui=make_ui()
    try:
        c.start();c.open_window()
        deliver(ui,rows[-1])();ui._gatt_volume_entry.set_text.assert_not_called()
        write_event(m)
        deliver(ui,rows[-1])();ui._gatt_volume_entry.set_text.assert_called_once_with('0xE0')
        b.read_characteristic.assert_not_called();b.write_manual_characteristic.assert_not_called()
    finally:c.shutdown();m.shutdown()


def test_cache_ignores_unconfirmed_read_and_wrong_characteristic():
    m,b,d,c,rows=setup()
    try:
        c.start();c.open_window()
        write_event(m,outcome='UNCONFIRMED')
        write_event(m,outcome='READBACK_OBTAINED',operation='read')
        write_event(m,uuid='1234')
        assert rows[-1][0].value is None
        write_event(m)
        write_event(m,value='0xD0',outcome='UNCONFIRMED')
        assert rows[-1][0].value==b'\xe0'
        b.read_characteristic.assert_not_called()
    finally:c.shutdown();m.shutdown()


def test_manual_write_and_reopen_use_latest_applied_value():
    m,b,d,c,rows=setup()
    try:
        c.start();c.open_window();m.start()
        m.submit('0xD0',17).result(2)
        assert rows[-1][0].value==b'\xd0'
        c.close_window();write_event(m,value='0xC0');c.open_window()
        assert rows[-1][0].value==b'\xc0'
        c.pause();c.start();assert rows[-1][0].value==b'\xc0'
        b.read_characteristic.assert_not_called()
    finally:c.shutdown();m.shutdown()


def test_confirmed_values_for_multiple_devices_stay_distinct():
    m,b,d,c,rows=setup()
    d.list_connected.return_value=[(MAC,'A','primary'),('BB','B','secondary')]
    try:
        c.start();c.open_window();write_event(m)
        m.events.publish(GattOperationResult(outcome='BACKEND_CONFIRMED',operation='write',
            mac='BB',uuid=m.config.get('GTK.GATT.VOLUME_SEC_ID',str,''),requested_value='0xD0'))
        assert [r.value for r in rows[-1]]==[b'\xe0',b'\xd0']
        ui=make_ui();deliver(ui,rows[-1])()
        ui._gatt_volume_entry.set_text.assert_not_called()
        ui._gatt_volume_entry.set_placeholder_text.assert_called_with('Different device values')
    finally:c.shutdown();m.shutdown()


def test_no_default_no_previous_session_assumption_and_no_overwritten_edit():
    m,b,d,c,rows=setup();ui=make_ui()
    try:
        c.start();c.open_window();assert rows[-1][0].value is None
        ui._on_gatt_entry_changed(ui._gatt_volume_entry)
        write_event(m);deliver(ui,rows[-1])()
        ui._gatt_volume_entry.set_text.assert_not_called()
        c.shutdown();write_event(m,value='0xD0')
        assert rows[-1][0].value==b'\xe0'
    finally:c.shutdown();m.shutdown()

