"""Actual optional build-time capability phase with mocked OS/subprocess boundaries."""
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import subprocess
import pytest
from asha_manager.process import asha
from asha_manager.config.settings import AshaCapabilitySettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings, force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True): yield


def build_fixture(enabled=True,timeout=.37,auto_build=True):
    cfg=config({'ASHA':{'AUTO_SETCAP':enabled,'SETCAP_CMD':['cap-tool','cap-test']},'APP':{'SETCAP_TIMEOUT':timeout}})
    settings=bootstrap_settings('process_settings',cfg)
    force_fields(settings, auto_build=auto_build); force_fields(settings, expected_commit='expected'); force_fields(settings, verify_commit=False)
    owner=asha.AshaProcessManager(settings,Mock())
    return cfg,settings,owner

@pytest.mark.parametrize('enabled',[False,True])
@pytest.mark.parametrize('timeout',[0,.37])
@pytest.mark.parametrize('fails',[False,True])
def test_real_post_build_command_gate_argv_timeout_snapshot_and_failure_policy(enabled,timeout,fails):
    cfg,settings,owner=build_fixture(enabled,timeout)
    force_fields(settings, auto_setcap=not enabled); force_fields(settings, setcap_timeout=99)
    force_fields(settings, setcap_cmd=settings.setcap_cmd + ('mutated',))  # frozen tuple carrier
    cfg._loader._file_data['ASHA']['SETCAP_CMD'].append('source-mutated')
    def run(argv,**kwargs):
        if fails and argv[0]=='cap-tool': raise subprocess.TimeoutExpired(argv,timeout)
        return Mock(returncode=0)
    with ExitStack() as stack:
        stack.enter_context(patch.object(asha.os.path,'isfile',return_value=False))
        stack.enter_context(patch.object(asha.os.path,'isdir',return_value=True))
        stack.enter_context(patch.object(asha.os,'makedirs'))
        stack.enter_context(patch.object(asha.os,'open',return_value=42))
        stack.enter_context(patch.object(asha.os,'close'))
        stack.enter_context(patch.object(asha.fcntl,'flock'))
        command=stack.enter_context(patch.object(asha.subprocess,'run',side_effect=run))
        stack.enter_context(patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')))
        assert owner._auto_build() is True
    assert command.call_count==2+int(enabled)  # configure/build, then optional capability step
    cap=[c for c in command.call_args_list if c.args[0][0]=='cap-tool']
    assert len(cap)==int(enabled)
    if enabled:
        exe=asha.os.path.join(asha.os.path.expanduser(settings.clone_dir),settings.build_subdir,settings.executable_name)
        assert cap[0].args==(['cap-tool','cap-test',exe],)
        assert cap[0].kwargs=={'check':True,'timeout':timeout}
    assert owner.logger.warning.call_count==int(enabled and fails)

@pytest.mark.parametrize('early',['auto-build-off','already-built'])
def test_existing_early_returns_do_not_run_capability_command(early):
    # ASHA.AUTO_BUILD is captured at construction, so the
    # branch is chosen before the owner exists; assigning the carrier later
    # would silently exercise the other branch.
    _,settings,owner=build_fixture(auto_build=early!='auto-build-off')
    assert owner._source_settings.auto_build is (early!='auto-build-off')
    with patch.object(asha.os.path,'isfile',return_value=True) as isfile, patch.object(asha.subprocess,'run') as run:
        assert owner._auto_build() is True
    run.assert_not_called()
    # auto-build-off returns before any filesystem check; already-built at the binary check.
    assert isfile.call_count==int(early=='already-built')

@pytest.mark.parametrize('name,bad',[('auto_setcap',None),('auto_setcap',1),('auto_setcap','false'),
    ('setcap_cmd',[]),('setcap_cmd',['']),('setcap_cmd',['bad\0exe']),('setcap_cmd','command'),
    ('setcap_timeout',-1),('setcap_timeout',True),('setcap_timeout',float('nan')),('setcap_timeout',float('inf'))])
def test_invalid_direct_before_resources(name,bad):
    settings=bootstrap_settings('process_settings',config()); force_fields(settings, auto_setcap=True); force_fields(settings, **{name: bad})
    with patch.object(asha.threading,'Lock') as lock:
        with pytest.raises(ValueError): asha.AshaProcessManager(settings,Mock())
    lock.assert_not_called()

@pytest.mark.parametrize('section,key,bad',[('ASHA','AUTO_SETCAP','invalid'),('ASHA','SETCAP_CMD',[]),('APP','SETCAP_TIMEOUT','nan')])
def test_source_preflight_and_bootstrap(section,key,bad):
    data={'ASHA':{'AUTO_SETCAP':True}}
    data.setdefault(section,{})[key]=bad
    cfg=config(data)
    assert any(section+'.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): AshaCapabilitySettings.capture(bootstrap_settings('process_settings',cfg))


def test_precedence_overlay_frozen_defaults_and_classification():
    cfg=config({'ASHA':{'AUTO_SETCAP':False,'SETCAP_CMD':['json-cap']},'APP':{'SETCAP_TIMEOUT':4}},
        ['--auto-setcap','--asha-setcap-cmd=["cli-cap"]','--app-setcap-timeout=3'])
    with patch.dict('os.environ',{'ASHA_ASHA_AUTO_SETCAP':'false','ASHA_ASHA_SETCAP_CMD':'["env-cap"]','ASHA_APP_SETCAP_TIMEOUT':'2'}):
        old=AshaCapabilitySettings.from_config(cfg)
    assert (old.auto_setcap,old.setcap_cmd,old.setcap_timeout)==(False,('env-cap',),2)
    cli=AshaCapabilitySettings.from_config(cfg)
    assert (cli.auto_setcap,cli.setcap_cmd,cli.setcap_timeout)==(True,('cli-cap',),3)
    overlay=SessionConfig(cfg); overlay.set('APP.SETCAP_TIMEOUT',1)
    assert AshaCapabilitySettings.from_config(overlay).setcap_timeout==1
    assert old.setcap_timeout==2
    with pytest.raises(FrozenInstanceError): old.setcap_timeout=5
    assert AshaCapabilitySettings.capture(SimpleNamespace()).setcap_timeout==10
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in ('ASHA.AUTO_SETCAP','ASHA.SETCAP_CMD','APP.SETCAP_TIMEOUT'): assert handler.classify(key)=='session_restart'


def test_disabled_empty_command_legacy_direct_construction_is_preserved():
    settings=bootstrap_settings('process_settings',config())
    force_fields(settings, auto_setcap=False); force_fields(settings, setcap_cmd=[]); force_fields(settings, auto_build=False)
    owner=asha.AshaProcessManager(settings,Mock())
    force_fields(settings, auto_setcap=True)
    assert owner._capability_settings.auto_setcap is False
    assert owner._capability_settings.setcap_cmd==()
    with patch.object(asha.subprocess,'run') as run:
        assert owner._auto_build() is True
    run.assert_not_called()
    with pytest.raises(ValueError): AshaCapabilitySettings(True,[],10)

