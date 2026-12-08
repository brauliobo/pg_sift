/*
 * agg/join/raise_order.c - the conditions and keys of a join that may raise, which a plan of the pairs computes in an order PostgreSQL's plan may not: those shapes keep the normal plan.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_opfamily.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "agg/call_raises.h"
#include "agg/expr/pg.h"
#include "agg/join/pairs.h"
#include "agg/jsonb_check.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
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

static bool
memoize_probe_safe(PlannerInfo *root, const SiftAggJoinShape *sh, Relids cut, const MemoizePath *mp)
{
	bool		ok = sh != NULL && sh->elem == NULL && sh->splits == NIL && sh->test_dims == NIL && sh->resid == NIL &&
		!bms_is_member(sh->fact->relid, cut) && !agg_planned_rinfos_may_raise(root, sh->fact->baserestrictinfo) &&
		mp->subpath != NULL && mp->subpath->parent != NULL;

	foreach_ptr(Node, pe, ok ? mp->param_exprs : NIL)
		if (ok && agg_planned_expr_may_raise(root, pe))
			for (int d = (ok = false); !ok && d < sh->nd; d++)
				for (int k = (!sift_star_preserves_dim(sh->dim[d].mode) && sh->dim[d].on == NIL && bms_overlap(sh->dim[d].rels, mp->subpath->parent->relids)) ? 0 : sh->dim[d].nkeys;
					 !ok && k < sh->dim[d].nkeys; k++)
					ok = equal(pe, sh->dim[d].probe[k]);
	return ok;
}

static Relids
path_param_rels(PlannerInfo *root, const SiftAggJoinShape *sh, Relids cut, const Path *p, bool *memoize_raises)
{
	Relids		rels = p != NULL && p->param_info != NULL ? sift_agg_join_rels_of(p) : NULL;
	const Path *in;

	if (p == NULL)
		return NULL;
	if (IsA(p, MemoizePath))
		return *memoize_raises |= agg_planned_expr_may_raise(root, (Node *) ((const MemoizePath *) p)->param_exprs) &&
			!memoize_probe_safe(root, sh, cut, (const MemoizePath *) p),
			bms_join(rels, path_param_rels(root, sh, cut, ((const MemoizePath *) p)->subpath, memoize_raises));
	if ((in = sift_agg_join_whole_input(unconstify(Path *, p))) != NULL || IsA(p, LimitPath))
		return bms_join(rels, path_param_rels(root, sh, cut, in != NULL ? in : ((const LimitPath *) p)->subpath, memoize_raises));
	if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
		foreach_ptr(Path, sub, IsA(p, AppendPath) ? ((const AppendPath *) p)->subpaths : ((const MergeAppendPath *) p)->subpaths)
			rels = bms_join(rels, path_param_rels(root, sh, cut, sub, memoize_raises));
	else if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
		return bms_join(rels, bms_join(path_param_rels(root, sh, cut, ((const JoinPath *) p)->outerjoinpath, memoize_raises),
									   path_param_rels(root, sh, cut, ((const JoinPath *) p)->innerjoinpath, memoize_raises)));
	return rels;
}

static Relids
out_param_rels(PlannerInfo *root, const RelOptInfo *out, const SiftAggJoinShape *sh, Relids cut, bool *memoize_raises, bool *unknown)
{
	Relids		rels = NULL;
	bool		seen = (*memoize_raises = false);

	if (out == NULL)
		return (*unknown = true), bms_copy(root->all_baserels);
	foreach_ptr(Path, p, out->pathlist)
		if (!sift_agg_join_has_opaque_custom_path(p))
			rels = bms_join(rels, path_param_rels(root, sh, cut, p, memoize_raises)), seen = true;
	foreach_ptr(Path, p, out->partial_pathlist)
		if (!sift_agg_join_has_opaque_custom_path(p))
			rels = bms_join(rels, path_param_rels(root, sh, cut, p, memoize_raises)), seen = true;
	return (*unknown = !seen), seen ? rels : bms_copy(root->all_baserels);
}

/* key of a parameterized index scan in a joined relation (including fact); nulled outer-join Vars live above the join, never in a relation scan */
static bool
index_key(PlannerInfo *root, Relids param_rels, Node *e)
{
	bool		key = false;

	if (!nulled_var(e, NULL) && !bms_is_empty(param_rels))
		for (int r = 1; !key && r < root->simple_rel_array_size; r++)
		{
			RelOptInfo *rel = root->simple_rel_array[r];
			Relids		rids = rel != NULL ? (IS_OTHER_REL(rel) ? rel->top_parent_relids : rel->relids) : NULL;

			key = rel != NULL && bms_overlap(param_rels, rids) && sift_agg_join_rel_index_key(root, rel, e);
		}
	return key;
}

static bool
any_index_key(PlannerInfo *root, Relids param_rels, List *args)
{
	bool		key = false;

	foreach_ptr(Node, a, args)
		key |= index_key(root, param_rels, a);
	return key;
}

/* index-key comparison PostgreSQL may test as a parameterized Index Cond (operator, row comparison, or AND/OR arm for BitmapOr) */
static bool
index_comparison(PlannerInfo *root, Relids param_rels, Node *e)
{
	bool		cmp = false;

	if (IsA(e, OpExpr))
		return list_length(((OpExpr *) e)->args) == 2 && any_index_key(root, param_rels, ((OpExpr *) e)->args);
	if (IsA(e, ScalarArrayOpExpr))
		return index_key(root, param_rels, linitial(((ScalarArrayOpExpr *) e)->args));
	if (IsA(e, RowCompareExpr))
		return any_index_key(root, param_rels, ((RowCompareExpr *) e)->largs) || any_index_key(root, param_rels, ((RowCompareExpr *) e)->rargs);
	if (is_andclause(e) || is_orclause(e))
		foreach_ptr(Node, a, ((BoolExpr *) e)->args)
			cmp |= index_comparison(root, param_rels, a);
	return cmp;
}
static bool post_join_may_raise(const AggPlan *p);

/*
 * An unkeyed join_key_equality(ri) on a single provably non-empty unkeyed dimension where fact is not cut, neither fact's WHERE nor the dim arg nor generic aggs raise, and no other
 * join/resid filter can drop rows before it: both PG's Hash/Merge/Nest join and Sift evaluate the fact-side expr on every surviving fact row.
 */
