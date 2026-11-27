#!/usr/bin/env python3
"""Hardware discovery (sysfs), profile schema/matching/selection and the profile tier
of the configuration precedence: ENV > CLI > user JSON > hardware profile > defaults.

Discovery runs against synthetic sysfs trees built in tmp_path (real directory layout:
devices under ``devices/``, ``bus/*/devices`` symlinks, ``driver`` symlinks), so nothing
depends on the machine running the tests. Not covered: real hardware.
"""
import copy
import json
import os
from pathlib import Path
from unittest.mock import patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, profile_excluded
from asha_manager.config.settings import HardwareProfileSettings
from asha_manager.hardware import profiles as hp
from asha_manager.hardware import sysfs

WIFI = {'bus': 'pci', 'vendor': '8086', 'device': '7e40', 'subsystem_vendor': '8086', 'subsystem_device': '0094'}
BT = {'bus': 'usb', 'vendor': '8087', 'device': '0033'}
KEY = 'ASHA_CONTROL.RESTART_AFTER_STOP'


class FakeSysfs:
    def __init__(self, root: Path):
        self.root = root
        for sub in ('bus/pci/devices', 'bus/pci/drivers', 'bus/usb/devices', 'devices'):
            (root / sub).mkdir(parents=True, exist_ok=True)

    def _device(self, bus, name, parent, attributes, driver=None):
        directory = self.root / 'devices' / parent / name
        directory.mkdir(parents=True, exist_ok=True)
        for attribute, value in attributes.items():
            if value is not None:
                (directory / attribute).write_text(value + '\n')
        link = self.root / 'bus' / bus / 'devices' / name
        if not link.is_symlink():
            link.symlink_to(directory)
        if driver:
            drivers = self.root / 'bus' / bus / 'drivers' / driver
            drivers.mkdir(parents=True, exist_ok=True)
            (directory / 'driver').symlink_to(drivers)
        return directory

    def pci(self, address, vendor, device, subsystem=('8086', '0094'), cls='0x028000', revision='0x1a',
            driver=None, ieee80211=False, parent='pci0000:00'):
        attributes = {'vendor': '0x' + vendor, 'device': '0x' + device, 'class': cls, 'revision': revision,
                      'subsystem_vendor': None if subsystem is None else '0x' + subsystem[0],
                      'subsystem_device': None if subsystem is None else '0x' + subsystem[1]}
        directory = self._device('pci', address, parent, attributes, driver)
        if ieee80211:
            (directory / 'ieee80211' / 'phy0').mkdir(parents=True)
        return directory

    def usb(self, name, vendor, product, bcd='0001', device_class='e0', interfaces=(('e0', '01', '01', 'btusb'),),
            parent='pci0000:00/0000:00:14.0/usb3', subclass='01', protocol='01'):
        directory = self._device('usb', name, parent, {
            'idVendor': vendor, 'idProduct': product, 'bcdDevice': bcd,
            'bDeviceClass': device_class, 'bDeviceSubClass': subclass, 'bDeviceProtocol': protocol})
        for number, (cls, sub, proto, driver) in enumerate(interfaces):
            self._device('usb', f'{name}:1.{number}', f'{parent}/{name}',
                         {'bInterfaceClass': cls, 'bInterfaceSubClass': sub, 'bInterfaceProtocol': proto}, driver)
        return directory


@pytest.fixture
def fake(tmp_path):
    return FakeSysfs(tmp_path / 'sys')


def inventory(wifi=(), bluetooth=()):
    return sysfs.HardwareInventory(wifi=tuple(wifi), bluetooth=tuple(bluetooth))


def device(bus, **ids):
    return sysfs.DiscoveredDevice(bus=bus, ids=tuple(sorted(ids.items())), driver=None, detected_by=('test',))


def profile_file(entries, settings=None, priority=0, name='p'):
    return copy.deepcopy({'profiles': {name: {'priority': priority, 'match_any': entries,
                                              'settings': settings or {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}}}})


# ---------------------------------------------------------------- sysfs discovery

@pytest.mark.parametrize('raw,width,expected', [
    ('0x8086', 4, '8086'), ('7E40', 4, '7e40'), ('  0x1A\n', 2, '1a'), ('a', 4, '000a'), ('0X0033', 4, '0033'),
    ('', 4, None), (None, 4, None), ('12345', 4, None), ('xyz', 4, None), ('0x', 4, None), (8086, 4, None),
])
def test_hex_ids_are_normalized_and_bad_input_is_none(raw, width, expected):
    assert sysfs.normalize_hex(raw, width) == expected


