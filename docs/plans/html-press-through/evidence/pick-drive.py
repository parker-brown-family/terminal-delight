"""Time a choice-card pick in a hidden window: until the pick is drawn, and until the brief drawn again from the saved file is in."""
import json, subprocess, sys, time
TD, WIN, FILE = sys.argv[1], sys.argv[2], sys.argv[3]
def ctl(*a):
    return subprocess.run([TD, "ctl", "--pid", WIN, *map(str, a)], capture_output=True, text=True, timeout=20).stdout.split("\t", 1)[-1].strip()
def page():
    s = ctl("doc", "page"); i = s.find("{"); return json.loads(s[i:]) if i >= 0 else None
print(ctl("doc", "here", FILE))
for _ in range(60):
    p = page()
    if p and p["fetching"] == 0 and p["choices"]: break
    time.sleep(0.5)
c = p["choices"][0]
ctl("doc", "scroll", round(c[1] - 60 - p["scroll_css"])); time.sleep(1)
ctl("doc", "hover", 3, page()["scroll_css"] + 3); time.sleep(4)  # the pointer arrives; the page opens ahead
for k in range(6):
    p = page(); c = p["choices"][k % 2]
    ctl("doc", "scroll", round(c[1] - 60 - p["scroll_css"])); time.sleep(0.6)
    ctl("doc", "hover", 3, page()["scroll_css"] + 3); time.sleep(0.3)
    p = page(); c = p["choices"][k % 2]; g0 = p["generation"]
    t0 = time.time(); said = ctl("doc", "press", round(c[0] + 20), round(c[1] + 20))
    drawn = redrawn = None
    while time.time() - t0 < 6:
        q = page()
        if drawn is None and q["pick_drawn"]: drawn = (time.time() - t0) * 1000
        if q["generation"] != g0 and q["fetching"] == 0: redrawn = (time.time() - t0) * 1000; break
        time.sleep(0.01)
    tim = q["timings"][-1:]
    print(f"pick {k}: {said} · picture seen at {drawn and round(drawn)} ms (reader says {tim}) · redrawn brief in at {redrawn and round(redrawn)} ms")
    print("   at", [round(v) for v in c], "of", [[round(v) for v in x] for x in p["choices"]], "scroll", p["scroll_css"], "view_h", p["view_h_css"])
    print("   timings:", q["timings"][-3:])
    time.sleep(float(__import__("os").environ.get("GAP", "2.5")))
