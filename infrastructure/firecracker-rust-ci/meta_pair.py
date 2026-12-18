"""Observe two completed Meta runs; never enqueue work or publish provider logs."""

import sys

import small_suite
from catalog_pair import Pair, run_cli

REPO = "terraphim/meta-skill"
REVISION = "5df7fa2afa5a3f370306b13a39989ac1f032a87c"
REF = "refs/heads/task/meta-fc-shadow"
LABEL = "terraphim-meta-shadow"
STEP = "python3 -B -s small_trial.py meta"
SHADOW_NAME = "Verify pinned source and run offline Meta CI"
NAMES = tuple("Run " + command for command in small_suite.STEPS["meta"])


PAIR = Pair(
    "meta",
    REPO,
    REVISION,
    REF,
    STEP,
    LABEL,
    SHADOW_NAME,
    NAMES,
    28,
    "f31eb0470aaa998e9bc8bfb971f4837c0d503aa0f40ea9232b68952b4f448aa9",
)
assignment, verify_logs, shadow_result, observe = (
    PAIR.assignment,
    PAIR.verify_logs,
    PAIR.shadow_result,
    PAIR.observe,
)


def main():
    return run_cli(PAIR, __doc__)


if __name__ == "__main__":
    sys.exit(main())
