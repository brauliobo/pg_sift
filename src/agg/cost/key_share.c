/*
 * agg/cost/key_share.c - what a join leaves of the fact table by the key its index is sorted by first (agg/cost/card.h): the parts keep the rows of a key together, so a scan that tests the keys
 * the dimension passes reads the granules of those keys and no other. The rows of a CTE held to constants are those of its constants; any other dimension passes its rows, each the mean of a key.
 */
#include "postgres.h"

#include "access/sysattr.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"

#include "agg/cost/card.h"
#include "agg/source_rel.h"

PlannerInfo *
sift_agg_cte_root(PlannerInfo *root, RangeTblEntry *rte)
{
	PlannerInfo *owner = root;
	int			ndx = 0;

	for (Index up = rte->ctelevelsup; up > 0 && owner != NULL; up--)
		owner = owner->parent_root;
	if (owner == NULL)
		return NULL;
	foreach_node(CommonTableExpr, cte, owner->parse->cteList)
	{
		if (strcmp(cte->ctename, rte->ctename) == 0)
		{
			int			id = !cte->cterecursive && ndx < list_length(owner->cte_plan_ids) ? list_nth_int(owner->cte_plan_ids, ndx) : 0;

			return id > 0 ? list_nth(root->glob->subroots, id - 1) : NULL;
		}
		ndx++;
	}
	return NULL;
}

static const Var *
plain_var(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n != NULL && IsA(n, Var) && ((const Var *) n)->varlevelsup == 0 ? (const Var *) n : NULL;
}

static bool
same_var(const Node *n, const Var *v)
{
	const Var  *a = plain_var(n);

	return a != NULL && a->varno == v->varno && a->varattno == v->varattno;
}

/* an equality of v with a constant, or with any element of a constant array: the clause, its constants in *keys; NULL for any other */
static Expr *
const_keys_clause(const RestrictInfo *ri, const Var *v, double *keys)
{
	const Node *c = (const Node *) ri->clause;

	if (IsA(c, OpExpr) && list_length(((const OpExpr *) c)->args) == 2 && get_oprrest(((const OpExpr *) c)->opno) == F_EQSEL &&
		same_var(linitial(((const OpExpr *) c)->args), v) && IsA(lsecond(((const OpExpr *) c)->args), Const) && !((const Const *) lsecond(((const OpExpr *) c)->args))->constisnull)
		*keys = 1;
	else if (IsA(c, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) c)->useOr && get_oprrest(((const ScalarArrayOpExpr *) c)->opno) == F_EQSEL &&
			 same_var(linitial(((const ScalarArrayOpExpr *) c)->args), v))
		*keys = sift_agg_const_array_len(lsecond(((const ScalarArrayOpExpr *) c)->args));
	else
		return NULL;
	return *keys > 0 ? ri->clause : NULL;
}

/* the clause that holds column resno of the CTE dim reads to constants, as a clause on fvar, and in *keys its constants; NULL when no clause does */
static Expr *
cte_keys_clause(PlannerInfo *root, RelOptInfo *dim, AttrNumber resno, const Var *fvar, double *keys)
{
	RangeTblEntry *rte = dim->reloptkind == RELOPT_BASEREL ? planner_rt_fetch(dim->relid, root) : NULL;
	PlannerInfo *body = rte != NULL && rte->rtekind == RTE_CTE ? sift_agg_cte_root(root, rte) : NULL;
	const TargetEntry *te = body != NULL && !body->parse->setOperations ? get_tle_by_resno(body->parse->targetList, resno) : NULL;
	const Var  *v = te != NULL ? plain_var((const Node *) te->expr) : NULL;

	if (v == NULL || v->varno >= (Index) body->simple_rel_array_size || body->simple_rel_array[v->varno] == NULL || v->vartype != fvar->vartype)
		return NULL;
	foreach_node(RestrictInfo, ri, body->simple_rel_array[v->varno]->baserestrictinfo)
	{
		Expr	   *clause = const_keys_clause(ri, v, keys);

		if (clause != NULL)
		{
			clause = copyObject(clause);
			linitial(IsA(clause, OpExpr) ? ((OpExpr *) clause)->args : ((ScalarArrayOpExpr *) clause)->args) = copyObjectImpl(fvar);
			return clause;
		}
	}
	return NULL;
}

