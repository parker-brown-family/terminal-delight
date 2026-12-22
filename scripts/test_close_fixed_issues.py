#!/usr/bin/env python3
"""The keyword reader behind close-fixed-issues.yml.

Mutation-checked: dropping the lookbehind lets a word that only ends in a
keyword ("prefixes #3") close #3, and dropping "fixed" from the pattern misses
"Fixed #7"; each fails a case. So does never looking past the first number, and
so does taking a joined number without asking what follows it.
"""
import runpy
import unittest
from pathlib import Path

fixed_numbers = runpy.run_path(str(Path(__file__).with_name("close_fixed_issues.py")))["fixed_numbers"]


class FixedNumbersTest(unittest.TestCase):
    def test_the_keywords_github_uses_each_name_an_issue(self):
        body = "Fixes #1508\nFixes #1084, Fixes #846\ncloses #12 and Resolved: #13\nFixed #7"
        self.assertEqual(fixed_numbers(body), [1508, 1084, 846, 12, 13, 7])

    def test_one_keyword_covers_the_list_after_it(self):
        # The bodies of #1634, #1613 and #1602, which each left an issue open.
        self.assertEqual(
            fixed_numbers("Fixes #1595 (fix: a host test reads too early), #1379 (Two tests fail) and #1534 (Tests that run a script (one they wrote) are refused)."),
            [1595, 1379, 1534],
        )
        self.assertEqual(fixed_numbers("Closes #1573 (A wrapped command) and #1574 (Another)."), [1573, 1574])
        self.assertEqual(fixed_numbers('Fixes #799 "no percent, no reading" and #1571 "A prepaid balance".'), [799, 1571])
        self.assertEqual(fixed_numbers("Fixes #1, #2, and #3\nMore about #4"), [1, 2, 3])

    def test_a_number_after_the_list_is_not_on_it(self):
        # The bodies of #1603 and #1598.
        self.assertEqual(fixed_numbers('Fixes #1543 ("The Codex collector"). Touches #1402 ("drifted") without closing it'), [1543])
        self.assertEqual(fixed_numbers("Fixes #1403 (drifted), as far as it stops installs. Taken in place of #1584 (two tests)."), [1403])
        self.assertEqual(fixed_numbers("Fixes #12, #13 is still open"), [12])
        self.assertEqual(fixed_numbers("Fixes #12 and #13 stays open"), [12])
        self.assertEqual(fixed_numbers("Fixes #12 and parker-brown-family/agent-skills#13."), [12])

    def test_a_mention_is_not_a_fix(self):
        self.assertEqual(fixed_numbers("see #1491, related to #1503, after #1486"), [])
        self.assertEqual(fixed_numbers("the prefixes #3 and the unfixed #4 are words"), [])

    def test_another_repositorys_issue_is_left_alone(self):
        self.assertEqual(fixed_numbers("fixes parker-brown-family/agent-skills#84"), [])

    def test_each_number_once_and_no_body_is_no_fixes(self):
        self.assertEqual(fixed_numbers("Fixes #5. Fixes #5."), [5])
        self.assertEqual(fixed_numbers(None), [])
        self.assertEqual(fixed_numbers(""), [])


if __name__ == "__main__":
    unittest.main()
