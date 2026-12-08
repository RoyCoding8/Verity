---- MODULE RestoreInduction ----
EXTENDS Restore

ProbeEvent(p) == IF p = "Idle" THEN "Reopened"
                 ELSE IF p = "WaitFork" THEN "EditedPath"
                 ELSE IF p = "WaitNewSession" THEN "PiNewSession"
                 ELSE CHOOSE e \in Events(p): TRUE

VARIABLE checked
IndInit ==
    /\ checked = FALSE
    /\ \E p \in Phases, files \in FilePairs, wrote \in 0..2,
          overlap \in Relations, redo \in RedoRecords, prior \in {"None", "Old"}, session \in Sessions:
       \E start \in IF p \in {"CompensatePreflight", "RedoPreflight"} THEN {files}
                     ELSE IF p = "CompensateApply" THEN {Checkpoint}
                     ELSE IF p \in {"RedoApply", "ClearRedo"} THEN {Expected(redo)}
                     ELSE {Before}:
       \E startOverlap \in IF p \in {"CompensatePreflight", "RedoPreflight"} THEN {overlap} ELSE {"None"}:
          /\ PhaseShape(p, files, start, wrote, overlap, startOverlap, redo, prior, session)
          /\ \E caller \in IF p \in {"RedoApply", "ClearRedo"} THEN {Owner(redo)} ELSE Sessions,
                sibling \in {"Before", "Edited"}, crashed \in BOOLEAN:
                /\ state = [phase |-> p, event |-> ProbeEvent(p), files |-> files, wrote |-> wrote,
                            overlap |-> overlap, start |-> start, startOverlap |-> startOverlap,
                            redo |-> redo, prior |-> prior, session |-> session, caller |-> caller,
                            sibling |-> sibling, crashed |-> crashed]
                /\ TypeOK /\ IndInv

IndNext == ~checked /\ Next /\ checked' = TRUE
IndSpec == IndInit /\ [][IndNext]_<<state, checked>>
====
