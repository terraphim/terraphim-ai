"""Actual subprocess/filesystem recipe checks, not a simulated Cargo release."""
import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('build_lane', ROOT / '.github/scripts/release/build_lsp_lane.py')
b = importlib.util.module_from_spec(spec); spec.loader.exec_module(b)

class LaneTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(); self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def test_real_command_log_private_summary_only_hash(self):
        records = []
        b.execute([sys.executable, '-c', 'print("private diagnostic")'], 'fmt', self.root, self.root, records, {})
        self.assertEqual(records[0]['exitCode'], 0)
        self.assertEqual(set(records[0]), {'name', 'exitCode', 'logSha256'})
        self.assertNotIn('private diagnostic', str(records))
        self.assertIn('private diagnostic', (self.root / 'fmt.log').read_text())

    def test_failed_real_command_retains_log_and_exit(self):
        records = []
        with self.assertRaises(ValueError):
            b.execute([sys.executable, '-c', 'print("private failure");raise SystemExit(7)'], 'test', self.root, self.root, records, {})
        self.assertEqual(records[0]['exitCode'], 7)
        self.assertTrue((self.root / 'test.log').is_file())

    def test_timeout_retains_failure_record(self):
        records = []
        with self.assertRaises(ValueError):
            b.execute([sys.executable, '-c', 'import time;time.sleep(2)'], 'test', self.root, self.root, records, {}, timeout=0.05)
        self.assertEqual(records[0]['exitCode'], 124)
        self.assertTrue((self.root / 'test.log').is_file())

    def test_stage_regular_binary_only_and_exact_nonempty_name(self):
        out = self.root / 'out'; out.mkdir()
        src = self.root / 'bin'; src.write_bytes(b'fixture binary')
        b.stage(src, out, 'terraphim-lsp-x86_64-unknown-linux-gnu')
        self.assertEqual((out / 'terraphim-lsp-x86_64-unknown-linux-gnu').read_bytes(), src.read_bytes())
        link = self.root / 'link'; link.symlink_to(src)
        with self.assertRaises(ValueError): b.stage(link, out, 'terraphim-lsp-aarch64-apple-darwin')
        with self.assertRaises(ValueError): b.stage(src, out, '../escape')
        src.write_bytes(b'')
        with self.assertRaises(ValueError): b.stage(src, out, 'terraphim-lsp-aarch64-apple-darwin')

    def test_recipe_refuses_no_source_or_existing_output_before_commands(self):
        out = self.root / 'out'; out.mkdir()
        result = subprocess.run([sys.executable, str(ROOT / '.github/scripts/release/build_lsp_lane.py'),
            '--root', str(self.root), '--lane', 'qualify', '--source', '1'*40,
            '--tag', 'terraphim_lsp-v1.22.0-rc.4', '--output', str(out), '--private-work', str(self.root/'work')],
            capture_output=True, text=True, check=False, timeout=30)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stderr.strip(), 'LSP_BUILD_LANE_FAILED')
        self.assertFalse((out / 'lane.json').exists())

if __name__ == '__main__': unittest.main()
