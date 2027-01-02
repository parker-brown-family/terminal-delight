------------------------------ MODULE Restart ------------------------------
(***************************************************************************)
(* A session coming back: a host that numbers its terminals from 1, a      *)
(* window that restores the saved tabs one at a time, the two files that   *)
(* name terminals by number, and a crash of either process at any step.    *)
(*                                                                         *)
(* Three tabs. Tabs 1 and 2 each hold an agent, whose conversation has the *)
(* tab's own number; tab 3 is a plain shell, which has none (0). Either    *)
(* agent can be asleep.                                                    *)
(*                                                                         *)
(* Code: app/src/main.rs  plan_attach, plan_restore, build_node_attached,  *)
(*       build_node, make_pane_host_typing, build_attached, wake_sleeper;  *)
(*       app/src/host.rs  spawn_pane_on, persist_layout;                   *)
(*       app/src/agentrest_io.rs  Store.                                   *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Fixed,      \* FALSE: the code before this model. TRUE: the code after it.
    Gens,       \* how many hosts may ever run
    Nums,       \* how many terminals one host may start
    Faults,     \* how many answers may be refused or lost
    Older       \* whether the two files may turn out to be an older build's

Tabs == 1..3
Agents == 1..2
Conv(t) == IF t \in Agents THEN t ELSE 0
N == 1..Nums

VARIABLES
    gen,        \* the host that is running, 0 for none
    gens,       \* hosts started so far
    last,       \* the last number this host gave out; it never gives one twice
    pane,       \* number -> [own, ag, run, said]: the tab it was started for
                \* (0: no such terminal), the agent in it, whether that agent
                \* runs, and the conversation the host would say it has
    disk,       \* the session file: [mark, num, conv, closed]
    rest,       \* the sleeps: [mark, at, loose]
    win,        \* the window: [st, gen, kind, num, sl, plan]
    own,        \* agents running in the window's own terminals
    asleep,     \* agents that were put to sleep and not woken by a person
    shut,       \* the person closed tab 3
    faults,
    harm        \* ghost: what went wrong that no state shows afterwards

vars == <<gen, gens, last, pane, disk, rest, win, own, asleep, shut, faults, harm>>

NoPane == [own |-> 0, ag |-> 0, run |-> FALSE, said |-> 0]
NoPanes == [n \in N |-> NoPane]
NoWin == [st |-> 0, gen |-> 0, kind |-> [t \in Tabs |-> "-"],
          num |-> [t \in Tabs |-> 0], sl |-> [t \in Tabs |-> 0],
          plan |-> [t \in Tabs |-> [act |-> "-", n |-> 0]]]
\* win.st: 0 none; 1..3 building that tab; 4 the sleeps are to be written;
\* 5 the layout is to be written; 6 up.
Up == 6

Live(n) == n \in N /\ pane[n].own /= 0
Least(S) == CHOOSE x \in S : \A y \in S : x <= y
Free == {n \in N : n = last + 1}
\* After a step that may have started a terminal.
Given == IF \E n \in Free : pane'[n].own /= 0 THEN last + 1 ELSE last

\* A running session whose numbers are not in tab order, with any of its
\* agents asleep: its shell stayed, and the sleep is filed by its number.
Start == <<2, 3, 1>>
Init ==
    /\ asleep \in SUBSET Agents
    /\ gen = 1 /\ gens = 1 /\ last = 3
    /\ pane = [n \in N |->
         IF n > 3 THEN NoPane
         ELSE LET t == CHOOSE x \in Tabs : Start[x] = n
              IN [own |-> t, ag |-> Conv(t),
                  run |-> t \in Agents \ asleep, said |-> Conv(t)]]
    /\ disk = [mark |-> 1, num |-> [t \in Tabs |-> Start[t]],
               conv |-> [t \in Tabs |-> Conv(t)], closed |-> 0]
    /\ rest = [mark |-> 1, loose |-> {},
               at |-> [n \in N |-> IF \E a \in asleep : Start[a] = n
                                   THEN CHOOSE a \in asleep : Start[a] = n ELSE 0]]
    /\ win = [NoWin EXCEPT !.st = Up, !.gen = 1,
                !.kind = [t \in Tabs |-> "host"],
                !.num = [t \in Tabs |-> Start[t]],
                !.sl = [t \in Tabs |-> IF t \in asleep THEN t ELSE 0]]
    /\ own = {} /\ shut = FALSE /\ faults = Faults /\ harm = {}

Shown == {t \in Tabs : ~(t = 3 /\ shut)}

(* --- the plan: which terminal each saved tab gets ------------------------ *)

\* Before: a live terminal with the saved number is the tab's. After: only
\* when the file was written against this same host.
ByNumber(t, taken) ==
    /\ Live(disk.num[t]) /\ disk.num[t] \notin taken
    /\ Fixed => disk.mark = gen

\* Failing that, the terminal that holds the tab's conversation. After: one
\* that holds its agent asleep counts, when the sleeps are this host's.
ByWork(t, taken) ==
    IF disk.conv[t] = 0 THEN {}
    ELSE {n \in N \ taken : Live(n) /\
            \/ pane[n].said = disk.conv[t]
            \/ Fixed /\ rest.mark = gen /\ rest.at[n] = disk.conv[t]}

Pick(t, taken) ==
    IF ByNumber(t, taken) THEN disk.num[t]
    ELSE IF ByWork(t, taken) /= {} THEN Least(ByWork(t, taken)) ELSE 0

\* Store::sleep_of: by number if that is its conversation's, else by
\* conversation. After: a number counts only in the file's own numbering.
SleepOf(t) ==
    LET n == disk.num[t]
        c == disk.conv[t]
    IN IF n /= 0 /\ rest.at[n] /= 0 /\ c \in {0, rest.at[n]}
          /\ (Fixed => rest.mark = disk.mark)
       THEN rest.at[n]
       ELSE IF c /= 0 /\ (c \in rest.loose \/ \E m \in N : rest.at[m] = c)
            THEN c ELSE 0

Plan ==
    LET b1 == Pick(1, {})
        b2 == Pick(2, {b1})
        b3 == IF shut THEN 0 ELSE Pick(3, {b1, b2})
        b == <<b1, b2, b3>>
        spoken(t) == disk.conv[t] /= 0
                     /\ \E u \in 1..(t - 1) : disk.conv[u] = disk.conv[t]
    IN [t \in Tabs |->
          IF b[t] /= 0 THEN [act |-> "bind", n |-> b[t]]
          ELSE IF spoken(t) THEN [act |-> "shell", n |-> 0]
          ELSE IF SleepOf(t) /= 0 THEN [act |-> "asleep", n |-> SleepOf(t)]
          ELSE [act |-> "start", n |-> disk.conv[t]]]

\* A terminal nobody's tab claims is given a tab, unless the file says the
\* person closed it: then it is ended. After: a closed number from another
\* host closes nothing.
Buried(p) ==
    IF /\ Live(disk.closed)
       /\ \A t \in Tabs : ~(p[t].act = "bind" /\ p[t].n = disk.closed)
       /\ (Fixed => disk.mark = gen)
    THEN {disk.closed} ELSE {}

Opens(g, held) ==
    /\ win' = [NoWin EXCEPT !.st = 1, !.gen = g, !.plan = Plan]
    /\ pane' = [n \in N |-> IF n \in Buried(Plan) THEN NoPane ELSE held[n]]
    /\ harm' = harm \cup {"killed" : n \in {m \in Buried(Plan) : pane[m].own /= 3}}

OpenOnHost ==
    /\ win.st = 0 /\ gen /= 0
    /\ Opens(gen, pane)
    /\ UNCHANGED <<gen, gens, last, disk, rest, own, asleep, shut, faults>>

HostStarts ==
    /\ win.st = 0 /\ gen = 0 /\ gens < Gens
    /\ gen' = gens + 1 /\ gens' = gens + 1 /\ last' = 0
    /\ UNCHANGED <<pane, disk, rest, win, own, asleep, shut, faults, harm>>

\* No host, and none can be started: the window runs everything itself. It
\* writes its own files, which then name no terminal.
OpenAlone ==
    /\ win.st = 0 /\ gen = 0
    /\ LET sl == [t \in Tabs |-> IF Fixed /\ t \in Shown THEN SleepOf(t) ELSE 0]
           runs == {disk.conv[t] : t \in {u \in Shown : sl[u] = 0}} \ {0}
       IN /\ own' = runs
          /\ harm' = harm \cup {"woken" : a \in runs \cap asleep}
          /\ win' = [NoWin EXCEPT !.st = Up, !.sl = sl,
                       !.kind = [t \in Tabs |-> IF t \in Shown THEN "own" ELSE "-"]]
          /\ disk' = [disk EXCEPT !.mark = 0, !.num = [t \in Tabs |-> 0], !.closed = 0]
          /\ rest' = IF Fixed
                     THEN [mark |-> 0, at |-> [n \in N |-> 0],
                           loose |-> {sl[t] : t \in Tabs} \ {0}]
                     ELSE rest
    /\ UNCHANGED <<gen, gens, last, pane, asleep, shut, faults>>

(* --- building one tab ---------------------------------------------------- *)

Show(t, kind, n, sl) ==
    win' = [win EXCEPT !.st = @ + 1, !.kind[t] = kind, !.num[t] = n, !.sl[t] = sl]

Put(n, t, a, run, said) ==
    pane' = [pane EXCEPT ![n] = [own |-> t, ag |-> a, run |-> run, said |-> said]]

Woken(a) == harm' = IF a \in asleep THEN harm \cup {"woken"} ELSE harm

\* The sleep a bound terminal is shown with.
SleepIn(n) == IF pane[n].run THEN 0 ELSE rest.at[n]

Build(t) ==
    /\ win.st = t /\ gen = win.gen
    /\ LET p == win.plan[t]
           c == disk.conv[t]
       IN
       \/ /\ t \notin Shown
          /\ Show(t, "-", 0, 0) /\ UNCHANGED <<pane, own, faults, harm>>
       \/ /\ t \in Shown /\ p.act = "bind"
          /\ \/ /\ Show(t, "host", p.n, SleepIn(p.n))
                /\ UNCHANGED <<pane, own, faults, harm>>
             \* It is there, and its bytes could not be had.
             \/ /\ faults > 0 /\ faults' = faults - 1
                /\ UNCHANGED pane
                /\ IF Fixed \/ c = 0
                   THEN \* shown as a stream that ended; taken again later
                        Show(t, "host", p.n, SleepIn(p.n)) /\ UNCHANGED <<own, harm>>
                   ELSE IF SleepIn(p.n) /= 0
                   THEN Show(t, "own", 0, SleepIn(p.n)) /\ UNCHANGED <<own, harm>>
                   ELSE Show(t, "own", 0, 0) /\ own' = own \cup {c} /\ Woken(c)
       \/ /\ t \in Shown /\ p.act \in {"asleep", "shell"} /\ Free /= {}
          /\ LET n == Least(Free)
                 s == IF p.act = "asleep" THEN p.n ELSE 0
             IN \/ /\ Put(n, t, s, FALSE, 0) /\ Show(t, "host", n, s)
                   /\ UNCHANGED <<own, faults, harm>>
                \/ /\ faults > 0 /\ faults' = faults - 1
                   /\ \/ UNCHANGED pane                 \* refused
                      \/ Put(n, t, s, FALSE, 0)         \* the answer was lost
                   /\ Show(t, "own", 0, s) /\ UNCHANGED <<own, harm>>
       \/ /\ t \in Shown /\ p.act = "start" /\ Free /= {}
          /\ LET n == Least(Free)
                 \* the host answers a conversation it runs with that terminal
                 has == {m \in N : c /= 0 /\ Live(m) /\ pane[m].said = c}
             IN \/ /\ has /= {}
                   /\ Show(t, "host", Least(has), 0)
                   /\ UNCHANGED <<pane, own, faults, harm>>
                \/ /\ has = {}
                   /\ Put(n, t, c, c /= 0, c) /\ Woken(c)
                   /\ Show(t, "host", n, 0) /\ UNCHANGED <<own, faults>>
                \* Refused outright: nothing was started, so the window may.
                \/ /\ has = {} /\ faults > 0 /\ faults' = faults - 1
                   /\ own' = own \cup ({c} \ {0}) /\ Woken(c)
                   /\ Show(t, "own", 0, 0) /\ UNCHANGED pane
                \* Started, and the answer was lost or its bytes were.
                \/ /\ has = {} /\ faults > 0 /\ faults' = faults - 1
                   /\ Put(n, t, c, c /= 0, c) /\ Woken(c)
                   /\ IF Fixed
                      THEN /\ UNCHANGED own
                           /\ \/ Show(t, "host", n, 0)    \* asked again, found
                              \/ Show(t, "stand", 0, 0)   \* still no answer
                      ELSE own' = own \cup ({c} \ {0}) /\ Show(t, "own", 0, 0)
    /\ last' = Given
    /\ UNCHANGED <<gen, gens, disk, rest, asleep, shut>>

(* --- the two files, written one after the other -------------------------- *)

\* Store::refiled, then the window reads the sleeps back by number.
WriteRest ==
    /\ win.st = 4 /\ gen = win.gen
    /\ LET fresh == {t \in Shown : win.plan[t].act /= "bind"}
           was == {disk.num[t] : t \in fresh} \cup {win.num[t] : t \in fresh}
           kept(n) == IF n \in was \/ (Fixed /\ rest.mark /= gen) THEN 0 ELSE rest.at[n]
           said(n) == {win.sl[t] : t \in {u \in Shown : win.num[u] = n}} \ {0}
           at == [n \in N |-> IF said(n) /= {} THEN Least(said(n)) ELSE kept(n)]
       IN /\ rest' = [mark |-> gen, at |-> at,
                      loose |-> {win.sl[t] : t \in {u \in Shown : win.num[u] = 0}} \ {0}]
          /\ win' = [win EXCEPT !.st = 5,
                       !.sl = [t \in Tabs |->
                          IF win.num[t] /= 0 /\ ~pane[win.num[t]].run
                          THEN at[win.num[t]] ELSE win.sl[t]]]
    /\ UNCHANGED <<gen, gens, last, pane, disk, own, asleep, shut, faults, harm>>

