/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"

#ifdef SIFT_TESTING
#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "parser/analyze.h"
#include "rewrite/rewriteHandler.h"
#include "storage/lmgr.h"
#include "tcop/tcopprot.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/float.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/ffi.h"
#include "agg/gen/gen.h"
#include "agg/planning.h"
#include "agg/expr/pg.h"
#include "agg/par/ffi.h"
#include "agg/gen/gen.h"
#include "agg/engine.h"
#include "agg/two/ffi.h"
#include "agg/vec.h"
#include "agg/par/ffi.h"
#include "agg/ext.h"
#include "core/runtime.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/store/ops.h"
#include "core/span.h"
#include "postgres/ffi.h"

#include "postgres/pg_exec_group.h"

#define TEST_BATCH 700
#define TEST_CHUNK 256

extern int64 sift_rs_test_f64_order(double value);

static int64 numeric_scaled(Datum d, int scale) {
	bool		bad = false;
	int64		pow10 = 1;

	for (int i = 0; i < scale; i++)
		pow10 *= 10;
	return sift_numeric_int8(sift_numeric_mul(DatumGetNumeric(d), int64_to_numeric(pow10), &bad), &bad);
}
static int64 value_i64(Oid typid, int scale, Datum d) {
	switch (typid) {
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(d);
		case BOOLOID:
			return DatumGetBool(d);
		case NUMERICOID:
			return numeric_scaled(d, scale);
		case FLOAT8OID:
			return sift_rs_test_f64_order(DatumGetFloat8(d));
		default:
			return DatumGetInt64(d);
	}
}
static int numeric_scale_of(const TupleDesc desc, AttrNumber att) { return sift_agg_numeric_typmod_scale(TupleDescAttr(desc, att - 1)->atttypmod); }
static int cmp_rows(const void *pa, const void *pb, void *arg) {
	const SiftTestTable *t = arg;
	HeapTuple	a = *(HeapTuple *) pa,
				b = *(HeapTuple *) pb;

	for (int k = 0; k < t->nkeys; k++) {
		const Form_pg_attribute at = TupleDescAttr(t->desc, t->keys[k] - 1);
		bool		na,
					nb;
		const Datum da = heap_getattr(a, t->keys[k], t->desc, &na),
					db = heap_getattr(b, t->keys[k], t->desc, &nb);
		int64		x,
					y;

		if (na || nb) {
			if (na != nb)
				return na ? 1 : -1;
			continue;
		}
		x = value_i64(at->atttypid, numeric_scale_of(t->desc, t->keys[k]), da);
		y = value_i64(at->atttypid, numeric_scale_of(t->desc, t->keys[k]), db);
		if (x != y)
			return x < y ? -1 : 1;
	}
	return 0;
}
typedef struct TestCore {
	MemoryContext cx;
	SiftTestTable  *t;
	SiftAggInput in;
	SiftAggVexpr quals;
	bool		has_quals;
	SiftVexprCtx *vctx;
	SiftVec		vec[SIFT_AGG_MAX_COLS];
	void	   *data[SIFT_AGG_MAX_COLS];
	uint64	   *valid[SIFT_AGG_MAX_COLS];
	SiftVexprMaskIn masks[SIFT_AGG_MAX_MASKS];
	uint64	   *mbits[SIFT_AGG_MAX_MASKS];
	uint64	   *mvalid[SIFT_AGG_MAX_MASKS];
	uint64		mask[SIFT_VEC_WORDS];
	uint64		tag[SIFT_VEC_LEN];
} TestCore;

