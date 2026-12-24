---------------------------- MODULE KeysInAPane ----------------------------
(***************************************************************************)
(* Who gets a typed letter inside one pane, when more than one surface    *)
(* there can hold a caret: a sticky note being written, and the header's  *)
(* rename box. And, since 2026-11-16, who gets a plain Enter when the     *)
(* pane's terminal is being shown in another window: the Elsewhere rung   *)
(* takes it to ask for the terminal back, below both carets and above     *)
(* scroll mode.                                                            *)
(*                                                                         *)
(* Code (each action names the code it stands for):                       *)
(*   app/src/keylayer.rs  LADDER and route: Sticky sits above Rename, and *)
(*                        PaneChord (Alt+S) above both; Elsewhere (a plain *)
(*                        Enter while Up::elsewhere) below them, and above *)
(*                        Scroll (every plain key while Up::scroll)        *)
(*   app/src/pane.rs      sticky_open, sticky_commit, rename_open (the    *)
(*                        header's double-click and right-click),         *)
(*                        commit_rename, layers_up                        *)
(*                                                                         *)
(* OneCaret = FALSE is the code before 2026-11-11: each surface opened    *)
(* without looking at the other. TRUE is the code after it: opening one   *)
(* puts the other away (a note is posted, a name committed).              *)
(*                                                                         *)
(* Left out: the floating document's and the Document face's note carets *)
(* (float_caret, doc_caret; they sit below both on the ladder), the menus *)
(* (Escape only), the document, reading and bench rungs (each keeps its   *)
(* Enter above Elsewhere, as the carets do), and every key that is not a  *)
(* letter or a plain Enter.                                                *)
(***************************************************************************)

CONSTANT OneCaret

VARIABLES
    sticky,    \* a sticky note is being written (sticky_composing)
    rename,    \* the header's rename box is open (renaming.is_some())
    elsewhere, \* another window is showing this pane's terminal (Up::elsewhere)
    scroll,    \* scroll mode, Alt+[ (Up::scroll)
    last,      \* ghost: the caret the person opened last: "none" | "sticky" | "rename"
    typedTo,   \* ghost: where the last letter went: "none" | "sticky" | "rename" | "scroll" | "shell"
    enterTo,   \* ghost: where the last plain Enter went: "none" | "sticky" | "rename" | "elsewhere" | "scroll" | "shell"
    enterHad   \* ghost: what was up when it was pressed: [caret |-> BOOLEAN, held |-> BOOLEAN]

vars == <<sticky, rename, elsewhere, scroll, last, typedTo, enterTo, enterHad>>
NoEnter == [caret |-> FALSE, held |-> FALSE]

Init == sticky = FALSE /\ rename = FALSE /\ elsewhere = FALSE /\ scroll = FALSE
        /\ last = "none" /\ typedTo = "none" /\ enterTo = "none" /\ enterHad = NoEnter

\* Alt+S: a pane chord, above Rename on the ladder, so it fires while naming.
YouPressAltS ==
    /\ ~sticky
    /\ sticky' = TRUE
    /\ rename' = IF OneCaret THEN FALSE ELSE rename
    /\ last' = "sticky"
    /\ typedTo' = "none" /\ enterTo' = "none" /\ enterHad' = NoEnter
    /\ UNCHANGED <<elsewhere, scroll>>

\* A double-click or right-click on the header's title.
YouOpenTheRenameBox ==
    /\ ~rename
    /\ rename' = TRUE
    /\ sticky' = IF OneCaret THEN FALSE ELSE sticky
    /\ last' = "rename"
    /\ typedTo' = "none" /\ enterTo' = "none" /\ enterHad' = NoEnter
    /\ UNCHANGED <<elsewhere, scroll>>

\* A letter: route() takes the first layer on the ladder that claims it.
YouTypeALetter ==
    /\ typedTo' = CASE sticky -> "sticky"
                   [] rename -> "rename"
                   [] scroll -> "scroll"
                   [] OTHER -> "shell"
    /\ enterTo' = "none" /\ enterHad' = NoEnter
    /\ UNCHANGED <<sticky, rename, elsewhere, scroll, last>>

\* A plain Enter: route() again, the same ladder. A caret takes it and is
\* finished by it (sticky_commit, commit_rename); the Elsewhere rung takes it
\* and asks for the terminal back; scroll mode would swallow it; else the
\* terminal, which drops what it is sent while shown elsewhere.
YouPressEnter ==
    /\ enterTo' = CASE sticky -> "sticky"
                    [] rename -> "rename"
                    [] elsewhere -> "elsewhere"
                    [] scroll -> "scroll"
                    [] OTHER -> "shell"
    /\ enterHad' = [caret |-> sticky \/ rename, held |-> elsewhere]
    /\ sticky' = (sticky /\ enterTo' # "sticky")
    /\ rename' = (rename /\ enterTo' # "rename")
    /\ elsewhere' = (elsewhere /\ enterTo' # "elsewhere")
    /\ last' = CASE enterTo' = "sticky" -> (IF rename THEN "rename" ELSE "none")
                 [] enterTo' = "rename" -> (IF sticky THEN "sticky" ELSE "none")
                 [] OTHER -> last
    /\ typedTo' = "none"
    /\ UNCHANGED scroll

\* Another window takes the pane's terminal to show it, or gives it back.
AnotherWindowTakesIt ==
    /\ elsewhere' = ~elsewhere
    /\ typedTo' = "none" /\ enterTo' = "none" /\ enterHad' = NoEnter
    /\ UNCHANGED <<sticky, rename, scroll, last>>

\* Alt+[ enters scroll mode; q or Escape leaves it.
YouToggleScrollMode ==
    /\ scroll' = ~scroll
    /\ typedTo' = "none" /\ enterTo' = "none" /\ enterHad' = NoEnter
    /\ UNCHANGED <<sticky, rename, elsewhere, last>>

\* Enter or Escape on the surface that took it; or a click away.
YouFinishTheNote ==
    /\ sticky
    /\ sticky' = FALSE
    /\ last' = IF rename THEN "rename" ELSE "none"
    /\ typedTo' = "none" /\ enterTo' = "none" /\ enterHad' = NoEnter
    /\ UNCHANGED <<rename, elsewhere, scroll>>

YouFinishTheName ==
    /\ rename
    /\ rename' = FALSE
    /\ last' = IF sticky THEN "sticky" ELSE "none"
    /\ typedTo' = "none" /\ enterTo' = "none" /\ enterHad' = NoEnter
    /\ UNCHANGED <<sticky, elsewhere, scroll>>

Next ==
    \/ YouPressAltS
    \/ YouOpenTheRenameBox
    \/ YouTypeALetter
    \/ YouFinishTheNote
    \/ YouFinishTheName
    \/ YouPressEnter
    \/ AnotherWindowTakesIt
    \/ YouToggleScrollMode

(* --- the promises ------------------------------------------------------- *)

\* A pane shows one caret.
OneCaretShown == ~(sticky /\ rename)

\* A letter goes to the caret the person opened last.
TypingGoesToTheCaretOpenedLast == typedTo \in {"sticky", "rename"} => typedTo = last

\* A note or a name being written keeps its Enter, even in a pane shown
\* elsewhere: Enter finishes what has the caret, and never goes past it.
ACaretKeepsItsEnter == enterHad.caret => enterTo \in {"sticky", "rename"}

\* With no caret open, a plain Enter in a pane shown elsewhere asks for the
\* terminal back: scroll mode does not swallow it, and the terminal, which is
\* not here, does not drop it.
EnterTakesBackAPaneShownElsewhere ==
    (enterHad.held /\ ~enterHad.caret) => enterTo = "elsewhere"

=============================================================================
