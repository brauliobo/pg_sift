/*
 * core/maint/maint.h - promotion, merge, recycle, orphan sweep and the async
 * maintenance worker. Every entry point takes the
 * maintenance lock (LockPage on SIFT_MAINT_LOCK_BLKNO): promotion and merge
 * steps hold it in RowExclusiveLock and claim the segments they replace, so
 * steps on other segments run side by side; wait = false uses ConditionalLockPage and
 * returns false when busy. VACUUM and the SQL functions hold it exclusive.
 *
 * The control flow is written once (sift_mops_*, below) and parametrized by SiftMaintOps: the BM25 index
 * (bm25/maint.c) and the sift_col index (col/f1/maint/maint.c) each supply what a segment is read and written with.
 */
#ifndef SIFT_MAINT_H
#define SIFT_MAINT_H

#include "access/genam.h"
#include "datatype/timestamp.h"
#include "utils/rel.h"

#ifdef SIFT_TESTING
/* Testing knob (sift.test_merge_max_kb, 0 = off): bytes of the segments one merge may read, in kB */
extern PGDLLIMPORT int sift_test_merge_max_kb;
/* Testing knob (sift.test_room_segments, 0 = off): directory entries from which inserters merge */
extern PGDLLIMPORT int sift_test_room_segments;
/* Testing knob (sift.test_no_heap_positions): promotions and merges take no positions from the heap, as 3.7.0 did */
extern PGDLLIMPORT bool sift_test_no_heap_positions;
extern PGDLLIMPORT int64 sift_maint_wait_max_us;
/* Moves the segment that ends the file highest into the free blocks below it, units of recut (a mask) cut again: the switch of a split that copies units (bm25/space.c) */
extern bool sift_maint_relocate_test(Relation rel, uint64 recut);
#endif

#include "core/ops.h"
#include "core/worker.h"

typedef struct SiftSegEntry SiftSegEntry;

/* The maintenance lock (LockPage on SIFT_MAINT_LOCK_BLKNO), shared by the BM25 and the column maintenance: wait = false returns false when busy */
extern bool sift_maint_lock(Relation index, bool wait);
extern void sift_maint_unlock(Relation index);
/* The transaction wrote an option of index (a catalog update that others see at its commit): it keeps the maintenance lock to its end, and whoever takes the lock next reads the options again */
extern void sift_maint_options_written(Relation index);

/* Tells that a maintenance step of an index failed and is retried; kind: "sift" or "sift_col" */

/* Counts a failed background transaction of the worker of the index (after AbortCurrentTransaction) for the backoff and sift.workers; err: the error it was aborted by */

/* The PG_CATCH of a worker: records the failure of its transaction for the index (kind: "sift" or "sift_col"); an error of cancellation or shutdown is raised again */
extern void sift_maint_worker_failed(const char *kind, Oid indexoid, const char *name, MemoryContext cx);

/* Registers a dynamic background worker of this kind for this index */
extern bool sift_maint_request_worker(Relation index, SiftWorkerKind kind);

/* Are more than max_active client backends of this database running a statement (0: no limit, never busy)? A worker that finds them busy ends instead of waiting connected */
extern bool sift_maint_busy(int max_active);

/* The common start of the main of a worker of an index (the connection is sift_worker_main's): context of its errors; returns the index OID */

/* The outcome of one maintenance step */
typedef enum SiftStepResult
{
	SIFT_STEP_IDLE,				/* nothing to do */
	SIFT_STEP_DONE,
	SIFT_STEP_FAILED,			/* rolled back, its blocks returned, reported and counted */
	SIFT_STEP_BUSY				/* nothing was done because the maintenance lock or the segments were held: work may be left, look again */
} SiftStepResult;

/* One step of a worker in a transaction of its own; last: the look after the window of the request ended */
typedef SiftStepResult (*SiftWorkerStep) (Oid indexoid, TimestampTz start, bool last);
extern void sift_maint_worker_stay(Oid indexoid, TimestampTz start, SiftWorkerStep step);
/* The first thing a worker that stays does: false when another worker of its kind stays on the index (it looks for what was asked, and this one ends) */
extern bool sift_maint_stay_begin(Oid indexoid, SiftWorkerKind kind);

/* Who asks for a merge: any (explicit, or for room in a full directory), the background (worker), VACUUM */
typedef enum SiftMergeGoal
{
	SIFT_GOAL_ANY,
	SIFT_GOAL_BACKGROUND,
	SIFT_GOAL_VACUUM,
	SIFT_GOAL_REWRITE			/* a step of sift_mops_rewrite (an explicit call) whose reason is not the write buffer alone */
} SiftMergeGoal;

/* Writes the immutable segment of a generation again as one segment, the bytes it wrote (0: nothing) */