static size_t elem_size(SiftVecType t) { return t == SVEC_I32 ? sizeof(int32) : sizeof(int64); }
static void core_zone(TestCore *c) {
	int64		lo = INT64_MAX,
				hi = INT64_MIN;

	for (int i = 0; i < c->in.ncols; i++)
		if (c->in.col[i].typid == TIMESTAMPTZOID || c->in.col[i].typid == TIMESTAMPOID)
			for (int r = 0; r < c->t->nrows; r++) {
				bool		isnull;
				const Datum d = heap_getattr(c->t->rows[r], c->t->keys[c->in.col[i].attno - 1], c->t->desc, &isnull);

				if (!isnull) {
					lo = Min(lo, DatumGetInt64(d));
					hi = Max(hi, DatumGetInt64(d));
				}
			}
	if (c->quals.zone != NULL && lo <= hi)
		zone_cover(c->quals.zone, lo, hi);
}
static TestCore * core_new(EState *estate, Oid indexoid, bool sorted, const SiftAggInput *in, const SiftAggVexpr *quals) {
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg test source");
	TestCore   *c = MemoryContextAllocZero(cx, sizeof(TestCore));
	MemoryContext old = MemoryContextSwitchTo(cx);

	c->cx = cx;
	c->in = *in;
	c->t = sift_test_load_rows(cx, estate, indexoid);
	if (sorted)
		qsort_arg(c->t->rows, c->t->nrows, sizeof(HeapTuple), cmp_rows, c->t);
	if (quals != NULL) {
		c->quals = *quals;
		c->has_quals = true;
	}
	c->vctx = sift_vexpr_ctx_new(cx);
	for (int i = 0; i < in->ncols; i++) {
		c->data[i] = palloc_aligned((SIFT_VEC_LEN + SIFT_VEC_PAD) * elem_size(in->col[i].type), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		c->valid[i] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	}
	for (int m = 0; m < in->nmasks; m++) {
		c->mbits[m] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		c->mvalid[m] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		c->masks[m] = (SiftVexprMaskIn) {.bits = c->mbits[m],.valid = c->mvalid[m]};
	}
	MemoryContextSwitchTo(old);
	core_zone(c);
	return c;
}
static void fill_col(TestCore *c, int i, int from, int n) {
	const SiftAggInCol *ic = &c->in.col[i];
	const AttrNumber att = c->t->keys[ic->attno - 1];

	memset(c->valid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int r = 0; r < n; r++) {
		bool		isnull;
		const Datum d = heap_getattr(c->t->rows[from + r], att, c->t->desc, &isnull);

		if (isnull) {
			if (ic->type == SVEC_I32)
				((int32 *) c->data[i])[r] = 0;
			else
				((int64 *) c->data[i])[r] = 0;
			continue;
		}
		c->valid[i][r / 64] |= UINT64_C(1) << (r % 64);
		if (ic->type == SVEC_I32)
			((int32 *) c->data[i])[r] = (int32) value_i64(ic->typid, ic->scale, d);
		else if (ic->type == SVEC_F64)
			((double *) c->data[i])[r] = ic->typid == FLOAT4OID ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
		else if (ic->type == SVEC_DATUM)
			((Datum *) c->data[i])[r] = d;
		else
			((int64 *) c->data[i])[r] = value_i64(ic->typid, ic->scale, d);
	}
	c->vec[i] = sift_agg_in_vec(ic, c->data[i], c->valid[i], NULL, (uint16) n, TupleDescAttr(c->t->desc, att - 1)->attlen, TupleDescAttr(c->t->desc, att - 1)->attbyval);
}
static void fill_mask(TestCore *c, int m, int from, int n) {
	const AttrNumber att = c->t->keys[c->in.mask[m].attno - 1];

	memset(c->mbits[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
	memset(c->mvalid[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int r = 0; r < n; r++) {
		bool		isnull;
		const Datum d = heap_getattr(c->t->rows[from + r], att, c->t->desc, &isnull);

		if (isnull)
			continue;
		c->mvalid[m][r / 64] |= UINT64_C(1) << (r % 64);
		if (DatumGetBool(d))
			c->mbits[m][r / 64] |= UINT64_C(1) << (r % 64);
	}
}

/* the rows from .. from + n of the table as a batch; false when its quals leave none */
static bool core_batch(TestCore *c, int from, int n, SiftAggBatch *b) {
	for (int i = 0; i < c->in.ncols; i++)
		fill_col(c, i, from, n);
	for (int m = 0; m < c->in.nmasks; m++)
		fill_mask(c, m, from, n);
	for (int r = 0; r < n; r++)
		c->tag[r] = (uint64) (from + r);
	*b = (SiftAggBatch) {.n = (uint16) n,.col = c->vec,.masks = c->masks,.tag = c->tag};
	if (c->has_quals) {
		if (sift_agg_vexpr_filter(c->vctx, &c->quals, b, c->mask) == 0)
			return false;
		b->mask = c->mask;
	}
	return true;
}
static bool core_fetch(TestCore *c, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull) {
	if (tag >= (uint64) c->t->nrows)
		return false;
	for (int i = 0; i < n; i++)
		values[i] = heap_getattr(c->t->rows[tag], attnos[i], c->t->desc, &isnull[i]);
	return true;
}
typedef struct TestSource {
	SiftAggSource base;
	TestCore   *c;
	int			pos;
} TestSource;

static bool src_next(SiftAggSource *s, SiftAggBatch *out) {
	TestSource *ts = (TestSource *) s;

	while (ts->pos < ts->c->t->nrows) {
		const int	from = ts->pos,
					n = Min(TEST_BATCH, ts->c->t->nrows - from);

		ts->pos += n;
		if (core_batch(ts->c, from, n, out))
			return true;
	}
	return false;
}
static bool src_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull) { return core_fetch(((TestSource *) s)->c, tag, attnos, n, values, isnull); }
static void src_close(SiftAggSource *s) { MemoryContextDelete(((TestSource *) s)->c->cx); }
static bool fmt_owns_rel(Oid relid, bool is_table) {
	const char *name = get_rel_name(relid);
	const size_t len = name == NULL ? 0 : strlen(name);

	return !is_table && len > 4 && strcmp(name + len - 4, "_agg") == 0;
}
static bool fmt_leaf_holds(Oid indexoid, bool is_table, int att, int cls) { return cls != SAGG_C_NONE && sift_agg_class(get_atttype(indexoid, att)) == cls; }
static bool fmt_sorted_by(Oid indexoid, bool is_table, const int *atts, int n) {
	for (int i = 0; i < n; i++)
		if (atts[i] != i + 1)
			return false;
	return true;
}
static int fmt_lead_att(Oid indexoid, bool is_table) { return 1; }
static int fmt_card_leaf(Oid indexoid, int col) { return col; }
static SiftAggSource * fmt_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted) {
	TestSource *ts = palloc0(sizeof(TestSource));

	ts->c = core_new(estate, in->indexoid, sorted, in, quals);
	ts->base = (SiftAggSource) {.next = src_next,.fetch = src_fetch,.close = src_close};
	return &ts->base;
}

/* the test format keeps no leaf map, so the aggregate scan plans nothing over it: the operators read it through its source, its order and its card leaves */
static bool fmt_schema(Oid relid, bool is_table, SiftStoreSchema *out) { return false; }
static bool fmt_stats(Oid relid, bool is_table, SiftStoreStats *out) {
	*out = (SiftStoreStats) {0};
	return true;
}

static bool topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst);

static const SiftOrderOps test_order = {.sorted_by = fmt_sorted_by,.lead_att = fmt_lead_att,.topn_open = topn_open};

const SiftStoreOps sift_test_bridge_ops = {
	.name = "test",
	.any_am = true,
	.owns_rel = fmt_owns_rel,
	.schema = fmt_schema,
	.stats = fmt_stats,
	.card_leaf = fmt_card_leaf,
	.open = fmt_open,
	.leaf_holds = fmt_leaf_holds,
	.order = &test_order
};

typedef struct TestTopN {
	TestCore   *c;
	const SiftAggTopNSpec *spec;
} TestTopN;

static int64 key_of(const TestTopN *tn, HeapTuple row, int j, bool *isnull) {
	const SiftAggCol *k = &tn->spec->key[j];
	const AttrNumber att = tn->c->t->keys[k->attno - 1];
	const Datum d = heap_getattr(row, att, tn->c->t->desc, isnull);

	return *isnull ? 0 : value_i64(k->typid, k->scale, d);
}
static SiftTournBound chunk_bound(const TestTopN *tn, int j, int from, int to) {
	SiftTournBound b = {.known = true,.all_null = true,.min = INT64_MAX,.max = INT64_MIN};

	for (int r = from; r < to; r++) {
		bool		isnull;
		const int64 v = key_of(tn, tn->c->t->rows[r], j, &isnull);

		if (isnull)
			b.has_null = true;
		else {
			b.all_null = false;
			b.min = Min(b.min, v);
			b.max = Max(b.max, v);
		}
	}
	return b;
}
static void topn_seed(void *src, SiftTournament *t) {
	const TestTopN *tn = src;

	for (int g = 0; g * TEST_CHUNK < tn->c->t->nrows; g++) {
		const int	from = g * TEST_CHUNK,
					to = Min(from + TEST_CHUNK, tn->c->t->nrows);
		const SiftTournBound b0 = chunk_bound(tn, 0, from, to);
		const SiftTournBound b1 = tn->spec->nkeys > 1 ? chunk_bound(tn, 1, from, to) : (SiftTournBound) {0};

		sift_tourn_push(t, STOK_GRANULE, 0, (uint32) g, 0, &b0, tn->spec->nkeys > 1 ? &b1 : NULL);
	}
}
static void topn_scan(void *src, SiftTournament *t, const SiftTopNSchedTok *tok) {
	TestTopN   *tn = src;
	const int	from = (int) tok->local_g * TEST_CHUNK,
				n = Min(TEST_CHUNK, tn->c->t->nrows - from);
	SiftAggBatch b;

	if (!core_batch(tn->c, from, n, &b))
		return;
	for (int r = 0; r < n; r++) {
		SiftTopNWinRow row = {.tid = (uint64) (from + r),.local_g = (uint16) tok->local_g,.row_ord = (uint16) r};

		if (b.mask != NULL && !((b.mask[r / 64] >> (r % 64)) & 1))
			continue;
		for (int j = 0; j < tn->spec->nkeys; j++) {
			bool		isnull;

			row.key[j] = key_of(tn, tn->c->t->rows[from + r], j, &isnull);
			row.nulls |= (uint8) (isnull << j);
		}
		sift_tourn_offer(t, &row);
	}
}
static void topn_unused(void *src, SiftTournament *t, const SiftTopNSchedTok *tok) { elog(ERROR, "the test Top-N source has granules only"); }
static bool topn_fetch(void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull) { return core_fetch(((TestTopN *) src)->c, w->tid, attnos, n, values, isnull); }
static void topn_close(void *src) { MemoryContextDelete(((TestTopN *) src)->c->cx); }
static bool topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst) {
	TestTopN   *tn = MemoryContextAllocZero(estate->es_query_cxt, sizeof(TestTopN));

	tn->c = core_new(estate, spec->indexoid, false, in, quals);
	tn->spec = spec;
	*dst = (SiftAggTopNSource) {.ops = {.expand = topn_unused,.frontier_next = topn_unused,.scan = topn_scan},.src = tn,.seed = topn_seed,.fetch = topn_fetch,.close = topn_close};
	return true;
}

