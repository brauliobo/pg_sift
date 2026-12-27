#ifndef SIFT_MAINT_H
#define SIFT_MAINT_H
#include "access/genam.h"
#include "datatype/timestamp.h"
#include "utils/rel.h"
#include "postgres.h"
#include <float.h>
#include "access/transam.h"
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_merge_max_kb;
extern PGDLLIMPORT int sift_test_room_segments;
extern PGDLLIMPORT bool sift_test_no_heap_positions;
extern PGDLLIMPORT int64 sift_maint_wait_max_us;
/* Moves the segment that ends the file highest into the free blocks below it, units of recut (a mask) cut again: the switch of a split that copies units (bm25/space.c) */
extern bool sift_maint_relocate_test(Relation rel, uint64 recut);
#endif
#include "core/ffi.h"
#include "core/runtime.h"
typedef struct SiftSegEntry SiftSegEntry;
/* The maintenance lock (LockPage on SIFT_MAINT_LOCK_BLKNO), shared by the BM25 and the column maintenance: wait = false returns false when busy */
extern bool sift_maint_lock(Relation index, bool wait);
extern void sift_maint_unlock(Relation index);
/* The transaction wrote an option of index (a catalog update that others see at its commit): it keeps the maintenance lock to its end, and whoever takes the lock next reads the options again */
extern void sift_maint_options_written(Relation index);
extern void sift_maint_worker_failed(const char *kind, Oid indexoid, const char *name, MemoryContext cx);
extern bool sift_maint_request_worker(Relation index, SiftWorkerKind kind);
typedef enum SiftStepResult
{
	SIFT_STEP_IDLE,				/* nothing to do */
	SIFT_STEP_DONE,
	SIFT_STEP_FAILED,			/* rolled back, its blocks returned, reported and counted */
	SIFT_STEP_BUSY				/* nothing was done because the maintenance lock or the segments were held: work may be left, look again */
} SiftStepResult;
typedef SiftStepResult (*SiftWorkerStep) (Oid indexoid, TimestampTz start, bool last);
extern void sift_maint_worker_stay(Oid indexoid, TimestampTz start, SiftWorkerStep step);
extern bool sift_maint_stay_begin(Oid indexoid, SiftWorkerKind kind);
typedef enum SiftMergeGoal
{
	SIFT_GOAL_ANY,
	SIFT_GOAL_BACKGROUND,
	SIFT_GOAL_VACUUM,
	SIFT_GOAL_REWRITE			/* a step of sift_mops_rewrite (an explicit call) whose reason is not the write buffer alone */
} SiftMergeGoal;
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
extern void sift_mops_register(const SiftMaintOps *ops);
extern void sift_bm25_maint_init(void);
extern void sift_mops_after_seal(const SiftMaintOps *ops, Relation index, bool allow_self_promote);
extern void sift_maint_after_seal(Relation index, bool allow_self_promote);
extern void sift_mops_self_promote(const SiftMaintOps *ops, Relation index);
extern void sift_maint_self_promote(Relation index);
extern int	sift_mops_promote(const SiftMaintOps *ops, Relation index, bool wait, int limit);
/*
 * Waits for the maintenance lock and merges until the directory has room for
 * new segments; false when it cannot get any. Called without index locks held.
 */
