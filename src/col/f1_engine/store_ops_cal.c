/*
 * col/f1_engine/store_ops_cal.c - a key of Sift Aggregate computed from a date or timestamp leaf, from the groups of a Format 1 unit (col/f1_engine/store_ops_cal.h).
 *
 * The key is the derivation the scan evaluates for its rows (agg/expr/pg.h), or the bin of a date_trunc('month') or date_bin key (agg/win/datebin.h), computed here for one row of each
 * group: its value as the leaf stores it (days or microseconds since 2000-01-01), or the first day of its cell (the UTC midnight of a timestamp or timestamptz leaf). A bin keeps its value over
 * the cells it is a union of: a month over days and months, a date_bin of whole days from a midnight over days.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"

#include "agg/expr/pg.h"
#include "agg/qual/grain.h"
#include "agg/win/datebin_pg.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/store_ops_cal.h"
#include "col/f1_engine/store_ops_preagg_pred.h"

struct SiftF1CalKey
{
	SiftAggPgExpr *x;			/* a derivation; NULL: a bin */
	SiftDateBin bin;
	Oid			typid;			/* of the leaf */
	int			cells;			/* the cells the key keeps its value over (SIFT_AGG_CELL_*) */
	int64	   *in;				/* the leaf's value of each row */
	uint64		valid[SIFT_VEC_WORDS];
	SiftVxOut	out;
};

struct SiftF1CalTest
{
	SiftAggPgExpr *x;
	Oid			typid;			/* of the leaf */
	int			cells;
};

/* The cells of grain (SIFT_CAL_*) are among cells (SIFT_AGG_CELL_*) */
static bool
grain_in(int cells, int grain)
{
	switch (grain)
	{
		case SIFT_CAL_DAY:
			return (cells & SIFT_AGG_CELL_DAY) != 0;
		case SIFT_CAL_MONTH:
			return (cells & SIFT_AGG_CELL_MONTH) != 0;
		default:
			return (cells & SIFT_AGG_CELL_YEAR) != 0;
	}
}

/* The value of the leaf of type typid for group r of h: its value, or the first instant of its cell */
static int64
group_value(Oid typid, const SiftSrcHist *h, uint32 r)
{
	return h->grain == 0 || typid == DATEOID ? h->key[r] : h->key[r] * USECS_PER_DAY;
}

static bool
null_group(const SiftSrcHist *h, uint32 r)
{
	return h->has_null && r == h->ngroups - 1;
}

/* The cells a bin is a union of; 0 for a bin that raises for every row */
static int
bin_cells(const SiftAggBin *b)
{
	if (b->status != SDB_OK)
		return 0;
	if (b->stride_us == SIFT_DATEBIN_MONTH || b->stride_us == SIFT_DATEBIN_QUARTER)
		return SIFT_AGG_CELL_DAY | SIFT_AGG_CELL_MONTH;
	if (b->stride_us == SIFT_DATEBIN_YEAR)
		return SIFT_AGG_CELL_DAY | SIFT_AGG_CELL_MONTH | SIFT_AGG_CELL_YEAR;
	if (b->stride_us == SIFT_DATEBIN_WEEK)
		return SIFT_AGG_CELL_DAY;
	return b->stride_us % USECS_PER_DAY == 0 && b->origin % USECS_PER_DAY == 0 ? SIFT_AGG_CELL_DAY : 0;
}

/* The leaf a key reads and the cells it keeps its value over, with the evaluator of a derivation in *x; NULL for any other key */
static const SiftSrcLeaf *
key_leaf(MemoryContext cx, const SiftAggSpec *spec, const SiftSrcLayout *lay, int *cells, SiftAggPgExpr **x)
{
	const SiftAggCol *key = &spec->key[0];
	const SiftAggBin *bin = sift_agg_key_bin(spec, 0);
	const SiftAggDerive *d = key->derive > 0 ? &spec->derive[key->derive - 1] : NULL;
	const SiftSrcLeaf *l;
	SiftAggPgItem it;

	if (key->src != SAGG_SRC_ATTR || key->jleaf > 0)
		return NULL;
	if (bin != NULL)
	{
		*cells = bin_cells(bin);
		return d == NULL ? sift_f1_att_leaf(lay, key->attno) : NULL;
	}
	if (d == NULL || d->kind != SVD_PG_EXPR)
		return NULL;
	sift_agg_pgexpr_item(spec, d, &it);
	l = it.nin == 1 && it.col[0].src == SAGG_SRC_ATTR ? sift_f1_att_leaf(lay, it.col[0].attno) : NULL;
	if (l == NULL || (*cells = sift_agg_calendar_grains((const Node *) it.expr, SIFT_AGG_PGX_RELID)) == 0)
		return NULL;
	*x = sift_agg_pgexpr_of(cx, spec, d, &it, &(SiftAggPgIn) {.typid = it.col[0].typid,.scale = it.col[0].scale});
	return l;
}

