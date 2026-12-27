---------------------------- MODULE lease_floor ----------------------------
(*
 * TLA+ safety model of the lock-free TID vblock lease slot protocol shared by
 * rust/crates/sift-shm/src/lease.rs, rust/crates/sift-shm/src/tid_lease.rs, and src/core/shm/lease_slot.h.
 *
 * Models concurrent writers (reserve -> seq++ -> locator -> lo=0 -> publish,
 * vblock allocation + lo update, idle, wake, release) overlapping a floor
 * reader (sample nextVb, then seqlock-guarded slot scan + idle retirement).
 *
 * Safety invariants:
 *   - ActiveSlotValid: an active writer's slot is never stolen, retired, or
 *     given a lo bound above its active vblock.
 *   - SafeFloor: a completed floor scan for TargetRel never returns a floor
 *     above the vblock of any writer that held that vblock throughout the scan.
 *
 * Counterexample control:
 *   Set BugMode = "skip_retire_cas" in a control cfg to verify TLC catches an
 *   unsafe retirement that clobbers a woken writer and produces an unsafe floor.
 *)
EXTENDS Naturals

CONSTANTS
    Writers,        \* set of writer IDs, e.g. {1, 2}
    Slots,          \* set of slot indices, e.g. {1, 2}
    Rels,           \* set of relation IDs, e.g. {1, 2}
    TargetRel,      \* relation scanned by the floor reader, e.g. 1
    MaxSeq,         \* bound on per-slot sequence counter
    MaxVb,          \* bound on monotonic vblock cursor
    BugMode         \* "none" or "skip_retire_cas"

Min(a, b) == IF a <= b THEN a ELSE b

\* Owner encodings (uniform 2-tuple representation for TLC comparability)
FREE      == <<"FREE", 0>>
CLAIMING  == <<"CLAIMING", 0>>
Active(w) == <<"ACTIVE", w>>
Idle(w)   == <<"IDLE", w>>

IsIdle(o) == o[1] = "IDLE"

OwnerValues ==
    {FREE, CLAIMING} \union {Active(w) : w \in Writers} \union {Idle(w) : w \in Writers}

VARIABLES
    \* Shared slot state (inline / dynamic slots)
    slotSeq,        \* [Slots -> 0..MaxSeq]
    slotOwner,      \* [Slots -> OwnerValues]
    slotLoc,        \* [Slots -> Rels \union {0}]
    slotLo,         \* [Slots -> 0..MaxVb]
    nextVb,         \* monotonic vblock allocation cursor (1..MaxVb)

    \* Writer local state
    wPc,            \* [Writers -> {"none", "seq_inc", "loc_set", "lo_zero", "publish",
                    \*              "active", "holding", "idled", "rel_zero"}]
    wRel,           \* [Writers -> Rels \union {0}]
    wSlot,          \* [Writers -> Slots \union {0}]
    wSeq,           \* [Writers -> 0..MaxSeq]
    wActiveVb,      \* [Writers -> 0..MaxVb] (0 when not holding an unflushed vblock)

    \* Floor reader local state (scanning TargetRel)
    rPc,            \* "idle" | "read_seq1" | "read_owner" | "read_loc" | "read_lo" |
                    \* "check_seq2" | "retire_cas" | "retire_zero" | "done"
    rRemaining,     \* subset of Slots not yet finished in current scan
    rSlot,          \* current slot being observed (0 when idle/done)
    rSeq1,          \* first observed seq
    rOwner,         \* observed owner
    rLoc,           \* observed locator
    rLo,            \* observed lo
    rFloor,         \* running minimum floor
    rPinned         \* [Writers -> 0..MaxVb]: ghost snapshot of active TargetRel writers at scan start

vars == <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
          wPc, wRel, wSlot, wSeq, wActiveVb,
          rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

TypeOK ==
    /\ slotSeq \in [Slots -> 0..MaxSeq]
    /\ slotOwner \in [Slots -> OwnerValues]
    /\ slotLoc \in [Slots -> Rels \union {0}]
    /\ slotLo \in [Slots -> 0..MaxVb]
    /\ nextVb \in 1..MaxVb
    /\ wPc \in [Writers -> {"none", "seq_inc", "loc_set", "lo_zero", "publish",
                            "active", "holding", "idled", "rel_zero"}]
    /\ wRel \in [Writers -> Rels \union {0}]
    /\ wSlot \in [Writers -> Slots \union {0}]
    /\ wSeq \in [Writers -> 0..MaxSeq]
    /\ wActiveVb \in [Writers -> 0..MaxVb]
    /\ rPc \in {"idle", "read_seq1", "read_owner", "read_loc", "read_lo",
                "check_seq2", "retire_cas", "retire_zero", "done"}
    /\ rRemaining \subseteq Slots
    /\ rSlot \in Slots \union {0}
    /\ rSeq1 \in 0..MaxSeq
    /\ rOwner \in OwnerValues
    /\ rLoc \in Rels \union {0}
    /\ rLo \in 0..MaxVb
    /\ rFloor \in 0..MaxVb
    /\ rPinned \in [Writers -> 0..MaxVb]