static SiftColCardStats card_cols[8];
SiftCardStatsView sift_test_card_view;

static void card_view_init(void) {
	const struct
	{
		double		ndv;
		int64		max;
	}			shape[] = {{7, 6}, {100, 99}, {5000, 4999}, {50, 49}, {3000, 3000}, {200, 199}, {1000, 999}, {2, 1}};

	for (int i = 0; i < 8; i++) {
		SiftColCardStats *cs = &card_cols[i];

		*cs = (SiftColCardStats) {.col = (uint16) i,.flags = SIFT_CSTAT_HAS_RANGE | SIFT_CSTAT_HAS_NDV | SIFT_CSTAT_HAS_HIST,.n_hist = SIFT_CARD_HIST_BUCKETS,
			.total_rows = 100000,.ndv_est = shape[i].ndv,.min_i64 = 0,.max_i64 = shape[i].max};
		for (int b = 0; b <= SIFT_CARD_HIST_BUCKETS; b++)
			cs->hist_bounds[b] = shape[i].max * b / SIFT_CARD_HIST_BUCKETS;
	}
	sift_test_card_view = (SiftCardStatsView) {.total_live_rows = 100000,.total_granules = 100,.ncols = 8,.cols = card_cols};
}
void sift_test_bridge_init(void) {
	static bool done;

	if (done)
		return;
	sift_store_ops_register(&sift_test_bridge_ops);
	card_view_init();
	done = true;
}

