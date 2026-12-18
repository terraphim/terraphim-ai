"""Offline KG ancestry and diff tests. No remotes, checkouts or changes to actual refs."""

import hashlib
import json
import os
import subprocess
from pathlib import Path
import tempfile
import unittest
import zlib

import kg_shared_source
from kg_shared_source import _Git, _verify, stage
from kg_workspace import MEMBERS


WORKFLOW = ".gitea/workflows/kg-shared.yml"
REVIEWED = b"""name: kg-shared
on:
  push:
    branches: [main]
  workflow_dispatch:
jobs:
  verify:
    runs-on: terraphim-kg-shared
    timeout-minutes: 15
    steps:
      - run: cargo fmt --all -- --check
      - run: cargo clippy --workspace --all-targets -- -D warnings
      - run: cargo build --workspace
      - run: cargo test --workspace --no-fail-fast
"""


class SharedSourceTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        repo = self.root / "revision"
        self.objects = repo / "objects"
        self.objects.mkdir(parents=True)
        self.sandbox = self.root / "git"
        self.sandbox.mkdir()
        self.git = _Git(self.sandbox, repo)
        self.lib = f"crates/{MEMBERS[0]}/src/lib.rs"
        self.test = f"crates/{MEMBERS[1]}/tests/another.rs"
        self.files = {self.lib: b"// reviewed", "Cargo.toml": b"[workspace]"}
        # The reviewed boundary's own parent is deliberately not in the store.
        self.base = self.history(self.files, "1" * 40)
        (self.sandbox / "shallow").write_text(self.base + "\n")

    def loose(self, kind, data):
        # Encode real loose objects in private scratch only, without git commit,
        # user configuration, hooks or a working tree.
        raw = f"{kind} {len(data)}\0".encode() + data
        digest = hashlib.sha1(raw, usedforsecurity=False).hexdigest()
        path = self.objects / digest[:2] / digest[2:]
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(zlib.compress(raw))
        return digest

    def tree(self, entries):
        data = bytearray()
        for name, value in sorted(entries.items()):
            if isinstance(value, dict):
                mode, oid = "40000", self.tree(value)
            elif isinstance(value, tuple):
                mode, oid = value
            else:
                mode, oid = "100644", self.loose("blob", value)
            data.extend(f"{mode} {name}\0".encode() + bytes.fromhex(oid))
        return self.loose("tree", data)

    def history(self, files, *parents):
        root = {}
        for path, value in files.items():
            node = root
            *parts, name = path.split("/")
            for part in parts:
                node = node.setdefault(part, {})
            node[name] = value
        headers = [f"tree {self.tree(root)}", *(f"parent {p}" for p in parents)]
        who = "Test <test@example.invalid> 1700000000 +0000"
        headers.extend([f"author {who}", f"committer {who}", "", "fixture", ""])
        return self.loose("commit", "\n".join(headers).encode())

    def test_linear_and_queued_revision(self):
        files = dict(self.files)
        for member in MEMBERS:
            files[f"crates/{member}/src/module/extra.rs"] = b"// added"
        files[self.lib] = b"// changed"
        first = self.history(files, self.base)
        files[self.test] = b"#[test] fn extra() {}"
        tip = self.history(files, first)
        for requested in (first, tip):
            _verify(self.git, tip, requested, self.base)

    def test_forbidden_changes_even_when_reverted(self):
        for path in (
            "Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            ".github/workflows/a.yml",
            ".gitea/workflows/kg-shared.yml",
            ".gitmodules",
            "build.rs",
            "crates/unknown/src/lib.rs",
            "crates/terraphim_kg_agents/build.rs",
            "crates/terraphim_kg_agents/src/build.rs",
            self.test + "\nmore.rs",
            self.test + ".toml",
            self.lib.replace("src/", "examples/"),
        ):
            with self.subTest(path=path):
                bad = self.history({**self.files, path: b"changed"}, self.base)
                tip = self.history(self.files, bad)
                with self.assertRaisesRegex(ValueError, "outside KG"):
                    _verify(self.git, tip, tip, self.base)

    def test_pilot_stage_reports_manifest_history_including_reverts(self):
        self.addCleanup(setattr, kg_shared_source, "HERE", kg_shared_source.HERE)
        kg_shared_source.HERE = self.root
        ref = self.objects.parent / kg_shared_source.REF
        ref.parent.mkdir(parents=True)
        paths = ["Cargo.toml", *(f"crates/{member}/Cargo.toml" for member in MEMBERS)]
        files = {**self.files, **dict.fromkeys(paths, b"# baseline")}
        baseline = self.history(files, self.base)
        source = self.history({**files, self.test: b"// test"}, baseline)
        self.assertIs(stage(baseline, baseline, allow_manifest=True), False)
        ref.write_text(source + "\n")
        self.assertIs(stage(source, baseline, allow_manifest=True), False)
        for path in paths:
            with self.subTest(path=path):
                edited = self.history({**files, path: b"# changed"}, source)
                reverted = self.history(files, edited)
                for revision in (edited, reverted):
                    ref.write_text(revision + "\n")
                    self.assertIs(stage(revision, baseline, allow_manifest=True), True)
                self.assertIs(
                    _verify(self.git, edited, source, baseline, allow_manifest=True),
                    False,
                )
                with self.assertRaises(kg_shared_source.DependencyChange):
                    _verify(self.git, reverted, reverted, baseline)
        self.assertFalse((self.root / "refresh-request.json").exists())

    def test_manifest_opt_in_never_skips_other_deltas(self):
        edited = {**self.files, "Cargo.toml": b"# changed"}
        for path in (
            "Cargo.lock",
            ".cargo/config",
            ".cargo/config.toml",
            "crates/other/Cargo.toml",
            f"crates/{MEMBERS[0]}/Cargo.toml",
            f"crates/{MEMBERS[0]}/src/main.rs",
            f"crates/{MEMBERS[0]}/build.rs",
            WORKFLOW,
        ):
            with self.subTest(path=path):
                bad = self.history({**edited, path: b"added"}, self.base)
                # Only the manifest changes at the tip; the forbidden addition
                # must still be caught one commit earlier.
                tip = self.history({**self.files, path: b"added"}, bad)
                with self.assertRaises(ValueError):
                    _verify(self.git, tip, tip, self.base, allow_manifest=True)
        for tree in (
            {self.lib: b"// reviewed"},
            {
                **self.files,
                "Cargo.toml": ("100755", self.loose("blob", b"# executable")),
            },
        ):
            tip = self.history(tree, self.base)
            with self.assertRaises(ValueError):
                _verify(self.git, tip, tip, self.base, allow_manifest=True)

    def test_manifest_opt_in_is_explicit_and_pilot_only(self):
        for options in ({"allow_manifest": 1}, {"main": True, "allow_manifest": True}):
            with self.assertRaises(ValueError):
                stage(self.base, self.base, **options)

    def test_manifest_request_prevents_execution(self):
        repo = self.objects.parent
        subprocess.run(
            ["/usr/bin/git", "init", "--bare", "--quiet", "--template=", repo],
            check=True,
            env=self.git.env | {"GIT_DIR": str(repo)},
        )
        candidate = self.history(
            {**self.files, "Cargo.toml": b"[workspace]\n"}, self.base
        )
        old = kg_shared_source.HERE
        self.addCleanup(setattr, kg_shared_source, "HERE", old)
        kg_shared_source.HERE = self.root
        with self.assertRaises(kg_shared_source.DependencyChange):
            kg_shared_source._admit(self.git, candidate, candidate, self.base)
        path = self.root / "refresh-request.json"
        report = json.loads(path.read_text())
        self.assertTrue(report["refresh_required"] and report["blocked_by_history"])
        self.assertEqual(report["changed_manifests"][0]["path"], "Cargo.toml")
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    def test_modes_cannot_smuggle_other_entries(self):
        for mode in ("120000", "100755", "160000"):
            with self.subTest(mode=mode):
                oid = (
                    self.base
                    if mode == "160000"
                    else self.loose("blob", b"../Cargo.toml")
                )
                tip = self.history({**self.files, self.test: (mode, oid)}, self.base)
                with self.assertRaisesRegex(ValueError, "unsafe source entry"):
                    _verify(self.git, tip, tip, self.base)

    def test_merges_divergence_and_unrelated_roots(self):
        first = self.history({**self.files, self.test: b"// A"}, self.base)
        other = self.history({**self.files, self.test: b"// B"}, self.base)
        merge = self.history(self.files, first, other)
        unrelated = self.history(self.files)
        for tip, requested in (
            (merge, merge),
            (merge, first),
            (first, other),
            (unrelated, unrelated),
        ):
            with (
                self.subTest(tip=tip, requested=requested),
                self.assertRaises(ValueError),
            ):
                _verify(self.git, tip, requested, self.base)

    def test_main_accepts_only_current_tip_on_baseline_first_parent_chain(self):
        files = {**self.files, WORKFLOW: REVIEWED}
        first = self.history({**self.files, self.lib: b"// first"}, self.base)
        side = self.history(files, self.base)
        merge = self.history(files, first, side)
        tip = self.history({**files, self.test: b"// tip"}, merge)
        for current in (self.base, side, merge, tip):
            _verify(self.git, current, current, self.base, main=True)
        for requested in (self.base, first, side, merge):
            with self.subTest(requested=requested), self.assertRaises(ValueError):
                _verify(self.git, tip, requested, self.base, main=True)
        # Merely reaching the pin through the second parent is not enough.
        with self.assertRaises(ValueError):
            _verify(self.git, tip, tip, side, main=True)
        with self.assertRaises(ValueError):
            _verify(self.git, side, side, self.base)  # Not a pilot exception.

    def test_only_reviewed_native_trigger_removal_on_main(self):
        path = ".gitea/workflows/native-ci.yml"
        manual = b"""name: native-ci
on:
  workflow_dispatch:
jobs:
  build:
    runs-on: terraphim-native
    steps:
      - run: cargo fmt --all -- --check
      - run: cargo clippy --workspace --all-targets -- -D warnings
      - run: cargo build --workspace
      - run: cargo test --workspace --lib --no-fail-fast
"""
        original = manual.replace(b"on:\n", b"on:\n  push:\n", 1)
        files = {**self.files, WORKFLOW: REVIEWED}
        base = self.history({**files, path: original}, self.base)
        filtered = original.replace(
            b"  push:\n", b"  push:\n    branches-ignore: [main]\n"
        )
        draft = self.history({**files, path: manual}, base)
        topic = self.history({**files, path: filtered}, draft)
        tip = self.history({**files, path: filtered}, base, topic)
        _verify(self.git, tip, tip, base, main=True)
        for unapproved in (draft, topic, self.history({**files, path: original}, tip)):
            with self.assertRaises(ValueError):
                _verify(self.git, unapproved, unapproved, base, main=True)
        direct = self.history({**files, path: filtered}, base)
        with self.assertRaises(ValueError):
            _verify(self.git, direct, direct, base)
        for changed in (
            filtered + b"# drift",
            filtered.replace(b"[main]", b"[other]"),
            filtered.replace(b"  workflow_dispatch:\n", b""),
        ):
            bad = self.history({**files, path: changed}, base)
            with self.assertRaises(ValueError):
                _verify(self.git, bad, bad, base, main=True)

    def test_main_checks_cumulative_merge_even_if_later_reverted(self):
        files = {**self.files, WORKFLOW: REVIEWED}
        first = self.history(files, self.base)
        for path in (
            WORKFLOW,
            ".gitea/workflows/native-ci.yml",
            "Cargo.toml",
            ".cargo/config.toml",
            f"crates/{MEMBERS[0]}/build.rs",
        ):
            with self.subTest(path=path):
                unsafe = {**files, path: b"changed"}
                side = self.history(unsafe, self.base)
                # Combined merge diffs miss the change relative to main.
                merge = self.history(unsafe, first, side)
                reverted = self.history(files, merge)
                for current in (merge, reverted):
                    with self.assertRaises(ValueError):
                        _verify(self.git, current, current, self.base, main=True)

    def test_main_requires_exact_reviewed_workflow_after_baseline(self):
        for files in (
            self.files,
            {**self.files, WORKFLOW: REVIEWED + b"# drift"},
            {**self.files, WORKFLOW: ("100755", self.loose("blob", REVIEWED))},
        ):
            current = self.history(files, self.base)
            with self.assertRaises(ValueError):
                _verify(self.git, current, current, self.base, main=True)
        reviewed = self.history({**self.files, WORKFLOW: REVIEWED}, self.base)
        deleted = self.history(self.files, reviewed)
        restored = self.history({**self.files, WORKFLOW: REVIEWED}, deleted)
        with self.assertRaises(ValueError):
            _verify(self.git, restored, restored, self.base, main=True)

    def test_invalid_revisions_rejected_before_git(self):
        for invalid in (
            None,
            "HEAD",
            "--upload-pack=other",
            "a" * 39,
            "A" * 40,
            self.base + "\n",
        ):
            with self.assertRaises(ValueError):
                stage(invalid, self.base)
            with self.assertRaises(ValueError):
                stage(self.base, invalid)

    def test_only_fetch_sees_user_config_and_never_prompts(self):
        env = self.git._fetch_env()
        self.assertEqual(env["HOME"], os.environ["HOME"])
        self.assertEqual(env["GIT_ALLOW_PROTOCOL"], "https")
        self.assertEqual(env["GIT_TERMINAL_PROMPT"], "0")
        self.assertEqual(env["GIT_ASKPASS"], "/usr/bin/false")
        self.assertNotIn("GIT_CONFIG_GLOBAL", env)
        # Never read the operator's own config or invoke any helper in tests.
        env["HOME"] = str(self.root)
        (self.root / ".gitconfig").write_text(
            "[pilot]\n  marker = visible\n[http]\n  followRedirects = true\n"
        )
        self.assertEqual(
            self.git._run(env, "config", "--get", "pilot.marker"), b"visible\n"
        )
        self.assertEqual(
            self.git._run(env, "config", "--get", "http.followRedirects"), b"false\n"
        )
        with self.assertRaisesRegex(ValueError, "Git operation failed"):
            self.git("config", "--get", "pilot.marker")

    def test_refuse_external_object_store(self):
        (self.objects / "info").mkdir()
        (self.objects / "info/alternates").write_text("/other\n")
        with self.assertRaisesRegex(ValueError, "external object store"):
            _Git(self.sandbox, self.objects.parent)
