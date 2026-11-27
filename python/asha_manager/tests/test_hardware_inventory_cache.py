#!/usr/bin/env python3
"""Persistent hardware inventory cache (hardware.cache) and its integration.

Everything runs against synthetic sysfs trees (``FakeSysfs``), never the machine's /sys.
Three layers: the cache functions, invalidation of every kind of hardware change, and the
real start-up path (``Bootstrap._load_config`` with the configuration loader), including the
guarantee that a cached inventory selects exactly the profile a fresh scan would.
"""
import copy
import json
import multiprocessing
import os
import shutil
import threading
from pathlib import Path
from unittest.mock import patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, profile_excluded
from asha_manager.config.settings import HardwareProfileSettings
from asha_manager.hardware import cache as hc
from asha_manager.hardware import profiles as hp
from asha_manager.hardware import sysfs
from test_hardware_profiles import FakeSysfs

KEY_STOP = 'ASHA_CONTROL.RESTART_AFTER_STOP'
KEY_PAUSED = 'ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED'


# ---------------------------------------------------------------- fixtures

class World:
    """A small machine: Wi-Fi + Ethernet on PCI, a USB Bluetooth controller and a USB keyboard."""

    def __init__(self, fake: FakeSysfs):
        self.fake = fake
        self.wifi = fake.pci('0000:00:14.3', '8086', '7e40', driver='iwlwifi', ieee80211=True)
        self.eth = fake.pci('0000:00:1f.6', '8086', '550a', cls='0x020000', driver='e1000e', subsystem=('17aa', '2234'))
        self.bt = fake.usb('3-10', '8087', '0033')
        self.kbd = fake.usb('1-1', '046d', 'c52b', device_class='00', interfaces=(('03', '01', '02', 'usbhid'),))


@pytest.fixture
def fake(tmp_path):
    return FakeSysfs(tmp_path / 'sys')


@pytest.fixture
def world(fake):
    return World(fake)


@pytest.fixture
def cache_file(tmp_path):
    return str(tmp_path / 'cfg' / 'hardware_inventory_cache.json')


def run(cache_file, fake, **kwargs):
    return hc.cached_inventory(cache_file, fake.root, **kwargs)


def fresh(fake):
    return sysfs.discover(fake.root)


def no_scan(*_args, **_kwargs):
    raise AssertionError('full discovery ran')


def load(cache_file):
    with open(cache_file, encoding='utf-8') as handle:
        return json.load(handle)


def store(cache_file, document):
    with open(cache_file, 'w', encoding='utf-8') as handle:
        json.dump(document, handle)


def same_devices(a, b):
    """Identity AND every evidence/path field (DiscoveredDevice equality ignores the path fields)."""
    for side in ('wifi', 'bluetooth'):
        left, right = getattr(a, side), getattr(b, side)
        assert [hc._encode_device(d) for d in left] == [hc._encode_device(d) for d in right]


# ---------------------------------------------------------------- cache functionality

def test_first_start_without_a_cache_discovers_and_creates_it(world, fake, cache_file):
    inventory, report = run(cache_file, fake)
    assert report.status == 'created' and report.written and not report.reason
    same_devices(inventory, fresh(fake))
    document = load(cache_file)
    assert document['schema'] == hc.CACHE_SCHEMA_VERSION and document['sysfs_root'] == str(fake.root)
    assert document['created'].endswith('Z')
    assert [d['ids'] for d in document['inventory']['wifi']][0][0] == ['vendor', '8086']
    assert len(document['inventory']['wifi']) == 1 and len(document['inventory']['bluetooth']) == 1


def test_the_cache_holds_inventory_and_evidence_but_no_profile_or_runtime_state(world, fake, cache_file):
    run(cache_file, fake)
    document = load(cache_file)
    assert set(document) == {'schema', 'created', 'sysfs_root', 'inventory', 'evidence'}
    text = json.dumps(document)
    assert 'profile' not in text and 'priority' not in text
    assert set(document['evidence']['pci']) == {'0000:00:14.3', '0000:00:1f.6'}
    assert set(document['evidence']['usb']) == {'3-10', '1-1'}
    device = document['inventory']['bluetooth'][0]
    assert set(device) == hc._DEVICE_KEYS and device['detected_by'] == ['interface-class', 'driver']


def test_second_start_hits_the_cache_without_any_discovery(world, fake, cache_file):
    first, _ = run(cache_file, fake)
    with patch.object(sysfs, 'discover_wifi', no_scan), patch.object(sysfs, 'discover_usb_bluetooth', no_scan), \
         patch.object(sysfs, 'discover', no_scan), patch.object(hp, 'get_inventory', no_scan):
        second, report = run(cache_file, fake, discover=no_scan)
    assert report.status == 'hit' and not report.written
    assert second == first
    same_devices(second, fresh(fake))


def test_an_unchanged_inventory_is_not_rewritten(world, fake, cache_file):
    run(cache_file, fake)
    before = os.stat(cache_file)
    content = Path(cache_file).read_bytes()
    with patch('os.replace', side_effect=AssertionError('rewritten')), \
         patch.object(hc.tempfile, 'mkstemp', side_effect=AssertionError('rewritten')):
        for _ in range(3):
            assert run(cache_file, fake)[1].status == 'hit'
    after = os.stat(cache_file)
    assert (after.st_ino, after.st_mtime_ns) == (before.st_ino, before.st_mtime_ns)
    assert Path(cache_file).read_bytes() == content


