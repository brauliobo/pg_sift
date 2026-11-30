/*
 * col/f1/pagg.c - the pre-aggregates of a unit through the column source (col/f1/pagg.h, docs/COL-PREAGG.md).
 */
#include "postgres.h"

#include <math.h>

#include "access/table.h"
#include "fmgr.h"
#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/tuplestore.h"

#include "col/f1/am.h"
#include "col/f1/ktab.h"
#include "col/f1/pagg.h"
#include "core/cmp.h"
#include "core/damage.h"
#include "core/host.h"

PG_FUNCTION_INFO_V1(sift_col_unit_aggs_sql);
PG_FUNCTION_INFO_V1(sift_col_unit_hists_sql);

static bool
sift_col_unit_preagg_ok(const SiftColUnit *unit)
{
	SiftColSegment *seg;
	uint32		u;

	return sift_col_unit_stored(unit, &seg, &u) && (sift_col_unit_exact(unit) || sift_col_unit_dead_on(unit));
}

/* the leaf's counts and sums net of the dead rows; min and max only bound what is left */
static bool
agg_dead(const SiftColUnit *unit, int col, SiftCAgg *a)
{
	SiftCLeafAgg la;
	uint32		ndead,
				nnull;

	if (sift_col_unit_dead_bounds(unit))
		return true;
	if (!sift_col_unit_dead_leaf(unit, col, &ndead, &nnull, &la) || ndead > a->nvals || nnull > a->nnull)
		return false;
	a->nvals -= ndead;
	a->nnull -= nnull;
	a->sum -= la.sum;
	if (la.flags & SIFT_CAGG_SUMSQ_OVF)
		a->flags |= SIFT_CAGG_SUMSQ_OVF;
	else
		a->sumsq -= la.sumsq;
	a->flags |= SIFT_CAGG_LOOSE;
	return true;
}

bool
sift_col_unit_agg(const SiftColUnit *unit, int col, SiftCAgg *a)
{
	SiftColSegment *seg;
	uint32		u;

	if (sift_col_unit_super(unit, &seg, &u))
		return sift_cseg_super_agg(seg, col, u, a);
	if (unit->except >= 0 || !sift_col_unit_preagg_ok(unit))
		return false;
	sift_col_unit_stored(unit, &seg, &u);
	if (sift_col_unit_net(unit))
		return sift_cseg_net_agg(seg, col, u, a);
	sift_cseg_agg(seg, col, u, a);
	if (a->zflags & SIFT_COLZ_OVERFLOW)
		return false;
	return !sift_col_unit_dead_on(unit) || agg_dead(unit, col, a);
}

bool
sift_col_unit_presence(const SiftColUnit *unit, int col, SiftCPresence *p)
{
	SiftColSegment *seg;
	uint32		u;
	SiftCAgg	a;

	if (sift_col_unit_super(unit, &seg, &u) || unit->except >= 0 || sift_col_unit_dead_on(unit) || !sift_col_unit_agg(unit, col, &a) || !sift_col_unit_stored(unit, &seg, &u))
		return false;
	return sift_cseg_presence(seg, col, u, p);
}

bool
sift_col_unit_hll(const SiftColUnit *unit, int col, const uint8 **blob)
{
	SiftColSegment *seg;
	uint32		u,
				len;

	if (sift_col_unit_dead_on(unit) || sift_col_unit_super(unit, &seg, &u) || !sift_col_unit_preagg_ok(unit))
		return false;
	sift_col_unit_stored(unit, &seg, &u);
	return (*blob = sift_cseg_hll(seg, col, u, &len)) != NULL;
}

static void
corrupt_cube(SiftColSegment *seg, uint32 u)
{
	SIFT_DAMAGE_INDEX(seg->index, errmsg("sift index \"%s\" segment %llu: the cube of unit %u does not decode", RelationGetRelationName(seg->index),
					(unsigned long long) seg->entry.gen, u));
}

/* ---------- exceptions (docs/COL-PREAGG.md 11) ---------- */