def test_wifi_is_recognized_by_ieee80211_class_or_driver_and_ethernet_is_not(fake):
    fake.pci('0000:00:14.3', '8086', '7E40', ieee80211=True, cls='0x028000')
    fake.pci('0000:01:00.0', '10ec', '8852', cls='0x020000', driver='rtw89_8852ae')
    fake.pci('0000:02:00.0', '168c', '0036', cls='0x028000')
    fake.pci('0000:03:00.0', '8086', '15f3', cls='0x020000', driver='igc')
    found = sysfs.discover_wifi(fake.root)
    assert [d.value('vendor') + ':' + d.value('device') for d in found] == ['8086:7e40', '10ec:8852', '168c:0036']
    assert [d.detected_by for d in found] == [('ieee80211', 'class'), ('driver',), ('class',)]
    first = found[0]
    assert dict(first.ids) == {'vendor': '8086', 'device': '7e40', 'subsystem_vendor': '8086',
                               'subsystem_device': '0094', 'revision': '1a', 'class': '028000'}


def test_wifi_with_missing_or_malformed_ids_is_skipped_and_missing_subsystem_stays_missing(fake):
    fake.pci('0000:00:14.3', '8086', '7e40', subsystem=None, ieee80211=True)
    broken = fake.pci('0000:01:00.0', '8086', '2725', ieee80211=True)
    (broken / 'vendor').write_text('garbage\n')
    found = sysfs.discover_wifi(fake.root)
    assert len(found) == 1 and found[0].value('subsystem_vendor') is None and found[0].value('device') == '7e40'


def test_unreadable_attribute_dangling_link_and_vanished_device_are_safe(fake):
    gone = fake.pci('0000:00:14.3', '8086', '7e40', ieee80211=True)
    (gone / 'device').unlink()
    (gone / 'device').mkdir()                         # reading a directory as text fails
    (fake.root / 'bus/pci/devices/0000:09:00.0').symlink_to(fake.root / 'devices/not-there')
    assert sysfs.discover_wifi(fake.root) == ()
    assert sysfs.discover_usb_bluetooth(fake.root) == ()
    assert sysfs.discover_wifi(fake.root / 'no-such-root') == ()


def test_usb_bluetooth_by_interface_class_driver_or_device_class(fake):
    fake.usb('3-10', '8087', '0033')                                                   # interface triplet
    fake.usb('3-2', '0bda', 'b00b', device_class='00', interfaces=(('e0', '01', '01', None),))
    fake.usb('3-3', '0a12', '0001', device_class='ef', interfaces=(('ff', 'ff', 'ff', 'btusb'),))   # driver only
    fake.usb('3-4', '1111', '2222', interfaces=())                                     # device class, no interfaces
    found = sysfs.discover_usb_bluetooth(fake.root)
    assert {d.value('vendor') + ':' + d.value('device'): d.detected_by for d in found} == {
        '8087:0033': ('interface-class', 'driver'), '0bda:b00b': ('interface-class',),
        '0a12:0001': ('driver',), '1111:2222': ('device-class',)}


def test_other_wireless_controllers_and_other_usb_devices_are_not_bluetooth(fake):
    fake.usb('3-5', '1234', '0001', subclass='02', interfaces=(('e0', '02', '01', None),))     # e0 but not 01/01
    fake.usb('3-6', '046d', 'c52b', device_class='00', interfaces=(('03', '01', '02', 'usbhid'),))
    assert sysfs.discover_usb_bluetooth(fake.root) == ()


def test_interfaces_of_a_similarly_named_device_are_never_mixed(fake):
    fake.usb('3-1', '046d', 'c52b', device_class='00', interfaces=(('03', '01', '02', 'usbhid'),))
    fake.usb('3-10', '8087', '0033', device_class='00', interfaces=(('e0', '01', '01', 'btusb'),))
    assert [d.value('vendor') for d in sysfs.discover_usb_bluetooth(fake.root)] == ['8087']


def test_identity_is_ids_not_paths(fake, tmp_path):
    fake.usb('3-10', '8087', '0033')
    other = FakeSysfs(tmp_path / 'other')
    other.usb('1-4', '8087', '0033', parent='pci0000:00/0000:00:0d.0/usb1')
    a, b = sysfs.discover_usb_bluetooth(fake.root)[0], sysfs.discover_usb_bluetooth(other.root)[0]
    assert a.path != b.path and a.identity == b.identity and a == b


