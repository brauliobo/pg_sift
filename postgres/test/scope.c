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
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
extern const struct {
	void (*sift_rs_test_plan_index_run)(Relation idx, IndexScanDesc scan, IndexScanDesc probe, Size bytes, Size ref_size, char *out, Size cap);
	uint64 (*sift_rs_test_maint_budgeted_vm_seed)(Relation rel, int32 budget, uint64 *oldest_out);
	SiftStatus (*sift_rs_test_plan_table_run)(Relation rel, Snapshot s, Size bytes, Size ref_size, char *out, Size cap, SiftErrBuf *err);
	SiftStatus (*sift_rs_test_vm_lease_floor)(Oid oid, int64 next_vb, int64 *out, SiftErrBuf *err);
	SiftStatus (*sift_rs_test_filter_pages_run)(Relation rel, Snapshot s, const Size *pages, int np, int n, int64 *growth, SiftErrBuf *err);
	SiftStatus (*sift_rs_test_maint_budgeted_vm_body)(Relation rel, uint64 oldest, int64 *removed, bool *incomplete, SiftErrBuf *err);
	SiftStatus (*sift_rs_test_locate_ref)(Oid oid, uint64 tid, bool *found, SiftErrBuf *err);
	SiftStatus (*sift_rs_test_set_next_vblock)(Oid oid, uint64 vb, SiftErrBuf *err);
	SiftStatus (*sift_rs_test_delta_maintenance)(Oid oid, bool gc, int64 *bytes, SiftErrBuf *err);
	SiftStatus (*sift_rs_test_tbl_par_scan_run)(Oid oid, const char *step, int64 pw, int64 *out, SiftErrBuf *err);
	void (*sift_rs_test_scan_work_fmt)(char *buf, Size cap);
} sift_fn_tbl_1_test_sql;
#define sift_rs_test_plan_index_run (sift_fn_tbl_1_test_sql.sift_rs_test_plan_index_run)
#define sift_rs_test_maint_budgeted_vm_seed (sift_fn_tbl_1_test_sql.sift_rs_test_maint_budgeted_vm_seed)
#define sift_rs_test_plan_table_run (sift_fn_tbl_1_test_sql.sift_rs_test_plan_table_run)
#define sift_rs_test_vm_lease_floor (sift_fn_tbl_1_test_sql.sift_rs_test_vm_lease_floor)
#define sift_rs_test_filter_pages_run (sift_fn_tbl_1_test_sql.sift_rs_test_filter_pages_run)
#define sift_rs_test_maint_budgeted_vm_body (sift_fn_tbl_1_test_sql.sift_rs_test_maint_budgeted_vm_body)
#define sift_rs_test_locate_ref (sift_fn_tbl_1_test_sql.sift_rs_test_locate_ref)
#define sift_rs_test_set_next_vblock (sift_fn_tbl_1_test_sql.sift_rs_test_set_next_vblock)
#define sift_rs_test_delta_maintenance (sift_fn_tbl_1_test_sql.sift_rs_test_delta_maintenance)
#define sift_rs_test_tbl_par_scan_run (sift_fn_tbl_1_test_sql.sift_rs_test_tbl_par_scan_run)
#define sift_rs_test_scan_work_fmt (sift_fn_tbl_1_test_sql.sift_rs_test_scan_work_fmt)
static inline uint64 sift_tbl_tid_pack(const ItemPointerData *tid) { return ((uint64) ItemPointerGetBlockNumber(tid) << 16) | ItemPointerGetOffsetNumber(tid); }
#ifdef SIFT_TESTING
extern SiftStatus sift_rs_test_vm_lease_fill(int n, int *out, SiftErrBuf *err);
#define sift_rs_test_f2_gcache_refs ((int64 (*)(void)) sift_vtbl_table_host_pg[28])
#define sift_rs_test_chain_cache_pages ((int64 (*)(void)) sift_vtbl_table_host_pg_testing[0])
#define sift_rs_test_f2_cd_reads ((int64 (*)(void)) sift_vtbl_table_host_pg_testing[1])
#define sift_rs_test_cd_reencodes ((int64 (*)(void)) sift_vtbl_table_host_pg[27])
#define sift_rs_test_cd_partlist_reads ((int64 (*)(void)) sift_vtbl_table_host_pg[26])
#define sift_tbl_test_rowlock_stats_run ((void (*)(int64 *t, int64 *c, int64 *co)) sift_vtbl_table_host_pg[64])
#define sift_tbl_test_rowlock_flag_count ((int64 (*)(uint16 flag)) sift_vtbl_table_host_pg[63])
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
#ifdef SIFT_TESTING
#include "access/relation.h"
#include "access/table.h"
#include "catalog/index.h"
#include "common/md5.h"
#include "fmgr.h"
#include "funcapi.h"
#include "storage/lmgr.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "col/f2/f2.h"
#include "col/f2/cube/int.h"
#include "col/f2/journal.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "postgres/ffi.h"
#define sift_rs_f2b_scope_note ((void (*)(const char *mode, bool built)) sift_vtbl_f2_scope_host_pg_testing[2])
#define sift_rs_f2b_test_sql ((Datum (*)(FunctionCallInfo fcinfo, int32 which)) sift_vtbl_f2_scope_host_pg_testing[3])
void sift_f2_scope_note(const char *mode, bool built) { sift_rs_f2b_scope_note(mode, built); }
#define F2S_TEST_SQL_TRAMP(fn, id) \
	PG_FUNCTION_INFO_V1(fn); \
	PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS) { return sift_rs_f2b_test_sql(fcinfo, id); }
