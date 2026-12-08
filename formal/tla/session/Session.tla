---- MODULE Session ----
EXTENDS Naturals, Sequences

CONSTANTS MaxGeneration, MaxAttempt, Capacity
VARIABLES ui, backend, stream, request, receipt, confirmed

Generations == 0..MaxGeneration
Attempts == 0..MaxAttempt
Phases == {"connected", "switching", "disconnected"}
Runs == {"idle", "running", "turnEnded", "settled"}
Sessions == {"A", "B"}

View(gen, session, phase, attempt) ==
    [gen |-> gen, session |-> session, phase |-> phase, attempt |-> attempt, run |-> "idle",
     idle |-> TRUE, readOnly |-> phase # "connected", dialog |-> FALSE, priorLive |-> FALSE]

Valid(view) ==
    /\ (view.phase = "connected") <=> ~view.readOnly
    /\ view.phase # "switching" \/ view.attempt > 0
    /\ view.phase # "disconnected" \/ (~view.dialog /\ view.run = "idle")
    /\ view.idle <=> view.run = "idle"
    /\ view.priorLive => view.phase = "switching"

Views ==
    {v \in [gen: Generations, session: Sessions, phase: Phases, attempt: Attempts, run: Runs,
            idle: BOOLEAN, readOnly: BOOLEAN, dialog: BOOLEAN, priorLive: BOOLEAN]: Valid(v)}

NoOwner == <<"none", 0>>
Owner(view) == IF view.phase = "switching" THEN <<"attempt", view.attempt>>
               ELSE <<"child", view.gen>>
Owners == {NoOwner} \cup {<<"attempt", a>>: a \in Attempts} \cup {<<"child", g>>: g \in Generations}
RequestKinds == {"run", "switch", "dialog"}
NoRequest == [gen |-> MaxGeneration + 1, owner |-> NoOwner, kind |-> "none"]
Requests == [gen: Generations, owner: Owners, kind: RequestKinds] \cup {NoRequest}

Receipt(kind, tag, expected, owner, recipient) ==
    [kind |-> kind, tag |-> tag, expected |-> expected,
     owner |-> owner, recipient |-> recipient]
EmptyReceipt == Receipt("none", 0, 0, NoOwner, NoOwner)

Init ==
    /\ ui = View(0, "A", "connected", 0)
    /\ confirmed = [g \in Generations |-> "A"]
    /\ backend = ui
    /\ stream = <<>>
    /\ request = NoRequest
    /\ receipt = EmptyReceipt

Event(kind, reason, view) == [kind |-> kind, reason |-> reason, view |-> view]
Workspace(reason, view) == Event("workspace", reason, view)
Ordinary(reason, view) == Event("ordinary", reason, view)

WorkspaceEvents(v) ==
    (IF v.phase # "switching" /\ v.attempt < MaxAttempt
     THEN {Workspace("begin", [v EXCEPT !.phase = "switching", !.attempt = @ + 1,
                                !.readOnly = TRUE, !.dialog = FALSE, !.priorLive = (v.phase = "connected")])}
     ELSE {}) \cup
    (IF v.phase = "connected"
     THEN {Workspace("exited", View(v.gen, v.session, "disconnected", v.attempt))}
     ELSE {}) \cup
    (IF v.phase = "switching"
     THEN {Workspace("failedDead", View(v.gen, v.session, "disconnected", v.attempt))} \cup
          (IF v.priorLive
           THEN {Workspace("failedAlive", [v EXCEPT !.phase = "connected", !.priorLive = FALSE,
                                           !.readOnly = FALSE, !.dialog = FALSE])} ELSE {}) \cup
          (IF v.gen < MaxGeneration
           THEN {Workspace("confirmed", View(v.gen + 1, session, "connected", v.attempt)):
                 session \in Sessions}
           ELSE {})
     ELSE {})

OrdinaryEvents(v) ==
    (IF v.phase # "disconnected" /\ ~v.dialog
     THEN {Ordinary("dialog", [v EXCEPT !.dialog = TRUE])} ELSE {}) \cup
    (IF v.dialog THEN {Ordinary("answer", [v EXCEPT !.dialog = FALSE])} ELSE {}) \cup
    (IF v.phase = "connected"
     THEN CASE v.run = "idle" -> {Ordinary("start", [v EXCEPT !.run = "running", !.idle = FALSE])}
            [] v.run = "running" -> {Ordinary("turn", [v EXCEPT !.run = "turnEnded"]),
                                    Ordinary("settle", [v EXCEPT !.run = "settled"])}
            [] v.run = "turnEnded" -> {Ordinary("settle", [v EXCEPT !.run = "settled"])}
            [] OTHER -> {Ordinary("idle", [v EXCEPT !.run = "idle", !.idle = TRUE])}
     ELSE {})

Events(v) ==
    WorkspaceEvents(v) \cup OrdinaryEvents(v) \cup
    {Event("late", "old-child", [v EXCEPT !.gen = g]): g \in 0..(v.gen - 1)}

After(v, e) ==
    IF e.kind = "workspace" \/ e.view.gen = v.gen THEN e.view ELSE v

Emit ==
    /\ Len(stream) < Capacity
    /\ \E e \in Events(backend):
       /\ e.reason \notin {"answer", "start"}
       /\ stream' = Append(stream, e)
       /\ backend' = After(backend, e)
       /\ confirmed' = IF e.reason = "confirmed"
                       THEN [confirmed EXCEPT ![e.view.gen] = e.view.session]
                       ELSE confirmed
       /\ UNCHANGED <<ui, request, receipt>>

Receive ==
    /\ Len(stream) > 0
    /\ LET e == Head(stream) IN
       /\ ui' = After(ui, e)
       /\ receipt' = IF e.kind # "workspace" /\ e.view.gen = ui.gen
                     THEN Receipt("applied", e.view.gen, ui.gen, NoOwner, NoOwner)
                     ELSE IF e.kind = "late"
                          THEN Receipt("dropped", e.view.gen, ui.gen, NoOwner, NoOwner)
                          ELSE Receipt(e.reason, e.view.gen, ui.gen, NoOwner, NoOwner)
    /\ stream' = Tail(stream)
    /\ UNCHANGED <<backend, request, confirmed>>

Issue(kind) ==
    /\ request = NoRequest
    /\ CASE kind = "dialog" -> ui.dialog
          [] kind = "run" -> ui.phase = "connected"
          [] OTHER -> ui.phase # "switching"
    /\ request' = [gen |-> ui.gen, kind |-> kind,
                    owner |-> IF kind = "dialog" THEN Owner(ui) ELSE NoOwner]
    /\ UNCHANGED <<ui, backend, stream, receipt, confirmed>>

