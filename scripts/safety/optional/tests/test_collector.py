# SPDX-License-Identifier: GPL-2.0-only
# Author: Emerson Busson
# Email: emersonbusson@gmail.com
# GitHub: https://github.com/emersonbusson
# LinkedIn: https://www.linkedin.com/in/emersonbusson
# Source: https://github.com/emersonbusson/vramshared
# File: scripts/safety/optional/tests/test_collector.py
import unittest
from unittest.mock import patch

import ramshared_collector as collector


def unit():
    return {
        **collector.EXPECTED,
        "MainPID": "99", "ExecMainPID": "99", "InvocationID": "a" * 32,
        "ExecStart": ("{ path=" + collector.CLI + " ; argv[]=" + " ".join(collector.COMMAND)
                      + " ; ignore_errors=no ; pid=0 ; code=(null) ; status=0/0 }"),
    }


class CollectorTests(unittest.TestCase):
    def test_missing_pid_requires_exact_local_unit(self):
        self.assertTrue(collector.same_collector(unit(), "0"))
        for key, value in [
            ("ActiveState", "inactive"), ("SubState", "dead"), ("NeedDaemonReload", "yes"),
            ("Job", "1"), ("User", "nobody"), ("UnitFileState", "disabled"),
            ("MainPID", "0"), ("ExecMainPID", "12"), ("DropInPaths", "/tmp/other"),
            ("ExecStart", unit()["ExecStart"].replace("pid=0", "pid=99")),
            ("ExecStart", unit()["ExecStart"].replace("monitor", "another")),
            ("ExecStart", unit()["ExecStart"] * 2),
        ]:
            with self.subTest(key=key):
                self.assertFalse(collector.same_collector({**unit(), key: value}, "0"))

    def test_only_recent_unknown_summary_for_this_release(self):
        good = dict(schema_version=1, published_at_unix_ms=10000, selected_release="v1",
                    release_coherence="unknown", daemon_instance_id=None)
        self.assertTrue(collector.fresh_unknown(good, "v1", 12000))
        for key, value in [
            ("published_at_unix_ms", 2000), ("published_at_unix_ms", 12001),
            ("published_at_unix_ms", None), ("release_coherence", "stale"),
            ("release_coherence", "coherent"), ("daemon_instance_id", "another"),
            ("schema_version", 2), ("selected_release", "v2"),
        ]:
            with self.subTest(key=key):
                self.assertFalse(collector.fresh_unknown({**good, key: value}, "v1", 12000))

    @patch("ramshared_collector.systemctl")
    @patch("ramshared_collector.observe", return_value=False)
    @patch("pathlib.Path.exists", return_value=True)
    def test_healthy_observer_needs_no_systemd_call(self, exists, observe, control):
        collector.recover()
        control.assert_not_called()
