#include "postgres.h"

#include "access/stratnum.h"
#include "access/relation.h"
#include "nodes/nodeFuncs.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/cost/card_est.h"
#include "agg/qual/bqual.h"
#include "agg/qual/time_bounds.h"
#include "col/am.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/pred/pred.h"

static int
range_operator(Oid fn)
{
	switch (fn)
	{
		case F_RANGE_OVERLAPS:
			return SIFT_COLW_R_OVERLAPS;
		case F_RANGE_CONTAINS_ELEM:
			return SIFT_COLW_R_ELEM;
		case F_RANGE_CONTAINS:
			return SIFT_COLW_R_CONTAINS;
		case F_RANGE_CONTAINED_BY:
			return SIFT_COLW_R_CONTAINED;
		default:
			return 0;
	}
}

static const SiftColDef *
range_column(const SiftAggInput *in, const SiftColSchema *schema, const int *first, const Node *n)
{
	const Var  *v = (const Var *) n;

	if (!IsA(n, Var) || v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0 ||
		(v->vartype != DATERANGEOID && v->vartype != TSRANGEOID && v->vartype != TSTZRANGEOID))
		return NULL;
	for (int a = 0; a < in->nkeys; a++)
		if ((in->is_table ? a + 1 : in->keys[a]) == v->varattno && first[a + 1] >= 0)
		{
			const SiftColDef *d = &schema->cols[first[a + 1]];

			return in->is_table || sift_col_def_shape(d) == SIFT_COL_SHAPE_RANGE ? d : NULL;
		}
	return NULL;
}

static bool
bound_test(const SiftColDef *d, bool upper, Oid opno, const Const *c, SiftColPrune *out)
{
	const Oid	family = lookup_type_cache(c->consttype, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
	const int	strategy = get_op_opfamily_strategy(opno, family);
	const int64	v = c->consttype == DATEOID ? DatumGetDateADT(c->constvalue) : DatumGetInt64(c->constvalue);
	SiftColPred *p;
	SiftColValue *values;
	int64		lo,
				hi;
	int			lane = d->id + (upper ? 2 : 1);

	if (v <= -(INT64CONST(1) << 62) || v >= (INT64CONST(1) << 62) ||
		strategy < BTLessStrategyNumber || strategy > BTGreaterStrategyNumber)
		return false;
	lo = 2 * v - upper;
	hi = 2 * v + !upper;
	values = palloc0_array(SiftColValue, 2);
	p = palloc_array(SiftColPred, 2);
	values[0].v.i = strategy == BTGreaterStrategyNumber ? hi : strategy >= BTEqualStrategyNumber ? lo : PG_INT64_MIN + 1;
	values[1].v.i = strategy == BTLessStrategyNumber ? lo : strategy <= BTEqualStrategyNumber ? hi : PG_INT64_MAX;
	p[0] = (SiftColPred) {.col = lane,.op = strategy == BTGreaterStrategyNumber ? SIFT_COLOP_GT : SIFT_COLOP_GE,.nvals = 1,.vals = &values[0]};
	p[1] = (SiftColPred) {.col = lane,.op = strategy == BTLessStrategyNumber ? SIFT_COLOP_LT : SIFT_COLOP_LE,.nvals = 1,.vals = &values[1]};
	*out = (SiftColPrune) {.preds = p,.npreds = 2};
	return true;
}

static bool
operator_test(const SiftAggInput *in, const SiftColSchema *schema, const int *first, const OpExpr *op, SiftColPrune *out)
{
	const Node *arg;
	const Const *c;
	const SiftColDef *d;
	Oid			opno = op->opno;
	int			kind;

	if (list_length(op->args) != 2)
		return false;
	arg = linitial(op->args);
	c = lsecond(op->args);
	if (IsA(arg, Const))
	{
		arg = (Node *) c;
		c = linitial(op->args);
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno) || !IsA(c, Const) || c->constisnull)
		return false;
	if (IsA(arg, FuncExpr))
	{
		const FuncExpr *fn = (const FuncExpr *) arg;

		if ((fn->funcid != F_LOWER_ANYRANGE && fn->funcid != F_UPPER_ANYRANGE) || fn->funcresulttype != c->consttype)
			return false;
		d = range_column(in, schema, first, linitial(fn->args));
		if (d == NULL || !bound_test(d, fn->funcid == F_UPPER_ANYRANGE, opno, c, out))
			return false;
		out->range_head = in->is_table ? d->id + 1 : 0;
		out->range_type = exprType(linitial(fn->args));
		return true;
	}
	d = range_column(in, schema, first, arg);
	if (d == NULL)
		return false;
	kind = range_operator(get_opcode(opno));
	if (kind != 0)
	{
		const SiftColPred *alt[2];
		int			n[2];
		SiftColWTest t;

		sift_col_shape_test(d, exprType(arg), kind, c->constvalue, CurrentMemoryContext, &t);
		if (sift_colw_alts(&t, alt, n) == 1 && n[0] > 0)
		{
			*out = (SiftColPrune) {.preds = alt[0],.npreds = n[0],.range_head = in->is_table ? d->id + 1 : 0,.range_type = exprType(arg)};
			return true;
		}
	}
	return false;
}

