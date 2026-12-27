/*
 * host_pg/f2_scope_pg_test.c - Thin SIFT_TESTING SQL trampolines and PG datum/
 * tuple/SRF leaf dispatcher for F2 scope inspection (`f2b_scope_ffi::pg_host::test_sql`).
 */
#include "postgres.h"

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

#include "col/f2/compact/compact.h"
#include "col/f2/scope/ffi.h"
#include "col/f2/journal.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/sql/inspect_ops.h"
#include "host_pg/ffi_pg.h"

extern void sift_rs_f2b_scope_note(const char *mode, bool built);
extern Datum sift_rs_f2b_test_sql(FunctionCallInfo fcinfo, int32 which);

void
sift_f2_scope_note(const char *mode, bool built)
{
	sift_rs_f2b_scope_note(mode, built);
}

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

static Relation
f2s_test_open_share(Oid oid)
{
	return table_open(oid, ShareLock);
}

static void
f2s_test_lock_sue(Oid oid)
{
	LockRelationOid(oid, ShareUpdateExclusiveLock);
}

#include "host_pg/typed_leaves.h"
SiftStatus sift_pg_scope_test_pg_nargs(void *p_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;

		(*u_1) = PG_NARGS();
	);
}
SiftStatus sift_pg_scope_test_pg_argisnull(void *p_0, int64 i_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;

		(*u_1) = PG_ARGISNULL(idx);
	);
}
SiftStatus sift_pg_scope_test_pg_getarg_bool(void *p_0, int64 i_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;

		(*u_1) = PG_GETARG_BOOL(idx);
	);
}
SiftStatus sift_pg_scope_test_pg_getarg_int32(void *p_0, int64 i_0, int64 *i_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;

		(*i_1) = PG_GETARG_INT32(idx);
	);
}
SiftStatus sift_pg_scope_test_pg_getarg_int64(void *p_0, int64 i_0, int64 *i_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;

		(*i_1) = PG_GETARG_INT64(idx);
	);
}
SiftStatus sift_pg_scope_test_pg_getarg_oid(void *p_0, int64 i_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;

		(*u_1) = PG_GETARG_OID(idx);
	);
}
SiftStatus sift_pg_scope_test_text_to_cstring(void *p_0, void **p_1, int64 i_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		int			idx = (int) i_0;

		(*p_1) = text_to_cstring(PG_GETARG_TEXT_PP(idx));
	);
}
SiftStatus sift_pg_scope_test_value(uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = (Datum) u_1); }
SiftStatus sift_pg_scope_test_cstring_get_text_datum(void *p_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = CStringGetTextDatum((const char *) p_1)); }
SiftStatus sift_pg_scope_test_direct_function_call1(void *p_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = DirectFunctionCall1(jsonb_in, CStringGetDatum((const char *) p_1))); }
SiftStatus sift_pg_scope_test_cstring_to_text_with_len(void *p_1, int64 i_0, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = PointerGetDatum(cstring_to_text_with_len((const char *) p_1, (int) i_0))); }
SiftStatus sift_pg_scope_test_construct_float8_array(void *p_1, int64 i_0, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = PointerGetDatum(sift_construct_float8_array((Datum *) p_1, (int) i_0))); }
SiftStatus sift_pg_scope_test_construct_array_builtin(void *p_1, int64 i_0, uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = PointerGetDatum(construct_array_builtin((Datum *) p_1, (int) i_0, (Oid) u_1))); }
SiftStatus sift_pg_scope_test_result_row(void *p_0, void *p_1, void *p_2, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		(*u_2) = sift_result_row(fcinfo, (Datum *) p_1, (bool *) p_2);
	);
}
SiftStatus sift_pg_scope_test_f2t_record_result(void *p_0, void *p_1, void *p_2, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		(*u_2) = f2t_record_result(fcinfo, (Datum *) p_1, (bool *) p_2);
	);
}
SiftStatus sift_pg_scope_test_get_call_result_type(void *p_0, void *p_1, void *p_2, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = (FunctionCallInfo) p_0;
		TupleDesc	td = NULL;

		SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "(*u_2) = type must be a row type");
		(*u_2) = HeapTupleGetDatum(heap_form_tuple(td, (Datum *) p_1, (bool *) p_2));
	);
}
SiftStatus sift_pg_scope_test_float8get_datum(uint64 *u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		double		d = 0.0;

		memcpy(&d, u_1, sizeof(d));
		(*u_2) = Float8GetDatum(d);
	);
}
SiftStatus sift_pg_scope_test_f2t_srf_begin(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = f2t_srf_begin((FunctionCallInfo) p_0)); }
SiftStatus sift_pg_scope_test_f2t_srf_put(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(f2t_srf_put((ReturnSetInfo *) p_0, (Datum *) p_1, (bool *) p_2)); }
SiftStatus sift_pg_scope_test_pg_md5_hash(void *p_0, void *p_1, uint64 u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const char *merr = NULL;

		SIFT_INVARIANT(pg_md5_hash((const char *) p_0, (Size) u_1, (char *) p_1, &merr),
					   "could not compute the digest of the summary");
	);
}
SiftStatus sift_pg_scope_test_rel_must_exist(uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = sift_rel_must_exist((Oid) u_1)); }
SiftStatus sift_pg_scope_test_index_get_relation(uint64 u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_2) = IndexGetRelation((Oid) u_1, (*u_2) != 0)); }
SiftStatus sift_pg_scope_test_f2s_test_open_share(void **p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = f2s_test_open_share((Oid) u_1)); }
SiftStatus sift_pg_scope_test_f2s_test_lock_sue(uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(f2s_test_lock_sue((Oid) u_1)); }
SiftStatus sift_pg_scope_test_relation_open(void **p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = relation_open((Oid) u_1, RowExclusiveLock)); }
SiftStatus
sift_pg_scope_test_f2t_open_col_index(void *p_0, void **p_1, uint64 u_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((*p_1) = f2t_open_col_index((FunctionCallInfo) p_0, u_1 == 0	 ? AccessShareLock
																	  : u_1 == 1 ? ShareUpdateExclusiveLock
																				 : AccessExclusiveLock));
}
SiftStatus sift_pg_scope_test_f2t_open_index(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = f2t_open_index((FunctionCallInfo) p_0, AccessShareLock)); }
SiftStatus sift_pg_scope_test_inspect_expect(void *p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_inspect_expect((Oid) u_1, (const char *) p_0, NULL)); }
SiftStatus sift_pg_scope_test_get_active_snapshot(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = GetActiveSnapshot()); }
SiftStatus sift_pg_scope_test_get_rel_name(void **p_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = get_rel_name((Oid) u_1)); }
SiftStatus sift_pg_scope_test_partition_compact_opts(void *p_0, void *p_1, uint64 u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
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
	);
}
SiftStatus sift_pg_scope_test_ereport(void *p_0, int64 i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ereport(ERROR, (errcode((int) i_0), errmsg("%s", (const char *) p_0)))); }

#endif							/* SIFT_TESTING */