#endif

/*
 * host_pg/agg_exec_pg_test.c - SIFT_TESTING-only PG_FUNCTION_INFO_V1 SQL test
 * trampolines, radix test worker, admission checkpoint, and PG test leaf ops.
 */
/* check-memory: allow-allocs test-only SQL fixture */

#ifdef SIFT_TESTING
#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "parser/analyze.h"
#include "rewrite/rewriteHandler.h"
#include "storage/lmgr.h"
#include "tcop/tcopprot.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/float.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/ffi.h"
#include "agg/gen/gen.h"
#include "agg/planning.h"
#include "agg/expr/pg.h"
#include "agg/par/ffi.h"
#include "agg/gen/gen.h"
#include "agg/engine.h"
#include "agg/two/ffi.h"
#include "agg/vec.h"
#include "agg/par/ffi.h"
#include "core/runtime.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/store/ops.h"
#include "core/span.h"
#include "postgres/ffi.h"

#include "postgres/pg_exec_group.h"

SiftDuStats sift_du_stats;

extern SiftStatus sift_rs_test_sql_dispatch(uint32 id, void *fcinfo, uint64 *res_out, bool *is_null_out,
											SiftErrBuf *err);
extern SiftStatus sift_rs_radix_test_worker(void *seg, void *toc, SiftErrBuf *err);
extern void sift_rs_bridge_upper_hook(void *root, int stage, void *input_rel, void *output_rel, void *extra);
extern void sift_rs_bridge_rel_hook(void *root, void *rel, uint32 rti, void *rte);
extern void sift_rs_lat_memo_take_stats(bool reset, int64 *out);

static create_upper_paths_hook_type prev_test_upper_hook;
static set_rel_pathlist_hook_type prev_test_rel_hook;

