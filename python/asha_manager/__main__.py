#!/usr/bin/env python3
"""Entry point for the ASHA Bluetooth Manager package."""

import sys

from .cli import build_cli_parser


def main():
    parser = build_cli_parser()
    args = parser.parse_args()

    # Validate wrapper_cmd: reject empty string arguments
    if getattr(args, "wrapper_cmd", None) is not None and any(not arg for arg in args.wrapper_cmd):
        parser.error("--wrapper-cmd arguments must not be empty strings")

    # Defer heavy application imports until after arg parsing so that
    # --help / --version / parse errors do not pay the full subsystem
    # import cost (bootstrap pulls audio, bluetooth, psutil, settings).
    from .app.application import Application
    app = Application(args)
    sys.exit(app.run())


if __name__ == "__main__":
    main()

