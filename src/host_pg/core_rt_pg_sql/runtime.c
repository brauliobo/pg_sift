#include "host_pg/ffi_pg.h"
#include "core/ffi.h"
#include "executor/spi.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/acl.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"
#include "access/heapam.h"
#include "access/xlogutils.h"
#include "catalog/namespace.h"
#include "catalog/pg_authid_d.h"
#include "catalog/pg_proc.h"
#include "commands/defrem.h"
#include "commands/progress.h"
#include "nodes/makefuncs.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/json.h"
#include "utils/jsonfuncs.h"
#include "agg/ffi.h"
#include "agg/planning.h"
#include "agg/topn/ffi.h"
#include "bm25/ffi.h"
#include "bm25/runs.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/int.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/lane.h"
#include "core/f2/ffi.h"
#include "core/maint/maint.h"
#include "core/shm/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/sift.h"
#include "table/ffi.h"
#include "table/f1/ffi.h"
#include "agg/ext.h"
#include "agg/hybrid/hybrid.h"
#include "agg/par/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/vexpr/vexpr.h"
#include "bm25/eval/int.h"
#include "col/f1/ffi.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/compact/compact.h"
#include "col/f2/ffi.h"
#include "col/f2/portable.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/tier/ffi.h"
#include "col/ffi.h"
#include "col/shred/shred.h"
#include "col/skip/skip.h"
#include "table/f2/ffi.h"
#include "table/f2/lock/ffi.h"
#define CRT_TRY SiftStatus status; SIFT_HOST_TRY(err, status) {
#define CRT_BEGIN(proto) extern proto; proto { CRT_TRY
#define CRT_FINISH } SIFT_HOST_CATCH(); return status;
#define CRT_END CRT_FINISH }

CRT_BEGIN(SiftStatus sift_crt_pg_owner_sql(void *p0, uint64 u0, SiftErrBuf *err))
	const SiftOwnerSql *q = p0;
	Oid rel = (Oid) u0, owner, uid;
	HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum(rel));
	int sec, nest;
	bool pushed = !ActiveSnapshotSet();
	volatile bool spi = false;
	SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for relation %u", rel);
	owner = ((Form_pg_class) GETSTRUCT(tup))->relowner;
	ReleaseSysCache(tup);
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(owner, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	if (pushed)
		PushActiveSnapshot(GetTransactionSnapshot());
	PG_TRY(); {
		SPI_connect();
		spi = true;
		SIFT_INVARIANT(SPI_execute_with_args(q->sql, q->nargs, (Oid *) q->types, (Datum *) q->values, q->nulls, q->read_only, q->limit) == q->expect, "sift: could not run a statement as the owner of a relation: %s", q->sql);
		if (q->rows)
			q->rows(q->out);
	} PG_FINALLY(); {
		if (spi)
			SPI_finish();
		if (pushed)
			PopActiveSnapshot();
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	} PG_END_TRY();
CRT_END
CRT_BEGIN(SiftStatus sift_crt_pg_first_attr(uint64 u0, uint64 *out_u1, uint64 *out_ret, SiftErrBuf *err))
	bool nl = false;
	Datum d = GetAttributeByNum(DatumGetHeapTupleHeader((Datum) u0), 1, &nl);
	*out_u1 = nl;
	*out_ret = (uint64) d;
CRT_END
extern SiftStatus sift_crt_pg_invalidations(void **out_p0, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_invalidations(void **out_p0, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY SharedInvalidationMessage *ms = NULL;
		bool init_f = false;
		int nm = xactGetCommittedInvalidationMessages(&ms, &init_f), k = 0;
		Oid *out = nm > 0 ? palloc(sizeof(Oid) * (size_t) nm) : NULL;
		for (int j = 0; j < nm; j++)
			if (ms[j].id == SHAREDINVALRELCACHE_ID && ms[j].rc.dbId == MyDatabaseId && OidIsValid(ms[j].rc.relId))
				out[k++] = ms[j].rc.relId;
		if (ms)
			pfree(ms);
		*out_ret = (*out_p0 = out, (uint64) k); CRT_FINISH
}
extern SiftStatus sift_crt_pg_scan_indexes(Relation p0, void *p1, uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err);
SiftStatus sift_crt_pg_scan_indexes(Relation p0, void *p1, uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err)
{
	CRT_TRY ScanKeyData k;
		SysScanDesc sc;
		HeapTuple t;
		uint64 *out = p1;
		int n = 0;
		ScanKeyInit(&k, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) u0));
		sc = systable_beginscan(p0, IndexIndrelidIndexId, true, SnapshotSelf, 1, &k);
		while (HeapTupleIsValid(t = systable_getnext(sc)) && n < (int) i1) {
			Form_pg_index ix = (Form_pg_index) GETSTRUCT(t);
			out[n * 2] = ((uint64) ix->indislive << 32) | ix->indexrelid;
			out[n * 2 + 1] = HeapTupleHeaderGetXmin(t->t_data);
			n++;
		}
		*out_ret = (systable_endscan(sc), (uint64) n); CRT_FINISH
}

CRT_BEGIN(SiftStatus sift_crt_pg_try_relation(uint64 oid, int64 lock, uint64 *out_ret, SiftErrBuf *err))
	Relation rel = try_relation_open((Oid) oid, (LOCKMODE) lock);
	if (rel && RELATION_IS_OTHER_TEMP(rel))
	{
		relation_close(rel, (LOCKMODE) lock);
		rel = NULL;
	}
	*out_ret = (uintptr_t) rel;
CRT_END

CRT_BEGIN(SiftStatus sift_crt_pg_unlock_oid(uint64 oid, int64 lock, SiftErrBuf *err))
	UnlockRelationOid((Oid) oid, (LOCKMODE) lock);
CRT_END

CRT_BEGIN(SiftStatus sift_crt_pg_parallel_launch(ParallelContext *pcxt, uint64 *out_ret, SiftErrBuf *err))
	LaunchParallelWorkers(pcxt);
	*out_ret = pcxt->nworkers_launched;
#ifdef SIFT_TESTING
	if (pcxt->nworkers_launched > 0)
		elog(DEBUG1, "sift test: launched %d PG parallel helpers", pcxt->nworkers_launched);
#endif
CRT_END

CRT_BEGIN(SiftStatus sift_crt_pg_start_tx(SiftErrBuf *err))
	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	PushActiveSnapshot(GetTransactionSnapshot());
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail && strstr(sift_test_dsm_fail, "maint_rescan"))
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the rescan of the database fails (maint_rescan)")));
#endif
CRT_END

CRT_BEGIN(SiftStatus sift_crt_pg_pace_enter(uint64 u0, int64 i1, uint64 *out_ret, SiftErrBuf *err))
	Oid relid = (Oid) u0;
	int rel_rate = -1;
	int eff_rate;
	(void) i1;
	if (!sift_may_inspect_rel(relid))
		*out_ret = 0;
	else
	{
		Relation rel = try_relation_open(relid, AccessShareLock);
		if (rel != NULL)
		{
			rel_rate = sift_maint_options(rel)->wal_rate;
			relation_close(rel, AccessShareLock);
		}
		eff_rate = rel_rate < 0 ? sift_maintenance_wal_rate : rel_rate;
		*out_ret = (eff_rate > 0 && sift_f2_pace_fg_enter(eff_rate, rel_rate > 0 ? relid : InvalidOid));
	}
CRT_END
