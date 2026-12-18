-------------------------- MODULE scope_staged_build --------------------------
(*
 * TLA+ model of the budgeted refresh of a sift_scope summary
 * (src/col/f2/scope/am.c scope_build, refresh.c, budget.c).
 *
 * The base is a log of parts; each part carries one map-measure key. The root
 * summary is readable at every step and covers a set of parts under a shape (the
 * keys it stores). A part whose key is outside the shape of a summary cannot be
 * added to it incrementally. Then a staged build starts: it fixes its frontier
 * (the newest part at its start), takes its shape from every part of that
 * frontier, and summarizes at most Budget parts per step. A staged build only
 * absorbs parts of its frontier; it publishes its summary as the new root once
 * it covers the frontier. ack is the part the published root is known to cover
 * up to (0: behind, the next step refreshes again). A step that does not commit
 * (cancellation, crash, a new backend) changes nothing, so it is a stutter.
 *
 * Properties:
 *   - NoLostEdits: the root covers every part up to ack.
 *   - Monotonic: the published coverage never shrinks; ack never goes back
 *     except to 0 (behind); a staged build never loses covered parts or moves
 *     its frontier, and never restarts.
 *   - Settles: once inserts stop, the refresh reaches DONE (ack covers the log
 *     and no staged build is left).
 *
 * Counterexample control: BugMode = "prefix_shape" takes the shape of a staged
 * build from its first slice and absorbs parts past its frontier (the behaviour
 * before the fix); TLC then finds a restart and a run that never settles.
 *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    Keys,       \* map-measure keys a part can carry, e.g. {"p", "r"}
    MaxParts,   \* bound on the parts inserted
    Budget,     \* parts one step can summarize
    BugMode     \* "none" or "prefix_shape"

VARIABLES
    log,        \* log[g]: the key of part g
    root,       \* [cov |-> covered parts, shape |-> stored keys]
    ack,        \* newest part the root is acknowledged to cover, 0 when behind
    staged      \* [active, cov, shape, frontier]

vars == <<log, root, ack, staged>>

Gens == 1..Len(log)
KeysOf(S) == {log[g] : g \in S}
Take(S, n) == {g \in S : Cardinality({h \in S : h < g}) < n}
Idle == [active |-> FALSE, cov |-> {}, shape |-> {}, frontier |-> 0]

Init ==
    /\ log = <<>>
    /\ root = [cov |-> {}, shape |-> {}]
    /\ ack = 0
    /\ staged = Idle

Insert(k) ==
    /\ Len(log) < MaxParts
    /\ log' = Append(log, k)
    /\ UNCHANGED <<root, ack, staged>>

\* Publishes summary s; parts past what it covers wait for the next step
Publish(s) ==
    /\ root' = [cov |-> s.cov, shape |-> s.shape]
    /\ staged' = Idle
    /\ ack' = IF s.cov = Gens THEN Len(log) ELSE 0

\* A staged build over every part, its shape taken from the frontier (or from its first slice under the bug)
Start ==
    LET slice == Take(Gens, Budget)
        s == [active |-> TRUE, cov |-> slice, frontier |-> Len(log),
              shape |-> IF BugMode = "prefix_shape" THEN KeysOf(slice) ELSE KeysOf(Gens)]
    IN IF slice = Gens THEN Publish(s) ELSE /\ staged' = s /\ UNCHANGED <<root, ack>>

Continue ==
    LET open == {g \in Gens \ staged.cov : BugMode = "prefix_shape" \/ g <= staged.frontier}
        slice == Take(open, Budget)
        s == [staged EXCEPT !.cov = @ \cup slice]
    IN IF ~(KeysOf(slice) \subseteq staged.shape) THEN Start
       ELSE IF slice = open THEN Publish(s)
       ELSE /\ staged' = s /\ UNCHANGED <<root, ack>>

Refresh ==
    LET open == Gens \ root.cov
        slice == Take(open, Budget)
    IN IF open = {} THEN /\ ack' = Len(log) /\ UNCHANGED <<root, staged>>
       ELSE IF KeysOf(open) \subseteq root.shape
            THEN /\ root' = [root EXCEPT !.cov = @ \cup slice]
                 /\ ack' = IF slice = open THEN Len(log) ELSE 0
                 /\ UNCHANGED staged
       ELSE Start

Step ==
    /\ IF staged.active THEN Continue ELSE Refresh
    /\ UNCHANGED log

Next == (\E k \in Keys : Insert(k)) \/ Step

Spec == Init /\ [][Next]_vars /\ WF_vars(Step)

TypeOK ==
    /\ root.cov \subseteq Gens /\ staged.cov \subseteq Gens
    /\ ack \in 0..Len(log) /\ staged.frontier \in 0..Len(log)

NoLostEdits == 1..ack \subseteq root.cov

Monotonic ==
    [][/\ root.cov \subseteq root'.cov
       /\ ack' = 0 \/ ack' >= ack
       /\ staged.active /\ staged'.active =>
            staged.cov \subseteq staged'.cov /\ staged'.frontier = staged.frontier]_vars

Done == ~staged.active /\ ack = Len(log) /\ root.cov = Gens

Settles == (Len(log) = MaxParts) ~> Done
=============================================================================