def test_inventory_is_scanned_once_per_root_unless_refreshed(fake):
    fake.pci('0000:00:14.3', '8086', '7e40', ieee80211=True)
    with patch.object(sysfs, 'discover', wraps=sysfs.discover) as scan:
        sysfs._cache.clear()
        first = sysfs.get_inventory(fake.root)
        assert sysfs.get_inventory(fake.root) is first and scan.call_count == 1
        sysfs.get_inventory(fake.root, refresh=True)
        assert scan.call_count == 2
    sysfs._cache.clear()


def test_physical_relation_proves_only_ancestry(fake):
    wifi = fake.pci('0000:00:14.3', '8086', '7e40', ieee80211=True)
    fake.usb('3-10', '8087', '0033')
    sibling = sysfs.discover_usb_bluetooth(fake.root)[0]
    w = sysfs.discover_wifi(fake.root)[0]
    assert sysfs.physical_relation(w, sibling) == 'unverified'          # shared host bridge proves nothing
    child_dir = fake.usb('4-1', '8087', '0034', parent='pci0000:00/0000:00:14.3')
    child = [d for d in sysfs.discover_usb_bluetooth(fake.root) if d.value('device') == '0034'][0]
    assert wifi.exists() and sysfs.physical_relation(w, child) == 'ancestor' and child_dir.exists()


# ---------------------------------------------------------------- schema validation

def valid(entries=None, **extra):
    return profile_file(entries or [{'wifi': WIFI, 'bluetooth': BT}], **extra)


def errors_of(data):
    with pytest.raises(hp.ProfileError) as info:
        hp.parse_profiles(data)
    return info.value.errors


def test_the_documented_example_parses_with_normalized_ids():
    data = {'profiles': {'intel_ax211': {'match_any': [
        {'wifi': {'bus': 'pci', 'vendor': '0x8086', 'device': '7E40', 'subsystem_vendor': '8086', 'subsystem_device': '0094'},
         'bluetooth': {'bus': 'usb', 'vendor': '8087', 'device': '0033'}},
        {'wifi': {'bus': 'pci', 'vendor': '8086', 'device': '2725'}, 'bluetooth': {'bus': 'usb', 'vendor': '8087', 'device': '0033'}}],
        'settings': {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}}}}
    profile = hp.parse_profiles(data)['intel_ax211']
    assert len(profile.match_any) == 2
    assert dict(profile.match_any[0].wifi.fields)['device'] == '7e40' and profile.match_any[0].wifi.bus == 'pci'
    assert profile.priority == 0 and profile.settings == {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}


@pytest.mark.parametrize('mutate,fragment', [
    (lambda d: d.update(extra=1), 'unknown top-level field'),
    (lambda d: d['profiles'].update({'bad name': d['profiles']['p']}), 'invalid profile name'),
    (lambda d: d['profiles']['p'].update(color='red'), 'unknown field'),
    (lambda d: d['profiles']['p'].pop('match_any'), 'match_any: must be a non-empty list'),
    (lambda d: d['profiles']['p'].update(match_any=[]), 'match_any: must be a non-empty list'),
    (lambda d: d['profiles']['p'].pop('settings'), 'settings: missing'),
    (lambda d: d['profiles']['p'].update(priority=True), 'priority'),
    (lambda d: d['profiles']['p'].update(priority=5000), 'priority'),
    (lambda d: d['profiles']['p']['match_any'][0]['wifi'].update(vendor=8086), 'hex digits'),
    (lambda d: d['profiles']['p']['match_any'][0]['wifi'].update(vendor='12345'), 'hex digits'),
    (lambda d: d['profiles']['p']['match_any'][0]['wifi'].update(device='zz'), 'hex digits'),
    (lambda d: d['profiles']['p']['match_any'][0]['wifi'].update(bus='usb'), 'only "pci"'),
    (lambda d: d['profiles']['p']['match_any'][0]['bluetooth'].update(bus='pci'), 'only "usb"'),
    (lambda d: d['profiles']['p']['match_any'][0]['bluetooth'].update(name='Intel'), 'unknown field'),
    (lambda d: d['profiles']['p']['match_any'][0].update(wifi={}), 'at least one identifier'),
    (lambda d: d['profiles']['p']['match_any'][0].update(wifi={'bus': 'pci'}), 'at least one identifier'),
    (lambda d: d['profiles']['p']['match_any'].append({}), 'needs "wifi" and/or "bluetooth"'),
    (lambda d: d['profiles']['p']['match_any'].append('x'), 'must be an object'),
])
def test_invalid_definitions_are_reported_with_their_location(mutate, fragment):
    data = copy.deepcopy(valid())
    mutate(data)
    assert any(fragment in line for line in errors_of(data)), errors_of(data)


