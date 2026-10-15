"""Behavioral hermeticity guard for ``.github/scripts/nfpm/tests/test_cargo_deb_staging.sh``.

Reproduces the historical WS2 #3493 symptom: the shell harness must not depend
on (or be polluted by) caller-exported ``CARGO_TARGET_DIR`` /
``CARGO_BUILD_BUILD_DIR`` values. The harness runs its own cargo invocations
against an isolated per-run target root and the explicit cargo-deb per-triple
stage stays at ``$TMP/crate/target/$triple/release/<bin>`` inside its TMP.

The shell script is the SUT; this module launches it with realistic caller
Cargo roots exported in the environment, asserts it exits 0, and confirms
the exported external roots remained untouched (sentinel-only) post-invocation
so the harness cannot have written into caller-owned trees. No mocks, no
command rewrites — exactly the same harness bytes the CI workflow invokes.
"""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HARNESS = ROOT / ".github/scripts/nfpm/tests/test_cargo_deb_staging.sh"

REQUIRED_TOOLS = ("cargo", "cargo-deb", "dpkg-deb")
HISTORICAL_FAILURE_FRAGMENT = "fixture binary was not built"


def _missing_required_tools() -> list[str]:
    """Return the list of required packaging tools not present on PATH.

    The WS2 brief forbids silently skipping when a required tool is missing:
    the missing-deb invariant must block the test, not skip it.
    """
    return [name for name in REQUIRED_TOOLS if shutil.which(name) is None]


def _harness_inventory(directory: Path) -> set[str]:
    """Return the set of top-level entry names inside ``directory``.

    Used for the exact before/after inventory check on the external roots.
    """
    if not directory.is_dir():
        return set()
    return {entry.name for entry in directory.iterdir()}


