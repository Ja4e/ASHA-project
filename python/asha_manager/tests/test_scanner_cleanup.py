"""Real binary pipes: deterministic EPIPE and successful scanner cleanup."""
import gc
import subprocess
import sys
from unittest.mock import Mock, patch
import pytest
from test_discovery_regression import _make_scanner, _EnumerationOnlyBackend
from asha_manager.bluetooth import scanner as module

@pytest.mark.parametrize('early_exit', [True, False])
def test_owned_streams_closed_without_unraisable(early_exit):
    scanner = _make_scanner(_EnumerationOnlyBackend({}), lambda *a: True,
                            restart_delay=.001, scan_wrapper_cmd=[])
    scanner.logger = Mock()
    errors = []
    real_popen = subprocess.Popen
    children = []
    # An exited child has no reader. Popen still provides a normal buffered
    # writer: its eight-byte write succeeds, then flush reliably hits EPIPE.
    script = ('import os; os.close(0)' if early_exit else
              'import sys,time; line=sys.stdin.buffer.readline(); '
              'sys.stdout.buffer.write(line); sys.stdout.buffer.flush(); time.sleep(30)')
    def spawn(*args, **kwargs):
        child = real_popen([sys.executable, '-u', '-c', script], **kwargs)
        children.append(child)
        if early_exit:
            child.wait(timeout=5)
        return child
    if early_exit:
        scanner.logger.error.side_effect = lambda *a, **k: scanner._scan_stop.set()
    else:
        scanner.consume_scan_chunk = lambda buf, data: (scanner._scan_stop.set() or '')
    with patch.object(module.subprocess, 'Popen', spawn), patch.object(
            sys, 'unraisablehook', lambda arg: errors.append((type(arg.object).__name__, repr(arg.exc_value)))):
        try:
            scanner._scan_worker_bluetoothctl()
            closed = [(p.stdin.closed, p.stdout.closed) for p in children]
            codes = [p.returncode for p in children]
            original_failed = (early_exit and isinstance(
                scanner.logger.error.call_args.args[-1], BrokenPipeError))
            # Mock call history must not retain the caught exception traceback
            # (and therefore the worker frame/Popen) past this collection.
            scanner.logger.reset_mock()
            children.clear()
            gc.collect()
            assert errors == []
            assert closed == [(True, True)]
            assert codes[0] is not None
            if early_exit:
                assert original_failed
        finally:
            for child in children:
                if child.poll() is None: child.kill(); child.wait(timeout=5)
                try: child.stdin.close()
                except BrokenPipeError: pass
                child.stdout.close()
            children.clear(); gc.collect(); scanner.stop()