def test_root_must_be_an_object_with_a_profiles_object():
    assert 'root must be an object' in errors_of([])[0]
    assert '"profiles" must be an object' in errors_of({'profiles': []})[0]


def test_every_problem_is_reported_together():
    data = valid()
    data['profiles']['p']['priority'] = 'x'
    data['profiles']['p']['match_any'][0]['wifi']['vendor'] = 'q'
    data['profiles']['p']['settings'] = {'NO': {'SUCH': 1}}
    assert len(errors_of(data)) >= 3


@pytest.mark.parametrize('settings,fragment', [
    ({'NOT_A_SECTION': {'X': 1}}, 'unknown setting'),
    ({'ASHA_CONTROL': {'NO_SUCH_KEY': 1}}, 'unknown setting'),
    ({'ASHA_CONTROL': 'x'}, 'expected section object'),
    ({'ASHA_CONTROL': {'RESTART_AFTER_STOP': 'banana'}}, 'RESTART_AFTER_STOP'),
    ({'ASHA_CONTROL': {'STOP_MIN_PAUSE_SECONDS': -5}}, 'STOP_MIN_PAUSE_SECONDS'),
    ({'HARDWARE_PROFILES': {'ENABLED': True}}, 'cannot be set by a profile'),
    ({'APP': {'CONFIG_PATH': '/x'}}, 'cannot be set by a profile'),
    ({'ENV': {'PREFIX': 'X'}}, 'cannot be set by a profile'),
    (['list'], 'must be an object'),
])
def test_profile_settings_are_validated_like_configuration(settings, fragment):
    assert any(fragment in line for line in errors_of(profile_file([{'wifi': WIFI}], settings=settings))), settings


def test_settings_validation_ignores_the_environment_and_accepts_canonical_spellings():
    data = profile_file([{'wifi': WIFI}], settings={'ASHA': {'STREAM': {'CONTROL': {'RECOVERY': {'RESTART_AFTER_STOP': True}}}}})
    with patch.dict('os.environ', {'ASHA_ASHA_CONTROL_RESTART_AFTER_STOP': 'not-a-bool',
                                   'ASHA_ASHA_STREAM_CONTROL_RECOVERY_RESTART_AFTER_STOP': 'not-a-bool'}):
        assert 'p' in hp.parse_profiles(data)


# ---------------------------------------------------------------- matching and selection

def parsed(entries, **kw):
    return hp.parse_profiles(profile_file(entries, **kw))['p']


def test_each_entry_needs_all_of_its_fields_and_any_entry_activates_once():
    profile = parsed([{'wifi': WIFI, 'bluetooth': BT},
                      {'wifi': {'bus': 'pci', 'vendor': '8086', 'device': '2725'}, 'bluetooth': BT}])
    both = inventory([device('pci', vendor='8086', device='2725')], [device('usb', vendor='8087', device='0033')])
    assert hp.match_profile(profile, both)[0] is True
    first = inventory([device('pci', vendor='8086', device='7e40', subsystem_vendor='8086', subsystem_device='0094')],
                      [device('usb', vendor='8087', device='0033')])
    assert hp.match_profile(profile, first)[0] is True
    wrong_bt = inventory(first.wifi, [device('usb', vendor='8087', device='9999')])
    assert hp.match_profile(profile, wrong_bt)[0] is False


def test_omitted_fields_impose_nothing_but_specified_fields_must_match():
    wifi_only = parsed([{'wifi': {'vendor': '8086'}}])
    assert hp.match_profile(wifi_only, inventory([device('pci', vendor='8086', device='abcd')]))[0]
    assert not hp.match_profile(wifi_only, inventory([device('pci', vendor='10ec', device='abcd')]))[0]


def test_a_missing_observed_value_never_satisfies_a_specified_one():
    spec = parsed([{'wifi': {'vendor': '8086', 'subsystem_vendor': '8086'}}])
    assert not hp.match_profile(spec, inventory([device('pci', vendor='8086', device='7e40')]))[0]


def test_bus_is_part_of_the_requirement():
    spec = parsed([{'wifi': {'bus': 'pci', 'vendor': '8086'}}])
    assert not hp.match_profile(spec, inventory([device('usb', vendor='8086', device='1')]))[0]


