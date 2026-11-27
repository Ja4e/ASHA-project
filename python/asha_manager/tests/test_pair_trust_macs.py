"""APP.PAIR_TRUST_MACS: optional MAC allowlist for the PAIR_TRUST_ALL post-connect
trust/pair preparation (real tail, real bootstrap expression; backend effects are mocks)."""
import json
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.bluetooth import connector as cm
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import ConnectorPreparationSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config, bootstrap_settings
from test_connection_outcome_profile import make_connector
from test_connect_dedup_and_trace import _settings
from test_connector_preparation_profile import tail


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def test_default_is_empty_and_keeps_existing_behavior():
    assert DEFAULTS['APP']['PAIR_TRUST_MACS'] == []
    assert 'APP.PAIR_TRUST_MACS' in CONFIG_SCHEMA  # else the whole preparation preflight is skipped
    prep = ConnectorPreparationSettings()
    assert prep.pair_trust_macs == () and prep.pair_trust_allowed('66:66:66:66:66:66') is True
    assert ConnectorPreparationSettings.capture(SimpleNamespace()).pair_trust_macs == ()


@pytest.mark.parametrize('pair_trust_all', [False, True])
@pytest.mark.parametrize('macs,expected_allowed', [
    ((), True),                              # empty: every admitted device (historical)
    (('AA:BB:CC:DD:EE:FF',), True),          # listed
    (('aa:bb:cc:dd:ee:ff',), True),          # case-insensitive
    (('11:22:33:44:55:66',), False),         # not listed
])
def test_actual_tail_pairs_only_allowed_macs(pair_trust_all, macs, expected_allowed):
    owner = make_connector(_settings(pair_trust_all=pair_trust_all, pair_trust_macs=macs))
    direct = Mock()
    owner.backend = SimpleNamespace(trust_and_pair=direct)
    mac = 'AA:BB:CC:DD:EE:FF'
    owner._is_obsolete = Mock(return_value=False)
    owner.runtime.asha_started = True
    with patch.object(cm, 'log_snapshot'):
        owner._run_post_connect_tail(mac, 'device', 'secondary')
    should_pair = pair_trust_all and expected_allowed
    assert direct.call_count == int(should_pair)
    if should_pair:
        direct.assert_called_once_with(mac)
    refused = [c for c in owner.logger.info.call_args_list if 'APP.PAIR_TRUST_MACS' in str(c)]
    assert len(refused) == int(pair_trust_all and not expected_allowed)
    owner._connection_delay.start.assert_called_once()  # refusal does not abort the tail


def test_refused_device_still_uses_pool_fallback_gate():
    owner = make_connector(_settings(pair_trust_all=True, pair_trust_macs=('11:22:33:44:55:66',)))
    pooled = Mock()
    owner.backend = SimpleNamespace(pool=SimpleNamespace(trust_and_pair=pooled))
    tail(owner, 'secondary')
    pooled.assert_not_called()
    owner.logger.warning.assert_not_called()  # not the "unsupported backend" warning


@pytest.mark.parametrize('bad', [None, 'AA:BB:CC:DD:EE:FF', ['AA:BB:CC:DD:EE:FF\n'], ['R-Phonak hearing aid'],
                                 ['AA:BB:CC:DD:EE'], ['AA-BB-CC-DD-EE-FF'], [1]])
def test_invalid_typed_before_resources(bad):
    with patch.object(cm.threading, 'Semaphore') as semaphore:
        with pytest.raises(ValueError, match='APP.PAIR_TRUST_MACS'):
            make_connector(_settings(pair_trust_macs=bad))
    semaphore.assert_not_called()


def test_invalid_source_fails_startup_preflight():
    cfg = config({'APP': {'PAIR_TRUST_MACS': ['R-Phonak hearing aid']}})
    errors = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
    assert any('APP.PAIR_TRUST_MACS' in e for e in errors)


def test_sources_precedence_frozen_and_classification():
    macs = ['aa:bb:cc:dd:ee:ff', '11:22:33:44:55:66']
    capture = lambda cfg: ConnectorPreparationSettings.capture(bootstrap_settings('connector_settings', cfg))
    assert capture(config({'APP': {'PAIR_TRUST_MACS': macs}})).pair_trust_macs == ('AA:BB:CC:DD:EE:FF', '11:22:33:44:55:66')
    with patch.dict('os.environ', {'ASHA_APP_PAIR_TRUST_MACS': json.dumps(macs[:1])}):
        assert capture(config({'APP': {'PAIR_TRUST_MACS': macs}})).pair_trust_macs == ('AA:BB:CC:DD:EE:FF',)
    cli = config({}, ['--app-pair-trust-macs', json.dumps(macs[1:])])
    assert capture(cli).pair_trust_macs == ('11:22:33:44:55:66',)
    prep = capture(cli)
    with pytest.raises(FrozenInstanceError):
        prep.pair_trust_macs = ()
    assert ConfigChangeHandler(Mock(), Mock(), Mock()).classify('APP.PAIR_TRUST_MACS') == 'session_restart'

