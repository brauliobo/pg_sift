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
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "agg/call_raises.h"
#include "agg/expr/pg.h"
#include "agg/join/pairs.h"
#include "agg/jsonb_check.h"
#include "agg/plan/join.h"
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

/*
 * A CROSS JOIN LATERAL (not LEFT, not under a RIGHT/FULL join) or a correlated EXISTS referencing main dimensions (sh->semi && sh->sub_qual == NULL) drops fact rows whose array is
 * empty, NULL, or filtered by element quals before probing dimensions or testing pre-lateral conditions, whereas PostgreSQL evaluates pre-lateral/main joins and conditions first.
 */
static bool
lateral_drops_raising(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	Relids		after;

	if (sh->elem == NULL || (sh->semi && sh->sub_qual != NULL) || sh->elem_left)
		return false;
	after = post_lateral_rels(root, sh);
	foreach_node(RestrictInfo, ri, sh->resid)
		if (!bms_overlap(ri->clause_relids, after) && agg_node_may_raise((Node *) ri->clause))
			return true;
	for (int d = 0; d < sh->nd; d++)
		if (!bms_overlap(sh->dim[d].rels, after) && dim_raises(&sh->dim[d]))
			return true;
	return false;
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
		case T_AggPath: return ((AggPath *) p)->subpath;
		case T_GroupPath: return ((GroupPath *) p)->subpath;
		case T_GroupingSetsPath: return ((GroupingSetsPath *) p)->subpath;
		case T_WindowAggPath: return ((WindowAggPath *) p)->subpath;
		case T_SortPath: return ((SortPath *) p)->subpath;
		case T_IncrementalSortPath: return ((IncrementalSortPath *) p)->spath.subpath;
		case T_ProjectionPath: return ((ProjectionPath *) p)->subpath;
		case T_ProjectSetPath: return ((ProjectSetPath *) p)->subpath;
		case T_MaterialPath: return ((MaterialPath *) p)->subpath;
		case T_UniquePath: return ((UniquePath *) p)->subpath;
		case T_GatherPath: return ((GatherPath *) p)->subpath;
		case T_GatherMergePath: return ((GatherMergePath *) p)->subpath;
		default: return NULL;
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
	return m->outersortkeys != NIL && sift_merge_outer_presorted(m) == 0;
}

