from .config.defaults import DEFAULTS
from .config.settings import LogColorSettings, LogSetupSettings
from types import MappingProxyType
import logging
import re

try:
    from colorama import Fore, Style
    from colorama import init as colorama_init

    HAS_COLOR = True
except ImportError:
    HAS_COLOR = False

    class _DummyColor:
        _known = {
            "BLACK",
            "BLUE",
            "CYAN",
            "GREEN",
            "MAGENTA",
            "RED",
            "WHITE",
            "YELLOW",
            "LIGHTBLACK_EX",
            "LIGHTBLUE_EX",
            "LIGHTCYAN_EX",
            "LIGHTGREEN_EX",
            "LIGHTMAGENTA_EX",
            "LIGHTRED_EX",
            "LIGHTWHITE_EX",
            "LIGHTYELLOW_EX",
            "RESET",
            "RESET_ALL",
        }

        def __getattr__(self, name):
            if name in self._known:
                return ""
            raise AttributeError(f"'{type(self).__name__}' has no attribute '{name}'")

    Fore = Style = _DummyColor()


def _resolve_color(name: str) -> str:
    if not HAS_COLOR or not name:
        return ""
    upper = name.upper()
    if not hasattr(Fore, upper):
        return ""
    return getattr(Fore, upper)


def setup_logging(config):
    settings = LogSetupSettings.from_config(config)
    level = logging.DEBUG if settings.debug else logging.INFO
    # Initialize colorama here instead of at import time (importing logger.py
    # no longer wraps stdio, so --help and parse errors do not pay for it).  It
    # must still be initialized for NON-tty output too: wrapping the streams is
    # what makes colorama strip the ANSI codes when stdout/stderr is a pipe, a
    # file or the journal.  Skipping it for non-ttys leaked raw escape
    # sequences into redirected logs.
    if HAS_COLOR:
        colorama_init(autoreset=True)
    logging.basicConfig(
        level=level,
        format=settings.format,
        datefmt=settings.date_format,
    )


# Short level tags used ONLY when LOG.FORMAT has no %(levelname)s placeholder.
# With the default format the level is already printed once by the formatter,
# so repeating it as a second bracketed tag produced "[DEBUG] [DEBUG] ..." lines.
_LEVEL_TAGS = MappingProxyType({
    logging.DEBUG: "DEBUG",
    logging.INFO: "INFO",
    logging.WARNING: "WARN",
    logging.ERROR: "ERR",
})


# A leading "[UPPER-CASE-HEADER] " inside a message (not a list or other bracket text).
_INLINE_HEADER = re.compile(r"\[[A-Z][A-Z0-9_-]*\] ")


class LazyLogger:
    def __init__(self, name: str, config=None):
        self._color_settings = (LogColorSettings(colors={}) if config is None
                                else LogColorSettings.from_config(config))
        self._logger = logging.getLogger(name)
        self._colors = self._resolve_colors(config)
        # Resolved once, like the colors: does the record format already carry
        # the level?  No config (tests, minimal wiring) means the default
        # format, which does.
        log_format = (DEFAULTS["LOG"]["FORMAT"] if config is None
                      else LogSetupSettings.from_config(config).format)
        self._level_in_format = "%(levelname)" in log_format

    def _resolve_colors(self, config):
        """Resolve symbolic names once; no mutable config/default reads at emission."""
        return MappingProxyType({role: _resolve_color(name)
                                 for role, name in self._color_settings.colors.items()})

    def _log(self, level, color_key, prefix, fmt, *args, extra=None, exc_info=False):
        if not self._logger.isEnabledFor(level):
            return
        msg = fmt % args if args else fmt
        if extra:
            ctx = " ".join(f"{k}={v}" for k, v in extra.items())
            msg = f"{msg} | {ctx}"
        if prefix is None:
            # Plain level methods: the formatter already prints the level.
            prefix = "" if self._level_in_format else _LEVEL_TAGS.get(level, "")
        elif _INLINE_HEADER.match(msg):
            # The message carries its own component header ([MANUAL-GATT] ...):
            # one component tag per line, not "[GATT] [MANUAL-GATT]".
            prefix = ""
        tag = f"[{prefix}] " if prefix else ""
        color = self._colors.get(color_key, "")
        if HAS_COLOR and color:
            msg = f"{color}{tag}{msg}{Style.RESET_ALL}"
        else:
            msg = f"{tag}{msg}"
        self._logger.log(level, msg, exc_info=exc_info)

    def info(self, fmt, *args, color_key="INFO", prefix=None, extra=None):
        self._log(logging.INFO, color_key, prefix, fmt, *args, extra=extra)

    def warning(self, fmt, *args, prefix=None, extra=None, exc_info=False):
        self._log(logging.WARNING, "WARN", prefix, fmt, *args, extra=extra, exc_info=exc_info)

    def error(self, fmt, *args, prefix=None, extra=None, exc_info=False):
        self._log(logging.ERROR, "ERR", prefix, fmt, *args, extra=extra, exc_info=exc_info)

    def exception(self, fmt, *args, prefix=None, extra=None):
        self._log(logging.ERROR, "ERR", prefix, fmt, *args, extra=extra, exc_info=True)

    def debug(self, fmt, *args, prefix=None, extra=None, exc_info=False):
        self._log(logging.DEBUG, "DEBUG", prefix, fmt, *args, extra=extra, exc_info=exc_info)

    def config(self, fmt, *args):
        self._log(logging.INFO, "CONFIG", "CONFIG", fmt, *args)

    def asha(self, fmt, *args, level=logging.INFO):
        self._log(level, "ASHA", "ASHA", fmt, *args)

    def gatt(self, fmt, *args, level=logging.INFO):
        self._log(level, "GATT", "GATT", fmt, *args)

    def audio(self, fmt, *args, level=logging.INFO):
        self._log(level, "AUDIO", "AUDIO", fmt, *args)

    def reconn(self, fmt, *args, level=logging.INFO):
        self._log(level, "RECONN", "RECONN", fmt, *args)

    def delay(self, fmt, *args, level=logging.INFO):
        self._log(level, "DELAY", "DELAY", fmt, *args)

    def gtk(self, fmt, *args, level=logging.INFO):
        self._log(level, "GTK", "GTK", fmt, *args)

    def conn(self, fmt, *args, status="info"):
        ck = {
            "success": "COLOR_CONN_SUCCESS",
            "error": "COLOR_CONN_ERROR",
            "warning": "COLOR_CONN_WARNING",
            "info": "COLOR_CONN_INFO",
        }.get(status, "COLOR_CONN_INFO")
        self._log(logging.INFO, ck, "CONN", fmt, *args)

    def dev(self, fmt, *args, dtype="device"):
        ck = {"primary": "COLOR_DEV_PRIMARY", "secondary": "COLOR_DEV_SECONDARY", "device": "COLOR_DEV_DEVICE"}.get(
            dtype, "COLOR_DEV_DEVICE"
        )
        self._log(logging.INFO, ck, dtype.upper(), fmt, *args)

    def pl(self, fmt, *args):
        self._log(logging.INFO, "PKTLOSS", "PKTLOSS", fmt, *args)