def test_both_sides_must_be_present_for_a_two_sided_entry():
    spec = parsed([{'wifi': WIFI, 'bluetooth': BT}])
    only_wifi = inventory([device('pci', **{k: v for k, v in WIFI.items() if k != 'bus'})])
    assert not hp.match_profile(spec, only_wifi)[0]


def test_ambiguous_pairing_is_skipped_with_a_diagnostic_never_guessed():
    spec = parsed([{'wifi': {'vendor': '8086'}, 'bluetooth': {'vendor': '8087'}}])
    wifi = [device('pci', vendor='8086', device='7e40')]
    two_bt = [device('usb', vendor='8087', device='0033'), device('usb', vendor='8087', device='0033', bcd_device='0002')]
    matched, notes = hp.match_profile(spec, inventory(wifi, two_bt))
    assert matched is False and 'ambiguous pairing' in notes[0] and 'cannot be verified' in notes[0]
    matched, notes = hp.match_profile(spec, inventory(wifi, two_bt[:1]))
    assert matched is True and 'physical association is unverified' in notes[0]


def test_a_single_sided_entry_needs_no_pairing_even_with_several_devices():
    spec = parsed([{'bluetooth': {'vendor': '8087'}}])
    assert hp.match_profile(spec, inventory(bluetooth=[device('usb', vendor='8087', device='1'), device('usb', vendor='8087', device='2')]))[0]


def make_profiles(**priorities):
    data = {'profiles': {name: {'priority': prio, 'match_any': [{'wifi': {'vendor': '8086'}}],
                                'settings': {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}} for name, prio in priorities.items()}}
    return hp.parse_profiles(data)


WIFI_PRESENT = inventory([device('pci', vendor='8086', device='7e40')])


def test_one_matching_profile_is_selected_and_none_matching_selects_nothing():
    assert hp.select_profile(make_profiles(a=0), WIFI_PRESENT).selected.name == 'a'
    assert hp.select_profile(make_profiles(a=0), inventory()).selected is None


def test_priority_decides_and_json_order_does_not():
    for names in (('low', 'high'), ('high', 'low')):
        profiles = hp.parse_profiles({'profiles': {n: {'priority': 5 if n == 'high' else 1, 'match_any': [{'wifi': {'vendor': '8086'}}],
                                                       'settings': {}} for n in names}})
        selection = hp.select_profile(profiles, WIFI_PRESENT)
        assert selection.selected.name == 'high' and selection.matched == ('high', 'low')


def test_equal_priority_is_rejected_not_resolved_by_order():
    for names in (('a', 'b'), ('b', 'a')):
        selection = hp.select_profile(make_profiles(**{n: 3 for n in names}), WIFI_PRESENT)
        assert selection.selected is None
        assert any(level == 'warning' and 'priority 3' in text and 'a, b' in text for level, text in selection.messages)


def test_profiles_are_never_merged():
    selection = hp.select_profile(make_profiles(a=1, b=2), WIFI_PRESENT)
    assert selection.selected.name == 'b'


# ---------------------------------------------------------------- the profile stage (files, paths, no-op when off)

def settings_for(enabled=True, path=''):
    return HardwareProfileSettings(enabled=enabled, config_path=path)


def test_disabled_touches_neither_sysfs_nor_the_filesystem(tmp_path):
    with patch.object(hp, 'get_inventory', side_effect=AssertionError('scanned')), \
         patch('builtins.open', side_effect=AssertionError('opened')), \
         patch('os.makedirs', side_effect=AssertionError('created')):
        result = hp.resolve_hardware_profile(settings_for(False), str(tmp_path / 'config.json'))
    assert result.settings == {} and result.selected is None and result.messages == []


def test_default_and_relative_paths_are_deterministic_and_never_cwd_based(tmp_path, monkeypatch):
    config = str(tmp_path / 'cfg' / 'config.json')
    assert hp.resolve_profile_path('', config) == str(tmp_path / 'cfg' / 'hardware_profiles.json')
    assert hp.resolve_profile_path('sub/p.json', config) == str(tmp_path / 'cfg' / 'sub' / 'p.json')
    assert hp.resolve_profile_path('/abs/p.json', config) == '/abs/p.json'
    monkeypatch.setenv('HOME', str(tmp_path / 'home'))
    assert hp.resolve_profile_path('~/p.json', config) == str(tmp_path / 'home' / 'p.json')
    monkeypatch.chdir(tmp_path)
    assert hp.resolve_profile_path('p.json', config) == str(tmp_path / 'cfg' / 'p.json')


