--------------------------- MODULE LayoutWriters ---------------------------
(***************************************************************************)
(* The session file, and everything that writes it.                        *)
(*                                                                         *)
(* Three writers inside the session host, each holding `Host::writing`:    *)
(*   a window's `save`          persist_layout(Some(..))  -- one step here *)
(*   the checkpoint clock       adopt_a_foreign_write, then persist_now    *)
(*   the twelve-hour idle exit  persist_now, then the host stops           *)
(* and one writer outside it, who takes no lock: a person copying a backup *)
(* over the file, the documented recovery for a bad save.                  *)
(*                                                                         *)
(* Code: app/src/host.rs  persist_layout, adopt_a_foreign_write,           *)
(*       checkpoint_once, idle_once.                                       *)
(*                                                                         *)
(* A layout is named by where its content came from, which is all the      *)
(* promise needs: "old" (what the host held before), "restore" (the        *)
(* backup a person copied in), "window" (a live window's save).            *)
(***************************************************************************)
EXTENDS Naturals

\* FALSE: the code before this model. TRUE: persist_layout, when no layout is
\* offered, looks for a foreign write under the same hold of `writing` it
\* writes under, so neither the idle exit nor the checkpoint's own gap can
\* write a layout the file has moved past.
CONSTANT Fixed

VARIABLES
    disk,       \* what the session file holds: "old" | "restore" | "window"
    noted,      \* last_written: what the host believes the file holds
    layout,     \* the layout the host would write next
    lock,       \* Host::writing: "free" | "ck" | "idle"
    ck,         \* the checkpoint thread: "rest" | "adopted" | "deciding"
    idle,       \* the idle exit: "waiting" | "deciding" | "gone"
    sawDisk,    \* what the file held when the write in progress decided
    harm        \* ghost: "none" | "revertedSeen" | "reverted"

vars == <<disk, noted, layout, lock, ck, idle, sawDisk, harm>>

Init ==
    /\ disk = "old" /\ noted = "old" /\ layout = "old"
    /\ lock = "free" /\ ck = "rest" /\ idle = "waiting"
    /\ sawDisk = "old" /\ harm = "none"

Running == idle /= "gone"

\* adopt_a_foreign_write's rule: a file that differs from what this host last
\* wrote is the newer word, and the host carries on from it.
Adopt(d) == IF noted /= d THEN <<d, d>> ELSE <<layout, noted>>

(* --- the person, at any moment, holding no lock -------------------------- *)

Restore ==
    /\ disk /= "restore"
    /\ disk' = "restore"
    /\ UNCHANGED <<noted, layout, lock, ck, idle, sawDisk, harm>>

(* --- a window's save: one critical section, and the window wins ---------- *)

\* By design a live window's save writes over anything on disk: it is
\* showing the live tree. So it is not a harm here, and the model does not
\* look inside it.
WindowSave ==
    /\ Running /\ lock = "free"
    /\ disk' = "window" /\ noted' = "window" /\ layout' = "window"
    /\ UNCHANGED <<lock, ck, idle, sawDisk, harm>>

(* --- the checkpoint clock: two critical sections ------------------------- *)

\* checkpoint_once -> adopt_a_foreign_write (takes and releases `writing`).
CkAdopt ==
    /\ Running /\ ck = "rest" /\ lock = "free"
    /\ layout' = Adopt(disk)[1] /\ noted' = Adopt(disk)[2]
    /\ ck' = "adopted"
    /\ UNCHANGED <<disk, lock, idle, sawDisk, harm>>

\* checkpoint_once -> persist_now -> persist_layout(None): takes `writing`,
\* reads the file for the shrink guard. With the fix, adopts here as well.
CkDecide ==
    /\ Running /\ ck = "adopted" /\ lock = "free"
    /\ lock' = "ck"
    /\ IF Fixed
          THEN layout' = Adopt(disk)[1] /\ noted' = Adopt(disk)[2]
          ELSE UNCHANGED <<layout, noted>>
    /\ sawDisk' = disk
    /\ ck' = "deciding"
    /\ UNCHANGED <<disk, idle, harm>>

\* write_atomic's rename, then `writing` is released.
Overwrite(was) ==
    CASE disk = "restore" /\ layout /= "restore" /\ was = "restore" -> "revertedSeen"
      [] disk = "restore" /\ layout /= "restore" /\ harm = "none" -> "reverted"
      [] OTHER -> harm

CkWrite ==
    /\ ck = "deciding"
    /\ harm' = Overwrite(sawDisk)
    /\ disk' = layout /\ noted' = layout
    /\ lock' = "free" /\ ck' = "rest"
    /\ UNCHANGED <<layout, idle, sawDisk>>

(* --- the idle exit: one critical section, then the host is gone ---------- *)

\* idle_once -> persist_now -> persist_layout(None). Before the fix it never
\* looked at the file first.
IdleDecide ==
    /\ idle = "waiting" /\ lock = "free"
    /\ lock' = "idle"
    /\ IF Fixed
          THEN layout' = Adopt(disk)[1] /\ noted' = Adopt(disk)[2]
          ELSE UNCHANGED <<layout, noted>>
    /\ sawDisk' = disk
    /\ idle' = "deciding"
    /\ UNCHANGED <<disk, ck, harm>>

IdleWrite ==
    /\ idle = "deciding"
    /\ harm' = Overwrite(sawDisk)
    /\ disk' = layout /\ noted' = layout
    /\ lock' = "free" /\ idle' = "gone"
    /\ UNCHANGED <<layout, ck, sawDisk>>

Next == Restore \/ WindowSave \/ CkAdopt \/ CkDecide \/ CkWrite
        \/ IdleDecide \/ IdleWrite

Spec == Init /\ [][Next]_vars

(* --- the promises -------------------------------------------------------- *)

\* A backup a person restored, and that was on disk when the host began a
\* write, is never written over by the host's own clocks.
NeverOverwritesARestoreItSaw == harm /= "revertedSeen"

\* A restore is never reverted by the host's clocks at all, wherever it lands.
\* Known to break in both configurations: a restore landing between the
\* host's read of the file and its rename cannot be seen by a writer that
\* takes no lock. Kept so the residual is stated, not forgotten.
NeverRevertsARestore == harm = "none"
=============================================================================
