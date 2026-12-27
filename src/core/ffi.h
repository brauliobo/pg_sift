#ifndef SIFT_CORE_FFI_H
#define SIFT_CORE_FFI_H
#include "postgres.h"
#include "fmgr.h"
#include "utils/tuplestore.h"
#include "access/genam.h"
#include "utils/rel.h"
#include "utils/acl.h"
#include "catalog/pg_type_d.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "nodes/parsenodes.h"
#include "utils/elog.h"
#include "utils/memutils.h"
#include "core/limits.h"
#include "miscadmin.h"
#include "postmaster/bgworker.h"
#include "core/shm/ffi.h"
#include "core/host.h"
#include "storage/buffile.h"
#include "utils/resowner.h"
#include "core/pg.h"
#include "core/sift.h"
#include "access/xact.h"
#include "storage/ipc.h"
#include "pgtime.h"
#include "core/runtime.h"
#include "datatype/timestamp.h"
#include "commands/explain.h"
#include "utils/relcache.h"
#include "core/compat.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "utils/float.h"
#include "core/cmp.h"
#include "storage/relfilelocator.h"
#include "utils/inval.h"
#include "storage/bufmgr.h"
#include "storage/smgr.h"
#include "core/page.h"
#include <core/limits.h>
#include "utils/guc.h"
#include <math.h>
#define SIFT_CHECK_WHOLE	PG_UINT64_MAX	/* a problem of no one segment */
typedef struct SiftCheck
{
	Oid			relid;
	Tuplestorestate *rows;
	TupleDesc	desc;
	int			max_problems;
	int			nproblems;
	MemoryContext cx;			/* outlives the scratch of the check: an error it raises again is copied there */
} SiftCheck;
typedef void (*SiftCheckStep) (void *arg);
extern bool sift_check_step(SiftCheck *ck, uint64 segment, SiftCheckStep step, void *arg);
extern void sift_check_relation(SiftCheck *ck, Oid relid, bool heapallindexed);
extern void sift_col_check(SiftCheck *ck, Oid indexoid, bool heapallindexed);
extern void sift_bm25_check(SiftCheck *ck, Oid indexoid, bool heapallindexed);
extern void sift_tbl_check(SiftCheck *ck, Oid relid);
extern bool sift_collation_ascii_lower(Oid collid);
typedef struct SiftDependScan
{
	Relation	catalog;
	SysScanDesc scan;
	bool		dependents;
} SiftDependScan;
typedef struct SiftDependEdge
{
	Oid			rel;
	int32		rel_subid;
	int32		subid;
	char		deptype;
} SiftDependEdge;
extern void sift_depend_scan_begin(SiftDependScan *s, Oid classid, Oid objid, bool dependents);
extern bool sift_depend_scan_next(SiftDependScan *s, SiftDependEdge *e);
extern void sift_depend_scan_end(SiftDependScan *s);
extern bool sift_may_inspect_as(Oid user, Oid heap);
extern bool sift_may_read_stats(void);
extern void sift_require_stats_reader(const char *fn);
/* Errors unless the caller holds one of the rights any_of on the table of the relation (an index: the table of the index): the check a function makes before it locks the relation, and again after */
extern void sift_require_acl(Oid relid, AclMode any_of);
/* The relation a function changes, locked with lock: sift_require_acl before the lock and after it, and an index has the table of the index locked first, as VACUUM and the maintenance lock it */
extern Relation sift_open_target(Oid relid, LOCKMODE lock, AclMode any_of);
/*
 * A relation a listing of every relation names, locked with lock: NULL for one that is gone, or a temporary relation of another session (only that session reads its pages). With busy, the
 * lock is not waited for: NULL and *busy when another transaction holds one that conflicts.
 */
