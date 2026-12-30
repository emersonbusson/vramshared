#!/usr/bin/python3 -I
# SPDX-License-Identifier: GPL-2.0-only
# Author: Emerson Busson
# Email: emersonbusson@gmail.com
# GitHub: https://github.com/emersonbusson
# LinkedIn: https://www.linkedin.com/in/emersonbusson
# Source: https://github.com/emersonbusson/vramshared
# File: scripts/safety/optional/ramshared_collector.py
"""Recover the local passive collector when systemd drops its ExecStart PID."""
import fcntl
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import time


UNIT = "ramshared-cascade-health.service"
UNIT_FILE = "/etc/systemd/system/" + UNIT
DROP_IN = UNIT_FILE + ".d/50-local-log.conf"
CLI = "/opt/ramshared/current/bin/ramshared"
COMMAND = [CLI, "monitor", "--jsonl", "--output",
           "/var/log/ramshared/monitor-local.jsonl", "--interval-ms", "3000"]
STATUS = Path("/run/ramshared-root-status-view.json")
PENDING = Path("/var/lib/ramshared/transactions/package-pending.json")
COOLDOWN = Path("/run/ramshared-collector-check/last")
EXPECTED = {
    "ActiveState": "active", "SubState": "running", "NeedDaemonReload": "no",
    "FragmentPath": UNIT_FILE, "DropInPaths": DROP_IN, "User": "root",
    "UnitFileState": "enabled", "Job": "",
}
PROPERTIES = [*EXPECTED, "MainPID", "ExecMainPID", "InvocationID", "ExecStart"]


def systemctl(*args):
    return subprocess.check_output(
        ["/usr/bin/systemctl", *args], text=True, timeout=8, env={"LC_ALL": "C"}
    )


def snapshot():
    lines = systemctl("show", "-p", ",".join(PROPERTIES), UNIT).splitlines()
    fields = dict(line.split("=", 1) for line in lines)
    if len(lines) != len(PROPERTIES) or set(fields) != set(PROPERTIES):
        raise ValueError("unexpected collector unit properties")
    return fields


def same_collector(fields, recorded_pid):
    if any(fields.get(k) != v for k, v in EXPECTED.items()):
        return False
    pid = fields["MainPID"]
    if not pid.isdecimal() or int(pid) <= 1 or pid != fields["ExecMainPID"]:
        return False
    command = fields["ExecStart"]
    prefix = "{ path=" + CLI + " ; argv[]=" + " ".join(COMMAND) + " ; "
    return (len(fields["InvocationID"]) == 32 and command.startswith(prefix)
            and command.count("{ path=") == 1 and command.count(" ; pid=") == 1
            and f" ; pid={recorded_pid} ; code=" in command)


def fresh_unknown(view, release, now_ms):
    if not isinstance(view, dict) or not release:
        return False
    timestamp = view.get("published_at_unix_ms")
    return (view.get("schema_version") == 1 and view.get("selected_release") == release
            and view.get("release_coherence") == "unknown"
            and view.get("daemon_instance_id") is None
            and type(timestamp) is int and 0 <= now_ms - timestamp < 10_000)


def observe():
    with os.fdopen(os.open(STATUS, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)) as stream:
        metadata = os.fstat(stream.fileno())
        if (metadata.st_uid or not stat.S_ISREG(metadata.st_mode)
                or metadata.st_mode & 0o022 or metadata.st_size > 2048):
            return False
        summary = json.load(stream)
    release = Path("/opt/ramshared/current/RELEASE_VERSION").read_text().strip()
    return fresh_unknown(summary, release, time.time_ns() // 1_000_000)


def still_passive(fields):
    units = ["ramshared-" + unit + ".service" for unit in ("supervisor", "cascade", "host-gate")]
    if systemctl("show", "--value", "-p", "ActiveState", *units).split() != ["inactive"] * 3:
        return False
    process = Path("/proc") / fields["MainPID"]
    return (not PENDING.exists() and process.stat().st_uid == 0
            and (process / "exe").samefile(CLI)
            and (process / "cmdline").read_bytes() == ("\0".join(COMMAND) + "\0").encode()
            and snapshot() == fields)


def recover():
    if not STATUS.exists() or not observe():
        return
    before = snapshot()
    if not same_collector(before, "0"):
        return
    if COOLDOWN.exists() and time.time() - COOLDOWN.stat().st_mtime < 300:
        return
    # Never queue behind an installation or start an inactive collector.
    directory = Path("/run/ramshared")
    parent = directory.lstat()
    if not stat.S_ISDIR(parent.st_mode) or parent.st_uid or parent.st_mode & 0o077:
        return
    path = directory / "installer.lock"
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CREAT, 0o600)
    with os.fdopen(fd, "rb") as lock:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid or info.st_nlink != 1
                or info.st_mode & 0o077):
            return
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return
        if not still_passive(before) or not os.path.samestat(info, path.lstat()):
            return
        COOLDOWN.touch(mode=0o600)
        systemctl("--job-mode=fail", "try-restart", "--", UNIT)
        after = snapshot()
        if (before["InvocationID"] == after["InvocationID"]
                or not same_collector(after, after["MainPID"])):
            raise RuntimeError("check the collector invocation and recorded PID")
        print("Restored the passive collector's ExecStart PID after systemd reload.")


if __name__ == "__main__":
    try:
        recover()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        sys.exit(f"Check ramshared-cascade-health.service and the local status summary. {error}")