/* The exception leaf and cube bytes of unit u; NULL when it has none */
static const uint8 *
x_cube(SiftColSegment *seg, uint32 u, int *leaf, uint32 *len)
{
	uint32		n,
				i = 0;
	const uint8 *b;
	uint64		v = 0;
	int			shift = 0;

	if (seg->entry.format < SIFT_COL_FORMAT_EXCEPT || (b = sift_cseg_xcube(seg, u, &n)) == NULL)
		return NULL;
	do
	{
		if (i >= n || shift > 28)
			corrupt_cube(seg, u);
		v |= (uint64) (b[i] & 0x7f) << shift;
		shift += 7;
	} while (b[i++] & 0x80);
	if (v >= (uint64) seg->schema->ncols)
		corrupt_cube(seg, u);
	*leaf = (int) v;
	*len = n - i;
	return b + i;
}

bool
sift_col_unit_keeps_except(const SiftColUnit *unit, int leaf)
{
	SiftColSegment *seg;
	uint32		u,
				len;
	int			xl;

	return sift_col_unit_stored(unit, &seg, &u) && x_cube(seg, u, &xl, &len) != NULL && xl == leaf;
}

bool
sift_col_unit_except(SiftColUnit *unit, int leaf)
{
	unit->except = -1;
	if (leaf < 0)
		return true;
	if (!sift_col_unit_preagg_ok(unit) || !sift_col_unit_keeps_except(unit, leaf))
		return false;
	unit->except = leaf;
	return true;
}

/*
 * total - e for a float sum, when the cancellation costs at most 6 bits: the sums of a unit are in row order and the exceptions' are added on their own, so a
 * result far below the total (or a non-finite one) would carry the rounding of the total, not of the rows that remain
 */
static bool
float_net(double total, double e, uint32 left, double *out)
{
	double		d;

	if (left == 0)
	{
		*out = 0;
		return true;
	}
	if (!isfinite(total) || !isfinite(e))
		return false;
	d = total - e;
	if (d == 0 || fabs(d) * 64 < fabs(total))
		return false;
	*out = d;
	return true;
}

/*
 * h minus the groups of x (the rows where the exception leaf is not NULL), found by key; min and max are gone, and so is a measure x lacks or whose float sum would
 * cancel (a query that reads it scans the unit, the others do not mind). false: x has a group h lacks
 */
static bool
hist_subtract(SiftCHistDim *h, const SiftCHistDim *x)
{
	int			slot[SIFT_PAGG_MAX_MEAS];
	bool		bad[SIFT_PAGG_MAX_MEAS] = {false};
	uint32		nk = h->ngroups - h->has_null,
				xk = x->ngroups - x->has_null,
				g = 0;

	for (int m = 0; m < h->nmeas; m++)
		bad[m] = true;
	for (int m = 0; m < x->nmeas; m++)
	{
		slot[m] = 0;
		while (slot[m] < h->nmeas && h->meas[slot[m]] != x->meas[m])
			slot[m]++;
		if (slot[m] == h->nmeas)
			return false;
		bad[slot[m]] = false;
	}
	for (uint32 i = 0; i < x->ngroups; i++)
	{
		uint32		at;

		if (i < xk)
		{
			while (g < nk && h->key[g] < x->key[i])
				g++;
			if (g >= nk || h->key[g] != x->key[i])
				return false;
			at = g;
		}
		else if (h->has_null)
			at = h->ngroups - 1;
		else
			return false;
		if (x->count[i] > h->count[at])
			return false;
		h->count[at] -= x->count[i];
		for (int m = 0; m < x->nmeas; m++)
		{
			int			hm = slot[m];

			if (bad[hm])
				continue;
			if (x->nn[m][i] > h->nn[hm][at])
				return false;
			h->nn[hm][at] -= x->nn[m][i];
			if (h->sum[hm] && x->sum[m])
				h->sum[hm][at] -= x->sum[m][i];
			else if (h->sumf[hm] && x->sumf[m])
				bad[hm] = !float_net(h->sumf[hm][at], x->sumf[m][i], h->nn[hm][at], &h->sumf[hm][at]);
			else
				bad[hm] = true;
		}
	}
	h->minmax = false;
	sift_col_drop_measures(&h->nmeas, h->meas, bad, h->nn, h->sum, h->sumf, h->min, h->max, NULL, NULL);
	return true;
}