def test_a_refresh_with_an_identical_payload_keeps_the_existing_file(world, fake, cache_file):
    run(cache_file, fake)
    document = load(cache_file)
    document['created'] = '2001-01-01T00:00:00Z'
    store(cache_file, document)
    inode = os.stat(cache_file).st_ino
    # A concurrent writer finished first with the same payload: storing it again must be a no-op.
    inventory = fresh(fake)
    written, note = hc._store(cache_file, hc.build_document(inventory, hc.observe(fake.root), fake.root, 'x'), fake.root)
    assert not written and 'already current' in note
    assert os.stat(cache_file).st_ino == inode and load(cache_file)['created'] == '2001-01-01T00:00:00Z'


def test_cache_path_resolution_default_custom_relative_and_never_cwd_based(tmp_path, monkeypatch):
    config = str(tmp_path / 'cfg' / 'config.json')
    base = str(tmp_path / 'cfg')
    monkeypatch.setenv('HOME', str(tmp_path / 'home'))
    elsewhere = tmp_path / 'elsewhere'
    elsewhere.mkdir()
    monkeypatch.chdir(elsewhere)
    assert hc.resolve_cache_path('', config) == os.path.join(base, 'hardware_inventory_cache.json')
    assert hc.resolve_cache_path('sub/c.json', config) == os.path.join(base, 'sub', 'c.json')
    assert hc.resolve_cache_path('../c.json', config) == str(tmp_path / 'c.json')
    assert hc.resolve_cache_path('/var/x/c.json', config) == '/var/x/c.json'
    assert hc.resolve_cache_path('~/c.json', config) == str(tmp_path / 'home' / 'c.json')
    monkeypatch.chdir(tmp_path)
    assert hc.resolve_cache_path('sub/c.json', config) == os.path.join(base, 'sub', 'c.json')
    assert hc.resolve_cache_path('', config) == hp.resolve_profile_path('', config).replace(
        'hardware_profiles.json', 'hardware_inventory_cache.json')


def test_a_custom_path_and_missing_parent_directories_are_used_and_created(world, fake, tmp_path):
    target = str(tmp_path / 'a' / 'b' / 'c' / 'inv.json')
    inventory, report = run(target, fake)
    assert report.status == 'created' and os.path.isfile(target)
    assert run(target, fake)[1].status == 'hit'
    assert not any(name.endswith('.tmp') for name in os.listdir(os.path.dirname(target)))


def test_cache_disabled_neither_reads_nor_writes_the_cache(world, fake, tmp_path):
    config = str(tmp_path / 'cfg' / 'config.json')
    profiles = tmp_path / 'cfg' / 'hardware_profiles.json'
    profiles.parent.mkdir()
    profiles.write_text(json.dumps(profile_data(wifi={'vendor': '8086'})))
    settings = HardwareProfileSettings(enabled=True, cache_enabled=False)
    with patch.object(hc, 'cached_inventory', side_effect=AssertionError('cache used')), \
         patch.object(hc, '_read_document', side_effect=AssertionError('cache read')):
        result = hp.resolve_hardware_profile(settings, config, sysfs_root=fake.root)
    assert result.selected == 'p'
    assert os.listdir(tmp_path / 'cfg') == ['hardware_profiles.json']


def test_a_missing_cache_file_is_not_an_error(world, fake, cache_file):
    assert not os.path.exists(cache_file)
    assert run(cache_file, fake)[1].status == 'created'


@pytest.mark.parametrize('content', ['{ not json', '', '[1, 2]', 'null', '\x00\xff\xfe', '{"schema": 1'])
def test_malformed_content_is_invalidated_and_replaced_by_a_valid_cache(world, fake, cache_file, content):
    os.makedirs(os.path.dirname(cache_file))
    Path(cache_file).write_bytes(content.encode('latin-1'))
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated' and report.reason.startswith('malformed') and report.written
    same_devices(inventory, fresh(fake))
    assert run(cache_file, fake)[1].status == 'hit'


@pytest.mark.parametrize('version', [0, 2, 99, '1', None, True, 1.5])
def test_an_unsupported_schema_version_is_invalidated(world, fake, cache_file, version):
    run(cache_file, fake)
    document = load(cache_file)
    document['schema'] = version
    store(cache_file, document)
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated' and report.reason.startswith('schema') and report.written
    same_devices(inventory, fresh(fake))
    assert load(cache_file)['schema'] == hc.CACHE_SCHEMA_VERSION


@pytest.mark.parametrize('mutate', [
    lambda d: d.pop('evidence'), lambda d: d.pop('inventory'), lambda d: d.pop('created'),
    lambda d: d.pop('sysfs_root'), lambda d: d['inventory'].pop('bluetooth'),
    lambda d: d['evidence'].pop('usb'), lambda d: d['inventory']['wifi'][0].pop('driver'),
    lambda d: d['inventory']['wifi'][0].pop('resolved_path'),
    lambda d: d['evidence']['pci'].pop('0000:00:14.3'), lambda d: d['evidence']['usb'].pop('3-10'),
    lambda d: d['evidence']['usb']['3-10'].pop('interfaces'),
], ids=['no-evidence', 'no-inventory', 'no-created', 'no-root', 'no-bluetooth-list', 'no-usb-evidence',
        'device-missing-driver', 'device-missing-path', 'pci-evidence-entry-missing',
        'usb-evidence-entry-missing', 'usb-evidence-without-interfaces'])
def test_an_incomplete_cache_is_invalidated(world, fake, cache_file, mutate):
    run(cache_file, fake)
    document = load(cache_file)
    mutate(document)
    store(cache_file, document)
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated' and report.written
    same_devices(inventory, fresh(fake))
    assert run(cache_file, fake)[1].status == 'hit'


