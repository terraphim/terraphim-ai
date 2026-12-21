"""Real Git/filesystem publication guards; metadata fixtures never publish a release.

No command, transport or GitHub responses are mocked. Network publication still
requires actual CI and anonymous public readback before it is qualified.
"""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "lsp_release", ROOT / ".github/scripts/release/publish_lsp_release.py"
)
publication = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(publication)


class LspPublicationTest(unittest.TestCase):
    tag = "terraphim_lsp-v1.22.0-rc.3"

    def repo(self, root):
        (root / "crates/terraphim_lsp").mkdir(parents=True)
        (root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.22.0"\n')
        (root / "crates/terraphim_lsp/Cargo.toml").write_text('[package]\nversion.workspace = true\n')
        (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.96"\n')
        subprocess.run(["git", "init", "-q", str(root)], check=True, timeout=30)
        subprocess.run(["git", "add", "Cargo.toml", "crates", "rust-toolchain.toml"], cwd=root, check=True, timeout=30)
        self.commit(root)
        subprocess.run(["git", "remote", "add", "origin", "https://git.terraphim.cloud/terraphim/terraphim-ai.git"], cwd=root, check=True, timeout=30)
        source = publication.git(root, "rev-parse", "HEAD")
        subprocess.run(["git", "update-ref", "refs/remotes/origin/main", source], cwd=root, check=True, timeout=30)
        subprocess.run(["git", "-c", "tag.gpgsign=false", "tag", self.tag], cwd=root, check=True, timeout=30)
        return source

    def commit(self, root):
        subprocess.run(["git", "-c", "commit.gpgsign=false", "-c", "user.name=Release Guard Test",
                        "-c", "user.email=release-test@example.invalid", "commit", "-qm", "guard fixture"], cwd=root, check=True, timeout=30)

    def qualification(self, root, folder, source):
        """Concrete receipt/log fixtures exercise validation, not Rust execution."""
        folder.mkdir()
        identity = publication.source_identity(root, self.tag, source)
        commands = []
        for index, argv in enumerate(publication.qualification_commands(root)):
            path = folder / f"command-{index}.log"
            path.write_text(f"Guard test fixture log {index}; no Rust execution claimed.\n")
            commands.append({"argv": argv, "exitCode": 0, "log": path.name,
                             "sha256": publication.digest(path)})
        report = {"schema": 1, "status": "PASS", "source": identity, "commands": commands}
        publication.write_new(folder / "qualification.json", report)
        return report

    def bundle(self, root):
        source = self.repo(root)
        qualification = root / "qualification"
        self.qualification(root, qualification, source)
        assets = root / "assets"
        assets.mkdir()
        for name in publication.RAW_ASSETS:
            (assets / name).write_bytes((name + "\nGuard test file, not an executable.\n").encode())
        (assets / "checksums.txt").write_text("".join(
            f"{publication.digest(assets / name)}  {name}\n" for name in publication.RAW_ASSETS))
        publication.assemble(root, assets, qualification, self.tag, source, "unsigned", True)
        return source, assets, qualification

    def test_clean_exact_private_source_tag_and_main_ancestry(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = self.repo(root)
            self.assertEqual(publication.source_identity(root, self.tag, source), {
                "repository": "https://git.terraphim.cloud/terraphim/terraphim-ai",
                "commit": source, "tag": self.tag, "trackedTreeDirty": False,
            })
            (root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.22.0"\n# changed\n')
            with self.assertRaisesRegex(ValueError, "dirty"):
                publication.source_identity(root, self.tag, source)

    def test_unmerged_source_or_moved_tag_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = self.repo(root)
            (root / "new.txt").write_text("new source revision")
            subprocess.run(["git", "add", "new.txt"], cwd=root, check=True, timeout=30)
            self.commit(root)
            new = publication.git(root, "rev-parse", "HEAD")
            with self.assertRaises(subprocess.CalledProcessError):
                publication.source_identity(root, self.tag, new)
            subprocess.run(["git", "update-ref", "refs/remotes/origin/main", new], cwd=root, check=True, timeout=30)
            with self.assertRaisesRegex(ValueError, "tag differs"):
                publication.source_identity(root, self.tag, new)
            with self.assertRaisesRegex(ValueError, "exact source"):
                publication.source_identity(root, self.tag, source)

    def test_only_dry_validation_allows_missing_tag(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = self.repo(root)
            missing = "terraphim_lsp-v1.22.0-rc.4"
            publication.source_identity(root, missing, source, False)
            with self.assertRaisesRegex(ValueError, "existing exact source tag"):
                publication.source_identity(root, missing, source)

    def test_wrong_component_version_or_injected_tag_is_rejected(self):
        for tag in ("v1.22.0", "terraphim_vscode-v1.22.0", "terraphim_lsp-v1.22.1",
                    self.tag + "\nother", self.tag + "/evil", "--help", self.tag + "$(id)"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                publication.validate_tag(tag, "1.22.0")
        publication.validate_tag(self.tag, "1.22.0")

    def test_real_bundle_records_six_assets_plus_checksums_and_source(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, assets, qualification = self.bundle(root)
            manifest, files = publication.verify_bundle(root, assets, qualification, self.tag, source)
            self.assertEqual(len(files), 8)
            self.assertEqual(manifest["source"]["commit"], source)
            self.assertEqual(manifest["assets"], publication.asset_records(files[:-1]))
            self.assertEqual(manifest["universalMacosSigning"], "unsigned")

    def test_changed_asset_bytes_even_with_recomputed_checksums_are_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, assets, qualification = self.bundle(root)
            binary = assets / publication.RAW_ASSETS[0]
            binary.write_bytes(binary.read_bytes().replace(b"Guard", b"Other"))
            with self.assertRaisesRegex(ValueError, "Checksums"):
                publication.verify_bundle(root, assets, qualification, self.tag, source)
            (assets / "checksums.txt").write_text("".join(
                f"{publication.digest(assets / name)}  {name}\n" for name in publication.RAW_ASSETS))
            with self.assertRaisesRegex(ValueError, "Manifest"):
                publication.verify_bundle(root, assets, qualification, self.tag, source)

    def test_missing_extra_empty_symlink_and_duplicate_json_are_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, assets, qualification = self.bundle(root)
            extra = assets / "unexpected"
            extra.write_text("extra")
            with self.assertRaises(ValueError):
                publication.verify_bundle(root, assets, qualification, self.tag, source)
            extra.unlink()
            path = assets / publication.RAW_ASSETS[0]
            original = path.read_bytes()
            path.unlink()
            with self.assertRaises(ValueError):
                publication.verify_bundle(root, assets, qualification, self.tag, source)
            path.symlink_to(root / "Cargo.toml")
            with self.assertRaisesRegex(ValueError, "regular"):
                publication.verify_bundle(root, assets, qualification, self.tag, source)
            path.unlink()
            path.write_bytes(b"")
            with self.assertRaisesRegex(ValueError, "nonempty"):
                publication.verify_bundle(root, assets, qualification, self.tag, source)
            path.write_bytes(original)
            (assets / publication.MANIFEST).write_text('{"schema":1,"schema":1}')
            with self.assertRaisesRegex(ValueError, "Duplicate"):
                publication.verify_bundle(root, assets, qualification, self.tag, source)

    def test_qualification_wrong_source_failure_incomplete_commands_or_changed_logs_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, assets, qualification = self.bundle(root)
            receipt = qualification / "qualification.json"
            original = publication.read_json(receipt)
            changes = ({"status": "FAIL"}, {"source": {}}, {"commands": original["commands"][:-1]})
            for change in changes:
                receipt.write_text(json.dumps({**original, **change}))
                with self.assertRaisesRegex(ValueError, "Qualification"):
                    publication.verify_bundle(root, assets, qualification, self.tag, source)
            receipt.write_text(json.dumps(original))
            (qualification / "command-0.log").write_text("changed")
            with self.assertRaisesRegex(ValueError, "log differs"):
                publication.verify_bundle(root, assets, qualification, self.tag, source)

    def test_resume_plan_only_uploads_missing_draft_assets_and_refuses_changed_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, assets, qualification = self.bundle(root)
            _, files = publication.verify_bundle(root, assets, qualification, self.tag, source)
            path = files[0]
            asset = {"name": path.name, "state": "uploaded", "size": path.stat().st_size,
                     "digest": "sha256:" + publication.digest(path)}
            current = {"tag_name": self.tag, "prerelease": True, "draft": True,
                       "body": publication.ownership(files), "assets": [asset]}
            self.assertEqual(publication.resume_plan(current, self.tag, files), files[1:])
            for change in ({"draft": False}, {"prerelease": False}, {"body": "unowned"}, {"body": None},
                           {"body": publication.ownership(files) + " extra"},
                           {"assets": [asset, asset]}, {"assets": [{**asset, "name": "other"}]},
                           {"assets": [{**asset, "size": 0}]},
                           {"assets": [{**asset, "state": "starter"}]},
                           {"assets": [{**asset, "digest": "sha256:" + "0" * 64}]}):
                with self.subTest(change=change), self.assertRaises(ValueError):
                    publication.resume_plan({**current, **change}, self.tag, files)
            # Metadata without GitHub digests never substitutes for reading bytes.
            downloaded = root / "downloaded"
            downloaded.write_bytes(path.read_bytes())
            publication.verify_bytes(path, downloaded)
            downloaded.write_bytes(downloaded.read_bytes().replace(b"Guard", b"Other"))
            self.assertEqual(downloaded.stat().st_size, path.stat().st_size)
            with self.assertRaisesRegex(ValueError, "differs; refusing"):
                publication.verify_bytes(path, downloaded)

    def test_complete_owned_public_release_is_read_only_idempotent(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, assets, qualification = self.bundle(root)
            _, files = publication.verify_bundle(root, assets, qualification, self.tag, source)
            current = {"tag_name": self.tag, "prerelease": True, "draft": False,
                       "body": publication.ownership(files) + "\r\nnotes", "assets": [
                           {"name": p.name, "state": "uploaded", "size": p.stat().st_size} for p in files]}
            self.assertEqual(publication.resume_plan(current, self.tag, files), [])
            self.assertIs(publication.select_release([[current]], self.tag), current)
            with self.assertRaisesRegex(ValueError, "Ambiguous"):
                publication.select_release([[current], [current]], self.tag)

    def test_existing_evidence_is_never_overwritten(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "receipt.json"
            publication.write_new(path, {"status": "FAIL"})
            before = path.read_bytes()
            with self.assertRaises(FileExistsError):
                publication.write_new(path, {"status": "PASS"})
            self.assertEqual(path.read_bytes(), before)

    def test_unsafe_anonymous_downloads_fail_before_network(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory) / "download"
            for url in ("http://github.com/file", "https://example.com/file",
                        "https://user:secret@github.com/file", "https://github.com/file?token=x"):
                with self.assertRaises(ValueError):
                    publication.anonymous_download(url, destination)
            destination.write_bytes(b"retain")
            with self.assertRaises(ValueError):
                publication.anonymous_download("https://github.com/file", destination)
            self.assertEqual(destination.read_bytes(), b"retain")


if __name__ == "__main__":
    unittest.main()
