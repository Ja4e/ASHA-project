"""On-demand runtime snapshots: what threads, asyncio tasks, executors,
and the ASHA subprocess look like RIGHT NOW.

Built for auditing worker/task lifecycle: whether anything is being
kept alive that should not be, and whether anything needed for an
active session has gone unexpectedly idle or dead. Runtime state is
read live at call time (threading.enumerate(), asyncio.all_tasks(),
executor internals, os.kill(pid, 0)). Diagnostic role labels alone use a
captured immutable configuration policy, coherent across each snapshot.

Called at meaningful lifecycle points (before/after connection,
before/after ASHA startup, start of the post-connect tail, before final
shutdown), not on a timer: this produces one block per event, not a
repeating status line, matching the requirement not to flood the log
with identical periodic output.

Executor and asyncio-task introspection use private/internal attributes
(ThreadPoolExecutor._threads, ._work_queue, ._shutdown;
asyncio.all_tasks(loop)) because there is no public API for "how many
workers does this pool have and what is queued" or "what tasks exist on
this loop".  Every access is wrapped defensively (getattr/try-except)
so a Python version difference degrades to "unknown" rather than
crashing the caller -- this is a diagnostic aid, not load-bearing.
"""
import asyncio
import os
import threading
import time

from ..config.settings import ThreadRoleSettings

# Direct/unconfigured diagnostics use one captured canonical policy, never late
# DEFAULTS reads. Bootstrap replaces this reference only after full validation.
_DEFAULT_ROLE_SETTINGS = ThreadRoleSettings()
_role_config = _DEFAULT_ROLE_SETTINGS


def configure_thread_roles(role_map=None, gatt_seq_prefix=None,
                           gatt_seq_role=None, pool_executor_prefix=None,
                           pool_executor_role=None, empty_name_role=None,
                           unclassified_role=None, *, settings=None) -> None:
    """Build then publish one immutable classifier policy.

    The historical keyword API resets unspecified values to defaults, not the
    previous profile. Bootstrap supplies a resolved profile. This is not a
    SessionConfig live applier; normal configuration edits require reconstruction.
    """
    global _role_config
    if settings is not None:
        if not isinstance(settings, ThreadRoleSettings):
            raise ValueError('settings requires ThreadRoleSettings')
        candidate = settings
    else:
        supplied = dict(role_map=role_map, gatt_seq_prefix=gatt_seq_prefix,
                        gatt_seq_role=gatt_seq_role, pool_executor_prefix=pool_executor_prefix,
                        pool_executor_role=pool_executor_role, empty_name_role=empty_name_role,
                        unclassified_role=unclassified_role)
        # Preserve the direct API's scalar string coercion and falsy-default rule.
        values = {key: (value if key == 'role_map' else str(value))
                  for key, value in supplied.items()
                  if value is not None and (key == 'role_map' or value)}
        candidate = ThreadRoleSettings(**values)
    _role_config = candidate


def _thread_role(name: str, settings=None) -> str:
    """Best-effort diagnostic label; exact name wins, then GATT, then pool."""
    cfg = settings if settings is not None else _role_config
    if not name:
        return cfg.empty_name_role
    if name in cfg.role_map:
        return cfg.role_map[name]
    if name.startswith(cfg.gatt_seq_prefix):
        return cfg.gatt_seq_role
    if name.startswith(cfg.pool_executor_prefix):
        return cfg.pool_executor_role
    return cfg.unclassified_role


def snapshot_threads():
    cfg = _role_config  # One policy for all rows, even during explicit reconfiguration.
    rows = []
    for t in threading.enumerate():
        rows.append({
            "name": t.name,
            "ident": t.ident,
            "alive": t.is_alive(),
            "daemon": t.daemon,
            "role": _thread_role(t.name, cfg),
        })
    return rows


def snapshot_asyncio_tasks(loop):
    """Tasks on `loop`, read from any thread via the explicit-loop form
    of asyncio.all_tasks(); returns [] if the loop is absent/closed
    rather than raising, since "no loop" is a normal state outside an
    active session."""
    if loop is None:
        return []
    try:
        if loop.is_closed():
            return []
        tasks = asyncio.all_tasks(loop=loop)
    except RuntimeError:
        return []
    rows = []
    for t in tasks:
        try:
            coro = t.get_coro()
            coro_name = (getattr(coro, "__qualname__", None)
                         or getattr(coro, "__name__", None) or repr(coro))
        except Exception:
            coro_name = "?"
        if t.done():
            state = "cancelled" if t.cancelled() else "done"
        else:
            state = "pending"
        rows.append({"name": t.get_name(), "state": state, "coro": coro_name})
    return rows


def snapshot_executor(executor):
    if executor is None:
        return {"present": False}
    info = {"present": True}
    try:
        info["shutdown"] = bool(getattr(executor, "_shutdown", None))
    except Exception:
        info["shutdown"] = "unknown"
    try:
        threads = getattr(executor, "_threads", None)
        info["worker_count"] = len(threads) if threads is not None else "unknown"
    except Exception:
        info["worker_count"] = "unknown"
    try:
        q = getattr(executor, "_work_queue", None)
        info["queued"] = q.qsize() if q is not None else "unknown"
    except Exception:
        info["queued"] = "unknown"
    return info


