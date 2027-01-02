---- MODULE Delegation ----

EXTENDS Naturals

VARIABLES dir, worktree, ref, activeLock, cleanupLock, result, cleanedUp,
          cancelRequested, cancelPending, outcomeClaim, latch,
          cleanupCrashed, runState, wakeQueued, wakeCount, wasBackgrounded

vars == <<dir, worktree, ref, activeLock, cleanupLock, result, cleanedUp,
          cancelRequested, cancelPending, outcomeClaim, latch,
          cleanupCrashed, runState, wakeQueued, wakeCount, wasBackgrounded>>

DirStates == {"None", "Partial", "Committed"}
ResourceStates == {"None", "Present", "Removed"}
ActiveLockStates == {"Free", "Held", "StaleCrash"}
CleanupLockStates == {"Free", "Held"}
ResultStates == {"None", "Completed", "Failed", "Cancelled", "TimedOut"}
OutcomeClaimStates == {"None", "Finish", "Cancel"}
RunStates == {"Foreground", "Backgrounded", "CompletedPendingWake", "Notified"}

Init ==
    /\ dir = "None"
    /\ worktree = "None"
    /\ ref = "None"
    /\ activeLock = "Free"
    /\ cleanupLock = "Free"
    /\ result = "None"
    /\ cleanedUp = FALSE
    /\ cancelRequested = FALSE
    /\ cancelPending = FALSE
    /\ outcomeClaim = "None"
    /\ latch = FALSE
    /\ cleanupCrashed = FALSE
    /\ runState = "Foreground"
    /\ wakeQueued = FALSE
    /\ wakeCount = 0
    /\ wasBackgrounded = FALSE

ReserveTaskDir ==
    /\ dir \in {"None", "Partial"}
    /\ activeLock # "Held"
    /\ cleanupLock = "Free"
    /\ result = "None"
    /\ dir' = "Partial"
    /\ worktree' = "None"
    /\ ref' = "None"
    /\ activeLock' = "Free"
    /\ cancelRequested' = FALSE
    /\ cancelPending' = FALSE
    /\ outcomeClaim' = "None"
    /\ latch' = FALSE
    /\ runState' = "Foreground"
    /\ wakeQueued' = FALSE
    /\ wakeCount' = 0
    /\ wasBackgrounded' = FALSE
    /\ UNCHANGED <<cleanupLock, result, cleanedUp, cleanupCrashed>>

StartController ==
    /\ dir = "Partial"
    /\ activeLock = "Free"
    /\ cleanupLock = "Free"
    /\ result = "None"
    /\ activeLock' = "Held"
    /\ UNCHANGED <<dir, worktree, ref, cleanupLock, result, cleanedUp,
                   cancelRequested, cancelPending, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

CreateWorktreeAndRef ==
    /\ dir = "Partial"
    /\ activeLock = "Held"
    /\ worktree = "None"
    /\ ref = "None"
    /\ result = "None"
    /\ worktree' = "Present"
    /\ ref' = "Present"
    /\ UNCHANGED <<dir, activeLock, cleanupLock, result, cleanedUp,
                   cancelRequested, cancelPending, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

BackgroundTask ==
    /\ activeLock = "Held"
    /\ result = "None"
    /\ runState = "Foreground"
    /\ runState' = "Backgrounded"
    /\ wasBackgrounded' = TRUE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cancelRequested, cancelPending, outcomeClaim,
                   latch, cleanupCrashed, wakeQueued, wakeCount>>

RequestPendingCancel ==
    /\ activeLock = "Held"
    /\ outcomeClaim = "None"
    /\ ~cancelPending
    /\ ~cancelRequested
    /\ cancelPending' = TRUE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cancelRequested, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

ClearPendingCancel ==
    /\ cancelPending
    /\ cancelPending' = FALSE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cancelRequested, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

PromotePendingCancel ==
    /\ activeLock = "Held"
    /\ cancelPending
    /\ outcomeClaim = "None"
    /\ outcomeClaim' = "Cancel"
    /\ cancelRequested' = TRUE
    /\ cancelPending' = FALSE
    /\ latch' = TRUE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

