#!/usr/bin/python3 -I
# SPDX-License-Identifier: GPL-2.0-only
# Author: Emerson Busson
# Email: emersonbusson@gmail.com
# GitHub: https://github.com/emersonbusson
# LinkedIn: https://www.linkedin.com/in/emersonbusson
# Source: https://github.com/emersonbusson/vramshared
# File: scripts/safety/optional/ramshared_build.py
"""Run one foreground build at a time within a cgroup v2 memory budget."""
from pathlib import Path
import fcntl
import math
import os
import subprocess
import sys
import uuid


SLICE = "ramsharedbuild.slice"
LIMITS = {"MemoryHigh": "16%", "MemoryMax": "24%", "MemorySwapMax": "1G"}
MIN_FREE_SWAP_KIB = 1024 * 1024
PSI_LIMIT = 2.0


def read_kib(meminfo, key):
    matches = [line.split() for line in meminfo.splitlines() if line.startswith(key + ":")]
    if len(matches) != 1 or len(matches[0]) != 3 or matches[0][2] != "kB":
        raise ValueError(f"Cannot read {key}")
    value = int(matches[0][1])
    if value < 0:
        raise ValueError(f"Invalid value for {key}")
    return value


def check_memory(meminfo, pressure):
    total = read_kib(meminfo, "MemTotal")
    available = read_kib(meminfo, "MemAvailable")
    swap_free = read_kib(meminfo, "SwapFree")
    full = [line for line in pressure.splitlines() if line.startswith("full ")]
    if len(full) != 1:
        raise ValueError("Cannot read memory pressure")
    values = [s[6:] for s in full[0].split() if s.startswith("avg10=")]
    if len(values) != 1:
        raise ValueError("Cannot read PSI full avg10")
    psi = float(values[0])
    if total <= 0 or available > total or not math.isfinite(psi) or not 0 <= psi <= 100:
        raise ValueError("Inconsistent memory readings")
    if available * 4 < total or swap_free < MIN_FREE_SWAP_KIB or psi >= PSI_LIMIT:
        raise ValueError(
            f"Available RAM {100 * available / total:.1f}%, free swap {swap_free // 1024} MiB, "
            f"PSI full {psi:.2f}%. Wait for at least 25% available RAM, 1024 MiB free swap and PSI below 2%"
        )


def check_group(directory):
    high, maximum, swap = (int((directory / name).read_text()) for name in
                           ("memory.high", "memory.max", "memory.swap.max"))
    if not 0 < high < maximum or swap != 1024 ** 3:
        raise ValueError("Cannot confirm cgroup RAM and swap limits")
    return high, maximum, swap


def docker_run(argv):
    if len(argv) < 3 or argv[1] != "run":
        raise ValueError("Use docker run in the foreground on the local daemon")
    for arg in argv[2:]:
        flag = arg.partition("=")[0]
        if flag in ("--cgroup-parent", "--detach") or (
                flag.startswith("-") and "d" in flag and set(flag[1:]) <= set("dit")):
            raise ValueError("Keep the container in the foreground and let the launcher select the cgroup")
    if os.environ.get("DOCKER_HOST") or os.environ.get("DOCKER_CONTEXT"):
        raise ValueError("The container budget requires the local Docker daemon")
    return [argv[0], "--host=unix:///var/run/docker.sock", "run",
            f"--cgroup-parent={SLICE}", *argv[2:]]


def launch(argv):
    cgroup = Path("/proc/self/cgroup").read_text().strip()
    if not cgroup.startswith("0::/") or not Path(cgroup).name.startswith("ramshared-build-"):
        raise ValueError("Cannot confirm the build unit in cgroup v2")
    root = Path("/sys/fs/cgroup")
    limits = check_group(root / cgroup[4:])
    if Path(argv[0]).name == "docker":
        argv = docker_run(argv)
        if check_group(root / SLICE) != limits:
            raise ValueError("Docker and launcher budgets differ")
    check_memory(Path("/proc/meminfo").read_text(), Path("/proc/pressure/memory").read_text())
    high, maximum, swap = (value // (1024 * 1024) for value in limits)
    print(f"Build admitted. memory.high {high} MiB, maximum {maximum} MiB, swap {swap} MiB.",
          file=sys.stderr, flush=True)
    result = subprocess.run(argv, check=False)
    return result.returncode if result.returncode >= 0 else 128 - result.returncode


def wait_and_launch(argv):
    lock = Path.home() / ".cache/wsl-build.lock"
    lock.parent.mkdir(exist_ok=True)
    fd = os.open(lock, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        return launch(argv)
    finally:
        os.close(fd)


def enqueue(argv):
    # The unit holds the lock until the command exits.
    # Pass names so that environment values stay off the command line.
    command = ["/usr/bin/systemd-run", "--user", "--wait", "--pipe", "--collect", "--quiet",
               "--unit=ramshared-build-" + uuid.uuid4().hex,
               "--service-type=exec", "--expand-environment=no", "--same-dir",
               "-p", "CPUQuota=100%", "-p", "IOWeight=10", "-p", "OOMPolicy=stop"]
    for key, limit in LIMITS.items():
        command.extend(["-p", f"{key}={limit}"])
    for name in ("PATH", "LANG", "TMPDIR", "CARGO_HOME", "CARGO_TARGET_DIR", "RUSTUP_HOME",
                 "GOWORK", "GOCACHE", "GOMODCACHE", "GOMEMLIMIT", "NODE_OPTIONS",
                 "WSL_INTEROP", "DOCKER_HOST", "DOCKER_CONTEXT"):
        if name in os.environ:
            command.append("--setenv=" + name)
    command.extend(["--setenv=CARGO_BUILD_JOBS=1", "--setenv=MAKEFLAGS=-j1",
                    "--setenv=GOMAXPROCS=1", "--",
                    "/usr/bin/python3", "-I", str(Path(__file__).resolve()), "--admitted", *argv])
    return subprocess.run(command, check=False).returncode


def main(argv):
    if len(argv) < 2 or argv[0] not in ("--", "--admitted"):
        print("Usage: ramshared-build -- command [arguments]", file=sys.stderr)
        return 2
    try:
        if argv[0] == "--admitted":
            return wait_and_launch(argv[1:])
        return enqueue(argv[1:])
    except (ValueError, OSError) as error:
        print(f"Build held. {error}.", file=sys.stderr)
        return 75


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
