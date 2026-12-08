---- MODULE Restore ----
EXTENDS Naturals, Sequences

CONSTANT SkipStaleCheck
VARIABLE state

Files(version) == <<version, version>>
Before == Files("Before")
Checkpoint == Files("Checkpoint")

OldTarget == Before
OldSource == Files("Older")
Paths == {<<"dir", "file">>, <<"elsewhere">>}
Prefix(a, b) == Len(a) <= Len(b) /\ SubSeq(b, 1, Len(a)) = a
Overlaps(a, b) == Prefix(a, b) \/ Prefix(b, a)
EditPaths == [Exact |-> <<"dir", "file">>, Ancestor |-> <<"dir">>,
              Descendant |-> <<"dir", "file", "entry">>, Sibling |-> <<"sibling">>]
Relations == {"None", "Ancestor", "Descendant"}
RedoRecords == {"None", "Old", "New"}
Expected(redo) == IF redo = "Old" THEN OldTarget ELSE Checkpoint
Source(redo) == IF redo = "Old" THEN OldSource ELSE Before
Owner(redo) == IF redo = "Old" THEN "Parent" ELSE "Child"
Fresh(files, edit, expected) ==
    files = expected /\ (edit = "None" \/ ~(\E path \in Paths: Overlaps(EditPaths[edit], path)))

Init ==
    \E prior \in {"None", "Old"}:
        state = [phase |-> "RevertPreflight", event |-> "Step", files |-> Before,
                 sibling |-> "Before", session |-> "Parent", redo |-> prior,
                 prior |-> prior, wrote |-> 0, start |-> Before, caller |-> "Child",
                 crashed |-> FALSE, overlap |-> "None", startOverlap |-> "None"]

Preflight ==
    /\ state.phase = "RevertPreflight"
    /\ \/ state' = [state EXCEPT !.phase = "RevertApply", !.event = "Step"]
       \/ state' = [state EXCEPT !.phase = "Idle", !.event = "PreflightRefused"]

Apply(phase, version, finishingPhase, event) ==
    /\ state.phase = phase
    /\ state.wrote < Len(state.files)
    /\ LET position == state.wrote + 1
           done == position = Len(state.files)
       IN state' = [state EXCEPT !.files[position] = version,
                    !.wrote = position, !.phase = IF done THEN finishingPhase ELSE phase,
                    !.event = IF done THEN event ELSE "Step"]

ApplyFailed(phase, event) ==
    /\ state.phase = phase
    /\ state' = [state EXCEPT !.phase = "Blocked", !.event = event]

RequestFork ==
    /\ state.phase = "RequestFork"
    /\ state' = [state EXCEPT !.phase = "WaitFork", !.event = "PiFork"]

ForkFirstTurnRejected ==
    /\ state.phase = "WaitFork"
    /\ state' = [state EXCEPT !.phase = "WaitNewSession", !.event = "PiNewSession"]

PiAccepted ==
    /\ state.phase \in {"WaitFork", "WaitNewSession"}
    /\ state' = [state EXCEPT !.phase = "SaveRedo", !.event = "PiAccepted",
                 !.session = "Child"]

PiRejected ==
    /\ state.phase \in {"WaitFork", "WaitNewSession"}
    /\ state' = [state EXCEPT !.phase = "CompensatePreflight", !.event = "PiRejected",
                 !.start = state.files, !.startOverlap = state.overlap, !.wrote = 0]

IndependentEdit ==
    /\ state.phase \in {"WaitFork", "WaitNewSession", "Idle"}
    /\ \/ /\ state.files[1] # "Edited"
          /\ state' = [state EXCEPT !.files[1] = "Edited", !.event = "EditedPath"]
       \/ \E edit \in Relations \ {"None"}:
              /\ state.overlap # edit
              /\ state' = [state EXCEPT !.overlap = edit, !.event = "EditedRelated"]
       \/ /\ state.sibling # "Edited"
          /\ state' = [state EXCEPT !.sibling = "Edited", !.event = "EditedSibling"]

CompensatePreflight ==
    /\ state.phase = "CompensatePreflight"
    /\ IF ~Fresh(state.files, state.overlap, Checkpoint)
       THEN state' = [state EXCEPT !.phase = "Idle", !.event = "CompensationStale"]
       ELSE \/ state' = [state EXCEPT !.phase = "CompensateApply", !.event = "Step"]
            \/ state' = [state EXCEPT !.phase = "Idle", !.event = "CompensationPreflightRefused"]

SaveRedo ==
    /\ state.phase = "SaveRedo"
    /\ \E saved \in BOOLEAN :
        state' = [state EXCEPT !.phase = "Idle", !.redo = IF saved THEN "New" ELSE state.redo,
                  !.event = IF saved THEN "RedoSaved" ELSE "RedoSaveFailed"]