@pytest.mark.parametrize('mutate', [
    lambda d: d.update(extra=1), lambda d: d['inventory'].update(extra=[]),
    lambda d: d['inventory']['wifi'][0].update(extra='x'), lambda d: d['evidence'].update(extra={}),
    lambda d: d['evidence']['usb']['3-10'].update(extra=1),
    lambda d: d['inventory']['wifi'].__setitem__(0, 'not-an-object'),
    lambda d: d['inventory']['wifi'][0].update(ids='8086'),
    lambda d: d['inventory']['wifi'][0].update(bus='isa'),
    lambda d: d['inventory']['wifi'][0].update(detected_by=[]),
    lambda d: d['evidence']['pci'].update({'0000:00:14.3': [1, 2, 3]}),
    lambda d: d['evidence']['usb']['3-10'].update(observation=['8087']),
    lambda d: d['inventory']['wifi'][0].update(path='/etc/passwd'),
], ids=['top-level', 'inventory', 'device', 'evidence', 'usb-entry', 'device-not-object', 'ids-not-pairs',
        'unknown-bus', 'no-evidence-names', 'pci-observation-shape', 'usb-observation-shape', 'foreign-path'])
def test_unsupported_fields_and_invalid_structures_are_invalidated(world, fake, cache_file, mutate):
    run(cache_file, fake)
    document = load(cache_file)
    mutate(document)
    store(cache_file, document)
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated' and report.written
    same_devices(inventory, fresh(fake))


def test_an_oversized_cache_file_is_rejected_unparsed(world, fake, cache_file):
    os.makedirs(os.path.dirname(cache_file))
    Path(cache_file).write_bytes(b' ' * (hc.MAX_CACHE_BYTES + 1))
    assert run(cache_file, fake)[1].reason.startswith('malformed')


def test_a_cache_built_for_another_sysfs_root_is_not_trusted(world, fake, cache_file, tmp_path):
    run(cache_file, fake)
    other = FakeSysfs(tmp_path / 'other_sys')
    World(other)
    inventory, report = run(cache_file, other)
    assert report.status == 'invalidated' and 'sysfs root' in report.reason
    same_devices(inventory, fresh(other))


def test_an_unreadable_cache_falls_back_to_discovery_and_reports_it(world, fake, cache_file):
    run(cache_file, fake)
    with patch.object(hc, '_read_document', side_effect=PermissionError(13, 'Permission denied')):
        inventory, report = run(cache_file, fake)
    assert report.status == 'unavailable' and 'cannot read' in report.reason
    assert any(level == 'warning' and 'Permission denied' in text for level, text in report.messages)
    same_devices(inventory, fresh(fake))


@pytest.mark.skipif(os.geteuid() == 0, reason='root ignores directory permissions')
def test_a_read_only_cache_directory_is_a_warning_not_a_failure(world, fake, tmp_path):
    directory = tmp_path / 'ro'
    directory.mkdir()
    directory.chmod(0o500)
    try:
        inventory, report = run(str(directory / 'cache.json'), fake)
    finally:
        directory.chmod(0o700)
    assert report.status == 'unavailable' and 'cannot write' in report.reason and not report.written
    same_devices(inventory, fresh(fake))
    assert os.listdir(directory) == []


def test_a_permission_error_on_write_never_blocks_startup(world, fake, cache_file):
    with patch.object(hc.tempfile, 'mkstemp', side_effect=PermissionError(13, 'Permission denied')):
        inventory, report = run(cache_file, fake)
    assert report.status == 'unavailable' and not report.written and 'cannot write' in report.reason
    assert any(level == 'warning' for level, _ in report.messages)
    same_devices(inventory, fresh(fake))
    assert not os.path.exists(cache_file)


def test_a_failed_atomic_write_leaves_no_partial_file_and_keeps_the_old_cache(world, fake, cache_file):
    run(cache_file, fake)
    old = Path(cache_file).read_bytes()
    world.fake.pci('0000:03:00.0', '10ec', '8852', driver='rtw89_8852ae', ieee80211=True)
    with patch('os.replace', side_effect=OSError(28, 'No space left on device')):
        inventory, report = run(cache_file, fake)
    assert report.status == 'unavailable' and 'No space left' in report.reason
    assert Path(cache_file).read_bytes() == old
    assert sorted(os.listdir(os.path.dirname(cache_file))) == ['hardware_inventory_cache.json']
    same_devices(inventory, fresh(fake))
    assert len(inventory.wifi) == 2


def test_a_failure_while_writing_the_temporary_file_cleans_it_up(world, fake, cache_file):
    with patch('os.fsync', side_effect=OSError(5, 'Input/output error')):
        inventory, report = run(cache_file, fake)
    assert report.status == 'unavailable'
    directory = os.path.dirname(cache_file)
    assert not os.path.exists(cache_file) and os.listdir(directory) == []


def test_readers_only_ever_see_complete_files(world, fake, cache_file):
    run(cache_file, fake)
    stop, seen = threading.Event(), []

    def reader():
        while not stop.is_set():
            try:
                seen.append(load(cache_file))
            except json.JSONDecodeError as exc:  # pragma: no cover - the failure being tested
                seen.append(exc)

    thread = threading.Thread(target=reader)
    thread.start()
    try:
        for _ in range(40):
            world.fake.pci('0000:09:00.0', '10ec', '8852', driver='rtw89_8852ae', ieee80211=True)
            run(cache_file, fake)
            shutil.rmtree(world.fake.root / 'devices/pci0000:00/0000:09:00.0')
            (world.fake.root / 'bus/pci/devices/0000:09:00.0').unlink()
            run(cache_file, fake)
    finally:
        stop.set()
        thread.join()
    assert seen and all(isinstance(item, dict) for item in seen)