/* The exceptions' rollup of list in unit u, all dims and measures; false: the unit has none of that list */
static bool
x_rollup(SiftColSegment *seg, uint32 u, int list, MemoryContext mcxt, SiftCRollup *x)
{
	uint32		elen,
				len;
	const uint8 *e = sift_cseg_xecube(seg, u, &elen),
			   *blob;

	if (e == NULL)
		return false;
	blob = sift_cpagg_elem_cube(seg->schema, e, elen, list, &len);
	if (len == UINT32_MAX)
		corrupt_cube(seg, u);
	if (blob == NULL)
		return false;
	if (!sift_cpagg_rollup_decode(seg->schema, blob, len, mcxt, x))
		corrupt_cube(seg, u);
	return true;
}

/* The order of tuple t of r against tuple i of x, which have the same dims: the dims first to last, a NULL after the values (col/f1/preagg/rollup.c) */
static int
tuple_cmp(const SiftCRollup *r, uint32 t, const SiftCRollup *x, uint32 i)
{
	for (int k = 0; k < r->ndims; k++)
	{
		const bool	rn = r->isnull[k] && r->isnull[k][t],
					xn = x->isnull[k] && x->isnull[k][i];

		if (rn != xn)
			return rn ? 1 : -1;
		if (!rn && r->key[k][t] != x->key[k][i])
			return r->key[k][t] < x->key[k][i] ? -1 : 1;
	}
	return 0;
}

/* The slot in x of measure leaf, -1: x lacks it */
static int
meas_slot(const SiftCRollup *x, int leaf)
{
	for (int m = 0; m < x->nmeas; m++)
		if (x->meas[m] == leaf)
			return m;
	return -1;
}

/*
 * r minus the tuples of x (the elements of the rows where the exception leaf is not NULL), found by their dims: min and max are gone, and so is a measure x lacks or whose float sum
 * would cancel. false: x has other dims, or a tuple r lacks
 */
static bool
rollup_subtract(SiftCRollup *r, const SiftCRollup *x)
{
	int			slot[SIFT_PAGG_MAX_MEAS];
	bool		bad[SIFT_PAGG_MAX_MEAS];

	if (x->ndims != r->ndims || memcmp(x->dim, r->dim, r->ndims * sizeof(int16)) != 0)
		return false;
	for (int m = 0; m < r->nmeas; m++)
		bad[m] = (slot[m] = meas_slot(x, r->meas[m])) < 0;
	for (uint32 i = 0; i < x->ntuples; i++)
	{
		uint32		lo = 0,
					hi = r->ntuples;

		SIFT_BISECT(uint32, mid, lo, hi, tuple_cmp(r, mid, x, i) < 0);
		if (lo >= r->ntuples || tuple_cmp(r, lo, x, i) != 0 || x->count[i] > r->count[lo])
			return false;
		r->count[lo] -= x->count[i];
		for (int m = 0; m < r->nmeas; m++)
		{
			const int	xm = slot[m];

			if (bad[m])
				continue;
			if (x->nn[xm][i] > r->nn[m][lo])
				return false;
			r->nn[m][lo] -= x->nn[xm][i];
			if (r->sum[m] && x->sum[xm])
				r->sum[m][lo] -= x->sum[xm][i];
			else if (r->sumf[m] && x->sumf[xm])
				bad[m] = !float_net(r->sumf[m][lo], x->sumf[xm][i], r->nn[m][lo], &r->sumf[m][lo]);
			else
				bad[m] = true;
		}
	}
	sift_col_drop_measures(&r->nmeas, r->meas, bad, r->nn, r->sum, r->sumf, r->min, r->max, r->minf, r->maxf);
	return true;
}