Layout(w, p) ==
    [mark |-> w.gen, closed |-> disk.closed,
     num |-> w.num,
     conv |-> [t \in Tabs |->
        IF w.num[t] /= 0 /\ p[w.num[t]].said /= 0
        THEN p[w.num[t]].said ELSE disk.conv[t]]]

WriteLayout ==
    /\ win.st = 5 /\ gen = win.gen
    /\ disk' = [Layout(win, pane) EXCEPT !.closed = 0]
    /\ win' = [win EXCEPT !.st = Up]
    /\ UNCHANGED <<gen, gens, last, pane, rest, own, asleep, shut, faults, harm>>

\* The host's own clock writes what it knows into the layout it holds, which
\* until a window saves is the one it found on disk. After: only into a
\* layout that names its own terminals.
Checkpoint ==
    /\ gen /= 0
    /\ Fixed => disk.mark = gen
    /\ disk' = [disk EXCEPT !.conv = [t \in Tabs |->
          IF Live(disk.num[t]) /\ pane[disk.num[t]].said /= 0
          THEN pane[disk.num[t]].said ELSE disk.conv[t]]]
    /\ UNCHANGED <<gen, gens, last, pane, rest, win, own, asleep, shut, faults, harm>>

(* --- an open window ------------------------------------------------------ *)