def test_concurrent_threads_agree_and_leave_one_valid_cache(world, fake, cache_file):
    results, errors = [], []
    barrier = threading.Barrier(8)

    def worker():
        try:
            barrier.wait()
            results.append(run(cache_file, fake))
        except BaseException as exc:  # pragma: no cover - the failure being tested
            errors.append(exc)

    threads = [threading.Thread(target=worker) for _ in range(8)]
    [t.start() for t in threads]
    [t.join() for t in threads]
    assert not errors and len(results) == 8
    reference = fresh(fake)
    for inventory, report in results:
        same_devices(inventory, reference)
        assert report.status in ('created', 'hit', 'invalidated')
    assert run(cache_file, fake)[1].status == 'hit'
    assert os.listdir(os.path.dirname(cache_file)) == ['hardware_inventory_cache.json']


def _process_worker(args):
    cache_file, root = args
    inventory, report = hc.cached_inventory(cache_file, Path(root))
    return report.status, [hc._encode_device(d) for d in inventory.wifi + inventory.bluetooth]


def test_concurrent_processes_never_corrupt_the_cache(world, fake, cache_file):
    context = multiprocessing.get_context('spawn')
    with context.Pool(4) as pool:
        results = pool.map(_process_worker, [(cache_file, str(fake.root))] * 12)
    expected = [hc._encode_device(d) for d in (fresh(fake).wifi + fresh(fake).bluetooth)]
    assert all(devices == expected for _status, devices in results)
    assert run(cache_file, fake)[1].status == 'hit'
    assert os.listdir(os.path.dirname(cache_file)) == ['hardware_inventory_cache.json']


def test_a_busy_lock_means_somebody_else_is_writing_and_nothing_waits(world, fake, cache_file):
    import fcntl
    os.makedirs(os.path.dirname(cache_file))
    descriptor = os.open(os.path.dirname(cache_file), os.O_RDONLY)
    fcntl.flock(descriptor, fcntl.LOCK_EX)
    try:
        inventory, report = run(cache_file, fake)
    finally:
        fcntl.flock(descriptor, fcntl.LOCK_UN)
        os.close(descriptor)
    assert not report.written and not os.path.exists(cache_file)
    assert any('another process' in text for _level, text in report.messages)
    same_devices(inventory, fresh(fake))
    assert run(cache_file, fake)[1].written


def test_sysfs_changing_during_a_scan_is_not_cached(world, fake, cache_file):
    def discover_then_change(root):
        found = sysfs.discover(root)
        fake.pci('0000:09:00.0', '10ec', '8852', driver='rtw89_8852ae', ieee80211=True)
        return found

    inventory, report = run(cache_file, fake, discover=discover_then_change)
    assert report.status == 'unavailable' and 'changed during the scan' in report.reason and not report.written
    assert not os.path.exists(cache_file)


def test_diagnostics_say_what_happened(world, fake, cache_file):
    created = run(cache_file, fake)[1]
    assert [t for _l, t in created.messages if 'created' in t] and '1 Wi-Fi, 1 Bluetooth' in created.messages[0][1]
    hit = run(cache_file, fake)[1]
    assert hit.status == 'hit' and 'cache hit' in hit.messages[0][1]
    shutil.rmtree(world.wifi)
    refreshed = run(cache_file, fake)[1]
    assert refreshed.status == 'invalidated' and any('refreshed' in t for _l, t in refreshed.messages)
    assert any('invalidated' in t and 'PCI 0000:00:14.3 changed' in t for _l, t in refreshed.messages)


# ---------------------------------------------------------------- invalidation


def _remove_wifi(w):
    shutil.rmtree(w.wifi)
    (w.fake.root / 'bus/pci/devices/0000:00:14.3').unlink()


def _remove_bt(w):
    shutil.rmtree(w.bt)
    (w.fake.root / 'bus/usb/devices/3-10').unlink()
    (w.fake.root / 'bus/usb/devices/3-10:1.0').unlink()


def _rebind(w):
    (w.wifi / 'driver').unlink()
    other = w.fake.root / 'bus/pci/drivers/iwlmvm'
    other.mkdir(parents=True)
    (w.wifi / 'driver').symlink_to(other)


def _replace_with_ethernet(w):
    for name in ('vendor', 'device', 'class'):
        (w.wifi / name).write_text({'vendor': '0x10ec', 'device': '0x8168', 'class': '0x020000'}[name] + '\n')
    shutil.rmtree(w.wifi / 'ieee80211')
    (w.wifi / 'driver').unlink()


def _add_second_interface(w):
    w.fake._device('usb', '3-10:1.1', 'pci0000:00/0000:00:14.0/usb3/3-10',
                   {'bInterfaceClass': 'e0', 'bInterfaceSubClass': '01', 'bInterfaceProtocol': '01'}, 'btusb')


def _interface_changes_class(w):
    (w.fake.root / 'devices/pci0000:00/0000:00:14.0/usb3/3-10/3-10:1.0/bInterfaceClass').write_text('ff\n')


def _interface_loses_driver(w):
    (w.fake.root / 'devices/pci0000:00/0000:00:14.0/usb3/3-10/3-10:1.0/driver').unlink()