def test_a_missing_file_is_created_inert_with_parents_and_never_matches(tmp_path):
    config = str(tmp_path / 'deep' / 'er' / 'config.json')
    with patch.object(hp, 'get_inventory', side_effect=AssertionError('scanned')):
        result = hp.resolve_hardware_profile(settings_for(), config)
    created = tmp_path / 'deep' / 'er' / 'hardware_profiles.json'
    assert json.loads(created.read_text()) == {'profiles': {}} and result.settings == {}


def test_an_existing_file_is_never_overwritten_by_initialization(tmp_path):
    path = tmp_path / 'hardware_profiles.json'
    path.write_text('{"profiles": {}}   ')
    assert hp.ensure_profile_file(str(path)) is None
    assert path.read_text() == '{"profiles": {}}   '


def test_a_filesystem_that_refuses_creation_is_a_warning_not_a_crash(tmp_path):
    with patch('os.makedirs', side_effect=PermissionError(13, 'Permission denied')):
        result = hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'x' / 'config.json'))
    assert result.settings == {} and result.messages[0][0] == 'warning' and 'Permission denied' in result.messages[0][1]


def test_malformed_json_names_the_file_line_and_column(tmp_path):
    (tmp_path / 'hardware_profiles.json').write_text('{\n  "profiles": {,}\n}')
    with pytest.raises(hp.ProfileError) as info:
        hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json'))
    assert 'hardware_profiles.json' in info.value.errors[0] and 'line 2' in info.value.errors[0]


def test_an_unreadable_profile_file_is_an_error(tmp_path):
    (tmp_path / 'hardware_profiles.json').mkdir()
    with pytest.raises(hp.ProfileError) as info:
        hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json'))
    assert 'cannot read' in info.value.errors[0]


def test_no_profiles_means_no_hardware_scan(tmp_path):
    (tmp_path / 'hardware_profiles.json').write_text('{"profiles": {}}')
    with patch.object(hp, 'get_inventory', side_effect=AssertionError('scanned')):
        assert hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json')).settings == {}


