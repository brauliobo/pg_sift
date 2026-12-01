/*
 * col/f2/agg/zones.c - the OR quals of the aggregate scan of an index of format major 2 (SiftAggSpec.vqual), and its equalities of a periodic calendar step, as zone tests of its granules
 * (sift_f2_scan_set_zones): a granule that lies outside every range of one holds no row that passes it and is not read. The quals still test every row of the granules that are.
 */
/* check-memory: allow-allocs the zone tests follow the quals and dimensions of one statement */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/pg_exec.h"
#include "agg/qual/bqual.h"
#include "agg/star/run.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/sink/sink.h"
#include "col/f2/store/store.h"

/* a range as the AND of the comparisons of its bounds, on the leaves of the index */
static bool
range_test(const SiftAggInput *in, const int *first, const SiftAggRange *r, SiftColPrune *out)
{
	SiftColPred *preds = palloc(2 * r->nbounds * sizeof(SiftColPred));
	SiftColValue *vals = palloc0(2 * r->nbounds * sizeof(SiftColValue));
	int			n = 0;

	for (int b = 0; b < r->nbounds; b++)
	{
		const SiftAggBound *bd = &r->bound[b];
		const int	leaf = first[in->col[bd->slot].attno];

		if (bd->isnull)
			preds[n++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_ISNULL};
		if (bd->has_lo)
		{
			vals[n].v.i = bd->lo;
			preds[n] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[n]};
			n++;
		}
		if (bd->has_hi)
		{
			vals[n].v.i = bd->hi;
			preds[n] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[n]};
			n++;
		}
	}
	*out = (SiftColPrune) {.preds = preds,.npreds = n};
	return n > 0;
}

/* the index column that holds heap attribute att, -1: none */
static int
index_col(const SiftAggInput *in, AttrNumber att)
{
	for (int i = 0; i < in->nkeys; i++)
		if (in->keys[i] == att)
			return i;
	return -1;
}

/*
 * The ways an equality or a containment test of a network column of the index holds, after *ways, as the tests of the lanes every network has (col/shape.c): of a constant or an OR list of them
 * (ip = x, ip = ANY ('{..}'), ip <<= '192.0.2.0/24'), or of each arm of an OR of such tests; false when q is none. A range is not: a bound that does not fit leaves its lanes NULL
 */
static bool
net_ways(Relation index, const SiftColRel *cr, const SiftAggInput *in, const Node *q, List **ways)
{
	const SiftColDef *def;
	const Var  *v;
	Datum	   *vals;
	Oid			opno;
	int			nvals,
				col,
				shop;

	if (is_orclause(q))
	{
		foreach_ptr(Node, arm, ((const BoolExpr *) q)->args)
			if (!net_ways(index, cr, in, arm, ways))
				return false;
		return true;
	}
	if ((v = sift_col_or_consts(q, &opno, &vals, &nvals)) == NULL || nvals == 0 || (col = index_col(in, v->varattno)) < 0)
		return false;
	def = &cr->schema->cols[cr->first[col + 1]];
	if (sift_col_def_shape(def) != SIFT_COL_SHAPE_INET || (shop = sift_col_shape_op(def, get_op_opfamily_strategy(opno, index->rd_opfamily[col]))) == 0)
		return false;
	for (int i = 0; i < nvals; i++)
	{
		const SiftColPred *alt[2];
		SiftColWTest *t = palloc_object(SiftColWTest);
		int			npred[2];

		sift_col_shape_test(def, v->vartype, shop, vals[i], CurrentMemoryContext, t);
		for (int a = 0, nalt = sift_colw_alts(t, alt, npred); a < nalt; a++)
		{
			SiftColPrune *way = palloc_object(SiftColPrune);

			*way = (SiftColPrune) {.preds = alt[a],.npreds = npred[a]};
			*ways = lappend(*ways, way);
		}
	}
	return true;
}

/* A network test (net_ways) as the OR of its ways: a granule whose lanes hold no row of any is not read */
static bool
net_test(Relation index, const SiftColRel *cr, const SiftAggInput *in, const Node *q, SiftColPrune *out)
{
	List	   *ways = NIL;
	SiftColPrune *kids;

	if (!net_ways(index, cr, in, q, &ways) || ways == NIL)
		return false;
	kids = palloc(list_length(ways) * sizeof(SiftColPrune));
	foreach_ptr(SiftColPrune, w, ways)
		kids[foreach_current_index(w)] = *w;
	*out = (SiftColPrune) {.any = true,.nkids = list_length(ways),.kids = kids};
	return true;
}