def _move_wifi_in_the_device_tree(w):
    moved = w.fake.root / 'devices/pci0000:00/0000:00:1c.0/0000:00:14.3'
    moved.parent.mkdir(parents=True)
    shutil.move(str(w.wifi), str(moved))
    link = w.fake.root / 'bus/pci/devices/0000:00:14.3'
    link.unlink()
    link.symlink_to(moved)


def _write(path_of, name, value):
    def mutate(w):
        (path_of(w) / name).write_text(value + '\n')
    return mutate


INVALIDATING = {
    'device-removed': (_remove_wifi, 'PCI entries changed'),
    'bluetooth-removed': (_remove_bt, 'USB entries changed'),
    'relevant-wifi-added': (lambda w: w.fake.pci('0000:03:00.0', '10ec', '8852', driver='rtw89_8852ae',
                                                  ieee80211=True), 'added: 0000:03:00.0'),
    'relevant-bluetooth-added': (lambda w: w.fake.usb('3-4', '0cf3', 'e009'), 'added: 3-4'),
    'irrelevant-device-added': (lambda w: w.fake.usb('2-1', '1234', '5678', device_class='09',
                                                      interfaces=()), 'added: 2-1'),
    'vendor-id-changed': (_write(lambda w: w.wifi, 'vendor', '0x14c3'), 'vendor'),
    'product-id-changed': (_write(lambda w: w.wifi, 'device', '0x7922'), 'device'),
    'usb-vendor-changed': (_write(lambda w: w.bt, 'idVendor', '0489'), 'vendor'),
    'usb-product-changed': (_write(lambda w: w.bt, 'idProduct', 'e0cd'), 'device'),
    'pci-subsystem-vendor-changed': (_write(lambda w: w.wifi, 'subsystem_vendor', '0x17aa'), 'subsystem_vendor'),
    'pci-subsystem-device-changed': (_write(lambda w: w.wifi, 'subsystem_device', '0x4010'), 'subsystem_device'),
    'pci-revision-changed': (_write(lambda w: w.wifi, 'revision', '0x1b'), 'revision'),
    'usb-bcd-device-changed': (_write(lambda w: w.bt, 'bcdDevice', '0002'), 'ids'),
    'usb-interface-added': (_add_second_interface, 'interface entries changed'),
    'usb-interface-class-changed': (_interface_changes_class, 'interfaces'),
    'usb-interface-driver-removed': (_interface_loses_driver, 'interfaces'),
    'pci-class-changed': (_write(lambda w: w.wifi, 'class', '0x028001'), 'class'),
    'driver-binding-changed': (_rebind, 'driver'),
    'device-directory-disappeared': (lambda w: shutil.rmtree(w.wifi), 'readable identity'),
    'device-moved-in-the-tree': (_move_wifi_in_the_device_tree, 'resolved_path'),
    'device-replaced-at-the-same-path': (_replace_with_ethernet, 'class'),
    'ethernet-replaced-by-wifi-at-the-same-path': (
        lambda w: (_write(lambda x: x.eth, 'class', '0x028000')(w), (w.eth / 'ieee80211' / 'phy1').mkdir(parents=True)),
        'class'),
}


@pytest.mark.parametrize('name', sorted(INVALIDATING))
def test_hardware_changes_invalidate_the_cache_and_never_leak_the_old_inventory(world, fake, cache_file, name):
    mutate, expected = INVALIDATING[name]
    first, _ = run(cache_file, fake)
    mutate(world)
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated', report
    assert report.reason.startswith('stale') and expected in report.reason, report.reason
    same_devices(inventory, fresh(fake))            # exactly what a fresh scan says now
    assert report.written
    again, report2 = run(cache_file, fake)          # the rebuilt cache is itself valid
    assert report2.status == 'hit' and not report2.written
    same_devices(again, fresh(fake))


def test_removed_devices_really_leave_the_inventory(world, fake, cache_file):
    first, _ = run(cache_file, fake)
    assert len(first.wifi) == 1 and len(first.bluetooth) == 1
    _remove_wifi(world)
    _remove_bt(world)
    second, _ = run(cache_file, fake)
    assert second.wifi == () and second.bluetooth == ()


def test_a_tampered_inventory_that_contradicts_the_machine_is_rejected(world, fake, cache_file):
    run(cache_file, fake)
    document = load(cache_file)
    document['inventory']['wifi'][0]['ids'][0] = ['vendor', 'dead']
    store(cache_file, document)
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated' and 'changed (ids: vendor)' in report.reason
    same_devices(inventory, fresh(fake))


def test_a_cached_inventory_that_disagrees_with_its_own_evidence_is_rejected(world, fake, cache_file):
    run(cache_file, fake)
    document = load(cache_file)
    document['inventory']['wifi'] = []                  # evidence still classifies the Wi-Fi function as Wi-Fi
    store(cache_file, document)
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated' and 'own evidence' in report.reason
    assert len(inventory.wifi) == 1


def test_a_device_whose_path_still_exists_but_whose_identity_differs_is_caught(world, fake, cache_file):
    run(cache_file, fake)
    link = world.fake.root / 'bus/pci/devices/0000:00:14.3'
    assert link.exists()                                # the path is still there ...
    (world.wifi / 'device').write_text('0x7922\n')       # ... but it is not the same hardware
    inventory, report = run(cache_file, fake)
    assert report.status == 'invalidated'
    assert dict(inventory.wifi[0].ids)['device'] == '7922'


def test_a_wrong_timestamp_neither_validates_nor_invalidates(world, fake, cache_file):
    run(cache_file, fake)
    document = load(cache_file)
    document['created'] = '1999-01-01T00:00:00Z'
    store(cache_file, document)
    assert run(cache_file, fake)[1].status == 'hit'
    shutil.rmtree(world.wifi)
    document['created'] = '2999-01-01T00:00:00Z'
    store(cache_file, document)
    assert run(cache_file, fake)[1].status == 'invalidated'


