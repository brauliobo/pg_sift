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
#include "core/shm/dsmreg.h"
#include "core/host.h"
#include "storage/buffile.h"
#include "utils/resowner.h"
#include "core/errctx.h"
#include "core/sift.h"
#include "access/xact.h"
#include "storage/ipc.h"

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

/* ck NULL: runs step, errors raise. Else a corruption it raises becomes a row of segment (SIFT_CHECK_WHOLE: none); false once max_problems are found */
extern bool sift_check_step(SiftCheck *ck, uint64 segment, SiftCheckStep step, void *arg);

/* The verifier of an index or sift_table by its kind; ck NULL raises */
extern void sift_check_relation(SiftCheck *ck, Oid relid, bool heapallindexed);

/* Each opens the relation, checks that the caller may maintain it and verifies it: col/f1/verify.c, bm25/segment/sql.c, table/funcs.c */
extern void sift_col_check(SiftCheck *ck, Oid indexoid, bool heapallindexed);
extern void sift_bm25_check(SiftCheck *ck, Oid indexoid, bool heapallindexed);
extern void sift_tbl_check(SiftCheck *ck, Oid relid);

/* Does lower() of the collation fold the ASCII capitals as C does (a deterministic collation of a UTF-8 database whose lower case of A..Z is a..z: not Turkic)? false for no collation */
extern bool sift_collation_ascii_lower(Oid collid);

typedef struct SiftDependScan
{
	Relation	catalog;
	SysScanDesc scan;
	bool		dependents;
} SiftDependScan;

/* An edge: the relation at its other end and that end's column, the column of the object scanned (0: the whole object) and the dependency type */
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

/* sift_may_inspect for another role */
extern bool sift_may_inspect_as(Oid user, Oid heap);

/* Whether the caller is a member of pg_read_all_stats; sift_require_stats_reader errors unless it is, naming the function fn */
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

/* Errors in a read-only transaction and during recovery: the check of a function, named fn, that writes a relation */
extern void sift_require_writable(const char *fn);

/* sift_may_inspect of the table of an index, or of a table: what the registries of the server (quarantine, jobs, progress) filter their rows by */
extern bool sift_may_inspect_rel(Oid rel);

/* Errors unless the trigger function fn was called as a BEFORE ROW trigger of the catalog table ("sift.table_paths") of the extension */
extern void sift_check_catalog_trigger(FunctionCallInfo fcinfo, const char *fn, const char *catalog);

/* Errors unless sift_may_inspect: relid is a sift index, or a sift_table */
extern void sift_check_inspect(Oid relid);

/* Errors unless the relation uses the access method want ("sift", "sift_col"; NULL: any sift one); one of another sift access method is named with the function that serves it (use, may be NULL) */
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

/* Runs q as the owner of the relation rel: the user, the search_path, the snapshot and the SPI connection of the caller are back whatever the statement does */
extern void sift_owner_sql(Oid rel, const SiftOwnerSql *q);

/* Does this backend run a lazy VACUUM (its transaction id is left out of snapshots and of the horizon)? */
extern bool sift_in_vacuum(void);

/* True where this backend cannot assign a transaction id: the leader of a parallel VACUUM runs the cleanup of the indexes that have no parallel pass in parallel mode */
extern bool sift_xid_unassignable(void);

/* May this backend write a catalog row: not in a VACUUM, not in a parallel operation */
extern bool sift_catalog_write_ok(void);
extern void sift_catalog_write_guard(const char *what);

/* The writers: CatalogTupleUpdate/Insert/Delete (tup: the new version, tid: the row), recordDependencyOn, deleteDependencyRecordsForSpecific, CreateTrigger, performDeletion (restrict, internal), DefineIndex, heap_create_with_catalog, ATExecChangeOwner */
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

/* The wait event of w, registered with the server (WaitEventExtensionNew) by the first backend that waits in it: the same id for the whole cluster */
extern uint32 sift_wait_event(SiftWait w);

/* Sleeps ms milliseconds on the process latch under the wait event w, and looks for an interrupt: a cancel, SIGTERM or the end of the postmaster wakes the sleep */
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

/* Where bgw_extra holds the identity of the registrar's build: what a worker passes in it must end before */
#define SIFT_BGW_BUILD_OFFSET (BGW_EXTRALEN - SIFT_DSM_CODE_ID_BYTES)

extern void sift_bgw_stamp_build(BackgroundWorker *bw);
/* In a dynamic background worker: ERROR when its registrar runs another build. Called before the worker reads bgw_extra or shared memory */
extern void sift_bgw_check_build(void);

/*
 * The horizon computed anew: the one GlobalVis caches only moves when this backend takes a snapshot, so a backend without one (the maintenance worker, or a merge that takes long) would
 * not see the extents it freed become reusable. Records before it are reusable.
 */
extern FullTransactionId sift_horizon(Relation index);

/*
 * A VACUUM is left out of every horizon (PROC_IN_VACUUM): the extents a writer releases while the VACUUM reads the manifest of an index would be reusable the moment the writer commits, under
 * the feet of the reader. Between begin and end of the read, the extents released stay in the quarantine of the allocator (sift_horizon_vacuum_reading); the writers never wait.
 */
extern void sift_horizon_vacuum_read_begin(Relation index);
/* Read-only pin for readers guarding already-existing blocks (zero horizon lookup; blocks self-reclaim while held) */
extern void sift_horizon_vacuum_read_pin(Relation index);
extern void sift_horizon_vacuum_read_end(Relation index);
extern void sift_horizon_vacuum_read_end_lockrel(LockRelId lock_rel);
/* The guard of a read only where the xmin of this backend leaves the horizon (PROC_XMIN_FLAGS: a VACUUM, a safe concurrent build) or it has no snapshot; true when taken, for unguard */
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

static inline bool sift_srun_active(const SiftSortRunSet *s) { return s->nruns > 0 || s->resowner != NULL; }
/* Closes the files; the set is empty and usable again */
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

/* In a PG_CATCH: the raised error copied into cx (the context of the caller, not the one the error was raised in) and flushed */
static inline ErrorData *
sift_error_take(MemoryContext cx)
{
	ErrorData  *e;

	MemoryContextSwitchTo(cx);
	e = CopyErrorData();
	FlushErrorState();
	return e;
}

/* After sift_error_take: an error of the close is dropped, the BufFile left to the resource owner */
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

#endif