SelectedEvents ==
    CASE request.kind = "dialog" /\ backend.dialog /\ request.owner = Owner(backend) ->
             {e \in OrdinaryEvents(backend): e.reason = "answer"}
      [] request.kind = "run" /\ backend.phase = "connected" ->
             {e \in OrdinaryEvents(backend): e.reason = "start"}
      [] request.kind = "switch" ->
             {e \in WorkspaceEvents(backend): e.reason = "begin"}
      [] OTHER -> {}

Execute ==
    /\ request # NoRequest
    /\ IF request.gen # backend.gen
       THEN /\ receipt' = Receipt("stale", request.gen, backend.gen, NoOwner, NoOwner)
            /\ UNCHANGED <<backend, stream>>
       ELSE IF SelectedEvents # {}
            THEN /\ Len(stream) < Capacity
                 /\ \E e \in SelectedEvents:
                    /\ backend' = After(backend, e)
                    /\ stream' = Append(stream, e)
                    /\ receipt' = Receipt("executed", request.gen, backend.gen, request.owner,
                                           IF request.kind = "dialog" THEN Owner(backend) ELSE NoOwner)
            ELSE /\ receipt' = Receipt("unavailable", request.gen, backend.gen, NoOwner, NoOwner)
                 /\ UNCHANGED <<backend, stream>>
    /\ request' = NoRequest
    /\ UNCHANGED <<ui, confirmed>>

