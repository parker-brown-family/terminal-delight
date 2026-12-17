#!/usr/bin/env python3
"""Hotiron's door, through a real window, a real Quickshell and a stand-in agent.

    scripts/reader-door-check.py --bin app/target/debug/terminal-delight --icd LVP_ICD.json --out DIR

Nothing opens on the desktop and nothing of yours is read: the window draws on
an Xvfb of its own with software Vulkan, and HOME, every XDG directory and the
session are under DIR.

The unit tests hold the rules. What they cannot reach is whether the window
really knows Hotiron from anybody else, so this runs the real
/usr/bin/quickshell as the desktop shell, at the real path, with a stand-in for
Hotiron's plugin in it. The path belongs to root, so the stand-in is bound
over it in a private mount namespace (bubblewrap).

Exit 0: every step held. 1: one did not. 2: something this needs is missing."""
import argparse, json, os, shutil, signal, socket, subprocess as sp, sys, time
from pathlib import Path

SHELL_DIR = "/usr/share/omarchy/shell"
CONV, SLUG_SAFE = "0f0f0f0f-1111-4222-8333-444444444444", lambda p: "".join(c if c.isalnum() else "-" for c in p)

# The stand-in for Hotiron's plugin: it starts one process and says yes for
# that one. `menu` is Omarchy's own habit of running what it is handed.
SHELL_QML = """
import QtQuick
import Quickshell
import Quickshell.Io
ShellRoot {
  Process { id: desk; running: true; command: ["python3", "-I", "%(caller)s", "%(out)s/reader"] }
  Process { id: menu }
  IpcHandler {
    target: "hotiron"
    function started(pid: string): string { return desk.running && String(desk.processId) === pid ? "yes" : "no" }
  }
  IpcHandler {
    target: "menu"
    function run(script: string, dir: string): void { menu.command = ["python3", "-I", script, dir]; menu.running = true }
  }
}
"""

# Sends every line put in its folder to the window's control socket. Who it is
# depends only on who started it.
CALLER = """
import pathlib, socket, sys, time
box = pathlib.Path(sys.argv[1]); box.mkdir(exist_ok=True)
(box / "up").touch()
while True:
    for f in sorted(box.glob("*.ask")):
        path, line = f.read_text().split("\\n", 1)
        s = socket.socket(socket.AF_UNIX); s.settimeout(15); s.connect(path)
        s.sendall(line.encode() + b"\\n")
        got = s.makefile().readline(); s.close()
        f.unlink()
        t = f.with_suffix(".tmp"); t.write_text(got); t.rename(f.with_suffix(".said"))
    time.sleep(0.05)
"""

# Hyprland's command socket, as far as bringing a window forward goes: it
# writes down what it was asked and says ok.
HYPR = """
import pathlib, socket, sys
p = pathlib.Path(sys.argv[1]); p.parent.mkdir(parents=True)
s = socket.socket(socket.AF_UNIX); s.bind(str(p)); s.listen()
while True:
    c, _ = s.accept()
    said = c.recv(4096).decode()
    if said.startswith("dispatch"):
        open(sys.argv[2], "a").write(said + "\\n"); c.sendall(b"ok")
    c.close()
"""

# The stand-in agent: Claude Code's idle footer, bracketed paste on, what it is
# sent echoed at its prompt, and a turn that lasts while the file `busy` exists.
AGENT = """#!/usr/bin/python3 -I
import os, select, sys, time, tty
out = %(out)r
open(out + "/env", "w").write(os.environ.get("TD_PANE_ID", "") + "\\n" + os.environ.get("TD_SESSION", ""))
def draw(state, text=""):
    w = "\\x1b[2J\\x1b[H" + ("\\u273b Thinking\\u2026 (3s \\u00b7 esc to interrupt)\\r\\n" if state else "> " + text.replace("\\n", "\\r\\n") + "\\r\\n? for shortcuts\\r\\n")
    sys.stdout.write(w); sys.stdout.flush()
tty.setraw(0)
sys.stdout.write("\\x1b[?2004h")
buf, was, turn = "", None, 0
log = open(out + "/typed.bin", "ab", buffering=0)
while True:
    busy = os.path.exists(out + "/busy") or time.time() < turn
    if busy != was:
        was = busy; draw(busy, buf)
    if select.select([0], [], [], 0.1)[0]:
        b = os.read(0, 65536)
        if not b: break
        log.write(b)
        if b == b"\\r": buf = ""; turn = time.time() + 2
        else: buf += b.decode("utf-8", "replace").replace("\\x1b[200~", "").replace("\\x1b[201~", "")
        was = None
"""