static bool
unordered_join_eq_safe(AggPlan *p, const SiftAggJoinShape *sh, Relids cut, int dim_idx, const RestrictInfo *ri)
{
	PlannerInfo *root = p->root;
	const OpExpr *op = (const OpExpr *) ri->clause;
	const SiftAggJoinDim *jd = &sh->dim[0];
	bool		ok = join_key_equality(ri) && IsA(op, OpExpr) && list_length(op->args) == 2 &&
		sift_agg_join_eq_builtin_nonraising(root, ri, op) &&
		sh->nd == 1 && sh->elem == NULL && sh->splits == NIL && sh->test_dims == NIL &&
		!bms_is_member(sh->fact->relid, cut) &&
		!agg_planned_rinfos_may_raise(root, sh->fact->baserestrictinfo) &&
		!post_join_may_raise(p) &&
		sift_agg_join_empty_reads(root, p->out, sh->fact->relid, NULL) != SAGG_EMPTY_UNKNOWN &&
		jd->nkeys == 0 && !sift_star_filters(jd->mode) &&
		(dim_idx < 0 ? (jd->on == NIL && list_length(sh->resid) == 1 && jd->mode == SAGG_J_INNER_EQUI)
					 : (sh->resid == NIL && list_length(jd->on) == 1)) &&
		!sift_agg_join_dim_quals_raise(root, jd->rels) &&
		sift_agg_dim_provably_non_empty(root, jd->rels, false);

	if (ok)
	{
		Node	   *a = linitial(op->args), *b = lsecond(op->args), *dim_arg;
		Relids		av = pull_varnos(root, a), bv = pull_varnos(root, b);

		dim_arg = (bms_is_subset(av, sh->fact->relids) && bms_is_subset(bv, jd->rels)) ? b :
			(bms_is_subset(bv, sh->fact->relids) && bms_is_subset(av, jd->rels)) ? a : NULL;
		bms_free(av);
		bms_free(bv);
		ok = dim_arg != NULL && !agg_planned_expr_may_raise(root, dim_arg) && sift_agg_dim_expr_non_null(root, dim_arg, jd->rels);
	}
	return ok;
}

/* one of the conditions (RestrictInfo) that may raise is one PostgreSQL may compute for rows other than the pairs: an equality it hashes or merges by, or a comparison of an index key */
static bool
raising_unordered(AggPlan *p, const SiftAggJoinShape *sh, Relids cut, Relids param_rels, int dim_idx, List *conds)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, conds)
		if (agg_planned_qual_may_raise(p->root, (Node *) ri->clause) &&
			(index_comparison(p->root, param_rels, (Node *) ri->clause) ||
			 (join_key_equality(ri) && !unordered_join_eq_safe(p, sh, cut, dim_idx, ri))))
			raises = true;
	return raises;
}

/* a key or an ON clause of the dimension may raise */
static bool
dim_raises(PlannerInfo *root, const SiftAggJoinDim *d)
{
	bool		raises = agg_planned_rinfos_may_raise(root, d->on);

	for (int k = 0; k < d->nkeys; k++)
		raises |= agg_planned_expr_may_raise(root, unconstify(Node *, d->probe[k]));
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
 * The relations of lateral and every dimension that must follow it: one whose keys or ON clause read lateral (or an earlier such dimension) when pinned after it by a SpecialJoinInfo or
 * LATERAL (non-lateral inner joins commute freely with CROSS JOIN LATERAL), a RIGHT/FULL join with lateral under it, or dimensions inside an EXISTS subquery (d >= sh->nmain).
 */
static Relids
post_lateral_rels(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	Relids		after = bms_add_member(bms_copy(sh->elem_nest), sh->elem->relid);
	bool		changed = true;

	if (sh->semi)
		for (int d = sh->nmain; d < sh->nd; d++)
			after = bms_add_members(after, sh->dim[d].rels);
	while (changed)
	{
		changed = false;
		for (int d = 0; d < sh->nd; d++)
		{
			const SiftAggJoinDim *jd = &sh->dim[d];
			bool		dep = bms_overlap(jd->rels, after) || (sift_star_preserves_dim(jd->mode) && bms_is_member(sh->elem->relid, jd->under));

			if (!dep && (jd->lateral || (jd->mode != SAGG_J_INNER_EQUI && jd->mode != SAGG_J_RANGE_SMALL)))
			{
				for (int k = 0; !dep && k < jd->nkeys; k++)
					dep = bms_overlap(pull_varnos(root, unconstify(Node *, jd->probe[k])), after);
				foreach_node(RestrictInfo, ri, jd->on)
					dep |= bms_overlap(ri->clause_relids, after);
			}
			if (dep && !bms_is_subset(jd->rels, after))
				after = bms_add_members(after, jd->rels), after = jd->ojrelid != 0 ? bms_add_member(after, jd->ojrelid) : after, changed = true;
		}
	}
	return after;
}

static bool
lateral_drops_raising(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	Relids		after;
	bool		raises = false;

	if (sh->elem == NULL || (sh->semi && sh->sub_qual != NULL) || sh->elem_left)
		return false;
	after = post_lateral_rels(root, sh);
	foreach_node(RestrictInfo, ri, sh->resid)
		raises |= !bms_overlap(ri->clause_relids, after) && agg_planned_qual_may_raise(root, (Node *) ri->clause);
	for (int d = 0; d < sh->nd && !raises; d++)
		if (!bms_overlap(sh->dim[d].rels, after))
		{
			foreach_node(RestrictInfo, ri, sh->dim[d].on)
				raises |= !bms_overlap(ri->clause_relids, after) && agg_planned_qual_may_raise(root, (Node *) ri->clause);
			for (int k = 0; k < sh->dim[d].nkeys && !raises; k++)
				if (agg_planned_expr_may_raise(root, unconstify(Node *, sh->dim[d].probe[k])))
				{
					Relids rels = pull_varnos(root, unconstify(Node *, sh->dim[d].probe[k]));
					raises |= !bms_overlap(rels, after), bms_free(rels);
				}
		}
	return raises;
}

/*
 * a key, ON clause or condition of the join that may raise, beside a join of another dimension that drops fact rows (the pairs test the conditions of the other joins of a RIGHT or FULL
 * one on its own pairs), or beside another dimension whose key or ON clause may raise too: which of them PostgreSQL runs first is its choice
 */
static bool
raising_reordered(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	bool		raises = lateral_drops_raising(root, sh);
	int			raising = 0;

	foreach_node(RestrictInfo, ri, sh->resid)
		raises |= agg_planned_qual_may_raise(root, (Node *) ri->clause) && drops_beside(sh, ri->clause_relids);
	for (int d = 0; d < sh->nd; d++)
		if (dim_raises(root, &sh->dim[d]))
			raises |= ++raising > 1 || drops_beside(sh, sh->dim[d].rels);
	return raises;
}

static Path *
whole_input(Path *p)
{ return sift_agg_join_whole_input(p); }

/* a path that scans a relation (or computes rows) with no path below it, a custom scan (a text search) too */
bool
sift_agg_join_scan_path(const Path *p)
{
	return IsA(p, Path) || IsA(p, IndexPath) || IsA(p, BitmapHeapPath) || IsA(p, TidPath) || IsA(p, TidRangePath) || IsA(p, SubqueryScanPath) || IsA(p, ForeignPath) ||
		IsA(p, GroupResultPath) || IsA(p, MinMaxAggPath) || (IsA(p, CustomPath) && ((const CustomPath *) p)->custom_paths == NIL);
}

static bool
scan_path(const Path *p)
{ return sift_agg_join_scan_path(p); }

static Relids
rels_of(const Path *p)
{ return sift_agg_join_rels_of(p); }

static bool
hash_outer_first(const HashPath *h)
{ return sift_agg_join_hash_outer_first(h); }

static Relids cut_rels(PlannerInfo *root, Path *p);

/* true when join p reads all rows of its outer (or inner) side */
static bool
join_side_whole(const Path *p, bool outer)
{
	const JoinPath *jp = (const JoinPath *) p;
	const JoinType jt = jp->jointype;

	if (outer)
		return !IsA(p, MergePath) || sift_agg_join_merge_sorts_outer((const MergePath *) p) || jt == JOIN_LEFT || jt == JOIN_FULL || jt == JOIN_ANTI;
	return IsA(p, HashPath) || (IsA(p, MergePath) ? ((const MergePath *) p)->innersortkeys != NIL || jt == JOIN_RIGHT || jt == JOIN_FULL || jt == JOIN_RIGHT_ANTI :
								!jp->inner_unique && jt != JOIN_SEMI && jt != JOIN_ANTI);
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

		return bms_join(join_side_whole(p, true) ? cut_rels(root, jp->outerjoinpath) : rels_of(jp->outerjoinpath),
						join_side_whole(p, false) ? cut_rels(root, jp->innerjoinpath) : rels_of(jp->innerjoinpath));
	}
	return IS_UPPER_REL(p->parent) ? bms_copy(root->all_baserels) : rels_of(p);
}

