#!/usr/bin/env python3
"""Regression tests for the registered volume-byte/command-byte settings.

Covers the seven settings that replaced the last named-constant pins of the
GUI-volume feature and the ASHA_CONTROL execute path:

* ASHA_CONTROL.OPCODE_START / OPCODE_STOP -- the AudioControlPoint command
  bytes (defaults reproduce the official ASHA opcodes 1/2 exactly);
* ASHA_CONTROL.VOLUME_BASE -- the base that decodes the registered
  ASHA_CONTROL.VOLUME byte string into the Start payload byte (coherence:
  a VOLUME the base cannot decode is rejected before any resource);
* ASHA.VOLUME_BYTE_BASE / VOLUME_BYTE_SIGN_BOUNDARY / VOLUME_BYTE_MODULUS /
  VOLUME_BYTE_FORMAT -- the requested-volume byte decode consumed by
  RequestedVolumeState (defaults reproduce the field-given hex_to_volume
  rule exactly: 16/128/256/'0x%02X', the inverse of the sink's
  unsigned_byte = signed_volume & 0xFF encoding).

Pinned contracts: registration + defaults, owner-profile validation
(invalid before any resource), file/ENV/CLI tiers with precedence, holder
integration (nondefault decode rule, canonical spelling, never-fatal
skipped override), 256-value equivalence with hex_to_volume, and the
catalog/schema preflight domains.
"""
import os
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.cli import build_cli_parser
from asha_manager.config.catalog import configuration_options
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigLoader
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (
    AshaControlSettings, ProcessSettings,
)
from asha_manager.core.requested_volume import (
    RequestedVolumeState, hex_to_volume,
)


def config(data=None, argv=()):
    return ConfigResolver(ConfigLoader(vars(build_cli_parser().parse_args(argv)),
                                       file_data=data or {}), DEFAULTS)


# --- ProcessSettings factory (mirrors test_asha_sink_volume._carrier) ----------

def _carrier(**overrides):
    return ProcessSettings(
        startup_delay=0.0, startup_ready_marker='', startup_ready_timeout=1.0,
        terminate_grace=1.0, terminate_poll=0.1, select_timeout=0.1,
        read_buf_size=1, args=[], extra_args=[],
        terminate_signal='SIGTERM', force_kill_signal='SIGKILL', kill_settle_delay=0.0,
        critical_restart=False, restart_on_critical=False, timeout_teardown=False,
        auto_build=False, auto_setcap=False, cmake_args=[], make_args=[], setcap_cmd=[],
        wrapper_cmd=[], use_pty=False, use_process_group=False,
        close_fds=True, cleanup_signal='SIGTERM', proc_name='asha_pipewire_sink',
        clone_dir='~/x', build_subdir='b', executable_name='asha_pipewire_sink',
        repo_url='r', expected_commit='c', verify_commit=False,
        kill_existing_deadline=1.0, kill_poll_interval=0.1, kill_retry_count=1,
        terminate_wait_timeout=1.0, post_sigkill_wait_timeout=1.0,
        sink_volume=-64, **overrides)