Init ==
    /\ slotSeq = [s \in Slots |-> 0]
    /\ slotOwner = [s \in Slots |-> FREE]
    /\ slotLoc = [s \in Slots |-> 0]
    /\ slotLo = [s \in Slots |-> 0]
    /\ nextVb = 1
    /\ wPc = [w \in Writers |-> "none"]
    /\ wRel = [w \in Writers |-> 0]
    /\ wSlot = [w \in Writers |-> 0]
    /\ wSeq = [w \in Writers |-> 0]
    /\ wActiveVb = [w \in Writers |-> 0]
    /\ rPc = "idle"
    /\ rRemaining = {}
    /\ rSlot = 0
    /\ rSeq1 = 0
    /\ rOwner = FREE
    /\ rLoc = 0
    /\ rLo = 0
    /\ rFloor = 0
    /\ rPinned = [w \in Writers |-> 0]

\* ---------------- Writer actions ----------------

\* Step 1 of acquire: reserve a FREE or IDLE slot via CAS -> CLAIMING
WriterReserve(w, s, r) ==
    /\ wPc[w] = "none"
    /\ slotSeq[s] < MaxSeq
    /\ (slotOwner[s] = FREE \/ IsIdle(slotOwner[s]))
    /\ slotOwner' = [slotOwner EXCEPT ![s] = CLAIMING]
    /\ wPc' = [wPc EXCEPT ![w] = "seq_inc"]
    /\ wRel' = [wRel EXCEPT ![w] = r]
    /\ wSlot' = [wSlot EXCEPT ![w] = s]
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb, wSeq, wActiveVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Step 2 of acquire: increment seq
WriterBumpSeq(w) ==
    /\ wPc[w] = "seq_inc"
    /\ LET s == wSlot[w]
           newSeq == slotSeq[s] + 1
       IN /\ slotSeq' = [slotSeq EXCEPT ![s] = newSeq]
          /\ wSeq' = [wSeq EXCEPT ![w] = newSeq]
          /\ wPc' = [wPc EXCEPT ![w] = "loc_set"]
    /\ UNCHANGED <<slotOwner, slotLoc, slotLo, nextVb, wRel, wSlot, wActiveVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Step 3 of acquire: relaxed locator store
WriterWriteLoc(w) ==
    /\ wPc[w] = "loc_set"
    /\ slotLoc' = [slotLoc EXCEPT ![wSlot[w]] = wRel[w]]
    /\ wPc' = [wPc EXCEPT ![w] = "lo_zero"]
    /\ UNCHANGED <<slotSeq, slotOwner, slotLo, nextVb, wRel, wSlot, wSeq, wActiveVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Step 4 of acquire: reset lo = 0
WriterWriteLoZero(w) ==
    /\ wPc[w] = "lo_zero"
    /\ slotLo' = [slotLo EXCEPT ![wSlot[w]] = 0]
    /\ wPc' = [wPc EXCEPT ![w] = "publish"]
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, nextVb, wRel, wSlot, wSeq, wActiveVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Step 5 of acquire: write barrier + publish owner = Active(w)
WriterPublish(w) ==
    /\ wPc[w] = "publish"
    /\ slotOwner' = [slotOwner EXCEPT ![wSlot[w]] = Active(w)]
    /\ wPc' = [wPc EXCEPT ![w] = "active"]
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb, wRel, wSlot, wSeq, wActiveVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Active writer allocates a vblock from nextVb and sets slotLo = vb (when lo was 0)
WriterAllocVb(w) ==
    /\ wPc[w] = "active"
    /\ nextVb < MaxVb
    /\ LET s == wSlot[w]
           vb == nextVb
       IN /\ nextVb' = nextVb + 1
          /\ slotLo' = [slotLo EXCEPT ![s] = IF @ = 0 THEN vb ELSE Min(@, vb)]
          /\ wActiveVb' = [wActiveVb EXCEPT ![w] = vb]
          /\ wPc' = [wPc EXCEPT ![w] = "holding"]
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, wRel, wSlot, wSeq,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Writer finishes batch and marks slot IDLE (clearing active vblock first)
WriterMarkIdle(w) ==
    /\ wPc[w] \in {"active", "holding"}
    /\ slotOwner' = [slotOwner EXCEPT ![wSlot[w]] = Idle(w)]
    /\ wActiveVb' = [wActiveVb EXCEPT ![w] = 0]
    /\ wPc' = [wPc EXCEPT ![w] = "idled"]
    /\ rPinned' = [rPinned EXCEPT ![w] = 0]
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb, wRel, wSlot, wSeq,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor>>

