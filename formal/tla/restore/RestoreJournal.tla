---- MODULE RestoreJournal ----
EXTENDS Naturals, Sequences
VARIABLE state

Before == <<"Before", "Before">>
Target == <<"Checkpoint", "Checkpoint">>

Init ==
    state = [phase |-> "Running", event |-> "Step", files |-> Before,
             expected |-> Before, next |-> 1, pending |-> FALSE,
             sibling |-> "Before", corrupt |-> FALSE,
             journal |-> "Active", discarded |-> FALSE]

After ==
    IF state.pending
    THEN [state.expected EXCEPT ![state.next] = Target[state.next]]
    ELSE state.expected

Prepare ==
    /\ state.phase = "Running" /\ state.next <= Len(Before) /\ ~state.pending
    /\ state' = [state EXCEPT !.pending = TRUE, !.event = "Step"]

Write ==
    /\ state.phase = "Running" /\ state.pending /\ state.files = state.expected
    /\ state' = [state EXCEPT !.files = After, !.event = "Step"]

Advance ==
    /\ state.phase = "Running" /\ state.pending /\ state.files = After
    /\ state' = [state EXCEPT !.expected = After, !.next = @ + 1,
                 !.pending = FALSE, !.event = "Step"]

Crash ==
    /\ state.phase = "Running"
    /\ state' = [state EXCEPT !.phase = "Stopped", !.event = "Crash"]

Edit ==
    /\ state.phase = "Stopped"
    /\ \/ \E path \in 1..Len(Before):
              state' = [state EXCEPT !.files[path] = "Edited", !.event = "Step"]
       \/ state' = [state EXCEPT !.sibling = "Edited", !.event = "EditSibling"]

Corrupt ==
    /\ state.phase = "Stopped"
    /\ state' = [state EXCEPT !.corrupt = TRUE, !.event = "Step"]

Recover ==
    /\ state.phase = "Stopped"
    /\ LET safe == ~state.corrupt /\ state.files \in {state.expected, After}
       IN state' = [state EXCEPT !.phase = IF safe THEN "Running" ELSE "Refused",
                    !.event = IF safe THEN "Step" ELSE "Refused"]

DiscardInterruptedRestore ==
    /\ state.phase = "Refused"
    /\ state' = [state EXCEPT !.phase = "Ready", !.event = "Discarded",
                 !.journal = "None", !.corrupt = FALSE, !.discarded = TRUE]

Complete ==
    /\ state.phase = "Running" /\ state.next = Len(Before) + 1
    /\ state' = [state EXCEPT !.phase = "Ready", !.event = "Step", !.journal = "None"]

PiAccess ==
    /\ state.phase = "Ready"
    /\ \E event \in {"Reopened", "Prompt", "Bash"}:
           state' = [state EXCEPT !.event = event]

Next ==
    \/ Prepare \/ Write \/ Advance \/ Crash \/ Edit \/ Corrupt
    \/ Recover \/ DiscardInterruptedRestore \/ Complete \/ PiAccess
Spec == Init /\ [][Next]_state

ReadyComplete ==
    state.phase = "Ready" /\ ~state.discarded =>
        state.files = Target /\ ~state.corrupt /\ state.journal = "None"
DiscardUnblocksCleanly ==
    state.discarded =>
        state.phase = "Ready" /\ state.journal = "None" /\ ~state.corrupt
PiAccessSafe ==
    state.event \in {"Reopened", "Prompt", "Bash"} =>
        state.phase = "Ready" /\ state.journal = "None"
RunningMatchesJournal ==
    state.phase = "Running" =>
        state.journal = "Active" /\ state.files \in {state.expected, After} /\ ~state.corrupt

PreserveEdits ==
    [][ /\ \A path \in 1..Len(Before): state.files[path] = "Edited" => state'.files[path] = "Edited"
        /\ state'.event # "EditSibling" => state'.sibling = state.sibling ]_state

Observe(s) == <<s.event, s.files, s.sibling, "Parent", FALSE>>

NotDiscardedPiAccess ==
    ~(state.discarded /\ state.event \in {"Reopened", "Prompt", "Bash"})
====
