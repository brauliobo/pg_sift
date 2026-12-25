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
#include "col/f2/scope/scope.h"
#include "col/f2/test_int.h"
#include "core/catname.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/sql/sql.h"
#include "host_pg/ffi_pg.h"

typedef struct F2ScopeArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} F2ScopeArgs;

extern void sift_rs_f2b_scope_note(const char *mode, bool built);
extern Datum sift_rs_f2b_test_sql(FunctionCallInfo fcinfo, int32 which);
extern SiftStatus sift_f2s_pg_test_op(uint32 op, F2ScopeArgs *a, SiftErrBuf *err);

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

static Datum
f2s_test_datum_op(uint64 s, F2ScopeArgs *a)
{
	FunctionCallInfo fcinfo = (FunctionCallInfo) a->p[0];

	if (s == 0)
		return (Datum) a->u[1];
	if (s == 1)
		return CStringGetTextDatum((const char *) a->p[1]);
	if (s == 2)
		return DirectFunctionCall1(jsonb_in, CStringGetDatum((const char *) a->p[1]));
	if (s == 3)
		return PointerGetDatum(cstring_to_text_with_len((const char *) a->p[1], (int) a->i[0]));
	if (s == 4)
		return PointerGetDatum(sift_construct_float8_array((Datum *) a->p[1], (int) a->i[0]));
	if (s == 5)
		return PointerGetDatum(construct_array_builtin((Datum *) a->p[1], (int) a->i[0], (Oid) a->u[1]));
	if (s == 6)
		return sift_result_row(fcinfo, (Datum *) a->p[1], (bool *) a->p[2]);
	if (s == 7)
		return f2t_record_result(fcinfo, (Datum *) a->p[1], (bool *) a->p[2]);
	if (s == 8)
	{
		TupleDesc	td = NULL;

		SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
		return HeapTupleGetDatum(heap_form_tuple(td, (Datum *) a->p[1], (bool *) a->p[2]));
	}
	if (s == 9)
	{
		double		d = 0.0;

		memcpy(&d, &a->u[1], sizeof(d));
		return Float8GetDatum(d);
	}
	return (Datum) 0;
}

SiftStatus
sift_f2s_pg_test_op(uint32 op, F2ScopeArgs *a, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	uint64		s = a->u[0];

	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			FunctionCallInfo fcinfo = (FunctionCallInfo) a->p[0];
			int			idx = (int) a->i[0];

			if (s == 0)
				a->u[1] = PG_NARGS();
			else if (s == 1)
				a->u[1] = PG_ARGISNULL(idx);
			else if (s == 2)
				a->u[1] = PG_GETARG_BOOL(idx);
			else if (s == 3)
				a->i[1] = PG_GETARG_INT32(idx);
			else if (s == 4)
				a->i[1] = PG_GETARG_INT64(idx);
			else if (s == 5)
				a->u[1] = PG_GETARG_OID(idx);
			else if (s == 6)
				a->p[1] = text_to_cstring(PG_GETARG_TEXT_PP(idx));
		}
		else if (op == 1)
			a->u[2] = (uint64) f2s_test_datum_op(s, a);
		else if (op == 2)
		{
			if (s == 0)
				a->p[1] = f2t_srf_begin((FunctionCallInfo) a->p[0]);
			else if (s == 1)
				f2t_srf_put((ReturnSetInfo *) a->p[0], (Datum *) a->p[1], (bool *) a->p[2]);
			else if (s == 2)
			{
				const char *merr = NULL;

				SIFT_INVARIANT(pg_md5_hash((const char *) a->p[0], (Size) a->u[1], (char *) a->p[1], &merr),
							   "could not compute the digest of the summary");
			}
			else if (s == 3)
				a->u[2] = sift_rel_must_exist((Oid) a->u[1]);
			else if (s == 4)
				a->u[2] = IndexGetRelation((Oid) a->u[1], a->u[2] != 0);
			else if (s == 5)
				a->p[0] = f2s_test_open_share((Oid) a->u[1]);
			else if (s == 6)
				f2s_test_lock_sue((Oid) a->u[1]);
			else if (s == 7)
				a->p[0] = relation_open((Oid) a->u[1], RowExclusiveLock);
			else if (s == 8)
				a->p[1] = f2t_open_col_index((FunctionCallInfo) a->p[0], a->u[1] == 0 ? AccessShareLock : a->u[1] == 1 ? ShareUpdateExclusiveLock : AccessExclusiveLock);
			else if (s == 9)
				a->p[1] = f2t_open_index((FunctionCallInfo) a->p[0], AccessShareLock);
			else if (s == 10)
				sift_inspect_expect((Oid) a->u[1], (const char *) a->p[0], NULL);
			else if (s == 11)
				a->p[0] = GetActiveSnapshot();
			else if (s == 12)
				a->p[0] = get_rel_name((Oid) a->u[1]);
			else if (s == 13)
			{
				FunctionCallInfo fcinfo = (FunctionCallInfo) a->p[0];
				Relation	rel = (Relation) a->p[1];
				int			ng = 0;
				uint64	   *gens = f2t_compact_gens(rel, fcinfo, &ng);
				uint8		lo[SIFT_BOUND_BYTES];
				SiftCompactResult res;

				a->u[2] = sift_partition_compact_opts(rel, a->u[1], f2t_arg_bound(fcinfo, 2, lo),
													  gens, ng, &sift_f2_rel(rel)->spec, sift_f2_rel_cut(sift_f2_rel(rel)),
													  sift_horizon(rel), SIFT_COMPACT_TRY_JOIN, false, false, true, &res);
				pfree(gens);
				relation_close(rel, ShareUpdateExclusiveLock);
			}
			else if (s == 14)
				ereport(ERROR, (errcode((int) a->i[0]), errmsg("%s", (const char *) a->p[0])));
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

#endif							/* SIFT_TESTING */