static double
ndistinct(PlannerInfo *root, const Var *v)
{
	VariableStatData vd;
	bool		isdefault;
	double		nd;

	examine_variable(root, (Node *) v, 0, &vd);
	nd = get_variable_numdistinct(&vd, &isdefault);
	ReleaseVariableStats(vd);
	return nd;
}

static double
subquery_limit(PlannerInfo *root, const RelOptInfo *rel)
{
	const RangeTblEntry *rte;
	const PlannerInfo *sub;
	const Const *c;
	int64		lim;

	if (rel == NULL)
		return -1;
	if (rel->reloptkind == RELOPT_JOINREL)
	{
		double		best = -1;
		int			r = -1;

		while ((r = bms_next_member(rel->relids, r)) >= 0)
		{
			const double sub_lim = subquery_limit(root, root->simple_rel_array[r]);

			if (sub_lim >= 0 && (best < 0 || sub_lim < best))
				best = sub_lim;
		}
		return best;
	}
	if (rel->reloptkind != RELOPT_BASEREL)
		return -1;
	rte = planner_rt_fetch(rel->relid, root);
	sub = rte->rtekind == RTE_SUBQUERY ? rel->subroot :
		rte->rtekind == RTE_CTE ? sift_agg_cte_root(root, unconstify(RangeTblEntry *, rte)) : NULL;
	if (sub == NULL || sub->parse->limitOption != LIMIT_OPTION_COUNT || sub->parse->limitCount == NULL ||
		!IsA(sub->parse->limitCount, Const) || (c = (const Const *) sub->parse->limitCount)->constisnull)
		return -1;
	lim = c->consttype == INT8OID ? DatumGetInt64(c->constvalue) :
		c->consttype == INT4OID ? (int64) DatumGetInt32(c->constvalue) : -1;
	return lim >= 0 ? (double) lim : -1;
}

AttrNumber
sift_agg_base_lead_att(Oid relid, bool is_table, const IndexOptInfo *ix)
{
	return is_table ? sift_agg_table_lead(relid) : sift_agg_lead_heap_att(ix);
}

double
sift_agg_join_key_share(PlannerInfo *root, RelOptInfo *fact, AttrNumber lead, const Var *fvar, RelOptInfo *dim, const Var *dvar, double *keys)
{
	Expr	   *clause;
	double		lim;

	*keys = 0;
	if (lead == 0 || fvar->varattno != lead)
		return 1.0;
	if ((clause = cte_keys_clause(root, dim, dvar->varattno, fvar, keys)) != NULL)
		return clause_selectivity(root, (Node *) clause, fact->relid, JOIN_INNER, NULL);
	*keys = Max(dim->rows, 1.0) * sift_agg_lookup_keys_guess(root, fact, fvar->varattno, dim);
	if ((lim = subquery_limit(root, dim)) >= 0)
		*keys = Min(*keys, Max(lim, 1.0));
	return Min(*keys / Max(ndistinct(root, fvar), 1.0), 1.0);
}

static List *
off_key_quals(RelOptInfo *rel, AttrNumber lead)
{
	List	   *rest = NIL;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		Bitmapset  *atts = NULL;

		pull_varattnos((Node *) ri->clause, rel->relid, &atts);
		if (lead == 0 || !bms_is_member(lead - FirstLowInvalidHeapAttributeNumber, atts))
			rest = lappend(rest, ri);
	}
	return rest;
}

double
sift_agg_off_key_sel(PlannerInfo *root, RelOptInfo *rel, AttrNumber lead, double cap)
{
	return Min(clauselist_selectivity(root, off_key_quals(rel, lead), rel->relid, JOIN_INNER, NULL), cap);
}