/* The histogram of dim without the rows of the unit's exceptions */
static bool
hist_except(SiftColSegment *seg, uint32 u, int dim, MemoryContext mcxt, const SiftCRollupNeed *need, SiftCHistDim *h)
{
	SiftCHistDim x;
	SiftCRollup r;
	int			xl,
				found;
	uint32		len;
	const uint8 *blob;

	if (dim >= SIFT_PAGG_CAL || seg->schema->cols[dim].parent < 0)
	{
		if ((blob = x_cube(seg, u, &xl, &len)) == NULL || len == 0)
			return false;
		if ((found = sift_cpagg_decode_dim(seg->schema, blob, len, mcxt, dim, need, &x)) < 0)
			corrupt_cube(seg, u);
		return found > 0 && hist_subtract(h, &x);
	}
	return x_rollup(seg, u, seg->schema->cols[dim].parent, mcxt, &r) && sift_cpagg_rollup_dim(seg->schema, &r, dim, mcxt, &x) && hist_subtract(h, &x);
}

/* The cube of the unit, or the rollup of the list of dim (net: the unit's pre-aggregates net of its dead rows, col/f1/seg/net.c) */
static const uint8 *
unit_cube(SiftColSegment *seg, uint32 u, bool net, int dim, uint32 *len)
{
	int			list = dim >= SIFT_PAGG_CAL ? -1 : seg->schema->cols[dim].parent;

	if (!net)
		return dim >= SIFT_PAGG_CAL ? sift_cseg_cube(seg, u, len) : sift_cseg_dim_cube(seg, u, dim, len);
	return list < 0 ? sift_cseg_net_blob(seg, u, 0, len) : sift_cseg_net_rollup(seg, u, list, len);
}

/* The histogram of dim of a stored unit: from the cube (SIFT_PAGG_CAL + a leaf: the calendar cells of a date or timestamp leaf), or the rollup of its list added up by dim. false: the unit has none */
static bool
seg_hist(SiftColSegment *seg, uint32 u, bool net, int dim, MemoryContext mcxt, const SiftCRollupNeed *need, SiftCHistDim *out)
{
	uint32		len;
	const uint8 *blob = unit_cube(seg, u, net, dim, &len);
	SiftCRollup r;
	int			found;

	if (blob == NULL)
		return false;
	if (dim >= SIFT_PAGG_CAL || seg->schema->cols[dim].parent < 0)
	{
		if ((found = sift_cpagg_decode_dim(seg->schema, blob, len, mcxt, dim, need, out)) < 0)
			corrupt_cube(seg, u);
		return found > 0;
	}
	if (!sift_cpagg_rollup_decode(seg->schema, blob, len, mcxt, &r))
		corrupt_cube(seg, u);
	return sift_cpagg_rollup_dim(seg->schema, &r, dim, mcxt, out);
}

/* The histogram of dim of a group of units: from its merged cube (the dims of lists and the calendar cells are not merged) */
static bool
super_hist(SiftColSegment *seg, uint32 k, int dim, MemoryContext mcxt, const SiftCRollupNeed *need, SiftCHistDim *out)
{
	uint32		len;
	const uint8 *blob;
	int			found;

	if (dim >= SIFT_PAGG_CAL || seg->schema->cols[dim].parent >= 0 || (blob = sift_cseg_super_cube(seg, k, &len)) == NULL)
		return false;
	if ((found = sift_cpagg_decode_dim(seg->schema, blob, len, mcxt, dim, need, out)) < 0)
		corrupt_cube(seg, k);
	if (found == 0 && (blob = sift_cseg_super_extra(seg, k, &len)) != NULL && (found = sift_cpagg_decode_dim(seg->schema, blob, len, mcxt, dim, need, out)) < 0)
		corrupt_cube(seg, k);
	return found > 0;
}

/* The histogram of dim of a stored unit, or of a group of units */
static bool
unit_hist(const SiftColUnit *unit, int dim, MemoryContext mcxt, const SiftCRollupNeed *need, SiftCHistDim *out, SiftColSegment **seg)
{
	uint32		u;

	if (sift_col_unit_super(unit, seg, &u))
		return super_hist(*seg, u, dim, mcxt, need, out);
	if (!sift_col_unit_preagg_ok(unit))
		return false;
	sift_col_unit_stored(unit, seg, &u);
	return seg_hist(*seg, u, sift_col_unit_net(unit), dim, mcxt, need, out) && (unit->except < 0 || hist_except(*seg, u, dim, mcxt, need, out)) &&
		(!sift_col_unit_dead_on(unit) || sift_col_unit_dead_hist(unit, out));
}