\* Idle writer attempts to wake: succeeds iff seq matches and owner is still Idle(w)
WriterWake(w) ==
    /\ wPc[w] = "idled"
    /\ LET s == wSlot[w]
       IN IF slotSeq[s] = wSeq[w] /\ slotOwner[s] = Idle(w)
          THEN /\ slotOwner' = [slotOwner EXCEPT ![s] = Active(w)]
               /\ wPc' = [wPc EXCEPT ![w] = "active"]
               /\ UNCHANGED <<wRel, wSlot, wSeq>>
          ELSE /\ wPc' = [wPc EXCEPT ![w] = "none"]
               /\ wRel' = [wRel EXCEPT ![w] = 0]
               /\ wSlot' = [wSlot EXCEPT ![w] = 0]
               /\ wSeq' = [wSeq EXCEPT ![w] = 0]
               /\ UNCHANGED slotOwner
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb, wActiveVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Writer begins release: check seq, CAS Active(w) or Idle(w) -> CLAIMING
WriterReleaseStart(w) ==
    /\ wPc[w] \in {"active", "holding", "idled"}
    /\ LET s == wSlot[w]
       IN IF slotSeq[s] = wSeq[w] /\ slotOwner[s] \in {Active(w), Idle(w)}
          THEN /\ slotOwner' = [slotOwner EXCEPT ![s] = CLAIMING]
               /\ wActiveVb' = [wActiveVb EXCEPT ![w] = 0]
               /\ rPinned' = [rPinned EXCEPT ![w] = 0]
               /\ wPc' = [wPc EXCEPT ![w] = "rel_zero"]
               /\ UNCHANGED <<wRel, wSlot, wSeq>>
          ELSE /\ wActiveVb' = [wActiveVb EXCEPT ![w] = 0]
               /\ rPinned' = [rPinned EXCEPT ![w] = 0]
               /\ wPc' = [wPc EXCEPT ![w] = "none"]
               /\ wRel' = [wRel EXCEPT ![w] = 0]
               /\ wSlot' = [wSlot EXCEPT ![w] = 0]
               /\ wSeq' = [wSeq EXCEPT ![w] = 0]
               /\ UNCHANGED slotOwner
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor>>

\* Writer finishes release: write barrier + owner = FREE
WriterReleaseFinish(w) ==
    /\ wPc[w] = "rel_zero"
    /\ slotOwner' = [slotOwner EXCEPT ![wSlot[w]] = FREE]
    /\ wPc' = [wPc EXCEPT ![w] = "none"]
    /\ wRel' = [wRel EXCEPT ![w] = 0]
    /\ wSlot' = [wSlot EXCEPT ![w] = 0]
    /\ wSeq' = [wSeq EXCEPT ![w] = 0]
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb, wActiveVb,
                   rPc, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* ---------------- Floor reader actions ----------------

\* Start floor scan: sample nextVb before scanning any slot
ReaderStart ==
    /\ rPc = "idle"
    /\ rFloor' = nextVb
    /\ rPinned' = [w \in Writers |-> IF wRel[w] = TargetRel THEN wActiveVb[w] ELSE 0]
    /\ rRemaining' = Slots
    /\ rSlot' = 0
    /\ rPc' = "read_seq1"
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rSeq1, rOwner, rLoc, rLo>>

\* Pick a remaining slot (or stay on current slot on retry) and read seq
ReaderReadSeq1(s) ==
    /\ rPc = "read_seq1"
    /\ IF rSlot = 0 THEN s \in rRemaining ELSE s = rSlot
    /\ rSlot' = s
    /\ rSeq1' = slotSeq[s]
    /\ rPc' = "read_owner"
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rRemaining, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Read owner; if FREE, slot is done
ReaderReadOwner ==
    /\ rPc = "read_owner"
    /\ LET o == slotOwner[rSlot]
       IN IF o = FREE
          THEN /\ rRemaining' = rRemaining \ {rSlot}
               /\ rSlot' = 0
               /\ rPc' = IF rRemaining \ {rSlot} = {} THEN "done" ELSE "read_seq1"
               /\ UNCHANGED rOwner
          ELSE /\ rOwner' = o
               /\ rPc' = "read_loc"
               /\ UNCHANGED <<rRemaining, rSlot>>
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rSeq1, rLoc, rLo, rFloor, rPinned>>