/*
 * The policy of one kind of index. The steps are the whole difference between the kinds: promote_next promotes the oldest sealed
 * segment and merge_next merges the segments the merge policy picks (both one step, STEP_IDLE when there is none, busy: the generation
 * of a segment another step has claimed, 0 if none; propagate: an ERROR goes on to the caller instead of being counted for the backoff).
 */
typedef struct SiftMaintOps
{
	const char *name;			/* of the index kind in messages: "sift", "sift_col" */
	SiftWorkerKind worker;		/* the kind of the background worker of the index */
	LOCKMODE	step_lock;			/* the maintenance lock taken for room, promotion and merge steps */
	bool		vacuum_to_fixed_point;	/* VACUUM merges until the policy asks for no more, else one merge */
	bool		vacuum_budget;	/* ... but stops starting merges once sift.vacuum_rewrite_limit megabytes were rewritten (the first merge always runs) */
	bool		force_seals;	/* a forced SQL merge first seals the open write buffer, so its rows are in the one segment it makes */
	bool		(*is_index) (Relation index);
	uint64		(*seal) (Relation index, bool force);
	SiftStepResult (*promote_next) (Relation index, bool propagate, uint64 *busy);
	SiftStepResult (*merge_next) (Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy);
	int			(*merge_locked) (Relation index, bool force);
	void		(*bulkdelete_immutable) (Relation index, const SiftSegEntry *seg, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);
	void		(*bulkdelete_wbuf) (Relation index, const SiftSegEntry *seg, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);
	void		(*bulkdelete_tomb) (Relation index, const SiftSegEntry *seg, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);	/* NULL: the index keeps no tombstone log; else drops the entries of the rows the callback names */
	bool		(*vacuum_truncate) (Relation index);	/* NULL: the file is not truncated by VACUUM */
	uint64		(*vacuum_rotate) (Relation index);	/* NULL: an open buffer stays where it is; else VACUUM seals it, empty or not, when it ends the file past what a shrink can reach */
	uint64		(*vacuum_seal) (Relation index);	/* NULL: VACUUM promotes sealed write buffers only; else it first seals an open one this worth sealing */
	void		(*vacuum_refresh) (Relation index);	/* NULL: nothing to refresh after VACUUM's merges (the maintenance lock is held) */
	void		(*vacuum_net) (Relation index);	/* NULL: nothing; VACUUM, before its merges: the segments with dead rows get the pre-aggregates net of them (the maintenance lock is held) */
	void		(*vacuum_heap) (Relation index, Relation heap);	/* NULL: nothing; every VACUUM's cleanup, before the merges: what only the heap tells about the segments (the maintenance lock is held) */
	void		(*vacuum_log) (IndexVacuumInfo *info);	/* NULL: nothing; every VACUUM's cleanup, after the seal (the maintenance lock is held) */
	void		(*vacuum_skipped) (Relation index, Relation heap);	/* NULL: nothing; VACUUM skipped the vacuuming of the indexes (no ambulkdelete), so rows the heap dropped may be live in the index (the maintenance lock is held) */
	void		(*vacuum_done) (Relation index);	/* NULL: nothing; called at the end of VACUUM's cleanup, the maintenance lock released */
	const char *(*rewrite_due) (Relation index);	/* NULL: the kind has no rewrite rule; else why the index is worth a rewrite of all its segments now, or NULL (the maintenance lock is held) */
	void		(*switching) (Relation index, const uint64 *old, int nold);	/* NULL: nothing; before the directory switch that replaces the segments old[0..nold) (the maintenance lock is held) */
	void		(*switched) (Relation index);	/* NULL: nothing; after that switch */
	void		(*relocated) (Relation index, uint64 old_gen, uint64 new_gen, uint64 recut);	/* NULL: nothing; the space step wrote a segment again under a new generation with the same units, before its switch (recut: the units a testing build says the move cut again) */
	bool		(*rewrite_all) (const char *why);	/* NULL: every reason rewrites all the segments; else false when the reason is met by promoting the write buffer and the merges of the policy */
} SiftMaintOps;

/* The kinds of index that have this maintenance (registered when the library loads), and the one an index is of; NULL for another kind */
extern void sift_mops_register(const SiftMaintOps *ops);
extern const SiftMaintOps *sift_mops_of(Relation index);
extern void sift_bm25_maint_init(void);

/* Called by aminsert after an append crossed write_buffer_limit */
extern void sift_mops_after_seal(const SiftMaintOps *ops, Relation index, bool allow_self_promote);
extern void sift_maint_after_seal(Relation index, bool allow_self_promote);
extern void sift_mops_self_promote(const SiftMaintOps *ops, Relation index);
extern void sift_maint_self_promote(Relation index);

/* Promote up to limit sealed write buffers; returns the number promoted */
extern int	sift_mops_promote(const SiftMaintOps *ops, Relation index, bool wait, int limit);

/*
 * Waits for the maintenance lock and merges until the directory has room for
 * new segments; false when it cannot get any. Called without index locks held.
 */
