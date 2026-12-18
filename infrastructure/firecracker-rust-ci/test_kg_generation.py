"""Local generation policy, evidence and atomic publication tests; no VM needed."""

from dataclasses import replace
import json
from pathlib import Path
import tempfile
import unittest

from checkpoint_preflight import GiB, MiB, Usage
import kg_generation as g
import kg_workspace as w
from kg_suite import suite
from test_kg_shared_suite import transcript

A, B = "a" * 40, "b" * 40
KEY = "a" * 64


def request():
    return dict(
        refresh_required=True,
        tracked_lock_conflict=False,
        changed_seed_targets=[],
        changed_manifests=[
            dict(path="Cargo.toml", baseline_sha256=KEY, candidate_sha256="b" * 64)
        ],
    )


def reports():
    layers = dict(root_key=KEY, dependency_key="b" * 64, baked={"binding": KEY})
    return [
        dict(layers, status="passed", cleanup=True, deps_hit=False, root_hit=False),
        dict(layers, status="verified", deps_hit=True, root_hit=True),
        dict(
            layers,
            status="passed",
            cleanup=True,
            deps_hit=True,
            root_hit=True,
            restores=0,
            **suite(transcript()),
        ),
    ]


class GenerationTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.cache = Path(directory.name).resolve()

    def test_capacity_includes_stale_slots_without_deleting_them(self):
        store = self.cache / "generations"
        store.mkdir(mode=0o700)
        (store / "gen-first").mkdir(mode=0o700)
        with self.assertRaisesRegex(ValueError, "untracked"):
            g.retention.admission(store)
        (store / "gen-orphan").mkdir(mode=0o700)
        with self.assertRaisesRegex(ValueError, "untracked"):
            g.retention.admission(store)
        self.assertEqual(
            sorted(p.name for p in store.iterdir()), ["gen-first", "gen-orphan"]
        )

    def test_phase_resets_cannot_mask_cumulative_growth(self):
        start = Usage(160 * GiB, 10 * GiB, 8 * GiB, GiB, 0)
        warm = replace(start, free=start.free - 5 * GiB, metadata_used=GiB + 200 * MiB)
        original = w.admit
        for final, reason in [
            (replace(warm, metadata_used=GiB + 256 * MiB), "metadata growth"),
            (replace(warm, free=start.free - w.LIMIT - 1), "generation storage"),
        ]:
            original(final, w.LIMIT, warm)
            with (
                self.subTest(reason=reason),
                self.assertRaisesRegex(ValueError, reason),
            ):
                with g._budget(start):
                    w.admit(warm, w.LIMIT, start)
                    w.admit(final, w.LIMIT, warm)
            self.assertIs(w.admit, original)
        with g._budget(start):
            w.admit(replace(warm, free=start.free - w.LIMIT), w.LIMIT, warm)
        self.assertIs(w.admit, original)
        with self.assertRaisesRegex(ValueError, "free-space"):
            with g._budget(replace(start, free=135 * GiB)):
                self.fail("unsafe baseline admitted")

    def test_rebuild_requires_both_evidence_outputs_or_neither(self):
        for rows, steps in [([], None), (None, []), ((), []), ([], {})]:
            with self.assertRaisesRegex(ValueError, "rows and steps"):
                g.rebuild(A, B, rows=rows, steps=steps)

    def test_only_existing_kg_manifest_changes(self):
        g._compatible(request())
        g._compatible(dict(request(), refresh_required=False, changed_manifests=[]))
        for change in [
            dict(tracked_lock_conflict=True),
            dict(changed_seed_targets=["src/main.rs"]),
        ]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                g._compatible(dict(request(), **change))
        for change in [
            dict(path="Cargo.lock"),
            dict(path=".cargo/config.toml"),
            dict(path="other/Cargo.toml"),
            dict(baseline_sha256=None),
            dict(candidate_sha256=None),
        ]:
            data = request()
            data["changed_manifests"][0].update(change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                g._compatible(data)

    def test_phase_evidence_must_agree(self):
        g._check_reports(*reports())
        for index, change in [
            (0, dict(status="failed")),
            (0, dict(deps_hit=True)),
            (0, dict(cleanup=False)),
            (1, dict(status="passed")),
            (1, dict(dependency_key=KEY)),
            (1, dict(baked={})),
            (2, dict(status="failed")),
            (2, dict(restores=1)),
            (2, dict(tests=0)),
            (2, dict(cases=["fake"], tests=1)),
            (2, dict(root_key="c" * 64)),
        ]:
            evidence = reports()
            evidence[index].update(change)
            with (
                self.subTest(index=index, change=change),
                self.assertRaises(ValueError),
            ):
                g._check_reports(*evidence)

    def test_candidate_never_uses_live_cache_and_cannot_download(self):
        live = w.CACHE
        with self.assertRaisesRegex(ValueError, "offline"):
            with g._isolated(self.cache):
                self.assertEqual(w.CACHE, self.cache)
                project = self.cache / "project"
                project.mkdir()
                (project / "Cargo.lock").write_text(
                    '[[package]]\nname="kg-missing-local-archive"\nversion="1"\n'
                    f'source="{g.kg_vendor.REGISTRY}"\nchecksum="{KEY}"\n'
                )
                w.vendor(project, self.cache / "seed")
        self.assertFalse((self.cache / "seed").exists())
        self.assertEqual(w.CACHE, live)

    def test_promoted_run_requires_a_generation_before_execution(self):
        rows, steps = [], []
        with g._isolated(self.cache), self.assertRaisesRegex(ValueError, "no promoted"):
            g.run_promoted(A, rows, steps)
        self.assertEqual((rows, steps), ([], []))
        self.assertEqual(list(self.cache.iterdir()), [])

    def test_generation_rows_and_four_successful_steps(self):
        report = reports()[-1]
        pointer = dict(
            revision=A,
            root_key=KEY,
            dependency_key="b" * 64,
            cases_sha256=w.fingerprint(report["cases"]),
            tests=report["tests"],
        )
        rows, steps = ["prior"], []
        self.assertTrue(g._record_run(A, pointer, report, rows, steps))
        self.assertEqual([step["logIndex"] for step in steps], [1, 2, 3, 4])
        self.assertTrue(all(step["result"] == 1 for step in steps))
        self.assertTrue(all(line.endswith("(exit Some(0))") for line in rows[1:5]))
        self.assertEqual(
            rows[5],
            f"KG shared sha={A} mode=generation tests={report['tests']} restores=0 hits=0 misses=0",
        )
        self.assertEqual(rows[6:], ["PASS " + case for case in report["cases"]])
        # A later compatible revision can add cases without another warm-up.
        older = dict(pointer, cases_sha256=KEY, tests=16)
        self.assertTrue(g._record_run(B, older, report, [], []))
        for change in [
            dict(status="failed"),
            dict(root_hit=False),
            dict(deps_hit=False),
            dict(restores=1),
            dict(cleanup=False),
            dict(tests=0),
            dict(root_key="c" * 64),
            dict(dependency_key=KEY),
            dict(cases=["bad"], tests=1),
            suite(transcript(extra=False)),
        ]:
            rows, steps = [], []
            with self.subTest(change=change), self.assertRaises(ValueError):
                g._record_run(A, pointer, dict(report, **change), rows, steps)
            self.assertEqual((rows, steps), ([], []))

    def test_failed_staging_keeps_previous_pointer_and_live_receipt(self):
        receipt = self.cache / f"verified-{KEY}.json"
        receipt.write_bytes(b"live")
        store = self.cache / "generations"
        store.mkdir(mode=0o700)
        pointer = store / "current.json"
        g.retention.publish(store, {"generation": "previous"})
        before = pointer.read_bytes()
        with self.assertRaisesRegex(ValueError, "aborted"):
            with g._stage(store) as folder:
                (folder / receipt.name).write_bytes(b"candidate")
                raise ValueError("aborted")
        self.assertFalse(folder.exists())
        self.assertEqual(receipt.read_bytes(), b"live")
        self.assertEqual(pointer.read_bytes(), before)
        with pointer.open() as prior:
            g.retention.publish(store, {"generation": "next"})
            self.assertEqual(json.load(prior), {"generation": "previous"})
        self.assertEqual(w.private_json(pointer)[0], {"generation": "next"})

    def test_no_pointer_is_distinct_from_unsafe_pointer(self):
        self.assertIsNone(g.current(self.cache))
        store = self.cache / "generations"
        store.mkdir(mode=0o700)
        self.assertIsNone(g.current(self.cache))
        g.retention.publish(store, {"generation": "../escape"})
        with self.assertRaises(ValueError):
            g.current(self.cache)
        (store / "current.json").unlink()
        (store / "current.json").symlink_to(self.cache / "missing")
        with self.assertRaises(ValueError):
            g.current(self.cache)
