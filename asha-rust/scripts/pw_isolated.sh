#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

# Isolated PipeWire daemon + WirePlumber session manager + private D-Bus
# session bus, in a throw-away runtime dir (no root-owned state touched).
#
#   scripts/pw_isolated.sh start [RATE] [QUANTUM]   # prints `export ...` lines
#   scripts/pw_isolated.sh stop  <runtime-dir>
#
# The graph clock is forced to RATE (default 16000, the ASHA sink's
# native rate) so no resampler sits between a 16 kHz producer and the
# 16 kHz S16P sink: a driven signal can then be compared sample-exact.
set -euo pipefail
cmd=${1:?start|stop}
case "$cmd" in
start)
  rate=${2:-16000}; quantum=${3:-1024}
  rt=$(mktemp -d /tmp/asha-pw.XXXXXX)
  mkdir -p "$rt/run" "$rt/home/.config/pipewire/pipewire.conf.d" "$rt/home/.local/state"
  chmod 700 "$rt/run"
  cat > "$rt/home/.config/pipewire/pipewire.conf.d/10-asha-test.conf" <<CONF
context.properties = {
    default.clock.rate          = $rate
    default.clock.allowed-rates = [ $rate ]
    default.clock.quantum       = $quantum
    default.clock.min-quantum   = 32
    default.clock.max-quantum   = 8192
}
CONF
  export XDG_RUNTIME_DIR="$rt/run" HOME="$rt/home" XDG_CONFIG_HOME="$rt/home/.config" XDG_STATE_HOME="$rt/home/.local/state"
  dbus-daemon --session --nofork --print-address=3 --address="unix:path=$rt/run/bus" 3>"$rt/dbus.addr" >"$rt/dbus.log" 2>&1 &
  echo $! > "$rt/dbus.pid"
  export DBUS_SESSION_BUS_ADDRESS="unix:path=$rt/run/bus"
  for _ in $(seq 1 50); do [ -S "$rt/run/bus" ] && break; sleep 0.1; done
  pipewire >"$rt/pipewire.log" 2>&1 &
  echo $! > "$rt/pipewire.pid"
  for _ in $(seq 1 100); do [ -S "$rt/run/pipewire-0" ] && break; sleep 0.1; done
  [ -S "$rt/run/pipewire-0" ] || { echo "pipewire did not start" >&2; cat "$rt/pipewire.log" >&2; exit 1; }
  wireplumber >"$rt/wireplumber.log" 2>&1 &
  echo $! > "$rt/wireplumber.pid"
  # WirePlumber is ready when it has registered its default-nodes metadata.
  for _ in $(seq 1 100); do
    pw-dump 2>/dev/null | grep -q '"metadata.name": "default"' && break; sleep 0.1
  done
  cat <<OUT
export ASHA_PW_RT='$rt'
export XDG_RUNTIME_DIR='$rt/run'
export HOME='$rt/home'
export XDG_CONFIG_HOME='$rt/home/.config'
export DBUS_SESSION_BUS_ADDRESS='unix:path=$rt/run/bus'
OUT
  ;;
stop)
  rt=${2:?runtime dir}
  for p in wireplumber pipewire dbus; do
    [ -f "$rt/$p.pid" ] && kill "$(cat "$rt/$p.pid")" 2>/dev/null || true
  done
  sleep 0.5
  for p in wireplumber pipewire dbus; do
    [ -f "$rt/$p.pid" ] && kill -9 "$(cat "$rt/$p.pid")" 2>/dev/null || true
  done
  rm -rf "$rt"
  ;;
esac
