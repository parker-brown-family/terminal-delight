"""Drive presses and hovers in a hidden window and print what the reader timed."""
import json, subprocess, sys, time
TD, WIN = sys.argv[1], sys.argv[2]
R = "/home/parker/Work/reports"

def ctl(*a):
    out = subprocess.run([TD, "ctl", "--pid", WIN, *map(str, a)], capture_output=True, text=True, timeout=20).stdout
    return out.split("\t", 1)[-1].strip()

def page():
    s = ctl("doc", "page")
    i = s.find("{")
    return json.loads(s[i:]) if i >= 0 else None

def settled(timeout=30):
    t0, last = time.time(), None
    while time.time() - t0 < timeout:
        p = page()
        if p and p["fetching"] == 0 and not p["handing"]:
            key = (p["generation"], p["height_css"])
            if key == last:
                return p
            last = key
        time.sleep(0.4)
    return page()

def into_view(p, y):
    """Scroll so page y sits a third of the way down the view."""
    dy = y - (p["scroll_css"] + p["view_h_css"] / 3)
    ctl("doc", "scroll", round(dy))
    time.sleep(0.3)
    return settled()

def wait_timing(n_before, want, timeout=15):
    t0 = time.time()
    while time.time() - t0 < timeout:
        p = page()
        new = p["timings"][n_before:] if p else []
        if any(w in t for t in new for w in want):
            return new
        time.sleep(0.02)
    return ["timed out"]

results = {"press": [], "hover_cold": [], "hover_ahead": []}

# Presses: expandable sections in the terminal-state brief.
print(ctl("doc", "here", f"{R}/2026-10-17-terminal-state.html"))
p = settled()
print(f"terminal-state: {len(p['controls'])} controls, height {p['height_css']:.0f}")
# A hand is over the page before it presses: the pointer arrives first.
ctl("doc", "hover", 3, p["scroll_css"] + 3)
time.sleep(3)
for k in range(4):
    p = settled()
    c = p["controls"][min(k, len(p["controls"]) - 1)]
    p = into_view(p, c[1])
    c = p["controls"][min(k, len(p["controls"]) - 1)]
    n = len(p["timings"])
    print(" ", ctl("doc", "press", c[0] + 4, c[1] + c[3] / 2))
    got = wait_timing(n, ["first band", "changed nothing"])
    results["press"].append(got)
    print("   press", k, got)
    time.sleep(1.0)

# Hovers: name marks in the Halo takeover plan.
print(ctl("doc", "here", f"{R}/halo/2026-12-09-halo-takeover-plan.html"))
p = settled()
print(f"takeover plan: {len(p['hovers'])} hover marks, height {p['height_css']:.0f}")
ctl("doc", "hover", 3, p["scroll_css"] + 3)
time.sleep(3)
marks = [m for m in p["hovers"]]
target = next(m for m in marks if m[1] > p["view_h_css"] * 0.6)
p = into_view(p, target[1])
visible = [m for m in p["hovers"] if p["scroll_css"] + 10 < m[1] < p["scroll_css"] + p["view_h_css"] - 30]
n = len(p["timings"])
first = visible[0]
print(" ", ctl("doc", "hover", first[0] + min(4, first[2] / 2), first[1] + first[3] / 2))
got = wait_timing(n, ["hover card"])
results["hover_cold"].append(got)
print("   cold hover", got)
ctl("doc", "hover", 3, p["scroll_css"] + 3)  # off every mark
time.sleep(8)  # the reader photographs the cards ahead of the pointer
p = page()
print(f"   cards photographed ahead after 8 s: {p['cards']}")
for m in visible[1:6]:
    n = len(page()["timings"])
    ctl("doc", "hover", m[0] + min(4, m[2] / 2), m[1] + m[3] / 2)
    got = wait_timing(n, ["hover card"], timeout=5)
    results["hover_ahead"].append(got)
    print("   hover", got)
    ctl("doc", "hover", 3, p["scroll_css"] + 3)
    time.sleep(0.3)
print(json.dumps(results))