Relids
sift_agg_join_cut_rels(PlannerInfo *root, RelOptInfo *out)
{
	List	   *paths = sift_agg_join_own_paths(root, out);
	Relids		cut = NULL;

	if (paths == NIL)
		return bms_copy(root->all_baserels);
	foreach_ptr(Path, p, paths)
		cut = bms_join(cut, cut_rels(root, p));
	return cut;
}

static bool
alternative_subplan(Node *n, void *cx)
{
	return n != NULL && (IsA(n, AlternativeSubPlan) || expression_tree_walker(n, alternative_subplan, cx));
}

static bool
star_filter_covers_cut(const AggPlan *p, const SiftAggJoinShape *sh, Relids *sf_rels)
{
	const SiftAggExt *x = p->xseed;
	Relids		rels = NULL;

	if (sf_rels != NULL)
		*sf_rels = NULL;
	if (x == NULL || !x->unnest || x->row_tests || x->elem.semi || sh->splits != NIL)
		return false;
	if (x->resid != NIL)
		foreach_node(RestrictInfo, ri, sh->resid)
			if (sh->elem == NULL || !bms_is_member(sh->elem->relid, ri->clause_relids))
				return false;
	for (int d = 0; d < (x->elem.semi ? x->nmain : x->td_after); d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		if (xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_SEMI_EQUI)
			continue;
		if (x->on[d] != NIL || xd->first_row || xd->probed || xd->nkeys == 0 || !sift_agg_dim_rel_ok(p->root, sh->dim[d].rel, sh->nd))
			return false;
		for (int k = 0; k < xd->nkeys; k++)
			if (!sift_agg_xdim_key_is_col(xd, k) || xd->fsrc[k] != SAGG_SRC_ATTR || xd->kx[k] != 0 ||
				xd->fatt[k] <= 0 || sift_agg_vatt_is_json(xd->fatt[k]) || xd->ftype[k] == JSONBOID)
				return false;
		rels = bms_add_members(rels, sh->dim[d].rels);
	}
	if (bms_is_empty(rels))
		return false;
	if (sf_rels != NULL)
		*sf_rels = rels;
	else
		bms_free(rels);
	return true;
}

