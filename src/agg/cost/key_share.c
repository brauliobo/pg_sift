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

double
sift_agg_join_key_share(PlannerInfo *root, RelOptInfo *fact, const IndexOptInfo *ix, const Var *fvar, RelOptInfo *dim, const Var *dvar, double *keys)
{
	Expr	   *clause;
	double		lim;

	*keys = 0;
	if (fvar->varattno != sift_agg_lead_heap_att(ix))
		return 1.0;
	if ((clause = cte_keys_clause(root, dim, dvar->varattno, fvar, keys)) != NULL)
		return clause_selectivity(root, (Node *) clause, fact->relid, JOIN_INNER, NULL);
	*keys = Max(dim->rows, 1.0) * sift_agg_lookup_keys_guess(root, fact, fvar->varattno, dim);
	if ((lim = subquery_limit(root, dim)) >= 0)
		*keys = Min(*keys, Max(lim, 1.0));
	return Min(*keys / Max(ndistinct(root, fvar), 1.0), 1.0);
}

double
sift_agg_off_key_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, double cap, double *sel)
{
	const AttrNumber lead = sift_agg_lead_heap_att(ix);
	List	   *rest = NIL;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		Bitmapset  *atts = NULL;

		pull_varattnos((Node *) ri->clause, rel->relid, &atts);
		if (lead == 0 || !bms_is_member(lead - FirstLowInvalidHeapAttributeNumber, atts))
			rest = lappend(rest, ri);
	}
	*sel = Min(clauselist_selectivity(root, rest, rel->relid, JOIN_INNER, NULL), cap);
	return Min(sift_agg_index_prune(root, rel, ix, rest), cap);
}