ap = argparse.ArgumentParser()
ap.add_argument("--bin", required=True), ap.add_argument("--icd", required=True), ap.add_argument("--out", required=True)
ap.add_argument("--inside", action="store_true", help=argparse.SUPPRESS)
a = ap.parse_args()
out = Path(a.out).resolve()
for need in ("bwrap", "Xvfb", "xdotool", "quickshell"):
    if not shutil.which(need):
        sys.exit(print(f"{need} is not installed") or 2)

if not a.inside:
    if out.exists() and any(out.iterdir()):
        sys.exit(print(f"{out} is not empty") or 2)
    for d in ("shell", "home", "config/terminal-delight/sessions", "state", "data", "cache", "rt", "bin", "work"):
        (out / d).mkdir(parents=True, exist_ok=True)
    (out / "rt").chmod(0o700)
    (out / "caller.py").write_text(CALLER)
    (out / "hypr.py").write_text(HYPR)
    (out / "shell/shell.qml").write_text(SHELL_QML % {"caller": out / "caller.py", "out": out})
    (out / "bin/claude").write_text(AGENT % {"out": str(out)})
    (out / "bin/claude").chmod(0o755)
    sys.exit(sp.run(["bwrap", "--dev-bind", "/", "/", "--ro-bind", str(out / "shell"), SHELL_DIR, "--die-with-parent",
                     sys.executable, __file__, "--bin", a.bin, "--icd", a.icd, "--out", str(out), "--inside"]).returncode)

binary, kids, bad, started = str(Path(a.bin).resolve()), [], 0, time.time()
n = next(i for i in range(90, 400) if not os.path.exists(f"/tmp/.X11-unix/X{i}") and not os.path.exists(f"/tmp/.X{i}-lock"))
env = {"HOME": str(out / "home"), "USER": "rig", "PATH": "/usr/bin:/bin", "SHELL": "/bin/bash", "TERM": "xterm-256color",
       "LANG": "C.UTF-8", "DISPLAY": f":{n}", "XDG_SESSION_TYPE": "x11", "XDG_RUNTIME_DIR": str(out / "rt"),
       "XDG_CONFIG_HOME": str(out / "config"), "XDG_STATE_HOME": str(out / "state"), "XDG_DATA_HOME": str(out / "data"),
       "XDG_CACHE_HOME": str(out / "cache"), "TD_SESSION": "door", "HYPRLAND_INSTANCE_SIGNATURE": "rig", "VK_ICD_FILENAMES": a.icd, "VK_DRIVER_FILES": a.icd}


def start(args, name, **more):
    p = sp.Popen(args, env=env | more, cwd=out / "work", stdin=sp.DEVNULL, stdout=open(out / f"{name}.log", "ab"), stderr=sp.STDOUT, start_new_session=True)
    kids.append(p)
    return p


def until(what, f, most=60):
    end = time.time() + most
    while time.time() < end:
        got = f()
        if got:
            return got
        time.sleep(0.1)
    raise SystemExit(f"gave up waiting for {what}; the logs are in {out}")


def check(what, held, saw=""):
    global bad
    bad += not held
    print(f"{time.time() - started:5.0f}s  {'ok  ' if held else 'FAIL'}  {what}" + (f"\n             saw: {saw}" if saw and not held else ""), flush=True)


