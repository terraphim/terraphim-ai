"""Offline replay of saved R28 automatic preparations and cache hits."""

import json
import os
from pathlib import Path
import re
import unittest

import catalog_pair as catalog
import meta_pair as meta

ROOT = Path(
    os.environ.get(
        "SMALL_PAIR_FIXTURES",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r28",
    )
)
SHA = "a3" * 20
HIT = dict(prepared=False, prepare_seconds=0.0, local_builds=0)
COLD = dict(prepared=True, prepare_seconds=1.25, local_builds=2)


class AutoContract(unittest.TestCase):
    def test_explicit_selection(self):
        for module in (catalog, meta):
            for value in (False, "", "a" * 39, "a" * 41, "z" * 40, "0" * 40):
                with self.assertRaises(ValueError):
                    module.observe(None, 1, 2, 53, "", auto_sha=value)
            with self.assertRaises(ValueError):
                module.observe(None, 1, 2, 53, "", auto_sha=SHA, layer=True)

    def test_result_types_and_consistency(self):
        for fields in (
            HIT | {"prepared": 0},
            HIT | {"prepare_seconds": 0},
            HIT | {"prepare_seconds": 0.1},
            HIT | {"local_builds": 1},
            COLD | {"prepare_seconds": float("inf")},
            COLD | {"prepare_seconds": float("nan")},
            COLD | {"prepare_seconds": 0.0},
            COLD | {"local_builds": True},
            COLD | {"local_builds": 0},
        ):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                catalog.check_preparation(fields | dict(build_events=0))
        with self.assertRaises(ValueError):
            catalog.check_preparation(COLD | dict(build_events=1))


class ArchivedAuto(unittest.TestCase):
    def replay(self, module, stage):
        name = module.PAIR.project
        path = ROOT / name / stage
        if not path.is_dir() and not os.environ.get("SMALL_PAIR_FIXTURES"):
            self.skipTest(f"private R28 capture not supplied: {name}/{stage}")
        expected = json.loads((path / "pair.json").read_bytes())
        docs = {}
        for kind in ("native", "shadow"):
            run, job = json.loads((path / (kind + ".json")).read_bytes())
            rpc = f"actions/runs/{run['id']}"
            docs[rpc] = run
            docs[rpc + "/jobs"] = dict(total_count=1, jobs=[job])
            docs[f"actions/jobs/{job['id']}/logs"] = (
                (path / (kind + ".log")).read_bytes().decode()
            )

        def read(endpoint, *, text=False):
            result = docs[endpoint]
            self.assertEqual(text, isinstance(result, str))
            return result

        guest = (path / "guest.log").read_bytes().decode()

        def observe(**mode):
            return module.observe(
                read,
                expected["native"]["run"],
                expected["shadow"]["run"],
                expected["shadow"]["runner"],
                guest,
                native_runner=expected["native"]["runner"],
                **mode,
            )

        sha = expected["sha"]
        actual = observe(auto_sha=sha)
        self.assertEqual(actual, expected)
        self.assertIs(actual["guest"]["prepared"], stage == "live")
        route = module.PAIR.select(False, sha)
        self.assertEqual(route.ref, f"refs/heads/task/{name}-fc-auto")
        self.assertEqual(route.step, f"python3 -B -s small_auto.py {name}")
        self.assertIs(module.PAIR.select(False, None), module.PAIR)
        self.assertFalse(module.PAIR.auto)
        for mode in (
            {},
            {"layer": True},
            {"auto_sha": ("f" if sha[0] != "f" else "e") + sha[1:]},
        ):
            with self.assertRaises(ValueError):
                observe(**mode)

        native = docs[f"actions/jobs/{actual['native']['job']}/logs"]
        shadow = docs[f"actions/jobs/{actual['shadow']['job']}/logs"]
        marker = name.upper() + "_RESULT "
        prefix, body = shadow.split(marker)
        fields = json.loads(body)
        case = re.search(r"^test (\S+) \.\.\. ok$", guest.replace("\r\n", "\n"), re.M)[
            1
        ]
        for n, s, g in (
            (
                native,
                shadow,
                guest.replace(f"test {case} ... ok", f"test {case}_changed ... ok", 1),
            ),
            (
                native,
                prefix
                + marker
                + json.dumps(
                    {k: v for k, v in fields.items() if k not in catalog.AUTO_FIELDS}
                ),
                guest,
            ),
            (native, shadow.replace("small_auto.py", "small_layer.py"), guest),
            (
                native,
                shadow,
                guest.replace("SMALL_CLEAN", "  Compiling local v1.0\nSMALL_CLEAN"),
            ),
        ):
            with self.assertRaises(ValueError):
                module.verify_logs(n, s, g, actual["shadow"], auto_sha=sha)

    def test_catalog_preparation(self):
        self.replay(catalog, "live")

    def test_catalog_hit(self):
        self.replay(catalog, "hit")

    def test_meta_preparation(self):
        self.replay(meta, "live")

    def test_meta_hit(self):
        self.replay(meta, "hit")

    def test_matching_but_insufficient_inventory(self):
        for module in (catalog, meta):
            name = module.PAIR.project
            # The R27 inventories sit exactly at the auto minimum; removing one
            # case must fail even when the native and guest summaries still agree.
            baseline = os.environ.get(
                "SMALL_LAYER_DIR", ROOT.with_name("runner-checkpoints-r27")
            )
            path = Path(baseline) / name / "live"
            if not path.is_dir():
                self.skipTest(
                    "private R27 minimum-inventory negative fixture not supplied"
                )
            guest = (path / "guest.log").read_text()
            native = (path / "native.log").read_bytes().decode()
            count = int(re.search(r"^running ([1-9]\d*) tests$", guest, re.M)[1])
            case = re.search(r"^test (\S+) \.\.\. ok$", guest, re.M)[1]
            for ignore in (False, True):

                def reduce(text):
                    row = f"test {case} ... ok"
                    if ignore:
                        text = text.replace(row, f"test {case} ... ignored", 1)
                    else:
                        text = re.sub(
                            r"^.*" + re.escape(row) + r"$\n",
                            "",
                            text,
                            count=1,
                            flags=re.M,
                        )
                        text = text.replace(
                            f"running {count} tests", f"running {count - 1} tests", 1
                        )
                    return text.replace(
                        f"{count} passed; 0 failed; 0 ignored;",
                        f"{count - 1} passed; 0 failed; {int(ignore)} ignored;",
                        1,
                    )

                # Both sides still agree and have valid libtest summaries. The policy,
                # rather than a missing marker or the shadow receipt, must reject them.
                with self.assertRaisesRegex(
                    ValueError, "unexpected ignored|incomplete auto inventory"
                ):
                    module.verify_logs(
                        reduce(native), "", reduce(guest), {}, auto_sha=SHA
                    )