extern bool sift_mops_make_room(const SiftMaintOps *ops, Relation index);
extern bool sift_maint_make_room(Relation index);
extern bool sift_mops_merge_step(const SiftMaintOps *ops, Relation index, bool wait);
extern void sift_mops_cut_free_end(const SiftMaintOps *ops, Relation index);
/* Relocating space step (shrink, space rounds, online fallback), under the maintenance lock held exclusively */
extern void sift_mops_reclaim_space(const SiftMaintOps *ops, Relation index, int elevel);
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
extern bool sift_maint_register_worker(Relation index, SiftWorkerKind kind);
/* Returns blocks returned to the free list */
extern int64 sift_maint_orphan_sweep(Relation index);
/* Why the last cut of the file left blocks that the shrink target leaves out (the metapage keeps it for sift.col_space) */
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_cut_with_standby;
#endif
struct WalSnd;
extern bool sift_standby_sender_active(const struct WalSnd *w);
extern bool sift_maint_standby_streams(void);
extern bool sift_maint_standby_blocks_tail(void);
extern bool sift_maint_file_is_new(Relation rel);
extern uint64 sift_maint_shrink(Relation rel, int elevel);
extern bool sift_maint_buffer_above_shrink(Relation rel);
extern void sift_maint_online_fallback(bool on);
extern void sift_maint_report_fallback(Relation index, int elevel, uint64 moved, BlockNumber freed);
extern BlockNumber sift_maint_shrink_target(Relation rel, int64 *movable);
extern BlockNumber sift_maint_cut_released(Relation rel, int elevel);
typedef struct SiftRefreshPolicy
{
	uint64		dirty;
	double		trigger;
	int			delay_ms;
	Oid			base;			/* the base index whose due level 0 settle runs first */
	uint8		flags;			/* SIFT_REFRESH_BUILDING_* */
} SiftRefreshPolicy;
#define SIFT_MAINT_HISTORY_SLOTS 256
typedef struct SiftMaintHistoryEntry
{
	uint64		seq;
	Oid			db;
	Oid			rel;
	TimestampTz started_at;
	TimestampTz finished_at;
	int64		duration_ms;
	int64		scanned_rows;
	int64		copied_rows;
	int64		carried_rows;
	int64		bytes_written;
	int64		wal_bytes;
	int64		blocks_before;
	int64		blocks_after;
	int64		blocks_shrunk;
	uint32		sqlstate;
	uint16		rebuild_reasons;
	uint16		shrink_blocked;
	uint8		kind;
	uint8		tier;
	uint8		step;
	uint8		trigger;
	uint8		am;
	uint8		flags;
	uint8		pad[10];
} SiftMaintHistoryEntry;
#define SIFT_HORIZON_RING_SLOTS		8
typedef struct SiftHorizonSample
{
	TimestampTz ts;				/* 0: never written */
	uint64		horizon;		/* a full transaction id: GetOldestNonRemovableTransactionId as of ts */
} SiftHorizonSample;
typedef struct SiftStandbyHorizon
{
	uint32		version;		/* odd while a writer changes the slots */
	uint32		head;			/* samples ever recorded */
	SiftHorizonSample slot[SIFT_HORIZON_RING_SLOTS];
} SiftStandbyHorizon;
StaticAssertDecl(sizeof(SiftStandbyHorizon) == 8 + SIFT_HORIZON_RING_SLOTS * 16, "the ring is its 8 samples and two words");
extern void sift_horizon_ring_init(SiftStandbyHorizon *r);
typedef struct SiftParPace
{
	bool		paced;
	bool		wal_only;		/* foreground sift.maintain() explicit WAL cap: bucket only, no OLTP page delay */
	int			tier;			/* SiftPacerTier */
	int			delay;			/* worker_delay reloption (-1 = GUC) */
	int			wal_rate;		/* > 0 explicit rate (KiB/s), 0 default, -1 GUC */
	Oid			bucket_rel;		/* InvalidOid: cluster-wide wal_next; valid: per-relation bucket */
	Oid			queue_rel;		/* relation for yield / boost checks */
} SiftParPace;
#ifndef SIFT_S49_STANDALONE
#include "utils/rel.h"
extern FullTransactionId sift_standby_safe_horizon(Relation index, bool urgent_freeze);
extern bool sift_f2_pace_fg_enter(int wal_rate_kbps, Oid bucket_rel);
extern void sift_f2_pace_pay(void);
extern void sift_f2_pace_begin(void);
extern uint64 sift_f2_step_budget(void);
#else
static inline void
sift_f2_pace_pay(void)
{
}
static inline void
sift_f2_pace_begin(void)
{
}
static inline uint64
sift_f2_step_budget(void)
{
	return UINT64_MAX;
}
#endif
#include "core/host.h"
#include "nodes/pathnodes.h"
#include "storage/relfilelocator.h"
#include "port/atomics.h"
#include "storage/lwlock.h"
#include "utils/timestamp.h"
#include "core/sift.h"
/* Persisted SQLSTATE and reason from block 0 (false when absent or unreadable) */
extern bool sift_quar_meta_info(Relation index, int *sqlerrcode, char *reason, Size reason_len);
typedef enum SiftOnCorruption
{
	SIFT_ON_CORRUPTION_ERROR,
	SIFT_ON_CORRUPTION_QUARANTINE
} SiftOnCorruption;
extern PGDLLIMPORT int sift_on_corruption;
extern void sift_quarantine_plan_init(void);
extern bool sift_index_quarantined(Relation index);
extern bool sift_index_known_out(Relation index);
extern void sift_quarantine_planned(Relation index);
extern bool sift_quarantine_cost(Relation index, double index_pages, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages);
extern char *sift_quarantine_reason(Relation index);
extern bool sift_index_out(Relation index, uint32 meta_flags);
typedef enum SiftQuarSkip
{
	SIFT_SKIP_WRITE,
	SIFT_SKIP_VACUUM,
	SIFT_SKIP_SCAN
} SiftQuarSkip;
typedef void (*SiftGuarded) (void *arg);
extern bool sift_damage_caught(const ErrorData *e);
extern void sift_quarantine_stopped(Relation index, SiftQuarSkip kind);
extern bool sift_quarantine_skips(Relation index, SiftQuarSkip kind);
extern bool sift_quarantine_run(Relation index, SiftQuarSkip kind, SiftGuarded fn, void *arg);
extern void sift_quarantine_net(Relation index, uint32 meta_flags);
extern void sift_quarantine_main(Datum main_arg);
extern void sift_qset_add(const RelFileLocator *loc);
#define QUAR_ENTRIES	1024
#define QUAR_HASH_SLOTS (2 * QUAR_ENTRIES)
#define QUAR_LOCAL		8
#define QUAR_SPILL		64
#define QUAR_REASON_LEN	SIFT_MAINT_ERRMSG_LEN
typedef struct QuarKey
{
	Oid			db;
	Oid			spc;
	RelFileNumber rel;
} QuarKey;
typedef struct QuarEntry
{
	bool		used;
	bool		confirmed;
	bool		persisted;
	bool		unflaggable;	/* the metapage cannot be written (it is damaged): the registry alone holds the index out of service, and no worker is asked for it again */
	QuarKey		file;
	Oid			indexoid;
	TimestampTz detected_at;
	TimestampTz asked_at;
	int			sqlerrcode;
	char		reason[QUAR_REASON_LEN];
	uint32		detections;
	uint64		skipped_writes;
	uint64		skipped_vacuums;
	uint64		refused_scans;
} QuarEntry;
typedef struct QuarShm
{
	LWLock		lock;
	uint16		index[QUAR_HASH_SLOTS];
	uint16		nused;
	pg_atomic_uint32 active_count;	/* the entries in force: the test that costs nothing while no index is quarantined */
	pg_atomic_uint32 overflowed;	/* refused evictions when every slot holds !persisted or unflaggable */
	pg_atomic_uint64 gen;		/* bumped, under the mutex, whenever the set of files in force changes: a backend's copy of the set is good while it equals this */
	pg_atomic_uint32 nspill;
	QuarKey		spill[QUAR_SPILL];
	QuarEntry	entry[QUAR_ENTRIES];
} QuarShm;
extern QuarEntry sift_quar_local[QUAR_LOCAL];
extern QuarShm *sift_quar_table(void);
#endif	/* SIFT_MAINT_H */
