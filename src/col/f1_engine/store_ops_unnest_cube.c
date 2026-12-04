/*
 * col/f1_engine/store_ops_unnest_cube.c - the aggregate scan of a LATERAL unnest of a Format 1 index (store_ops_unnest.c) answering units from the rollup of the elements of its array
 * (col/f1/preagg/preagg.h) instead of reading them.
 *
 * The source offers each unit it is about to read. A unit is answered when its rollup of the array has every element column the statement groups, tests or filters by among its dimensions
 * (agg/unnest/cells.h), the counts, sums, least and greatest of the aggregates among its measures, and the unit stands for exactly the rows the snapshot sees (SiftF1ReaderOps.unit_rows): the
 * tuples go through the derivations, the quals of the element, the FILTER clauses and the sets of keys as the pairs of the run do, when no column of the elements the statement declares holds a
 * value it cannot. A condition on the row is one the zones of a unit decide: a unit they say every row passes is answered,
 * and so is one where they leave only a test `leaf IS NULL` undecided, from its rollup net of the exceptions it keeps of the leaf (docs/COL-PREAGG.md 11). Any other unit is read as it was.
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement or the tuples of one unit, not the rows of the table */
#include "col/f1_engine/store_ops_unnest.h"

#include "agg/group/int.h"
#include "agg/unnest/cells.h"
#include "col/f1_engine/store_ops_preagg_ext.h"
#include "col/f1_engine/store_ops_preagg_pred.h"

#define ROWS_ONLY	(-1)
#define DIM_COUNT(d)	(-2 - (d))	/* the count of the elements whose dimension d is not NULL */

typedef struct UnCube
{
	SiftF1UnitSink sink;
	UnRun	   *u;
	int			list;			/* the leaf of the array */
	SiftF1ZoneTests *rows;		/* the conditions on the row, NULL: none */
	uint64		dims;			/* bit c: element column c is a dimension the statement reads */
	MemoryContext cx;			/* the strings of a unit */
	/* the unit in hand */
	int			cdim[SIFT_AGG_XELEM_COLS];	/* of each element column of dims the dimension of the rollup */
	int		   *meas;			/* of each aggregate the measure of the rollup it reads, ROWS_ONLY or DIM_COUNT */
	AggAcc	   *acc;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];	/* the element columns of a batch of tuples */
	uint64		keep[SIFT_VEC_WORDS + 1];
} UnCube;

static bool
fn_ok(SiftAggElemFn fn)
{
	return fn == SAGG_E_RECORDSET || fn == SAGG_E_ELEMS_TEXT || fn == SAGG_E_MEMBERS || fn == SAGG_E_EACH || fn == SAGG_E_EACH_TEXT;
}

/* ---- the rollup of a unit ---- */

static int
leaf_dim(const SiftSrcRollup *r, int leaf)
{
	for (int d = 0; d < r->ndims; d++)
		if (r->dim[d] == leaf)
			return d;
	return -1;
}

static int
leaf_meas(const SiftSrcRollup *r, int leaf)
{
	for (int m = 0; m < r->nmeas; m++)
		if (r->meas[m] == leaf)
			return m;
	return -1;
}

/* The measure of aggregate a in r; false when r does not keep what it reads */
static bool
bind_agg(UnCube *c, const SiftSrcRollup *r, const SiftAggCall *a, int *meas)
{
	if (a->kind == SAGG_COUNT_DISTINCT || (a->kind != SAGG_COUNT_STAR && a->arg.src != SAGG_SRC_ELEM))
		return false;
	const int	leaf = a->kind == SAGG_COUNT_STAR ? -1 : c->u->x->elem.col_leaf[a->arg.slot];
	const bool	flt = sift_agg_class(a->arg.typid) == SAGG_C_F64;
	const int	d = leaf >= 0 ? leaf_dim(r, leaf) : -1;
	const int	m = leaf >= 0 ? leaf_meas(r, leaf) : -1;

	*meas = a->kind == SAGG_COUNT_STAR ? ROWS_ONLY : a->kind == SAGG_COUNT && d >= 0 ? DIM_COUNT(d) : m;
	if (*meas < 0 || a->kind == SAGG_COUNT)
		return *meas != -1 || a->kind == SAGG_COUNT_STAR;
	if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		return flt ? r->minf[m] != NULL && r->maxf[m] != NULL : r->min[m] != NULL && r->max[m] != NULL;
	return flt ? r->sumf[m] != NULL : r->sum[m] != NULL;
}