static void
star_zone_tests(const SiftAggStarRun *star, const SiftColSchema *schema, const int *first, bool table, SiftColPrune *zones, int *n)
{
	int			att[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	SiftStarPush push[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const int	np = star != NULL ? sift_agg_star_attr_pushes(star, att, xdim, dim, key, push) : 0;

	for (int i = 0; i < np; i++)
	{
		const int	leaf = att[i] > 0 ? first[att[i]] : -1;

		if (leaf < 0 || leaf >= schema->ncols || schema->cols[leaf].store != SIFT_COLS_INT || sift_col_def_is_wide(&schema->cols[leaf]))
			continue;
		if (push[i].empty)
		{
			SiftColPred *p = palloc_object(SiftColPred);

			*p = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = 0};
			zones[(*n)++] = (SiftColPrune) {.preds = p,.npreds = 1};
		}
		else if (push[i].kind == SSP_RANGE_LIST)
		{
			SiftColPrune *kids = palloc(push[i].nranges * sizeof(SiftColPrune));

			for (int j = 0; j < push[i].nranges; j++)
			{
				SiftColPred *preds = palloc(2 * sizeof(SiftColPred));
				SiftColValue *vals = palloc0(2 * sizeof(SiftColValue));

				vals[0].v.i = push[i].ranges[j].lo;
				vals[1].v.i = push[i].ranges[j].hi;
				preds[0] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[0]};
				preds[1] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[1]};
				kids[j] = (SiftColPrune) {.preds = preds,.npreds = 2};
			}
			zones[(*n)++] = (SiftColPrune) {.any = true,.nkids = push[i].nranges,.kids = kids};
		}
		else if (table && push[i].kind == SSP_RANGE)
		{
			SiftColPred *preds = palloc(2 * sizeof(SiftColPred));
			SiftColValue *vals = palloc0(2 * sizeof(SiftColValue));

			vals[0].v.i = push[i].lo;
			vals[1].v.i = push[i].hi;
			preds[0] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[0]};
			preds[1] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[1]};
			zones[(*n)++] = (SiftColPrune) {.preds = preds,.npreds = 2};
		}
	}
}

const SiftColPrune *
sift_f2_agg_zone_tests(const SiftAggSpec *spec, Relation host, const SiftAggStarRun *star, int *n, SiftAggScanStats *stats)
{
	SiftColPrune *zones = palloc((SIFT_AGG_MAX_SETS + SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS) * sizeof(SiftColPrune));
	const bool	table = host->rd_rel->relkind != RELKIND_INDEX;
	const SiftColRel *cr = table ? NULL : sift_col_rel_private(host, CurrentMemoryContext);
	const SiftF2Store *store = table ? sift_f2_store_open(host) : NULL;
	const SiftColSchema *schema = table ? store->schema : cr->schema;
	const int  *first = table ? store->att_first : cr->first;
	EState	   *estate = spec->exec != NULL && spec->exec->ps != NULL ? spec->exec->ps->state : NULL;
	ParamListInfo params = estate != NULL ? estate->es_param_list_info : NULL;
	SiftAggInput in;

	if (table)
		sift_agg_input_init_table(&in, host);
	else
		sift_agg_input_init_rel(&in, host);
	if (estate != NULL)
		sift_agg_input_bind(&in, estate);
	*n = 0;
	foreach_ptr(Node, clause, spec->vqual)
	{
		SiftAggRangeSet set;
		SiftColPrune *kids;
		bool		ok;

		if (*n < SIFT_AGG_MAX_SETS && (sift_f2_agg_range_test(&in, schema, first, clause, &zones[*n]) || (!table && net_test(host, cr, &in, clause, &zones[*n]))))
		{
			(*n)++;
			continue;
		}
		if (*n == SIFT_AGG_MAX_SETS || !sift_agg_ranges_of(CurrentMemoryContext, clause, SIFT_AGG_BQ_RELID, params, &in, &set) || set.nranges == 0)
			continue;
		kids = palloc(set.nranges * sizeof(SiftColPrune));
		ok = true;
		for (int i = 0; i < set.nranges && ok; i++)
			ok = range_test(&in, first, &set.range[i], &kids[i]);
		if (ok)
			zones[(*n)++] = (SiftColPrune) {.any = true,.nkids = set.nranges,.kids = kids};
		stats->src_filters += ok && set.periodic;
	}
	star_zone_tests(star, schema, first, table, zones, n);
	return zones;
}