SiftF1CalKey *
sift_f1_cal_key_open(MemoryContext cx, const SiftAggSpec *spec, const SiftSrcLayout *lay, int *leaf)
{
	const SiftAggBin *bin = sift_agg_key_bin(spec, 0);
	SiftAggPgExpr *x = NULL;
	int			cells = 0;
	const SiftSrcLeaf *l = key_leaf(cx, spec, lay, &cells, &x);
	SiftF1CalKey *k;

	if (!sift_f1_leaf_int(l) || cells == 0)
		return NULL;
	k = MemoryContextAllocZero(cx, sizeof(SiftF1CalKey));
	k->x = x;
	if (bin != NULL)
		k->bin = sift_agg_datebin(bin);
	k->typid = l->typid;
	k->cells = cells;
	k->in = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	sift_vx_out_init(&k->out, cx);
	*leaf = l->id;
	return k;
}

bool
sift_f1_cal_key_fits(const SiftF1CalKey *k, const SiftSrcHist *h)
{
	return h->grain == 0 || grain_in(k->cells, h->grain);
}

void
sift_f1_cal_key_put(SiftF1CalKey *k, const SiftSrcHist *h, uint32 r, int row)
{
	if (null_group(h, r))
		return;
	k->valid[row >> 6] |= UINT64CONST(1) << (row & 63);
	k->in[row] = group_value(k->typid, h, r);
}

/* The bins of the rows of bs, the error PostgreSQL raises for one of them raised */
static void
bin_vec(SiftF1CalKey *k, const SiftBatchSel *bs, const SiftVec *in)
{
	uint32		err_row;

	sift_datebin_raise(sift_datebin_batch(&k->bin, bs, in, k->out.data, &err_row));
	memcpy(k->out.valid, k->valid, sizeof(k->valid));
	k->out.vec = (SiftVec) {.data = k->out.data,.valid = k->out.valid,.len = bs->n_raw,.dense = true,.type = SVEC_I64};
}

SiftVec *
sift_f1_cal_key_vec(SiftF1CalKey *k, int n)
{
	SiftBatchSel bs = {.n_raw = (uint16) n,.n_active = (uint16) n,.all_active = true};
	const SiftVec in = {.data = k->in,.valid = k->valid,.len = (uint16) n,.dense = true,.type = SVEC_I64};
	const SiftVec *inp[1] = {&in};

	for (int i = 0; i < n; i++)
		bs.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
	if (k->x != NULL)
		sift_agg_pgexpr_derive(k->x, inp, &bs, &k->out);
	else
		bin_vec(k, &bs, &in);
	memset(k->valid, 0, sizeof(k->valid));
	return &k->out.vec;
}

/* ---- tests ---- */

static bool
param_walker(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return true;
	return expression_tree_walker(n, param_walker, context);
}

SiftF1CalTest *
sift_f1_cal_test_of(const Node *clause, const List *vars, Oid typid)
{
	Expr	   *e;
	SiftF1CalTest *t;
	int			cells;

	if (exprType(clause) != BOOLOID || contain_volatile_functions((Node *) clause) || param_walker((Node *) clause, NULL))
		return NULL;
	e = sift_agg_pgexpr_renumber((const Expr *) clause, 1, 0, vars);
	if ((cells = sift_agg_calendar_grains((const Node *) e, SIFT_AGG_PGX_RELID)) == 0)
		return NULL;
	t = palloc(sizeof(SiftF1CalTest));
	*t = (SiftF1CalTest) {.x = sift_agg_pgexpr_open(CurrentMemoryContext, NULL, e, 1, &(SiftAggPgIn) {.typid = typid}),.typid = typid,.cells = cells};
	return t;
}

/* The test of the value v of the leaf (NULL: isnull) */
static bool
test_at(SiftF1CalTest *t, int64 v, bool isnull)
{
	SiftBatchSel bs = {.mask = {1},.n_raw = 1,.n_active = 1,.all_active = true};
	uint64		valid = isnull ? 0 : 1;
	const SiftVec in = {.data = &v,.valid = &valid,.len = 1,.dense = true,.type = SVEC_I64};
	const SiftVec *inp[1] = {&in};

	sift_agg_pgexpr_eval(t->x, inp, &bs);
	return !t->x->isnull[0] && DatumGetBool(t->x->vals[0]);
}

bool
sift_f1_cal_test_passes(SiftF1CalTest *t, const SiftSrcHist *h, uint32 r)
{
	SIFT_INVARIANT(h->grain == 0 || null_group(h, r), "a calendar test is made on a cell by its verdict, not as a group of values");
	return test_at(t, null_group(h, r) ? 0 : h->key[r], null_group(h, r));
}

SiftF1Verdict
sift_f1_cal_test_cell(SiftF1CalTest *t, const SiftSrcHist *h, uint32 r)
{
	if (!grain_in(t->cells, h->grain))
		return SF1V_SOME;
	return test_at(t, group_value(t->typid, h, r), false) ? SF1V_ALL : SF1V_NONE;
}
