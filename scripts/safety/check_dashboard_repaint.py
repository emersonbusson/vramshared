#!/usr/bin/env python3
# Author: Emerson Busson
# Email: emersonbusson@gmail.com
# GitHub: https://github.com/emersonbusson
# LinkedIn: https://www.linkedin.com/in/emersonbusson
# Source: https://github.com/emersonbusson/vramshared
# File: scripts/safety/check_dashboard_repaint.py
"""Check an existing Linux CLI in a private tmux server, without changing the install."""
import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


MARKER = "GHOST"
PANE = "check:0.0"


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def wait_for(condition, seconds, reason):
    start = time.monotonic()
    while not condition():
        if time.monotonic() - start >= seconds:
            raise RuntimeError(f"{reason} (waited {seconds:g} s)")
        time.sleep(0.08)
    return time.monotonic() - start


def check(cli, socket):
    server = ["tmux", "-S", str(socket), "-f", "/dev/null"]
    env = dict(os.environ, TERM="xterm-256color", LANG="C.UTF-8")
    for key in ("TMUX", "TMUX_PANE", "RAMSHARED_TUI_HANDOFF_STATE"):
        env.pop(key, None)

    def tmux(*args):
        return subprocess.check_output(
            server + list(args), env=env, timeout=5, encoding="utf-8"
        ).rstrip("\n")

    def pane(format_string):
        return tmux("display-message", "-p", "-t", PANE, format_string)

    def capture():
        return tmux("capture-pane", "-p", "-t", PANE)

    def ready():
        frame = capture()
        return ("checking installation" not in frame and
                frame.startswith("┌RamShared") and frame.count("RamShared CLI") == 1 and
                frame.count("MEMORY ·") == 1)

    def inject_markers():
        # Never write to a terminal supplied by the caller. Match the output
        # descriptor of the child in our new session before writing any bytes.
        tty = Path(pane("#{pane_tty}"))
        require(tty.parent == Path("/dev/pts") and tty.name.isdecimal(),
                "The test pane has no private PTY")
        require(pane("#{pane_width} #{pane_height}") == "125 44",
                "Check the tmux pane size before probing cells")
        fd = os.open(tty, os.O_WRONLY | os.O_NOFOLLOW | os.O_NOCTTY | os.O_NONBLOCK)
        try:
            require((proc / "exe").samefile(cli) and
                    os.path.samestat(os.fstat(fd), (proc / "fd/1").stat()) and os.isatty(fd),
                    "The test process changed its image or terminal")
            data = f"\033[1;2H{MARKER}\033[2;{column + 1}H{MARKER}".encode()
            require(os.write(fd, data) == len(data), "Incomplete test write")
        finally:
            os.close(fd)

    def damage():
        # A write during an in-flight frame can be overwritten immediately.
        # Start measuring only after both markers survive a full capture.
        for _ in range(4):
            start = time.monotonic()
            inject_markers()
            time.sleep(0.08)
            if capture().count(MARKER) == 2:
                return start
        raise RuntimeError("Could not observe both markers. Repeat on an idle guest")

    def restored():
        frame = capture()
        lines = frame.splitlines()
        return (MARKER not in frame and len(lines) >= 2 and
                lines[0] == header and lines[1][column:column + len(MARKER)] == blank)

    tmux("new-session", "-d", "-s", "check", "-x", "125", "-y", "44", str(cli), "top")
    tmux("set-option", "-t", "check", "status", "off")
    tmux("set-option", "-w", "-t", PANE, "remain-on-exit", "on")
    wait_for(ready, 10, "Check that the English dashboard opens on this guest")
    proc = Path("/proc") / str(int(pane("#{pane_pid}")))
    header, version = capture().splitlines()[:2]
    blank = " " * len(MARKER)
    column = version.find(blank, 45)
    require(column >= 45, "No blank cells found in the version row. Review the layout")
    started = damage()
    wait_for(restored, 7 - (time.monotonic() - started), "Stale cells remain after automatic repaint")
    automatic = time.monotonic() - started
    damage()
    tmux("send-keys", "-t", PANE, "r")
    manual = wait_for(restored, 1.5, "Stale cells remain after pressing r")
    for width, height in [(93, 26), (110, 32), (125, 44)]:
        tmux("resize-window", "-t", "check:0", "-x", str(width), "-y", str(height))
        time.sleep(0.15)
    wait_for(lambda: ready() and restored(), 3, "Review the dashboard after resize")
    require((proc / "exe").samefile(cli), "The dashboard changed release during the check")
    tmux("send-keys", "-t", PANE, "q")
    wait_for(lambda: pane("#{pane_dead_status}") == "0", 4, "Check the exit status after q")
    print(f"PASS 125 × 44, automatic {automatic:.3f} s, manual {manual:.3f} s, resize and exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path, help="path to the prebuilt ramshared binary")
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="rs-top-", dir="/tmp") as directory:
            socket = Path(directory) / "tmux"
            try:
                check(args.cli.absolute(), socket)
            finally:
                if socket.is_socket():
                    subprocess.run(["tmux", "-S", str(socket), "kill-server"], timeout=5,
                                   stderr=subprocess.DEVNULL, check=False)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Dashboard check failed. {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