StartRedo ==
    /\ state.phase = "Idle"
    /\ \E caller \in {"Parent", "Child"} :
        state' = [state EXCEPT !.phase = "RedoPreflight", !.event = "Step",
                  !.start = state.files, !.startOverlap = state.overlap, !.wrote = 0, !.caller = caller]

RedoPreflight ==
    /\ state.phase = "RedoPreflight"
    /\ IF state.redo = "None"
       THEN state' = [state EXCEPT !.phase = "Idle", !.event = "RedoUnavailable"]
       ELSE IF state.caller # Owner(state.redo)
       THEN state' = [state EXCEPT !.phase = "Idle", !.event = "RedoWrongOwner"]
       ELSE IF ~Fresh(state.files, state.overlap, Expected(state.redo)) /\ ~SkipStaleCheck
       THEN state' = [state EXCEPT !.phase = "Idle", !.event = "RedoStale"]
       ELSE \/ state' = [state EXCEPT !.phase = "RedoApply", !.event = "Step"]
            \/ state' = [state EXCEPT !.phase = "Idle", !.event = "RedoPreflightRefused"]

ClearRedo ==
    /\ state.phase = "ClearRedo"
    /\ \E cleared \in BOOLEAN :
        state' = [state EXCEPT !.phase = "Idle", !.redo = IF cleared THEN "None" ELSE state.redo,
                  !.event = IF cleared THEN "RedoCleared" ELSE "RedoClearFailed"]

StopProcess ==
    /\ state.phase \notin {"Stopped", "Idle", "Blocked", "RevertApply", "CompensateApply", "RedoApply"}
    /\ ~state.crashed
    /\ state' = [state EXCEPT !.phase = "Stopped", !.event = "Crash", !.crashed = TRUE]

Reopen ==
    /\ state.phase = "Stopped"
    /\ \E session \in {"Parent", "Child"} :
        state' = [state EXCEPT !.phase = "Idle", !.event = "Reopened", !.session = session]

Next ==
    \/ Preflight
    \/ Apply("RevertApply", "Checkpoint", "RequestFork", "Step")
    \/ ApplyFailed("RevertApply", "ApplyFailed")
    \/ RequestFork \/ ForkFirstTurnRejected \/ PiAccepted \/ PiRejected
    \/ IndependentEdit \/ CompensatePreflight
    \/ Apply("CompensateApply", "Before", "Idle", "Compensated")
    \/ ApplyFailed("CompensateApply", "CompensationApplyFailed")
    \/ SaveRedo \/ StartRedo \/ RedoPreflight
    \/ Apply("RedoApply", Source(state.redo)[1], "ClearRedo", "Step")
    \/ ApplyFailed("RedoApply", "RedoApplyFailed")
    \/ ClearRedo \/ StopProcess \/ Reopen

Spec == Init /\ [][Next]_state

Observe(s) == <<s.event, s.files, s.sibling, s.session, s.redo # "None">>

ApplyRequiresFreshness ==
    /\ (state.phase = "CompensateApply" =>
        Fresh(state.start, state.startOverlap, Checkpoint) /\ state.redo = state.prior)
    /\ (state.phase \in {"RedoApply", "ClearRedo"} =>
        state.redo # "None" /\ state.caller = Owner(state.redo) /\
        Fresh(state.start, state.startOverlap, Expected(state.redo)))

