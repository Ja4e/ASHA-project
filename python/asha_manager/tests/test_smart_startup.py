from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth.startup import ensure_bluetooth_service, _setup_if_authorized, BluetoothStartupError

def result(code=0,out='',err=''):
    return SimpleNamespace(returncode=code,stdout=out,stderr=err)

def test_active_never_starts_or_elevates():
    with patch('asha_manager.bluetooth.startup._run_setup',return_value=result(out='active\n')) as run, patch('asha_manager.bluetooth.startup._privileged') as sudo:
        ensure_bluetooth_service(Mock())
        assert run.call_count==1
        sudo.assert_not_called()

@pytest.mark.parametrize('state',['activating','reloading'])
def test_transition_observed_without_restart(state):
    with patch('asha_manager.bluetooth.startup._run_setup',return_value=result(3,state)) as run:
        ensure_bluetooth_service(Mock());assert run.call_count==1

@pytest.mark.parametrize('state',['inactive','failed'])
def test_service_start_without_elevation_when_authorized(state):
    with patch('asha_manager.bluetooth.startup._run_setup',side_effect=[result(3,state),result()]) as run, patch('asha_manager.bluetooth.startup._privileged') as sudo:
        ensure_bluetooth_service(Mock())
        assert run.call_args.args[0]==['systemctl','--no-ask-password','start','bluetooth.service']
        sudo.assert_not_called()

def test_permission_denied_requests_elevation_once():
    with patch('asha_manager.bluetooth.startup._run_setup',return_value=result(1,err='Interactive authentication required.')),patch('asha_manager.bluetooth.startup.os.geteuid',return_value=1000),patch('asha_manager.bluetooth.startup._privileged') as sudo:
        _setup_if_authorized(['rfkill','unblock','bluetooth'],Mock())
        sudo.assert_called_once_with(['rfkill','unblock','bluetooth'], settings=None)

def test_rfkill_authorized_without_sudo():
    with patch('asha_manager.bluetooth.startup._run_setup',return_value=result()),patch('asha_manager.bluetooth.startup._privileged') as sudo:
        _setup_if_authorized(['rfkill','unblock','bluetooth'],Mock());sudo.assert_not_called()

def test_nonpermission_failure_no_sudo():
    with patch('asha_manager.bluetooth.startup._run_setup',return_value=result(1,err='Unit not found')),patch('asha_manager.bluetooth.startup._privileged') as sudo:
        with pytest.raises(BluetoothStartupError):_setup_if_authorized(['systemctl','start','bluetooth.service'],Mock())
        sudo.assert_not_called()

def test_unknown_service_state_no_start():
    with patch('asha_manager.bluetooth.startup._run_setup',return_value=result(1,err='Failed to connect to bus')),patch('asha_manager.bluetooth.startup._privileged') as sudo:
        with pytest.raises(BluetoothStartupError):ensure_bluetooth_service(Mock())
        sudo.assert_not_called()

