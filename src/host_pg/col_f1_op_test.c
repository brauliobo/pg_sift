/*
 * src/host_pg/col_f1_test_op.c - Thin PG leaf op-dispatcher for Format 1 SIFT_TESTING SQL tests
 * (part A: counters, scan/damage/query/shred/store/alloc/cache/part/vis leaves).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#ifdef SIFT_TESTING
#include "access/visibilitymap.h"
#include "agg/engine.h"
#include "col/f1/maint/int.h"
#include "col/f1/order/bound.h"
#include "col/f1/order/sort.h"
#include "col/f1/pagg.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/reader.h"
#undef corrupt
#include "col/f1/seg/int.h"
#include "col/f1/test/int.h"
#include "col/f1/wbuf.h"
#include "col/f1/wbuf/int.h"
#include "col/shred/dyn.h"
#include "common/hashfn.h"
#include "common/pg_prng.h"
#include "core/cpu.h"
#include "core/f1/dirpart.h"
#include "core/f1/lane.h"
#include "core/f1/store/store.h"
#include "core/f1/store/test_int.h"
#include "core/maint/maint.h"
#include "core/store/ops.h"
#include "core/subxact.h"
#include "storage/lock.h"
#include "table/f1/reader.h"
#include "utils/float.h"
#include "utils/uuid.h"
#define TEST_NOVET 2
#define TEST_WAIT 4
#define TEST_POINTS 8
#define TEST_POINT_TIDS 16
#define TEST_POINT_LAZY 32
#define TEST_KEYS 64
#define WAIT_KEY 0x51F7
extern void f1t_wbuf_env_exec(CpgCall *c);
extern SiftStatus sift_rs_test_parse_query(const SiftColSchema *sc, const char *text, MemoryContext mcxt, const void *cbs, SiftColPred **out_top, int *out_ntop, SiftColGroupPred **out_grp, int *out_ngrp, SiftColPred **out_gpreds,
										   SiftErrBuf *err);
extern SiftStatus sift_rs_test_dyn_jsonb_roundtrip(void *rsi, int32 max_subcols, int32 gran_rows, const char *pk, uint32 pkl, int64 plo, int64 phi, int64 pval, const char *ps, uint32 psl, const uint8 *const *jbs, const size_t *jblens,
												   const bool *nulls, int nelems, bool (*eq_cb)(const uint8 *, const uint8 *, size_t), SiftErrBuf *err);
static int64 eq_sel_calls;
Relation sift_test_open_col_f1(Oid relid, LOCKMODE mode) {
	Relation index = sift_test_open_index_am(relid, mode, "sift_col");
	uint16 major = sift_col_format_major(index);
	if (major != SIFT_FORMAT_MAJOR)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" is an index of Format %u.0, which this function does not read", RelationGetRelationName(index), major),
						errdetail("The function reads the storage of a sift_col index of Format 1."), errhint("SET sift.test_create_format1 = on before the build makes an index of Format 1.")));
	return index;
}
SiftStatus sift_cpg_f1t_rows_within(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi, bool *ok, SiftErrBuf *eb) { CF_TRY(eb, *ok = sift_colk_rows_within(seg, lo, hi)); }
typedef struct QueryTestCbs {
	SiftStatus (*parse_special)(const SiftColDef *def, const char *tok, SiftColValue *val_out, SiftErrBuf *err);
	int (*value_lanes)(const SiftColDef *def);
	SiftStatus (*check_holdoff)(bool after, SiftErrBuf *err);
	uint64 (*dict_str_hash)(const SiftColDict *dict, uint32 code);
} QueryTestCbs;
static SiftStatus qt_parse_special(const SiftColDef *def, const char *tok, SiftColValue *v, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (sift_col_def_value_lanes(def) > 1) {
			if (def->type == SIFT_COLT_INTERVAL) {
				Interval *iv = DatumGetIntervalP(DirectFunctionCall3(interval_in, CStringGetDatum(tok), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)));
				int64 md;
				sift_col_interval_lanes(iv, &v->v.i, &v->lo, &md);
			} else {
				Datum d = DirectFunctionCall3(numeric_in, CStringGetDatum(tok), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
				if (def->store == SIFT_COLS_STR) {
					int32 dscale;
					v->v.s = (const char *)sift_col_numeric_image(d, &v->len, &dscale);
				} else if (sift_col_numeric_wide_key(def->scale, d, SIFT_COL_ROUND_NEAREST, &v->v.i, &v->lo) == 2)
					ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift test: \"%s\" is not a number of a wide numeric leaf", tok)));
			}
		} else if (def->type == SIFT_COLT_UUID) {
			v->v.s = (const char *)DatumGetUUIDP(DirectFunctionCall1(uuid_in, CStringGetDatum(tok)));
			v->len = UUID_LEN;
		}
	);
}
static int qt_value_lanes(const SiftColDef *def) { return sift_col_def_value_lanes(def); }
static SiftStatus qt_check_holdoff(bool after, SiftErrBuf *eb) {
	CF_TRY(eb, if (InterruptHoldoffCount != 0) elog(ERROR, after ? "the column source holds a buffer lock after reading a unit" : "the column source holds a buffer lock between calls"));
}
static uint64 qt_dict_hash(const SiftColDict *d, uint32 code) { return hash_bytes_extended((const unsigned char *)SIFT_COL_DICT_STR(d, code), SIFT_COL_DICT_LEN(d, code), 0); }
static const QueryTestCbs sift_qt_cbs = {qt_parse_special, qt_value_lanes, qt_check_holdoff, qt_dict_hash};
void ctest_scan_open(TestScan *ts, Oid indexoid, const char *preds, int flags) {
	ts->index = sift_col_open_index(indexoid, AccessShareLock);
	ts->heap = table_open(ts->index->rd_index->indrelid, AccessShareLock);
	memset(&ts->q, 0, sizeof(ts->q));
	CF_CALL(ts->index, sift_rs_test_parse_query(sift_col_rel(ts->index)->schema, preds, CurrentMemoryContext, &sift_qt_cbs, &ts->q.top, &ts->q.ntop, &ts->q.grp, &ts->q.ngrp, &ts->q.gpreds, &_sift_eb));
	ts->src = sift_col_open(ts->heap, ts->index, GetActiveSnapshot(), CurrentMemoryContext,
							((flags & TEST_NOWBUF) ? SIFT_COLO_NOWBUF : 0) | ((flags & TEST_POINTS) ? SIFT_COLO_POINTS : 0) | ((flags & TEST_POINT_TIDS) ? SIFT_COLO_POINT_TIDS : 0) | ((flags & TEST_POINT_LAZY) ? SIFT_COLO_POINT_LAZY : 0),
							NULL, (flags & TEST_KEYS) && sift_col_key_range(ts->index, ts->q.top, ts->q.ntop, &ts->keys) ? &ts->keys : NULL);
	sift_col_begin(ts->src, ts->q.top, ts->q.ntop, 0, PG_UINT32_MAX);
	if (flags & TEST_WAIT) {
		LOCKTAG tag;
		SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, WAIT_KEY, 1, 2);
		(void)LockAcquire(&tag, ShareLock, false, false);
		LockRelease(&tag, ShareLock, false);
	}
}
void ctest_scan_close(TestScan *ts) {
	sift_col_close(ts->src);
	table_close(ts->heap, AccessShareLock);
	index_close(ts->index, AccessShareLock);
}
bool ctest_test_next(TestScan *ts, SiftColUnit *unit) {
	if (InterruptHoldoffCount != 0)
		elog(ERROR, "the column source holds a buffer lock between calls");
	bool more = sift_col_next(ts->src, unit);
	if (InterruptHoldoffCount != 0)
		elog(ERROR, "the column source holds a buffer lock after reading a unit");
	return more;
}
bool ctest_unit_select(TestScan *ts, const SiftColUnit *unit, int flags, SiftColSel *sel) {
	bool used;
	sift_col_sel_all(unit, sel);
	if (!sift_col_filter_points(unit, ts->q.top, ts->q.ntop, sel, &used))
		return false;
	for (int g = 0; g < ts->q.ngrp; g++) {
		if (!sift_col_filter_group(unit, &ts->q.grp[g], sel))
			return false;
	}
	return (flags & TEST_NOVET) ? true : sift_col_vet(unit, sel);
}
typedef struct FlipCtx {
	Relation index;
	const SiftSegEntry *entry;
	uint64 at;
	uint8 mask;
	MemoryContext cx;
	bool super_only;
} FlipCtx;
static void flip_cb(void *arg) {
	FlipCtx *ctx = arg;
	sift_test_seg_flip_at = ctx->at;
	sift_test_seg_flip_mask = ctx->mask;
	SiftColSegment *seg = sift_cseg_open(ctx->index, ctx->entry, ctx->cx);
	if (ctx->super_only)
		sift_cseg_verify_super(seg);
	else
		(void)sift_cseg_verify(seg);
	sift_test_seg_flip_at = UINT64_MAX;
	sift_cseg_close(seg);
}
static bool dyn_jsonb_eq_cb(const uint8 *orig, const uint8 *got, size_t got_len) {
	Jsonb *gj = palloc(got_len);
	memcpy(gj, got, got_len);
	bool eq = DatumGetBool(DirectFunctionCall2(jsonb_eq, JsonbPGetDatum((const Jsonb *)orig), JsonbPGetDatum(gj)));
	pfree(gj);
	return eq;
}
static void append_wide(StringInfo buf, const SiftColDef *def, const SiftColVec *vecs, uint32 k) {
	Datum out;
	if (def->type == SIFT_COLT_INTERVAL)
		out = DirectFunctionCall1(interval_out, IntervalPGetDatum(sift_col_lanes_interval(vecs[0].i[k], vecs[1].i[k], vecs[2].i[k])));
	else if (def->store == SIFT_COLS_STR)
		out = DirectFunctionCall1(numeric_out, sift_col_image_numeric((const uint8 *)SIFT_COL_DICT_STR(vecs[0].dict, vecs[0].codes[k]), SIFT_COL_DICT_LEN(vecs[0].dict, vecs[0].codes[k]), (int32)vecs[1].i[k]));
	else
		out = DirectFunctionCall1(numeric_out, sift_col_w128_numeric(sift_col_wide_join(vecs[0].i[k], vecs[1].i[k]), def->scale));
	appendStringInfoString(buf, DatumGetCString(out));
}
static void append_val(StringInfo buf, const SiftColVec *vec, uint32 k) {
	if (sift_col_bit_test(vec->nulls, k))
		appendStringInfoString(buf, "NULL");
	else if (vec->store == SIFT_COLS_INT)
		appendStringInfo(buf, INT64_FORMAT, vec->i[k]);
	else if (vec->store == SIFT_COLS_F4 || vec->store == SIFT_COLS_F8)
		appendStringInfoString(buf, float8out_internal(vec->f[k]));
	else
		appendBinaryStringInfo(buf, SIFT_COL_DICT_STR(vec->dict, vec->codes[k]), SIFT_COL_DICT_LEN(vec->dict, vec->codes[k]));
}
typedef struct PartDamage {
	uint64 gen;
	SiftSegEntry entry;
	uint8 lo[SIFT_BOUND_BYTES];
} PartDamage;
typedef struct PartShift {
	uint32 first;
	uint32 n;
	uint8 lo[SIFT_BOUND_BYTES];
} PartShift;
static void damage_switch(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg) {
	PartDamage *p = arg;
	sift_dir_part_replace(&p->gen, 1, &p->entry, 1, &p->lo);
}
static void shift_partition(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg) {
	const PartShift *ps = arg;
	uint64 *gens = palloc(ps->n * sizeof(uint64));
	for (uint32 i = 0; i < ps->n; i++)
		gens[i] = d->segs[ps->first + i].gen;
	sift_dir_part_replace(gens, ps->n, &d->segs[ps->first], ps->n, (const uint8(*)[SIFT_BOUND_BYTES])ps->lo);
}
static int64 held_by_track(Relation idx, int n) {
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift test alloc");
	MemoryContext old = MemoryContextSwitchTo(cx);
	MemoryContextCounters c = {0};
	for (; n > 0; n--)
		(void)sift_col_track_on(idx);
	MemoryContextSwitchTo(old);
	MemoryContextMemConsumed(cx, &c);
	MemoryContextDelete(cx);
	return (int64)(c.totalspace - c.freespace);
}
static int64 held_by_syntax(const char *optname, const char *opt, int n) {
	const char *(*fn)(const char *) = strcmp(optname, "preagg") == 0 ? sift_cpagg_syntax : strcmp(optname, "rollup_leaves") == 0 ? sift_cpagg_rollup_syntax : strcmp(optname, "calendar_columns") == 0 ? sift_cpagg_calendar_syntax : NULL;
	if (fn == NULL)
		elog(ERROR, "unknown option \"%s\"", optname);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift test alloc");
	MemoryContext old = MemoryContextSwitchTo(cx);
	MemoryContextCounters c = {0};
	for (; n > 0; n--)
		(void)fn(opt);
	MemoryContextSwitchTo(old);
	MemoryContextMemConsumed(cx, &c);
	MemoryContextDelete(cx);
	return (int64)(c.totalspace - c.freespace);
}
static void f1t_store_alloc_cache_exec(CpgCall *c) {
	FunctionCallInfo fcinfo = c->p[0];
	int w = (int)c->i[0];
	if (w == 0) {
		ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
		Oid relid = PG_GETARG_OID(0);
		bool is_table = PG_GETARG_BOOL(1);
		int key_att = PG_GETARG_INT32(2), sum_att = PG_ARGISNULL(3) ? 0 : PG_GETARG_INT32(3);
		int qual_att = PG_ARGISNULL(4) ? 0 : PG_GETARG_INT32(4);
		int64 qual_gt = PG_ARGISNULL(5) ? 0 : PG_GETARG_INT64(5);
		const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);
		if (ops == NULL || ops->zone == NULL)
			ereport(ERROR, (errmsg("no storage format with a zone scan owns relation %u", relid)));
		SiftStoreSchema schema;
		ops->schema(relid, is_table, &schema);
		SiftAggSpec *spec = palloc0(sizeof(SiftAggSpec));
		spec->relid = relid;
		spec->is_table = is_table;
		spec->nkeys = 1;
		spec->key = palloc0(sizeof(SiftAggCol));
		spec->key[0] = (SiftAggCol){.attno = key_att, .typid = schema.atts[key_att - 1].typid};
		spec->naggs = sum_att > 0 ? 2 : 1;
		spec->agg = palloc0(spec->naggs * sizeof(SiftAggCall));
		spec->agg[0] = (SiftAggCall){.kind = SAGG_COUNT_STAR, .restype = INT8OID};
		if (sum_att > 0)
			spec->agg[1] = (SiftAggCall){.kind = SAGG_SUM, .arg = {.attno = sum_att, .typid = schema.atts[sum_att - 1].typid}, .restype = INT8OID};
		TupleDesc desc = CreateTemplateTupleDesc(1 + spec->naggs);
		TupleDescInitEntry(desc, 1, "k", spec->key[0].typid, -1, 0);
		for (int j = 0; j < spec->naggs; j++)
			TupleDescInitEntry(desc, 2 + j, "a", INT8OID, -1, 0);
		sift_tupdesc_finalize(desc);
		BlessTupleDesc(desc);
		SiftAggGroup *g = sift_agg_group_new(spec, CurrentMemoryContext, desc);
		SiftAggScanStats stats = {0};
		Relation rel = relation_open(relid, AccessShareLock);
		InitMaterializedSRF(fcinfo, 0);
		if (is_table) {
			if (qual_att > 0) {
				Oid t = schema.atts[qual_att - 1].typid;
				Datum dv = t == INT2OID ? Int16GetDatum((int16)qual_gt) : t == INT4OID ? Int32GetDatum((int32)qual_gt) : Int64GetDatum(qual_gt);
				Var *var = makeVar(INDEX_VAR, qual_att, t, -1, InvalidOid, 0);
				Const *kc = makeConst(t, -1, InvalidOid, t == INT2OID ? 2 : t == INT4OID ? 4 : 8, dv, false, t != INT8OID || FLOAT8PASSBYVAL);
				spec->indexqual = list_make1(make_opclause(OpernameGetOprid(list_make1(makeString(">")), t, t), BOOLOID, false, (Expr *)var, (Expr *)kc, InvalidOid, InvalidOid));
			}
			ops->zone->scan_table(spec, g, rel, ops->zone->compile_quals(rel, spec->indexqual, spec->jsonqual, CurrentMemoryContext), GetActiveSnapshot(), NULL, 0, &stats, NULL, NULL, NULL);
		} else {
			ScanKeyData key;
			int nk = 0;
			if (qual_att > 0) {
				Oid t = schema.atts[qual_att - 1].typid;
				Datum dv = t == INT2OID ? Int16GetDatum((int16)qual_gt) : t == INT4OID ? Int32GetDatum((int32)qual_gt) : Int64GetDatum(qual_gt);
				ScanKeyInit(&key, qual_att, BTGreaterStrategyNumber, F_INT8GT, dv);
				nk = 1;
			}
			Relation heap = relation_open(rel->rd_index->indrelid, AccessShareLock);
			ops->zone->scan_run(spec, g, heap, rel, &key, nk, GetActiveSnapshot(), NULL, 0, NULL, &stats, NULL, NULL, NULL);
			relation_close(heap, AccessShareLock);
		}
		sift_agg_group_finish(g);
		Oid outfn;
		bool iv;
		Datum values[3];
		bool nulls[3];
		getTypeOutputInfo(spec->key[0].typid, &outfn, &iv);
		while (sift_agg_group_next(g, values, nulls)) {
			Datum out[4] = {nulls[0] ? (Datum)0 : CStringGetTextDatum(OidOutputFunctionCall(outfn, values[0])), values[1], spec->naggs > 1 ? values[2] : (Datum)0, Int64GetDatum((int64)stats.batches)};
			bool on[4] = {nulls[0], false, spec->naggs < 2, false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, out, on);
		}
		relation_close(rel, AccessShareLock);
		c->b[0] = true;
	} else if (w == 1) {
		const SiftStoreOps *ops = sift_store_ops_for_oid(PG_GETARG_OID(0), PG_GETARG_BOOL(1));
		c->u[0] = BoolGetDatum(ops->dict != NULL && ops->dict->has_dict32(PG_GETARG_OID(0), PG_GETARG_BOOL(1), PG_GETARG_INT32(2)));
	} else if (w == 2)
		c->u[0] = PointerGetDatum(cstring_to_text(sift_simd_level_name(sift_cpu.detected)));
	else if (w == 3) {
		Relation idx = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
		c->u[0] = Int64GetDatum(held_by_track(idx, PG_GETARG_INT32(1)));
		index_close(idx, AccessShareLock);
	} else if (w == 4)
		c->u[0] = Int64GetDatum(held_by_syntax(text_to_cstring(PG_GETARG_TEXT_PP(0)), text_to_cstring(PG_GETARG_TEXT_PP(1)), PG_GETARG_INT32(2)));
	else if (w == 5) {
		MemoryContext outer = CurrentMemoryContext;
		MemoryContext failed = AllocSetContextCreate(outer, "sift test failed segment", ALLOCSET_SMALL_SIZES);
		SiftColSegment fseg = {.mcxt = failed};
		SegPriv fpv = {0};
		MemoryContext next = AllocSetContextCreate(outer, "sift test next segment", ALLOCSET_SMALL_SIZES);
		SiftColSegment nseg = {.mcxt = next};
		SegPriv npv = {0};
		const uint32 len = 100000;
		SIFT_PG_TRY_QUIET();
		{
			sift_cseg_unit_room(&fseg, &fpv, UINT32_C(1) << 31);
		}
		SIFT_PG_CATCH_QUIET();
		{
			MemoryContextSwitchTo(outer);
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
		MemoryContextDelete(failed);
		sift_cseg_unit_room(&nseg, &npv, len);
		memset(npv.unitbuf, 0x5a, npv.unitcap);
		c->u[0] = BoolGetDatum(npv.unitcap >= len + SIFT_COL_PAD);
		MemoryContextDelete(next);
	} else if (w == 6) {
		Datum v[8] = {Int64GetDatum(sift_cdict_cache_stats.loads),	   Int64GetDatum(sift_cdict_cache_stats.hits),		 Int64GetDatum(sift_cdict_cache_bytes()),		  Int64GetDatum(sift_cdict_cache_stats.head_loads),
					  Int64GetDatum(sift_cdict_cache_stats.head_hits), Int64GetDatum(sift_cdict_cache_stats.zone_loads), Int64GetDatum(sift_cdict_cache_stats.zone_hits), Int64GetDatum(sift_cache_total_bytes())};
		bool nl[8] = {false};
		if (PG_GETARG_BOOL(0))
			memset(&sift_cdict_cache_stats, 0, sizeof(sift_cdict_cache_stats));
		c->u[0] = sift_result_row(fcinfo, v, nl);
	} else if (w == 7) {
		Datum v[2] = {Int64GetDatum(0), Int64GetDatum(0)};
		bool nl[2] = {false};
		c->u[0] = sift_result_row(fcinfo, v, nl);
	} else if (w == 8) {
		Datum v[3] = {Int64GetDatum(sift_stream_dict_stats.parsed), Int64GetDatum(sift_stream_dict_stats.live), Int64GetDatum(sift_stream_dict_stats.peak)};
		bool nl[3] = {false};
		if (PG_GETARG_BOOL(0))
			sift_stream_dict_stats = (SiftStreamDictStats){.live = sift_stream_dict_stats.live, .peak = sift_stream_dict_stats.live};
		c->u[0] = sift_result_row(fcinfo, v, nl);
	} else if (w == 9) {
		Relation idx = sift_test_open_index_am(PG_GETARG_OID(0), AccessShareLock, "sift_col");
		SiftSrcStats *st = palloc(sizeof(SiftSrcStats));
		bool ok = sift_f1_idx_scope_stats(idx, st);
		index_close(idx, AccessShareLock);
		c->b[0] = !ok;
		c->u[0] = ok ? Float8GetDatum(st->exact_frac) : 0;
	} else if (w == 10) {
		ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
		Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
		bool is_idx = rel->rd_rel->relkind == RELKIND_INDEX;
		int nl = (is_idx ? sift_f1_idx_layout(rel) : sift_f1_tbl_layout(rel))->nleaves;
		SiftSrcStats st;
		InitMaterializedSRF(fcinfo, 0);
		if (is_idx)
			sift_f1_idx_stats(rel, &st);
		else
			sift_f1_tbl_stats(rel, &st);
		for (int i = 0; i < nl; i++) {
			Datum v[6] = {Int32GetDatum(i), Float8GetDatum(st.ndistinct[i]), Float8GetDatum(st.min[i]), Float8GetDatum(st.max[i]), Float8GetDatum(st.elems_per_row[i]), Float8GetDatum(st.allvisible_frac)};
			bool nls[6] = {false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nls);
		}
		relation_close(rel, AccessShareLock);
	}
}
SiftStatus sift_cpg_f1t_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (op == 1) {
			int64 *ptrs[12] = {&eq_sel_calls,	   &sift_col_vet_offsets, &sift_col_gorder_decoded,	 &sift_col_gorder_answered, &sift_col_key_sorts,  (int64 *) &sift_test_col_log_hidden_count,
							   &sift_col_hf_taken, &sift_col_hf_asked,	  &sift_col_segments_opened, &sift_col_dead_segments,	&sift_col_probe_dead, &sift_col_hf_block_hits};
			int id = (int)c->i[0];
			if (id < 12) {
				c->i[1] = *ptrs[id];
				if (c->b[0])
					*ptrs[id] = 0;
			} else if (id == 12)
				c->i[1] = (int64)sift_catalog_memo_hits;
			else if (id == 13)
				c->i[1] = sift_test_cut_probes;
			else if (id == 14)
				c->i[1] = sift_test_cut_sort_rows;
			else if (id == 15)
				c->i[1] = sift_test_cut_sort_disk_kb;
			else if (id == 16)
				c->i[1] = sift_test_cut_sort_cut;
			else if (id == 17)
				c->i[1] = sift_col_fold_counts;
			else
				c->i[1] = (int64)sift_col_mem_encodes;
		} else if (op == 2)
			c->p[0] = c->i[1] == 0 ? sift_test_open_col_f1((Oid)c->u[0], (LOCKMODE)c->i[0]) : sift_test_open_index_am((Oid)c->u[0], (LOCKMODE)c->i[0], "sift_col");
		else if (op == 3)
			index_close((Relation)c->p[0], (LOCKMODE)c->i[0]);
		else if (op == 4) {
			SiftDirSnapshot *snap = sift_dir_read((Relation)c->p[0]);
			c->p[1] = snap;
			c->p[2] = snap->segs;
			c->i[0] = snap->nsegs;
			c->u[0] = snap->version;
		} else if (op == 5) {
			SiftDirPart *part;
			SiftSegEntry *segs;
			FunctionCallInfo fcinfo = c->p[0];
			c->i[0] = sift_test_dir_parts_srf(fcinfo, (Relation)c->p[1], &segs, &part);
			c->p[2] = fcinfo->resultinfo;
			c->p[3] = segs;
			c->p[4] = part;
		} else if (op == 6) {
			TestScan *ts = palloc0(sizeof(TestScan));
			ctest_scan_open(ts, (Oid)c->u[0], c->p[0] ? (const char *)c->p[0] : "", (int)c->i[0]);
			c->p[0] = ts;
			c->p[1] = (void *)sift_col_rel(ts->index)->schema;
			c->p[2] = &sift_col_rel(ts->index)->f1->pagg;
			c->p[3] = c->b[0] ? sift_mem_allocset_create(CurrentMemoryContext, "sift test unitcx") : NULL;
			c->p[4] = ts->src;
			c->p[5] = (void *)&sift_qt_cbs;
			c->i[1] = sift_col_rel(ts->index)->schema->ncols;
		} else if (op == 7) {
			SiftColUnit unit;
			SiftColSegment *seg = NULL;
			uint32 u = 0;
			c->b[0] = ctest_test_next((TestScan *)c->p[0], &unit);
			c->b[1] = c->b[0] && sift_col_unit_stored(&unit, &seg, &u);
			c->p[1] = seg;
			c->u[0] = u;
		} else if (op == 8) {
			ctest_scan_close((TestScan *)c->p[0]);
			pfree(c->p[0]);
		} else if (op == 9) {
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "segment damage");
			SiftErrCtx errctx;
			FlipCtx ctx = {c->p[0], c->p[1], c->u[0], (uint8)c->u[1], cx, c->b[0]};
			ErrorData *e = NULL;
			PG_TRY();
			{
				sift_errctx_push_diagnostic(&errctx, RelationGetRelid((Relation)c->p[0]));
				e = sift_run_in_subxact(flip_cb, &ctx, cx, NULL, 0);
				sift_errctx_pop(&errctx);
			}
			PG_FINALLY();
			{
				sift_test_seg_flip_at = UINT64_MAX;
			}
			PG_END_TRY();
			c->b[1] = e != NULL;
			if (e != NULL)
				FreeErrorData(e);
			MemoryContextDelete(cx);
		} else if (op == 10) {
			if (c->b[0]) {
				const SiftSegEntry *e = &((const SiftSegEntry *)c->p[1])[(int)c->i[0]];
				c->b[1] = e->kind == SIFT_SEG_IMMUTABLE;
				if (c->b[1]) {
					c->p[2] = sift_cseg_open((Relation)c->p[0], e, CurrentMemoryContext);
					c->p[3] = (void *)e;
				}
			} else
				sift_cseg_close((SiftColSegment *)c->p[2]);
		} else if (op == 11)
			c->u[0] = sift_result_row((FunctionCallInfo)c->p[0], (Datum *)c->p[1], (bool *)c->p[2]);
		else if (op == 12) {
			FunctionCallInfo fcinfo = c->p[0];
			if (c->i[0] == 0) {
				Datum *elems = NULL;
				bool *nulls = NULL;
				int nelems = 0;
				if (fcinfo->resultinfo == NULL || !IsA(fcinfo->resultinfo, ReturnSetInfo))
					ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("set-valued function called in context that cannot accept a set")));
				InitMaterializedSRF(fcinfo, 0);
				deconstruct_array(PG_GETARG_ARRAYTYPE_P(0), JSONBOID, -1, false, TYPALIGN_INT, &elems, &nulls, &nelems);
				const uint8 **jbs = palloc0(Max(nelems, 1) * sizeof(uint8 *));
				size_t *jblens = palloc0(Max(nelems, 1) * sizeof(size_t));
				for (int i = 0; i < nelems; i++) {
					if (!nulls[i]) {
						Jsonb *jb = DatumGetJsonbP(elems[i]);
						jbs[i] = (const uint8 *)jb;
						jblens[i] = VARSIZE(jb);
					}
				}
				c->p[1] = jbs;
				c->p[2] = jblens;
				c->p[3] = nulls;
				c->i[1] = nelems;
			} else if (c->i[0] == 1)
				CF_CALL(NULL, sift_rs_test_dyn_jsonb_roundtrip(fcinfo->resultinfo, PG_GETARG_INT32(1), PG_GETARG_INT32(2), (const char *)(uintptr_t)c->u[0], (uint32)c->u[1], PG_GETARG_INT64(4), PG_GETARG_INT64(5), PG_GETARG_INT64(6),
															   (const char *)(uintptr_t)c->u[2], (uint32)c->u[3], c->p[1], c->p[2], c->p[3], (int)c->i[1], dyn_jsonb_eq_cb, &_sift_eb));
			else if (c->i[0] == 2) {
				typedef struct CountCache {
					char *spec;
					SiftShred *sh;
				} CountCache;
				Jsonb *jb = PG_GETARG_JSONB_P(0);
				char *stxt = text_to_cstring(PG_GETARG_TEXT_PP(1));
				CountCache *cc = fcinfo->flinfo->fn_extra;
				if (cc == NULL || strcmp(cc->spec, stxt) != 0) {
					MemoryContext old = MemoryContextSwitchTo(fcinfo->flinfo->fn_mcxt);
					if (cc)
						sift_shred_free(cc->sh);
					else
						cc = palloc(sizeof(CountCache));
					cc->spec = pstrdup(stxt);
					cc->sh = sift_shred_create(sift_shred_spec_parse(stxt), NULL, false);
					fcinfo->flinfo->fn_extra = cc;
					MemoryContextSwitchTo(old);
				}
				sift_shred_jsonb(cc->sh, jb);
				c->i[1] = sift_rs_test_shred_count_vals(cc->sh);
			} else
				c->p[1] = PG_GETARG_JSONB_P(0);
		} else if (op == 13) {
			if (c->i[0] == 1)
				c->b[0] = sift_meta_resolve_major((Relation)c->p[0]) == SIFT_FORMAT_MAJOR;
			else if (c->i[0] == 2)
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift test: unknown section \"%s\"", (const char *)c->p[0])));
			else {
				TestScan *ts = c->p[0];
				c->p[1] = ts->q.top;
				c->i[1] = ts->q.ntop;
				c->p[2] = ts->q.grp;
				c->i[2] = ts->q.ngrp;
				c->u[0] = SIFT_SB_SHIFT;
			}
		} else if (op == 14) {
			FunctionCallInfo fcinfo = c->p[0];
			int w = (int)c->i[0];
			if (w == 0) {
				Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
				int k = PG_GETARG_INT32(1);
				SiftDirSnapshot *snap = sift_dir_read(idx);
				SiftDirPart *part;
				SiftSegEntry *segs;
				SiftDirChain chain;
				if (snap->nchain == 0)
					elog(ERROR, "sift test: the directory of \"%s\" has no partitions", RelationGetRelationName(idx));
				(void)sift_dirchain_read(idx, snap->chain[0], snap->version, 0, &segs, &chain);
				int np = sift_dirchain_parts(&chain, &part);
				if (k < 0 || k + 1 >= np)
					elog(ERROR, "sift test: partition %d has no partition after it (%d)", k, np);
				PartShift ps = {.first = part[k].first, .n = part[k].n};
				memcpy(ps.lo, part[k + 1].lo, SIFT_BOUND_BYTES);
				MAINT_LOCK(idx, ShareLock);
				sift_dir_update(idx, &(SiftDirChange){.fn = shift_partition, .arg = &ps, .extra = InvalidBuffer});
				MAINT_UNLOCK(idx, ShareLock);
				index_close(idx, RowExclusiveLock);
			} else if (w == 1)
				c->u[0] = BoolGetDatum(sift_colk_cut_near(PG_GETARG_INT64(0), PG_GETARG_INT64(1), PG_GETARG_INT32(2), PG_GETARG_BOOL(3)));
			else if (w == 2) {
				Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
				int k = PG_GETARG_INT32(1);
				char *how = text_to_cstring(PG_GETARG_TEXT_PP(2));
				SiftDirSnapshot *snap = sift_dir_read(idx);
				SiftDirPart *part;
				SiftSegEntry *segs;
				int np = sift_dir_parts_read(idx, snap, &segs, &part);
				bool same = strcmp(how, "equal") == 0, high = strcmp(how, "high") == 0;
				int from = high ? k : k - 1;
				if (k < 0 || k >= np || part[k].n != 1 || from < 0 || (!same && !high && strcmp(how, "low") != 0))
					elog(ERROR, "sift test: no partition %d of one segment to damage as \"%s\"", k, how);
				PartDamage d = {.gen = segs[part[k].first].gen, .entry = segs[part[k].first]};
				if (same)
					memcpy(d.lo, part[from].lo, SIFT_BOUND_BYTES);
				else {
					SiftColSegment *seg = sift_cseg_open(idx, &segs[part[from].first], CurrentMemoryContext);
					SiftBound b;
					if (!sift_colk_segment_bound(seg, true, &b))
						elog(ERROR, "sift test: the segment of partition %d holds no row", from);
					sift_bound_pack(&b, d.lo);
					sift_cseg_close(seg);
				}
				sift_maint_lock(idx, true);
				sift_dir_update(idx, &(SiftDirChange){.fn = damage_switch, .arg = &d, .extra = InvalidBuffer});
				sift_maint_unlock(idx);
				index_close(idx, RowExclusiveLock);
			} else if (w == 3) {
				Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
				sift_maint_lock(idx, true);
				bool rec = sift_col_adopt_partitions(idx);
				sift_maint_unlock(idx);
				index_close(idx, RowExclusiveLock);
				c->u[0] = BoolGetDatum(rec);
			} else if (w == 4)
				sift_test_cut_sort_rows = sift_test_cut_sort_disk_kb = sift_test_cut_sort_cut = 0;
			else if (w == 5) {
				int64 off = PG_GETARG_INT64(0);
				sift_test_seg_flip_at = off < 0 ? UINT64_MAX : (uint64)off;
				sift_test_seg_flip_mask = (uint8)PG_GETARG_INT32(1);
			} else {
				eq_sel_calls++;
				c->u[0] = DirectFunctionCall4Coll(eqsel, PG_GET_COLLATION(), PG_GETARG_DATUM(0), PG_GETARG_DATUM(1), PG_GETARG_DATUM(2), PG_GETARG_DATUM(3));
			}
		} else if (op == 15) {
			FunctionCallInfo fcinfo = c->p[0];
			Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
			int64 arg = PG_GETARG_INT64(1), ov = 0, oc = 0;
			BlockNumber nblocks = arg < 0 ? RelationGetNumberOfBlocks(rel) : (BlockNumber)arg, visible, clean;
			Buffer vmbuf = InvalidBuffer;
			bool all = true;
			sift_vis_count(rel, nblocks, &visible, &clean);
			for (BlockNumber b = 0; b < nblocks; b++) {
				bool v = (visibilitymap_get_status(rel, b, &vmbuf) & VISIBILITYMAP_ALL_VISIBLE) != 0;
				ov += v;
				all &= v;
				if ((b + 1) % SIFT_SB_PAGES == 0 || b + 1 == nblocks) {
					oc += all;
					all = true;
				}
			}
			if (BufferIsValid(vmbuf))
				ReleaseBuffer(vmbuf);
			relation_close(rel, AccessShareLock);
			Datum d[4] = {Int64GetDatum(visible), Int64GetDatum(clean), Int64GetDatum(ov), Int64GetDatum(oc)};
			c->u[0] = PointerGetDatum(construct_array_builtin(d, 4, INT8OID));
		} else if (op == 16) {
			FunctionCallInfo fcinfo = c->p[0];
			TestScan ts;
			SiftColUnit unit;
			if (c->i[0] == 0) {
				ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
				int leaf = PG_GETARG_INT32(1), flags = PG_GETARG_INT32(3);
				InitMaterializedSRF(fcinfo, 0);
				ctest_scan_open(&ts, PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(2)), flags);
				while (ctest_test_next(&ts, &unit)) {
					SiftColSel sel;
					SiftColVec vec, lanes[SIFT_COL_MAX_LANES];
					const SiftColDef *def = sift_col_def(ts.src, leaf);
					if (!ctest_unit_select(&ts, &unit, flags, &sel))
						continue;
					ItemPointerData *tids = palloc(sel.count * sizeof(ItemPointerData));
					sift_col_tids(&unit, &sel, tids);
					for (int col = 0; col < sift_col_ncols(ts.src); col++) {
						if (col != leaf)
							sift_col_read(&unit, col, &sel, &vec);
					}
					if (sel.count > 1) {
						SiftColSel less = sel;
						uint32 *first = palloc((sel.count + SIFT_COL_IDXPAD) * sizeof(uint32));
						less.bits = palloc(sel.nwords * sizeof(uint64));
						memcpy(less.bits, sel.bits, sel.nwords * sizeof(uint64));
						sift_col_sel_idx(&sel, first);
						sift_col_bit_clear(less.bits, first[0]);
						sift_col_sel_count(&less);
						sift_col_read(&unit, leaf, &less, &vec);
					}
					sift_col_read(&unit, leaf, &sel, &vec);
					if (sift_col_def_value_lanes(def) > 1)
						sift_col_read_lanes(&unit, leaf, &sel, lanes);
					for (uint32 r = 0; r < sel.count; r++) {
						Datum v[2];
						bool nl[2] = {false, false};
						StringInfoData buf;
						initStringInfo(&buf);
						if (sift_col_def_value_lanes(def) > 1 && !sift_col_bit_test(vec.nulls, r))
							append_wide(&buf, def, lanes, r);
						else if (vec.offsets) {
							appendStringInfoChar(&buf, '{');
							for (uint32 e = vec.offsets[r]; e < vec.offsets[r + 1]; e++) {
								if (e > vec.offsets[r])
									appendStringInfoChar(&buf, ',');
								append_val(&buf, &vec, e);
							}
							appendStringInfoChar(&buf, '}');
						} else if (sift_col_bit_test(vec.nulls, r))
							nl[1] = true;
						else
							append_val(&buf, &vec, r);
						v[0] = ItemPointerGetDatum(&tids[r]);
						v[1] = CStringGetTextDatum(buf.data);
						tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
					}
				}
				ctest_scan_close(&ts);
			} else {
				int flags = PG_GETARG_INT32(2);
				int64 rows = 0;
				ctest_scan_open(&ts, PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), flags);
				while (ctest_test_next(&ts, &unit)) {
					SiftColSel sel;
					if (ctest_unit_select(&ts, &unit, flags, &sel))
						rows += sel.count;
				}
				const SiftColCounters *cnt = sift_col_counters(ts.src);
				Datum v[10] = {Int64GetDatum(rows),
							   Int64GetDatum(cnt->segments),
							   Int64GetDatum(cnt->wbuf_rows),
							   Int64GetDatum(cnt->units),
							   Int64GetDatum(cnt->units_pruned),
							   Int64GetDatum(cnt->rows_scanned),
							   Int64GetDatum(cnt->rows_vetted),
							   Int64GetDatum(cnt->heap_pages),
							   CStringGetTextDatum(sift_simd_level_name(cnt->simd)),
							   Int64GetDatum(cnt->tests_made)};
				bool nl[10] = {false};
				ctest_scan_close(&ts);
				c->u[0] = sift_result_row(fcinfo, v, nl);
			}
		} else if (op == 17) {
			FunctionCallInfo fcinfo = c->p[0];
			if (c->i[0] == 0) {
				ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
				Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
				const SiftColPreStats *pre = sift_col_pre_stats(idx, false);
				InitMaterializedSRF(fcinfo, 0);
				for (int col = 0; col < sift_col_index_defs(idx)->ncols; col++) {
					Datum v[7] = {Int32GetDatum(col), Float8GetDatum(pre->units), Float8GetDatum(pre->dim[col]), Float8GetDatum(pre->mm[col]), Float8GetDatum(pre->roll[col])};
					bool nl[7] = {false};
					if (pre->dim[col] > 0 || pre->roll[col] > 0)
						tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
				}
				index_close(idx, AccessShareLock);
			} else if (c->i[0] == 1) {
				Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
				int inc, full;
				bool same = sift_col_leaf_fold_check(idx, &inc, &full);
				Datum v[3] = {Int32GetDatum(inc), Int32GetDatum(full), BoolGetDatum(same)};
				bool nl[3] = {false};
				index_close(idx, AccessShareLock);
				c->u[0] = sift_result_row(fcinfo, v, nl);
			} else {
				Datum v[2] = {Int64GetDatum(sift_col_pre_folds[0]), Int64GetDatum(sift_col_pre_folds[1])};
				bool nl[2] = {false};
				c->u[0] = sift_result_row(fcinfo, v, nl);
			}
		} else if (op == 18)
			f1t_store_alloc_cache_exec(c);
		else if (op == 19) {
			char buf[64];
			snprintf(buf, sizeof(buf), "%lld", (long long)c->i[4]);
			Datum v[5] = {Int64GetDatum(c->i[0]), Int64GetDatum(c->i[1]), Int32GetDatum((int32)c->i[2]), Int64GetDatum(c->i[3]), DirectFunctionCall3(numeric_in, CStringGetDatum(buf), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))};
			bool nl[5] = {false};
			c->u[0] = sift_result_row((FunctionCallInfo)c->p[0], v, nl);
		} else if (op == 22)
			f1t_wbuf_env_exec(c);
		else if (op == 23)
			SIFT_CORRUPT((Relation)c->p[0], "%s", (const char *)c->p[1]);
	);
}
#endif /* SIFT_TESTING */
