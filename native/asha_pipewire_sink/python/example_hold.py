#!/usr/bin/env python3
"""Usage example: hold audio forwarding around an ASHA stream recovery.

Run the sink normally (the control socket is created automatically when
XDG_RUNTIME_DIR is set):

    asha_pipewire_sink

Then run this example:

    python3 python/example_hold.py [socket_path]

The example holds forwarding, reports the native gate state, and releases
again. The PipeWire sink stays active and any player keeps playing the whole
time; the hearing aids simply do not receive audio while the gate is held,
and only fresh audio is forwarded after the release.

The middle section shows where a controller would perform its own ASHA
stream recovery using the project's EXISTING mechanisms. This example does
not touch the ASHA stream at all: holding and releasing audio is an audio
delivery control, not an ASHA protocol command.
"""

import asyncio
import sys

from asha_forwarding_control import (
    AshaForwardingController,
    ControlError,
    ControlUnavailableError,
)


async def main() -> int:
    if len(sys.argv) > 1:
        controller = AshaForwardingController(sys.argv[1])
    else:
        try:
            controller = AshaForwardingController.default_path()
        except ControlUnavailableError as e:
            print(f"error: {e}", file=sys.stderr)
            return 2

    try:
        await controller.connect()
    except ControlUnavailableError as e:
        print(f"error: {e}", file=sys.stderr)
        print("Is asha_pipewire_sink running? (control socket must exist)", file=sys.stderr)
        return 2

    try:
        # 1. Hold audio forwarding. Acknowledgment means the native gate is
        #    closed: no further frame can reach the ASHA transport, queued
        #    audio will be discarded, and the PipeWire sink stays active.
        state = await controller.hold_forwarding(True)
        print(f"forwarding held: {state}")

        # 2. If your recovery procedure requires it, stop or close the ASHA
        #    stream here using the project's existing mechanisms. Holding
        #    audio does NOT do this for you.
        #    ... existing ASHA stop / close ...
        # 3. Perform the recovery or restart.
        #    ... existing ASHA start / restart ...
        # 4. Verify readiness with the strongest confirmation available. The
        #    sink currently cannot confirm that the hearing aids are ready
        #    to receive; a successful ASHA Start does not prove readiness.
        #    Decide yourself when to release.

        # 5. Release the hold. Fresh audio is forwarded; nothing that was
        #    captured before or during the hold is replayed.
        state = await controller.hold_forwarding(False)
        print(f"forwarding released: {state}")

        # Verify the native state explicitly if desired.
        state = await controller.query_state()
        print(f"native state: {state}")
        return 0
    except ControlError as e:
        # Timeouts, native termination, IPC failures all surface here. The
        # gate state is unknown after some of these; re-query before relying
        # on it. Note: a failed release attempt does NOT auto-release
        # anything; the hold stays engaged until the native side says OK.
        print(f"control error: {e}", file=sys.stderr)
        return 1
    finally:
        await controller.close()


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))
