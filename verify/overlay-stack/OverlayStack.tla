---------------------------- MODULE OverlayStack ----------------------------
(***************************************************************************)
(* Four surfaces raised over the panes, and the three places the code      *)
(* decides about them, each written separately:                            *)
(*                                                                         *)
(*  draw order   app/src/main.rs, render: the composer lies inside the     *)
(*               screen box (entry_view.rs, render_composer); then the     *)
(*               window's children in order: menu_overlay (the surface     *)
(*               config), …, settings_overlay, …, help_overlay, …, and     *)
(*               tab_request_overlay last of all. Later is drawn on top.   *)
(*  keys         the capture-phase chain (tab_request_key first, then      *)
(*               lang_picker_key, help_capture_key, settings_key,          *)
(*               close_popups on Esc) runs before the pane; the composer   *)
(*               reads its keys in the bubble phase                        *)
(*               (on_key, composer_key). help and settings pass Ctrl/Alt   *)
(*               chords and F1 on, so those reach the pane's chords. The   *)
(*               tab request passes nothing on: it owns every key.         *)
(*  Esc order    tab_request_key's own Esc (answer_tab_request(false)),    *)
(*               then close_popups: composer, then settings, then the      *)
(*               theme menu, then help.                                    *)
(*                                                                         *)
(* The person can press a chord, type a letter, or press Esc. A tab        *)
(* request (since 2026-11-30, `ctl request-tab`) arrives from outside the  *)
(* window, over whatever is up, at a moment nobody chose.                  *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

\* FALSE: the code before 2026-11-10. TRUE: a surface raised puts away the
\* ones it would otherwise open beneath.
CONSTANT Fixed

\* The keys sheet (F1) is left out: it is drawn over all three and hears its
\* keys first, so it keeps every promise here and only multiplies the states.
Surfaces == {"composer", "palette", "book", "request"}

\* Draw order, lowest first (render). The tab request card is the last of the
\* root's children (`.children(tab_request_overlay)`).
Z == [composer |-> 1, palette |-> 2, book |-> 3, request |-> 4]

VARIABLES
    open,       \* the surfaces up
    opened,     \* ghost: the surface the last chord raised, or "none"
    escHit,     \* ghost: the surface the last Esc closed, or "none"
    typedTo     \* ghost: where the last letter went: a surface, or "shell"

vars == <<open, opened, escHit, typedTo>>

Top == IF open = {} THEN "none"
       ELSE CHOOSE s \in open : \A t \in open : Z[t] <= Z[s]

Init == open = {} /\ opened = "none" /\ escHit = "none" /\ typedTo = "none"

\* A chord reaches the pane's chord handler unless a capture-phase surface is
\* up that eats it. help and the book pass Ctrl chords and F1; the composer
\* holds the window's focus, so the pane's chords do not fire. The tab request
\* eats every key while it is up (tab_request_key returns true), chords too.
ChordsReachPane == "composer" \notin open /\ "request" \notin open

Raise(s) ==
    /\ s \notin open
    /\ ChordsReachPane
    \* Fixed: open_composer puts the book and the design menu away first; a
    \* pane's design menu (OpenThemeMenu in wire_pane) puts the book away.
    /\ open' = IF ~Fixed THEN open \cup {s}
               ELSE CASE s = "composer" -> {"composer"}
                      [] s = "palette" -> (open \ {"book"}) \cup {"palette"}
                      [] OTHER -> open \cup {s}
    /\ opened' = s
    /\ escHit' = "none" /\ typedTo' = "none"

PressCtrlComma  == "book" \notin open /\ Raise("book")         \* Ctrl+, : pane::ToggleSettings
PressCtrlShiftE == Raise("composer")                            \* Ctrl+Shift+E : OpenComposer
PressCtrlShiftD == Raise("palette")                             \* Ctrl+Shift+D : the pane's DESIGN menu

\* A tab request arrives (ctl.rs Req::RequestTab -> queue_tab_request): taken
\* only when none is up (and not in the quiet after a dismissal, abstracted),
\* drawn over whatever is open, and it puts nothing away.
TabRequestArrives ==
    /\ "request" \notin open
    /\ open' = open \cup {"request"}
    /\ opened' = "request"
    /\ escHit' = "none" /\ typedTo' = "none"

\* Enter, once the card has been up long enough (tab_request_armed): the
\* request is answered yes and goes. Early, it is eaten and nothing happens.
AnswerTheRequest ==
    /\ "request" \in open
    /\ open' = open \ {"request"}
    /\ opened' = "none" /\ escHit' = "none" /\ typedTo' = "none"

\* A letter: the capture chain runs first (the tab request, help, then the
\* book); then, with the window focused for the composer, its bubble handler;
\* else the pane.
TypeLetter ==
    /\ open' = open
    /\ typedTo' = CASE "request" \in open -> "request"
                   [] "book" \in open -> "book"
                   [] "composer" \in open -> "composer"
                   [] OTHER -> "shell"
    /\ opened' = "none" /\ escHit' = "none"

\* Esc: the capture chain (the tab request's own Esc, help, then the book's
\* own Esc), then close_popups in its own order: composer, settings, theme
\* menu, help.
PressEsc ==
    /\ open /= {}
    /\ LET hit == CASE "request" \in open -> "request"
                    [] "book" \in open -> "book"
                    [] "composer" \in open -> "composer"
                    [] OTHER -> "palette"
       IN /\ open' = open \ {hit}
          /\ escHit' = hit
    /\ opened' = "none" /\ typedTo' = "none"

Next == PressCtrlComma \/ PressCtrlShiftE \/ PressCtrlShiftD \/ TypeLetter \/ PressEsc
        \/ TabRequestArrives \/ AnswerTheRequest

Spec == Init /\ [][Next]_vars

(* --- the promises ------------------------------------------------------- *)

\* What a chord raised, or a request brought up, is what the person sees on top.
RaisedIsOnTop == opened /= "none" => opened = Top

\* A letter goes to the surface on top (or the shell when nothing is up).
TypingGoesToTheTop == typedTo \in Surfaces => typedTo = Top

\* Esc closes the surface on top: nothing drawn above it stays up.
EscClosesTheTop == escHit \in Surfaces => \A s \in open : Z[s] < Z[escHit]
=============================================================================
