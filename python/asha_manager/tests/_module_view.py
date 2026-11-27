"""Scoped replacement of shared modules (os, fcntl, subprocess, time, ...) for one module under test.

``patch.object(asha.os, 'close')`` replaces ``os.close`` for the whole process:
every other module and every other thread (for example a worker left behind by
an earlier test) then calls the double too, and the test's call assertions
depend on thread timing. ``patch.object(asha, 'os', ModuleView(os, close=...))``
instead changes only the name ``os`` inside the module under test.
"""


class ModuleView:
    """``real`` as seen by one module: the given attributes replaced, all others delegated."""

    def __init__(self, real, **overrides):
        self._real = real
        self.__dict__.update(overrides)

    def __getattr__(self, name):
        return getattr(self._real, name)

    def __repr__(self):
        return f'<ModuleView of {self._real.__name__}: {sorted(k for k in self.__dict__ if k != "_real")}>'

