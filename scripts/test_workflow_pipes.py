#!/usr/bin/env python3
"""No workflow step may hide a failure behind a pipe.

GitHub runs a step with `bash -e` and no pipefail unless the step says
`shell: bash`, so `check | tee log` succeeds whatever the check said. Every step
that ends a pipe in tee, tail, head or cat has to set pipefail. Pipes inside
`$( )` are left alone: their output is what the step goes on to test.
"""

import re
import unittest
from pathlib import Path

WORKFLOWS = Path(__file__).resolve().parent.parent / ".github" / "workflows"
SWALLOWS = re.compile(r"\|\s*(tee|tail|head|cat)\b")


def steps(text: str):
    """Each `run:` body with the line it starts on and its step's own text."""
    for step in re.split(r"(?m)^(?=      - )", text)[1:]:
        run = re.search(r"(?m)^        run: ?(.*(?:\n(?:          .*)?(?=\n|$))*)", step)
        if run:
            yield step, run.group(1)


def hidden(text: str) -> list[str]:
    found = []
    for step, body in steps(text):
        if "pipefail" in body or re.search(r"(?m)^        shell: bash$", step):
            continue
        for line in body.splitlines():
            inside = "$(" in line or line.rstrip().endswith(")")
            if SWALLOWS.search(line) and not inside and not line.lstrip().startswith("#"):
                found.append(line.strip())
    return found


class Pipes(unittest.TestCase):
    def test_no_step_hides_a_failure(self):
        files = sorted(WORKFLOWS.glob("*.yml"))
        self.assertTrue(files)
        for path in files:
            with self.subTest(path.name):
                self.assertEqual(hidden(path.read_text()), [])

    def test_the_reader_sees_one(self):
        one = "    steps:\n      - name: x\n        run: check | tee log\n"
        block = "    steps:\n      - name: x\n        run: |\n          a\n\n          check 2>&1 | tail -4\n"
        safe = block.replace("          a\n", "          set -o pipefail\n")
        self.assertEqual(hidden(one), ["check | tee log"])
        self.assertEqual(hidden(block), ["check 2>&1 | tail -4"])
        self.assertEqual(hidden(safe), [])


if __name__ == "__main__":
    unittest.main()