def test_the_documented_sysfs_inputs_are_what_discovery_classifies_from(world, fake):
    """cache validation and discovery share one classification path: for every entry the cached
    observation determines exactly the devices discovery returns."""
    inventory = fresh(fake)
    evidence = hc.observe(fake.root)
    wifi = {n for n, o in evidence['pci'].items() if sysfs.wifi_detected_by(hc._tuple(o))}
    bluetooth = {n for n, e in evidence['usb'].items() if sysfs.usb_detected_by(hc._tuple(e['observation']))[0]}
    assert wifi == {Path(d.path).name for d in inventory.wifi}
    assert bluetooth == {Path(d.path).name for d in inventory.bluetooth}


# ---------------------------------------------------------------- profile selection is unchanged by the cache

def profile_data(wifi=None, bluetooth=None, priority=0, name='p', settings=None, entries=None):
    entry = {}
    if wifi is not None:
        entry['wifi'] = wifi
    if bluetooth is not None:
        entry['bluetooth'] = bluetooth
    return {'profiles': {name: {'priority': priority, 'match_any': entries or [entry],
                                'settings': settings or {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}}}}


def merge(*datas):
    merged = {'profiles': {}}
    for data in datas:
        merged['profiles'].update(copy.deepcopy(data['profiles']))
    return merged


STOP_ON = {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}
PAUSED_ON = {'ASHA_CONTROL': {'RESTART_ON_STREAMING_TO_PAUSED': True}}

SCENARIOS = {
    'unique-match': merge(profile_data(wifi={'vendor': '8086', 'device': '7e40'})),
    'no-hardware-match': merge(profile_data(wifi={'vendor': '10ec', 'device': '8852'})),
    'priority-conflict-resolved': merge(
        profile_data(name='low', priority=1, wifi={'vendor': '8086'}, settings=STOP_ON),
        profile_data(name='high', priority=5, wifi={'vendor': '8086'}, settings=PAUSED_ON)),
    'tie-at-top-ambiguous': merge(
        profile_data(name='a', priority=3, wifi={'vendor': '8086'}, settings=STOP_ON),
        profile_data(name='b', priority=3, bluetooth={'vendor': '8087'}, settings=PAUSED_ON)),
    'ethernet-is-not-wifi': merge(profile_data(wifi={'vendor': '8086', 'device': '550a'})),
    'ethernet-by-class-is-not-wifi': merge(profile_data(wifi={'class': '020000'})),
    'bluetooth-identified': merge(profile_data(bluetooth={'vendor': '8087', 'device': '0033'})),
    'non-bluetooth-usb-is-not-bluetooth': merge(profile_data(bluetooth={'vendor': '046d'})),
    'wifi-and-bluetooth-pair': merge(profile_data(wifi={'vendor': '8086', 'device': '7e40'},
                                                   bluetooth={'vendor': '8087', 'device': '0033'})),
    'pair-with-one-missing-side': merge(profile_data(wifi={'vendor': '8086', 'device': '7e40'},
                                                      bluetooth={'vendor': 'ffff'})),
    'subsystem-match': merge(profile_data(wifi={'subsystem_vendor': '8086', 'subsystem_device': '0094'})),
    'multiple-variants': merge(profile_data(entries=[{'wifi': {'vendor': 'ffff'}},
                                                     {'bluetooth': {'vendor': '8087'}}])),
}


def resolve(tmp_path, fake, data, cache_enabled, cache_path='cache.json'):
    if not cache_enabled:
        sysfs.get_inventory(fake.root, refresh=True)    # the uncached path memoizes per process; see what is there now
    config = tmp_path / 'cfg' / 'config.json'
    config.parent.mkdir(exist_ok=True)
    (config.parent / 'hardware_profiles.json').write_text(json.dumps(data))
    settings = HardwareProfileSettings(enabled=True, cache_enabled=cache_enabled, cache_path=cache_path)
    return hp.resolve_hardware_profile(settings, str(config), sysfs_root=fake.root)


def profile_view(resolution):
    notes = [(level, text) for level, text in resolution.messages if 'inventory cache' not in text]
    return resolution.selected, resolution.settings, notes


@pytest.mark.parametrize('name', sorted(SCENARIOS))
def test_cached_and_fresh_inventories_select_exactly_the_same_profile(world, fake, tmp_path, name):
    data = SCENARIOS[name]
    uncached = resolve(tmp_path, fake, data, cache_enabled=False)
    creating = resolve(tmp_path, fake, data, cache_enabled=True)
    hitting = resolve(tmp_path, fake, data, cache_enabled=True)
    assert any('cache hit' in text for _l, text in hitting.messages)
    assert profile_view(uncached) == profile_view(creating) == profile_view(hitting)


@pytest.mark.parametrize('name', ['unique-match', 'wifi-and-bluetooth-pair', 'priority-conflict-resolved'])
def test_selection_follows_the_hardware_after_every_change_with_or_without_the_cache(world, fake, tmp_path, name):
    data = SCENARIOS[name]
    assert resolve(tmp_path, fake, data, True).selected is not None
    _remove_wifi(world)
    cached, plain = resolve(tmp_path, fake, data, True), resolve(tmp_path, fake, data, False)
    assert profile_view(cached) == profile_view(plain)
    world.wifi = fake.pci('0000:00:14.3', '8086', '7e40', driver='iwlwifi', ieee80211=True)
    cached, plain = resolve(tmp_path, fake, data, True), resolve(tmp_path, fake, data, False)
    assert profile_view(cached) == profile_view(plain) and cached.selected is not None