Settled == win.st = Up /\ gen = win.gen /\ gen /= 0

Sleep(t) ==
    /\ Settled /\ t \in Agents /\ win.kind[t] = "host"
    /\ pane[win.num[t]].run /\ pane[win.num[t]].ag = t
    /\ pane' = [pane EXCEPT ![win.num[t]].run = FALSE]
    /\ asleep' = asleep \cup {t}
    /\ win' = [win EXCEPT !.sl[t] = t]
    /\ rest' = [rest EXCEPT !.at[win.num[t]] = t]
    /\ UNCHANGED <<gen, gens, last, disk, own, shut, faults, harm>>

\* A key in a sleeping tab. One writer a conversation: the window refuses
\* when it can see the agent running, which it cannot in the first seconds.
Wake(t) ==
    /\ Settled /\ win.sl[t] /= 0 /\ Free /= {}
    /\ LET a == win.sl[t]
           n == Least(Free)
           old == win.num[t]
           there == {m \in N : Live(m) /\ pane[m].run /\ pane[m].ag = a}
           cleared == [m \in N |-> IF m = old THEN NoPane ELSE pane[m]]
           moved(w, m) == [win EXCEPT !.kind[t] = "host", !.num[t] = m, !.sl[t] = 0]
       IN \/ /\ IF Fixed /\ there /= {}
                THEN \* an earlier key's answer was lost: this is that terminal
                     /\ win' = moved(win, Least(there)) /\ pane' = cleared
                     /\ disk' = Layout(win', pane')
                ELSE /\ win' = moved(win, n)
                     /\ pane' = [cleared EXCEPT ![n] =
                                   [own |-> t, ag |-> a, run |-> TRUE, said |-> a]]
                     /\ disk' = Layout(win', pane')
             /\ rest' = [rest EXCEPT !.at = [m \in N |-> IF @[m] = a THEN 0 ELSE @[m]],
                                     !.loose = @ \ {a}]
             /\ UNCHANGED faults
          \/ /\ faults > 0 /\ faults' = faults - 1 /\ there = {}
             /\ pane' = [pane EXCEPT ![n] =
                           [own |-> t, ag |-> a, run |-> TRUE, said |-> a]]
             /\ UNCHANGED <<win, disk, rest>>
    /\ asleep' = asleep \ {win.sl[t]}
    /\ last' = Given
    /\ UNCHANGED <<gen, gens, own, shut, harm>>

