"""Allow additional passing cases without losing any pinned R27 coverage."""

import hashlib
import json

from kg_base import require
import small_layer
import small_suite as suite


def check(project, text, native):
    require(project in small_layer.PINS, "unknown small project")
    reference, native_tail = suite._native(
        project, native, small_layer.PINS[project]["native"]
    )
    guest, guest_tail = suite._guest(project, text)
    expected = suite.inventory(reference, True)
    actual = suite.inventory(guest, False)
    for target, cases in expected.items():
        require(
            target in actual and cases.items() <= actual[target].items(),
            "missing or changed R27 target-qualified case",
        )
    require(
        all(
            (target in expected or cases)
            and all(outcome == "ok" for outcome in cases.values())
            for target, cases in actual.items()
        ),
        "only additional passing tests are allowed",
    )
    if project == "catalog":
        suite._doc(native_tail)
        suite._doc(guest_tail)
    else:
        score = suite._eval(native_tail)
        suite._passing_reference(score)
        require(
            json.dumps(score, sort_keys=True)
            == json.dumps(suite._eval(guest_tail), sort_keys=True),
            "golden eval results differ",
        )
    # Same canonical target/case/outcome framing as small_suite.compare.
    rows = [(target, sorted(cases.items())) for target, cases in sorted(actual.items())]
    return dict(
        tests=sum(len(cases) for cases in actual.values()),
        ignored=0,
        digest=hashlib.sha256(
            json.dumps(rows, separators=(",", ":")).encode()
        ).hexdigest(),
    )