/* True if path p only places fact_relid in cut via parameterized single-rel scans whose outer relids and enforced index quals cover sf_rels on enclosing NestPath outer sides. */
static bool
fact_cut_params(PlannerInfo *root, Path *p, const SiftAggJoinShape *sh, Index fact_relid, Relids sf_rels,
				const SiftNestOuter *outers, bool *seen_param, bool *seen_unparam)
{
	Path	   *in = sift_agg_join_whole_input(p);

	if (in != NULL && (p->param_info == NULL || in->param_info != NULL))
		return fact_cut_params(root, in, sh, fact_relid, sf_rels, outers, seen_param, seen_unparam);
	if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
	{
		foreach_ptr(Path, sub, IsA(p, AppendPath) ? ((AppendPath *) p)->subpaths : ((MergeAppendPath *) p)->subpaths)
			if (!fact_cut_params(root, sub, sh, fact_relid, sf_rels, outers, seen_param, seen_unparam))
				return false;
		return true;
	}
	if (p->param_info != NULL)
	{
		Relids		rids;

		if (!IS_UPPER_REL(p->parent) && !bms_is_member(fact_relid, (rids = sift_agg_join_rels_of(p))))
			return bms_free(rids), true;
		if (bms_membership((rids = sift_agg_join_rels_of(p))) != BMS_SINGLETON || bms_is_empty(p->param_info->ppi_req_outer) ||
			!bms_is_subset(p->param_info->ppi_req_outer, sf_rels) ||
			!sift_agg_param_scan_covers_sf_rels(root, p, sh, sf_rels, outers))
			return bms_free(rids), false;
		return bms_free(rids), (*seen_param = true);
	}
	if (scan_path(p))
		return (*seen_unparam |= bms_is_member(fact_relid, sift_agg_join_rels_of(p))), true;
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
	{
		const JoinPath *jp = (JoinPath *) p;
		const SiftNestOuter frame = {jp->outerjoinpath, outers};
		const SiftNestOuter *in_outers = IsA(p, NestPath) &&
			(jp->jointype == JOIN_INNER || jp->jointype == JOIN_SEMI) &&
			bms_is_member(fact_relid, sift_agg_join_rels_of(jp->innerjoinpath)) ? &frame : outers;

		return !((!join_side_whole(p, true) && bms_is_member(fact_relid, sift_agg_join_rels_of(jp->outerjoinpath))) ||
				 (!join_side_whole(p, false) && bms_is_member(fact_relid, sift_agg_join_rels_of(jp->innerjoinpath)))) &&
			fact_cut_params(root, jp->outerjoinpath, sh, fact_relid, sf_rels, outers, seen_param, seen_unparam) &&
			fact_cut_params(root, jp->innerjoinpath, sh, fact_relid, sf_rels, in_outers, seen_param, seen_unparam);
	}
	return !IS_UPPER_REL(p->parent) && !bms_is_member(fact_relid, sift_agg_join_rels_of(p));
}

static bool
pk_ec_in(const List *pks, const EquivalenceClass *ec)
{
	bool		found = false;

	foreach_node(PathKey, pk, pks)
		found |= pk->pk_eclass == ec;
	return found;
}

static bool
sorted_beaten(PlannerInfo *root, RelOptInfo *out, Path *s, List *winners)
{
	const EquivalenceClass *ec = s->pathkeys != NIL ? linitial_node(PathKey, s->pathkeys)->pk_eclass : NULL;
	const bool	unused = ec != NULL && !pk_ec_in(root->window_pathkeys, ec) && !pk_ec_in(root->distinct_pathkeys, ec) &&
		!pk_ec_in(root->sort_pathkeys, ec) && !pk_ec_in(root->group_pathkeys, ec) && !pk_ec_in(root->query_pathkeys, ec);

	foreach_ptr(Path, q, winners)
	{
		const bool	same_or_better_keys = pathkeys_contained_in(s->pathkeys, q->pathkeys);
		const bool	cost_beats = same_or_better_keys ? q->total_cost < s->total_cost : q->total_cost * 1.02 <= s->total_cost;
#if PG_VERSION_NUM >= 180000
		const bool	not_more_disabled = q->disabled_nodes <= s->disabled_nodes;
#else
		const bool	not_more_disabled = !sift_path_disabled(q) || sift_path_disabled(s);
#endif

		if (cost_beats && not_more_disabled && (q->parallel_safe || !s->parallel_safe || !out->consider_parallel) &&
			(unused || same_or_better_keys || (IS_UPPER_REL(out) && (root->parent_root == NULL ||
			 (root->parent_root->parse->limitCount == NULL && root->parent_root->tuple_fraction <= 0.0)) &&
			 compare_path_costs(&create_sort_path(root, out, q, s->pathkeys, -1.0)->path, s, TOTAL_COST) < 0) ||
			 ((root->window_pathkeys == NIL || pathkeys_contained_in(root->window_pathkeys, q->pathkeys)) &&
			  (root->distinct_pathkeys == NIL || pathkeys_contained_in(root->distinct_pathkeys, q->pathkeys)) &&
			  (root->sort_pathkeys == NIL || pathkeys_contained_in(root->sort_pathkeys, q->pathkeys)) &&
			  (root->group_pathkeys == NIL || pathkeys_contained_in(root->group_pathkeys, q->pathkeys)) &&
			  (root->query_pathkeys == NIL || pathkeys_contained_in(root->query_pathkeys, q->pathkeys)))))
			return true;
	}
	return false;
}

static bool
cut_param_rels_match(PlannerInfo *root, RelOptInfo *out, const SiftAggJoinShape *sh, Relids sf_rels)
{
	List	   *paths = sift_agg_join_own_paths(root, out), *param = NIL, *unparam = NIL;

	if (paths == NIL || bms_is_empty(sf_rels))
		return false;
	foreach_ptr(Path, path, paths)
	{
		bool		p = false, u = false;

		if (!fact_cut_params(root, path, sh, sh->fact->relid, sf_rels, NULL, &p, &u) || (p && u) || (path == (Path *) linitial(paths) && (!p || u)))
			return false;
		if (u)
			unparam = lappend(unparam, path);
		else if (p)
			param = lappend(param, path);
	}
	if (unparam != NIL && (root->parse->limitCount != NULL || root->tuple_fraction > 0.0))
		return false;
	if (root->window_pathkeys != NIL || root->distinct_pathkeys != NIL || root->sort_pathkeys != NIL || root->group_pathkeys != NIL || root->query_pathkeys != NIL)
		foreach_ptr(Path, s, unparam)
			if (!sorted_beaten(root, out, s, param))
				return false;
	return param != NIL;
}