\* The same key in a window with no host.
WakeAlone(t) ==
    /\ Fixed /\ win.st = Up /\ win.gen = 0 /\ win.sl[t] /= 0
    /\ own' = own \cup {win.sl[t]} /\ asleep' = asleep \ {win.sl[t]}
    /\ win' = [win EXCEPT !.sl[t] = 0]
    /\ rest' = [rest EXCEPT !.loose = @ \ {win.sl[t]}]
    /\ UNCHANGED <<gen, gens, last, pane, disk, shut, faults, harm>>

\* The person closes the shell's tab. Its terminal is held for an undo.
CloseShell ==
    /\ Settled /\ ~shut /\ win.kind[3] = "host"
    /\ shut' = TRUE
    /\ win' = [win EXCEPT !.kind[3] = "-", !.num[3] = 0]
    /\ disk' = [Layout(win', pane) EXCEPT !.closed = win.num[3]]
    /\ UNCHANGED <<gen, gens, last, pane, rest, own, asleep, faults, harm>>

(* --- either process dies, at any moment ---------------------------------- *)

WindowDies ==
    /\ win.st /= 0
    /\ win' = NoWin /\ own' = {}
    /\ UNCHANGED <<gen, gens, last, pane, disk, rest, asleep, shut, faults, harm>>