static void bridge_upper_tramp(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra) {
	if (prev_test_upper_hook != NULL)
		prev_test_upper_hook(root, stage, input_rel, output_rel, extra);
	sift_rs_bridge_upper_hook(root, (int)stage, input_rel, output_rel, extra);
}
static void bridge_rel_tramp(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte) {
	if (prev_test_rel_hook != NULL)
		prev_test_rel_hook(root, rel, rti, rte);
	sift_rs_bridge_rel_hook(root, rel, (uint32)rti, rte);
}

SiftStatus
sift_check_store(uint64 oid, bool table, const SiftStoreOps **result, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		LockRelationOid(oid, AccessShareLock);
		*result = sift_store_ops_for_oid(oid, table);
	); }

SiftStatus sift_check_input(uint64 oid, bool table, SiftAggInput *input, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation rel = table ? table_open(oid, AccessShareLock) : index_open(oid, AccessShareLock);
		if (table)
			sift_agg_input_init_table(input, rel);
		else
			sift_agg_input_init_rel(input, rel);
		relation_close(rel, NoLock);
	); }

SiftStatus sift_check_estate(EState **result, MemoryContext *old, SiftErrBuf *err) { SIFT_LEAF_TRY(
		EState *es = CreateExecutorState();
		es->es_snapshot = GetActiveSnapshot();
		*result = es;
		*old = MemoryContextSwitchTo(es->es_query_cxt);
	); }

SiftStatus sift_check_close(EState *es, MemoryContext old, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContextSwitchTo(old);
		FreeExecutorState(es);
	); }

SiftStatus sift_check_qual(uint64 oid, int64 value, int att, SiftAggInput *input, SiftAggVexpr *expr, bool *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Oid typid = (Oid)oid;
		Datum d = typid == INT2OID	 ? Int16GetDatum((int16)value)
				  : typid == INT4OID ? Int32GetDatum((int32)value)
									 : Int64GetDatum(value);
		OpExpr *opx =
			(OpExpr *)make_opclause(OpernameGetOprid(list_make1(makeString(">")), typid, typid), BOOLOID,
									false, (Expr *)makeVar(1, att, typid, -1, InvalidOid, 0),
									(Expr *)makeConst(typid, -1, InvalidOid,
													  typid == INT2OID	 ? 2
													  : typid == INT4OID ? 4
																		 : 8,
													  d, false, true),
									InvalidOid, InvalidOid);
		set_opfuncid(opx);
		*result = sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(opx), 1, NULL, (SiftAggInput *)input,
									   (SiftAggVexpr *)expr);
	); }

SiftStatus sift_check_bind(SiftAggInput *input, EState *es, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_input_bind(input, es)); }
SiftStatus sift_check_connect(SiftErrBuf *err) { SIFT_LEAF_TRY(SPI_connect()); }
SiftStatus sift_check_disconnect(SiftErrBuf *err) { SIFT_LEAF_TRY(SPI_finish()); }
SiftStatus sift_check_hooks(bool remove, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_test_bridge_init();
		prev_test_upper_hook = create_upper_paths_hook;
		prev_test_rel_hook = set_rel_pathlist_hook;
		create_upper_paths_hook = bridge_upper_tramp;
		set_rel_pathlist_hook = bridge_rel_tramp;
		if (remove)
			sift_store_ops_unregister(&sift_test_bridge_ops);
	); }

SiftStatus sift_check_restore(SiftErrBuf *err) { SIFT_LEAF_TRY(
		create_upper_paths_hook = prev_test_upper_hook;
		set_rel_pathlist_hook = prev_test_rel_hook;
		sift_store_ops_register(&sift_test_bridge_ops);
	); }

SiftStatus sift_check_execute(const char *sql, uint64 *rows, int *cols, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (SPI_execute((const char *)sql, false, 0) < 0)
			elog(ERROR, "sift._test_agg_check: the statement failed");
		*rows = SPI_processed;
		*cols = SPI_tuptable != NULL ? SPI_tuptable->tupdesc->natts : 0;
	); }

SiftStatus sift_check_value(uint64 row, int col, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = SPI_getvalue(SPI_tuptable->vals[row], SPI_tuptable->tupdesc, col)); }
SiftStatus sift_check_rls(const char *sql, bool *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PlannerInfo *root = makeNode(PlannerInfo);
		RawStmt *raw = linitial(pg_parse_query((const char *)sql));
		root->parse =
			linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, (const char *)sql, NULL, 0, NULL));
		root->planner_cxt = CurrentMemoryContext;
		*result = agg_query_has_rls(root);
	); }