class TestRegisteredDefaults(unittest.TestCase):
    def test_seven_settings_are_registered_with_protocol_defaults(self):
        self.assertEqual(DEFAULTS['ASHA_CONTROL']['OPCODE_START'], 1)
        self.assertEqual(DEFAULTS['ASHA_CONTROL']['OPCODE_STOP'], 2)
        self.assertEqual(DEFAULTS['ASHA_CONTROL']['VOLUME_BASE'], 16)
        self.assertEqual(DEFAULTS['ASHA']['VOLUME_BYTE_BASE'], 16)
        self.assertEqual(DEFAULTS['ASHA']['VOLUME_BYTE_SIGN_BOUNDARY'], 128)
        self.assertEqual(DEFAULTS['ASHA']['VOLUME_BYTE_MODULUS'], 256)
        self.assertEqual(DEFAULTS['ASHA']['VOLUME_BYTE_FORMAT'], '0x%02X')

    def test_defaults_reproduce_hex_to_volume_exactly(self):
        profile = AshaControlSettings()
        carrier = _carrier()
        # Construct for its validation side effect (rejected values raise).
        RequestedVolumeState(
            base=carrier.volume_byte_base,
            sign_boundary=carrier.volume_byte_sign_boundary,
            modulus=carrier.volume_byte_modulus,
            byte_format=carrier.volume_byte_format)
        for byte in range(256):
            self.assertEqual(hex_to_volume('0x%02X' % byte), (byte & 0xFF) - 256
                             if byte >= 0x80 else byte)
        self.assertEqual((profile.opcode_start, profile.opcode_stop),
                         (1, 2))

    def test_catalog_carries_cli_and_env_names(self):
        keys = {o.key: o for o in configuration_options()}
        for key, flag, env in (
                ('ASHA_CONTROL.OPCODE_START', '--asha-control-opcode-start',
                 'ASHA_ASHA_CONTROL_OPCODE_START'),
                ('ASHA_CONTROL.OPCODE_STOP', '--asha-control-opcode-stop',
                 'ASHA_ASHA_CONTROL_OPCODE_STOP'),
                ('ASHA_CONTROL.VOLUME_BASE', '--asha-control-volume-base',
                 'ASHA_ASHA_CONTROL_VOLUME_BASE'),
                ('ASHA.VOLUME_BYTE_BASE', '--asha-volume-byte-base',
                 'ASHA_ASHA_VOLUME_BYTE_BASE'),
                ('ASHA.VOLUME_BYTE_SIGN_BOUNDARY', '--asha-volume-byte-sign-boundary',
                 'ASHA_ASHA_VOLUME_BYTE_SIGN_BOUNDARY'),
                ('ASHA.VOLUME_BYTE_MODULUS', '--asha-volume-byte-modulus',
                 'ASHA_ASHA_VOLUME_BYTE_MODULUS'),
                ('ASHA.VOLUME_BYTE_FORMAT', '--asha-volume-byte-format',
                 'ASHA_ASHA_VOLUME_BYTE_FORMAT')):
            self.assertIn(key, keys)
            self.assertEqual(keys[key].cli_flag, flag)
            self.assertEqual(keys[key].env_name, env)

    def test_schema_domains_are_registered(self):
        self.assertEqual(CONFIG_SCHEMA['ASHA_CONTROL.OPCODE_START'],
                         {'type': int, 'min': 0, 'max': 255, 'allow_random': False})
        self.assertEqual(CONFIG_SCHEMA['ASHA_CONTROL.OPCODE_STOP'],
                         {'type': int, 'min': 0, 'max': 255, 'allow_random': False})
        self.assertEqual(CONFIG_SCHEMA['ASHA_CONTROL.VOLUME_BASE']['min'], 2)
        self.assertEqual(CONFIG_SCHEMA['ASHA_CONTROL.VOLUME_BASE']['max'], 36)
        self.assertEqual(CONFIG_SCHEMA['ASHA.VOLUME_BYTE_BASE']['max'], 36)
        self.assertEqual(CONFIG_SCHEMA['ASHA.VOLUME_BYTE_SIGN_BOUNDARY']['min'], 0)
        self.assertEqual(CONFIG_SCHEMA['ASHA.VOLUME_BYTE_MODULUS']['max'], 65536)
        self.assertEqual(CONFIG_SCHEMA['ASHA.VOLUME_BYTE_FORMAT']['type'], str)


