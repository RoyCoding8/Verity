---- MODULE SessionLiveness ----
EXTENDS Session, Integers

VARIABLE watched

Untracked == 0
Resolved == -1
Dropped == -2

SessionVars == <<ui, backend, stream, request, receipt, confirmed>>
Vars == <<SessionVars, watched>>

EndAttempt == Emit /\ backend.phase = "switching" /\ backend'.phase # "switching"
AppendsEvent == Len(stream') = Len(stream) + 1

CancelsWatched ==
    /\ backend.dialog /\ ~backend'.dialog
    /\ AppendsEvent /\ stream'[Len(stream')].kind = "workspace"
    /\ \A i \in (watched + 1)..Len(stream): stream[i].reason # "answer"

WatchNext ==
    CASE watched = Untracked ->
           IF AppendsEvent /\ stream'[Len(stream')].reason = "dialog"
           THEN {Untracked, Len(stream')} ELSE {Untracked}
      [] watched \in DOMAIN stream ->
           IF Receive
           THEN IF watched > 1 THEN {watched - 1}
                ELSE IF ui'.dialog /\ Owner(ui') = Owner(Head(stream).view)
                     THEN {Resolved} ELSE {Dropped}
           ELSE IF CancelsWatched THEN {Resolved} ELSE {watched}
      [] OTHER -> {watched}

LivenessInit == Init /\ watched = Untracked
LivenessNext == Next /\ watched' \in WatchNext
Spec == LivenessInit /\ [][LivenessNext]_Vars
FairSpec == Spec /\ WF_SessionVars(Len(stream) > 0 /\ (Receive \/ EndAttempt))

DialogEventuallyVisibleOrCancelled ==
    (watched # Untracked) ~> (watched = Resolved)

NotBlockingDialogQueued ==
    ~(watched \in DOMAIN stream /\ backend.dialog /\ ~DialogVisible)
====