/* Where each dimension the statement reads and each aggregate are in r: a column of text a dimension of strings, one of integers a dimension of integers */
static bool
bind_rollup(UnCube *c, const SiftSrcRollup *r)
{
	const SiftAggSpec *spec = c->u->spec;

	for (int e = 0; e < c->u->nel; e++)
		if ((c->dims >> e) & 1)
		{
			const SiftVecType t = c->ev[e].type;

			if ((c->cdim[e] = leaf_dim(r, c->u->x->elem.col_leaf[e])) < 0 || (t != SVEC_STRVIEW && t != SVEC_I64) || (r->dict[c->cdim[e]] != NULL) != (t == SVEC_STRVIEW))
				return false;
		}
	for (int j = 0; j < spec->naggs; j++)
		if (!bind_agg(c, r, &spec->agg[j], &c->meas[j]))
			return false;
	return true;
}

static bool
null_at(const SiftSrcRollup *r, int d, uint32 t)
{
	return r->isnull[d] != NULL && r->isnull[d][t];
}

static void
tuple_acc(const UnCube *c, const SiftSrcRollup *r, uint32 t, int j, AggAcc *out)
{
	const SiftAggCall *a = &c->u->spec->agg[j];
	const int	m = c->meas[j];
	const bool	flt = sift_agg_class(a->arg.typid) == SAGG_C_F64;

	*out = (AggAcc) {0};
	if (m == ROWS_ONLY)
		out->n = r->count[t];
	else if (m < ROWS_ONLY)
		out->n = null_at(r, DIM_COUNT(0) - m, t) ? 0 : r->count[t];
	else if (a->kind == SAGG_COUNT)
		out->n = r->nn[m][t];
	else if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		sift_f1_extreme_acc(flt, a->kind == SAGG_MIN, r->nn[m][t], flt ? 0 : r->min[m][t], flt ? 0 : r->max[m][t], flt ? r->minf[m][t] : 0, flt ? r->maxf[m][t] : 0, out);
	else
		sift_f1_sum_acc(flt, r->nn[m][t], flt ? 0 : r->sum[m][t], flt ? r->sumf[m][t] : 0, out);
}