double
sift_agg_off_key_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, double cap, double *sel)
{
	List	   *rest = off_key_quals(rel, sift_agg_lead_heap_att(ix));

	*sel = Min(clauselist_selectivity(root, rest, rel->relid, JOIN_INNER, NULL), cap);
	return Min(sift_agg_index_prune(root, rel, ix, rest), cap);
}

#include "agg/engine.h"
#include "agg/vexpr.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_statistic_ext_d.h"

/* the integer a Const stands for in the order of its leaf: int2, int4, int8, date, timestamp, timestamptz; false for any other type */
bool
sift_agg_card_leaf_value(Oid typid, Datum d, int64 *out)
{
	switch (typid)
	{
		case INT2OID:
			*out = DatumGetInt16(d);
			return true;
		case INT4OID:
		case DATEOID:
			*out = DatumGetInt32(d);
			return true;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			*out = DatumGetInt64(d);
			return true;
		default:
			return false;
	}
}

bool
sift_agg_stat_int_span(PlannerInfo *root, const Var *v, bool require_unique, int64 *lo_out, int64 *hi_out, double *ndv_out, bool *isdefault_out)
{
	const int	kinds[] = {STATISTIC_KIND_MCV, STATISTIC_KIND_HISTOGRAM};
	VariableStatData vd;
	bool		isdefault = false;
	double		ndv = 0;
	int64		lo = PG_INT64_MAX,
				hi = PG_INT64_MIN;

	examine_variable(root, (Node *) v, 0, &vd);
	ndv = get_variable_numdistinct(&vd, &isdefault);
	if (HeapTupleIsValid(vd.statsTuple) &&
		(!require_unique || (vd.rel != NULL && (vd.isunique || (ndv >= vd.rel->tuples && !isdefault)))))
	{
		for (int i = 0; i < lengthof(kinds); i++)
		{
			AttStatsSlot slot;

			if (!get_attstatsslot(&slot, vd.statsTuple, kinds[i], InvalidOid, ATTSTATSSLOT_VALUES))
				continue;
			for (int j = 0; j < slot.nvalues; j++)
			{
				int64		x;

				if (sift_agg_card_leaf_value(v->vartype, slot.values[j], &x))
				{
					lo = Min(lo, x);
					hi = Max(hi, x);
				}
			}
			free_attstatsslot(&slot);
		}
	}
	ReleaseVariableStats(vd);
	if (ndv_out != NULL)
		*ndv_out = ndv;
	if (isdefault_out != NULL)
		*isdefault_out = isdefault;
	*lo_out = lo;
	*hi_out = hi;
	return lo <= hi;
}

int
sift_agg_card_leaf(const IndexOptInfo *ix, int col)
{
	SIFT_INVARIANT(col < ix->ncolumns, "column %d of an index of %d columns", col, ix->ncolumns);
	return sift_agg_rel_card_leaf(ix->indexoid, col);
}

double
sift_agg_card_mixed_groups(PlannerInfo *root, const List *group_exprs, double *d, double rows)
{
	double		all;
	double		multi;

	for (int i = 0; i < list_length(group_exprs); i++)
		if (d[i] < 0)
		{
			List	   *one = list_make1(list_nth(group_exprs, i));

			d[i] = estimate_num_groups(root, one, rows, NULL, NULL);
			list_free(one);
		}
	all = estimate_num_groups(root, (List *) group_exprs, rows, NULL, NULL);
	multi = sift_card_ndv_multi(d, list_length(group_exprs), rows, 0);
	return Min(multi, all);
}

bool
sift_agg_card_ndistinct_stats(const RelOptInfo *rel)
{
	foreach_node(StatisticExtInfo, st, rel->statlist)
		if (st->kind == STATS_EXT_NDISTINCT) return true;
	return false;
}

double
sift_agg_card_group_estimate(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, List *group_exprs, double rows)
{
	const SiftCardStatsView *view = (ix == NULL || ix->hypothetical) ? NULL : sift_agg_rel_card_view(ix->indexoid, false);
	const double groups = sift_agg_card_groups(root, rel, ix, view, group_exprs, Max(rows, 1.0));
	return groups >= 1.0 ? groups : estimate_num_groups(root, group_exprs, rows, NULL, NULL);
}