bool
sift_col_unit_hist(const SiftColUnit *unit, int dim, MemoryContext mcxt, const SiftCRollupNeed *need, SiftCHistDim *out, SiftColDict *dict)
{
	SiftColSegment *seg;

	if (!unit_hist(unit, dim, mcxt, need, out, &seg))
		return false;
	if (dict && dim < SIFT_PAGG_CAL && seg->schema->cols[dim].store == SIFT_COLS_STR)
		sift_cdict_view(sift_cseg_dict(seg, dim), seg->entry.gen << 8 | dim, dict);
	return true;
}

bool
sift_col_unit_rollup(const SiftColUnit *unit, int list, MemoryContext mcxt, const SiftCRollupNeed *need, SiftCRollup *r, SiftColDict *dict)
{
	SiftColSegment *seg;
	uint32		u,
				len;
	const uint8 *blob;
	uint64		rows = 0;
	SiftCRollup x;

	if (sift_col_unit_super(unit, &seg, &u) || !sift_col_unit_preagg_ok(unit))
		return false;
	sift_col_unit_stored(unit, &seg, &u);
	if ((blob = sift_col_unit_net(unit) ? sift_cseg_net_rollup(seg, u, list, &len) : sift_cseg_rollup(seg, u, list, &len)) == NULL)
		return false;
	if (!sift_cpagg_rollup_decode_need(seg->schema, blob, len, mcxt, sift_col_unit_dead_on(unit) || unit->except >= 0 ? NULL : need, r) || r->list != list)
		corrupt_cube(seg, u);
	for (uint32 t = 0; t < r->ntuples; t++)
		rows += r->count[t];
	if (list < 0 && rows != unit->nrows - sift_col_unit_net_dead(unit))
		corrupt_cube(seg, u);
	if (unit->except >= 0 && !(x_rollup(seg, u, list, mcxt, &x) && rollup_subtract(r, &x)))
		return false;
	if (sift_col_unit_dead_on(unit) && !sift_col_unit_dead_rollup(unit, r))
		return false;
	for (int j = 0; j < r->ndims; j++)
		if (seg->schema->cols[r->dim[j]].store == SIFT_COLS_STR)
			sift_cdict_view(sift_cseg_dict(seg, r->dim[j]), seg->entry.gen << 8 | r->dim[j], &dict[j]);
		else
			dict[j] = (SiftColDict) {0};
	return true;
}

void
sift_col_pagg_spec(Relation index, SiftCPaggSpec *spec)
{
	*spec = sift_col_rel(index)->f1->pagg;
	sift_ktab_spec(sift_col_rel(index)->schema, spec);
}

/* The leaf with this attribute name or shredder path; a list of scalars or a map and its element leaf share a path: scalar takes the element leaf */
static int
find_leaf(Relation index, const char *name, bool scalar)
{
	const SiftColSchema *sc = sift_col_rel(index)->schema;
	TupleDesc	desc = RelationGetDescr(index);

	for (int c = 0; c < sc->ncols; c++)
		if ((!scalar || sc->cols[c].kind == SIFT_COLK_SCALAR) &&
			strcmp(sc->cols[c].path[0] ? sc->cols[c].path : NameStr(TupleDescAttr(desc, sc->cols[c].attno - 1)->attname), name) == 0)
			return c;
	ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("index \"%s\" has no leaf \"%s\"", RelationGetRelationName(index), name)));
	return -1;
}