def window(reader_on):
    """The saved session is how the switch is set here. A person presses it."""
    f = out / "config/terminal-delight/sessions/door.toml"
    if not f.exists():
        f.write_text('active = 0\nwarp = 0.0\n\n[mcp]\nenabled = false\n\n[[tabs]]\n\n[tabs.node.Leaf]\n'
                     f'cwd = "{out}/work"\n\n[[tabs]]\n\n[tabs.node.Leaf]\n'
                     f'cwd = "{out}/work"\nresume = "{out}/bin/claude --resume {CONV}"\n')
    text = f.read_text().replace("reader = true\n", "")
    f.write_text(text.replace("[mcp]\n", "[mcp]\nreader = true\n") if reader_on else text)
    w = start([binary], "window")
    x = lambda *c: sp.run(["xdotool", *c], env=env, capture_output=True, text=True).stdout.split()
    wid = until("the window", lambda: x("search", "--onlyvisible", "--name", "terminal-delight"), 90)[0]
    for wide in ("1199", "1200"):  # Xvfb has no window manager, and gpui draws once it is sized
        x("windowsize", "--sync", wid, wide, "700")
    x("windowfocus", "--sync", wid)
    sock = out / f"rt/terminal-delight/ctl-{w.pid}.sock"
    until("the control socket", sock.exists)
    return w, wid, str(sock), x


def ask(box, sock, verb="deliver", **d):
    """As the contract says: a window that did not answer in time is asked again."""
    for _ in range(5):
        said = ask_once(box, sock, verb, **d)
        if "in time" not in said.get("why", ""):
            break
    return said


def ask_once(box, sock, verb="deliver", **d):
    global asked
    asked += 1
    f = out / box / f"{asked}.ask"
    t = f.with_suffix(".new")
    t.write_text(f"{sock}\n{verb} {json.dumps(d)}")
    t.rename(f)
    at = time.time()
    said = json.loads(until("an answer", lambda: f.with_suffix(".said").exists() and f.with_suffix(".said").read_text(), 20))
    took.append(round(time.time() - at, 1))
    return said


def direct(sock, verb="deliver", **d):
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock)
    s.sendall(f"{verb} {json.dumps(d)}\n".encode())
    return json.loads(s.makefile().readline())