extern Relation sift_try_open_listed(Oid relid, LOCKMODE lock, bool *busy);
/* ConditionalLockRelationOid before try_index_open so optional child probes never block on DDL/REINDEX. */
extern Relation sift_try_index_open_nowait(Oid relid, LOCKMODE lock, bool *busy);
extern void sift_require_writable(const char *fn);
extern bool sift_may_inspect_rel(Oid rel);
extern void sift_check_catalog_trigger(FunctionCallInfo fcinfo, const char *fn, const char *catalog);
extern void sift_check_inspect(Oid relid);
extern void sift_inspect_expect(Oid relid, const char *want, const char *use);
extern void sift_refuse_partitioned_index(bool partitioned, const char *name);
extern void sift_inspect_require_ready(Relation index);
static inline int64
sift_int_key(Oid type, Datum value)
{
	switch (type)
	{
		case BOOLOID:
			return DatumGetBool(value);
		case INT2OID:
			return DatumGetInt16(value);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(value);
		default:
			return DatumGetInt64(value);
	}
}
static inline Datum
sift_int_key_datum(Oid type, int64 value)
{
	switch (type)
	{
		case BOOLOID:
			return BoolGetDatum(value != 0);
		case INT2OID:
			return Int16GetDatum((int16) value);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) value);
		default:
			return Int64GetDatum(value);
	}
}
extern Oid	sift_default_btree_opclass(Oid type);
extern Oid	sift_default_btree_opfamily(Oid type);
typedef struct SiftOwnerSql
{
	const char *sql;
	int			nargs;
	const Oid  *types;
	const Datum *values;
	const char *nulls;
	bool		read_only;
	long		limit;
	int			expect;			/* the SPI_OK_ code of the statement */
	void		(*rows) (void *out);	/* reads SPI_tuptable while the connection is open */
	void	   *out;
} SiftOwnerSql;
extern void sift_owner_sql(Oid rel, const SiftOwnerSql *q);
extern bool sift_in_vacuum(void);
extern bool sift_xid_unassignable(void);
extern bool sift_catalog_write_ok(void);
extern void sift_catalog_write_guard(const char *what);
extern void sift_cat_update(Relation catalog, HeapTuple tup);
extern void sift_cat_insert(Relation catalog, HeapTuple tup);
extern void sift_cat_delete(Relation catalog, ItemPointer tid);
extern void sift_depend(const ObjectAddress *dependent, const ObjectAddress *referenced, DependencyType type);
extern void sift_depend_expr(const ObjectAddress *dependent, Node *expr, List *rtable, DependencyType type);
extern void sift_undepend(Oid classId, Oid objectId, DependencyType deptype, Oid refClassId, Oid refObjectId);
extern ObjectAddress sift_create_trigger(CreateTrigStmt *stmt, Oid relid, Oid funcoid);
extern void sift_drop_object(const ObjectAddress *object);
extern ObjectAddress sift_create_index(Oid relid, IndexStmt *stmt);
extern void sift_index_set_state(Oid index, IndexStateFlagsAction action);
extern Oid sift_create_matview(const char *name, Oid namespaceId, Oid ownerId, Oid accessMethod, TupleDesc tupdesc, char persistence);
extern void sift_change_owner(Oid relid, Oid ownerId);
typedef void (*SiftSubxactFn) (void *arg);
enum
{
	SIFT_SUBXACT_ROLLBACK = 1 << 0,		/* roll back even on normal return (e.g. decoder tests) */
	SIFT_SUBXACT_CATCH_CANCEL = 1 << 1,	/* return cancel/shutdown/OOM ErrorData instead of rethrowing (tests or callers that clean up before rethrowing) */
};
extern ErrorData *sift_run_in_subxact(SiftSubxactFn fn, void *arg, MemoryContext run_cx, MemoryContext err_cx, int flags);
extern void sift_subxact_warn_free(ErrorData *e, const char *fmt, ...) pg_attribute_printf(2, 3);
extern bool sift_subxact_must_rethrow(const ErrorData *e);
extern void sift_subxact_rethrow(ErrorData *e) __attribute__((noreturn));
typedef enum SiftWait
{
	SIFT_WAIT_NAP,				/* SiftMaintenanceNap: a maintenance worker between two looks at its index */
	SIFT_WAIT_ARENA,			/* SiftArenaWait: a writer waits for the rebuild of a slot of the write buffer references */
	SIFT_WAIT_PAR_LEADER,		/* SiftParallelLeader: the leader of a parallel aggregate waits for the rows of its workers */
	SIFT_WAIT_LOAD_RING,		/* SiftLoadRing: a bulk load of a sift_table waits for a slot of its ring */
	SIFT_WAIT_BUILD_GATE,		/* SiftBuildGate: a worker of a parallel index build waits for the leader */
	SIFT_WAIT_MAINT_PACE,		/* SiftMaintenancePace: a maintenance step sleeps in the pacer (foreground load, sift.maintenance_cost_delay, sift.maintenance_wal_rate) */
	SIFT_WAIT_TAIL_LOCK,		/* SiftTailShrinkLock: the cut of the free end of a file waits between two tries for the lock of its relation */
	SIFT_WAIT_COUNT
} SiftWait;
extern uint32 sift_wait_event(SiftWait w);
extern void sift_wait(SiftWait w, long ms);
#define SIFT_RETRY_TRIES sift_limit(retry_tries, 64)
static __attribute__((cold, noreturn)) inline void
sift_retry_exhausted(void)
{
	ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
					errmsg("sift: retry budget exhausted"),
					errhint("Retry the transaction.")));
	pg_unreachable();
}
#define SIFT_RETRY_EXHAUSTED() sift_retry_exhausted()
static inline int
sift_retry_check(int attempt, int tries)
{
	if (attempt >= tries)
		SIFT_RETRY_EXHAUSTED();
	if (attempt)
		CHECK_FOR_INTERRUPTS();
	return attempt;
}
#define SIFT_RETRY_LOOP(attempt, max_tries) \
	for (int attempt##_tries = (max_tries), attempt = sift_retry_check(0, attempt##_tries); ; \
		 attempt = sift_retry_check(attempt + 1, attempt##_tries))
#define SIFT_BGW_BUILD_OFFSET (BGW_EXTRALEN - SIFT_DSM_CODE_ID_BYTES)
extern void sift_bgw_stamp_build(BackgroundWorker *bw);
extern void sift_bgw_check_build(void);
extern FullTransactionId sift_horizon(Relation index);
extern void sift_horizon_vacuum_read_begin(Relation index);
/* Read-only pin for readers guarding already-existing blocks (zero horizon lookup; blocks self-reclaim while held) */
extern void sift_horizon_vacuum_read_pin(Relation index);
extern void sift_horizon_vacuum_read_end(Relation index);
extern void sift_horizon_vacuum_read_end_lockrel(LockRelId lock_rel);
extern bool sift_horizon_read_guard(Relation index);
extern void sift_horizon_read_unguard(Relation index, bool guarded);
extern XLogRecPtr sift_standby_replay_floor(void);
typedef struct SiftSortRun
{
	BufFile    *file;
	uint64		n;				/* records */
	uint64	   *fence;			/* the first key of each block */
	uint32		nblocks;
} SiftSortRun;
typedef struct SiftSortRunSet
{
	MemoryContext cxt;			/* what the set keeps in memory, the buffers of its files included */
	ResourceOwner resowner;		/* owns the temp files until sift_srun_reset, independent of subxact/topxact commit order */
	uint32		recsz;
	SiftSortRun    *runs;			/* oldest first */
	uint32		nruns;
	uint32		capruns;
} SiftSortRunSet;
/* Reads the records of a run in order, one block at a time */
typedef struct SiftSortRunCur
{
	const SiftSortRun *run;
	uint32		recsz;
	uint64		pos;
	int64		blkno;
	char	   *blk;
} SiftSortRunCur;
extern void sift_srun_reset(SiftSortRunSet *s);
/*
 * Generic WAL carries no snapshot horizon, so a standby that does not feed its xmin back (hot_standby_feedback) is protected only by this record: a btree page-reuse record of the
 * relation (blk: the block reused, or InvalidBlockNumber) that a standby replays as the usual recovery conflict, waiting for the snapshots older than horizon up to
 * max_standby_streaming_delay and then cancelling them. It touches no page. Call it before the commit that strips visibility history (a freeze, a settled delete) or lets blocks be
 * reused or cut off. Logged at every call, like a btree page reuse: an earlier record of a newer horizon replayed before a standby query began, so it cannot cancel it; false when
 * nothing was logged: sift.standby_conflicts is off, no standby can exist, the relation is not logged or the horizon is invalid.
 */
extern PGDLLIMPORT bool sift_standby_conflicts;
extern bool sift_wal_snapshot_conflict(Relation index, BlockNumber blk, FullTransactionId horizon);
static inline void
sift_buffile_close(BufFile *volatile *f)
{
	BufFile    *bf = *f;
	*f = NULL;
	if (bf != NULL && IsTransactionState() && !proc_exit_inprogress)
		BufFileClose(bf);
}
static inline ErrorData *
sift_error_take(MemoryContext cx)
{
	ErrorData  *e;
	MemoryContextSwitchTo(cx);
	e = CopyErrorData();
	FlushErrorState();
	return e;
}
static inline void
sift_buffile_close_unwind(BufFile *volatile *f)
{
	SIFT_PG_TRY_QUIET();
	{
		sift_buffile_close(f);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}
/* the clock of a zone as pieces of constant offset: piece i starts at from[i] (microseconds since 2000-01-01 UTC) and local = instant + off[i] */
typedef struct ZoneOff
{
	const pg_tz *tz;
	MemoryContext cxt;
	int			n;
	int			cap;
	int64	   *from;
	int64	   *off;
	int64		lo;				/* the instants the pieces cover */
	int64		hi;
	int64		reach;			/* the pieces are PostgreSQL's boundaries up to here; after it the zone has no more boundaries in its table but a rule that goes on changing the offset */
} ZoneOff;
extern ZoneOff *zone_open(MemoryContext cxt, const pg_tz *tz);
extern void zone_cover(ZoneOff *z, int64 lo, int64 hi);
extern bool zone_is_utc(const pg_tz *tz);
static inline bool
spool_roundtrip(uint64 total)
{
	SiftSpool  *sp = sift_spool_begin();
	uint8		buf[777];
	bool		same;
	for (uint64 at = 0, n; at < total; at += n)
	{
		n = Min(total - at, 1 + at % sizeof(buf));
		for (uint64 i = 0; i < n; i++)
			buf[i] = (at + i) * 31 + 7;
		sift_spool_write(sp, buf, n);
	}
	same = sift_spool_len(sp) == total;
	sift_spool_rewind(sp);
	for (uint64 at = 0, n; at < total; at += n)
	{
		n = Min(total - at, 513);
		sift_spool_read(sp, buf, n);
		for (uint64 i = 0; i < n; i++)
			same &= buf[i] == (uint8) ((at + i) * 31 + 7);
	}
	sift_spool_close(sp);
	return same;
}
#ifdef SIFT_TESTING
extern uint64 sift_test_victim_visits;
#endif
typedef struct SiftCacheSlot
{
	dlist_node	node;
	MemoryContext cx;			/* the bytes of the entry, adopted by the budget; NULL for an entry that keeps none */
	uint64		used;			/* sift_cache_tick() of its last use */
	uint32		pins;
	bool		in_use;
	bool		stale;			/* dropped while pinned: no lookup finds it, the last unpin drops it */
} SiftCacheSlot;
typedef struct SiftPinCache
{
	void	   *slots;			/* n entries of stride bytes, each beginning with its SiftCacheSlot; NULL for a cache that indexes its entries itself */
	Size		stride;
	int			n;
	void		(*release) (SiftCacheSlot *s);	/* frees what an entry nobody pins owns beyond its context and forgets it; NULL: the context goes, the entry is zeroed */
	SiftPinLru	lru;
} SiftPinCache;
#define SIFT_PIN_CACHE(arr, release) {(arr), sizeof((arr)[0]), lengthof(arr), (release)}
extern uint64 sift_pin_cache_oldest(void *ctx);
extern bool sift_pin_cache_evict_one(void *ctx);
#define SIFT_CRASH_POINT_LIST(X) \
	X(f2_col_delta_post_append_pre_commit) \
	X(f2_col_delta_fold_pre_p2) \
	X(f2_col_delta_fold_post_p2) \
	X(f2_derived_tail_move_post_p1_pre_p2) \
	X(f2_derived_tail_move_post_p2) \
	X(f2_proj_refresh_post_p1_pre_p2) \
	X(f2_tier_upload_post_remote_pre_commit) \
	X(f2_tier_evict_post_p2) \
	X(f2_ttl_drop_pre_p2) \
	X(f2_ttl_drop_post_p2)
#ifdef SIFT_TESTING
typedef enum SiftCrashPoint
{
#define X(tag) SIFT_CP_##tag,
	SIFT_CRASH_POINT_LIST(X)
#undef X
	SIFT_CP_COUNT
} SiftCrashPoint;
extern void sift_crash_point(SiftCrashPoint cp);
#define SIFT_CRASH_POINT(tag)			sift_crash_point(SIFT_CP_##tag)
#define SIFT_CRASH_POINT_IF(cond, tag)	do { if (cond) sift_crash_point(SIFT_CP_##tag); } while (0)
#else
#define SIFT_CRASH_POINT(tag)			((void) 0)
#define SIFT_CRASH_POINT_IF(cond, tag)	((void) 0)
#endif
#define SIFT_MODULE_VERSION		"6.0"
extern int	sift_log_min_duration;
extern PGDLLIMPORT int sift_vacuum_parallel_workers;
extern void sift_check_maintain(Oid relid);
extern void sift_log_maint(Relation index, const char *what, TimestampTz start, int64 docs, int64 bytes);
extern void sift_log_stall(Relation index, TimestampTz start);
/* Whether the maintenance lock is taken (sift.index_info, sift.col_index_info) */
extern bool sift_maintenance_busy(Relation index);
typedef enum SiftShrinkBlock
{
	SIFT_SHRINK_OPEN,
	SIFT_SHRINK_STANDBY,
	SIFT_SHRINK_LOCK,
	SIFT_SHRINK_SNAPSHOT,
	SIFT_SHRINK_TAIL_PINNED,
	SIFT_SHRINK_META_SLAB_PINNED,
	SIFT_SHRINK_BELOW_THRESHOLD
} SiftShrinkBlock;
extern const char *sift_shrink_block_name(SiftShrinkBlock why);
/* What the cut of an index left behind goes to its metapage (sift.col_shrink_history): why blocks stay (none: the blocks that are free but not reusable yet are the snapshot's) and, when shrunk, that the file was cut now */
extern bool sift_maintain_f2(Oid relid, const char *what, bool force, int32 *promoted, int32 *merged);
typedef struct SiftIndexStats
{
	int64		segments;		/* immutable segments */
	int64		buffered_rows;	/* rows in write buffers, not in a segment yet */
	int64		rows;			/* rows of the segments, dead ones included */
	int64		dead_rows;
} SiftIndexStats;
extern void sift_bm25_stats(Relation index, SiftIndexStats *st);
extern void sift_col_stats(Relation index, SiftIndexStats *st);
extern void sift_f2_index_stats(Relation index, SiftIndexStats *st);
#if PG_VERSION_NUM >= 180000
extern bool sift_explain_wanted(ExplainState *es);
#else
#define sift_explain_wanted(es) false
#endif
#define SIFT_PROGRESS_UNITS 4096
struct ExplainState;
struct ProgressRow;
typedef struct SiftProgressHandle
{
	uint64		generation;
	TimestampTz epoch;
	int			slot;
} SiftProgressHandle;
extern bool sift_progress_begin(Relation index, SiftJob job);
extern void sift_progress_phase(Relation index, const char *phase);
extern void sift_progress_end(bool began);
extern void sift_progress_end_more(bool began, bool more);
extern bool sift_progress_notices;
extern void sift_progress_build(Relation rel, Relation index, const char *phase);
extern void sift_progress_build_phase(const char *phase, uint64 total);
extern void sift_progress_build_count(uint64 done, uint64 total);
extern void sift_progress_build_pages(uint32 pages);
extern void sift_progress_build_unit(void);
extern void sift_progress_build_rows(uint32 rows);
extern void sift_progress_build_inputs(uint64 published, uint64 remaining);
extern void sift_progress_build_mem(uint64 mem_bytes, uint64 mem_budget, uint64 spills);
extern void sift_progress_build_end(void);
extern void sift_progress_enter(Relation rel, SiftPhaseId phase, const SiftPhaseInputs *inputs);
extern void sift_progress_value(SiftResourceId id, uint64 value);
extern void sift_progress_pass(SiftPhaseId phase);
extern void sift_progress_page(void);
extern void sift_progress_requests(uint64 count);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_progress_gate;
extern PGDLLIMPORT bool sift_test_progress_off;
#endif
struct ExplainState;
typedef struct SiftPhase
{
	const char *id;
	SiftBudgetClass budget;
	uint64		windows;
	const char *operation;
	const char *phase;
	const char *source;
	const char *test_id;
	const char *fixture;
	const char *entry;
	const char *site;
	const char *dimensions;
	const char *variant;
	const char *participants;
	const char *lifecycle;
	const char *pass;
	const char *owners;
} SiftPhase;
typedef struct SiftResource
{
	SiftPhaseId phase;
	SiftBoundUnit unit;
	SiftBoundKind kind;
	const char *unit_name;
	const char *kind_name;
	SiftBoundReduction reduction;
	SiftBoundRole role;
	const char *id;
	const char *expression;
	const char *action;
	const char *site;
	const char *limits;
} SiftResource;
extern const SiftPhase sift_phases[SIFT_PHASE_COUNT];
extern const SiftResource sift_resources[SIFT_RESOURCE_COUNT];
extern const SiftPhase *sift_resource_identity(SiftResourceId id, Datum *schema, Datum *identity);
extern void sift_explain_resource(struct ExplainState *es, SiftResourceId id);
typedef enum SiftNanOp
{
	SIFT_NAN_PL8,
	SIFT_NAN_PL4,
	SIFT_NAN_ACC8,
	SIFT_NAN_ACC4
} SiftNanOp;
#define SIFT_NAN_NOPS 4
extern PGDLLIMPORT uint8 sift_nan_next[SIFT_NAN_NOPS];
static inline SiftNanOp
sift_nan_op(bool avg, bool float4)
{
	return (SiftNanOp) (2 * avg + float4);
}
static inline double
sift_nan_fold(SiftNanOp op, double prev, double next)
{
	const bool	keep_prev = isnan(prev) && (!isnan(next) || !((sift_nan_next[op] >> (2 * sift_f8_signaling(prev) + sift_f8_signaling(next))) & 1));
	return sift_f8_quiet(keep_prev ? prev : next);
}
static inline double
sift_f8_add(SiftNanOp op, double a, double b)
{
	return isnan(a) || isnan(b) ? sift_nan_fold(op, a, b) : float8_pl(a, b);
}
#ifdef SIFT_TESTING
typedef struct SiftPlanWork
{
	uint64		joins;
	uint64		specs;
	uint64		legs;
	uint64		btrees;
	uint64		lateral_copies;
	uint64		plan_passes;
} SiftPlanWork;
extern SiftPlanWork *sift_plan_work;
#define SIFT_PLAN_COUNT(field) do { if (sift_plan_work) sift_plan_work->field++; } while (0)
#else
#define SIFT_PLAN_COUNT(field) ((void) 0)
#endif
extern void sift_xact_touch(void);
extern void sift_syscache_register(int cacheid, SyscacheCallbackFunction fn, Datum arg);
extern int sift_xact_callback(XactCallback fn, void *arg);
extern void sift_xact_keep_for_statement(XactCallback fn);
extern void sift_subxact_callback(SubXactCallback fn, void *arg);
static inline bool
sift_xact_is_end(XactEvent event)
{
	return event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT || event == XACT_EVENT_PREPARE ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT;
}
static inline bool
sift_xact_is_pre_end(XactEvent event)
{
	return event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE;
}
#ifdef SIFT_TESTING
/* Testing knob (sift.test_disk_blocks, 0 = off): the blocks a relation file may grow to before an extension fails as a full disk does */
extern PGDLLIMPORT int sift_test_disk_blocks;
extern void sift_test_check_disk_full(BlockNumber nblocks);
#else
#define sift_test_check_disk_full(nblocks) ((void) 0)
#endif
/* The lines of the error contexts and the catalog of sift resolved for sift_extension_lock ahead of it: a caller that locks Block 0 first resolves them before Block 0 */
extern void sift_extension_prepare(Relation rel);
extern void sift_extension_lock(Relation rel);
extern void sift_extension_unlock(Relation rel);
/* The end of sift_extension_prepare or sift_extension_lock on every path, an error before the lock was granted included */
extern void sift_extension_release(Relation rel);
/* PostgreSQL forbids taking another heavyweight lock while holding an extension lock. */
extern bool sift_extension_any_held(void);
/* The blocks of the main fork, of a fake relcache entry too (RelationGetNumberOfBlocks asserts the relkind, which a fake entry has not) */
/* The blocks of the relation up to nblocks zeroed, the last one returned locked: ExtendBufferedRelTo, which takes the lock itself */
extern Buffer sift_extend_zeroed_to(Relation rel, BlockNumber nblocks);
extern Buffer sift_extend_zeroed_to_bas(Relation rel, BlockNumber nblocks, BufferAccessStrategy bas);
/* Extend [eof, nblocks) through shared buffers when the caller already holds sift_extension_lock(rel); returns the new EOF */
extern BlockNumber sift_extend_zeroed_locked_to(Relation rel, BlockNumber eof, BlockNumber nblocks);
typedef struct SiftTestBoolGuc
{
	const char *name;
	const char *desc;
	bool	   *var;
	bool		boot;
} SiftTestBoolGuc;
typedef struct SiftTestIntGuc
{
	const char *name;
	const char *desc;
	int		   *var;
	int			boot;
	int			min;
	int			max;
	int			flags;
	GucIntAssignHook assign;
	bool		sighup;
} SiftTestIntGuc;
static inline void
sift_test_register_bools(const SiftTestBoolGuc *gucs, int n)
{
	for (int i = 0; i < n; i++)
		DefineCustomBoolVariable(gucs[i].name, gucs[i].desc, NULL,
								 gucs[i].var, gucs[i].boot,
								 PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
}
static inline void
sift_test_register_ints(const SiftTestIntGuc *gucs, int n)
{
	for (int i = 0; i < n; i++)
		DefineCustomIntVariable(gucs[i].name, gucs[i].desc, NULL,
								gucs[i].var, gucs[i].boot, gucs[i].min,
								gucs[i].max ? gucs[i].max : INT_MAX,
								gucs[i].sighup ? PGC_SIGHUP : PGC_USERSET,
								gucs[i].flags | GUC_NOT_IN_SAMPLE,
								NULL, gucs[i].assign, NULL);
}
#define SIFT_TEST_REG_BOOLS(a)		sift_test_register_bools((a), lengthof(a))
#define SIFT_TEST_REG_INTS(a)		sift_test_register_ints((a), lengthof(a))
typedef enum SiftFormatStatus
{
	SIFT_FMT_EMPTY,				/* no block yet: a relation that is being built or was truncated */
	SIFT_FMT_KNOWN,			/* a metapage of a supported format */
	SIFT_FMT_OTHER,				/* a metapage of another format major: a newer release wrote it */
	SIFT_FMT_BAD				/* block 0 is not a metapage of the sift formats */
} SiftFormatStatus;
typedef struct SiftMetaPeek
{
	SiftFormatStatus status;
	uint16		major;
	uint16		minor;
	uint32		flags;			/* SIFT_META_QUARANTINED when the metapage says the index is out of service, whichever format keeps the flag; 0 for a block 0 that is not a metapage */
	uint32		magic;
	uint32		used;
} SiftMetaPeek;
extern void sift_meta_plan_cache_begin(void);
extern void sift_meta_plan_cache_end(void);
extern void sift_meta_plan_cache_begin_glob(const void *glob);
extern void sift_meta_plan_cache_end_glob(bool keep_for_glob);
extern SiftMetaPeek sift_meta_peek_format(Relation rel);
extern bool sift_meta_is_f2(Relation rel);
/* The format major of an existing relation: that of its metapage, that of a new relation while it has none; ERROR for a newer one, damage for a bad block 0 */
extern uint16 sift_meta_resolve_major(Relation rel);
extern uint16 sift_meta_resolve_minor(Relation rel);
extern void sift_meta_memo_inval(Relation rel);
extern bool sift_new_format_journal;
extern uint16 sift_new_relation_format_minor(void);
extern void sift_tbl_push_new_format(uint16 major);
extern void sift_tbl_pop_new_format(void);
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_create_format1;
#endif
#define SIFT_F4_PAYLOAD_SHIFT	29
static inline double
sift_f4_wide(float4 f)
{
	uint32		b;
	uint64		w;
	double		d;
	if (!isnan(f))
		return (double) f;
	memcpy(&b, &f, sizeof(b));
	w = (uint64) (b >> 31) << 63 | UINT64CONST(0x7FF0000000000000) | (uint64) (b & 0x7FFFFF) << SIFT_F4_PAYLOAD_SHIFT;
	memcpy(&d, &w, sizeof(d));
	return d;
}
static inline float4
sift_f4_narrow(double d)
{
	uint64		w;
	uint32		b;
	float4		f;
	if (!isnan(d))
		return (float4) d;
	memcpy(&w, &d, sizeof(w));
	b = (uint32) (w >> 63) << 31 | 0x7F800000 | (uint32) ((w >> SIFT_F4_PAYLOAD_SHIFT) & 0x7FFFFF);
	if ((b & 0x7FFFFF) == 0)
		b |= 0x400000;
	memcpy(&f, &b, sizeof(f));
	return f;
}
static inline double
sift_f4_datum_wide(Datum d)
{
	return sift_f4_wide(DatumGetFloat4(d));
}
static inline Datum
sift_f4_datum(double d)
{
	return Float4GetDatum(sift_f4_narrow(d));
}
#endif	/* SIFT_CORE_FFI_H */