RefusalsRetainFilesAndMetadata ==
    /\ (state.event = "PreflightRefused" => state.files = Before /\ state.redo = state.prior)
    /\ (state.event \in {"CompensationStale", "CompensationPreflightRefused"} =>
        state.files = state.start /\ state.overlap = state.startOverlap /\ state.redo = state.prior)
    /\ (state.event \in {"RedoWrongOwner", "RedoStale", "RedoPreflightRefused"} =>
        state.files = state.start /\ state.overlap = state.startOverlap /\ state.redo # "None")
    /\ (state.event = "RedoUnavailable" => state.files = state.start /\ state.redo = "None")

CompensationDoesNotPublishRedo ==
    state.event = "Compensated" =>
        state.files = Before /\ state.redo = state.prior /\ state.session = "Parent"

ReportedOutcomes ==
    /\ (state.event = "PiFork" => state.files = Checkpoint)
    /\ (state.event \in {"RedoSaved", "RedoSaveFailed"} =>
        state.session = "Child" /\ state.wrote = Len(state.files) /\
        state.redo = (IF state.event = "RedoSaved" THEN "New" ELSE state.prior))
    /\ (state.event = "RedoCleared" =>
        state.redo = "None" /\ state.files = IF state.caller = "Parent" THEN OldSource ELSE Before)
    /\ (state.event = "RedoClearFailed" => state.redo # "None" /\ state.files = Source(state.redo))

PreserveSibling ==
    [][(state'.event # "EditedSibling" => state'.sibling = state.sibling)]_state

Versions == {"Before", "Checkpoint", "Older", "Edited"}
FilePairs == Versions \X Versions
Sessions == {"Parent", "Child"}
RevertPhases == {"RevertPreflight", "RevertApply", "RequestFork", "WaitFork", "WaitNewSession",
                 "CompensatePreflight", "CompensateApply", "SaveRedo"}
RedoPhases == {"RedoPreflight", "RedoApply", "ClearRedo"}
Phases == RevertPhases \cup RedoPhases \cup {"Idle", "Stopped", "Blocked"}

Events(p) ==
    CASE p = "Idle" -> {"PreflightRefused", "CompensationStale",
                         "CompensationPreflightRefused", "Compensated",
                         "RedoSaved", "RedoSaveFailed", "RedoUnavailable", "RedoStale", "RedoWrongOwner",
                         "RedoPreflightRefused", "RedoCleared", "RedoClearFailed",
                         "Reopened", "EditedPath", "EditedRelated", "EditedSibling"}
      [] p = "WaitFork" -> {"PiFork", "EditedPath", "EditedRelated", "EditedSibling"}
      [] p = "WaitNewSession" -> {"PiNewSession", "EditedPath", "EditedRelated", "EditedSibling"}
      [] p = "CompensatePreflight" -> {"PiRejected"}
      [] p = "SaveRedo" -> {"PiAccepted"}
      [] p = "Stopped" -> {"Crash"}
      [] p = "Blocked" -> {"ApplyFailed", "CompensationApplyFailed", "RedoApplyFailed"}
      [] OTHER -> {"Step"}

TypeOK ==
    /\ state.phase \in Phases
    /\ state.event \in Events(state.phase)
    /\ state.files \in FilePairs /\ state.start \in FilePairs
    /\ state.sibling \in {"Before", "Edited"}
    /\ state.session \in Sessions /\ state.caller \in Sessions
    /\ state.redo \in RedoRecords /\ state.prior \in {"None", "Old"}
    /\ state.wrote \in 0..2 /\ state.crashed \in BOOLEAN
    /\ state.overlap \in Relations /\ state.startOverlap \in Relations

WritePrefix(files, version, wrote) == \A i \in 1..wrote: files[i] = version

PhaseShape(p, files, start, wrote, overlap, startOverlap, redo, prior, session) ==
    /\ (p \in RevertPhases => redo = prior /\ session = (IF p = "SaveRedo" THEN "Child" ELSE "Parent"))
    /\ (p = "RevertPreflight" => files = Before /\ wrote = 0)
    /\ (p = "RevertApply" => wrote < 2 /\ WritePrefix(files, "Checkpoint", wrote))
    /\ (p = "RequestFork" => files = Checkpoint /\ wrote = 2)
    /\ (p \in {"WaitFork", "WaitNewSession", "SaveRedo"} => wrote = 2)
    /\ (p \in {"CompensatePreflight", "RedoPreflight"} =>
        start = files /\ startOverlap = overlap /\ wrote = 0)
    /\ (p = "CompensateApply" => wrote < 2 /\ WritePrefix(files, "Before", wrote))
    /\ (p = "RedoApply" => wrote < 2 /\ WritePrefix(files, Source(redo)[1], wrote))
    /\ (p = "ClearRedo" => wrote = 2 /\ files = Source(redo))

IndInv ==
    /\ ApplyRequiresFreshness /\ RefusalsRetainFilesAndMetadata
    /\ CompensationDoesNotPublishRedo /\ ReportedOutcomes
    /\ PhaseShape(state.phase, state.files, state.start, state.wrote, state.overlap,
                  state.startOverlap, state.redo, state.prior, state.session)

OldRedoRetained == state.prior = "Old" /\ state.redo = "Old" /\
                   state.event = "RedoSaveFailed"
OldRedoReplaced == state.prior = "Old" /\ state.redo = "New" /\ state.event = "RedoSaved"
OldRedoAfterCompensation == state.redo = "Old" /\ state.event = "Compensated"
OldRedoAfterRestart == state.redo = "Old" /\ state.event = "Reopened"
AncestorRefused == state.overlap = "Ancestor" /\ state.event = "RedoStale" /\ state.files = Expected(state.redo)
DescendantRefused == state.overlap = "Descendant" /\ state.event = "RedoStale" /\ state.files = Expected(state.redo)
NotOldRedoRetained == ~OldRedoRetained
NotOldRedoReplaced == ~OldRedoReplaced
NotOldRedoAfterCompensation == ~OldRedoAfterCompensation
NotOldRedoAfterRestart == ~OldRedoAfterRestart
NotAncestorRefused == ~AncestorRefused
NotDescendantRefused == ~DescendantRefused

====
