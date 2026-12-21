/*
 * agg/cost/range_join_periods.c - constant day windows from VALUES/CTE range-dim joins.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_type.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/typcache.h"

#include "agg/cost/derived_preagg.h"
#include "agg/cost/range_join_internal.h"
#include "agg/ext.h"
#include "core/steps.h"

static bool
period_datum_day(Oid type, Datum value, double *day)
{
	if (type == DATEOID)
		*day = (double) DatumGetDateADT(value);
	else if (type == TIMESTAMPOID || type == TIMESTAMPTZOID)
		*day = floor((double) DatumGetTimestamp(value) / (double) USECS_PER_DAY);
	else
		return false;
	return true;
}

static int
op_date_strategy(Oid opno, Oid col_type)
{
	TypeCacheEntry *tc = lookup_type_cache(col_type, TYPECACHE_BTREE_OPFAMILY);

	if (!OidIsValid(tc->btree_opf))
		return 0;
	return get_op_opfamily_strategy(opno, tc->btree_opf);
}

/*
 * Accumulate window_days and cb(lo, hi, ctx) across constant periods from a
 * VALUES/CTE range-dim join (SAGG_J_RANGE_SMALL) on `rel`. Handles both
 * `col <@ rng` / `rng @> col` (daterange) and `(col >= lo AND col <= hi)`
 * column pairs from the same VALUES/CTE relation.
 */
bool
sift_agg_range_join_periods(PlannerInfo *root, RelOptInfo *rel,
							const SiftAggSpec *spec,
							AttrNumber *att_out,
							double (*cb)(double lo, double hi, void *ctx),
							void *ctx,
							double *window_days_out,
							double *cb_sum_out)
{
	double		window_days = 0.0;
	double		cb_sum = 0.0;
	AttrNumber	found_att = InvalidAttrNumber;

	if (root == NULL || rel == NULL || spec == NULL || spec->ext == NULL)
		return false;
	for (int d = 0; d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];
		const Var  *lo_var = NULL,
				   *hi_var = NULL;
		AttrNumber	pair_att = InvalidAttrNumber;
		bool		lo_strict = false,
					hi_strict = false;

		if (xd->mode != SAGG_J_RANGE_SMALL || xd->fsrc[0] != SAGG_SRC_ATTR || xd->kx[0] != 0)
			continue;
		SIFT_LINEAR_WALK(ji_w, list_length(rel->joininfo));
		foreach_node(RestrictInfo, rinfo, rel->joininfo)
		{
			SIFT_WALK_STEP(ji_w);
			const OpExpr *op = (const OpExpr *) rinfo->clause;
			const Var  *col,
					   *other;
			List	   *ranges = NIL;
			int			strat;

			if (!IsA(rinfo->clause, OpExpr) || list_length(op->args) != 2)
				continue;
			if (sift_agg_range_join_clause_vars((const Node *) rinfo->clause, rel->relid, &col, &other))
			{
				if (!sift_agg_range_join_dim_range_consts(root, other, &ranges))
					continue;
				SIFT_LINEAR_WALK(rng_w, list_length(ranges));
				foreach_ptr(Const, c, ranges)
				{
					SIFT_WALK_STEP(rng_w);
					TypeCacheEntry *rt = lookup_type_cache(c->consttype, TYPECACHE_RANGE_INFO);
					RangeBound	lower,
								upper;
					bool		empty = false;
					double		lo,
								hi;

					if (c->constisnull || rt->rngelemtype == NULL)
						continue;
					range_deserialize(rt, DatumGetRangeTypeP(c->constvalue), &lower, &upper, &empty);
					if (empty || lower.infinite || upper.infinite)
						continue;
					if (!period_datum_day(rt->rngelemtype->type_id, lower.val, &lo) ||
						!period_datum_day(rt->rngelemtype->type_id, upper.val, &hi))
						continue;
					if (!lower.inclusive)
						lo += 1.0;
					if (!upper.inclusive)
						hi -= 1.0;
					if (hi < lo)
						continue;
					window_days += hi - lo + 1.0;
					cb_sum += cb(lo, hi, ctx);
					found_att = col->varattno;
				}
				continue;
			}
			col = sift_agg_range_join_strip_var((const Node *) linitial(op->args));
			other = sift_agg_range_join_strip_var((const Node *) lsecond(op->args));
			if (col == NULL || other == NULL || col->varno != rel->relid || other->varno == rel->relid || other->varattno <= 0)
				continue;
			strat = op_date_strategy(op->opno, exprType((Node *) col));
			if (strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
			{
				lo_var = other;
				lo_strict = (strat == BTGreaterStrategyNumber);
				pair_att = col->varattno;
			}
			else if (strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
			{
				hi_var = other;
				hi_strict = (strat == BTLessStrategyNumber);
				pair_att = col->varattno;
			}
		}
		if (lo_var != NULL && hi_var != NULL && lo_var->varno == hi_var->varno &&
			lo_var->varno > 0 && lo_var->varno < (Index) root->simple_rel_array_size)
		{
			RangeTblEntry *rte = planner_rt_fetch(lo_var->varno, root);
			List	   *los = NIL,
					   *his = NIL;

			if (sift_agg_range_join_list_vals(root, rte, lo_var->varattno, false, &los) &&
				sift_agg_range_join_list_vals(root, rte, hi_var->varattno, false, &his) &&
				list_length(los) > 0 && list_length(los) == list_length(his))
			{
				ListCell   *lc,
						   *hc;

				forboth(lc, los, hc, his)
				{
					const Const *cl = (const Const *) lfirst(lc);
					const Const *ch = (const Const *) lfirst(hc);
					double		lo,
								hi;

					if (!period_datum_day(cl->consttype, cl->constvalue, &lo) ||
						!period_datum_day(ch->consttype, ch->constvalue, &hi))
						continue;
					if (lo_strict)
						lo += 1.0;
					if (hi_strict)
						hi -= 1.0;
					if (hi < lo)
						continue;
					window_days += hi - lo + 1.0;
					cb_sum += cb(lo, hi, ctx);
					found_att = pair_att;
				}
			}
		}
	}
	if (window_days <= 0.0 || !AttributeNumberIsValid(found_att))
		return false;
	*att_out = found_att;
	*window_days_out = window_days;
	*cb_sum_out = cb_sum;
	return true;
}