static bool
unparam_cut_safe(PlannerInfo *root, RelOptInfo *out, Index fact_relid, Relids elem_rels, SiftAggEmptyReads *reads_out, Relids *none_rels_out)
{
	List	   *paths = sift_agg_join_own_paths(root, out), *unparam = NIL, *par_u = NIL;
	Path	   *cheapest_par = NULL;

	if (paths == NIL || root->parse->limitCount != NULL || root->tuple_fraction > 0.0 ||
		bms_is_member(fact_relid, cut_rels(root, (Path *) linitial(paths))))
		return false;
	foreach_ptr(Path, p, paths)
		if (!bms_is_member(fact_relid, cut_rels(root, p)))
			unparam = lappend(unparam, p);
	foreach_ptr(Path, p, paths)
		if (bms_is_member(fact_relid, cut_rels(root, p)) && !sorted_beaten(root, out, p, unparam))
			return false;
	if (out->consider_parallel && out->partial_pathlist != NIL)
	{
		foreach_ptr(Path, p, out->partial_pathlist)
			if (!sift_agg_join_has_opaque_custom_path(p))
			{
				if (cheapest_par == NULL || compare_path_costs(p, cheapest_par, TOTAL_COST) < 0)
					cheapest_par = p;
				if (!bms_is_member(fact_relid, cut_rels(root, p)))
					par_u = lappend(par_u, p);
			}
		if (cheapest_par != NULL && bms_is_member(fact_relid, cut_rels(root, cheapest_par)))
			return false;
		foreach_ptr(Path, p, out->partial_pathlist)
			if (!sift_agg_join_has_opaque_custom_path(p) && p->pathkeys != NIL && bms_is_member(fact_relid, cut_rels(root, p)) && !sorted_beaten(root, out, p, par_u))
				return false;
	}
	*reads_out = sift_agg_join_empty_reads_paths_dims(root, unparam, cheapest_par, fact_relid, elem_rels, none_rels_out);
	return true;
}
static bool
has_uncovered_emptying_dim(PlannerInfo *root, const SiftAggExt *x, const SiftAggJoinShape *sh, Relids sf_rels)
{
	for (int d = 0; d < x->nmain; d++)
		if (sift_star_emptied_by_dim(x->dim[d].mode) && !bms_overlap(sh->dim[d].rels, sf_rels) &&
			!sift_agg_shape_dim_provably_non_empty(root, &sh->dim[d]))
			return true;
	return false;
}

static bool
fact_probed_raises(AggPlan *p, const SiftAggJoinShape *sh, Relids cut)
{
	PlannerInfo *root = p->root;
	RelOptInfo *out = p->out;
	const RelOptInfo *fact = sh->fact;
	SiftAggExt *x = p->xseed;
	const int	d = ((sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd) - 1;
	bool		nontest = false, tests = false, guarded = false;
	Relids		elem_rels = sh->elem != NULL ? sh->elem->relids : NULL, none_rels = NULL;
	uint32		dim_none;
	foreach_node(RestrictInfo, ri, fact->baserestrictinfo)
	{
		guarded |= sift_agg_guarded_qual(root, fact, ri) != ri->clause;
		if (ri->pseudoconstant)
			continue;
		else if (sift_agg_unnest_test_ri(p, ri))
			tests |= contain_subplans((Node *) ri->clause) || agg_planned_qual_may_raise(root, (Node *) ri->clause);
		else if (agg_planned_qual_may_raise(root, sift_agg_strip_safe_json_casts(p, (Node *) ri->clause)))
			nontest = true;
	}
	if (x == NULL || sift_agg_unnest_where_order_unsafe(p, fact->baserestrictinfo)) return true;
	x->cut_equi_only = false, x->dim_empty_none = 0;
	if (sift_agg_join_preserved_exists(sh))
		return sift_agg_preserved_exists_reads(p, sh, nontest || tests);
	if (!nontest && !tests && !(sh->elem != NULL && d >= 0 && sift_star_preserves_only_dim(sh->dim[d].mode) &&
		(agg_planned_rinfos_may_raise(root, sh->elem->baserestrictinfo) ||
		 agg_planned_expr_may_raise(root, (Node *) planner_rt_fetch(sh->elem->relid, root)->functions))))
	{
		x->quals_first = false, x->empty_reads = SAGG_EMPTY_NONE;
		return false;
	}
	if (!sift_agg_join_dim_null_skip_supported(sh, x->dim_null_skips_fact))
		return true;
	SiftAggEmptyReads reads = sift_agg_join_empty_reads_dims(root, out, fact->relid, elem_rels, &none_rels);
	if (bms_is_member(fact->relid, cut))
	{
		Relids		sf_rels = NULL;
		if (!guarded && star_filter_covers_cut(p, sh, &sf_rels) &&
			p->ops != NULL && p->ops->jsonb != NULL && p->ops->jsonb->unnest_raise_rows &&
			(!nontest || p->spec.indexqual == NIL ||
			 !agg_planned_qual_may_raise(root, sift_agg_strip_safe_json_casts(p, (Node *) p->spec.indexqual))) &&
			cut_param_rels_match(root, out, sh, sf_rels) &&
			(reads == SAGG_EMPTY_NONE || reads == SAGG_EMPTY_ALL ||
			 !has_uncovered_emptying_dim(root, x, sh, sf_rels)))
		{
			x->quals_first = false, x->cut_equi_only = true;
			x->empty_reads = (reads == SAGG_EMPTY_NONE || !has_uncovered_emptying_dim(root, x, sh, sf_rels)) ? SAGG_EMPTY_NONE : SAGG_EMPTY_ALL;
			bms_free(sf_rels);
			return false;
		}
		bms_free(sf_rels);
		if (!unparam_cut_safe(root, out, fact->relid, elem_rels, &reads, &none_rels))
			return true;
		x->quals_first = true;
	}
	if (reads == SAGG_EMPTY_UNKNOWN || !sift_agg_join_dim_none_mask(sh, none_rels, &dim_none) ||
		(reads == SAGG_EMPTY_FIRST && alternative_subplan((Node *) sift_agg_join_first_quals(root, fact), NULL)))
		return true;
	x->empty_reads = reads, x->dim_empty_none = dim_none;
	if (reads == SAGG_EMPTY_FIRST && x->first_quals == NIL)
		x->first_quals = sift_agg_join_first_quals(root, fact);
	return false;
}
SiftAggEmptyReads
sift_agg_join_fact_empty_reads(PlannerInfo *root, RelOptInfo *out, Relids cut, const RelOptInfo *fact, Relids *none_rels)
{
	*none_rels = NULL;
	if (!agg_planned_rinfos_may_raise(root, fact->baserestrictinfo))
		return SAGG_EMPTY_NONE;
	if (bms_is_member(fact->relid, cut))
		return SAGG_EMPTY_UNKNOWN;
	const SiftAggEmptyReads reads = sift_agg_join_empty_reads_dims(root, out, fact->relid, NULL, none_rels);
	return reads == SAGG_EMPTY_FIRST && alternative_subplan((Node *) sift_agg_join_first_quals(root, fact), NULL) ?
		SAGG_EMPTY_UNKNOWN : reads;
}
/* the VALUES lists or functions a relation scans, or its scan of a CTE; NULL for another kind */
static Node *
scanned_exprs(RangeTblEntry *rte)
{
	switch (rte->rtekind)
	{
		case RTE_VALUES: return (Node *) rte->values_lists;
		case RTE_FUNCTION: return (Node *) rte->functions;
		case RTE_CTE: return (Node *) rte;
		default: return NULL;
	}
}

/* the conditions PostgreSQL tests within the dimension rels: those of their rows and joins, pseudo-constants too, which a join of the nullable side runs only for the rows it reads */
static List *
dim_clauses(const List *rinfos, Relids rels, List *clauses)
{
	foreach_node(RestrictInfo, ri, rinfos)
		if (bms_is_subset(ri->clause_relids, rels) && (!ri->pseudoconstant || bms_is_subset(ri->required_relids, rels)))
			clauses = lappend(clauses, ri->clause);
	return clauses;
}

/*
 * what PostgreSQL computes for the rows of a relation of the dimension rels: its conditions and those of its joins to the others of rels, the document of a JSON_TABLE or XMLTABLE, and
 * the whole sub-select (as planned, or the UNION ALL of an append relation, whose branches are its children), VALUES lists, functions or CTE it scans
 */
static bool
rel_raises(PlannerInfo *root, const RelOptInfo *rel, Relids rels)
{
	RangeTblEntry *rte = root->simple_rte_array[rel->relid];

	return agg_rte_raises_itself(rte) ||
		agg_planned_dim_may_raise(root, (Node *) list_make2(dim_clauses(rel->joininfo, rels, dim_clauses(rel->baserestrictinfo, rels, NIL)), scanned_exprs(rte))) ||
		(rte->rtekind == RTE_SUBQUERY && (rel->subroot != NULL ? agg_planned_query_may_raise(rel->subroot) : agg_planned_dim_may_raise(root, (Node *) rte->subquery)));
}

/* the btree family opf compares lt and rt by a function of a user's: its equality operator, the hash functions a hash join by it calls, or its comparison, which a merge join calls */
static bool
user_btree_pair(Oid opf, Oid lt, Oid rt)
{
	HeapTuple	tup = SearchSysCache1(OPFAMILYOID, ObjectIdGetDatum(opf));
	const bool	btree = HeapTupleIsValid(tup) && ((Form_pg_opfamily) GETSTRUCT(tup))->opfmethod == BTREE_AM_OID;
	const Oid	eq = btree ? get_opfamily_member(opf, lt, rt, BTEqualStrategyNumber) : InvalidOid;
	Oid			lhash = InvalidOid, rhash = InvalidOid;

	if (HeapTupleIsValid(tup))
		ReleaseSysCache(tup);
	if (OidIsValid(eq))
		get_op_hash_functions(eq, &lhash, &rhash);
	return btree && ((OidIsValid(eq) && get_opcode(eq) >= FirstNormalObjectId) || lhash >= FirstNormalObjectId || rhash >= FirstNormalObjectId ||
					 get_opfamily_proc(opf, lt, rt, BTORDER_PROC) >= FirstNormalObjectId);
}

/*
 * PostgreSQL derives an equality of two members of a class within rels, or of one and a constant, from the btree families of the class: a pair of types a family compares by a
 * function of a user's, or a type a user's comparison compares, may raise
 */
static bool
derived_raises(const EquivalenceClass *ec, const List *members, int inside)
{
	if (inside < 2 && (inside == 0 || !ec->ec_has_const)) return false;
	foreach_oid(opf, ec->ec_opfamilies)
		foreach_node(EquivalenceMember, a, members)
			foreach_node(EquivalenceMember, b, members)
				if (user_btree_pair(opf, a->em_datatype, b->em_datatype)) return true;
	foreach_node(EquivalenceMember, em, members)
		if (agg_type_user_compared(em->em_datatype)) return true;
	return false;
}

/*
 * the members within rels of the equivalence classes conditions were merged into (not those of an order or a grouping alone), which PostgreSQL computes for the rows of rels, the
 * conditions merged, and the equalities it derives between them (derived_raises)
 */
static bool
eclasses_raise(PlannerInfo *root, Relids rels)
{
	List	   *clauses = NIL;
	bool		raises = false;

	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		List	   *members = ec->ec_sources != NIL ? sift_ec_parent_members(ec) : NIL;
		int			inside = 0;

		foreach_node(EquivalenceMember, em, members)
			if (!bms_is_empty(em->em_relids) && bms_is_subset(em->em_relids, rels))
				clauses = lappend(clauses, em->em_expr), inside++;
		clauses = dim_clauses(ec->ec_sources, rels, clauses);
		raises |= derived_raises(ec, members, inside);
	}
	return raises || agg_planned_dim_may_raise(root, (Node *) clauses);
}

