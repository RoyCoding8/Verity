---- MODULE ApprovalInduction ----
EXTENDS Approval

FreshMap == [a \in Attempts |-> Fresh]

RefChoices(attempt, headBranch, ref) ==
    LET other == "external" IN
    CASE attempt.phase = "readTarget" /\ ref = "target" -> Oids
      [] attempt.phase = "cas" /\ ref = "target" -> {attempt.expected, other}
      [] attempt.phase = "head" /\ ref = headBranch -> {attempt.expected, other}
      [] attempt.phase = "merge" /\ ref = headBranch -> {attempt.expected, attempt.merged, other}
      [] OTHER -> {"base"}

VARIABLES tracked, checked
IndState == <<State, tracked, checked>>

IndInit ==
    /\ checked = FALSE
    /\ tracked \in Attempts
    /\ mode \in Modes
    /\ attempts \in {[FreshMap EXCEPT ![tracked] = t]: t \in AttemptShapes(tracked)}
    /\ environmentAction \in {"none", "advance", "switch", "edit"}
    /\ branch \in Branches
    /\ away \in IF branch = "target" THEN {FALSE} ELSE BOOLEAN
    /\ IndInvFor(tracked)
    /\ LET attempt == attempts[tracked] IN
       \E target \in RefChoices(attempt, branch, "target"),
          other \in RefChoices(attempt, branch, "other"):
          refs = [r \in Branches |-> IF r = "target" THEN target ELSE other]
    /\ LET head == refs[branch]
           other == IF head = "base" THEN "external" ELSE "base"
           clean == <<head, "clean">>
           affected == <<head, "affected">>
           unrelated == <<head, "unrelated">>
           offHead == <<other, "clean">>
           options == IF attempts[tracked].phase = "merge"
                      THEN {<<clean, clean>>, <<affected, clean>>, <<clean, affected>>,
                            <<offHead, clean>>, <<clean, offHead>>, <<unrelated, unrelated>>}
                      ELSE {<<clean, clean>>, <<affected, clean>>}
       IN \E pair \in options: index = pair[1] /\ disk = pair[2]
    /\ LET records == IF attempts[tracked].phase = "load" THEN Records ELSE {NoRecord}
       IN handoffs \in {[[a \in Attempts |-> NoRecord] EXCEPT ![Slot(tracked)] = r]: r \in records}
    /\ published = {}
    /\ event = Event("env", "initial", <<>>)
    /\ TypeOK

IndNext == ~checked /\ Next /\ checked' = TRUE /\ UNCHANGED tracked
IndCheck == TypeOK /\ IndInvFor(tracked)
====
