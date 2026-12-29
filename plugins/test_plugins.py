#!/usr/bin/env python3
"""The bundled plugins, asked as Terminal Delight asks them, with stand-ins for
the programs they read. An answer nobody could give is an error, never a zero."""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


class PluginTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name)
        (self.home / "bin").mkdir()

    def program(self, name, body):
        path = self.home / "bin" / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)

    def call(self, server, tool, arguments=None):
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": tool, "arguments": arguments or {}}}
        env = {"HOME": str(self.home), "PATH": str(self.home / "bin") + ":/usr/bin:/bin",
               "LEANCTX_DIR": str(self.home)}
        out = subprocess.run([sys.executable, str(HERE / server)], input=json.dumps(request) + "\n",
                             env=env, capture_output=True, text=True, timeout=30)
        answer = json.loads(out.stdout.splitlines()[0])
        if "error" in answer:
            return answer["error"]["message"]
        return json.loads(answer["result"]["content"][0]["text"])

    def savings(self):
        return self.call("leanctx-mcp/leanctx-mcp", "savings")

    def test_savings_are_what_lean_ctx_says(self):
        self.program("lean-ctx", """echo '{"summary": {"tokens_saved": 2000000, "gain_rate_pct": 81.84, "score": {"total": 72}}}'""")
        (self.home / "cost_attribution.json").write_text(json.dumps(
            {"agents": {"a": {"agent_type": "claude-code", "total_calls": 4, "tools_used": {"ctx_read": 3}, "last_seen": "2"},
                        "b": {"agent_type": "codex", "total_calls": 1, "tools_used": {"ctx_read": 1}, "last_seen": "1"}}}))
        got = self.savings()
        self.assertEqual((got["tokens_saved"], got["gain_pct"], got["usd"], got["level"]), (2000000, 81.8, 10.0, "Lv4 Guardian"))
        self.assertEqual([(a["id"], a["saved_est"]) for a in got["agents"]], [("a", 1500000), ("b", 500000)])

    def test_nothing_saved_yet_is_an_answer(self):
        self.program("lean-ctx", """echo '{"summary": {"tokens_saved": 0}}'""")
        self.assertEqual(self.savings()["tokens_saved"], 0)

    def test_no_answer_is_never_nothing_saved(self):
        # The agents are known either way, so the card used to open on a zero.
        (self.home / "cost_attribution.json").write_text('{"agents": {"a": {"tools_used": {"ctx_read": 3}}}}')
        self.program("lean-ctx", "echo 'database is locked' >&2; exit 1")
        self.assertEqual(self.savings(), "`lean-ctx gain --json` gave no total (exit 1): database is locked")
        self.program("lean-ctx", "echo '{\"summary\": {}}'")
        self.assertIn("gave no total (exit 0)", self.savings())
        (self.home / "bin" / "lean-ctx").unlink()
        self.assertEqual(self.savings(), "lean-ctx is not on PATH")

    def test_pulling_tiles_says_when_the_desktop_did_not_answer(self):
        self.program("hyprctl", "exit 1")
        got = self.call("td-send/td-send-mcp", "pull_workspace")
        self.assertFalse(got["ok"])
        self.assertIn("did not answer", got["error"])

    def test_pulling_tiles_sends_this_workspaces_terminals_only(self):
        clients = [{"address": "0x1", "class": "foot", "workspace": {"id": 3}},
                   {"address": "0x2", "class": "foot", "workspace": {"id": 4}},
                   {"address": "0x3", "class": "firefox", "workspace": {"id": 3}},
                   {"address": "0x4", "class": "terminal-delight", "workspace": {"id": 3}}]
        self.program("hyprctl", "case \"$2\" in activeworkspace) echo '{\"id\": 3}' ;; *) echo '%s' ;; esac" % json.dumps(clients))
        self.program("td-send", 'echo "$2" >> "$HOME/sent"')
        got = self.call("td-send/td-send-mcp", "pull_workspace")
        self.assertEqual((got["ok"], got["eligible"], got["sent"]), (True, 1, 1))
        self.assertEqual((self.home / "sent").read_text(), "0x1\n")

    def test_td_send_is_found_beside_its_plugin_in_a_checkout(self):
        self.program("hyprctl", "case \"$2\" in activeworkspace) echo '{\"id\": 3}' ;; *) echo '[]' ;; esac")
        self.assertEqual(self.call("td-send/td-send-mcp", "pull_workspace")["ok"], True)


if __name__ == "__main__":
    unittest.main()
