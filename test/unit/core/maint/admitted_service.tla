--------------------------- MODULE admitted_service ---------------------------
(*
 * Model of the maintenance scheduling rule of src/core/maint (sched_pick.c, sched.c, step.c) for one database:
 * a stream of urgent (P0) requests that may arrive at every turn, and N ordinary keys admitted together (the cut),
 * some of them derived refreshes that need the one derived execution permit, each needing up to Q productive quanta.
 *
 *   - Urgent work goes first. With two workers one is reserved for it; when no urgent request waits that worker
 *     may serve the first eligible ordinary key too, under the same permits. With one worker every FairEvery-th
 *     claim serves the ordinary queue (the urgent burst quota).
 *   - Ordinary keys are served oldest first. A key that needs more quanta after its committed one goes to the tail;
 *     new demand for a waiting key coalesces into it without moving it.
 *   - A dispatched claim is never re-arbitrated: it commits its quantum before an urgent request can interrupt it.
 *
 * Checked: every grant spends one remaining quantum, at most one derived claim runs, every key of the cut
 * completes within Bound turns, and a waiting key is granted again within TurnBound turns: N - 1 with two workers,
 * N * FairEvery - 1 with one. The derived permit goes to the oldest waiting derived key, so when the idle worker
 * passes a derived head that waits for the permit (Pass) it only spends capacity that would idle: the passed key
 * still waits at most N - 1 turns, though it sees up to 2 (N - 1) grants to others instead of N - 1.
 *
 * Counterexample controls: BugMode = "rearbitrate" picks by age but lets the step veto the pick (BUSY, no progress)
 * while a key of a higher raw tier waits, as the scheduler did; TLC finds the livelock as a broken bound.
 * BugMode = "keep_place" puts a continuation back in its place instead of at the tail; TLC finds a key that waits
 * longer than TurnBound turns.
 *
 * Run: java -cp tla2tools.jar tlc2.TLC -config admitted_service.cfg admitted_service.tla (and the _no_pass and
 * _one_worker cfgs; _rearbitrate must report "Invariant Drained is violated" and _keep_place "Invariant TurnsWithin
 * is violated").
 *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    N,          \* ordinary keys 1..N; key 1 has the higher raw tier and is the youngest
    Q,          \* productive quanta a key needs at most when admitted
    Extra,      \* quanta new demand may coalesce into waiting keys after the cut
    Derived,    \* the keys that are derived refreshes (they share one execution permit)
    Workers,    \* 1 or 2
    FairEvery,  \* one worker: every FairEvery-th claim serves the ordinary queue
    Pass,       \* the idle worker may take a key behind a derived head that waits for the permit
    BugMode     \* "none", "rearbitrate" or "keep_place"

Keys == 1..N
Work == N * Q + Extra
Bound == IF Workers = 1 THEN Work * FairEvery ELSE Work
TurnBound == IF Workers = 1 THEN N * FairEvery - 1 ELSE N - 1
GrantBound == IF Workers >= 2 /\ Pass THEN 2 * (N - 1) ELSE N - 1

VARIABLES
    queue,      \* FIFO of waiting ordinary keys
    left,       \* left[k]: quanta key k still needs
    urgent,     \* an urgent request waits
    claims,     \* claims of the single worker so far (urgent burst quota)
    turn,
    grants,     \* productive grants to ordinary keys
    waited,     \* waited[k]: grants to other keys since k was last granted
    age,        \* age[k]: turns since k was admitted or last granted
    running,    \* derived claims running in this turn
    extra,      \* quanta coalesced so far
    total       \* ghost: quanta admitted and coalesced

vars == <<queue, left, urgent, claims, turn, grants, waited, age, running, extra, total>>

Sum(f) == LET S[s \in SUBSET Keys] == IF s = {} THEN 0 ELSE LET k == CHOOSE x \in s : TRUE IN f[k] + S[s \ {k}] IN S[Keys]

Init ==
    /\ queue = [i \in 1..N |-> IF i < N THEN i + 1 ELSE 1]
    /\ left \in [Keys -> 1..Q]
    /\ urgent \in BOOLEAN
    /\ claims = 0
    /\ turn = 0
    /\ grants = 0
    /\ waited = [k \in Keys |-> 0]
    /\ age = [k \in Keys |-> 0]
    /\ running = 0
    /\ extra = 0
    /\ total = Sum(left)

Higher(k) == k = 1
Vetoed(q, k) == BugMode = "rearbitrate" /\ ~Higher(k) /\ \E i \in 1..Len(q) : Higher(q[i])
Remove(q, i) == SubSeq(q, 1, i - 1) \o SubSeq(q, i + 1, Len(q))
Members(q) == {q[i] : i \in 1..Len(q)}

\* The first key of q a worker may take when derived claims already run: the oldest eligible one, or 0
FirstEligible(q, derived) ==
    LET ok == {i \in 1..Len(q) : q[i] \notin Derived \/ derived = 0}
    IN IF ok = {} THEN 0 ELSE CHOOSE i \in ok : \A j \in ok : i <= j

\* One productive quantum for position i of q: tail reinsertion while the key needs more
Granted(q, i, l) ==
    LET k == q[i] IN
    [queue |-> IF l[k] = 1 THEN Remove(q, i) ELSE IF BugMode = "keep_place" THEN q ELSE Append(Remove(q, i), k),
     left |-> [l EXCEPT ![k] = @ - 1], key |-> k]

\* The grants of one turn: the service worker, then the idle urgent worker, each on the oldest eligible key
TurnGrants(q, l, helpers) ==
    LET i1 == FirstEligible(q, 0)
        g1 == IF i1 > 0 /\ ~Vetoed(q, q[i1]) THEN Granted(q, i1, l) ELSE [queue |-> q, left |-> l, key |-> 0]
        d1 == IF g1.key \in Derived THEN 1 ELSE 0
        q2 == IF Pass THEN g1.queue ELSE SubSeq(g1.queue, 1, IF g1.queue = <<>> THEN 0 ELSE 1)
        i2 == IF helpers THEN FirstEligible(q2, d1) ELSE 0
        g2 == IF i2 > 0 /\ ~Vetoed(g1.queue, g1.queue[i2]) /\ (g1.key = 0 \/ g1.queue[i2] # g1.key)
              THEN Granted(g1.queue, i2, g1.left) ELSE [queue |-> g1.queue, left |-> g1.left, key |-> 0]
    IN [queue |-> g2.queue, left |-> g2.left, keys |-> {g1.key, g2.key} \ {0},
        derived |-> d1 + (IF g2.key \in Derived THEN 1 ELSE 0)]

Serves == Workers >= 2 \/ ~urgent \/ (claims + 1) % FairEvery = 0

Next ==
    /\ queue # <<>>
    /\ turn < Bound + 1
    /\ \E helpers \in BOOLEAN :
        LET t == IF Serves THEN TurnGrants(queue, left, helpers /\ Workers >= 2 /\ ~urgent)
                 ELSE [queue |-> queue, left |-> left, keys |-> {}, derived |-> 0]
        IN /\ queue' = t.queue
           /\ left' = t.left
           /\ grants' = grants + Cardinality(t.keys)
           /\ running' = t.derived
           /\ waited' = [k \in Keys |-> IF k \in t.keys \/ k \notin Members(t.queue) THEN 0
                                        ELSE waited[k] + Cardinality(t.keys)]
           /\ age' = [k \in Keys |-> IF k \in t.keys \/ k \notin Members(t.queue) THEN 0 ELSE age[k] + 1]
    /\ claims' = claims + 1
    /\ turn' = turn + 1
    /\ urgent' \in BOOLEAN
    /\ UNCHANGED <<extra, total>>

\* New demand for a waiting key coalesces into it without moving it
Coalesce ==
    /\ turn < Bound + 1
    /\ extra < Extra
    /\ \E k \in Members(queue) : left' = [left EXCEPT ![k] = @ + 1]
    /\ extra' = extra + 1
    /\ total' = total + 1
    /\ UNCHANGED <<queue, urgent, claims, turn, grants, waited, age, running>>

Spec == Init /\ [][Next \/ Coalesce]_vars


TypeOK == left \in [Keys -> 0..(Q + Extra)] /\ turn \in 0..(Bound + 1) /\ running \in 0..1

\* A key in the queue still needs work, and a finished one left it
QueueIsWork == \A k \in Keys : (k \in Members(queue)) = (left[k] > 0)

\* One derived execution permit
OneDerived == running <= 1

\* Every grant spends one quantum of the admitted and coalesced work
WorkFalls == grants + Sum(left) = total

\* All admitted keys complete within the bound, coalesced demand included
Drained == turn >= Bound => queue = <<>>

\* A waiting key is granted again within TurnBound turns
TurnsWithin == \A k \in Keys : age[k] <= TurnBound

\* A waiting key sees at most GrantBound grants to others before its own
GrantsWithin == \A k \in Keys : waited[k] <= GrantBound
==============================================================================