DiscardPendingCancelAfterFinish ==
    /\ cancelPending
    /\ outcomeClaim = "Finish"
    /\ cancelPending' = FALSE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cancelRequested, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

RequestCancel ==
    /\ activeLock = "Held"
    /\ outcomeClaim \in {"None", "Cancel"}
    /\ ~cancelRequested
    /\ outcomeClaim' = "Cancel"
    /\ cancelRequested' = TRUE
    /\ cancelPending' = FALSE
    /\ latch' = TRUE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

FinishController ==
    /\ dir = "Partial"
    /\ activeLock = "Held"
    /\ result = "None"
    /\ LET claim == IF outcomeClaim = "None" THEN "Finish" ELSE outcomeClaim
       IN /\ outcomeClaim' = claim
          /\ result' \in IF (claim = "Cancel" \/ cancelRequested)
                         THEN {"Cancelled"}
                         ELSE {"Completed", "Failed", "TimedOut"}
    /\ dir' = "Committed"
    /\ activeLock' = "Free"
    /\ runState' = IF runState = "Backgrounded" THEN "CompletedPendingWake" ELSE "Notified"
    /\ wakeQueued' = (runState = "Backgrounded")
    /\ wakeCount' = IF runState = "Backgrounded" THEN wakeCount ELSE wakeCount + 1
    /\ UNCHANGED <<worktree, ref, cleanupLock, cleanedUp, cancelRequested,
                   cancelPending, latch, cleanupCrashed, wasBackgrounded>>

DrainWakeBatch ==
    /\ runState = "CompletedPendingWake"
    /\ wakeQueued = TRUE
    /\ runState' = "Notified"
    /\ wakeQueued' = FALSE
    /\ wakeCount' = wakeCount + 1
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cancelRequested, cancelPending, outcomeClaim,
                   latch, cleanupCrashed, wasBackgrounded>>

ControllerCrash ==
    /\ activeLock = "Held"
    /\ activeLock' = "StaleCrash"
    /\ UNCHANGED <<dir, worktree, ref, cleanupLock, result, cleanedUp,
                   cancelRequested, cancelPending, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