\* Read locator (relaxed)
ReaderReadLoc ==
    /\ rPc = "read_loc"
    /\ rLoc' = slotLoc[rSlot]
    /\ rPc' = "read_lo"
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rRemaining, rSlot, rSeq1, rOwner, rLo, rFloor, rPinned>>

\* Read lo
ReaderReadLo ==
    /\ rPc = "read_lo"
    /\ rLo' = slotLo[rSlot]
    /\ rPc' = "check_seq2"
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rRemaining, rSlot, rSeq1, rOwner, rLoc, rFloor, rPinned>>

\* Validate seq2 and owner /= CLAIMING; retire idle match or fold active lo
ReaderCheckSeq2 ==
    /\ rPc = "check_seq2"
    /\ IF rOwner = CLAIMING \/ slotSeq[rSlot] /= rSeq1
       THEN /\ rPc' = "read_seq1"
            /\ UNCHANGED <<rRemaining, rSlot, rFloor>>
       ELSE IF rLoc = TargetRel /\ IsIdle(rOwner)
            THEN /\ rPc' = "retire_cas"
                 /\ UNCHANGED <<rRemaining, rSlot, rFloor>>
            ELSE /\ rFloor' = IF rLoc = TargetRel THEN Min(rFloor, rLo) ELSE rFloor
                 /\ rRemaining' = rRemaining \ {rSlot}
                 /\ rSlot' = 0
                 /\ rPc' = IF rRemaining \ {rSlot} = {} THEN "done" ELSE "read_seq1"
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rSeq1, rOwner, rLoc, rLo, rPinned>>

\* Retire matching idle slot via CAS -> CLAIMING (or buggy unconditional write in control)
ReaderRetireCas ==
    /\ rPc = "retire_cas"
    /\ IF BugMode = "skip_retire_cas"
       THEN /\ slotOwner' = [slotOwner EXCEPT ![rSlot] = CLAIMING]
            /\ rPc' = "retire_zero"
       ELSE IF slotOwner[rSlot] = rOwner
            THEN /\ slotOwner' = [slotOwner EXCEPT ![rSlot] = CLAIMING]
                 /\ rPc' = "retire_zero"
            ELSE /\ rPc' = "read_seq1"
                 /\ UNCHANGED slotOwner
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Complete retirement: write barrier + owner = FREE
ReaderRetireZero ==
    /\ rPc = "retire_zero"
    /\ slotOwner' = [slotOwner EXCEPT ![rSlot] = FREE]
    /\ rRemaining' = rRemaining \ {rSlot}
    /\ rSlot' = 0
    /\ rPc' = IF rRemaining \ {rSlot} = {} THEN "done" ELSE "read_seq1"
    /\ UNCHANGED <<slotSeq, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rSeq1, rOwner, rLoc, rLo, rFloor, rPinned>>

\* Reset reader so subsequent floor scans can interleave
ReaderFinish ==
    /\ rPc = "done"
    /\ rPc' = "idle"
    /\ rPinned' = [w \in Writers |-> 0]
    /\ UNCHANGED <<slotSeq, slotOwner, slotLoc, slotLo, nextVb,
                   wPc, wRel, wSlot, wSeq, wActiveVb, rRemaining, rSlot, rSeq1, rOwner, rLoc, rLo, rFloor>>

Next ==
    \/ \E w \in Writers, s \in Slots, r \in Rels : WriterReserve(w, s, r)
    \/ \E w \in Writers :
           \/ WriterBumpSeq(w)
           \/ WriterWriteLoc(w)
           \/ WriterWriteLoZero(w)
           \/ WriterPublish(w)
           \/ WriterAllocVb(w)
           \/ WriterMarkIdle(w)
           \/ WriterWake(w)
           \/ WriterReleaseStart(w)
           \/ WriterReleaseFinish(w)
    \/ ReaderStart
    \/ \E s \in Slots : ReaderReadSeq1(s)
    \/ ReaderReadOwner
    \/ ReaderReadLoc
    \/ ReaderReadLo
    \/ ReaderCheckSeq2
    \/ ReaderRetireCas
    \/ ReaderRetireZero
    \/ ReaderFinish

Spec == Init /\ [][Next]_vars

\* ---------------- Safety Invariants ----------------

ActiveSlotValid ==
    \A w \in Writers :
        wActiveVb[w] > 0 =>
            /\ wSlot[w] \in Slots
            /\ slotOwner[wSlot[w]] = Active(w)
            /\ slotLoc[wSlot[w]] = wRel[w]
            /\ slotSeq[wSlot[w]] = wSeq[w]
            /\ slotLo[wSlot[w]] <= wActiveVb[w]

SafeFloor ==
    (rPc = "done") =>
        \A w \in Writers :
            (rPinned[w] > 0) => (rFloor <= rPinned[w])

=============================================================================