SiftTestTable * sift_test_load_rows(MemoryContext cx, EState *estate, Oid indexoid) {
	SiftTestTable *t = MemoryContextAllocZero(cx, sizeof(SiftTestTable));
	Relation	index = index_open(indexoid, AccessShareLock);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	MemoryContext old = MemoryContextSwitchTo(cx);
	TableScanDesc scan = sift_table_beginscan(heap, estate->es_snapshot, 0, NULL);
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	int			cap = 1024;

	t->nkeys = index->rd_index->indnatts;
	for (int i = 0; i < t->nkeys; i++)
		t->keys[i] = index->rd_index->indkey.values[i];
	t->desc = CreateTupleDescCopy(RelationGetDescr(heap));
	t->rows = palloc(cap * sizeof(HeapTuple));
	while (table_scan_getnextslot(scan, ForwardScanDirection, slot)) {
		if (t->nrows == cap)
			t->rows = repalloc(t->rows, (cap *= 2) * sizeof(HeapTuple));
		t->rows[t->nrows++] = ExecCopySlotHeapTuple(slot);
	}
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
	MemoryContextSwitchTo(old);
	table_close(heap, AccessShareLock);
	index_close(index, AccessShareLock);
	return t;
}
SiftStatus sift_check_rows(uint64 oid, MemoryContext ctx, EState *es, AttrNumber *atts, TupleDesc *desc, int *count, HeapTuple **result, uint64 *length, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftTestTable *table = sift_test_load_rows(ctx, es, (Oid) oid);

		*count = table->nkeys;
		memcpy(atts, table->keys, table->nkeys * sizeof(AttrNumber));
		*desc = table->desc;
		*result = table->rows;
		*length = table->nrows;
	); }

SiftStatus sift_check_attribute(HeapTuple tuple, int att, TupleDesc desc, bool *isnull, Datum *value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*value = heap_getattr(tuple, att, desc, isnull);
		if (!*isnull && TupleDescAttr(desc, att - 1)->atttypid == NUMERICOID)
			*value = NumericGetDatum(DatumGetNumeric(*value));
	); }

SiftStatus sift_check_filter(uint64 oid, const char *sql, Datum value, bool isnull, SiftAggInput *input, SiftAggVexpr *expr, int *att, bool *ok, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation index = index_open(sift_rel_must_exist((Oid)oid), AccessShareLock);
		const Oid heapoid = index->rd_index->indrelid;
		Oid argtypes[1] = {INT8OID};
		RawStmt *raw = linitial(pg_parse_query(
			psprintf("SELECT 1 FROM %s WHERE %s", quote_qualified_identifier(NULL, get_rel_name(heapoid)),
					 (const char *)sql)));
		Query *q = linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, "", argtypes, 1, NULL));
		List *quals = make_ands_implicit((Expr *)eval_const_expressions(NULL, q->jointree->quals));
		ParamListInfo params = makeParamList(1);
		SiftAggInput plan_in;
		SiftAggVexpr plan_prog;

		sift_test_bridge_init();
		params->params[0] = (ParamExternData){
			.value = (Datum)value, .isnull = isnull, .pflags = PARAM_FLAG_CONST, .ptype = INT8OID};
		sift_agg_input_init_rel(&plan_in, index);
		sift_agg_input_init_rel((SiftAggInput *)input, index);
		index_close(index, AccessShareLock);
		*att = get_attnum(heapoid, "id");
		*ok = sift_agg_vexpr_quals(CurrentMemoryContext, quals, 1, NULL, &plan_in, &plan_prog) &&
			  sift_agg_vexpr_quals(CurrentMemoryContext, quals, 1, params, (SiftAggInput *)input,
								   (SiftAggVexpr *)expr);
	); }

SiftStatus sift_check_metadata(TupleDesc desc, int att, uint64 *oid, int64 *typmod, int64 *length, bool *byval) {
	Form_pg_attribute at = TupleDescAttr(desc, att - 1);
	*oid = at->atttypid;
	*typmod = at->atttypmod;
	*length = at->attlen;
	*byval = at->attbyval;
	return SIFT_STATUS_OK;
}
SiftStatus sift_check_name(uint64 oid, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = get_rel_name(oid)); }
SiftStatus sift_check_type(uint64 oid, int att, uint64 *result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = get_atttype(oid, att)); }
SiftStatus sift_check_upper(int mask, PlannerInfo *root, int64 stage, RelOptInfo *input, RelOptInfo *output, void *extra, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (mask & 1)
			sift_agg_topn_upper_paths(root, (UpperRelationKind)stage, input, output, extra);
		if (mask & 2)
			sift_agg_window_upper_paths(root, (UpperRelationKind)stage, input, output, extra);
		if (mask & 4)
			sift_agg_stream_upper_paths(root, (UpperRelationKind)stage, input, output, extra);
	); }