def test_ambiguous_hardware_is_skipped_identically_with_the_cache(world, fake, tmp_path):
    fake.pci('0000:03:00.0', '8086', '7e40', driver='iwlwifi', ieee80211=True)   # a second identical Wi-Fi function
    data = SCENARIOS['wifi-and-bluetooth-pair']
    plain = resolve(tmp_path, fake, data, False)
    resolve(tmp_path, fake, data, True)
    cached = resolve(tmp_path, fake, data, True)
    assert plain.selected is None and cached.selected is None
    assert profile_view(plain) == profile_view(cached)
    assert any('ambiguous pairing' in text for _l, text in cached.messages)


def test_a_machine_without_profiles_never_touches_sysfs_or_the_cache(tmp_path, fake):
    settings = HardwareProfileSettings(enabled=True)
    config = tmp_path / 'cfg' / 'config.json'
    with patch.object(hc, 'cached_inventory', side_effect=AssertionError('cache')), \
         patch.object(hp, 'get_inventory', side_effect=AssertionError('scan')):
        result = hp.resolve_hardware_profile(settings, str(config), sysfs_root=fake.root)
    assert result.selected is None and sorted(os.listdir(config.parent)) == ['hardware_profiles.json']


def test_the_inventory_override_bypasses_discovery_and_cache(tmp_path):
    settings = HardwareProfileSettings(enabled=True)
    config = tmp_path / 'cfg' / 'config.json'
    config.parent.mkdir()
    (config.parent / 'hardware_profiles.json').write_text(json.dumps(profile_data(wifi={'vendor': '8086'})))
    inventory = sysfs.HardwareInventory(wifi=(sysfs.DiscoveredDevice(bus='pci', ids=(('vendor', '8086'),), driver=None,
                                                                     detected_by=('test',)),))
    with patch.object(hc, 'cached_inventory', side_effect=AssertionError('cache')):
        assert hp.resolve_hardware_profile(settings, str(config), inventory=inventory).selected == 'p'


# ---------------------------------------------------------------- configuration

def test_defaults_are_registered_enabled_and_empty():
    section = DEFAULTS['HARDWARE_PROFILES']
    assert section['CACHE_ENABLED'] is True and section['CACHE_PATH'] == ''
    settings = HardwareProfileSettings()
    assert settings.cache_enabled is True and settings.cache_path == '' and settings.enabled is False


@pytest.mark.parametrize('kwargs', [{'cache_enabled': 1}, {'cache_enabled': 'true'}, {'cache_enabled': None},
                                    {'cache_path': 5}, {'cache_path': 'a\0b'}, {'cache_path': None}])
def test_settings_validation_rejects_wrong_types(kwargs):
    with pytest.raises(ValueError, match='HARDWARE_PROFILES.CACHE_'):
        HardwareProfileSettings(**kwargs)


def test_cache_settings_cannot_be_supplied_by_a_hardware_profile():
    assert profile_excluded('HARDWARE_PROFILES.CACHE_ENABLED') and profile_excluded('HARDWARE_PROFILES.CACHE_PATH')
    errors = hp.validate_settings({'HARDWARE_PROFILES': {'CACHE_ENABLED': False}}, 'profiles.p')
    assert errors and 'cannot be set by a profile' in errors[0]


def test_cli_env_and_canonical_spellings_are_registered():
    parser = build_cli_parser()
    assert parser.parse_args(['--no-hardware-profiles-cache-enabled']).hardware_profiles_cache_enabled is False
    assert parser.parse_args(['--hardware-profiles-cache-path', 'x.json']).hardware_profiles_cache_path == 'x.json'
    for spelling in ('HARDWARE_PROFILES.CACHE_ENABLED', 'APP.HARDWARE_PROFILES.CACHE_ENABLED'):
        loader = ConfigLoader({}, file_data=_nest(spelling, False))
        assert HardwareProfileSettings.from_config(ConfigResolver(loader, DEFAULTS)).cache_enabled is False
    with patch.dict('os.environ', {'ASHA_HARDWARE_PROFILES_CACHE_PATH': 'env.json'}):
        config = ConfigResolver(ConfigLoader({}, file_data={}), DEFAULTS)
        assert HardwareProfileSettings.from_config(config).cache_path == 'env.json'


def _nest(dotted, value):
    node = result = {}
    parts = dotted.split('.')
    for part in parts[:-1]:
        node[part] = {}
        node = node[part]
    node[parts[-1]] = value
    return result


# ---------------------------------------------------------------- the real start-up path

@pytest.fixture
def startup(tmp_path, fake):
    from asha_manager.app.wiring import Bootstrap
    config = tmp_path / 'config.json'
    profiles = tmp_path / 'hardware_profiles.json'
    World(fake)

    def go(user=None, profile=None, argv=(), env=None):
        config.write_text(json.dumps({'APP': {'PRIMARY_DEVICES': ['Aid']}, **(user or {})}))
        if profile is not None:
            profiles.write_text(json.dumps(profile))
        clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
        clean.update(env or {})
        with patch.dict('os.environ', clean, clear=True), patch.object(sysfs, 'SYSFS_ROOT', fake.root):
            return Bootstrap._load_config(build_cli_parser().parse_args(
                ['--config', str(config), '--hardware-profiles-enabled', *argv]))
    go.config, go.profiles, go.cache = config, profiles, tmp_path / 'hardware_inventory_cache.json'
    return go


