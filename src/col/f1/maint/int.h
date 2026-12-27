/*
 * col/f1/maint/int.h - what the files of the maintenance share
 * the statics one file of the maintenance calls from another
 */
#ifndef SIFT_COL_MAINT_INT_H
#define SIFT_COL_MAINT_INT_H

#include "col/f1/build.h"
#include "col/f1/conn/conn.h"
#include "col/scope/scope.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/ffi.h"

/*
 * col/f1/maint/maint.c - promotion, merge, VACUUM, the maintenance worker and the SQL functions of sift_col indexes.
 * The lock, the directory switch, the room, back-pressure, VACUUM and SQL control flow and the sweep are those of bm25/maint.c
 * (sift_mops_*); what this file supplies in col_ops is a column segment: how a sealed one is promoted and how segments are merged.
 *
 * Intentional differences from the BM25 maintenance (bm25/maint.c), kept so the behaviour of sift_col stays what it was:
 * - a step holds the maintenance lock exclusively, not in RowExclusiveLock with claims on its segments: one step of the index at a time;
 * - a step is not run in a subtransaction: an ERROR goes on to the caller (a worker records it, sift_maint_worker_failed, for the backoff of the shared
 *   flow and sift.workers; the other callers see it) and there is no segment another step could have claimed (busy stays 0);
 * - the policy has no goals: background, VACUUM and explicit merges pick alike; VACUUM merges until the policy asks for none or the rewrite limit is reached;
 * - the worker runs in one transaction until nothing is left to do; VACUUM merges to a fixed point only up to sift.vacuum_rewrite_limit;
 * - nothing starts a rewrite of the index (maint_rewrite_due, maint_pick_rewrite): sift.col_maintain and the merge after a parallel build are the explicit calls, and REINDEX the user's choice.
 */

#define corrupt SIFT_CORRUPT

/* The memory of the segments a maintenance loop opens one after the other: reset after each is closed, so the loop holds one segment's memory, not the index's */
static inline MemoryContext
maint_segment_cx(void)
{
	return sift_mem_allocset_create(CurrentMemoryContext, "sift_col maintenance segment");
}

#define MERGE_MAX_FANIN			64

extern int maint_merge_workers;
extern bool maint_after_build;

extern const SiftMaintOps maint_col_ops;

/* col/f1/maint/scope.c: the fill and the scope segments of a promotion or a refill */
struct SiftScopeFill;

extern void	maint_vacuum_log(IndexVacuumInfo *info);

/* col/f1/maint/dvfold.c: the deletion records of the tombstone log (core/f1/tomb/dv.h) in VACUUM, the fold and the steps that replace segments */
typedef struct DvSettle DvSettle;
extern DvSettle *sift_col_dv_settle_begin(Relation index);
/* May the record (its slots, n of them) leave the log: its transaction aborted, its segment is gone, or every row it names is cleared */
extern bool sift_col_dv_settled(DvSettle *st, const SiftTomb *slots, uint32 n);
extern uint32 sift_col_dv_record_keys(DvSettle *st, const SiftTomb *slots, uint32 n, SiftKey **keys);
extern void sift_col_dv_settle_end(DvSettle *st);
/* Is the head of a record of a transaction that committed before every snapshot */
/* Clears the rows of the records that are, and returns how many it cleared; the maintenance lock is held, and a standby has been told of the newest transaction */
extern uint64 sift_col_dv_fold(Relation index, SiftTombLog *log, TransactionId horizon);
extern void	maint_bulkdelete_tomb(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);

#endif