bool
sift_agg_join_dim_quals_raise(PlannerInfo *root, Relids rels)
{
	int			r = -1;

	if (eclasses_raise(root, rels)) return true;
	while ((r = bms_next_member(rels, r)) >= 0)
		if (root->simple_rel_array[r] != NULL && rel_raises(root, root->simple_rel_array[r], rels))
			return true;
	return false;
}

/* True iff PG path p unconditionally executes dim_rels strictly first and to completion before any other relation or expression can raise or stop early. */
static bool
path_always_read_first(PlannerInfo *root, Path *p, Relids dim_rels, bool need_block)
{
	Path	   *in;

	if (p == NULL || p->param_info != NULL || sift_agg_join_is_sip_path(p))
		return false;
	if ((in = whole_input(p)) != NULL)
		return path_always_read_first(root, in, dim_rels, sift_agg_join_whole_input_block(root, p, need_block));
	if (scan_path(p))
		return bms_equal(rels_of(p), dim_rels) && (!need_block || sift_agg_join_subquery_blocking(root, p));
	if (IsA(p, NestPath))
		return path_always_read_first(root, ((const JoinPath *) p)->outerjoinpath, dim_rels,
									  need_block || sift_agg_join_path_raises(root, ((const JoinPath *) p)->innerjoinpath, ((const JoinPath *) p)->joinrestrictinfo));
	if (IsA(p, HashPath))
	{
		const HashPath *hp = (const HashPath *) p;

		if (!hash_outer_first(hp))
			return path_always_read_first(root, hp->jpath.innerjoinpath, dim_rels, false);
		return path_always_read_first(root, hp->jpath.outerjoinpath, dim_rels,
									  !sift_agg_join_keeps_side(hp->jpath.jointype, true) || need_block ||
									  sift_agg_join_path_raises(root, hp->jpath.innerjoinpath, hp->jpath.joinrestrictinfo));
	}
	if (IsA(p, MergePath) && sift_agg_join_merge_sorts_outer((const MergePath *) p))
		return path_always_read_first(root, ((const JoinPath *) p)->outerjoinpath, dim_rels, false);
	return false;
}