/* The values of the dimensions of tuple t as row n of the element columns */
static void
tuple_dims(UnCube *c, const SiftSrcRollup *r, uint32 t, uint32 n)
{
	for (int e = 0; e < c->u->nel; e++)
		if ((c->dims >> e) & 1)
		{
			const int	d = c->cdim[e];

			if (null_at(r, d, t))
				continue;
			if (r->dict[d] != NULL)
				sift_f1_strview(c->cx, &((SiftStrView *) c->ev[e].data)[n], r->dict[d], (uint32) r->key[d][t]);
			else
				((int64 *) c->ev[e].data)[n] = r->key[d][t];
			c->ev[e].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
}

static void
batch_reset(UnCube *c)
{
	for (int e = 0; e < c->u->nel; e++)
		memset(c->ev[e].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
}

/* The n tuples in the element columns and the states, through the quals of the element, on to the groups */
static void
emit_batch(UnCube *c, uint32 n)
{
	memset(c->keep, 0, sizeof(c->keep));
	if (c->u->eev != NULL)
		sift_agg_elem_eval(c->u->eev, c->ev, 0, n, NULL, c->keep);
	else
		for (uint32 i = 0; i < n; i++)
			c->keep[i >> 6] |= UINT64CONST(1) << (i & 63);
	for (int e = 0; e < c->u->nel; e++)
		c->ev[e].len = (uint16) n;
	sift_f1_unnest_emit_cells(c->u, c->ev, c->keep, c->acc, n);
}

/* The tuples of the rollup that hold elements, a batch at a time */
static void
fold(UnCube *c, const SiftSrcRollup *r)
{
	const int	naggs = c->u->spec->naggs;
	uint32		n = 0;

	batch_reset(c);
	for (uint32 t = 0; t < r->ntuples; t++)
	{
		if (r->count[t] == 0)
			continue;
		tuple_dims(c, r, t, n);
		for (int j = 0; j < naggs; j++)
			tuple_acc(c, r, t, j, &c->acc[n * naggs + j]);
		if (++n == SIFT_VEC_LEN)
		{
			emit_batch(c, n);
			batch_reset(c);
			n = 0;
		}
	}
	if (n > 0)
		emit_batch(c, n);
}

/* Every column of the elements the statement declares holds its values in the unit as it reads them: one it cannot hold (a string where it is a float8) raises in PostgreSQL's function */
static bool
columns_exact(const UnCube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	const SiftAggXElem *e = &c->u->x->elem;
	SiftSrcUnitAgg z;

	for (int col = 0; col < e->ncols; col++)
		if (!rd->unit_agg(src, unit, e->col_leaf[col], &z))
			return false;
	return true;
}

/* The unit from its rollup, net of the exceptions it keeps of the leaf of a test `leaf IS NULL` (except, -1: none) */
static bool
fold_unit(UnCube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, int except)
{
	SiftSrcRollup r;
	MemoryContext old;

	if (!rd->unit_rollup(src, unit, c->list, NULL, &r) || !bind_rollup(c, &r))
		return false;
	MemoryContextReset(c->cx);
	old = MemoryContextSwitchTo(c->cx);
	fold(c, &r);
	MemoryContextSwitchTo(old);
	c->u->stats->grans_preagg_net += except >= 0;
	return true;
}

static bool
offer(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	UnCube	   *c = arg;
	int			except = -1;
	bool		done;

	done = unit->nsu == 0 && rd->unit_rollup != NULL && sift_agg_group_takes_cells(c->u->pipe->group) && rd->unit_rows(src, unit) >= 0 && columns_exact(c, rd, src, unit) &&
		(c->rows == NULL || (except = sift_f1_zone_tests_net(c->rows, rd, src, unit)) != SIFT_F1_ZONE_READ) &&
		(except < 0 || (rd->unit_except != NULL && rd->unit_except(src, unit, except)));
	if (done)
	{
		done = fold_unit(c, rd, src, unit, except);
		if (except >= 0)
			rd->unit_except(src, unit, -1);
	}
	c->u->stats->grans_preagg += done;
	c->u->stats->grans_except_read += !done && c->rows != NULL && sift_f1_zone_tests_keep_except(c->rows, rd, src, unit);
	return done;
}

SiftF1UnitSink *
sift_f1_unnest_cube_begin(UnRun *u, Relation host)
{
	UnCube	   *c;
	uint64		dims;

	if (!u->has_elems || u->x->ndims != 0 || u->espec[0].image != 0 || !fn_ok(u->x->elem.fn) || !sift_agg_elem_cells_ok(u->spec, u->eev, &dims))
		return NULL;
	c = palloc0(sizeof(UnCube));
	*c = (UnCube) {.sink = {.offer = offer,.arg = c},.u = u,.list = u->espec[0].group_leaf,.dims = dims};
	if (u->x->heap_where != NIL && (c->rows = sift_f1_zone_tests(host, sift_f1_reader_of(u->spec->is_table)->layout(host), u->x->heap_where)) == NULL)
		return NULL;
	c->meas = palloc(u->spec->naggs * sizeof(int));
	c->acc = palloc(SIFT_VEC_LEN * u->spec->naggs * sizeof(AggAcc));
	for (int e = 0; e < u->nel; e++)
		c->ev[e] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),.dense = true,.type = u->st[0].etype[e]};
	c->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 unnest rollup");
	return &c->sink;
}
