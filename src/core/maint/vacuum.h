/*
 * core/maint/vacuum.h - what sift.vacuum_rewrite_limit means to a VACUUM, in one place (0 is unlimited in every format), and when the cleanup of an index runs.
 */
#ifndef SIFT_MAINT_VACUUM_H
#define SIFT_MAINT_VACUUM_H

#include "postgres.h"

#include "access/genam.h"
#include "utils/snapmgr.h"

/* The limit in bytes whoever asks, UINT64_MAX for 0: the size of a step that holds a lock (the rounds of the space step, the partitions of a rewrite), which an explicit limit bounds in any process */
extern uint64 sift_vacuum_rewrite_cap(void);

/* The bytes of rewriting a VACUUM pass may start: only an autovacuum worker that is not freezing is held to the limit; VACUUM FREEZE, anti-wraparound and a VACUUM someone runs are never cut short */
extern uint64 sift_vacuum_rewrite_budget(bool aggressive);

/* Says (DEBUG1; INFO for VACUUM VERBOSE) that the limit stopped a pass with work left, so that the work that waits for the next pass leaves a trace */
extern void sift_vacuum_say_deferred(int message_level, uint64 written);

/*
 * A step of the cleanup of a sift index that needs a transaction id (the space step, which locks the index exclusively; the re-baseline of a Format 1 tombstone log): when VACUUM calls the
 * cleanup in parallel mode, where none can be assigned, the step is owed (true) to the pre-commit of the transaction of its table (core/maint/vacuum_owed.c), which then updates the size in the
 * index's pg_class row; the rest of the cleanup runs where VACUUM calls it
 */
typedef void (*SiftVacuumSpace) (Relation index, const void *arg, int message_level);
extern bool sift_vacuum_owes(IndexVacuumInfo *info, SiftVacuumSpace space, const void *arg);

/* Parallel VACUUM cleanup has no active snapshot: GetActiveSnapshot aborts and a new query snapshot is refused. */
extern bool sift_vacuum_snapshot_blocked(void);

/*
 * The snapshot a maintenance read may use. Outside a parallel operation, latest is GetLatestSnapshot and otherwise the active or transaction snapshot.
 * In parallel mode only the active snapshot is legal; NULL when there is none (sift_vacuum_defer runs the read at pre-commit).
 */
extern Snapshot sift_vacuum_maint_snap(bool latest);

/* Queue space for that pre-commit when the leader has no snapshot (true). A parallel worker does not queue. */
extern bool sift_vacuum_defer(IndexVacuumInfo *info, SiftVacuumSpace space, const void *arg);

#endif