CleanupAcquire ==
    /\ dir = "Committed"
    /\ result # "None"
    /\ activeLock # "Held"
    /\ cleanupLock = "Free"
    /\ ~cleanedUp
    /\ (worktree # "None" \/ ref # "None")
    /\ cleanupLock' = "Held"
    /\ UNCHANGED <<dir, worktree, ref, activeLock, result, cleanedUp,
                   cancelRequested, cancelPending, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

CleanupRemoveWorktree ==
    /\ cleanupLock = "Held"
    /\ activeLock # "Held"
    /\ worktree = "Present"
    /\ worktree' = "Removed"
    /\ UNCHANGED <<dir, ref, activeLock, cleanupLock, result, cleanedUp,
                   cancelRequested, cancelPending, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

CleanupDeleteRef ==
    /\ cleanupLock = "Held"
    /\ activeLock # "Held"
    /\ worktree # "Present"
    /\ ref = "Present"
    /\ ref' = "Removed"
    /\ UNCHANGED <<dir, worktree, activeLock, cleanupLock, result, cleanedUp,
                   cancelRequested, cancelPending, outcomeClaim, latch,
                   cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

CleanupMarkDone ==
    /\ cleanupLock = "Held"
    /\ activeLock # "Held"
    /\ worktree # "Present"
    /\ ref # "Present"
    /\ cleanedUp' = TRUE
    /\ cleanupLock' = "Free"
    /\ activeLock' = "Free"
    /\ UNCHANGED <<dir, worktree, ref, result, cancelRequested, cancelPending,
                   outcomeClaim, latch, cleanupCrashed, runState, wakeQueued,
                   wakeCount, wasBackgrounded>>

CleanupCrash ==
    /\ cleanupLock = "Held"
    /\ ~cleanedUp
    /\ cleanupLock' = "Free"
    /\ cleanupCrashed' = (cleanupCrashed \/ (worktree = "Removed" /\ ref = "Present"))
    /\ UNCHANGED <<dir, worktree, ref, activeLock, result, cleanedUp,
                   cancelRequested, cancelPending, outcomeClaim, latch,
                   runState, wakeQueued, wakeCount, wasBackgrounded>>

RecoverInterrupted ==
    /\ dir = "Partial"
    /\ activeLock = "StaleCrash"
    /\ cleanupLock = "Free"
    /\ result = "None"
    /\ LET claim == IF outcomeClaim = "None" THEN "Finish" ELSE outcomeClaim
       IN /\ outcomeClaim' = claim
          /\ result' = IF (claim = "Cancel" \/ cancelRequested)
                       THEN "Cancelled"
                       ELSE "Failed"
    /\ dir' = "Committed"
    /\ activeLock' = "Free"
    /\ runState' = IF runState = "Backgrounded" THEN "CompletedPendingWake" ELSE "Notified"
    /\ wakeQueued' = (runState = "Backgrounded")
    /\ wakeCount' = IF runState = "Backgrounded" THEN wakeCount ELSE wakeCount + 1
    /\ UNCHANGED <<worktree, ref, cleanupLock, cleanedUp, cancelRequested,
                   cancelPending, latch, cleanupCrashed, wasBackgrounded>>

Next ==
    \/ ReserveTaskDir
    \/ StartController
    \/ CreateWorktreeAndRef
    \/ BackgroundTask
    \/ RequestPendingCancel
    \/ ClearPendingCancel
    \/ PromotePendingCancel
    \/ DiscardPendingCancelAfterFinish
    \/ RequestCancel
    \/ FinishController
    \/ DrainWakeBatch
    \/ ControllerCrash
    \/ RecoverInterrupted
    \/ CleanupAcquire
    \/ CleanupRemoveWorktree
    \/ CleanupDeleteRef
    \/ CleanupMarkDone
    \/ CleanupCrash

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ dir \in DirStates
    /\ worktree \in ResourceStates
    /\ ref \in ResourceStates
    /\ activeLock \in ActiveLockStates
    /\ cleanupLock \in CleanupLockStates
    /\ result \in ResultStates
    /\ cleanedUp \in BOOLEAN
    /\ cancelRequested \in BOOLEAN
    /\ cancelPending \in BOOLEAN
    /\ outcomeClaim \in OutcomeClaimStates
    /\ latch \in BOOLEAN
    /\ cleanupCrashed \in BOOLEAN
    /\ runState \in RunStates
    /\ wakeQueued \in BOOLEAN
    /\ wakeCount \in 0..2
    /\ wasBackgrounded \in BOOLEAN

NoCleanupWhileActive ==
    activeLock = "Held" =>
        /\ cleanupLock = "Free"
        /\ worktree # "Removed"
        /\ ref # "Removed"
        /\ ~cleanedUp

CleanedUpImpliesGone ==
    cleanedUp => (worktree # "Present" /\ ref # "Present")

NoReuseOfCommittedTask ==
    result # "None" => (dir = "Committed" /\ activeLock # "Held")

AtMostOnceNotification ==
    wakeCount <= 1

NoLostCompletion ==
    result # "None" =>
        \/ (runState = "CompletedPendingWake" /\ wakeQueued /\ wakeCount = 0)
        \/ (runState = "Notified" /\ ~wakeQueued /\ wakeCount = 1)

CancelWins ==
    ((outcomeClaim = "Cancel" \/ cancelRequested) /\ result # "None") => result = "Cancelled"

LatchOnlyFromCommit ==
    latch => (outcomeClaim = "Cancel" /\ cancelRequested)

PendingNeverCommitted ==
    (cancelPending /\ ~cancelRequested) => ~latch

ResultImmutable ==
    [][result # "None" => result' = result]_vars

NotIdempotentCleanupAfterCrash ==
    ~(cleanupCrashed /\ cleanedUp)

NotBackgroundedWakeDelivered ==
    ~(wasBackgrounded /\ result # "None" /\ runState = "Notified" /\ wakeCount = 1)

NotPendingAfterFinish ==
    ~(outcomeClaim = "Finish" /\ result # "None" /\ cancelPending)

====
