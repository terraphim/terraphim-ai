"""Local admission and serial framing regressions; no Firecracker or API peer."""

from contextlib import contextmanager
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from kg_ram_vm import VM


class AdmissionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name).resolve()

    def reject(self, folder, error, message, *, boot=False):
        def unexpected_guard():
            self.fail("invalid admission reached the pre-spawn guard")

        with self.assertRaisesRegex(error, message):
            with VM(folder, unexpected_guard, boot=boot):
                self.fail("invalid session admitted")

    def test_private_directory_required(self):
        self.folder.chmod(0o750)
        self.reject(self.folder, ValueError, "private VM directory")

    def test_directory_alias_refused(self):
        real = self.folder / "real"
        real.mkdir(mode=0o700)
        alias = self.folder / "alias"
        alias.symlink_to(real, target_is_directory=True)
        self.reject(alias, ValueError, "private VM directory")

    def test_dangling_socket_name_is_stale(self):
        sock = self.folder / "fc.sock"
        sock.symlink_to("missing")
        self.reject(self.folder, ValueError, "stale VM session or socket")
        self.assertTrue(sock.is_symlink())

    def test_boot_requires_non_symlink_config(self):
        config = self.folder / "vm.json"
        self.reject(self.folder, FileNotFoundError, "vm.json", boot=True)
        (self.folder / "config").write_text("{}")
        config.symlink_to("config")
        self.reject(self.folder, ValueError, "regular vm.json", boot=True)

    def test_restore_without_config_obeys_pre_spawn_guard(self):
        def refuse():
            raise PermissionError("capacity guard")

        with self.assertRaisesRegex(PermissionError, "capacity guard"):
            with VM(self.folder, refuse, boot=False):
                self.fail("guard refusal ignored")


@contextmanager
def finite_pipes(folder, stdout, stderr=b""):
    # Attach the real monitor to OS pipes from a finite byte writer, bypassing
    # VM admission deliberately. It does not run a protocol or accept commands.
    with subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import os, sys; os.write(2, os.fsencode(sys.argv[1])); os.write(1, sys.stdin.buffer.read())",
            stderr.decode("ascii"),
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    ) as proc:
        proc.stdin.write(stdout)
        proc.stdin.close()
        # Inputs here are tiny; the writer exits without waiting for a reader.
        if proc.wait(timeout=5) != 0:
            raise AssertionError("byte writer failed")
        vm = VM(folder, lambda: None)
        vm._proc = proc
        vm._monitor()
        yield vm


class SerialTests(unittest.TestCase):
    def test_exact_line_crlf_cumulative_and_single_consumption(self):
        raw = b"marker-extra\r\nmarker\r\nsecond\n"
        with tempfile.TemporaryDirectory() as folder, finite_pipes(folder, raw) as vm:
            self.assertEqual(vm.until("marker"), "marker-extra\nmarker\n")
            self.assertEqual(vm.until("second"), "marker-extra\nmarker\nsecond\n")
            with self.assertRaisesRegex(ChildProcessError, "serial EOF"):
                vm.until("marker")

    def test_partial_stdout_and_complete_stderr_cannot_acknowledge(self):
        with (
            tempfile.TemporaryDirectory() as folder,
            finite_pipes(folder, b"ready\r", b"ready\n") as vm,
        ):
            with self.assertRaisesRegex(ChildProcessError, "serial EOF"):
                vm.until("ready")

    def test_nonzero_phase_fails_before_later_success(self):
        marker = "__FCCTL_DONE_" + "a" * 32 + ":"
        raw = f"{marker}101\r\n{marker}0\r\n".encode()
        with tempfile.TemporaryDirectory() as folder, finite_pipes(folder, raw) as vm:
            with self.assertRaisesRegex(RuntimeError, "guest phase failed.*101"):
                vm.until(marker + "0")