/* A 128-bit integer scaled by 10^scale as a numeric */
/* The text of a key-domain value of a non-text leaf, as its SQL type prints it */
static Datum
key_text(Relation index, const SiftColDef *def, int64 key)
{
	Oid			typid = sift_col_def_typid(RelationGetDescr(index), def),
				outfn;
	bool		isvar;
	Datum		d;

	if (def->lane > 0 || def->lanes > 1)	/* a lane of a wide value is a plain integer */
		return CStringGetTextDatum(psprintf(INT64_FORMAT, key));
	switch (def->store == SIFT_COLS_INT ? def->type : def->store == SIFT_COLS_F4 ? SIFT_COLT_FLOAT4 : SIFT_COLT_FLOAT8)
	{
		case SIFT_COLT_BOOL:
			d = BoolGetDatum(key != 0);
			break;
		case SIFT_COLT_INT2:
			d = Int16GetDatum((int16) key);
			break;
		case SIFT_COLT_INT4:
			d = Int32GetDatum((int32) key);
			break;
		case SIFT_COLT_DATE:
			d = DateADTGetDatum((DateADT) key);
			break;
		case SIFT_COLT_NUMERIC:
			d = sift_col_key_numeric(def->scale, key);
			break;
		case SIFT_COLT_FLOAT4:
			d = Float4GetDatum((float4) sift_col_f8_from_key(key));
			break;
		case SIFT_COLT_FLOAT8:
			d = Float8GetDatum(sift_col_f8_from_key(key));
			break;
		default:
			d = Int64GetDatum(key);
	}
	getTypeOutputInfo(typid, &outfn, &isvar);
	return CStringGetTextDatum(OidOutputFunctionCall(outfn, d));
}

static bool
is_float(const SiftColDef *def)
{
	return def->store == SIFT_COLS_F4 || def->store == SIFT_COLS_F8;
}

typedef struct PaggScan
{
	Relation	index;
	Relation	heap;
	SiftColSource *src;
} PaggScan;

/* false for a Format 2.0 index, which has no units: the caller returns no rows */
static bool
pagg_open(PaggScan *ps, Oid indexoid)
{
	ps->index = sift_col_open_index(indexoid, AccessShareLock);
	ps->heap = table_open(ps->index->rd_index->indrelid, AccessShareLock);
	if (sift_col_format_major(ps->index) == SIFT_FORMAT2_MAJOR)
	{
		sift_col_check_access(ps->heap, 0);
		table_close(ps->heap, AccessShareLock);
		index_close(ps->index, AccessShareLock);
		return false;
	}
	ps->src = sift_col_open(ps->heap, ps->index, GetActiveSnapshot(), CurrentMemoryContext, 0, NULL, NULL);
	sift_col_begin(ps->src, NULL, 0, 0, PG_UINT32_MAX);
	return true;
}

static void
pagg_close(PaggScan *ps)
{
	sift_col_close(ps->src);
	table_close(ps->heap, AccessShareLock);
	index_close(ps->index, AccessShareLock);
}

