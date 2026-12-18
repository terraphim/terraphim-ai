"""Exercise exact-tree receipts on real private sparse files, without a VMM."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import acp_workspace as ws


class WorkspaceTests(unittest.TestCase):
    def test_content_paths_modes_workflows_and_parent_all_bind(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            lib = root / "lib.rs"
            lib.write_bytes(b"a")
            parent = dict(identity=[1, 2, 3, 4], key={"profile": "optimized"})

            def key():
                return ws.key_for(ws.acp_select._files(root), parent)

            initial = key()
            lib.write_bytes(b"b")
            self.assertNotEqual(key(), initial)
            lib.write_bytes(b"a")
            lib.chmod(0o755)
            self.assertNotEqual(key(), initial)
            lib.chmod(0o644)
            lib.rename(root / "main.rs")
            self.assertNotEqual(key(), initial)
            (root / "main.rs").rename(lib)
            workflow = root / ".gitea/workflows/ci.yml"
            workflow.parent.mkdir(parents=True)
            workflow.write_text("name: verify")
            self.assertNotEqual(key(), initial)
            workflow.unlink()
            self.assertEqual(key(), initial)
            parent["identity"][-1] += 1
            self.assertNotEqual(key(), initial)
            workflow.symlink_to(lib)
            with self.assertRaises(ValueError):
                key()

    def test_warm_proof_rejects_identity_drift_and_missing_key(self):
        # The runtime takes its installation from cwd at import, so isolate
        # it in a child rather than changing the test process or its globals.
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run(
                [
                    sys.executable,
                    "-B",
                    "-s",
                    "-c",
                    """
from pathlib import Path
import os,acp_workspace as ws
root=Path.cwd()
src=root/'src';src.mkdir();(src/'lib.rs').write_text('fn main() {}')
parent=root/'parent';parent.touch(mode=0o400)
receipt=dict(identity=list(ws.disk_identity(parent)))
key=ws.key_for(ws.acp_select._files(src),receipt)
store=root/'workspaces';store.mkdir(mode=0o700)
live=root/'candidate';live.touch();os.truncate(live,ws.store.SIZE);live.chmod(0o400)
disk=ws.store._publish(store,[],key,live,'f'*64)
before=ws.proof(key)
with ws.ensure(src,parent,receipt,None,lambda:None) as hit:
    assert hit==(disk,key,0)
assert ws.proof(key)==before
try:ws.proof('0'*64)
except ValueError:pass
else:raise AssertionError('accepted missing key')
try:
    with ws.ensure(src,parent,receipt,None,lambda:None):
        disk.chmod(0o600)
except ValueError:pass
else:raise AssertionError('accepted changed workspace')
try:
    with ws.ensure(src,parent,dict(identity=[]),None,lambda:None):pass
except ValueError:pass
else:raise AssertionError('accepted different parent')
""",
                ],
                cwd=tmp,
                env=dict(os.environ, PYTHONPATH=str(ws.a.HERE)),
                timeout=15,
                check=True,
            )