bool
sift_f2_agg_range_test(const SiftAggInput *in, const SiftColSchema *schema, const int *first, const Node *q, SiftColPrune *out)
{
	if (IsA(q, OpExpr))
		return operator_test(in, schema, first, (const OpExpr *) q, out);
	if (is_orclause(q) || is_andclause(q))
	{
		const List *args = ((const BoolExpr *) q)->args;
		SiftColPrune *kids = palloc_array(SiftColPrune, list_length(args));
		const bool	any = is_orclause(q);
		int			n = 0;

		foreach_ptr(Node, arg, args)
			if (sift_f2_agg_range_test(in, schema, first, arg, &kids[n]))
				n++;
			else if (any)
				return false;
		if (n > 0)
		{
			*out = (SiftColPrune) {.any = any,.kids = kids,.nkids = n};
			return true;
		}
	}
	return false;
}

static bool
sample_admits(const SiftCardStatsView *view, const SiftColSchema *schema, const SiftColPrune *test, uint32 g)
{
	for (int k = 0; k < test->npreds; k++)
	{
		const SiftColPred *p = &test->preds[k];
		const SiftColDef *d = &schema->cols[p->col];
		const SiftCardZone z = sift_card_zone(view, p->col, g);
		const SiftCardZone head = sift_card_zone(view, p->col - d->lane, g);
		const SiftZone zone = {.min = z.min,.max = z.max,.nnull = z.nnull};

		if (z.nnull <= head.nnull && sift_f2_zone_verdict(d, p, &zone, view->sample[g].nrows, false, NULL) == Z_NONE)
			return false;
	}
	for (int k = 0; k < test->nkids; k++)
		if (sample_admits(view, schema, &test->kids[k], g) == test->any)
			return test->any;
	return !test->any;
}

double
sift_f2_agg_range_prune(Oid indexoid, const List *quals)
{
	Relation rel = relation_open(indexoid, AccessShareLock);
	const SiftColRel *cr = sift_col_plan_rel(rel);
	SiftAggInput in;
	SiftColPrune tests[SIFT_AGG_MAX_SETS];
	int			n = 0;
	double		share = 1.0;

	sift_agg_input_init_rel(&in, rel);
	foreach_ptr(Node, q, quals)
		if (n < lengthof(tests) && sift_f2_agg_range_test(&in, cr->schema, cr->first, q, &tests[n]))
			n++;
	if (n > 0)
	{
		const SiftCardStatsView *v = sift_f2_agg_card_view(indexoid, false);
		uint32		keep = 0;

		if (v != NULL && v->n_sample > 0)
		{
			for (uint32 g = 0; g < v->n_sample; g++)
			{
				int			k = 0;

				while (k < n && sample_admits(v, cr->schema, &tests[k], g))
					k++;
				keep += k == n;
			}
			share = (double) Max(keep, 1) / v->n_sample;
		}
	}
	relation_close(rel, AccessShareLock);
	return share;
}

