/*
 * agg/join/raise_order.c - the conditions and keys of a join that may raise, which a plan of the pairs computes in an order PostgreSQL's plan may not: those shapes keep the normal plan.
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"

#include "agg/join/pairs.h"
#include "agg/safety.h"
#include "agg/star/star.h"

/* an equality PostgreSQL may hash or merge a join by (each side reads one side of the join), which it computes for every row of the side it reads */
static bool
join_key_equality(const RestrictInfo *ri)
{
	return ri->can_join && (OidIsValid(ri->hashjoinoperator) || ri->mergeopfamilies != NIL);
}

static bool
nulled_var(Node *n, void *cx)
{
	return n != NULL && ((IsA(n, Var) && ((Var *) n)->varnullingrels != NULL) || expression_tree_walker(n, nulled_var, cx));
}

/* a key column or expression of an index of rel, or of a partition or inheritance child of it, whose expressions name its own columns */
static bool
rel_index_key(PlannerInfo *root, RelOptInfo *rel, Node *e)
{
	bool		key = false;

	if (rel->indexlist != NIL && rel->reloptkind == RELOPT_OTHER_MEMBER_REL)
		e = adjust_appendrel_attrs_multilevel(root, e, rel, rel->top_parent);
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		for (int k = 0; !key && k < ix->nkeycolumns; k++)
			key = match_index_to_operand(e, k, ix);
	return key;
}

/* key of an index of a joined relation (including fact); nulled outer-join Vars live above the join, never in a relation scan */
static bool
index_key(PlannerInfo *root, Node *e)
{
	bool		key = false;

	if (!nulled_var(e, NULL))
		for (int r = 1; !key && r < root->simple_rel_array_size; r++)
			key = root->simple_rel_array[r] != NULL && rel_index_key(root, root->simple_rel_array[r], e);
	return key;
}

static bool
any_index_key(PlannerInfo *root, List *args)
{
	bool		key = false;

	foreach_ptr(Node, a, args)
		key |= index_key(root, a);
	return key;
}

/* index-key comparison PostgreSQL may test as a parameterized Index Cond (operator, row comparison, or AND/OR arm for BitmapOr) */
static bool
index_comparison(PlannerInfo *root, Node *e)
{
	bool		cmp = false;

	if (IsA(e, OpExpr))
		return list_length(((OpExpr *) e)->args) == 2 && any_index_key(root, ((OpExpr *) e)->args);
	if (IsA(e, ScalarArrayOpExpr))
		return index_key(root, linitial(((ScalarArrayOpExpr *) e)->args));
	if (IsA(e, RowCompareExpr))
		return any_index_key(root, ((RowCompareExpr *) e)->largs) || any_index_key(root, ((RowCompareExpr *) e)->rargs);
	if (is_andclause(e) || is_orclause(e))
		foreach_ptr(Node, a, ((BoolExpr *) e)->args)
			cmp |= index_comparison(root, a);
	return cmp;
}

/* one of the conditions (RestrictInfo) that may raise is one PostgreSQL may compute for rows other than the pairs: an equality it hashes or merges by, or a comparison of an index key */
static bool
raising_unordered(PlannerInfo *root, List *conds)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, conds)
		raises |= agg_node_may_raise((Node *) ri->clause) && (join_key_equality(ri) || index_comparison(root, (Node *) ri->clause));
	return raises;
}

/* a key or an ON clause of the dimension may raise */
static bool
dim_raises(const SiftAggJoinDim *d)
{
	bool		raises = agg_rinfos_may_raise(d->on);

	for (int k = 0; k < d->nkeys; k++)
		raises |= agg_node_may_raise(unconstify(Node *, d->probe[k]));
	return raises;
}

/* a dimension not of reads drops fact rows by an inner, semi or anti join: PostgreSQL may join it before or after what reads them (not across an outer join) */
static bool
drops_beside(const SiftAggJoinShape *sh, Relids reads)
{
	bool		drops = false;

	for (int j = 0; j < sh->nd; j++)
		drops |= !sift_star_keeps_fact(sh->dim[j].mode) && !sift_star_preserves_dim(sh->dim[j].mode) && !bms_overlap(sh->dim[j].rels, reads);
	return drops;
}

/*
 * a key, ON clause or condition of the join that may raise, beside a join of another dimension that drops fact rows (the pairs test the conditions of the other joins of a RIGHT or FULL
 * one on its own pairs), or beside another dimension whose key or ON clause may raise too: which of them PostgreSQL runs first is its choice
 */
static bool
raising_reordered(const SiftAggJoinShape *sh)
{
	bool		raises = false;
	int			raising = 0;

	foreach_node(RestrictInfo, ri, sh->resid)
		raises |= agg_node_may_raise((Node *) ri->clause) && drops_beside(sh, ri->clause_relids);
	for (int d = 0; d < sh->nd; d++)
		if (dim_raises(&sh->dim[d]))
			raises |= ++raising > 1 || drops_beside(sh, sh->dim[d].rels);
	return raises;
}

bool
sift_agg_join_fact_probed_raises(PlannerInfo *root, const RelOptInfo *fact, const Node *key)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, fact->baserestrictinfo)
		raises |= !ri->pseudoconstant && agg_query_expr_may_raise(root->parse, (Node *) ri->clause);
	return raises && index_key(root, unconstify(Node *, key));
}

/* a condition of the fact table that may raise, beside a dimension that drops fact rows (sift_agg_join_fact_probed_raises) */
static bool
fact_quals_reordered(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	bool		probed = false;

	for (int d = 0; d < sh->nd; d++)
		for (int k = 0; k < sh->dim[d].nkeys; k++)
			probed |= !sift_star_keeps_fact(sh->dim[d].mode) && !sift_star_preserves_dim(sh->dim[d].mode) && sift_agg_join_fact_probed_raises(root, sh->fact, sh->dim[d].probe[k]);
	return probed;
}

/* the expression of the columns of a dimension that its key is may raise: the node computes it for every row of the dimension before it reads the first fact row */
static bool
dim_key_raises(const SiftAggJoinShape *sh)
{
	bool		raises = false;

	for (int d = 0; d < sh->nd; d++)
		for (int k = 0; k < sh->dim[d].nkeys; k++)
			raises |= sh->dim[d].kexpr[k] != NULL && agg_node_may_raise(unconstify(Node *, sh->dim[d].kexpr[k]));
	return raises;
}

bool
sift_agg_join_raise_order_ok(AggPlan *p, const SiftAggJoinShape *sh)
{
	bool		raises = raising_unordered(p->root, sh->resid) || raising_reordered(sh) || fact_quals_reordered(p->root, sh) || dim_key_raises(sh);

	for (int d = 0; d < sh->nd; d++)
		raises |= raising_unordered(p->root, sh->dim[d].on);
	if (!raises)
		return true;
	sift_agg_arm_refused_rows("single", AGG_REFUSE_JOIN, NULL, p->rel->tuples);
	return agg_refused_at(p, AGG_REFUSE_JOIN, NULL);
}

bool
sift_agg_join_rows_quiet(AggPlan *p, const SiftAggJoinShape *sh)
{
	bool		raises = agg_rinfos_may_raise(sh->resid);

	for (int d = 0; d < sh->nd; d++)
		raises |= dim_raises(&sh->dim[d]);
	return !raises || agg_refused_at(p, AGG_REFUSE_JOIN, NULL);
}