bool
sift_agg_join_dim_always_read(PlannerInfo *root, RelOptInfo *out, Relids dim_rels)
{
	List	   *paths = sift_agg_join_own_paths(root, out);
	const bool	need_block = sift_agg_join_need_block(root);

	if (paths == NIL || bms_membership(dim_rels) != BMS_SINGLETON)
		return false;
	foreach_ptr(Path, p, paths)
		if (!path_always_read_first(root, p, dim_rels, need_block))
			return false;
	return true;
}

static bool
dim_quals_raise_unsafe(AggPlan *p, const SiftAggJoinShape *sh, int d)
{
	const SiftAggJoinDim *jd = &sh->dim[d];
	int			r = -1;

	if (!sift_agg_join_dim_quals_raise(p->root, jd->rels))
		return false;
	if (bms_membership(jd->rels) == BMS_SINGLETON)
		return !sift_agg_join_shape_dim_guards(p->root, p->out, sh, d, &p->xseed->dim[d].guard_dims, &p->xseed->dim[d].guard_any_row);
	if (eclasses_raise(p->root, jd->rels))
		return true;
	while ((r = bms_next_member(jd->rels, r)) >= 0)
		if (r < p->root->simple_rel_array_size && p->root->simple_rel_array[r] != NULL && rel_raises(p->root, p->root->simple_rel_array[r], jd->rels))
		{
			Relids		one = bms_make_singleton(r);

			if (!(sift_agg_join_dim_always_read(p->root, p->out, one) && path_always_read_first(p->root, jd->path, one, false)))
				return true;
		}
	return false;
}

/*
 * the expression of the columns of a dimension that its key is may raise: the node computes it for every row of the dimension before it reads the first fact row. The range of the
 * bounds of periods is NULL where its constructor would raise (agg/join/period.c)
 */
static bool
dim_key_raises(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	bool		raises = false;

	for (int d = 0; d < sh->nd; d++)
		for (int k = 0; k < sh->dim[d].nkeys; k++)
			raises |= sh->dim[d].kexpr[k] != NULL && !sift_star_period(sh->dim[d].mode) && agg_query_expr_may_raise(root->parse, unconstify(Node *, sh->dim[d].kexpr[k]));
	return raises;
}

static bool
probe_raises_unsafe(const AggPlan *p, Relids cut, const SiftAggJoinShape *sh)
{
	int			key_raises = 0, raise_dim = -1;
	bool		has_other = false, filter_raises = agg_planned_rinfos_may_raise(p->root, sh->resid);

	for (int d = 0; d < sh->nd; d++)
	{
		filter_raises |= agg_planned_rinfos_may_raise(p->root, sh->dim[d].on);
		for (int k = 0; k < sh->dim[d].nkeys; k++)
			if (agg_planned_expr_may_raise(p->root, unconstify(Node *, sh->dim[d].probe[k])))
			{
				key_raises++;
				raise_dim = d;
				has_other = sh->nd > 1 || sh->dim[d].nkeys > 1 || sh->dim[d].on != NIL || sh->resid != NIL || sh->dim[d].null_safe[k];
			}
	}
	if (p->root->hasPseudoConstantQuals && (key_raises > 0 || filter_raises || post_join_may_raise(p) || agg_planned_rinfos_may_raise(p->root, sh->fact->baserestrictinfo)))
		return true;
	if (key_raises == 0 && !filter_raises)
		return false;
	if (key_raises == 0)
		return agg_planned_rinfos_may_raise(p->root, sh->fact->baserestrictinfo) ||
			(post_join_may_raise(p) && !sift_agg_join_lateral_arm_post_join_safe(p, sh)) || bms_is_member(sh->fact->relid, cut) ||
			sift_agg_join_probe_empty_reads(p->root, p->out, sh->fact->relid, sh->elem != NULL ? sh->elem->relids : NULL, false) == SAGG_EMPTY_UNKNOWN;
	return key_raises > 1 || (has_other && !sift_agg_join_probe_key_first(p->root, p->out, sh->fact->relid, sh->dim[raise_dim].rels)) ||
		filter_raises || agg_planned_rinfos_may_raise(p->root, sh->fact->baserestrictinfo) ||
		post_join_may_raise(p) || bms_is_member(sh->fact->relid, cut) ||
		sift_agg_join_probe_empty_reads(p->root, p->out, sh->fact->relid, sh->elem != NULL ? sh->elem->relids : NULL, true) == SAGG_EMPTY_UNKNOWN;
}

static bool
virtual_expr_may_raise(PlannerInfo *root, const Node *expr)
{
	return expr != NULL && (root != NULL ? agg_planned_virtual_expr_may_raise(root, unconstify(Node *, expr)) : agg_node_may_raise(unconstify(Node *, expr)));
}

static bool
pre_derive_raises(const AggPlan *p)
{
	if (p->derive_raises)
		return true;
	for (int k = 0; k < p->spec.nderive; k++)
	{
		const SiftAggDerive *d = &p->spec.derive[k];
		SiftAggPgItem it;

		if (d->kind == SVD_ARITH || d->kind == SVD_NUM_EXPR)
			return true;
		if (d->kind == SVD_PG_EXPR && (sift_agg_pgexpr_item(&p->spec, d, &it), virtual_expr_may_raise(p->root, (const Node *) it.expr)))
			return true;
	}
	return false;
}

static bool
post_join_may_raise(const AggPlan *p)
{
	return sift_agg_gen_raises(p->spec.gen_written) || sift_agg_gen_raises(p->spec.genref) || pre_derive_raises(p) ||
		(p->xseed != NULL && p->xseed->jexpr != NIL && virtual_expr_may_raise(p->root, (const Node *) p->xseed->jexpr)) ||
		agg_planned_expr_may_raise(p->root, (Node *) p->spec.filter) ||
		agg_planned_expr_may_raise(p->root, (Node *) p->root->parse->targetList) || agg_planned_expr_may_raise(p->root, p->root->parse->havingQual);
}