extern bool sift_mops_make_room(const SiftMaintOps *ops, Relation index);
extern bool sift_maint_make_room(Relation index);

/* One tiered merge step if the policy asks; returns true if merged */
extern bool sift_mops_merge_step(const SiftMaintOps *ops, Relation index, bool wait);
extern void sift_mops_cut_free_end(const SiftMaintOps *ops, Relation index);
/* Relocating space step (shrink, space rounds, online fallback), under the maintenance lock held exclusively */
extern void sift_mops_reclaim_space(const SiftMaintOps *ops, Relation index, int elevel);

/* The VACUUM callbacks, and the bodies of the SQL functions promote and merge */
extern IndexBulkDeleteResult *sift_mops_bulkdelete(const SiftMaintOps *ops, IndexVacuumInfo *info, IndexBulkDeleteResult *stats,
												   IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_mops_vacuumcleanup(const SiftMaintOps *ops, IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
extern Relation sift_mops_open(const SiftMaintOps *ops, Oid indexoid, LOCKMODE lock);
extern Relation sift_mops_open_maintain(const SiftMaintOps *ops, Oid indexoid);
extern Datum sift_mops_sql_promote(const SiftMaintOps *ops, PG_FUNCTION_ARGS);
extern Datum sift_mops_sql_merge(const SiftMaintOps *ops, PG_FUNCTION_ARGS);

/*
 * The rewrite of an index that churn left scattered (ops->rewrite_due): seals the open write buffer, promotes, and merges what the kind's
 * SIFT_GOAL_REWRITE step picks (every segment, or the ones the churn touched) a step at a time, the maintenance lock held for one step only.
 * The lock is not waited for to begin with (when a VACUUM, a merge or the worker holds it, nothing is done), but between steps. Only an explicit call runs it
 * (sift.col_maintain, the merge that ends a parallel build): no worker and no VACUUM does. Returns the merges made, -1 when nothing was due or the lock was busy.
 */
extern int	sift_mops_rewrite(const SiftMaintOps *ops, Relation index);
extern int	sift_mops_rewrite_ex(const SiftMaintOps *ops, Relation index, int *promoted);

/* Like sift_maint_request_worker, but a request is not dropped for coming within the naptime of another: the worker itself leaves when it has nothing to do */
extern bool sift_maint_register_worker(Relation index, SiftWorkerKind kind);

/* Returns blocks returned to the free list */
extern int64 sift_maint_orphan_sweep(Relation index);

/*
 * Truncation of the free blocks at the end of the file (core/f1/store/store.h P7), if they are worth it and
 * AccessExclusiveLock on the index can be had without waiting. Holds the maintenance lock exclusively.
 * Reports at elevel what it did.
 */
extern void sift_maint_truncate(Relation index, int elevel);
/* Why the last cut of the file left blocks that the shrink target leaves out (the metapage keeps it for sift.col_space) */
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_cut_with_standby;
#endif
struct WalSnd;
extern bool sift_standby_sender_active(const struct WalSnd *w);
extern bool sift_maint_standby_info(uint64 *lag_bytes, XLogRecPtr *replay_floor);
extern bool sift_maint_standby_streams(void);
extern bool sift_maint_standby_blocks_tail(void);
extern bool sift_maint_sync_standby_lag(uint64 *lag_bytes);
#define SIFT_STANDBY_SLOW_LAG (UINT64CONST(16) << 20)
#define SIFT_STANDBY_DEFER_LAG (UINT64CONST(64) << 20)
extern bool sift_maint_file_is_new(Relation rel);

extern uint64 sift_maint_shrink(Relation rel, int elevel);
extern bool sift_maint_buffer_above_shrink(Relation rel);
extern bool sift_maint_cut_lock_busy(void);
extern void sift_maint_online_fallback(bool on);
extern void sift_maint_cut_nowait(bool on);
extern void sift_maint_report_fallback(Relation index, int elevel, uint64 moved, BlockNumber freed);
extern BlockNumber sift_maint_shrink_target(Relation rel, int64 *movable);
extern BlockNumber sift_maint_cut_released(Relation rel, int elevel);
extern bool sift_maint_space_worth(int64 blocks, BlockNumber nblocks);

/* Worker entry point, resolved by name from pg_sift.so; main_arg = index OID */
extern void sift_maint_worker_main(Datum main_arg);
extern void sift_read_promote_worker_main(Datum main_arg);

/* A search walked docs of the ndocs documents of the open write buffer of generation gen (bm25/maint.c): what the promotion of the buffer is weighed against, once the buffer is large enough to be worth a segment */
extern void sift_maint_wbuf_walked(Relation index, uint64 gen, uint64 docs, uint64 ndocs);
extern bool sift_maint_wbuf_read_due(Relation index);

#endif							/* SIFT_MAINT_H */
