"""MAINT-015: duplicated default literals across independent registry keys.

Two pairs of settings deliberately share one literal value:

* ``GATT.VOLUME_ID`` and ``GTK.GATT.VOLUME_ID`` -- the same ASHA volume
  characteristic UUID, referenced by the automatic poke path and the GTK
  manual-GATT helper respectively;
* ``CONTROLLER.GNOME_RFKILL_SERVICE`` and ``CONTROLLER.GNOME_RFKILL_IFACE``
  -- the SettingsDaemon-Rfkill well-known name is also its interface name.

The keys are independent settings: no code keeps the values in sync, so a
future edit of one side alone would go unnoticed until the two consumers
disagree.  This test pins the intended equality so such a drift becomes a
reviewed decision instead of an accident.  The coupling is deliberately
minimal: only the two documented pairs are asserted, with no assumptions
about surrounding defaults or formatting.
"""
from asha_manager.config.defaults import DEFAULTS


def test_gatt_volume_uuid_is_shared_by_the_automatic_and_gtk_paths():
    assert DEFAULTS['GATT']['VOLUME_ID'] == DEFAULTS['GTK']['GATT']['VOLUME_ID']


def test_gnome_rfkill_service_and_iface_share_the_dbus_name():
    assert (DEFAULTS['CONTROLLER']['GNOME_RFKILL_SERVICE']
            == DEFAULTS['CONTROLLER']['GNOME_RFKILL_IFACE'])