/* true when join p reads all rows of its outer (or inner) side */
static bool
join_side_whole(const Path *p, bool outer)
{
	const JoinPath *jp = (const JoinPath *) p;
	const JoinType jt = jp->jointype;

	if (outer)
		return !IsA(p, MergePath) || merge_sorts_outer((const MergePath *) p) || jt == JOIN_LEFT || jt == JOIN_FULL || jt == JOIN_ANTI;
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

/*
 * the plans of out PostgreSQL may run (before a path of sift is added): its cheapest, each one in an order (a later ORDER BY may take it over a sort of the cheapest), and under a LIMIT or
 * a fraction of its rows (an EXISTS, a cursor) the cheapest to start and the cheapest for that fraction (get_cheapest_fractional_path); NIL when out has none
 */
static List *
own_paths(PlannerInfo *root, RelOptInfo *out)
{
	Path	   *total = NULL, *startup = NULL, *part = NULL;
	List	   *sorted = NIL;
	double		fraction = root->tuple_fraction;

	foreach_ptr(Path, p, out->pathlist)
		if (!IsA(p, CustomPath))
		{
			total = total == NULL || compare_path_costs(p, total, TOTAL_COST) < 0 ? p : total;
			startup = startup == NULL || compare_path_costs(p, startup, STARTUP_COST) < 0 ? p : startup;
			if (p->pathkeys != NIL)
				sorted = lappend(sorted, p);
		}
	if (total == NULL || (root->parse->limitCount == NULL && fraction <= 0.0))
		return total == NULL ? NIL : lcons(total, sorted);
	fraction = fraction >= 1.0 && total->rows > 0 ? Min(fraction / total->rows, 1.0) : fraction;
	foreach_ptr(Path, p, out->pathlist)
		if (!IsA(p, CustomPath) && (part == NULL || compare_fractional_path_costs(p, part, fraction) < 0))
			part = p;
	return list_concat(list_make3(total, startup, part), sorted);
}

Relids
sift_agg_join_cut_rels(PlannerInfo *root, RelOptInfo *out)
{
	List	   *paths = own_paths(root, out);
	Relids		cut = NULL;

	if (paths == NIL)
		return bms_copy(root->all_baserels);
	foreach_ptr(Path, p, paths)
		cut = bms_join(cut, cut_rels(root, p));
	return cut;
}

#define EMPTY_NEVER ((int) SAGG_EMPTY_UNKNOWN + 1)	/* no join of the path is emptied by a dimension of no row */

/* the reads of the fact table two cases give: one when they agree (or one case cannot happen), else unknown */
static int
same_reads(int a, int b)
{
	return a == EMPTY_NEVER ? b : b == EMPTY_NEVER || a == b ? a : SAGG_EMPTY_UNKNOWN;
}

/* the join keeps every row of its side outer (or inner): a side of no row on the other one does not empty it */
static bool
keeps_side(JoinType jt, bool outer)
{
	return outer ? jt == JOIN_LEFT || jt == JOIN_FULL || jt == JOIN_ANTI : jt == JOIN_RIGHT || jt == JOIN_FULL || jt == JOIN_RIGHT_ANTI;
}

/* a hash join reads the first row of its outer side before it builds its table, and ends there when it has none: an outer side cheaper to start than the inner one is to read (ExecHashJoinImpl) */
static bool
hash_outer_first(const HashPath *h)
{
	const JoinType jt = h->jpath.jointype;

	return !keeps_side(jt, false) && !h->jpath.path.parallel_aware &&
		(keeps_side(jt, true) || h->jpath.outerjoinpath->startup_cost < h->jpath.innerjoinpath->total_cost);
}

/* the plain scan of the fact table in the order of the table, its quals tested on each row, which a hash join reads up to the first row they keep */
static bool
fact_seq_scan(const Path *p, Index fact)
{
	return IsA(p, Path) && p->pathtype == T_SeqScan && !p->parallel_aware && p->parent->reloptkind == RELOPT_BASEREL && p->parent->relid == fact;
}

static int	empty_reads(PlannerInfo *root, Path *p, Index fact, Relids elem_rels, bool for_probe, bool key_raises);

/*
 * When for_probe is false: what PostgreSQL reads of the fact table (baserestrictinfo) when an inner/semi dimension has no row.
 * When for_probe is true: what PostgreSQL evaluates join probes or filters on when a dimension has no row (an unparameterized NestPath never runs Join Filter on an empty inner side).
 */
static int
join_empty_reads(PlannerInfo *root, const JoinPath *jp, Index fact, Relids elem_rels, bool for_probe, bool key_raises)
{
	const bool	outer = bms_is_member(fact, rels_of(jp->outerjoinpath));
	Path	   *s = outer ? jp->outerjoinpath : jp->innerjoinpath;
	Path	   *o = outer ? jp->innerjoinpath : jp->outerjoinpath;
	const bool	outer_first = !IsA(jp, HashPath) || hash_outer_first((const HashPath *) jp);
	const bool	keeps_o = keeps_side(jp->jointype, !outer);
	int			in_s;

	if (!outer && !bms_is_member(fact, rels_of(s)))
		return SAGG_EMPTY_UNKNOWN;
	in_s = empty_reads(root, s, fact, elem_rels, for_probe, key_raises);
	if (IsA(jp, NestPath) && outer && elem_rels != NULL && bms_equal(rels_of(o), elem_rels))
		return in_s;
	if (for_probe)
	{
		if (IsA(jp, NestPath))
			return same_reads(in_s, (outer && key_raises && o->param_info != NULL && agg_rinfos_may_raise(o->param_info->ppi_clauses)) ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
		if (IsA(jp, HashPath))
			return same_reads(in_s, (keeps_side(jp->jointype, outer) || (!outer && (keeps_side(jp->jointype, false) || !outer_first))) && key_raises ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
		return same_reads(in_s, key_raises && ((outer && merge_sorts_outer((const MergePath *) jp)) ||
			(!outer && keeps_side(jp->jointype, false) && ((const MergePath *) jp)->innersortkeys != NIL)) ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
	}
	if (keeps_o && in_s != EMPTY_NEVER && in_s != SAGG_EMPTY_ALL)
		return SAGG_EMPTY_UNKNOWN;
	if (keeps_side(jp->jointype, outer))
		return in_s;
	if (outer && outer_first)
		return same_reads(in_s, IsA(jp, NestPath) || (IsA(jp, MergePath) && merge_sorts_outer((const MergePath *) jp)) ? SAGG_EMPTY_ALL :
						  fact_seq_scan(s, fact) ? SAGG_EMPTY_FIRST : SAGG_EMPTY_UNKNOWN);
	if (outer_first || outer)
		return same_reads(in_s, SAGG_EMPTY_NONE);
	return same_reads(in_s, SAGG_EMPTY_ALL);
}

/* what a path of PostgreSQL reads of the fact table when a dimension of an inner join in it has no row */
static int
empty_reads(PlannerInfo *root, Path *p, Index fact, Relids elem_rels, bool for_probe, bool key_raises)
{
	Path	   *in = whole_input(p);
	int			reads;

	if (in != NULL)
	{
		reads = empty_reads(root, in, fact, elem_rels, for_probe, key_raises);
		return (IsA(p, GatherPath) || IsA(p, GatherMergePath)) && reads == SAGG_EMPTY_FIRST ? SAGG_EMPTY_UNKNOWN : reads;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
		return join_empty_reads(root, (const JoinPath *) p, fact, elem_rels, for_probe, key_raises);
	return scan_path(p) ? EMPTY_NEVER : SAGG_EMPTY_UNKNOWN;
}

static SiftAggEmptyReads
empty_reads_of(PlannerInfo *root, const List *paths, Index fact, Relids elem_rels, bool for_probe, bool key_raises)
{
	int			reads = paths == NIL ? SAGG_EMPTY_UNKNOWN : EMPTY_NEVER;

	foreach_ptr(Path, p, paths)
		reads = same_reads(reads, empty_reads(root, p, fact, elem_rels, for_probe, key_raises));
	if (reads == SAGG_EMPTY_FIRST && root->parent_root != NULL)
		return SAGG_EMPTY_UNKNOWN;
	return reads == EMPTY_NEVER ? SAGG_EMPTY_NONE : (SiftAggEmptyReads) reads;
}

/*
 * A sub-select may run again: a hash join run again reads its first outer row only when no earlier run read one (hj_OuterNotEmpty), and every outer row over the hash table it kept, so
 * the rows it reads first depend on the runs before
 */
SiftAggEmptyReads
sift_agg_join_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels)
{
	return empty_reads_of(root, own_paths(root, out), fact, elem_rels, false, false);
}

SiftAggEmptyReads
sift_agg_join_probe_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels, bool key_raises)
{
	return empty_reads_of(root, own_paths(root, out), fact, elem_rels, true, key_raises);
}

List *
sift_agg_join_first_quals(PlannerInfo *root, const RelOptInfo *fact)
{
	List	   *quals = NIL;

	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(root, fact->baserestrictinfo))
		quals = lappend(quals, ri->clause);
	fix_opfuncids((Node *) quals);
	return quals;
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

	if (sf_rels != NULL)
		*sf_rels = NULL;
	if (x == NULL || !x->unnest || x->row_tests || x->elem.semi || x->resid != NIL)
		return false;
	for (int d = 0; d < x->nmain; d++)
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
		if (sf_rels != NULL)
			*sf_rels = bms_add_members(*sf_rels, sh->dim[d].rels);
	}
	return true;
}

/* True if path p only places fact_relid in cut via parameterized single-rel scans whose outer relids are a non-empty subset of sf_rels and sf_rels are all joined on enclosing NestPath outer sides. */
static bool
fact_cut_params(PlannerInfo *root, Path *p, Index fact_relid, Relids sf_rels, Relids outer_rels, bool *seen_param, bool *seen_unparam)
{
	Path	   *in = whole_input(p);

	if (p->param_info != NULL)
	{
		if (!bms_is_member(fact_relid, rels_of(p)))
			return true;
		if (bms_membership(rels_of(p)) != BMS_SINGLETON || bms_is_empty(p->param_info->ppi_req_outer) ||
			!bms_is_subset(p->param_info->ppi_req_outer, sf_rels) || !bms_is_subset(sf_rels, outer_rels))
			return false;
		return (*seen_param = true);
	}
	if (in != NULL)
		return fact_cut_params(root, in, fact_relid, sf_rels, outer_rels, seen_param, seen_unparam);
	if (scan_path(p))
		return (*seen_unparam |= bms_is_member(fact_relid, rels_of(p))), true;
	if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
	{
		foreach_ptr(Path, sub, IsA(p, AppendPath) ? ((AppendPath *) p)->subpaths : ((MergeAppendPath *) p)->subpaths)
			if (!fact_cut_params(root, sub, fact_relid, sf_rels, outer_rels, seen_param, seen_unparam))
				return false;
		return true;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
	{
		const JoinPath *jp = (JoinPath *) p;
		Relids		in_outer = IsA(p, NestPath) && bms_is_member(fact_relid, rels_of(jp->innerjoinpath)) ?
			bms_union(outer_rels, rels_of(jp->outerjoinpath)) : outer_rels;

		return !((!join_side_whole(p, true) && bms_is_member(fact_relid, rels_of(jp->outerjoinpath))) ||
				 (!join_side_whole(p, false) && bms_is_member(fact_relid, rels_of(jp->innerjoinpath)))) &&
			fact_cut_params(root, jp->outerjoinpath, fact_relid, sf_rels, outer_rels, seen_param, seen_unparam) &&
			fact_cut_params(root, jp->innerjoinpath, fact_relid, sf_rels, in_outer, seen_param, seen_unparam);
	}
	return !IS_UPPER_REL(p->parent) && !bms_is_member(fact_relid, rels_of(p));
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
sorted_beaten(PlannerInfo *root, RelOptInfo *out, const Path *s, List *winners)
{
	const EquivalenceClass *ec = s->pathkeys != NIL ? linitial_node(PathKey, s->pathkeys)->pk_eclass : NULL;
	const bool	unused = ec != NULL && !pk_ec_in(root->window_pathkeys, ec) && !pk_ec_in(root->distinct_pathkeys, ec) &&
		!pk_ec_in(root->sort_pathkeys, ec) && !pk_ec_in(root->group_pathkeys, ec) && !pk_ec_in(root->query_pathkeys, ec);

	foreach_ptr(Path, q, winners)
		if (q->total_cost * 1.02 <= s->total_cost && (q->parallel_safe || !s->parallel_safe || !out->consider_parallel) &&
			(unused || pathkeys_contained_in(s->pathkeys, q->pathkeys) ||
			 ((root->window_pathkeys == NIL || pathkeys_contained_in(root->window_pathkeys, q->pathkeys)) &&
			  (root->distinct_pathkeys == NIL || pathkeys_contained_in(root->distinct_pathkeys, q->pathkeys)) &&
			  (root->sort_pathkeys == NIL || pathkeys_contained_in(root->sort_pathkeys, q->pathkeys)) &&
			  (root->group_pathkeys == NIL || pathkeys_contained_in(root->group_pathkeys, q->pathkeys)) &&
			  (root->query_pathkeys == NIL || pathkeys_contained_in(root->query_pathkeys, q->pathkeys)))))
			return true;
	return false;
}

static bool
cut_param_rels_match(PlannerInfo *root, RelOptInfo *out, Index fact_relid, Relids sf_rels)
{
	List	   *paths = own_paths(root, out), *param = NIL, *unparam = NIL;

	if (paths == NIL || bms_is_empty(sf_rels))
		return false;
	foreach_ptr(Path, path, paths)
	{
		bool		p = false, u = false;

		if (!fact_cut_params(root, path, fact_relid, sf_rels, NULL, &p, &u) || (p && u) || (path == (Path *) linitial(paths) && (!p || u)))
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
unparam_cut_safe(PlannerInfo *root, RelOptInfo *out, Index fact_relid, Relids elem_rels, SiftAggEmptyReads *reads_out)
{
	List	   *paths = own_paths(root, out), *unparam = NIL, *par_u = NIL;
	Path	   *cheapest_par = NULL;
	int			r, pr;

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
			if (!IsA(p, CustomPath))
			{
				if (cheapest_par == NULL || compare_path_costs(p, cheapest_par, TOTAL_COST) < 0)
					cheapest_par = p;
				if (!bms_is_member(fact_relid, cut_rels(root, p)))
					par_u = lappend(par_u, p);
			}
		if (cheapest_par != NULL && bms_is_member(fact_relid, cut_rels(root, cheapest_par)))
			return false;
		foreach_ptr(Path, p, out->partial_pathlist)
			if (!IsA(p, CustomPath) && p->pathkeys != NIL && bms_is_member(fact_relid, cut_rels(root, p)) && !sorted_beaten(root, out, p, par_u))
				return false;
	}
	r = empty_reads_of(root, unparam, fact_relid, elem_rels, false, false);
	if (cheapest_par != NULL)
		pr = empty_reads(root, cheapest_par, fact_relid, elem_rels, false, false),
			r = same_reads(r, pr == SAGG_EMPTY_FIRST ? SAGG_EMPTY_UNKNOWN : pr == EMPTY_NEVER ? SAGG_EMPTY_NONE : pr);
	*reads_out = (SiftAggEmptyReads) r;
	return true;
}

static bool
fact_probed_raises(AggPlan *p, const SiftAggJoinShape *sh, Relids cut)
{
	PlannerInfo *root = p->root;
	RelOptInfo *out = p->out;
	const RelOptInfo *fact = sh->fact;
	bool		nontest = false, tests = false;
	Relids		elem_rels = sh->elem != NULL ? sh->elem->relids : NULL;
	SiftAggEmptyReads reads = SAGG_EMPTY_NONE;

	foreach_node(RestrictInfo, ri, fact->baserestrictinfo)
	{
		if (ri->pseudoconstant)
			continue;
		if (sift_agg_unnest_test_ri(p, ri))
			tests |= contain_subplans((Node *) ri->clause) || agg_planned_expr_may_raise(root, (Node *) ri->clause);
		else if (agg_planned_expr_may_raise(root, sift_agg_strip_safe_json_casts(p, (Node *) ri->clause)))
			nontest = true;
	}
	if (sift_agg_unnest_where_order_unsafe(p, fact->baserestrictinfo))
		return true;
	if (!nontest && !tests)
	{
		if (p->xseed != NULL)
			p->xseed->quals_first = false, p->xseed->empty_reads = SAGG_EMPTY_NONE;
		return false;
	}
	reads = sift_agg_join_empty_reads(root, out, fact->relid, elem_rels);
	if (bms_is_member(fact->relid, cut))
	{
		Relids		sf_rels = NULL;

		if (star_filter_covers_cut(p, sh, &sf_rels) &&
			((!nontest && tests) ||
			 (p->ops != NULL && p->ops->jsonb != NULL && p->ops->jsonb->unnest_raise_rows &&
			  (p->spec.indexqual == NIL || !agg_planned_expr_may_raise(root, sift_agg_strip_safe_json_casts(p, (Node *) p->spec.indexqual))) &&
			  cut_param_rels_match(root, out, fact->relid, sf_rels))))
		{
			p->xseed->quals_first = false;
			p->xseed->empty_reads = (!nontest || reads == SAGG_EMPTY_NONE) ? SAGG_EMPTY_NONE : SAGG_EMPTY_ALL;
			return false;
		}
		if (p->xseed == NULL || !unparam_cut_safe(root, out, fact->relid, elem_rels, &reads))
			return true;
		p->xseed->quals_first = true, p->xseed->empty_reads = reads;
		if (reads == SAGG_EMPTY_FIRST && p->xseed->first_quals == NIL)
			p->xseed->first_quals = sift_agg_join_first_quals(root, fact);
	}
	return reads == SAGG_EMPTY_UNKNOWN ||
		(reads == SAGG_EMPTY_FIRST && alternative_subplan((Node *) sift_agg_join_first_quals(root, fact), NULL));
}

bool
sift_agg_join_fact_probed_raises(PlannerInfo *root, RelOptInfo *out, Relids cut, const RelOptInfo *fact)
{
	bool		raises = false;
	SiftAggEmptyReads reads = SAGG_EMPTY_NONE;

	foreach_node(RestrictInfo, ri, fact->baserestrictinfo)
		raises |= !ri->pseudoconstant && agg_node_may_raise((Node *) ri->clause);
	if (raises)
		reads = sift_agg_join_empty_reads(root, out, fact->relid, NULL);
	return raises && (bms_is_member(fact->relid, cut) || reads == SAGG_EMPTY_UNKNOWN ||
					  (reads == SAGG_EMPTY_FIRST && alternative_subplan((Node *) sift_agg_join_first_quals(root, fact), NULL)));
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
	bool		raises = false;

	foreach_oid(opf, ec->ec_opfamilies)
		foreach_node(EquivalenceMember, a, members)
			foreach_node(EquivalenceMember, b, members)
				raises |= user_btree_pair(opf, a->em_datatype, b->em_datatype);
	foreach_node(EquivalenceMember, em, members)
		raises |= agg_type_user_compared(em->em_datatype);
	return raises && (inside >= 2 || (inside == 1 && ec->ec_has_const));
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
	bool		raises = eclasses_raise(root, rels);
	int			r = -1;

	while ((r = bms_next_member(rels, r)) >= 0)
		raises |= root->simple_rel_array[r] != NULL && rel_raises(root, root->simple_rel_array[r], rels);
	return raises;
}

/* True iff PG path p unconditionally executes dim_rels strictly first and to completion before any other relation or expression can raise or stop early. */
static bool
path_always_read_first(PlannerInfo *root, Path *p, Relids dim_rels, bool need_block)
{
	Path	   *in;

	if (p == NULL || p->param_info != NULL)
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
									  !keeps_side(hp->jpath.jointype, true) || need_block ||
									  sift_agg_join_path_raises(root, hp->jpath.innerjoinpath, hp->jpath.joinrestrictinfo));
	}
	if (IsA(p, MergePath) && merge_sorts_outer((const MergePath *) p))
		return path_always_read_first(root, ((const JoinPath *) p)->outerjoinpath, dim_rels, false);
	return false;
}

bool
sift_agg_join_dim_always_read(PlannerInfo *root, RelOptInfo *out, Relids dim_rels)
{
	List	   *paths = own_paths(root, out);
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
probe_raises_unsafe(PlannerInfo *root, RelOptInfo *out, Relids cut, const SiftAggJoinShape *sh)
{
	bool		key_raises = false, filter_raises = agg_rinfos_may_raise(sh->resid);

	for (int d = 0; d < sh->nd; d++)
	{
		filter_raises |= agg_rinfos_may_raise(sh->dim[d].on);
		for (int k = 0; k < sh->dim[d].nkeys; k++)
			key_raises |= agg_node_may_raise(unconstify(Node *, sh->dim[d].probe[k]));
	}
	if (!key_raises && !filter_raises)
		return false;
	return bms_is_member(sh->fact->relid, cut) ||
		sift_agg_join_probe_empty_reads(root, out, sh->fact->relid, sh->elem != NULL ? sh->elem->relids : NULL, key_raises) == SAGG_EMPTY_UNKNOWN;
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
				agg_rinfos_may_raise(sh->resid) || (x->resid != NIL && virtual_expr_may_raise(p->root, (const Node *) x->resid)))
				return true;
			for (int j = d + 1; j < sh->nd; j++)
			{
				if (dim_raises(&sh->dim[j]) || (x->on[j] != NIL && virtual_expr_may_raise(p->root, (const Node *) x->on[j])))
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

bool
sift_agg_join_raise_order_ok(AggPlan *p, const SiftAggJoinShape *sh, Relids cut)
{
	bool		raises = raising_unordered(p->root, sh->resid) || raising_reordered(p->root, sh) || fact_probed_raises(p, sh, cut) ||
		probe_raises_unsafe(p->root, p->out, cut, sh) || dim_key_raises(p->root, sh) || piped_derive_order_unsafe(p, sh);

	for (int d = 0; d < sh->nd; d++)
	{
		raises |= raising_unordered(p->root, sh->dim[d].on) || (!sift_star_preserves_dim(sh->dim[d].mode) && dim_quals_raise_unsafe(p, sh, d)) ||
			(sift_star_filters(sh->dim[d].mode) && agg_rinfos_may_raise(sh->dim[d].on));
		for (int j = 0; !sift_star_preserves_dim(sh->dim[d].mode) && dim_raises(&sh->dim[d]) && j < sh->nd; j++)
			raises |= j != d && sift_star_preserves_dim(sh->dim[j].mode);
	}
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