HostDies ==
    /\ gen /= 0
    /\ gen' = 0 /\ pane' = NoPanes
    /\ UNCHANGED <<gens, last, disk, rest, win, own, asleep, shut, faults, harm>>

\* The files are an older build's, which wrote no mark (0). Only between hosts:
\* one that is running has marked the layout its window gave it, and says so,
\* so a file with no mark is read as another host's. The two files agree: an
\* older build that died between writing them left nothing that could say so.
OlderFiles ==
    /\ Older /\ win.st = 0 /\ gen = 0 /\ disk.mark /= 0
    /\ rest.mark = disk.mark
    /\ disk' = [disk EXCEPT !.mark = 0] /\ rest' = [rest EXCEPT !.mark = 0]
    /\ UNCHANGED <<gen, gens, last, pane, win, own, asleep, shut, faults, harm>>

Next ==
    \/ OpenOnHost \/ HostStarts \/ OpenAlone
    \/ \E t \in Tabs : Build(t) \/ Sleep(t) \/ Wake(t) \/ WakeAlone(t)
    \/ WriteRest \/ WriteLayout \/ Checkpoint \/ CloseShell
    \/ WindowDies \/ HostDies \/ OlderFiles

(* --- the promises -------------------------------------------------------- *)

Running(a) == Cardinality({n \in N : pane[n].run /\ pane[n].ag = a})
              + (IF a \in own THEN 1 ELSE 0)

\* An agent runs at most once.
AtMostOnce == \A a \in Agents : Running(a) <= 1

\* A tab shows the terminal that was started for it, and no other's sleep.
OwnTerminal == \A t \in Tabs :
    /\ win.num[t] /= 0 /\ gen = win.gen => pane[win.num[t]].own \in {0, t}
    /\ win.sl[t] \in {0, Conv(t)}

\* The session file never gives a tab another tab's conversation.
FileNamesItsOwn == \A t \in Tabs : disk.conv[t] = Conv(t)

\* A sleeping agent is started by a person and by nothing else.
StaysAsleep == "woken" \notin harm

\* A restart ends no terminal but one the person closed.
NothingKilled == "killed" \notin harm
=============================================================================