static bool
piped_derive_order_unsafe(const AggPlan *p, const SiftAggJoinShape *sh)
{
	const SiftAggExt *x = p->xseed;
	const bool	gen_raises = sift_agg_gen_raises(p->spec.gen_written) || sift_agg_gen_raises(p->spec.genref);

	if (!sift_agg_ext_piped(x))
		return false;
	if (gen_raises && x->jexpr != NIL && virtual_expr_may_raise(p->root, (const Node *) x->jexpr))
		return true;
	for (int d = 0; d < sh->nd; d++)
		if (sift_star_keeps_fact(x->dim[d].mode) && x->on[d] != NIL)
		{
			if (gen_raises || (x->jexpr != NIL && virtual_expr_may_raise(p->root, (const Node *) x->jexpr)) ||
				agg_planned_rinfos_may_raise(p->root, sh->resid) || (x->resid != NIL && virtual_expr_may_raise(p->root, (const Node *) x->resid)))
				return true;
			for (int j = d + 1; j < sh->nd; j++)
			{
				if (dim_raises(p->root, &sh->dim[j]) || (x->on[j] != NIL && virtual_expr_may_raise(p->root, (const Node *) x->on[j])))
					return true;
				for (int k = 0; k < x->dim[j].nkeys; k++)
					if (x->dim[j].kx[k] > 0 && virtual_expr_may_raise(p->root, (const Node *) list_nth(x->kexpr, x->dim[j].kx[k] - 1)))
						return true;
			}
		}
	if (!pre_derive_raises(p))
		return false;
	for (int d = 0; d < sh->nd; d++)
		if ((sh->dim[d].mode != SAGG_J_LEFT_EQUI && sh->dim[d].mode != SAGG_J_RANGE_LEFT) || sh->dim[d].on != NIL)
			return true;
	return !sift_agg_piped_keeps_fact(p) || sh->series != NULL || sh->resid != NIL || sh->splits != NIL;
}

/* when PG's paths are hidden behind CustomPaths, fail closed for MemoizePath->param_exprs only if a non-SubPlan join/EC/lateral param expr may raise */
static bool
rinfos_memoize_may_raise(PlannerInfo *root, const List *rinfos)
{
	bool		raises = false;
	foreach_node(RestrictInfo, ri, rinfos)
		raises |= !ri->pseudoconstant && !IsA(ri->clause, SubPlan) && agg_planned_qual_may_raise(root, (Node *) ri->clause);
	return raises;
}

static bool
memoize_params_may_raise(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	bool		raises = rinfos_memoize_may_raise(root, sh->resid) || rinfos_memoize_may_raise(root, sh->fact->joininfo) ||
		eclasses_raise(root, root->all_baserels) || (sh->series != NULL && agg_planned_expr_may_raise(root, (Node *) sh->series->args));
	if (!raises && sh->series == NULL && sh->elem != NULL && !(raises = rinfos_memoize_may_raise(root, sh->elem->joininfo)) &&
		root->simple_rte_array[sh->elem->relid] != NULL)
		foreach_node(RangeTblFunction, rtf, root->simple_rte_array[sh->elem->relid]->functions)
			raises |= !raises && agg_planned_expr_may_raise(root, IsA(rtf->funcexpr, FuncExpr) ? (Node *) ((const FuncExpr *) rtf->funcexpr)->args : rtf->funcexpr);
	for (int d = 0; !raises && d < sh->nd; d++)
		for (int k = (raises = rinfos_memoize_may_raise(root, sh->dim[d].on) || (sh->dim[d].rel != NULL && rinfos_memoize_may_raise(root, sh->dim[d].rel->joininfo))) ? sh->dim[d].nkeys : 0;
			 k < sh->dim[d].nkeys && !raises; k++)
			raises = agg_planned_expr_may_raise(root, unconstify(Node *, sh->dim[d].probe[k]));
	return raises;
}

bool
sift_agg_join_raise_order_ok(AggPlan *p, const SiftAggJoinShape *sh, Relids cut)
{
	bool		memoize_raises = false, paths_unknown = false;
	Relids		param_rels = out_param_rels(p->root, p->out, sh, cut, &memoize_raises, &paths_unknown);
	bool		raises = p->xseed->probe_empty == SAGG_EMPTY_UNKNOWN || memoize_raises || (paths_unknown && memoize_params_may_raise(p->root, sh)) ||
		raising_unordered(p, sh, cut, param_rels, -1, sh->resid) || raising_reordered(p->root, sh) || fact_probed_raises(p, sh, cut) ||
		sift_agg_join_test_dims_reordered(p, sh) || probe_raises_unsafe(p, cut, sh) || dim_key_raises(p->root, sh) || piped_derive_order_unsafe(p, sh);

	for (int d = 0; d < sh->nd; d++)
	{
		raises |= raising_unordered(p, sh, cut, param_rels, d, sh->dim[d].on) || (!sift_star_preserves_dim(sh->dim[d].mode) && dim_quals_raise_unsafe(p, sh, d)) ||
			(sift_star_filters(sh->dim[d].mode) && agg_planned_rinfos_may_raise(p->root, sh->dim[d].on));
		for (int j = 0; !sift_star_preserves_dim(sh->dim[d].mode) && dim_raises(p->root, &sh->dim[d]) && j < sh->nd; j++)
			raises |= j != d && sift_star_preserves_dim(sh->dim[j].mode);
	}
	bms_free(param_rels);
	return !raises || (sift_agg_arm_refused_rows("single", AGG_REFUSE_JOIN, NULL, p->rel->tuples), agg_refused_at(p, AGG_REFUSE_JOIN, NULL));
}
bool
sift_agg_join_rows_quiet(AggPlan *p, const SiftAggJoinShape *sh)
{
	bool		raises = agg_planned_rinfos_may_raise(p->root, sh->resid);

	for (int d = 0; d < sh->nd; d++)
		raises |= dim_raises(p->root, &sh->dim[d]);
	return !raises || agg_refused_at(p, AGG_REFUSE_JOIN, NULL);
}