def test_a_matching_profile_is_selected_and_its_settings_are_a_private_copy(tmp_path):
    data = profile_file([{'wifi': {'vendor': '8086'}}], settings={'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}})
    (tmp_path / 'hardware_profiles.json').write_text(json.dumps(data))
    result = hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json'), inventory=WIFI_PRESENT)
    assert result.selected == 'p' and result.settings == {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}
    assert any('selected' in text for _l, text in result.messages)
    result.settings['ASHA_CONTROL']['RESTART_AFTER_STOP'] = False
    again = hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json'), inventory=WIFI_PRESENT)
    assert again.settings['ASHA_CONTROL']['RESTART_AFTER_STOP'] is True


def test_the_profile_object_is_never_shared_with_the_caller(tmp_path):
    (tmp_path / 'hardware_profiles.json').write_text(json.dumps(profile_file([{'wifi': {'vendor': '8086'}}])))
    shared = hp.parse_profiles(json.loads((tmp_path / 'hardware_profiles.json').read_text()))
    with patch.object(hp, 'parse_profiles', return_value=shared):
        first = hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json'), inventory=WIFI_PRESENT)
        first.settings['ASHA_CONTROL']['RESTART_AFTER_STOP'] = 'mutated'
        second = hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json'), inventory=WIFI_PRESENT)
    assert second.settings['ASHA_CONTROL']['RESTART_AFTER_STOP'] is True


def test_no_match_reports_it_and_applies_nothing(tmp_path):
    (tmp_path / 'hardware_profiles.json').write_text(json.dumps(profile_file([{'wifi': {'vendor': 'dead'}}])))
    result = hp.resolve_hardware_profile(settings_for(), str(tmp_path / 'config.json'), inventory=WIFI_PRESENT)
    assert result.settings == {} and result.selected is None and any('none of 1' in t for _l, t in result.messages)


def test_settings_class_validation_and_defaults():
    assert HardwareProfileSettings() == HardwareProfileSettings(enabled=False, config_path='')
    for bad in (dict(enabled=1), dict(enabled='true'), dict(config_path=None), dict(config_path='a\0b')):
        with pytest.raises(ValueError):
            HardwareProfileSettings(**bad)


# ---------------------------------------------------------------- precedence: user > profile > defaults

SPEC_PROFILE = {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True, 'RESTART_ON_STREAMING_TO_PAUSED': True, 'STOP_MIN_PAUSE_SECONDS': 5.0}}


def resolver(file_data=None, profile=None, cli=None):
    return ConfigResolver(ConfigLoader(cli or {}, file_data=file_data, profile_data=profile), DEFAULTS)


def test_the_documented_example_profile_over_defaults_but_not_over_user_values():
    user = {'ASHA_CONTROL': {'RESTART_ON_STREAMING_TO_PAUSED': False}}
    config = resolver(user, SPEC_PROFILE)
    assert config.get(KEY, bool) is True                                         # profile beats the default False
    assert config.get('ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED', bool) is False   # explicit user False beats profile True
    assert config.get('ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS', float) == 5.0       # sibling keys merge per key, not per object
    assert config.get('ASHA_CONTROL.OPCODE_START', int) == DEFAULTS['ASHA_CONTROL']['OPCODE_START']


@pytest.mark.parametrize('user_value,key,profile_value', [
    (False, KEY, True), (0, 'ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS', 5.0), ('', 'APP.CONFIG_TMP_SUFFIX', '.p'),
    ([], 'APP.PRIMARY_DEVICES', ['Profile Aid']),
])
def test_explicit_false_zero_empty_string_and_empty_list_are_user_values(user_value, key, profile_value):
    section, leaf = key.split('.')
    config = resolver({section: {leaf: user_value}}, {section: {leaf: profile_value}})
    assert config.get(key, type(profile_value)) == user_value


def test_only_a_missing_or_null_user_value_lets_the_profile_through():
    assert resolver({}, SPEC_PROFILE).get(KEY, bool) is True
    assert resolver({'ASHA_CONTROL': {'RESTART_AFTER_STOP': None}}, SPEC_PROFILE).get(KEY, bool) is True


def test_canonical_and_registered_spellings_work_in_both_tiers():
    canonical_profile = {'ASHA': {'STREAM': {'CONTROL': {'RECOVERY': {'RESTART_AFTER_STOP': True}}}}}
    assert resolver({}, canonical_profile).get(KEY, bool) is True
    user_registered = {'ASHA_CONTROL': {'RESTART_AFTER_STOP': False}}
    assert resolver(user_registered, canonical_profile).get(KEY, bool) is False


def test_environment_and_cli_stay_above_the_user_file_and_the_profile():
    user = {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}
    profile = {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}
    with patch.dict('os.environ', {'ASHA_ASHA_CONTROL_RESTART_AFTER_STOP': 'false'}):
        assert str(resolver(user, profile).get_raw(KEY)).lower() == 'false'
    assert resolver(user, profile, cli={'asha_control_restart_after_stop': False}).get_raw(KEY) is False
    with patch.dict('os.environ', clear=True):
        assert resolver({}, profile, cli={'asha_control_restart_after_stop': False}).get_raw(KEY) is False


def test_settings_that_locate_configuration_are_never_read_from_a_profile():
    for key in ('HARDWARE_PROFILES.ENABLED', 'HARDWARE_PROFILES.CONFIG_PATH', 'APP.CONFIG_PATH', 'APP.CONFIG_ENCODING', 'ENV.PREFIX', 'ENV.CLI_OVER_ENV'):
        assert profile_excluded(key)
    forced = {'HARDWARE_PROFILES': {'ENABLED': True}, 'APP': {'CONFIG_PATH': '/evil'}}
    config = resolver({}, forced)
    assert config.get('HARDWARE_PROFILES.ENABLED', bool) is False
    assert config.get('APP.CONFIG_PATH', str) == DEFAULTS['APP']['CONFIG_PATH']


def test_without_a_profile_resolution_is_identical_to_before():
    user = {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}, 'APP': {'PRIMARY_DEVICES': ['A']}}
    without, empty = resolver(user), resolver(user, {})
    for key in (KEY, 'APP.PRIMARY_DEVICES', 'ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'):
        assert without.get_raw(key) == empty.get_raw(key)


def test_resolution_never_mutates_the_defaults_or_the_source_objects():
    defaults_before, profile = copy.deepcopy(DEFAULTS), copy.deepcopy(SPEC_PROFILE)
    user = {'ASHA_CONTROL': {'RESTART_ON_STREAMING_TO_PAUSED': False}}
    user_before = copy.deepcopy(user)
    config = resolver(user, profile)
    config.get('APP.PRIMARY_DEVICES', list).append('mutation')
    config.get(KEY, bool)
    assert DEFAULTS == defaults_before and profile == SPEC_PROFILE and user == user_before


# ---------------------------------------------------------------- the real start-up path

