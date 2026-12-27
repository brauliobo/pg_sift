#ifndef SIFT_CORE_FFI_H
#define SIFT_CORE_FFI_H
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_bm25_host_pg[])(void);
extern void (*const sift_vtbl_core_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_runtime_crt[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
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
#include "core/pg.h"
#include "core/runtime.h"
#include "core/host.h"
#include "storage/buffile.h"
#include "utils/resowner.h"
#include "core/sift.h"
#include "access/xact.h"
#include "storage/ipc.h"
#include "pgtime.h"
#include "core/runtime.h"
#include "datatype/timestamp.h"
#include "commands/explain.h"
#include "utils/relcache.h"
#include "core/compat.h"
#include "core/cachebudget.h"
#include "utils/float.h"
#include "storage/relfilelocator.h"
#include "utils/inval.h"
#include "storage/bufmgr.h"
#include "storage/smgr.h"
#include <core/limits.h>
#include "utils/guc.h"
#include <math.h>
#define SIFT_CHECK_WHOLE	PG_UINT64_MAX	/* a problem of no one segment */
typedef struct SiftCheck SiftCheck;
typedef void (*SiftCheckStep) (void *arg);
extern bool sift_check_step(SiftCheck *ck, uint64 segment, SiftCheckStep step, void *arg);
#define sift_check_relation ((void (*)(SiftCheck *ck, Oid relid, bool heapallindexed)) sift_vtbl_runtime_crt_host[21])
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
extern void sift_require_acl(Oid relid, AclMode any_of);
#define sift_open_target ((Relation (*)(Oid relid, LOCKMODE lock, AclMode any_of)) sift_vtbl_runtime_crt_host[90])
extern Relation sift_try_open_listed(Oid relid, LOCKMODE lock, bool *busy);
extern Relation sift_try_index_open_nowait(Oid relid, LOCKMODE lock, bool *busy);
extern void sift_require_writable(const char *fn);
extern bool sift_may_inspect_rel(Oid rel);
extern void sift_check_catalog_trigger(FunctionCallInfo fcinfo, const char *fn, const char *catalog);
extern void sift_check_inspect(Oid relid);
#define sift_inspect_expect ((void (*)(Oid relid, const char *want, const char *use)) sift_vtbl_runtime_crt_host[84])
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
#define sift_subxact_must_rethrow ((bool (*)(const ErrorData *e)) sift_vtbl_runtime_host_pg[121])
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
#define sift_wait_event ((uint32 (*)(SiftWait w)) sift_vtbl_runtime_host_pg[122])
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
#define sift_horizon ((FullTransactionId (*)(Relation index)) sift_vtbl_runtime_crt_host[45])
extern void sift_horizon_vacuum_read_begin(Relation index);
extern void sift_horizon_vacuum_read_pin(Relation index);
extern void sift_horizon_vacuum_read_end(Relation index);
extern void sift_horizon_vacuum_read_end_lockrel(LockRelId lock_rel);
#define sift_horizon_read_guard ((bool (*)(Relation index)) sift_vtbl_runtime_crt_host[46])
#define sift_horizon_read_unguard ((void (*)(Relation index, bool guarded)) sift_vtbl_runtime_crt[21])
extern XLogRecPtr sift_standby_replay_floor(void);
typedef struct SiftSortRun SiftSortRun;
typedef struct SiftSortRunSet
{
	MemoryContext cxt;			/* what the set keeps in memory, the buffers of its files included */
	ResourceOwner resowner;		/* owns the temp files until sift_srun_reset, independent of subxact/topxact commit order */
	uint32		recsz;
	SiftSortRun    *runs;			/* oldest first */
	uint32		nruns;
	uint32		capruns;
} SiftSortRunSet;
#define sift_srun_reset ((void (*)(SiftSortRunSet *s)) sift_vtbl_runtime_host_pg[118])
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
#define zone_open ((ZoneOff * (*)(MemoryContext cxt, const pg_tz *tz)) sift_vtbl_runtime_host_pg[128])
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
#define sift_pin_cache_oldest ((uint64 (*)(void *ctx)) sift_vtbl_runtime_host_pg[94])
#define sift_pin_cache_evict_one ((bool (*)(void *ctx)) sift_vtbl_runtime_host_pg[93])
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
#define sift_crash_point ((void (*)(SiftCrashPoint cp)) sift_vtbl_runtime_host_pg_testing[1])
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
#define sift_shrink_block_name ((const char *(*)(SiftShrinkBlock why)) sift_vtbl_core_host_pg[13])
extern bool sift_maintain_f2(Oid relid, const char *what, bool force, int32 *promoted, int32 *merged);
typedef struct SiftIndexStats SiftIndexStats;
extern void sift_bm25_stats(Relation index, SiftIndexStats *st);
extern void sift_col_stats(Relation index, SiftIndexStats *st);
#define sift_f2_index_stats ((void (*)(Relation index, SiftIndexStats *st)) sift_vtbl_f2_storage_host_pg[121])
#if PG_VERSION_NUM >= 180000
extern bool sift_explain_wanted(ExplainState *es);
#else
#define sift_explain_wanted(es) false
#endif
#define SIFT_PROGRESS_UNITS 4096
struct ExplainState;
#define sift_progress_begin ((bool (*)(Relation index, SiftJob job)) sift_vtbl_runtime_crt[44])
#define sift_progress_phase ((void (*)(Relation index, const char *phase)) sift_vtbl_runtime_crt[50])
#define sift_progress_end ((void (*)(bool began)) sift_vtbl_runtime_crt[47])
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
#define sift_xact_keep_for_statement ((void (*)(XactCallback fn)) sift_vtbl_runtime_host_pg[123])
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
extern PGDLLIMPORT int sift_test_disk_blocks;
#define sift_test_check_disk_full ((void (*)(BlockNumber nblocks)) sift_vtbl_runtime_host_pg_testing[16])
#else
#define sift_test_check_disk_full(nblocks) ((void) 0)
#endif
extern void sift_extension_prepare(Relation rel);
extern void sift_extension_lock(Relation rel);
extern void sift_extension_unlock(Relation rel);
extern void sift_extension_release(Relation rel);
extern bool sift_extension_any_held(void);
#define sift_extend_zeroed_to ((Buffer (*)(Relation rel, BlockNumber nblocks)) sift_vtbl_runtime_host_pg[35])
#define sift_extend_zeroed_to_bas ((Buffer (*)(Relation rel, BlockNumber nblocks, BufferAccessStrategy bas)) sift_vtbl_runtime_host_pg[36])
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
#define sift_meta_is_f2 ((bool (*)(Relation rel)) sift_vtbl_runtime_crt_host[7])
#define sift_meta_resolve_major ((uint16 (*)(Relation rel)) sift_vtbl_runtime_crt_host[9])
extern uint16 sift_meta_resolve_minor(Relation rel);
#define sift_meta_memo_inval ((void (*)(Relation rel)) sift_vtbl_runtime_host_pg[80])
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
#include <float.h>
#include "access/transam.h"
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_merge_max_kb;
extern PGDLLIMPORT int sift_test_room_segments;
extern PGDLLIMPORT bool sift_test_no_heap_positions;
extern PGDLLIMPORT int64 sift_maint_wait_max_us;
#define sift_maint_relocate_test ((bool (*)(Relation rel, uint64 recut)) sift_vtbl_runtime_host_pg_testing[6])
#endif
typedef struct SiftSegEntry SiftSegEntry;
extern bool sift_maint_lock(Relation index, bool wait);
extern void sift_maint_unlock(Relation index);
extern void sift_maint_options_written(Relation index);
#define sift_maint_worker_failed ((void (*)(const char *kind, Oid indexoid, const char *name, MemoryContext cx)) sift_vtbl_bm25_host_pg[19])
extern bool sift_maint_request_worker(Relation index, SiftWorkerKind kind);
typedef enum SiftStepResult
{
	SIFT_STEP_IDLE,				/* nothing to do */
	SIFT_STEP_DONE,
	SIFT_STEP_FAILED,			/* rolled back, its blocks returned, reported and counted */
	SIFT_STEP_BUSY				/* nothing was done because the maintenance lock or the segments were held: work may be left, look again */
} SiftStepResult;
typedef SiftStepResult (*SiftWorkerStep) (Oid indexoid, TimestampTz start, bool last);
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
#define sift_mops_register ((void (*)(const SiftMaintOps *ops)) sift_vtbl_agg_plan_host_pg[370])
extern void sift_bm25_maint_init(void);
extern void sift_mops_after_seal(const SiftMaintOps *ops, Relation index, bool allow_self_promote);
extern void sift_maint_after_seal(Relation index, bool allow_self_promote);
extern void sift_mops_self_promote(const SiftMaintOps *ops, Relation index);
extern void sift_maint_self_promote(Relation index);
extern int	sift_mops_promote(const SiftMaintOps *ops, Relation index, bool wait, int limit);
extern bool sift_mops_make_room(const SiftMaintOps *ops, Relation index);
extern bool sift_maint_make_room(Relation index);
extern bool sift_mops_merge_step(const SiftMaintOps *ops, Relation index, bool wait);
extern void sift_mops_reclaim_space(const SiftMaintOps *ops, Relation index, int elevel);
extern IndexBulkDeleteResult *sift_mops_bulkdelete(const SiftMaintOps *ops, IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_mops_vacuumcleanup(const SiftMaintOps *ops, IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
extern Relation sift_mops_open_maintain(const SiftMaintOps *ops, Oid indexoid);
extern Datum sift_mops_sql_promote(const SiftMaintOps *ops, PG_FUNCTION_ARGS);
extern Datum sift_mops_sql_merge(const SiftMaintOps *ops, PG_FUNCTION_ARGS);
extern int	sift_mops_rewrite(const SiftMaintOps *ops, Relation index);
extern int64 sift_maint_orphan_sweep(Relation index);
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
#include "nodes/pathnodes.h"
#include "port/atomics.h"
#include "storage/lwlock.h"
#include "utils/timestamp.h"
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
#define sift_qset_add ((void (*)(const RelFileLocator *loc)) sift_vtbl_agg_plan_host_pg[376])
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
typedef struct SiftSortRunCur
{
	const SiftSortRun *run;
	uint32		recsz;
	uint64		pos;
	int64		blkno;
	char	   *blk;
} SiftSortRunCur;
#endif /* SIFT_CORE_FFI_H */