SiftStatus sift_check_rel(int mask, PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, uint64 id, int64 *preds, int64 *rest, double *before, double *after, bool *ok, bool *found, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (mask & 8)
			sift_agg_sip_rel_paths((PlannerInfo *)root, rel, (Index)id, rte);
		if ((mask & 16) && rel->reloptkind == RELOPT_BASEREL && rte->rtekind == RTE_RELATION)
			foreach_ptr (IndexOptInfo, ix, rel->indexlist)
			{
				const char *nm = get_rel_name(ix->indexoid);
				const size_t ln = nm ? strlen(nm) : 0;
				if (ln > 4 && strcmp(nm + ln - 4, "_agg") == 0) {
					SiftAggCardQuery cq;
					sift_agg_card_query(rel->baserestrictinfo, (Index)id, ix, &cq);
					*preds = cq.q.npreds;
					*rest = list_length(cq.rest);
					*before = rel->rows;
					*ok = sift_agg_card_rel((PlannerInfo *)root, rel, ix, &sift_test_card_view);
					*after = rel->rows;
					*found = true;
					break;
				}
			}
	); }

SiftStatus sift_check_guards(int *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Param *ext = makeNode(Param), *exec = makeNode(Param);
		OpExpr *opx = makeNode(OpExpr);
		IndexOptInfo ix = {0};
		int w = 0;
		ext->paramkind = PARAM_EXTERN;
		exec->paramkind = PARAM_EXEC;
		opx->args = list_make2(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true), ext);
		w += !agg_node_has_extern_param((Node *)opx) + agg_node_has_extern_param((Node *)exec) +
			 agg_node_has_extern_param(NULL);
		w += agg_node_has_extern_param(
			(Node *)list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true)));
		w += agg_eflags_rescannable(0) + agg_eflags_rescannable(EXEC_FLAG_EXPLAIN_ONLY) +
			 !agg_eflags_rescannable(EXEC_FLAG_REWIND);
		w += !agg_eflags_rescannable(EXEC_FLAG_BACKWARD) +
			 !agg_eflags_rescannable(EXEC_FLAG_MARK | EXEC_FLAG_SKIP_TRIGGERS) + !agg_index_complete(&ix);
		ix.hypothetical = true;
		w += agg_index_complete(&ix);
		ix.hypothetical = false;
		ix.indpred = list_make1(makeBoolConst(true, false));
		w += agg_index_complete(&ix);
		ix.predOK = true;
		w += !agg_index_complete(&ix);
		ix.ncolumns = 3;
		ix.indexkeys = (int[]){2, 0, 5};
		w += (agg_index_col(&ix, 2) != 0) + (agg_index_col(&ix, 5) != 2) + (agg_index_col(&ix, 3) != -1) +
			 (agg_index_col(&ix, 0) != -1);
		*result = w;
	); }

void sift_agg_test_checkpoint(const SiftAggParRun *r, bool handoff) {
	const ParLocal *l = r->local;
	const SiftAggGroup *g = l->g;
	uint64 groups = 0;
	Size source = 0;
	for (uint32 i = 0; i < l->env->nsources; i++)
		if (l->env->scan[i] != NULL)
			source += GetMemoryChunkSpace(l->env->scan[i]);
	for (int s = 0; s < g->nsets; s++)
		groups += g->set[s].cmp ? g->set[s].cmp->count : g->set[s].ht.count;
	elog(LOG,
		 "ADMIT %d %d %s seg=%u gen=%u slot=%d worker=%d class=%d grant=%zu effective=" UINT64_FORMAT
		 " live=%zu query=%zu direct=%zu source=%zu groups=" UINT64_FORMAT " cap=" UINT64_FORMAT
		 " merge=" UINT64_FORMAT " rows=" UINT64_FORMAT " grans=" UINT64_FORMAT " claims=" UINT64_FORMAT
		 " exported=" UINT64_FORMAT,
		 sift_test_phase_gate, MyProcPid, handoff ? "handoff" : "input", r->hdr->seg_handle,
		 r->hdr->rescan_gen, r->pid, IsParallelWorker(), g->mt.cls, g->mt.budget, g->budget,
		 MemoryContextMemAllocated(l->cx, true), MemoryContextMemAllocated(l->env->cx, true),
		 MemoryContextMemAllocated(l->env->cx, false), source, groups, r->export_cap,
		 sift_agg_par_share(r->hdr), r->stats.rows_scanned, r->stats.grans_scanned, r->stats.morsels_stolen,
		 r->ring_recs);
	sift_test_phase_wait(handoff ? SIFT_TEST_PHASE_AGG_HANDOFF : SIFT_TEST_PHASE_AGG_INPUT);
}
PGDLLEXPORT void sift_radix_test_worker(dsm_segment *seg, shm_toc *toc) { SIFT_RS_CALL(NULL, sift_rs_radix_test_worker(seg, toc, &_sift_eb)); }