asked, took, words = 0, [], "Yes to the second layout.\nThe first is too wide."
typed = lambda: (out / "typed.bin").read_bytes() if (out / "typed.bin").exists() else b""
try:
    project = out / "home/.claude/projects" / SLUG_SAFE(str(out / "work"))
    project.mkdir(parents=True)
    (project / f"{CONV}.jsonl").write_text(json.dumps({"type": "user", "sessionId": CONV, "cwd": str(out / "work"), "timestamp": "2026-01-01T00:00:00Z", "message": {"role": "user", "content": "make the page"}}) + "\n")
    start(["Xvfb", f":{n}", "-screen", "0", "1280x800x24", "-nolisten", "tcp"], "xvfb")
    until("the display", lambda: os.path.exists(f"/tmp/.X11-unix/X{n}"))
    shell = start(["/usr/bin/quickshell", "-n", "-p", SHELL_DIR], "shell", QT_QPA_PLATFORM="offscreen")
    until("the stand-in reader", (out / "reader/up").exists)

    w, wid, sock, x = window(False)
    pane, session = until("the agent", lambda: (out / "env").exists() and (out / "env").read_text().split("\n"), 60)
    note = {"window": session, "pane": int(pane), "agent": CONV, "text": words}
    got = ask("reader", sock, key="k0", **note)
    check("the switch is off: refused", got.get("code") == "reader_off", got)
    w.terminate(), w.wait(20)

    w, wid, sock, x = window(True)
    time.sleep(4)
    got = direct(sock, key="k1", **note)
    check("a program of the same user, as an agent is: refused", got.get("code") == "not_the_reader", got)
    sp.run(["/usr/bin/quickshell", "ipc", "--pid", str(shell.pid), "call", "menu", "run", str(out / "caller.py"), str(out / "menu")], env=env, check=True, capture_output=True)
    until("the menu's caller", (out / "menu/up").exists)
    got = ask("menu", sock, key="k2", **note)
    check("a program an agent had the shell start: refused", got.get("code") == "not_the_reader", got)
    got = ask("reader", sock, key="k3", **note | {"window": "another"})
    check("the wrong session: refused", got.get("code") == "wrong_window", got)
    got = ask("reader", sock, key="k4", **note | {"agent": "another-conversation"})
    check("the pane holds another conversation: refused", got.get("code") == "other_conversation", got)
    got = ask("reader", sock, key="k5", **note | {"agent": "another-conversation", "pane": 9999})
    check("the pane is gone: refused", got.get("code") == "gone", got)
    go = {"window": session, "agent": CONV}
    got = direct(sock, "show-agent", **go)
    check("going to the agent, asked by an agent: refused", got.get("code") == "not_the_reader", got)
    got = ask("reader", sock, "show-agent", **go | {"agent": "another-conversation"})
    check("going to an agent in no pane: refused", got.get("code") == "gone", got)
    x("key", "--window", wid, "z")
    time.sleep(1)
    check("another tab is in front: a key does not reach the agent", typed() == b"", typed())
    check("no refused request moved a window", not (out / "hypr.log").exists())
    start(["python3", "-I", str(out / "hypr.py"), str(out / "rt/hypr/rig/.socket.sock"), str(out / "hypr.log")], "hypr")
    until("the stand-in compositor", (out / "rt/hypr/rig/.socket.sock").exists)
    got = ask("reader", sock, "show-agent", **go)
    check("going to the agent: shown, and the window raised", got == {"state": "shown", "raised": True}, got)
    raised = (out / "hypr.log").read_text() if (out / "hypr.log").exists() else ""
    check("the compositor was asked for this window and no other", raised == f'dispatch hl.dsp.focus({{window="pid:{w.pid}"}})\n', raised)
    check("nothing was typed by any of those", typed() == b"", typed())

    (out / "busy").touch()
    time.sleep(2)
    got = ask("reader", sock, key="real", **note)
    check("the agent is working: waiting", got.get("state") == "waiting", got)
    time.sleep(12)
    got = ask("reader", sock, key="real", **note)
    check("twelve seconds later, still waiting and nothing typed", got.get("state") == "waiting" and typed() == b"", (got, typed()))
    # A person's key, through the window: pressed while the agent is still working. It
    # reaches the agent because show-agent brought its tab to the front.
    x("key", "--window", wid, "h")
    until("the person's key to reach the agent", lambda: typed() == b"h", 10)
    (out / "busy").unlink()
    time.sleep(12)
    got = ask("reader", sock, key="real", **note)
    check("at rest, but a person is typing: waiting", got.get("state") == "waiting" and "typed in by its person" in got.get("why", "") and typed() == b"h", (got, typed()))
    until("the paste", lambda: b"\x1b[201~\r" in typed(), 90)
    got = until("delivered", lambda: (g := ask("reader", sock, key="real", **note)).get("state") != "waiting" and g, 30)
    check("a minute after the last key, delivered", got == {"state": "delivered"}, got)
    sent = typed().decode()
    body = sent.removeprefix("h\x1b[200~").removesuffix("\x1b[201~\r")
    check("one paste and one Enter", sent.startswith("h\x1b[200~[") and sent.endswith("\x1b[201~\r") and sent.count("\r") == 1, sent)
    check("the person's words, under a line that says whose they are", body.endswith("]\n\n" + words) and "from Hotiron" in body.split("\n")[0], body)
    time.sleep(8)
    got = ask("reader", sock, key="real", **note)
    check("the same key again types nothing", got == {"state": "delivered"} and typed().decode() == sent, got)
    # A picture of the switch, as a person finds it: the gear, then a search.
    x("mousemove", "990", "722"), x("click", "1")
    time.sleep(2)
    x("type", "--delay", "60", "hotiron")
    time.sleep(2)
    sp.run(["import", "-display", f":{n}", "-window", "root", str(out / "settings.png")], env=env, capture_output=True)
    record = out / "typed.txt"
    record.write_text(sent.replace("\x1b", "<ESC>").replace("\r", "<ENTER>"))
    print(f"\nSeconds to each answer: {took}")
    print(f"What the agent received is in {record}")
finally:
    for p in reversed(kids):
        if p.poll() is None:
            p.terminate()
            try:
                p.wait(10)
            except sp.TimeoutExpired:
                p.kill()
    # The session host outlives its window by design, and the panes are its.
    for d in Path("/proc").iterdir():
        if d.name.isdigit() and int(d.name) != os.getpid():
            try:
                if f"XDG_RUNTIME_DIR={out}/rt".encode() in (d / "environ").read_bytes().split(b"\0"):
                    os.kill(int(d.name), signal.SIGKILL)
            except (OSError, ValueError):
                pass
sys.exit(1 if bad else 0)