def snapshot_asha_process(runtime):
    handle = getattr(runtime, "asha_handle", None)
    if not handle:
        return {"running": False, "started_flag": getattr(runtime, "asha_started", False)}
    pid = handle[0]
    alive = None
    try:
        os.kill(pid, 0)
        alive = True
    except ProcessLookupError:
        alive = False
    except Exception:
        alive = "unknown"
    returncode = None
    proc = handle[1] if len(handle) > 1 else None
    if proc is not None:
        try:
            returncode = proc.poll()
        except Exception:
            returncode = "unknown"
    return {
        "running": alive,
        "pid": pid,
        "returncode": returncode,
        "started_flag": getattr(runtime, "asha_started", False),
    }


def build_snapshot(label, *, async_manager=None, executors=None, runtime=None, asha_monitor=None):
    """executors: optional dict of {name: ThreadPoolExecutor-like}.

    asha_monitor: optional AshaMonitor-like object with lifecycle_info();
    when supplied, the snapshot includes the ASHA reader/process session
    state (reader present/alive/identity/stop-requested, associated pid,
    detached-or-owned mode) under the "asha_reader" key -- the ASHA
    reader is a tracked application resource, not an anonymous thread.
    """
    return {
        "label": label,
        "t": time.monotonic(),
        "threads": snapshot_threads(),
        "asyncio_tasks": snapshot_asyncio_tasks(getattr(async_manager, "loop", None)),
        "executors": {name: snapshot_executor(ex) for name, ex in (executors or {}).items()},
        "asha": snapshot_asha_process(runtime) if runtime is not None else None,
        "asha_reader": _snapshot_asha_reader(asha_monitor),
    }


def _snapshot_asha_reader(asha_monitor):
    if asha_monitor is None:
        return None
    try:
        return asha_monitor.lifecycle_info()
    except Exception as e:
        return {"error": str(e)}


def format_snapshot(snap) -> str:
    lines = [f"[SNAPSHOT] {snap['label']} t={snap['t']:.3f}"]
    lines.append(f"  threads ({len(snap['threads'])}):")
    for t in snap["threads"]:
        lines.append(
            f"    {t['name']}#{t['ident']} alive={t['alive']} daemon={t['daemon']} "
            f"role={t['role']}")
    tasks = snap["asyncio_tasks"]
    lines.append(f"  asyncio tasks ({len(tasks)}):")
    for tk in tasks:
        lines.append(f"    {tk['name']} state={tk['state']} coro={tk['coro']}")
    lines.append("  executors:")
    for name, info in snap["executors"].items():
        if not info.get("present"):
            lines.append(f"    {name}: not present")
            continue
        lines.append(
            f"    {name}: workers={info['worker_count']} queued={info['queued']} "
            f"shutdown={info['shutdown']}")
    if snap["asha"] is not None:
        a = snap["asha"]
        if a["running"] is False and "pid" not in a:
            lines.append(f"  asha subprocess: not started (started_flag={a['started_flag']})")
        else:
            lines.append(
                f"  asha subprocess: pid={a.get('pid')} running={a['running']} "
                f"returncode={a.get('returncode')} started_flag={a['started_flag']}")
    r = snap.get("asha_reader")
    if r is not None:
        lines.append(
            "  asha reader: present={reader_present} alive={reader_alive} "
            "thread={reader_name}#{reader_ident} pid={associated_pid} "
            "stop_requested={reader_stop_requested} shutdown_requested={shutdown_requested} "
            "persist_on_exit={persist_on_exit} detached={detached}".format(**{
                k: r.get(k) for k in (
                    "reader_present", "reader_alive", "reader_name", "reader_ident",
                    "associated_pid", "reader_stop_requested", "shutdown_requested",
                    "persist_on_exit", "detached")}))
    return "\n".join(lines)


def log_snapshot(logger, label, *, async_manager=None, executors=None, runtime=None, asha_monitor=None):
    """Build and DEBUG-log a snapshot in one call.  Cheap enough (a few
    hundred microseconds typically) to call unconditionally at
    lifecycle events; the logger's own isEnabledFor(DEBUG) check means
    non-debug runs pay only for the snapshot construction, not for
    string formatting."""
    if logger is None:
        return None
    # Skip snapshot construction entirely when DEBUG is disabled: building
    # enumerates threads, asyncio tasks and proc state (syscalls) on every
    # lifecycle point even though the result is discarded below.
    try:
        is_enabled = logger.isEnabledFor if hasattr(logger, "isEnabledFor") else None
        # LazyLogger wraps logging.Logger as _logger; std Logger has isEnabledFor.
        inner = getattr(logger, "_logger", None)
        if inner is not None and hasattr(inner, "isEnabledFor"):
            import logging as _logging
            if not inner.isEnabledFor(_logging.DEBUG):
                return None
        elif is_enabled is not None and callable(is_enabled):
            # Plain logging.Logger-compatible object.
            import logging as _logging
            try:
                if not logger.isEnabledFor(_logging.DEBUG):
                    return None
            except TypeError:
                pass
    except Exception:
        pass
    snap = build_snapshot(label, async_manager=async_manager, executors=executors,
                          runtime=runtime, asha_monitor=asha_monitor)
    try:
        logger.debug(format_snapshot(snap))
    except Exception:
        pass
    return snap