@pytest.fixture
def startup(tmp_path):
    from asha_manager.app.wiring import Bootstrap
    config = tmp_path / 'config.json'
    profiles = tmp_path / 'hardware_profiles.json'

    def run(user=None, profile=None, argv=(), inv=WIFI_PRESENT):
        config.write_text(json.dumps({'APP': {'PRIMARY_DEVICES': ['Aid']}, **(user or {})}))
        if profile is not None:
            profiles.write_text(json.dumps(profile) if not isinstance(profile, str) else profile)
        env = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
        # The inventory is injected through get_inventory, i.e. the uncached path; the cache has its own
        # start-up tests in test_hardware_inventory_cache.py.
        with patch.dict('os.environ', env, clear=True), patch.object(hp, 'get_inventory', return_value=inv):
            return Bootstrap._load_config(build_cli_parser().parse_args(
                ['--config', str(config), '--no-hardware-profiles-cache-enabled', *argv]))
    run.profiles, run.config = profiles, config
    return run


ENABLE = ['--hardware-profiles-enabled']
PROFILE = profile_file([{'wifi': {'vendor': '8086'}}], settings=SPEC_PROFILE)


def test_startup_is_unchanged_when_profiles_are_off_even_if_a_matching_file_exists(startup):
    config = startup(profile=PROFILE)
    assert config.get(KEY, bool) is False and config.hardware_profile is None


def test_startup_applies_the_matching_profile_below_the_users_file_cli_and_env(startup):
    config = startup(user={'ASHA_CONTROL': {'RESTART_ON_STREAMING_TO_PAUSED': False}}, profile=PROFILE, argv=ENABLE)
    assert config.get(KEY, bool) is True and config.get('ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED', bool) is False
    assert config.hardware_profile.selected == 'p'
    assert startup(profile=PROFILE, argv=[*ENABLE, '--no-asha-control-restart-after-stop']).get(KEY, bool) is False
    with patch.dict('os.environ', {'ASHA_ASHA_CONTROL_RESTART_AFTER_STOP': 'false'}):
        config = ConfigResolver(ConfigLoader({}, file_data={}, profile_data=SPEC_PROFILE), DEFAULTS)
        assert str(config.get_raw(KEY)).lower() == 'false'


def test_startup_enabled_without_a_file_creates_it_and_changes_nothing(startup, tmp_path):
    config = startup(argv=ENABLE)
    assert config.get(KEY, bool) is False and json.loads(startup.profiles.read_text()) == {'profiles': {}}


def test_startup_no_match_changes_nothing(startup):
    assert startup(profile=PROFILE, argv=ENABLE, inv=inventory()).get(KEY, bool) is False


def test_startup_invalid_profile_is_a_config_error_with_every_line(startup, capsys):
    bad = profile_file([{'wifi': {'vendor': 'nope'}}], settings={'ASHA_CONTROL': {'NO_SUCH': 1}})
    with pytest.raises(SystemExit):
        startup(profile=bad, argv=ENABLE)
    err = capsys.readouterr().err
    assert err.count('Config error: ') >= 2 and 'hex digits' in err and 'unknown setting' in err


def test_startup_malformed_json_is_a_config_error(startup, capsys):
    with pytest.raises(SystemExit):
        startup(profile='{ not json', argv=ENABLE)
    assert 'invalid JSON' in capsys.readouterr().err


def test_startup_ambiguity_warns_and_applies_nothing(startup, capsys):
    data = {'profiles': {n: {'match_any': [{'wifi': {'vendor': '8086'}}], 'settings': SPEC_PROFILE} for n in ('a', 'b')}}
    assert startup(profile=data, argv=ENABLE).get(KEY, bool) is False
    assert 'Config warning' in capsys.readouterr().err


def test_startup_a_value_that_fails_effective_validation_names_the_profile(startup, capsys):
    bad_effective = profile_file([{'wifi': {'vendor': '8086'}}], settings={'ASHA_CONTROL': {'STOP_MIN_PAUSE_SECONDS': 1.0}})
    with patch('asha_manager.config.loader.ConfigValidator.validate', return_value=['X: broken']):
        with pytest.raises(SystemExit):
            startup(profile=bad_effective, argv=ENABLE)
    assert "hardware profile 'p'" in capsys.readouterr().err


def test_the_application_config_file_is_never_modified_by_profiles(startup):
    startup(profile=PROFILE, argv=ENABLE)
    assert json.loads(startup.config.read_text()) == {'APP': {'PRIMARY_DEVICES': ['Aid']}}
