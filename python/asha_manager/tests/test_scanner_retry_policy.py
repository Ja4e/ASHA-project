"""Cancellation and wrapper classification use only mocked I/O and event waits."""
import errno
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import scanner as module
from test_scanner_profiles import make

@pytest.mark.parametrize('failure', [errno.EACCES, errno.EPERM, errno.EMFILE, errno.ENOMEM, errno.ENOEXEC, errno.ENOTDIR])
def test_non_missing_spawn_error_keeps_wrapper_and_cached_backoff(failure):
    cfg,m,_=make({'SCAN':{'WRAPPER_CMD':['wrapper'], 'RESTART_DELAY':19.}})
    cfg._loader._file_data['SCAN']['RESTART_DELAY']=99.
    with patch.object(module.subprocess,'Popen',side_effect=OSError(failure,'fake')) as popen, \
         patch.object(m._scan_stop,'wait',return_value=True) as wait:
        m._scan_worker_bluetoothctl()
    assert popen.call_count==1
    assert popen.call_args.args[0][0]=='wrapper'
    assert not m._scan_wrapper_unavailable
    wait.assert_called_once_with(19.)


def test_missing_wrapper_falls_back_once_without_wait_then_missing_client_backs_off():
    _,m,_=make({'SCAN':{'WRAPPER_CMD':['wrapper'], 'RESTART_DELAY':7.},
                'BTP':{'BLUETOOTHCTL_CMD':['client','option']}})
    with patch.object(module.subprocess,'Popen',side_effect=FileNotFoundError(errno.ENOENT,'fake')) as popen, \
         patch.object(m._scan_stop,'wait',return_value=True) as wait:
        m._scan_worker_bluetoothctl()
    assert [c.args[0] for c in popen.call_args_list]==[['wrapper','client','option'],['client','option']]
    assert m._scan_wrapper_unavailable
    wait.assert_called_once_with(7.)


@pytest.mark.parametrize('stage', ['write','flush','fcntl','select','read','parse'])
def test_post_spawn_failure_never_disables_wrapper_and_cleanup_precedes_wait(stage):
    _,m,_=make({'SCAN':{'WRAPPER_CMD':['wrapper'], 'RESTART_DELAY':11.}})
    proc=Mock();proc.poll.return_value=None;proc.stdout.fileno.return_value=8
    error=OSError(errno.ENOENT,'post-spawn failure is not missing wrapper')
    m.consume_scan_chunk=Mock(return_value='')
    if stage in ('write','flush'):getattr(proc.stdin,stage).side_effect=error
    with patch.object(module.subprocess,'Popen',return_value=proc) as popen, \
         patch.object(module.fcntl,'fcntl') as fcntl, \
         patch.object(module.select,'select',return_value=([8],[],[])) as select, \
         patch.object(module.os,'read',return_value=b'data\n') as read:
        targets={'fcntl':fcntl,'select':select,'read':read,'parse':m.consume_scan_chunk}
        if stage in targets:targets[stage].side_effect=error
        def stopped_after_cleanup(seconds):
            assert seconds==11.
            proc.terminate.assert_called_once();proc.wait.assert_called_once()
            proc.stdin.close.assert_called_once();proc.stdout.close.assert_called_once()
            return True
        with patch.object(m._scan_stop,'wait',side_effect=stopped_after_cleanup) as wait:
            m._scan_worker_bluetoothctl()
    assert popen.call_count==1
    assert not m._scan_wrapper_unavailable
    assert wait.call_count==1


@pytest.mark.parametrize('spawn_error',[False,True])
def test_stop_during_failure_or_normal_exit_does_not_sleep_or_respawn(spawn_error):
    _,m,_=make({'SCAN':{'RESTART_DELAY':300.}})
    proc=Mock();proc.poll.return_value=0
    def spawn(*args,**kwargs):
        m._scan_stop.set()
        if spawn_error:raise PermissionError(errno.EACCES,'fake')
        return proc
    with patch.object(module.subprocess,'Popen',side_effect=spawn) as popen, \
         patch.object(module.fcntl,'fcntl'),patch.object(module.time,'sleep') as sleep, \
         patch.object(m._scan_stop,'wait',wraps=m._scan_stop.wait) as wait:
        m._scan_worker_bluetoothctl()
    sleep.assert_not_called();assert popen.call_count==1
    wait.assert_called_once_with(300.)
    if not spawn_error:
        proc.stdin.close.assert_called_once();proc.stdout.close.assert_called_once()


def test_filter_arguments_copied_before_external_mutation_and_used_for_dispatch():
    _,base,_=make()
    primary=['left'];secondary=['right'];callback=Mock()
    with patch.object(module,'ThreadPoolExecutor'):
        scanner=module.BluetoothScanner(base.settings,Mock(),base.backend,primary,secondary,Mock())
    scanner.set_device_callback(callback)
    primary[:]=['intruder'];secondary.clear()
    scanner._maybe_dispatch('one','left aid');scanner._maybe_dispatch('two','right aid')
    scanner._maybe_dispatch('three','intruder aid')
    assert scanner._primary_devices==('left',) and scanner._secondary_devices==('right',)
    assert [c.args[1:] for c in scanner._connect_pool.submit.call_args_list]==[('one','left aid'),('two','right aid')]
    assert 'three' not in scanner._processed