Next == Emit \/ Receive \/ (\E kind \in RequestKinds: Issue(kind)) \/ Execute

RECURSIVE Streams(_, _), Frontier(_, _)
Streams(v, n) ==
    IF n = 0 THEN {<<>>}
    ELSE {<<>>} \cup UNION
         {{<<e>> \o rest: rest \in Streams(After(v, e), n - 1)}: e \in Events(v)}

Frontier(v, queue) ==
    IF queue = <<>> THEN v ELSE Frontier(After(v, Head(queue)), Tail(queue))

TypeOK ==
    /\ ui \in Views /\ backend \in Views
    /\ request \in Requests
    /\ confirmed \in [Generations -> Sessions]
    /\ Len(stream) <= Capacity

NoStaleApply == receipt.kind = "applied" => receipt.tag = receipt.expected
NoStaleExecute == receipt.kind = "executed" => receipt.tag = receipt.expected
ShownIsConfirmed ==
    /\ ui.gen <= backend.gen
    /\ ui.session = confirmed[ui.gen]
    /\ (ui.phase = "disconnected" => ui.readOnly)
FailedSwitchKeepsState ==
    /\ (receipt.kind = "failedAlive" => ui.phase = "connected" /\ ui.gen = receipt.expected)
    /\ (receipt.kind = "failedDead" =>
        ui.phase = "disconnected" /\ ui.readOnly /\ ui.gen = receipt.expected)
IdleMeansSettled == ui.idle => ui.run \in {"idle", "settled"}
DialogAnswerMatches == receipt.kind = "executed" => receipt.owner = receipt.recipient
DialogVisible == ui.dialog /\ Owner(ui) = Owner(backend)
NoOrphanDialog == DialogAnswerMatches /\ (backend.dialog => DialogVisible)
DialogInTransit ==
    \E index \in DOMAIN stream:
        LET event == stream[index] IN
        event.reason = "dialog" /\ Owner(event.view) = Owner(backend)
NoOrphanDialogWithDelivery ==
    DialogAnswerMatches /\ (backend.dialog => DialogVisible \/ DialogInTransit)

IndInv ==
    /\ NoStaleApply /\ NoStaleExecute /\ ShownIsConfirmed /\ FailedSwitchKeepsState
    /\ IdleMeansSettled /\ NoOrphanDialogWithDelivery
    /\ stream \in Streams(ui, Capacity)
    /\ backend = Frontier(ui, stream)
    /\ backend.session = confirmed[backend.gen]
    /\ \A n \in DOMAIN stream:
         stream[n].kind # "late" => stream[n].view.session = confirmed[stream[n].view.gen]
    /\ request = NoRequest \/
          (request.gen <= ui.gen /\ ((request.kind = "dialog") <=> (request.owner # NoOwner)))

StaleEventDropped == receipt.kind = "dropped"
StaleRequestRefused == receipt.kind = "stale"
PromotedDialogQueued ==
    /\ Len(stream) = 2 /\ stream[1].reason = "confirmed"
    /\ stream[2].reason = "dialog" /\ stream[2].view.gen = stream[1].view.gen
DisconnectedReadOnly == receipt.kind = "failedDead" /\ ui.readOnly
AliveFailureRetained == receipt.kind = "failedAlive"
StagedAnswer == receipt.kind = "executed" /\ receipt.owner[1] = "attempt"
StagedDialogCancelled ==
    /\ Len(stream) > 0 /\ ui.dialog /\ ui.phase = "switching"
    /\ Head(stream).kind = "workspace" /\ ~backend.dialog
TurnEndedBusy == ui.run = "turnEnded" /\ ~ui.idle

NotStaleEventDropped == ~StaleEventDropped
NotStaleRequestRefused == ~StaleRequestRefused
NotPromotedDialogQueued == ~PromotedDialogQueued
NotDisconnectedReadOnly == ~DisconnectedReadOnly
NotAliveFailureRetained == ~AliveFailureRetained
NotStagedAnswer == ~StagedAnswer
NotStagedDialogCancelled == ~StagedDialogCancelled
NotTurnEndedBusy == ~TurnEndedBusy
====
