/*
 * agg/join/raise_order.c - the conditions and keys of a join that may raise, which a plan of the pairs computes in an order PostgreSQL's plan may not: those shapes keep the normal plan.
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"

#include "agg/join/pairs.h"
#include "agg/safety.h"
#include "agg/star/star.h"
#include "core/compat.h"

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

/* the input of a path that reads every row of it (a Limit or a Memoize does not), or NULL */
static Path *
whole_input(Path *p)
{
	if (sift_is_sorted_unique_path(p))
		return ((SiftSortedUniquePath *) p)->subpath;
	switch (nodeTag(p))
	{
		case T_AggPath:
			return ((AggPath *) p)->subpath;
		case T_GroupPath:
			return ((GroupPath *) p)->subpath;
		case T_GroupingSetsPath:
			return ((GroupingSetsPath *) p)->subpath;
		case T_WindowAggPath:
			return ((WindowAggPath *) p)->subpath;
		case T_SortPath:
			return ((SortPath *) p)->subpath;
		case T_IncrementalSortPath:
			return ((IncrementalSortPath *) p)->spath.subpath;
		case T_ProjectionPath:
			return ((ProjectionPath *) p)->subpath;
		case T_ProjectSetPath:
			return ((ProjectSetPath *) p)->subpath;
		case T_MaterialPath:
			return ((MaterialPath *) p)->subpath;
		case T_UniquePath:
			return ((UniquePath *) p)->subpath;
		case T_GatherPath:
			return ((GatherPath *) p)->subpath;
		case T_GatherMergePath:
			return ((GatherMergePath *) p)->subpath;
		default:
			return NULL;
	}
}

/* a path that scans a relation (or computes rows) with no path below it, a custom scan (a text search) too */
static bool
scan_path(const Path *p)
{
	return IsA(p, Path) || IsA(p, IndexPath) || IsA(p, BitmapHeapPath) || IsA(p, TidPath) || IsA(p, TidRangePath) || IsA(p, SubqueryScanPath) || IsA(p, ForeignPath) ||
		IsA(p, GroupResultPath) || IsA(p, MinMaxAggPath) || (IsA(p, CustomPath) && ((const CustomPath *) p)->custom_paths == NIL);
}

/* the base relations of the rows of a path (those of the parent of a partition or inheritance child) */
static Relids
rels_of(const Path *p)
{
	return bms_copy(IS_OTHER_REL(p->parent) ? p->parent->top_parent_relids : p->parent->relids);
}

static Relids cut_rels(PlannerInfo *root, Path *p);

/* a merge join sorts its outer side in full before it joins (an incremental sort of presorted keys reads it in steps) */
static bool
merge_sorts_outer(const MergePath *m)
{
#if PG_VERSION_NUM >= 180000
	return m->outersortkeys != NIL && m->outer_presorted_keys == 0;
#else
	return m->outersortkeys != NIL;
#endif
}

/* a side of a join read in full, or one the join stops reading early or rescans for each row of the other side */
static Relids
side_cut(PlannerInfo *root, Path *side, bool whole)
{
	return whole ? cut_rels(root, side) : rels_of(side);
}

/*
 * the base relations a path of PostgreSQL may not test every row of before a join drops it: scanned parameterized, the inner side of a nested loop that stops at the first match of an outer row
 * (a semi or anti join, a unique inner side), a side of a merge join it does not fill (it stops when the other side ends) and does not sort (a sort reads all of it first), or below a node
 * not known here
 */
static Relids
cut_rels(PlannerInfo *root, Path *p)
{
	Relids		cut = NULL;
	Path	   *in = whole_input(p);

	if (p->param_info != NULL)
		return rels_of(p);
	if (in != NULL)
		return cut_rels(root, in);
	if (scan_path(p))
		return NULL;
	if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
	{
		foreach_ptr(Path, sub, IsA(p, AppendPath) ? ((AppendPath *) p)->subpaths : ((MergeAppendPath *) p)->subpaths)
			cut = bms_join(cut, cut_rels(root, sub));
		return cut;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
	{
		const JoinPath *jp = (JoinPath *) p;
		const JoinType jt = jp->jointype;
		const bool	merge = IsA(p, MergePath);
		const bool	outer_whole = !merge || merge_sorts_outer((MergePath *) p) || jt == JOIN_LEFT || jt == JOIN_FULL || jt == JOIN_ANTI;
		const bool	inner_whole = IsA(p, HashPath) || (merge ? ((MergePath *) p)->innersortkeys != NIL || jt == JOIN_RIGHT || jt == JOIN_FULL || jt == JOIN_RIGHT_ANTI :
														!jp->inner_unique && jt != JOIN_SEMI && jt != JOIN_ANTI);

		return bms_join(side_cut(root, jp->outerjoinpath, outer_whole), side_cut(root, jp->innerjoinpath, inner_whole));
	}
	return IS_UPPER_REL(p->parent) ? bms_copy(root->all_baserels) : rels_of(p);
}

Relids
sift_agg_join_cut_rels(PlannerInfo *root, RelOptInfo *out)
{
	Path	   *total = NULL,
			   *startup = NULL;

	foreach_ptr(Path, p, out->pathlist)
		if (!IsA(p, CustomPath))
		{
			if (total == NULL || compare_path_costs(p, total, TOTAL_COST) < 0)
				total = p;
			if (startup == NULL || compare_path_costs(p, startup, STARTUP_COST) < 0)
				startup = p;
		}
	if (total == NULL)
		return bms_copy(root->all_baserels);
	return bms_join(cut_rels(root, total), root->parse->limitCount != NULL ? cut_rels(root, startup) : NULL);
}

bool
sift_agg_join_fact_probed_raises(PlannerInfo *root, Relids cut, const RelOptInfo *fact)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, fact->baserestrictinfo)
		raises |= !ri->pseudoconstant && agg_query_expr_may_raise(root->parse, (Node *) ri->clause);
	return raises && bms_is_member(fact->relid, cut);
}

/* the expression of the columns of a dimension that its key is may raise: the node computes it for every row of the dimension before it reads the first fact row */
static bool
dim_key_raises(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	bool		raises = false;

	for (int d = 0; d < sh->nd; d++)
		for (int k = 0; k < sh->dim[d].nkeys; k++)
			raises |= sh->dim[d].kexpr[k] != NULL && agg_query_expr_may_raise(root->parse, unconstify(Node *, sh->dim[d].kexpr[k]));
	return raises;
}

bool
sift_agg_join_raise_order_ok(AggPlan *p, const SiftAggJoinShape *sh, Relids cut)
{
	bool		raises = raising_unordered(p->root, sh->resid) || raising_reordered(sh) || sift_agg_join_fact_probed_raises(p->root, cut, sh->fact) || dim_key_raises(p->root, sh);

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
