#include "postgres.h"
#include "access/detoast.h"
#include "access/relation.h"
#include "access/subtrans.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "access/visibilitymap.h"
#include "access/xlogutils.h"
#include "catalog/namespace.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#if PG_VERSION_NUM >= 190000
#include "commands/repack.h"
#else
#include "commands/cluster.h"
#endif
#include "commands/progress.h"
#include "executor/instrument.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parse_expr.h"
#include "parser/parse_relation.h"
#include "parser/parse_type.h"
#include "pgstat.h"
#include "storage/lock.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/granule/filter.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/sift.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "core/scan_types.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/ffi.h"

static inline uint64
sift_tbl_tid_pack(const ItemPointerData *tid)
{
	return ((uint64) ItemPointerGetBlockNumber(tid) << 16) | ItemPointerGetOffsetNumber(tid);
}

#ifdef SIFT_TESTING
extern SiftStatus sift_rs_test_vm_lease_fill(int n, int *out, SiftErrBuf *err);
extern SiftStatus sift_rs_test_locate_ref(Oid oid, uint64 tid, bool *found, SiftErrBuf *err);
extern SiftStatus sift_rs_test_set_next_vblock(Oid oid, uint64 vb, SiftErrBuf *err);
extern SiftStatus sift_rs_test_delta_maintenance(Oid oid, bool gc, int64 *bytes, SiftErrBuf *err);
extern SiftStatus sift_rs_test_filter_pages_run(Relation rel, Snapshot s, const Size *pages, int np, int n, int64 *growth, SiftErrBuf *err);
extern uint64 sift_rs_test_maint_budgeted_vm_seed(Relation rel, int32 budget, uint64 *oldest_out);
extern SiftStatus sift_rs_test_maint_budgeted_vm_body(Relation rel, uint64 oldest, int64 *removed, bool *incomplete, SiftErrBuf *err);
extern void sift_rs_test_plan_index_run(Relation idx, IndexScanDesc scan, IndexScanDesc probe, Size bytes, Size ref_size, char *out, Size cap);
extern SiftStatus sift_rs_test_plan_table_run(Relation rel, Snapshot s, Size bytes, Size ref_size, char *out, Size cap, SiftErrBuf *err);
extern SiftStatus sift_rs_test_vm_lease_floor(Oid oid, int64 next_vb, int64 *out, SiftErrBuf *err);
extern void sift_rs_test_scan_work_fmt(char *buf, Size cap);
extern SiftStatus sift_rs_test_tbl_par_scan_run(Oid oid, const char *step, int64 pw, int64 *out, SiftErrBuf *err);
extern int64 sift_rs_test_f2_gcache_refs(void);
extern int64 sift_rs_test_chain_cache_pages(void);
extern int64 sift_rs_test_f2_cd_reads(void);
extern int64 sift_rs_test_cd_reencodes(void);
extern int64 sift_rs_test_cd_partlist_reads(void);
extern void sift_tbl_test_rowlock_stats_run(int64 *t, int64 *c, int64 *co);
extern int64 sift_tbl_test_rowlock_flag_count(uint16 flag);
#define F2_TEST_I64(fn, target) PG_FUNCTION_INFO_V1(fn); Datum fn(PG_FUNCTION_ARGS) { PG_RETURN_INT64(target); }
#define F2_TEST_FN(fn) PG_FUNCTION_INFO_V1(fn); Datum fn(PG_FUNCTION_ARGS)
#define F2_TEST_RS_I64(fn, call) F2_TEST_FN(fn) { int64 out = 0; SIFT_RS_CALL(NULL, call); PG_RETURN_INT64(out); }
F2_TEST_I64(sift_test_f2_gcache_refs, sift_rs_test_f2_gcache_refs())
F2_TEST_I64(sift_test_chain_cache_pages, sift_rs_test_chain_cache_pages())
F2_TEST_I64(sift_test_f2_cd_reads, sift_rs_test_f2_cd_reads())
F2_TEST_I64(sift_test_col_delta_reencodes, sift_rs_test_cd_reencodes())
F2_TEST_I64(sift_test_col_delta_partlist_reads, sift_rs_test_cd_partlist_reads())
F2_TEST_I64(sift_test_rowlock_staged, sift_tbl_test_rowlock_flag_count(SIFT_ROWLOCK_STAGED_INSERT))
F2_TEST_I64(sift_test_rowlock_prepared, sift_tbl_test_rowlock_flag_count(SIFT_ROWLOCK_PREPARE_HELD))
F2_TEST_I64(sift_test_vm_horizon_xid, sift_vm_horizon_xid(FullTransactionIdFromU64((uint64) PG_GETARG_INT64(0)), FullTransactionIdFromU64((uint64) PG_GETARG_INT64(1))))
F2_TEST_RS_I64(sift_test_vm_lease_floor, sift_rs_test_vm_lease_floor(PG_GETARG_OID(0), PG_GETARG_INT64(1), &out, &_sift_eb))
F2_TEST_RS_I64(sift_test_tbl_par_scan, sift_rs_test_tbl_par_scan_run(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), sift_f2_plan_window(), &out, &_sift_eb))
F2_TEST_RS_I64(sift_test_delta_maintenance, sift_rs_test_delta_maintenance(PG_GETARG_OID(0), PG_GETARG_BOOL(1), &out, &_sift_eb))
F2_TEST_FN(sift_test_tbl_set_next_vblock) {
	SIFT_RS_CALL(NULL, sift_rs_test_set_next_vblock(PG_GETARG_OID(0), (uint64) PG_GETARG_INT64(1), &_sift_eb));
	PG_RETURN_VOID();
}
F2_TEST_FN(sift_test_vm_lease_fill) {
	int out = 0;
	SIFT_RS_CALL(NULL, sift_rs_test_vm_lease_fill(PG_GETARG_INT32(0), &out, &_sift_eb));
	PG_RETURN_INT32(out);
}
F2_TEST_FN(sift_test_f2_locate_ref) {
	bool f = false;
	SIFT_RS_CALL(NULL, sift_rs_test_locate_ref(PG_GETARG_OID(0), sift_tbl_tid_pack((ItemPointer) PG_GETARG_POINTER(1)), &f, &_sift_eb));
	PG_RETURN_BOOL(f);
}
F2_TEST_FN(sift_test_tbl_scan_work) {
	char buf[256];
	sift_rs_test_scan_work_fmt(buf, sizeof(buf));
	PG_RETURN_TEXT_P(cstring_to_text(buf));
}
F2_TEST_FN(sift_test_f2_filter_pages) {
	Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Datum *pages;
	int npages;
	int64 growth = 0;
	deconstruct_array_builtin(PG_GETARG_ARRAYTYPE_P(1), TIDOID, &pages, NULL, &npages);
	SIFT_RS_CALL(rel, sift_rs_test_filter_pages_run(rel, GetActiveSnapshot(), (const Size *) pages, npages, PG_GETARG_INT32(2), &growth, &_sift_eb));
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT64(growth);
}
F2_TEST_FN(sift_test_vm_redo_set) {
	bytea *data = PG_GETARG_BYTEA_PP(0);
	DecodedXLogRecord rec = {.max_block_id = -1, .main_data = (char *) VARDATA_ANY(data), .main_data_len = VARSIZE_ANY_EXHDR(data)};
	XLogReaderState rdr = {.record = &rec};
	rec.header.xl_info = SIFT_XLOG_VM_SET;
	sift_vm_redo_test(&rdr);
	PG_RETURN_VOID();
}
F2_TEST_FN(sift_test_maint_budgeted_vm) {
	Relation rel = sift_open_target(PG_GETARG_OID(0), ShareUpdateExclusiveLock, ACL_MAINTAIN);
	uint64 oldest = 0, seed = sift_rs_test_maint_budgeted_vm_seed(rel, PG_GETARG_INT32(1), &oldest);
	int64 removed = 0;
	bool inc = false, nulls[2] = {0};
	Datum result[2];
	(void) sift_maint_step_begin();
	pgWalUsage.wal_bytes += seed;
	PG_TRY();
	{
		SIFT_RS_CALL(rel, sift_rs_test_maint_budgeted_vm_body(rel, oldest, &removed, &inc, &_sift_eb));
	}
	PG_FINALLY();
	{
		sift_maint_step_end();
		pgWalUsage.wal_bytes -= seed;
	}
	PG_END_TRY();
	relation_close(rel, NoLock);
	result[0] = BoolGetDatum(inc);
	result[1] = Int64GetDatum(removed);
	return sift_result_row(fcinfo, result, nulls);
}
F2_TEST_FN(sift_test_f2_wait_meta_cleanup) {
	Relation r = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer b;
	sift_tbl_require(r);
	b = sift_blk_pin(r, SIFT_METAPAGE_BLKNO);
	LockBufferForCleanup(b);
	UnlockReleaseBuffer(b);
	relation_close(r, AccessShareLock);
	PG_RETURN_BOOL(true);
}
F2_TEST_FN(sift_test_plan_pages) {
	Oid oid = sift_rel_must_exist(PG_GETARG_OID(0));
	Size bytes = PG_GETARG_INT32(1);
	Snapshot snap = GetActiveSnapshot();
	char buf[128];
	if (get_rel_relkind(oid) == RELKIND_INDEX) {
		Relation index = index_open(oid, AccessShareLock), heap = table_open(index->rd_index->indrelid, AccessShareLock);
		IndexScanDesc scan = sift_index_beginscan(heap, index, snap, 0), probe = sift_index_beginscan(heap, index, snap, 0);
		index_rescan(scan, NULL, 0, NULL, 0);
		index_rescan(probe, NULL, 0, NULL, 0);
		sift_rs_test_plan_index_run(index, scan, probe, bytes, sizeof(SiftParPartRef), buf, sizeof(buf));
		index_endscan(probe);
		index_endscan(scan);
		table_close(heap, AccessShareLock);
		index_close(index, AccessShareLock);
	} else {
		Relation rel = table_open(oid, AccessShareLock);
		SIFT_RS_CALL(rel, sift_rs_test_plan_table_run(rel, snap, bytes, sizeof(SiftParPartRef), buf, sizeof(buf), &_sift_eb));
		table_close(rel, AccessShareLock);
	}
	PG_RETURN_TEXT_P(cstring_to_text(buf));
}
F2_TEST_FN(sift_test_rowlock_stats) {
	int64 t = 0, c = 0, co = 0;
	Datum v[3];
	bool n[3] = {false};
	sift_tbl_test_rowlock_stats_run(&t, &c, &co);
	v[0] = Int64GetDatum(t);
	v[1] = Int64GetDatum(c);
	v[2] = Int64GetDatum(co);
	return sift_result_row(fcinfo, v, n);
}
#endif