F2S_TEST_SQL_TRAMP(sift_test_scope_member_probes, 0)
F2S_TEST_SQL_TRAMP(sift_test_scope_pack_legacy, 1)
F2S_TEST_SQL_TRAMP(sift_test_f2_fast_flip_stats, 2)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_build_stats, 3)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_refresh_stats, 4)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_drop_lineage, 5)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_compact_bridged, 6)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_v3_info, 7)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_stream_stats, 8)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_map_infer_puts, 9)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_fanout_stats, 10)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_proj_em_stats, 11)
F2S_TEST_SQL_TRAMP(sift_test_scope_totals, 12)
F2S_TEST_SQL_TRAMP(sift_test_scope_stale_chunk_move, 13)
F2S_TEST_SQL_TRAMP(sift_test_scope_storage, 14)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_keys, 15)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_latest, 16)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_info, 17)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_map_keys, 18)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_current, 19)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_refresh, 20)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_refresh_cas, 21)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_rebuild, 22)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_digest, 23)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_pack_stats, 24)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_chunks_rewritten, 25)
F2S_TEST_SQL_TRAMP(sift_test_f2_scope_packed_read_blocks, 26)
F2S_TEST_SQL_TRAMP(sift_test_scope_meta_linear, 27)
static Relation f2s_test_open_share(Oid oid)
{
	return table_open(oid, ShareLock);
}
static void f2s_test_lock_sue(Oid oid)
{
	LockRelationOid(oid, ShareUpdateExclusiveLock);
}
#include "postgres/ffi.h"
SiftStatus sift_pg_scope_test_pg_nargs(void *p_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		(*u_1) = PG_NARGS();
	); }
SiftStatus sift_pg_scope_test_pg_argisnull(void *p_0, int64 i_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;
		(*u_1) = PG_ARGISNULL(idx);
	); }
SiftStatus sift_pg_scope_test_pg_getarg_bool(void *p_0, int64 i_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;
		(*u_1) = PG_GETARG_BOOL(idx);
	); }
SiftStatus sift_pg_scope_test_pg_getarg_int32(void *p_0, int64 i_0, int64 *i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;
		(*i_1) = PG_GETARG_INT32(idx);
	); }
SiftStatus sift_pg_scope_test_pg_getarg_int64(void *p_0, int64 i_0, int64 *i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;
		(*i_1) = PG_GETARG_INT64(idx);
	); }
SiftStatus sift_pg_scope_test_pg_getarg_oid(void *p_0, int64 i_0, uint64 *u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;
		(*u_1) = PG_GETARG_OID(idx);
	); }
SiftStatus sift_pg_scope_test_text_to_cstring(void *p_0, void **p_1, int64 i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;
		(*p_1) = text_to_cstring(PG_GETARG_TEXT_PP(idx));
	); }
SiftStatus sift_pg_scope_test_value(uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = (Datum) u_1); }
SiftStatus sift_pg_scope_test_cstring_get_text_datum(void *p_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = CStringGetTextDatum((const char *) p_1)); }
SiftStatus sift_pg_scope_test_direct_function_call1(void *p_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = DirectFunctionCall1(jsonb_in, CStringGetDatum((const char *) p_1))); }
SiftStatus sift_pg_scope_test_cstring_to_text_with_len(void *p_1, int64 i_0, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = PointerGetDatum(cstring_to_text_with_len((const char *) p_1, (int) i_0))); }
SiftStatus sift_pg_scope_test_construct_float8_array(void *p_1, int64 i_0, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = PointerGetDatum(sift_construct_float8_array((Datum *) p_1, (int) i_0))); }
SiftStatus sift_pg_scope_test_construct_array_builtin(void *p_1, int64 i_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = PointerGetDatum(construct_array_builtin((Datum *) p_1, (int) i_0, (Oid) u_1))); }
SiftStatus sift_pg_scope_test_result_row(void *p_0, void *p_1, void *p_2, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		(*u_2) = sift_result_row(fcinfo, (Datum *) p_1, (bool *) p_2);
	); }
