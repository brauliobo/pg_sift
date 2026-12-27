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
#include "agg/cost/ffi.h"
#include "agg/distinct/ffi.h"
#include "agg/ffi.h"
#include "agg/group/ffi.h"
#include "agg/ht/ffi.h"
#include "agg/join/ffi.h"
#include "agg/par/ffi.h"
#include "agg/par/par.h"
#include "agg/engine.h"
#include "agg/topn/ffi.h"
#include "agg/vexpr/vexpr.h"
#include "agg/win/ffi.h"
#include "core/runtime.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/store/ops.h"
#include "core/test_phase.h"
#include "host_pg/ffi_pg.h"

#include "host_pg/agg_exec_pg_group.h"

#define TEST_BATCH 700
#define TEST_CHUNK 256

extern int64 sift_rs_test_f64_order(double value);
#include "agg/ext.h"

static int64
numeric_scaled(Datum d, int scale)
{
	bool		bad = false;
	int64		pow10 = 1;

	for (int i = 0; i < scale; i++)
		pow10 *= 10;
	return sift_numeric_int8(sift_numeric_mul(DatumGetNumeric(d), int64_to_numeric(pow10), &bad), &bad);
}

static int64
value_i64(Oid typid, int scale, Datum d)
{
	switch (typid)
	{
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

static int
numeric_scale_of(const TupleDesc desc, AttrNumber att)
{
	return sift_agg_numeric_typmod_scale(TupleDescAttr(desc, att - 1)->atttypmod);
}

static int
cmp_rows(const void *pa, const void *pb, void *arg)
{
	const SiftTestTable *t = arg;
	HeapTuple	a = *(HeapTuple *) pa,
				b = *(HeapTuple *) pb;

	for (int k = 0; k < t->nkeys; k++)
	{
		const Form_pg_attribute at = TupleDescAttr(t->desc, t->keys[k] - 1);
		bool		na,
					nb;
		const Datum da = heap_getattr(a, t->keys[k], t->desc, &na),
					db = heap_getattr(b, t->keys[k], t->desc, &nb);
		int64		x,
					y;

		if (na || nb)
		{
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

typedef struct TestCore
{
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

static size_t
elem_size(SiftVecType t)
{
	return t == SVEC_I32 ? sizeof(int32) : sizeof(int64);
}

static void
core_zone(TestCore *c)
{
	int64		lo = INT64_MAX,
				hi = INT64_MIN;

	for (int i = 0; i < c->in.ncols; i++)
		if (c->in.col[i].typid == TIMESTAMPTZOID || c->in.col[i].typid == TIMESTAMPOID)
			for (int r = 0; r < c->t->nrows; r++)
			{
				bool		isnull;
				const Datum d = heap_getattr(c->t->rows[r], c->t->keys[c->in.col[i].attno - 1], c->t->desc, &isnull);

				if (!isnull)
				{
					lo = Min(lo, DatumGetInt64(d));
					hi = Max(hi, DatumGetInt64(d));
				}
			}
	if (c->quals.zone != NULL && lo <= hi)
		zone_cover(c->quals.zone, lo, hi);
}

static TestCore *
core_new(EState *estate, Oid indexoid, bool sorted, const SiftAggInput *in, const SiftAggVexpr *quals)
{
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg test source");
	TestCore   *c = MemoryContextAllocZero(cx, sizeof(TestCore));
	MemoryContext old = MemoryContextSwitchTo(cx);

	c->cx = cx;
	c->in = *in;
	c->t = sift_test_load_rows(cx, estate, indexoid);
	if (sorted)
		qsort_arg(c->t->rows, c->t->nrows, sizeof(HeapTuple), cmp_rows, c->t);
	if (quals != NULL)
	{
		c->quals = *quals;
		c->has_quals = true;
	}
	c->vctx = sift_vexpr_ctx_new(cx);
	for (int i = 0; i < in->ncols; i++)
	{
		c->data[i] = palloc_aligned((SIFT_VEC_LEN + SIFT_VEC_PAD) * elem_size(in->col[i].type), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		c->valid[i] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	}
	for (int m = 0; m < in->nmasks; m++)
	{
		c->mbits[m] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		c->mvalid[m] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		c->masks[m] = (SiftVexprMaskIn) {.bits = c->mbits[m],.valid = c->mvalid[m]};
	}
	MemoryContextSwitchTo(old);
	core_zone(c);
	return c;
}

static void
fill_col(TestCore *c, int i, int from, int n)
{
	const SiftAggInCol *ic = &c->in.col[i];
	const AttrNumber att = c->t->keys[ic->attno - 1];

	memset(c->valid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int r = 0; r < n; r++)
	{
		bool		isnull;
		const Datum d = heap_getattr(c->t->rows[from + r], att, c->t->desc, &isnull);

		if (isnull)
		{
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

static void
fill_mask(TestCore *c, int m, int from, int n)
{
	const AttrNumber att = c->t->keys[c->in.mask[m].attno - 1];

	memset(c->mbits[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
	memset(c->mvalid[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int r = 0; r < n; r++)
	{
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
static bool
core_batch(TestCore *c, int from, int n, SiftAggBatch *b)
{
	for (int i = 0; i < c->in.ncols; i++)
		fill_col(c, i, from, n);
	for (int m = 0; m < c->in.nmasks; m++)
		fill_mask(c, m, from, n);
	for (int r = 0; r < n; r++)
		c->tag[r] = (uint64) (from + r);
	*b = (SiftAggBatch) {.n = (uint16) n,.col = c->vec,.masks = c->masks,.tag = c->tag};
	if (c->has_quals)
	{
		if (sift_agg_vexpr_filter(c->vctx, &c->quals, b, c->mask) == 0)
			return false;
		b->mask = c->mask;
	}
	return true;
}

static bool
core_fetch(TestCore *c, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	if (tag >= (uint64) c->t->nrows)
		return false;
	for (int i = 0; i < n; i++)
		values[i] = heap_getattr(c->t->rows[tag], attnos[i], c->t->desc, &isnull[i]);
	return true;
}

typedef struct TestSource
{
	SiftAggSource base;
	TestCore   *c;
	int			pos;
} TestSource;

static bool
src_next(SiftAggSource *s, SiftAggBatch *out)
{
	TestSource *ts = (TestSource *) s;

	while (ts->pos < ts->c->t->nrows)
	{
		const int	from = ts->pos,
					n = Min(TEST_BATCH, ts->c->t->nrows - from);

		ts->pos += n;
		if (core_batch(ts->c, from, n, out))
			return true;
	}
	return false;
}

static bool
src_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	return core_fetch(((TestSource *) s)->c, tag, attnos, n, values, isnull);
}

static void
src_close(SiftAggSource *s)
{
	MemoryContextDelete(((TestSource *) s)->c->cx);
}

static bool
fmt_owns_rel(Oid relid, bool is_table)
{
	const char *name = get_rel_name(relid);
	const size_t len = name == NULL ? 0 : strlen(name);

	return !is_table && len > 4 && strcmp(name + len - 4, "_agg") == 0;
}

static bool
fmt_leaf_holds(Oid indexoid, bool is_table, int att, int cls)
{
	return cls != SAGG_C_NONE && sift_agg_class(get_atttype(indexoid, att)) == cls;
}

static bool
fmt_sorted_by(Oid indexoid, bool is_table, const int *atts, int n)
{
	for (int i = 0; i < n; i++)
		if (atts[i] != i + 1)
			return false;
	return true;
}

static int
fmt_lead_att(Oid indexoid, bool is_table)
{
	return 1;
}

static int
fmt_card_leaf(Oid indexoid, int col)
{
	return col;
}

static SiftAggSource *
fmt_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted)
{
	TestSource *ts = palloc0(sizeof(TestSource));

	ts->c = core_new(estate, in->indexoid, sorted, in, quals);
	ts->base = (SiftAggSource) {.next = src_next,.fetch = src_fetch,.close = src_close};
	return &ts->base;
}

/* the test format keeps no leaf map, so the aggregate scan plans nothing over it: the operators read it through its source, its order and its card leaves */
static bool
fmt_schema(Oid relid, bool is_table, SiftStoreSchema *out)
{
	return false;
}

static bool
fmt_stats(Oid relid, bool is_table, SiftStoreStats *out)
{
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

typedef struct TestTopN
{
	TestCore   *c;
	const SiftAggTopNSpec *spec;
} TestTopN;

static int64
key_of(const TestTopN *tn, HeapTuple row, int j, bool *isnull)
{
	const SiftAggCol *k = &tn->spec->key[j];
	const AttrNumber att = tn->c->t->keys[k->attno - 1];
	const Datum d = heap_getattr(row, att, tn->c->t->desc, isnull);

	return *isnull ? 0 : value_i64(k->typid, k->scale, d);
}

static SiftTournBound
chunk_bound(const TestTopN *tn, int j, int from, int to)
{
	SiftTournBound b = {.known = true,.all_null = true,.min = INT64_MAX,.max = INT64_MIN};

	for (int r = from; r < to; r++)
	{
		bool		isnull;
		const int64 v = key_of(tn, tn->c->t->rows[r], j, &isnull);

		if (isnull)
			b.has_null = true;
		else
		{
			b.all_null = false;
			b.min = Min(b.min, v);
			b.max = Max(b.max, v);
		}
	}
	return b;
}

static void
topn_seed(void *src, SiftTournament *t)
{
	const TestTopN *tn = src;

	for (int g = 0; g * TEST_CHUNK < tn->c->t->nrows; g++)
	{
		const int	from = g * TEST_CHUNK,
					to = Min(from + TEST_CHUNK, tn->c->t->nrows);
		const SiftTournBound b0 = chunk_bound(tn, 0, from, to);
		const SiftTournBound b1 = tn->spec->nkeys > 1 ? chunk_bound(tn, 1, from, to) : (SiftTournBound) {0};

		sift_tourn_push(t, STOK_GRANULE, 0, (uint32) g, 0, &b0, tn->spec->nkeys > 1 ? &b1 : NULL);
	}
}

static void
topn_scan(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TestTopN   *tn = src;
	const int	from = (int) tok->local_g * TEST_CHUNK,
				n = Min(TEST_CHUNK, tn->c->t->nrows - from);
	SiftAggBatch b;

	if (!core_batch(tn->c, from, n, &b))
		return;
	for (int r = 0; r < n; r++)
	{
		SiftTopNWinRow row = {.tid = (uint64) (from + r),.local_g = (uint16) tok->local_g,.row_ord = (uint16) r};

		if (b.mask != NULL && !((b.mask[r / 64] >> (r % 64)) & 1))
			continue;
		for (int j = 0; j < tn->spec->nkeys; j++)
		{
			bool		isnull;

			row.key[j] = key_of(tn, tn->c->t->rows[from + r], j, &isnull);
			row.nulls |= (uint8) (isnull << j);
		}
		sift_tourn_offer(t, &row);
	}
}

static void
topn_unused(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	elog(ERROR, "the test Top-N source has granules only");
}

static bool
topn_fetch(void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	return core_fetch(((TestTopN *) src)->c, w->tid, attnos, n, values, isnull);
}

static void
topn_close(void *src)
{
	MemoryContextDelete(((TestTopN *) src)->c->cx);
}

static bool
topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst)
{
	TestTopN   *tn = MemoryContextAllocZero(estate->es_query_cxt, sizeof(TestTopN));

	tn->c = core_new(estate, spec->indexoid, false, in, quals);
	tn->spec = spec;
	*dst = (SiftAggTopNSource) {.ops = {.expand = topn_unused,.frontier_next = topn_unused,.scan = topn_scan},.src = tn,.seed = topn_seed,.fetch = topn_fetch,.close = topn_close};
	return true;
}

static SiftColCardStats card_cols[8];
SiftCardStatsView sift_test_card_view;

static void
card_view_init(void)
{
	const struct
	{
		double		ndv;
		int64		max;
	}			shape[] = {{7, 6}, {100, 99}, {5000, 4999}, {50, 49}, {3000, 3000}, {200, 199}, {1000, 999}, {2, 1}};

	for (int i = 0; i < 8; i++)
	{
		SiftColCardStats *cs = &card_cols[i];

		*cs = (SiftColCardStats) {.col = (uint16) i,.flags = SIFT_CSTAT_HAS_RANGE | SIFT_CSTAT_HAS_NDV | SIFT_CSTAT_HAS_HIST,.n_hist = SIFT_CARD_HIST_BUCKETS,
			.total_rows = 100000,.ndv_est = shape[i].ndv,.min_i64 = 0,.max_i64 = shape[i].max};
		for (int b = 0; b <= SIFT_CARD_HIST_BUCKETS; b++)
			cs->hist_bounds[b] = shape[i].max * b / SIFT_CARD_HIST_BUCKETS;
	}
	sift_test_card_view = (SiftCardStatsView) {.total_live_rows = 100000,.total_granules = 100,.ncols = 8,.cols = card_cols};
}

void
sift_test_bridge_init(void)
{
	static bool done;

	if (done)
		return;
	sift_store_ops_register(&sift_test_bridge_ops);
	card_view_init();
	done = true;
}

#endif