class HarnessTest(unittest.TestCase):
    """Single end-to-end invocation proving hermeticity under exported roots.

    A single harness run covers every behavior we need to assert:

    * Exit code is 0 (the historical #3493 symptom is the non-zero exit).
    * Both per-triple ``OK <triple>:`` markers appear.
    * The final ``cargo-deb per-target staging tests passed`` marker appears.
    * The historical failure fragment ``fixture binary was not built`` does
      NOT appear (it would only appear if the cargo-deb stage tried to read
      from the wrong root, i.e. the bug regressed).
    * The exported external ``CARGO_TARGET_DIR`` /
      ``CARGO_BUILD_BUILD_DIR`` roots contain *only* the sentinels we placed
      before launch — proving the harness isolated its build output into its
      own TMP instead of writing into caller-owned trees.

    We deliberately do NOT inspect the harness's TMP: an ``rm -rf "$TMP"``
    EXIT trap in the shell harness removes it before the subprocess returns.
    Any assertion against harness TMP contents would be unsound.
    """

    def setUp(self) -> None:
        missing = _missing_required_tools()
        self.assertEqual(
            missing,
            [],
            "hermetic replay requires the following tools on PATH but they are "
            f"missing: {missing}. Install cargo, cargo-deb, and dpkg-deb "
            "(e.g. via rustup + cargo install cargo-deb + apt install dpkg-dev) "
            "and re-run; per WS2 brief acceptance #5 missing required tools "
            "must block, not skip.",
        )
        self.assertTrue(
            HARNESS.is_file(),
            f"shell harness not found at {HARNESS}; cannot execute hermetic "
            "regression. Refusing to silently pass.",
        )

    def test_harness_is_hermetic_under_exported_external_cargo_roots(self) -> None:
        # Two portable external roots: one for CARGO_TARGET_DIR, one for
        # CARGO_BUILD_BUILD_DIR. Created with TemporaryDirectory so they are
        # torn down (and any harness pollution revealed) at scope exit.
        with tempfile.TemporaryDirectory(
            prefix="ws2-external-target-"
        ) as external_target_dir_str, tempfile.TemporaryDirectory(
            prefix="ws2-external-build-"
        ) as external_build_dir_str, tempfile.TemporaryDirectory(
            prefix="ws2-harness-tmp-"
        ) as harness_tmp_dir_str:
            external_target_dir = Path(external_target_dir_str)
            external_build_dir = Path(external_build_dir_str)
            harness_tmp_dir = Path(harness_tmp_dir_str)

            # Place sentinels in each external root. After the harness runs
            # successfully, the only entries allowed inside either root are
            # these sentinels — proving the harness did not write into
            # caller-owned trees. We use distinct sentinel names so a swap
            # between the two roots would be caught.
            target_sentinel = external_target_dir / ".ws2-hermetic-sentinel-target"
            build_sentinel = external_build_dir / ".ws2-hermetic-sentinel-build"
            target_sentinel.write_text(
                "ws2 hermeticity sentinel for external target dir\n",
                encoding="utf-8",
            )
            build_sentinel.write_text(
                "ws2 hermeticity sentinel for external build dir\n",
                encoding="utf-8",
            )

            before_target = _harness_inventory(external_target_dir)
            before_build = _harness_inventory(external_build_dir)
            self.assertEqual(
                before_target,
                {target_sentinel.name},
                "external target root did not contain only the sentinel before launch",
            )
            self.assertEqual(
                before_build,
                {build_sentinel.name},
                "external build root did not contain only the sentinel before launch",
            )

            env = os.environ.copy()
            env["CARGO_TARGET_DIR"] = str(external_target_dir)
            env["CARGO_BUILD_BUILD_DIR"] = str(external_build_dir)
            # Force the harness's own TMP into a test-owned root so we never
            # inherit a caller-exported TMPDIR (which may be unset, point at a
            # tiny tmpfs, or even be missing) and never fall back to /tmp.
            # The shell harness runs `mktemp -d "${TMPDIR:-/tmp}/..."`, and
            # our assertion below that the harness did not write into the
            # external roots depends on it having a real, writable TMP here.
            env["TMPDIR"] = str(harness_tmp_dir)

            result = subprocess.run(
                ["bash", str(HARNESS)],
                cwd=ROOT,
                env=env,
                capture_output=True,
                text=True,
                timeout=900,
                check=False,
            )

            combined = result.stdout + result.stderr

            # (1) Exit 0 — historical #3493 symptom is the non-zero exit.
            self.assertEqual(
                result.returncode,
                0,
                "harness failed under exported CARGO_TARGET_DIR="
                f"{external_target_dir}; harness output:\n{combined}",
            )

            # (2) Both per-triple OK markers.
            self.assertIn(
                "OK x86_64-unknown-linux-musl:",
                combined,
                "harness did not emit the x86_64-unknown-linux-musl OK marker",
            )
            self.assertIn(
                "OK aarch64-unknown-linux-musl:",
                combined,
                "harness did not emit the aarch64-unknown-linux-musl OK marker",
            )

            # (3) Final success marker.
            self.assertIn(
                "cargo-deb per-target staging tests passed",
                combined,
                "harness did not emit the final success marker",
            )

            # (4) Absence of the historical failure string.
            self.assertNotIn(
                HISTORICAL_FAILURE_FRAGMENT,
                combined,
                "historical #3493 symptom regressed: harness reports a missing "
                "fixture binary even though cargo wrote to the external root",
            )

            # (5) External root isolation — the harness must not have written
            # anything into caller-owned roots. We assert an exact inventory:
            # only the sentinels we placed before launch remain. The harness
            # has its own EXIT trap that removes its TMP, so we cannot — and
            # must not attempt to — inspect its TMP contents here.
            after_target = _harness_inventory(external_target_dir)
            after_build = _harness_inventory(external_build_dir)
            self.assertEqual(
                after_target,
                before_target,
                "harness wrote into the exported CARGO_TARGET_DIR; expected "
                f"only {sorted(before_target)} but found {sorted(after_target)}. "
                "The harness must keep its cargo invocations inside its TMP, "
                "treating CARGO_TARGET_DIR as a read-only caller hint.",
            )
            self.assertEqual(
                after_build,
                before_build,
                "harness wrote into the exported CARGO_BUILD_BUILD_DIR; "
                f"expected only {sorted(before_build)} but found "
                f"{sorted(after_build)}. The harness must keep its build-root "
                "isolated from caller-exported trees.",
            )


if __name__ == "__main__":
    unittest.main()