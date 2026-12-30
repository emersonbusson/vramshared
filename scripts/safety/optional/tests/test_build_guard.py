# SPDX-License-Identifier: GPL-2.0-only
# Author: Emerson Busson
# Email: emersonbusson@gmail.com
# GitHub: https://github.com/emersonbusson
# LinkedIn: https://www.linkedin.com/in/emersonbusson
# Source: https://github.com/emersonbusson/vramshared
# File: scripts/safety/optional/tests/test_build_guard.py
from pathlib import Path
import os
import tempfile
import unittest
from unittest.mock import patch

from ramshared_build import check_group, check_memory, docker_run, main


class BuildGuardTests(unittest.TestCase):
    memory = "MemTotal: 12582912 kB\nMemAvailable: 3145728 kB\nSwapFree: 1048576 kB\n"
    pressure = "some avg10=4.1\nfull avg10=1.99 avg60=3.6 total=24\n"

    def test_idle_boundary(self):
        check_memory(self.memory, self.pressure)

    def test_pressure_or_missing_reading_prevents_launch(self):
        for bad in ("full avg10=2.00", "full avg10=41.95", "", "full avg10=nan",
                    "full avg10=0 avg10=0", "full avg10=-1", self.pressure * 2):
            with self.subTest(pressure=bad), self.assertRaises(ValueError):
                check_memory(self.memory, bad)

    def test_no_headroom_refuses_even_when_swap_is_free(self):
        for bad in (self.memory.replace("3145728", "3145727"),
                    self.memory.replace("1048576", "1048575"),
                    self.memory.replace("kB", "B"), self.memory * 2, ""):
            with self.subTest(meminfo=bad), self.assertRaises(ValueError):
                check_memory(bad, self.pressure)

    def test_cgroup_limits_are_checked_before_exec(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "memory.swap.max").write_text(str(1024 ** 3))
            (root / "memory.high").write_text("65536")
            (root / "memory.max").write_text("98304")
            self.assertEqual(check_group(root), (65536, 98304, 1024 ** 3))
            for high in ("98304", "0", "max"):
                (root / "memory.high").write_text(high)
                with self.assertRaises(ValueError):
                    check_group(root)

    @patch.dict(os.environ, {}, clear=True)
    def test_local_docker_budget_and_refusals(self):
        cmd = ["docker", "run", "--rm", "image", "one argument"]
        args = docker_run(cmd)
        self.assertEqual(args[3], "--cgroup-parent=ramsharedbuild.slice")
        self.assertEqual(args[4:], cmd[2:])
        for bad in ("-d", "-itd", "--detach=true", "--cgroup-parent=other", "--cgroup-parent"):
            with self.subTest(flag=bad), self.assertRaises(ValueError):
                docker_run(["docker", "run", bad, "image"])
        with self.assertRaises(ValueError):
            docker_run(["docker", "build", "."])
        os.environ["DOCKER_HOST"] = "tcp://example.invalid"
        with self.assertRaises(ValueError):
            docker_run(cmd)

    @patch("ramshared_build.subprocess.run")
    def test_service_keeps_literal_arguments_and_exit_status(self, run):
        run.return_value.returncode = 42
        self.assertEqual(main(["--", "tool", "$HOME", "a b"]), 42)
        service = run.call_args.args[0]
        self.assertIn("--expand-environment=no", service)
        self.assertIn("MemoryHigh=16%", service)
        self.assertIn("MemoryMax=24%", service)
        self.assertIn("MemorySwapMax=1G", service)
        self.assertEqual(service[-3:], ["tool", "$HOME", "a b"])


if __name__ == "__main__":
    unittest.main()
