#!/usr/bin/env python3
"""Regression tests for the ASHA_CONTROL and RETRY settings profiles.

Pinned contracts:
* the profiles validate every field and reject invalid values with the
  registered key in the message;
* the Start payload is the protocol-defined five bytes
  [0x01, codec, audiotype, volume(int8), otherstate]; Stop is [0x02];
* the three retry policies are independent by construction: changing one
  operation's keys can never change another policy's runtime decision;
* unlimited survives config-file, environment and CLI resolution without
  being flattened to a finite default;
* the schema preflight carries the new domains (bounds/choices).
"""
import os
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (
    ASHA_CONTROL_DEFAULT_AUDIO_STATUS_ID,
    ASHA_CONTROL_DEFAULT_CONTROL_ID,
    AshaControlSettings,
    OperationRetryPolicy,
    RetryPolicySettings,
)


def config(data=None, argv=()):
    return ConfigResolver(ConfigLoader(vars(build_cli_parser().parse_args(argv)),
                                       file_data=data or {}), DEFAULTS)


class TestAshaControlSettings(unittest.TestCase):
    def test_defaults_construct_and_match_the_official_uuids(self):
        s = AshaControlSettings()
        self.assertEqual(s.control_id, ASHA_CONTROL_DEFAULT_CONTROL_ID)
        self.assertEqual(s.audio_status_id, ASHA_CONTROL_DEFAULT_AUDIO_STATUS_ID)
        # The registered defaults are the official ASHA GATT service values.
        self.assertEqual(s.control_id, 'f0d4de7e-4a88-476c-9d9f-1937b0996cc0')
        self.assertEqual(s.audio_status_id, '38663f1a-e711-4cac-b641-326b56404837')
        self.assertFalse(s.enabled)  # conservative default: no automatic commands
        # Per-action dispatch gates default to True: when the master switch is
        # enabled, the historical Start-on-STREAMING / Stop-on-PAUSED policy
        # is preserved unless one gate is explicitly turned off.
        self.assertTrue(s.start_dispatch_enabled)
        self.assertTrue(s.stop_dispatch_enabled)
        # The registered default implements the field-requested flapping
        # guard: a Stop only fires after the pause has held 30 seconds.
        self.assertEqual(s.stop_min_pause_seconds, 30.0)
        # The registered default re-arms the stop flag for every pause
        # episode that enters the minimum-pause window (per connection
        # session); 'once-per-session' is the explicit legacy rollback mode.
        self.assertEqual(s.stop_flag_rearm, 'per-pause-episode')
        self.assertEqual(s.other_state, 'auto')

    def test_start_payload_is_the_protocol_five_bytes(self):
        s = AshaControlSettings(codec=1, audio_type=3, volume='0x00')
        self.assertEqual(list(s.start_payload(1)), [0x01, 1, 3, 0x00, 1])
        self.assertEqual(list(s.stop_payload()), [0x02])

    def test_volume_byte_is_reinterpreted_as_signed_by_the_protocol(self):
        # 0x80 written verbatim; the aid reads it as -128 (muted).
        s = AshaControlSettings(volume='0x80')
        self.assertEqual(s.start_payload(0)[3], 0x80)

    def test_invalid_values_rejected_with_registered_key(self):
        cases = [
            (dict(control_id='not-a-uuid'), 'ASHA_CONTROL.CONTROL_ID'),
            (dict(audio_status_id='zz'), 'ASHA_CONTROL.AUDIO_STATUS_ID'),
            (dict(codec=0), 'ASHA_CONTROL.CODEC'),
            (dict(codec=256), 'ASHA_CONTROL.CODEC'),
            (dict(audio_type=4), 'ASHA_CONTROL.AUDIO_TYPE'),
            (dict(volume='0x1234'), 'ASHA_CONTROL.VOLUME'),
            (dict(other_state='sometimes'), 'ASHA_CONTROL.OTHER_STATE'),
            (dict(stop_flag_rearm='whenever'), 'ASHA_CONTROL.STOP_FLAG_REARM'),
            (dict(stop_flag_rearm=1), 'ASHA_CONTROL.STOP_FLAG_REARM'),
            (dict(write_timeout=0.05), 'ASHA_CONTROL.WRITE_TIMEOUT'),
            (dict(enabled='yes'), 'ASHA_CONTROL.ENABLED'),
            (dict(start_dispatch_enabled='yes'), 'ASHA_CONTROL.START_DISPATCH_ENABLED'),
            (dict(stop_dispatch_enabled=1), 'ASHA_CONTROL.STOP_DISPATCH_ENABLED'),
            (dict(retrigger_after_reconnect=1), 'ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT'),
            (dict(stop_min_pause_seconds='5'), 'ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'),
            (dict(stop_min_pause_seconds=-0.1), 'ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'),
            (dict(stop_min_pause_seconds=3600.1), 'ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS'),
        ]
        for over, key in cases:
            with self.subTest(key=key):
                with self.assertRaises(ValueError) as ctx:
                    AshaControlSettings(**over)
                self.assertIn(key, str(ctx.exception))

    def test_from_config_reaches_every_field(self):
        cfg = config({'ASHA_CONTROL': {
            'ENABLED': True, 'CODEC': 2, 'AUDIO_TYPE': 2, 'VOLUME': '0x10',
            'OTHER_STATE': 'connected', 'WRITE_TIMEOUT': 4.5,
            'RETRIGGER_AFTER_RECONNECT': True, 'REPORT_STATE_EVENTS': False,
            'START_DISPATCH_ENABLED': False, 'STOP_DISPATCH_ENABLED': False,
            'STOP_MIN_PAUSE_SECONDS': 12.0, 'STOP_FLAG_REARM': 'once-per-session',
        }})
        s = AshaControlSettings.from_config(cfg)
        self.assertTrue(s.enabled)
        self.assertEqual(s.codec, 2)
        self.assertEqual(s.audio_type, 2)
        self.assertEqual(s.volume, '0x10')
        self.assertEqual(s.other_state, 'connected')
        self.assertEqual(s.write_timeout, 4.5)
        self.assertTrue(s.retrigger_after_reconnect)
        self.assertFalse(s.report_state_events)
        self.assertFalse(s.start_dispatch_enabled)
        self.assertFalse(s.stop_dispatch_enabled)
        self.assertEqual(s.stop_min_pause_seconds, 12.0)
        self.assertEqual(s.stop_flag_rearm, 'once-per-session')

    def test_stop_flag_rearm_routes(self):
        # File tier.
        cfg = config({'ASHA_CONTROL': {'STOP_FLAG_REARM': 'once-per-session'}})
        self.assertEqual(
            AshaControlSettings.from_config(cfg).stop_flag_rearm,
            'once-per-session')
        # ENV tier beats the file tier.
        with patch.dict(os.environ, {
                'ASHA_ASHA_CONTROL_STOP_FLAG_REARM': 'per-pause-episode'}):
            cfg = config({'ASHA_CONTROL': {'STOP_FLAG_REARM': 'once-per-session'}})
            self.assertEqual(
                AshaControlSettings.from_config(cfg).stop_flag_rearm,
                'per-pause-episode')
        # CLI tier.
        cfg = config(argv=['--asha-control-stop-flag-rearm', 'once-per-session'])
        self.assertEqual(
            AshaControlSettings.from_config(cfg).stop_flag_rearm,
            'once-per-session')
        # Schema preflight rejects out-of-domain values before startup.
        cfg = config({'ASHA_CONTROL': {'STOP_FLAG_REARM': 'whenever'}})
        problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
        self.assertTrue(any('ASHA_CONTROL.STOP_FLAG_REARM' in p
                            for p in problems))

    def test_dispatch_gates_config_file_route(self):
        cfg = config({'ASHA_CONTROL': {
            'START_DISPATCH_ENABLED': False, 'STOP_DISPATCH_ENABLED': False}})
        s = AshaControlSettings.from_config(cfg)
        self.assertIs(s.start_dispatch_enabled, False)
        self.assertIs(s.stop_dispatch_enabled, False)

    def test_dispatch_gates_env_and_cli_routes(self):
        with patch.dict(os.environ, {
                'ASHA_ASHA_CONTROL_START_DISPATCH_ENABLED': 'false'}):
            cfg = config({'ASHA_CONTROL': {'STOP_DISPATCH_ENABLED': False}})
            s = AshaControlSettings.from_config(cfg)
            self.assertIs(s.start_dispatch_enabled, False)  # ENV beats the file
            self.assertIs(s.stop_dispatch_enabled, False)   # file tier
        cfg = config(argv=['--no-asha-control-start-dispatch-enabled'])
        self.assertIs(
            AshaControlSettings.from_config(cfg).start_dispatch_enabled, False)
        cfg = config(argv=['--asha-control-start-dispatch-enabled'])
        self.assertIs(
            AshaControlSettings.from_config(cfg).start_dispatch_enabled, True)

    def test_stop_min_pause_routes(self):
        # File tier.
        cfg = config({'ASHA_CONTROL': {'STOP_MIN_PAUSE_SECONDS': 45.0}})
        self.assertEqual(
            AshaControlSettings.from_config(cfg).stop_min_pause_seconds, 45.0)
        # ENV tier beats the file tier.
        with patch.dict(os.environ, {
                'ASHA_ASHA_CONTROL_STOP_MIN_PAUSE_SECONDS': '0'}):
            cfg = config({'ASHA_CONTROL': {'STOP_MIN_PAUSE_SECONDS': 45.0}})
            self.assertEqual(
                AshaControlSettings.from_config(cfg).stop_min_pause_seconds, 0.0)
        # CLI tier (0 = the historical immediate dispatch).
        cfg = config(argv=['--asha-control-stop-min-pause-seconds', '0'])
        self.assertEqual(
            AshaControlSettings.from_config(cfg).stop_min_pause_seconds, 0.0)
        # Schema preflight rejects out-of-domain values before startup.
        cfg = config({'ASHA_CONTROL': {'STOP_MIN_PAUSE_SECONDS': 3601.0}})
        problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
        self.assertTrue(any('ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS' in p
                            for p in problems))

    def test_env_and_cli_precedence(self):
        cfg = config(argv=['--asha-control-enabled', '--asha-control-codec', '7'])
        s = AshaControlSettings.from_config(cfg)
        self.assertTrue(s.enabled)
        self.assertEqual(s.codec, 7)
        # ENV wins over the file tier; CLI wins over ENV only with
        # ENV.CLI_OVER_ENV, so plain ENV beats the file value here.
        with patch.dict(os.environ, {'ASHA_ASHA_CONTROL_CODEC': '9'}):
            cfg2 = config({'ASHA_CONTROL': {'CODEC': 4}})
            self.assertEqual(AshaControlSettings.from_config(cfg2).codec, 9)

    def test_invalid_config_value_fails_preflight(self):
        cfg = config({'ASHA_CONTROL': {'CODEC': 0}})
        problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
        self.assertTrue(any('ASHA_CONTROL.CODEC' in p for p in problems))