PG_FUNCTION_INFO_V1(sift_test_foreign_probes);
Datum sift_test_foreign_probes(PG_FUNCTION_ARGS) {
	int64 n = (int64)sift_foreign_probes;
	return PG_GETARG_BOOL(0) ? ((sift_foreign_probes = 0), Int64GetDatum(n)) : Int64GetDatum(n);
}

PG_FUNCTION_INFO_V1(sift_test_lateral_plan_stats);
Datum sift_test_lateral_plan_stats(PG_FUNCTION_ARGS) {
	bool reset = PG_GETARG_BOOL(0), nl[5] = {false, false, false, false, false};
	TupleDesc tupdesc;
	int64 st[4] = {0};
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "sift_test_lateral_plan_stats requires a composite return type");
	sift_rs_lat_memo_take_stats(reset, st);
	PG_RETURN_DATUM(
		HeapTupleGetDatum(heap_form_tuple(tupdesc,
										  (Datum[]){Int64GetDatum(st[0]), Int64GetDatum(st[1]),
													Int64GetDatum(sift_agg_join_test_try_fact_calls(reset)),
													Int64GetDatum(st[2]), Int64GetDatum(st[3])},
										  nl)));
}
static Datum test_sql_dispatch(uint32 id, FunctionCallInfo fcinfo) {
	uint64 res = 0;
	bool is_null = false;
	SIFT_RS_CALL(NULL, sift_rs_test_sql_dispatch(id, fcinfo, &res, &is_null, &_sift_eb));
	if (is_null)
		PG_RETURN_NULL();
	return (Datum)res;
}

#define SIFT_TEST_SQL(fn, id)                                                                                \
	PG_FUNCTION_INFO_V1(fn);                                                                                 \
	Datum fn(PG_FUNCTION_ARGS)                                                                               \
	{                                                                                                        \
		return test_sql_dispatch((id), fcinfo);                                                              \
	}
SIFT_TEST_SQL(sift_test_ht_grow, 1)
SIFT_TEST_SQL(sift_test_ht_ext, 2) SIFT_TEST_SQL(sift_test_dist_set, 3) SIFT_TEST_SQL(
	sift_test_ht_text_groups, 4) SIFT_TEST_SQL(sift_test_salted_ht, 5) SIFT_TEST_SQL(sift_test_agg_cost, 6)
	SIFT_TEST_SQL(sift_test_stream_exec, 7) SIFT_TEST_SQL(sift_test_apipe, 8) SIFT_TEST_SQL(
		sift_test_apipe_filter, 9) SIFT_TEST_SQL(sift_test_sip_adapt, 10) SIFT_TEST_SQL(sift_test_sip, 11)
		SIFT_TEST_SQL(sift_test_sip_filter, 12) SIFT_TEST_SQL(sift_test_du_stats, 13)
			SIFT_TEST_SQL(sift_test_du_bucket, 14) SIFT_TEST_SQL(sift_test_sorts,
																 15) SIFT_TEST_SQL(sift_test_dist_cells, 16)
				SIFT_TEST_SQL(sift_test_aggkern_equiv, 17) SIFT_TEST_SQL(sift_test_aggkern_level, 18)
					SIFT_TEST_SQL(sift_test_agg_explain, 19) SIFT_TEST_SQL(sift_test_window, 20)
						SIFT_TEST_SQL(sift_test_window_stats, 21) SIFT_TEST_SQL(sift_test_window_tail_tie, 22)
							SIFT_TEST_SQL(sift_test_vexpr, 23) SIFT_TEST_SQL(sift_test_vexpr_compiles, 24)
								SIFT_TEST_SQL(sift_test_radix_par, 25) SIFT_TEST_SQL(sift_test_store_rows, 26)
									SIFT_TEST_SQL(sift_test_store_ops, 27) SIFT_TEST_SQL(sift_test_topn, 28)
										SIFT_TEST_SQL(sift_test_topn_stats, 29)
											SIFT_TEST_SQL(sift_test_f64_order, 30)
												SIFT_TEST_SQL(sift_test_agg_guards, 31)
													SIFT_TEST_SQL(sift_test_agg_query_rls, 32)
														SIFT_TEST_SQL(sift_test_agg_filter, 33)
															SIFT_TEST_SQL(sift_test_agg_check, 34)
																SIFT_TEST_SQL(sift_test_agg_card, 35)

#endif