class TestAshaControlCommandBytes(unittest.TestCase):
    def test_default_payloads_reproduce_the_official_opcodes(self):
        profile = AshaControlSettings()
        self.assertEqual(profile.stop_payload(), (2,))
        self.assertEqual(profile.start_payload(1)[0], 1)

    def test_nondefault_opcodes_change_the_written_bytes(self):
        profile = AshaControlSettings(opcode_start=0x11, opcode_stop=0x22,
                                      volume='0x0A')
        self.assertEqual(profile.stop_payload(), (0x22,))
        self.assertEqual(profile.start_payload(0)[0], 0x11)

    def test_opcode_validation_rejects_out_of_domain(self):
        for kwargs, key in (
                (dict(opcode_start=True), 'OPCODE_START'),
                (dict(opcode_start=-1), 'OPCODE_START'),
                (dict(opcode_start=256), 'OPCODE_START'),
                (dict(opcode_start='1'), 'OPCODE_START'),
                (dict(opcode_stop=True), 'OPCODE_STOP'),
                (dict(opcode_stop=-2), 'OPCODE_STOP'),
                (dict(opcode_stop=999), 'OPCODE_STOP')):
            with self.assertRaises(ValueError) as ctx:
                AshaControlSettings(**kwargs)
            self.assertIn('ASHA_CONTROL.' + key, str(ctx.exception))

    def test_volume_base_default_decodes_the_registered_volume(self):
        profile = AshaControlSettings(volume='0x00')
        self.assertEqual(profile.start_payload(0)[3], 0)

    def test_nondefault_volume_base_is_honored(self):
        # '12' spelled in base 8 decodes to decimal 10 (the grammar stays
        # byte-shaped; the base is the owner's choice as long as it decodes).
        profile = AshaControlSettings(volume='12', volume_base=8)
        self.assertEqual(profile.start_payload(0)[3], 10)

    def test_incoherent_volume_base_is_rejected_before_any_resource(self):
        with self.assertRaises(ValueError) as ctx:
            AshaControlSettings(volume='0x00', volume_base=10)
        self.assertIn('ASHA_CONTROL.VOLUME', str(ctx.exception))
        with self.assertRaises(ValueError):
            AshaControlSettings(volume_base=True)
        with self.assertRaises(ValueError):
            AshaControlSettings(volume_base=37)

    def test_from_config_reaches_the_new_fields(self):
        cfg = config({'ASHA_CONTROL': {'OPCODE_START': 5, 'OPCODE_STOP': 6,
                                       'VOLUME_BASE': 16}})
        profile = AshaControlSettings.from_config(cfg)
        self.assertEqual((profile.opcode_start, profile.opcode_stop,
                          profile.volume_base), (5, 6, 16))

    def test_cli_and_env_tiers_with_precedence(self):
        cfg = config(argv=['--asha-control-opcode-start', '7'])
        self.assertEqual(AshaControlSettings.from_config(cfg).opcode_start, 7)
        with patch.dict(os.environ, {'ASHA_ASHA_CONTROL_OPCODE_STOP': '8'}):
            cfg2 = config({'ASHA_CONTROL': {'OPCODE_STOP': 6}})
            self.assertEqual(AshaControlSettings.from_config(cfg2).opcode_stop, 8)

    def test_schema_preflight_rejects_out_of_domain(self):
        from asha_manager.config.loader import ConfigValidator
        for key, value in (('ASHA_CONTROL.OPCODE_START', 300),
                           ('ASHA_CONTROL.OPCODE_STOP', -1),
                           ('ASHA_CONTROL.VOLUME_BASE', 1),
                           ('ASHA.VOLUME_BYTE_BASE', 37),
                           ('ASHA.VOLUME_BYTE_SIGN_BOUNDARY', 70000),
                           ('ASHA.VOLUME_BYTE_MODULUS', 1)):
            cfg = config({key.split('.')[0]: {key.split('.')[1]: value}})
            problems = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
            self.assertTrue(any(key in p for p in problems), (key, problems))