class TestRetryPolicySettings(unittest.TestCase):
    def test_defaults_are_conservative_and_independent(self):
        r = RetryPolicySettings()
        self.assertFalse(r.volume.enabled)   # volume: legacy behaviour by default
        self.assertTrue(r.start.enabled)
        self.assertTrue(r.stop.enabled)
        self.assertEqual(r.start.max_retries, 3)
        self.assertEqual(r.stop.max_retries, 3)
        self.assertFalse(r.start.unlimited)
        self.assertFalse(r.stop.unlimited)
        self.assertEqual(r.volume.on_uncertain, 'never')

    def test_three_policies_are_independent_objects(self):
        r = RetryPolicySettings.from_config(config({'RETRY': {
            'START_MAX_RETRIES': 9, 'START_UNLIMITED': True,
            'STOP_ENABLED': False, 'VOLUME_DELAY_S': 1.25,
        }}))
        self.assertIsNone(r.start.additional_attempts())   # unlimited
        self.assertEqual(r.stop.additional_attempts(), 0)  # disabled
        self.assertEqual(r.volume.delay_s, 1.25)
        self.assertFalse(r.volume.unlimited)               # untouched
        self.assertEqual(r.volume.max_retries, 0)          # untouched default
        # Policy identity: the volume policy is a distinct object from start.
        self.assertIsNot(r.volume, r.start)
        self.assertIsNot(r.start, r.stop)

    def test_counting_semantics_via_additional_attempts(self):
        self.assertEqual(
            OperationRetryPolicy(True, 5, False, 0.1, 'never').additional_attempts(), 5)
        self.assertIsNone(
            OperationRetryPolicy(True, 5, True, 0.1, 'never').additional_attempts())
        self.assertEqual(
            OperationRetryPolicy(False, 5, True, 0.1, 'retry').additional_attempts(), 0)

    def test_invalid_values_carry_the_operation_context(self):
        with self.assertRaises(ValueError) as ctx:
            RetryPolicySettings.from_config(config({'RETRY': {'START_MAX_RETRIES': -1}}))
        self.assertIn('RETRY.START_', str(ctx.exception))
        with self.assertRaises(ValueError) as ctx:
            RetryPolicySettings.from_config(config({'RETRY': {'STOP_ON_UNCERTAIN': 'maybe'}}))
        self.assertIn('RETRY.STOP_', str(ctx.exception))

    def test_unlimited_survives_env_and_cli_resolution(self):
        with patch.dict(os.environ, {'ASHA_RETRY_START_UNLIMITED': 'true'}):
            cfg = config({'RETRY': {'START_MAX_RETRIES': 7}})
            self.assertTrue(RetryPolicySettings.from_config(cfg).start.unlimited)
        cfg = config(argv=['--retry-stop-unlimited', '--retry-stop-enabled'])
        stop = RetryPolicySettings.from_config(cfg).stop
        self.assertTrue(stop.unlimited and stop.enabled)
        self.assertIsNone(stop.additional_attempts())

    def test_schema_preflight_covers_the_new_domains(self):
        for key, value in [('RETRY.START_MAX_RETRIES', -1),
                           ('RETRY.STOP_DELAY_S', 61.0),
                           ('RETRY.VOLUME_ON_UNCERTAIN', 'maybe'),
                           ('ASHA_CONTROL.OTHER_STATE', 'sometimes'),
                           ('ASHA_CONTROL.STOP_FLAG_REARM', 'whenever')]:
            with self.subTest(key=key):
                section, name = key.split('.')
                cfg = config({section: {name: value}})
                problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
                self.assertTrue(any(key in p for p in problems), problems)

    def test_defaults_validate_clean(self):
        cfg = config({})
        self.assertEqual(ConfigValidator.validate(cfg, CONFIG_SCHEMA), [])


if __name__ == '__main__':
    unittest.main()
