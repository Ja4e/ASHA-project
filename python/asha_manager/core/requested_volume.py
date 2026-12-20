"""Last GUI-requested volume: one runtime holder shared by the GATT
trigger and the ASHA sink launch profile.

Field direction (2026-10-16): the volume a user requests through the GTK
GATT volume entry must drive BOTH automatic release points, so the two
paths stay consistent with what was requested through the GTK UI:

  * the state-change GATT trigger (AshaMonitor.perform_gatt_operations)
    pokes the requested hex byte instead of the configured
    GATT.VOLUME_VALUE / GATT.VOLUME_SEC_VALUE (UUID selection unchanged,
    same byte for both device roles -- exactly what the manual GTK write
    sends), and
  * the next ASHA sink launch (AshaProcessManager.start) feeds the
    requested byte to the sink as --volume, converted with
    hex_to_volume -- the exact inverse of the sink's own signed 8-bit
    two's-complement encoding (unsigned_byte = signed_volume & 0xFF,
    source-verified in the ASHA.SINK_VOLUME annotation).  The
    already-running sink is never adjusted (documented ASHA.SINK_VOLUME
    semantics: "the manager does not adjust the volume of an
    already-running sink"), so the converted value applies on every
    launch AFTER the request -- the second session onward.

The holder records the REQUEST (the ManualGattTrigger event the GTK UI
publishes), not the write outcome: "what the user requested through the
GTK UI" is the signal.  Invalid bytes are ignored (the GTK UI already
validates its entry; this is the defensive backstop so a malformed
status event can never corrupt the state or break a caller's thread).
This is runtime state only -- never persisted, never written back into
the config file, and it does not touch the per-device remembered volumes
(device_manager.set_vol) or the configured GATT.VOLUME_* settings.
"""
import re
import threading

from ..config.settings import ManualGattSettings

# One ASHA volume byte is one signed 8-bit two's-complement integer
# (ASHA.SINK_VOLUME annotation, source-verified in the sink: unsigned_byte
# = signed_volume & 0xFF).  These constants DOCUMENT that protocol and are
# the defaults of the registered ASHA.VOLUME_BYTE_* settings (see
# defaults.py) -- at runtime the settings, not these names, are read.
HEX_BASE = 16                     # int(..., 16): decode of one hex byte string
INT8_SIGN_BOUNDARY = 0x80         # bytes >= 0x80 decode negative (-128..-1)
INT8_MODULUS = 256                # h - 256 maps 0x80..0xFF to -128..-1
CANONICAL_BYTE_FORMAT = '0x%02X'  # one spelling everywhere the byte surfaces
# The registered settings ASHA.VOLUME_BYTE_BASE / VOLUME_BYTE_SIGN_BOUNDARY /
# VOLUME_BYTE_MODULUS / VOLUME_BYTE_FORMAT default to these exact values (see
# defaults.py) and are the single source of truth at runtime; the module
# constants document the protocol they reproduce.


def hex_to_volume(hex_str):
    """Convert a hex byte (e.g. '0xC0') to the --volume value.

    One signed 8-bit two's-complement decode of one ASHA volume byte:
    0x80..0xFF map to -128..-1 and 0x00..0x7F map to 0..127 (the sink's
    --volume argument accepts only -128..0 and rejects larger values, so
    a positive result must not be passed to it).  Examples: 0x80 -> -128, 0xC0 -> -64,
    0xFF -> -1.  This is the exact inverse of the sink's own encoding
    (unsigned_byte = signed_volume & 0xFF), so the byte a user requested
    through the GTK UI and the byte the sink itself would write describe
    the same loudness.  The registered ASHA.VOLUME_BYTE_* settings default
    to exactly this rule; RequestedVolumeState generalizes it with the
    configured base/boundary/modulus.
    """
    h = int(hex_str, HEX_BASE)
    return h - INT8_MODULUS if h >= INT8_SIGN_BOUNDARY else h


class RequestedVolumeState:
    """Thread-safe holder for the last GUI-requested ASHA volume byte.

    Writers: the BluetoothManager's ManualGattTrigger subscriber (the
    GTK UI's request path).  Readers: the GATT trigger's poke path
    (gatt-seq-<mac> threads) and the sink launcher (start/relaunch
    threads).  One lock guards the single field; readers get a snapshot
    value, never internal state.
    """

    def __init__(self, base=HEX_BASE, sign_boundary=INT8_SIGN_BOUNDARY,
                 modulus=INT8_MODULUS, byte_format=CANONICAL_BYTE_FORMAT):
        # Decode parameters come from the registered ASHA.VOLUME_BYTE_*
        # settings (captured by bootstrap from ProcessSettings); the defaults
        # reproduce the field-given hex_to_volume exactly.  Config-level
        # validation lives in ProcessSettings; this holder trusts its
        # snapshot like every other frozen settings consumer.
        self._lock = threading.Lock()
        self._volume = None
        self._base = base
        self._sign_boundary = sign_boundary
        self._modulus = modulus
        self._byte_format = byte_format

    def record(self, volume):
        """Record one GUI request; True when it was accepted.

        Accepts exactly the manual-GATT volume grammar (one hex byte,
        optional 0x/0X prefix) and normalizes to the canonical '0x%02X'
        form, so the GATT script template, the outcome reports and the
        launch log all show one spelling.  Anything else (non-string,
        wrong shape, empty) is ignored without raising.
        """
        if not isinstance(volume, str):
            return False
        candidate = volume.strip()
        if re.fullmatch(ManualGattSettings.VOLUME_PATTERN, candidate) is None:
            return False
        # Grammar-fixed hex decode of the INCOMING request (the GTK entry
        # grammar), re-spelled in the configured canonical form (ASHA.
        # VOLUME_BYTE_FORMAT; default '0x%02X' -- byte-identical to the
        # historical behavior).
        normalized = self._byte_format % int(candidate, HEX_BASE)
        with self._lock:
            self._volume = normalized
        return True

    def volume(self):
        """The last requested byte as canonical hex ('0xC0'), or None."""
        with self._lock:
            return self._volume

    def signed_volume(self):
        """The last requested byte decoded for the sink's --volume flag.

        Decodes with the configured ASHA.VOLUME_BYTE_* rule (defaults:
        signed 8-bit two's complement, the exact hex_to_volume inverse of
        the sink's encoding).  A spelling the configured base cannot decode
        is never fatal: the override is skipped (None) and the configured
        launch value stands, mirroring the holder's ignore-junk convention.
        """
        with self._lock:
            volume = self._volume
        if volume is None:
            return None
        try:
            h = int(volume, self._base)
        except ValueError:
            return None
        return h - self._modulus if h >= self._sign_boundary else h

    def clear(self):
        """Forget the request (shutdown/test isolation)."""
        with self._lock:
            self._volume = None
