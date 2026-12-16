"""Time choice-card picks in a hidden window: single picks, then a pick and a quick pick back.
Reads the reader's own clock (`ctl doc page` timings): "pick drawn, photographed ahead" is a
picture taken before the press, drawn in the next frame."""
import json, os, subprocess, sys, time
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
ctl("doc", "hover", 3, page()["scroll_css"] + 3)
t0 = time.time()
while time.time() - t0 < 10 and page()["picks_ahead"] < 4: time.sleep(0.1)
print(f"photographed ahead: {page()['picks_ahead']} pictures in {time.time() - t0:.1f} s after the pointer arrived")
def press(k):
    c = page()["choices"][k]; return ctl("doc", "press", round(c[0] + 20), round(c[1] + 20))
def new_timings(before):
    t = page()["timings"]
    for n in range(len(before), -1, -1):
        if t[:n] == before[-n:] if n else True: return t[n:]
    return t
for k in range(3):
    n0 = len(ctl("doc", "notes")); g0 = page()["generation"]
    before = page()["timings"]; said = press(k % 2); time.sleep(1.5)
    s_ = ctl("doc", "notes"); picked = json.loads(s_[s_.find("{"):])["notes"]
    print(f"single pick {k} on card {k % 2}: {said}; notes now {picked}; brief redrawn: {page()['generation'] != g0}; last timing: {page()['timings'][-1:]}")
for k in range(3):
    before = page()["timings"]; press(0); time.sleep(float(os.environ.get("BACK", "0.08"))); press(1); time.sleep(2)
    print(f"pick and pick back {k}:", [x for x in new_timings(before) if x.startswith("pick")])
    print(f"   2 s later: picks still drawn from memory: {page()['picks_on']}, pictures kept: {page()['picks_ahead']}")
    time.sleep(1)