/* One row per stored unit: the aggregate of the leaf and whether the unit may answer from it (the visibility rule) */
Datum
sift_col_unit_aggs_sql(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	PaggScan	ps;
	int			leaf;
	SiftColUnit unit;

	SIFT_ARG_REQUIRED(0, "sift.col_unit_agg", "index");
	SIFT_ARG_REQUIRED(1, "sift.col_unit_agg", "leaf");
	InitMaterializedSRF(fcinfo, 0);
	if (!pagg_open(&ps, PG_GETARG_OID(0)))
		return (Datum) 0;
	leaf = find_leaf(ps.index, text_to_cstring(PG_GETARG_TEXT_PP(1)), false);
	while (sift_col_next(ps.src, &unit))
	{
		SiftColSegment *seg;
		uint32		u;
		const SiftColDef *def = &sift_col_rel(ps.index)->schema->cols[leaf];
		SiftCAgg	a;
		Datum		v[11];
		bool		nulls[11] = {false};
		bool		minmax;

		if (!sift_col_unit_stored(&unit, &seg, &u))
		{
			/* a unit of the write buffer: no pre-aggregates, never exact */
			memset(nulls, true, sizeof(nulls));
			nulls[1] = nulls[2] = nulls[3] = false;
			v[1] = Int32GetDatum(unit.sb);
			v[2] = Int32GetDatum(unit.nrows);
			v[3] = BoolGetDatum(false);
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
			continue;
		}
		sift_cseg_agg(seg, leaf, u, &a);
		minmax = def->store != SIFT_COLS_STR && a.nnull < a.nvals;
		v[0] = Int64GetDatum(seg->entry.gen);
		v[1] = Int32GetDatum(unit.sb);
		v[2] = Int32GetDatum(unit.nrows);
		v[3] = BoolGetDatum(sift_col_unit_preagg_ok(&unit));
		v[4] = Int64GetDatum(a.nvals);
		v[5] = Int64GetDatum(a.nnull);
		nulls[6] = nulls[7] = !minmax;
		if (minmax)
		{
			v[6] = key_text(ps.index, def, a.min);
			v[7] = key_text(ps.index, def, a.max);
		}
		nulls[8] = nulls[9] = !a.has_sums;
		if (a.has_sums)
		{
			int			scale = def->lane > 0 || def->lanes > 1 ? 0 : def->scale;

			v[8] = sift_col_w128_numeric(a.sum, scale);
			v[9] = sift_col_w128_numeric(a.sumsq, 2 * scale);
			nulls[9] = (a.flags & SIFT_CAGG_SUMSQ_OVF) != 0;
		}
		nulls[10] = !is_float(def);
		v[10] = Float8GetDatum(a.sum_f);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	pagg_close(&ps);
	return (Datum) 0;
}

/* One row per group of the dim's histogram in every stored unit that has one; the measure's count and sum when one is given and stored */
Datum
sift_col_unit_hists_sql(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	PaggScan	ps;
	int			dim,
				meas = -1;
	SiftColUnit unit;

	SIFT_ARG_REQUIRED(0, "sift.col_unit_hist", "index");
	SIFT_ARG_REQUIRED(1, "sift.col_unit_hist", "dim");
	InitMaterializedSRF(fcinfo, 0);
	if (!pagg_open(&ps, PG_GETARG_OID(0)))
		return (Datum) 0;
	dim = find_leaf(ps.index, text_to_cstring(PG_GETARG_TEXT_PP(1)), true);
	if (!PG_ARGISNULL(2))
		meas = find_leaf(ps.index, text_to_cstring(PG_GETARG_TEXT_PP(2)), true);
	while (sift_col_next(ps.src, &unit))
	{
		SiftColSegment *seg;
		uint32		u;
		SiftCHistDim hd;
		const SiftCHistDim *d = &hd;
		const SiftColDef *dd = &sift_col_rel(ps.index)->schema->cols[dim];
		bool		exact;
		int			slot;

		if (!sift_col_unit_stored(&unit, &seg, &u) || !seg_hist(seg, u, false, dim, CurrentMemoryContext, NULL, &hd))
			continue;
		slot = meas >= 0 ? sift_cpagg_meas_slot(d, meas) : -1;
		exact = sift_col_unit_preagg_ok(&unit);
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			Datum		v[8];
			bool		nulls[8] = {false};
			bool		is_null_group = d->has_null && g == d->ngroups - 1;

			v[0] = Int64GetDatum(seg->entry.gen);
			v[1] = Int32GetDatum(unit.sb);
			v[2] = BoolGetDatum(exact);
			nulls[3] = is_null_group;
			if (!is_null_group)
			{
				if (dd->store == SIFT_COLS_STR)
				{
					uint32		slen;
					const char *str = sift_cdict_str(sift_cseg_dict(seg, dim), (uint32) d->key[g], &slen);

					v[3] = PointerGetDatum(cstring_to_text_with_len(str, slen));
				}
				else
					v[3] = key_text(ps.index, dd, d->key[g]);
			}
			v[4] = Int64GetDatum(d->count[g]);
			nulls[5] = nulls[6] = nulls[7] = slot < 0;
			if (slot >= 0)
			{
				const SiftColDef *md = &sift_col_rel(ps.index)->schema->cols[meas];

				v[5] = Int64GetDatum(d->nn[slot][g]);
				nulls[6] = d->sum[slot] == NULL;
				nulls[7] = d->sumf[slot] == NULL;
				if (d->sum[slot])
					v[6] = sift_col_w128_numeric(d->sum[slot][g], md->scale);
				if (d->sumf[slot])
					v[7] = Float8GetDatum(d->sumf[slot][g]);
			}
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
		}
	}
	pagg_close(&ps);
	return (Datum) 0;
}
