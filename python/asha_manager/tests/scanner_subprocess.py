"""Controlled CLI child: absolute Python, no PATH/BlueZ/adapter dependency."""
import sys

SCRIPT = r'''
import pathlib, signal, sys
mode, receipt = sys.argv[1:3]
command = sys.stdin.buffer.readline()
if receipt:
    pathlib.Path(receipt).write_bytes(command)
if command != b"scan on\n":
    sys.exit(2)
if mode == "early":
    sys.exit(0)
if mode == "normal":
    print("[NEW] Device AA:BB:CC:DD:EE:01 My Hearing Device", flush=True)
    print("[CHG] Device AA:BB:CC:DD:EE:01 Name: My Hearing Device", flush=True)
while True:
    signal.pause()
'''

def command(mode='normal', receipt=''):
    return [sys.executable, '-u', '-c', SCRIPT, mode, str(receipt)]