PAIR_PROFILE = profile_data(wifi={'vendor': '8086', 'device': '7e40'}, bluetooth={'vendor': '8087', 'device': '0033'})


def cache_notes(config):
    return [text for _level, text in config.hardware_profile.messages if 'inventory cache' in text]


def test_bootstrap_creates_then_hits_the_cache_and_applies_the_same_profile(startup):
    first = startup(profile=PAIR_PROFILE)
    assert first.get(KEY_STOP, bool) is True and first.hardware_profile.selected == 'p'
    assert startup.cache.is_file() and any('created' in n for n in cache_notes(first))
    before = startup.cache.read_bytes()
    second = startup(profile=PAIR_PROFILE)
    assert second.get(KEY_STOP, bool) is True and second.hardware_profile.selected == 'p'
    assert any('cache hit' in n for n in cache_notes(second))
    assert startup.cache.read_bytes() == before


def test_bootstrap_never_modifies_the_users_configuration(startup):
    startup(profile=PAIR_PROFILE)
    content = startup.config.read_bytes()
    startup(profile=PAIR_PROFILE)
    assert startup.config.read_bytes() == content


def test_bootstrap_selection_follows_hardware_changes_through_the_cache(startup, fake):
    assert startup(profile=PAIR_PROFILE).get(KEY_STOP, bool) is True
    assert startup(profile=PAIR_PROFILE).get(KEY_STOP, bool) is True            # served from the cache
    (fake.root / 'bus/usb/devices/3-10:1.0').unlink()                           # the interface vanishes ...
    shutil.rmtree(fake.root / 'devices/pci0000:00/0000:00:14.0/usb3/3-10')      # ... and so does the controller
    (fake.root / 'bus/usb/devices/3-10').unlink()
    config = startup(profile=PAIR_PROFILE)
    assert config.get(KEY_STOP, bool) is False and config.hardware_profile.selected is None
    assert any('invalidated' in n for n in cache_notes(config))


def test_bootstrap_with_the_cache_disabled_by_cli_env_or_user_file_writes_nothing(startup):
    cases = [dict(argv=['--no-hardware-profiles-cache-enabled']),
             dict(env={'ASHA_HARDWARE_PROFILES_CACHE_ENABLED': 'false'}),
             dict(user={'HARDWARE_PROFILES': {'CACHE_ENABLED': False}}),
             dict(user={'APP': {'PRIMARY_DEVICES': ['Aid'], 'HARDWARE_PROFILES': {'CACHE_ENABLED': False}}})]
    for kwargs in cases:
        config = startup(profile=PAIR_PROFILE, **kwargs)
        assert config.get(KEY_STOP, bool) is True and config.hardware_profile.selected == 'p'
        assert not startup.cache.exists() and not cache_notes(config), kwargs


def test_bootstrap_honours_a_custom_and_a_relative_cache_path(startup, tmp_path):
    startup(profile=PAIR_PROFILE, argv=['--hardware-profiles-cache-path', str(tmp_path / 'x' / 'custom.json')])
    assert (tmp_path / 'x' / 'custom.json').is_file() and not startup.cache.exists()
    startup(profile=PAIR_PROFILE, argv=['--hardware-profiles-cache-path', 'rel/dir/c.json'])
    assert (tmp_path / 'rel' / 'dir' / 'c.json').is_file()
    startup(profile=PAIR_PROFILE, user={'HARDWARE_PROFILES': {'CACHE_PATH': 'from_user.json'}})
    assert (tmp_path / 'from_user.json').is_file()


def test_bootstrap_cli_beats_the_user_file_for_the_cache_switch(startup):
    user = {'HARDWARE_PROFILES': {'CACHE_ENABLED': False}}
    startup(profile=PAIR_PROFILE, user=user, argv=['--hardware-profiles-cache-enabled'])
    assert startup.cache.is_file()


def test_bootstrap_cache_problems_are_warnings_never_startup_failures(startup, capsys):
    startup.cache.write_text('{ broken')
    config = startup(profile=PAIR_PROFILE)
    assert config.get(KEY_STOP, bool) is True
    assert 'Config warning: hardware inventory cache' in capsys.readouterr().err
    assert json.loads(startup.cache.read_text())['schema'] == hc.CACHE_SCHEMA_VERSION
    with patch.object(hc.tempfile, 'mkstemp', side_effect=PermissionError(13, 'Permission denied')):
        startup.cache.unlink()
        config = startup(profile=PAIR_PROFILE)
    assert config.get(KEY_STOP, bool) is True and config.hardware_profile.selected == 'p'


def test_bootstrap_a_profile_cannot_switch_the_cache_off(startup, capsys):
    bad = profile_data(wifi={'vendor': '8086'}, settings={'HARDWARE_PROFILES': {'CACHE_ENABLED': False}})
    with pytest.raises(SystemExit):
        startup(profile=bad)
    assert 'cannot be set by a profile' in capsys.readouterr().err


def test_bootstrap_without_profiles_enabled_never_creates_a_cache(startup, tmp_path):
    from asha_manager.app.wiring import Bootstrap
    startup.config.write_text(json.dumps({'APP': {'PRIMARY_DEVICES': ['Aid']}}))
    startup.profiles.write_text(json.dumps(PAIR_PROFILE))
    env = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', env, clear=True), patch.object(sysfs, 'SYSFS_ROOT', Path('/nonexistent')):
        config = Bootstrap._load_config(build_cli_parser().parse_args(['--config', str(startup.config)]))
    assert config.hardware_profile is None and not startup.cache.exists()