static int
time_bound_leaf(const SiftAggInput *in, const SiftColSchema *schema, const int *first, int attno)
{
	int			att = 0,
				leaf;
	const SiftColDef *d;

	if (attno <= 0)
		return -1;
	if (in->is_table)
		att = attno <= in->nkeys ? attno : 0;
	else
	{
		for (int i = 0; i < in->nkeys; i++)
			if (in->keys[i] == attno)
			{
				att = i + 1;
				break;
			}
	}
	if (att <= 0)
		return -1;
	leaf = first[att];
	if (leaf < 0 || leaf >= schema->ncols)
		return -1;
	d = &schema->cols[leaf];
	if (d->parent >= 0 || d->lane != 0 || d->store != SIFT_COLS_INT || sift_col_def_is_wide(d) || (d->flags & SIFT_COLD_LOSSY))
		return -1;
	return leaf;
}

void
sift_f2_agg_time_bound_zones(const SiftAggSpec *spec, const SiftAggInput *in, const SiftColSchema *schema,
							 const int *first, ParamListInfo params, SiftColPrune *zones, int *n)
{
	const int	nq = list_length(spec->vqual);
	int			safe_att = 0;
	Oid			safe_type = InvalidOid;
	bool		safe_allow_inf = true;
	int64		safe_lo = 0,
				safe_hi = 0;

	for (int i = 0; i < nq && *n < SIFT_AGG_MAX_SETS; i++)
	{
		const Node *clause = list_nth(spec->vqual, i);
		SiftTimeBound tb;
		int			leaf;
		SiftColPrune zp = {0};

		if (!sift_agg_time_bound_of(clause, SIFT_AGG_BQ_RELID, params, &tb))
		{
			if (i >= spec->vqual_prune_n)
				break;
			continue;
		}
		if (i >= spec->vqual_prune_n)
		{
			if (!tb.may_raise)
				break;
			if (safe_att == 0)
			{
				safe_att = tb.attno;
				safe_type = tb.vartype;
				safe_lo = tb.safe_lo;
				safe_hi = tb.safe_hi;
				safe_allow_inf = tb.safe_allow_inf;
			}
			else if (safe_att != tb.attno || safe_type != tb.vartype)
				break;
			else
			{
				safe_lo = Max(safe_lo, tb.safe_lo);
				safe_hi = Min(safe_hi, tb.safe_hi);
				safe_allow_inf &= tb.safe_allow_inf;
			}
			if (safe_lo > safe_hi)
				break;
		}
		leaf = time_bound_leaf(in, schema, first, tb.attno);
		if (leaf < 0)
			continue;
		if (tb.empty)
		{
			SiftColPred *p = palloc_object(SiftColPred);

			*p = (SiftColPred) {.col = leaf, .op = SIFT_COLOP_IN, .nvals = 0};
			zp.preds = p;
			zp.npreds = 1;
		}
		else if (tb.has_lo || tb.has_hi)
		{
			SiftColPred *preds = palloc(2 * sizeof(SiftColPred));
			SiftColValue *vals = palloc0(2 * sizeof(SiftColValue));
			int			np = 0;

			if (tb.has_lo)
			{
				vals[np].v.i = tb.lo;
				preds[np] = (SiftColPred) {.col = leaf, .op = SIFT_COLOP_GE, .nvals = 1, .vals = &vals[np]};
				np++;
			}
			if (tb.has_hi)
			{
				vals[np].v.i = tb.hi;
				preds[np] = (SiftColPred) {.col = leaf, .op = SIFT_COLOP_LT, .nvals = 1, .vals = &vals[np]};
				np++;
			}
			zp.preds = preds;
			zp.npreds = np;
		}
		else
			continue;
		if (i >= spec->vqual_prune_n || tb.may_raise)
		{
			zp.has_safe_guard = true;
			zp.safe_col = leaf;
			zp.safe_type = i >= spec->vqual_prune_n ? safe_type : tb.vartype;
			zp.safe_allow_inf = i >= spec->vqual_prune_n ? safe_allow_inf : tb.safe_allow_inf;
			zp.safe_lo = i >= spec->vqual_prune_n ? safe_lo : tb.safe_lo;
			zp.safe_hi = i >= spec->vqual_prune_n ? safe_hi : tb.safe_hi;
		}
		zones[(*n)++] = zp;
	}
}
