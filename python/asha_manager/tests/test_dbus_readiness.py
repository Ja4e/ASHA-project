from unittest.mock import Mock
from test_dbus_proxy_architecture import _GLibTestBase


class BackendReadinessTests(_GLibTestBase):
    def iface(self):
        dev,calls=self._make_device_obj()
        iface=self._make_iface(dev)
        iface._adapter_properties=Mock(return_value={'Powered':False,'PowerState':'off-enabling'})
        return iface

    def test_async_connect_off_never_resolves_or_submits(self):
        iface=self.iface();iface.resolve_device_path=Mock();iface._begin_call=Mock();done=Mock()
        iface.begin_connect_device('AA',done)
        done.assert_called_once_with(False,None)
        iface.resolve_device_path.assert_not_called();iface._begin_call.assert_not_called()

    def test_sync_connect_off_never_resolves(self):
        iface=self.iface();iface.resolve_device_path=Mock()
        self.assertFalse(iface.connect_device('AA'))
        iface.resolve_device_path.assert_not_called()

    def test_cached_devices_not_dispatched_while_off(self):
        iface=self.iface();iface.get_devices=Mock(return_value={'AA':'known cached device'})
        self.assertFalse(iface.start_scan())
        self.assertEqual(iface.get_scan_devices(),{})
        iface.get_devices.assert_not_called()

    def test_on_notification_does_not_invalidate_acquired_session(self):
        iface=self.iface();session=iface._discovery_session();session.owned=True
        iface._adapter_changed('org.bluez.Adapter1',{'Powered':True,'PowerState':'on'},[])
        self.assertTrue(session.owned)

    def test_off_notification_invalidates_session(self):
        iface=self.iface();session=iface._discovery_session();session.owned=True
        iface._adapter_changed('org.bluez.Adapter1',{'Powered':False},[])
        self.assertFalse(session.owned)

    def test_owner_change_invalidates_caches_and_adapter(self):
        iface=self.iface();session=iface._discovery_session();session.owned=True
        iface._device_paths['aa']='old';iface._char_paths[('aa','uuid')]='old'
        iface._bluez_owner_changed('org.bluez',':1.1',':1.2')
        self.assertFalse(session.owned);self.assertTrue(iface._adapter_refresh_needed)
        self.assertEqual(iface._device_paths,{});self.assertEqual(iface._char_paths,{})

