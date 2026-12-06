"""Single default-context owner regressions. Native Application.run test in integration/."""
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from test_dbus_proxy_architecture import _GLibTestBase
from test_dbus_lifecycle_optional import lifecycle, manager

class BorrowedContextTests(_GLibTestBase):
    def config(self, agent=True):
        class C:
            def get(self,key,typ,default,cli_key=None, env_key=None):
                if env_key is not None:
                    import os
                    if env_key in os.environ:
                        return os.environ[env_key]
                return agent if key=='DBUS.AGENT' else default
        return C()

    def test_external_constructor_inert_even_with_agent_disabled(self):
        p=self._proxy_cls(self.config(False),Mock(),external_context=True)
        try:
            assert p._worker is None and p._glib_loop is None
            assert p._glib_loop_thread is None
        finally:p.stop()

    def test_external_transport_requires_ready_gtk(self):
        p=self._proxy_cls(self.config(),Mock(),external_context=True)
        try:
            with pytest.raises(RuntimeError,match='GTK must own'):p.start_transport()
            assert p._worker is None and p._glib_loop_thread is None
        finally:p.stop()

    def test_ready_gtk_is_sole_dispatcher_and_not_stopped_by_proxy(self):
        p=self._proxy_cls(self.config(),Mock(),external_context=True)
        owner=Mock();owner.context_is_ready.return_value=True;p.context_owner=owner
        with patch.object(self._mod.GLib,'MainLoop') as loop:
            p.start_transport()
            real=p.wait_for_interface()
            assert real is not None and real.adapter is None
            assert p._glib_loop is None and p._glib_loop_thread is None
            loop.assert_not_called()
            p.stop()
        owner.destroy.assert_not_called()
        assert real.bus.closed


def test_manual_gatt_from_ui_uses_separate_controller():
    o,p=lifecycle(True,False);m=manager(o);m.manual_gatt=Mock()
    o.context_owner=Mock();o.context_owner.is_ui_thread.return_value=True
    m._on_manual_gatt_trigger(SimpleNamespace(volume='0xE0',request_id=2))
    m.manual_gatt.submit.assert_called_once_with('0xE0',2)
    m.gatt.trigger_volume.assert_not_called()
    m._post_connect_executor.submit.assert_not_called()


def test_non_ui_manual_event_uses_same_independent_controller():
    o,p=lifecycle(True,False);m=manager(o);m.manual_gatt=Mock()
    o.context_owner=Mock();o.context_owner.is_ui_thread.return_value=False
    m._on_manual_gatt_trigger(SimpleNamespace(volume='0xE0'))
    m.manual_gatt.submit.assert_called_once_with('0xE0',0)
    m.gatt.trigger_volume.assert_not_called()


def test_cli_optional_agent_receives_gtk_context_owner():
    from asha_manager.bluetooth.lifecycle import BluetoothDBusLifecycle
    from test_dbus_lifecycle_optional import Config
    o=BluetoothDBusLifecycle(Config(**{'DBUS.AGENT':True}),SimpleNamespace(),Mock())
    owner=Mock();o.context_owner=owner
    p=Mock();p.glib_mainloop_available=True
    with patch('asha_manager.bluetooth.backend.dbus.DbusProxy',return_value=p) as factory:
        o.start()
    factory.assert_called_once_with(o.config,o.logger,external_context=True)
    assert p.context_owner is owner
    p.register_lifecycle_agent.assert_called_once()

