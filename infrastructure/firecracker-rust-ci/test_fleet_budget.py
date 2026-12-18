"""Offline Linux pseudo-files; no live process inspection."""

import json
import os
from pathlib import Path
import tempfile
import unittest

from fleet_budget import audit


class Fleet(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.proc = Path(tmp.name) / "proc"
        self.groups = Path(tmp.name) / "groups"
        self.groups.mkdir()

    def runner(self, number, comm, group, env=None):
        pid = self.proc / str(number)
        pid.mkdir(parents=True)
        (pid / "comm").write_text(comm + "\n")
        (pid / "cgroup").write_text(f"0::/{group}\n")
        if env is not None:
            (pid / "environ").write_bytes(env)

    def quota(self, path, value):
        group = self.groups / path
        group.mkdir(parents=True, exist_ok=True)
        (group / "cpu.max").write_text(value + "\n")

    def test_mixed_scopes_and_shared_parent_cap(self):
        self.quota("system.slice", "150000 100000")
        self.quota("system.slice/private", "400000 100000")
        self.quota("user.slice", "max 100000")
        common = b"CARGO_BUILD_BUILD_DIR=/private/shared\0CARGO_TARGET_DIR=/private/a\0SECRET=private\0"
        self.runner(
            1,
            "terraphim-gitea",
            "system.slice/private",
            common + b"CARGO_BUILD_JOBS=3\0PATH=/private/mbx/bin/:/bin\0",
        )
        self.runner(
            2,
            "Runner.Listener",
            "user.slice",
            common.replace(b"/private/a", b"/private/b")
            + b"CARGO_BUILD_JOBS=4\0PATH=/private/notmbx/bin\0",
        )
        self.runner(3, "terraphim-gitea-extra", "user.slice", b"CARGO_BUILD_JOBS=50\0")
        self.runner(4, "Runner.Listener ", "user.slice")
        result = audit(self.proc, self.groups)
        total = result["total"]
        self.assertEqual(total["runners"], 2)
        self.assertEqual(total["scopes"], {"system": 1, "user": 1})
        self.assertEqual(total["configured_sum"], 7)
        self.assertEqual(result["known_jobs_minus_logical_cpus"], 7 - os.cpu_count())
        self.assertEqual(total["cpu_max_cores"], {"1.5": 1, "unlimited": 1})
        self.assertEqual(total["build"], {"distinct": 1, "unknown": 0})
        self.assertEqual(total["target"], {"distinct": 2, "unknown": 0})
        self.assertEqual(result["gitea"]["mbx_bin_on_path"], {"yes": 1})
        self.assertEqual(result["github"]["mbx_bin_on_path"], {"no": 1})
        self.assertNotIn("private", json.dumps(result, sort_keys=True))

    def test_unknown_is_not_zero_or_unlimited(self):
        self.runner(1, "Runner.Listener", "user.slice/missing")
        self.runner(2, "terraphim-gitea", "../private", b"CARGO_BUILD_JOBS=private\0")
        self.runner(
            3, "terraphim-gitea", "bad", b"CARGO_BUILD_JOBS=4\0CARGO_BUILD_JOBS=5\0"
        )
        self.quota("bad", "max 0")
        (self.proc / "4").mkdir()
        result = audit(self.proc, self.groups)
        total = result["total"]
        self.assertEqual(result["unreadable_comm"], 1)
        self.assertEqual(total["jobs_unknown"], 3)
        self.assertEqual(total["configured_jobs"], {})
        self.assertEqual(total["cpu_max_cores"], {"unknown": 3})
        self.assertEqual(total["mbx_bin_on_path"], {"unknown": 3})
        self.assertEqual(total["build"]["unknown"], 3)
        self.assertNotIn("private", json.dumps(result))

    def test_cli_not_equivalent_to_shims(self):
        tool = self.groups / "mbx"
        tool.touch(mode=0o700)
        self.quota("ci.slice", "800000 100000")
        self.runner(
            1,
            "Runner.Listener",
            "ci.slice",
            b"PATH=" + os.fsencode(self.groups) + b"\0",
        )
        row = audit(self.proc, self.groups)["github"]
        self.assertEqual(row["scopes"], {"system": 1})
        self.assertEqual(row["mbx_executable_on_path"], {"yes": 1})
        self.assertEqual(row["mbx_bin_on_path"], {"no": 1})
        tool.chmod(0o600)
        self.assertEqual(
            audit(self.proc, self.groups)["github"]["mbx_executable_on_path"], {"no": 1}
        )

    def test_non_delegated_leaf_inherits_slice_quota(self):
        self.quota("ci.slice", "800000 100000")
        leaf = self.groups / "ci.slice/listener.service"
        leaf.mkdir()
        self.runner(1, "Runner.Listener", "ci.slice/listener.service")
        controllers = leaf / "cgroup.controllers"
        controllers.write_text("memory pids")
        self.assertEqual(
            audit(self.proc, self.groups)["github"]["cpu_max_cores"], {"8.0": 1}
        )
        controllers.write_text("cpu memory pids")
        self.assertEqual(
            audit(self.proc, self.groups)["github"]["cpu_max_cores"], {"unknown": 1}
        )
