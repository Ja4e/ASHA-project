"""Unsupported True is a validation failure, not an invented separation feature."""
from unittest.mock import patch
import pytest
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.migration import ConfigMigration
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config
from test_no_device_startup import invoke
from unittest.mock import Mock

KEY='APP.SEPARATE_BOOLEAN'
@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('raw',[True,1,'true','yes','on','1'])
def test_effective_true_is_rejected(raw):
    cfg=config({'APP':{'SEPARATE_BOOLEAN':raw}})
    assert any(KEY in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    assert ConfigValidator.validate(cfg,{KEY:CONFIG_SCHEMA[KEY]})

@pytest.mark.parametrize('raw',[False,0,'false','no','off','0'])
def test_effective_false_preserves_existing_boolean_coercions(raw):
    cfg=config({'APP':{'SEPARATE_BOOLEAN':raw}})
    assert cfg.get(KEY,bool) is False
    assert not ConfigValidator.validate(cfg,CONFIG_SCHEMA)

@pytest.mark.parametrize('argv,environment,valid',[
    (['--app-separate-boolean'],{},False),
    (['--no-app-separate-boolean'],{},True),
    (['--app-separate-boolean'],{'ASHA_APP_SEPARATE_BOOLEAN':'false'},True),
    (['--no-app-separate-boolean'],{'ASHA_APP_SEPARATE_BOOLEAN':'true'},False),
])
def test_tiers_apply_to_effective_value_not_shadowed_json(argv,environment,valid):
    with patch.dict('os.environ',environment):
        cfg=config({'APP':{'SEPARATE_BOOLEAN':True}},argv)
        errors=ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    assert (not errors)==valid

@pytest.mark.parametrize('data,argv,environment',[
    ({'APP':{'SEPARATE_BOOLEAN':True}},[],{}),
    ({},['--app-separate-boolean'],{}),
    ({},[],{'ASHA_APP_SEPARATE_BOOLEAN':'true'}),
    ({'ENV':{'PREFIX':'AID_'}},[],{'AID_APP_SEPARATE_BOOLEAN':'true'}),
    ({'global':{'Separate_boolean':True}},[],{}),
])
def test_real_bootstrap_rejects_before_os_and_workers(tmp_path,data,argv,environment,capsys):
    with patch.dict('os.environ',environment):
        assert invoke(tmp_path,data,argv)==DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert KEY in capsys.readouterr().err


def test_false_continues_to_existing_headless_guard_or_preparation(tmp_path):
    assert invoke(tmp_path,{'APP':{'SEPARATE_BOOLEAN':False}})==DEFAULTS['APP']['EXIT_CODE_NO_DEVICES']
    invoke(tmp_path,{'APP':{'SEPARATE_BOOLEAN':False,'PRIMARY_DEVICES':['Test Aid']}},allow=True)


def test_migration_retains_value_and_validation_rejects_it_without_rewriting():
    old={'global':{'Separate_boolean':True}}
    migrated=ConfigMigration.migrate_if_needed(old)
    assert migrated['APP']['SEPARATE_BOOLEAN'] is True
    assert old=={'global':{'Separate_boolean':True}}
    assert any(KEY in e for e in ConfigValidator.validate(config(migrated),CONFIG_SCHEMA))


def test_overlay_revalidation_and_restart_classification():
    base=config();session=SessionConfig(base)
    assert DEFAULTS['APP']['SEPARATE_BOOLEAN'] is False
    assert not ConfigValidator.validate(session,CONFIG_SCHEMA)
    session.set(KEY,True)
    assert any(KEY in e for e in ConfigValidator.validate(session,CONFIG_SCHEMA))
    session.set(KEY,False)
    assert not ConfigValidator.validate(session,CONFIG_SCHEMA)
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(KEY)=='session_restart'