class TestProcessSettingsDecodeValidation(unittest.TestCase):
    def test_carrier_defaults_reproduce_the_field_given_rule(self):
        carrier = _carrier()
        self.assertEqual((carrier.volume_byte_base,
                          carrier.volume_byte_sign_boundary,
                          carrier.volume_byte_modulus,
                          carrier.volume_byte_format), (16, 128, 256, '0x%02X'))

    def test_carrier_accepts_a_coherent_nondefault_rule(self):
        carrier = _carrier(volume_byte_base=16, volume_byte_sign_boundary=256,
                           volume_byte_modulus=256, volume_byte_format='%02x')
        self.assertEqual(carrier.volume_byte_sign_boundary, 256)

    def test_carrier_rejects_out_of_domain_decode_parameters(self):
        for kwargs, key in (
                (dict(volume_byte_base=True), 'VOLUME_BYTE_BASE'),
                (dict(volume_byte_base=1), 'VOLUME_BYTE_BASE'),
                (dict(volume_byte_base=37), 'VOLUME_BYTE_BASE'),
                (dict(volume_byte_modulus=True), 'VOLUME_BYTE_MODULUS'),
                (dict(volume_byte_modulus=1), 'VOLUME_BYTE_MODULUS'),
                (dict(volume_byte_modulus=65537), 'VOLUME_BYTE_MODULUS'),
                (dict(volume_byte_sign_boundary=True), 'VOLUME_BYTE_SIGN_BOUNDARY'),
                (dict(volume_byte_sign_boundary=-1), 'VOLUME_BYTE_SIGN_BOUNDARY'),
                (dict(volume_byte_sign_boundary=257), 'VOLUME_BYTE_SIGN_BOUNDARY'),
                (dict(volume_byte_format='%d'), 'VOLUME_BYTE_FORMAT'),
                (dict(volume_byte_format='%s'), 'VOLUME_BYTE_FORMAT'),
                (dict(volume_byte_format='0x%2d'), 'VOLUME_BYTE_FORMAT'),
                (dict(volume_byte_format='volume %02X'), 'VOLUME_BYTE_FORMAT'),
                (dict(volume_byte_format=7), 'VOLUME_BYTE_FORMAT')):
            with self.assertRaises(ValueError) as ctx:
                _carrier(**kwargs)
            self.assertIn('ASHA.' + key, str(ctx.exception))

    def test_carrier_rejects_a_format_the_base_cannot_decode(self):
        # '0x'-prefixed spelling never decodes under a non-hex base.
        with self.assertRaises(ValueError) as ctx:
            _carrier(volume_byte_base=36, volume_byte_format='0x%02X')
        self.assertIn('ASHA.VOLUME_BYTE_FORMAT', str(ctx.exception))


class TestHolderIntegration(unittest.TestCase):
    def _holder(self, **overrides):
        carrier = _carrier(**overrides)
        return RequestedVolumeState(
            base=carrier.volume_byte_base,
            sign_boundary=carrier.volume_byte_sign_boundary,
            modulus=carrier.volume_byte_modulus,
            byte_format=carrier.volume_byte_format)

    def test_default_rule_matches_hex_to_volume_for_every_byte(self):
        holder = self._holder()
        for byte in range(256):
            holder.clear()
            self.assertTrue(holder.record('0x%02X' % byte))
            self.assertEqual(holder.signed_volume(), hex_to_volume('0x%02X' % byte))

    def test_default_rule_keeps_the_canonical_spelling(self):
        holder = self._holder()
        holder.record('0xC0')
        self.assertEqual(holder.volume(), '0xC0')
        holder.record('c0')
        self.assertEqual(holder.volume(), '0xC0')

    def test_unsigned_variant_decodes_positive(self):
        # boundary == modulus never subtracts: the byte is read unsigned.
        holder = self._holder(volume_byte_sign_boundary=256,
                              volume_byte_modulus=256)
        holder.record('0xC0')
        self.assertEqual(holder.signed_volume(), 192)
        holder.record('0x7F')
        self.assertEqual(holder.signed_volume(), 127)

    def test_nondefault_format_flows_into_the_canonical_spelling(self):
        holder = self._holder(volume_byte_format='%02x')
        holder.record('0xC0')
        self.assertEqual(holder.volume(), 'c0')
        self.assertEqual(holder.signed_volume(), -64)

    def test_undecodable_spelling_skips_the_override_never_fatal(self):
        # A carrier format/base combination that passed validation still
        # guards the runtime decode: the override is skipped (None) and the
        # configured launch value stands.
        holder = self._holder()
        holder._volume = 'zz'  # direct state injection: malformed runtime value
        self.assertIsNone(holder.signed_volume())

    def test_256_value_round_trip_through_the_sink_encoding(self):
        for base, boundary, modulus, fmt in ((16, 128, 256, '0x%02X'),
                                             (16, 256, 256, '%02X'),
                                             (16, 0, 256, '0x%02x')):
            holder = self._holder(volume_byte_base=base,
                                  volume_byte_sign_boundary=boundary,
                                  volume_byte_modulus=modulus,
                                  volume_byte_format=fmt)
            for byte in range(256):
                holder.clear()
                self.assertTrue(holder.record('%02X' % byte))
                value = holder.signed_volume()
                spelling = fmt % (value & (modulus - 1))
                self.assertEqual(int(spelling, base) - modulus
                                 if int(spelling, base) >= boundary else int(spelling, base),
                                 value)


if __name__ == '__main__':
    unittest.main()