SiftStatus sift_pg_scope_test_f2t_record_result(void *p_0, void *p_1, void *p_2, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		(*u_2) = f2t_record_result(fcinfo, (Datum *) p_1, (bool *) p_2);
	); }
SiftStatus sift_pg_scope_test_get_call_result_type(void *p_0, void *p_1, void *p_2, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		TupleDesc	td = NULL;
		SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "(*u_2) = type must be a row type");
		(*u_2) = HeapTupleGetDatum(heap_form_tuple(td, (Datum *) p_1, (bool *) p_2));
	); }
SiftStatus sift_pg_scope_test_float8get_datum(uint64 *u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		double		d = 0.0;
		memcpy(&d, u_1, sizeof(d));
		(*u_2) = Float8GetDatum(d);
	); }
SiftStatus sift_pg_scope_test_f2t_srf_begin(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = f2t_srf_begin((FunctionCallInfo) p_0)); }
SiftStatus sift_pg_scope_test_f2t_srf_put(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(f2t_srf_put((ReturnSetInfo *) p_0, (Datum *) p_1, (bool *) p_2)); }
SiftStatus sift_pg_scope_test_pg_md5_hash(void *p_0, void *p_1, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const char *merr = NULL;
		SIFT_INVARIANT(pg_md5_hash((const char *) p_0, (Size) u_1, (char *) p_1, &merr),
					   "could not compute the digest of the summary");
	); }
SiftStatus sift_pg_scope_test_rel_must_exist(uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = sift_rel_must_exist((Oid) u_1)); }
SiftStatus sift_pg_scope_test_index_get_relation(uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = IndexGetRelation((Oid) u_1, (*u_2) != 0)); }
SiftStatus sift_pg_scope_test_f2s_test_open_share(void **p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = f2s_test_open_share((Oid) u_1)); }
SiftStatus sift_pg_scope_test_f2s_test_lock_sue(uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(f2s_test_lock_sue((Oid) u_1)); }
SiftStatus sift_pg_scope_test_relation_open(void **p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = relation_open((Oid) u_1, RowExclusiveLock)); }
SiftStatus sift_pg_scope_test_f2t_open_col_index(void *p_0, void **p_1, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = f2t_open_col_index((FunctionCallInfo) p_0, u_1 == 0	 ? AccessShareLock
																	  : u_1 == 1 ? ShareUpdateExclusiveLock
																				 : AccessExclusiveLock));
}
SiftStatus sift_pg_scope_test_f2t_open_index(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = f2t_open_index((FunctionCallInfo) p_0, AccessShareLock)); }
SiftStatus sift_pg_scope_test_inspect_expect(void *p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_inspect_expect((Oid) u_1, (const char *) p_0, NULL)); }
SiftStatus sift_pg_scope_test_get_active_snapshot(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = GetActiveSnapshot()); }
SiftStatus sift_pg_scope_test_get_rel_name(void **p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = get_rel_name((Oid) u_1)); }
SiftStatus sift_pg_scope_test_partition_compact_opts(void *p_0, void *p_1, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		Relation	rel = (Relation) p_1;
		int			ng = 0;
		uint64	   *gens = f2t_compact_gens(rel, fcinfo, &ng);
		uint8		lo[SIFT_BOUND_BYTES];
		SiftCompactResult res;
		(*u_2) = sift_partition_compact_opts(rel, u_1, f2t_arg_bound(fcinfo, 2, lo),
											  gens, ng, &sift_f2_rel(rel)->spec, sift_f2_rel_cut(sift_f2_rel(rel)),
											  sift_horizon(rel), SIFT_COMPACT_TRY_JOIN, false, false, true, &res);
		pfree(gens);
		relation_close(rel, ShareUpdateExclusiveLock);
	); }
SiftStatus sift_pg_scope_test_ereport(void *p_0, int64 i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ereport(ERROR, (errcode((int) i_0), errmsg("%s", (const char *) p_0)))); }
#endif							/* SIFT_TESTING */
#include "postgres/callbacks/test.h"
