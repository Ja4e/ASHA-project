"""Real scanner start, command pipe, parser and stop against a controlled child."""
import subprocess
from unittest.mock import patch
import pytest
from scanner_subprocess import command
from test_discovery_regression import _make_scanner, _EnumerationOnlyBackend, _wait_for, PRIMARY_MAC
from asha_manager.bluetooth import scanner as module

@pytest.mark.parametrize('mode', ['normal', 'early', 'termination'])
def test_real_scanner_lifecycle_without_host_tools(mode, tmp_path, monkeypatch):
    monkeypatch.setenv('PATH', '')
    receipt = tmp_path / 'command'
    seen = []; children = []
    scanner = _make_scanner(_EnumerationOnlyBackend({}), lambda mac, name: seen.append(mac) or True,
                            bluetoothctl_cmd=command(mode, receipt), scan_wrapper_cmd=[], restart_delay=.01)
    real_popen = subprocess.Popen
    def spawn(*args, **kwargs):
        p = real_popen(*args, **kwargs); children.append(p); return p
    with patch.object(module.subprocess, 'Popen', spawn):
        try:
            scanner.start()
            assert _wait_for(receipt.exists)
            assert receipt.read_bytes() == b'scan on\n'
            if mode == 'normal': assert _wait_for(lambda: PRIMARY_MAC in seen)
            if mode == 'early': assert _wait_for(lambda: children[0].poll() == 0)
        finally:
            scanner.stop()
            receipt.unlink(missing_ok=True)
    assert children and all(p.poll() is not None for p in children)
    assert all(p.stdin.closed and p.stdout.closed for p in children)
    if mode != 'early': assert children[0].returncode == -15
    if mode != 'normal': assert seen == []

