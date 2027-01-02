"""Random accounts through the Grok and Claude collectors, each with an answer
that is known before the collector sees it. Run by usage.rs, which passes the
Claude collector, the Grok collector, an empty folder and a count.

What must always hold:
1. A limit's percentage is one the vendor gave. The only zero nobody sent is a
   period still running whose percentage was left out, on an account whose usage
   is not counted somewhere else.
2. Claude's weekly limit is the `seven_day` bucket or it is absent.
3. Grok's prompts are the ones a person typed: not its messages, not a
   subagent's turns, and not a fork's copy of its source's.
"""
import io
import json
import pathlib
import random
import runpy
import sys
import urllib.request
from datetime import datetime, timedelta, timezone

claude = runpy.run_path(sys.argv[1])
grok = runpy.run_path(sys.argv[2])
home = pathlib.Path(sys.argv[3])
count = int(sys.argv[4])
rng = random.Random(1657)
NOW = datetime.now(timezone.utc)
seen = {}


def tally(name):
  seen[name] = seen.get(name, 0) + 1


def check(ok, said, case):
  if not ok:
    sys.exit(f"{said}\n{json.dumps(case, default=str)[:1500]}")


def money(n):
  # xAI writes an amount bare or wrapped, and leaves a zero out of the wrapper.
  return rng.choice([n, {"val": n} if n else {}, {"val": n}])


def grok_limits():
  unified = rng.choice([True, False, None])
  week = rng.random() < 0.6
  over = rng.random() < 0.2
  end = NOW + timedelta(hours=rng.randint(1, 600) * (-1 if over else 1))
  used = rng.choice([None, None, 0, rng.uniform(0, 130)])
  config = {"currentPeriod": {"type": "USAGE_PERIOD_TYPE_" + ("WEEKLY" if week else "MONTHLY"), "end": end.isoformat()}}
  if unified is not None:
    config["isUnifiedBillingUser"] = unified
  if used is not None:
    config["creditUsagePercent"] = used
  quota = rng.choice([0, None, rng.randint(1, 9000)])
  spent = rng.choice([None, 0, rng.randint(0, 9999)])
  monthly = {"billingPeriodEnd": (NOW + timedelta(days=9)).isoformat()}
  if quota is not None:
    monthly["monthlyLimit"] = money(quota)
  if spent is not None:
    monthly["used"] = money(spent)
  refused = rng.random() < 0.15
  asked = []

  def ask(url):
    asked.append(url)
    if url.endswith("format=credits"):
      return {"config": config}
    if refused:
      raise OSError("no answer")
    return {"config": monthly}

  try:
    got = grok["account_limits_from"](ask)
  except Exception:
    got = []
  case = {"credits": config, "monthly": "no answer" if refused else monthly, "got": got}

  clamp = lambda n: max(0.0, min(1.0, n))
  month = None
  if quota and spent is not None and not refused:
    month = clamp(spent / quota)
  period = "Weekly" if week else "Monthly"
  if used is not None:
    want = [(period, clamp(used / 100))]
    if unified and week and month is not None:
      want.append(("Monthly", month))
      tally("both windows")
  elif unified:
    if quota == 0 and not refused and not over:
      want = [(period, 0.0)]
      tally("unified, no quota yet")
    elif month is not None:
      want = [("Monthly", month)]
      tally("unified, monthly only")
    else:
      want = []
      tally("unified, unknown")
  else:
    want = [] if over else [(period, 0.0)]
    tally("ended and unsaid" if over else "nothing used yet")
  check([(l["label"], round(l["percent"], 9)) for l in got] == [(l, round(p, 9)) for l, p in want],
        f"Grok's limits should be {want}", case)
  check(unified or len(asked) == 1, "an account not on unified billing was asked for twice", case)


def claude_limits():
  bucket = lambda: rng.choice([None, {"utilization": rng.randint(1, 100), "resets_at": NOW.isoformat()}])
  reply = {key: bucket() for key in ("five_hour", "seven_day", "seven_day_oauth_apps") if rng.random() < 0.85}

  class Reply(io.BytesIO):
    def __enter__(self):
      return self

    def __exit__(self, *_):
      pass

  urllib.request.urlopen = lambda *_a, **_k: Reply(json.dumps(reply).encode())
  got = [l["percent"] for l in claude["probe_limits"]("made-up").get("limits", []) if "7-day" in l["label"]]
  week = reply.get("seven_day")
  want = [week["utilization"] / 100] if week else []
  tally("week known" if week else "week unknown")
  if reply.get("seven_day_oauth_apps"):
    tally("side bucket present")
  check([round(p, 9) for p in got] == [round(p, 9) for p in want], f"Claude's week should be {want}", reply)


def grok_prompts(n):
  root = home / str(n)
  clock = NOW - timedelta(days=3)
  typed = tokens = 0
  kept = []
  for s in range(rng.randint(1, 5)):
    kind = rng.choice(["own", "own", "fork", "subagent"]) if kept else "own"
    turns = list(rng.choice(kept)) if kind == "fork" else []
    for _ in range(rng.randint(0, 4)):
      clock += timedelta(seconds=rng.randint(1, 900))
      out = rng.randint(1, 500)
      turns.append({"endedAt": clock.isoformat(), "modelUsage": {"grok": {"outputTokens": out}}})
      tokens += out
      typed += kind != "subagent"
    if kind != "subagent":
      kept.append(turns)
    tally(f"{kind} session")
    folder = root / "sessions" / "project" / str(s)
    folder.mkdir(parents=True)
    summary = {"last_active_at": clock.isoformat(), "num_messages": rng.randint(0, 400)}
    if kind == "subagent":
      summary["session_kind"] = rng.choice(["subagent", "subagent_explore"])
    (folder / "summary.json").write_text(json.dumps(summary))
    (folder / "usage.json").write_text(json.dumps({"turns": turns}))
  got = grok["local_stats"](root)
  spent = sum(m["outputTokens"] for m in got["modelUsage"].values())
  check(got["totalPrompts"] == typed, f"a person typed {typed} prompts, not {got['totalPrompts']}", str(root))
  check(spent == tokens, f"Grok wrote {tokens} tokens, not {spent}", str(root))


for n in range(count):
  grok_limits()
  claude_limits()
for n in range(count // 20):
  grok_prompts(n)
print(json.dumps(seen))
