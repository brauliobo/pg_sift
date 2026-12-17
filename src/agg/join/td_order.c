/*
 * agg/join/td_order.c - orders main dimensions around a single raising test_dim EXISTS probe and refuses unsafe test_dim error orderings (agg/join/pairs.h).
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"

#include "agg/exists_plan.h"
#include "agg/join/pairs.h"
#include "agg/jsonb_check.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/star/star.h"

typedef struct TdWalk
{
	bool		found;
	bool		unsafe;
	bool		multi_empty_none;
	Relids		ppi_outer;
	Relids		below_rels;
	Relids		above_rels;
	Relids		empty_none_rels;
	Relids		empty_any_row_rels;
	Relids		empty_all_rels;
	List	   *resid_above;
	List	   *resid_below;
} TdWalk;

typedef enum TdEmptyKind
{
	TD_EMPTY_SAFE = 0,
	TD_EMPTY_ALL,
	TD_EMPTY_NONE,
	TD_EMPTY_UNSAFE
} TdEmptyKind;

static bool
test_dim_may_raise(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggExistsTestDim *td)
{
	const Expr *arr = td->rte.array;
	const char *want = (td->rte.fn == SAGG_E_ELEMS_TEXT || td->rte.fn == SAGG_E_MEMBERS) ? "array" :
		(td->rte.fn == SAGG_E_EACH || td->rte.fn == SAGG_E_EACH_TEXT || td->rte.fn == SAGG_E_OBJECT_KEYS) ? "object" : NULL;

	if (agg_planned_expr_may_raise(root, (Node *) arr))
		return true;
	if (td->rte.fn == SAGG_E_UNNEST)
		return false;
	return want == NULL || !sift_agg_jsonb_expr_typeof_checked(root, sh->fact, sh->fact->relid, arr, want);
}

static Relids
clean_rels_of(PlannerInfo *root, const Path *p, const SiftAggJoinShape *sh)
{
	Relids		r = sift_agg_join_rels_of(p);

	r = bms_del_members(r, sh->fact->relids);
	if (sh->elem != NULL)
		r = bms_del_members(r, sh->elem->relids);
	if (root->outer_join_rels != NULL)
		r = bms_del_members(r, root->outer_join_rels);
	return r;
}

static bool
rinfo_list_member(const List *rinfos, const RestrictInfo *target)
{
	bool		found = false;

	foreach_node(RestrictInfo, r, rinfos)
		found |= r == target || equal(r->clause, target->clause);
	return found;
}

static bool
join_non_elem_resid(const JoinPath *jp, const SiftAggJoinShape *sh, List **list_out)
{
	bool		has = false;

	foreach_node(RestrictInfo, sri, sh->resid)
		if ((sh->elem == NULL || !bms_is_member(sh->elem->relid, sri->clause_relids)) &&
			rinfo_list_member(jp->joinrestrictinfo, sri))
		{
			has = true;
			if (list_out != NULL)
				*list_out = list_append_unique_ptr(*list_out, sri);
		}
	return has;
}

static const SiftAggJoinDim *
find_single_dim(const SiftAggJoinShape *sh, Relids co)
{
	for (int d = 0; d < sh->nmain; d++)
		if (bms_equal(sh->dim[d].rels, co))
			return &sh->dim[d];
	return NULL;
}

static TdEmptyKind
above_join_empty(PlannerInfo *root, const SiftAggJoinShape *sh, const JoinPath *jp, bool td_outer,
				 const Path *other, Relids co, bool *any_row_out)
{
	const bool	provably_non_empty = other->param_info == NULL && sift_agg_join_dim_provably_non_empty(root, jp, co);

	*any_row_out = false;
	if (sift_agg_join_keeps_side(jp->jointype, td_outer))
		return TD_EMPTY_SAFE;
	if (IsA(jp, NestPath))
	{
		if (td_outer)
			return TD_EMPTY_ALL;
		*any_row_out = true;
		return provably_non_empty ? TD_EMPTY_SAFE : TD_EMPTY_NONE;
	}
	if (IsA(jp, HashPath))
	{
		const HashPath *hp = (const HashPath *) jp;
		const bool	outer_first = sift_agg_join_hash_outer_first(hp);

		if (td_outer)
		{
			const SiftAggJoinDim *jd;

			if (provably_non_empty)
				return TD_EMPTY_SAFE;
			jd = find_single_dim(sh, co);
			if (outer_first || jd == NULL || !sift_agg_join_strict_clauses_cover(root, jd, hp->path_hashclauses, true))
				return TD_EMPTY_UNSAFE;
			*any_row_out = sift_agg_join_keeps_side(jp->jointype, false);
			return TD_EMPTY_NONE;
		}
		if (!outer_first || (other->param_info == NULL && sift_agg_dim_provably_non_empty(root, co, true)))
			return TD_EMPTY_ALL;
		*any_row_out = true;
		return TD_EMPTY_NONE;
	}
	if (IsA(jp, MergePath))
	{
		const MergePath *mp = (const MergePath *) jp;
		const SiftAggJoinDim *jd;

		if (td_outer)
			return sift_agg_join_merge_sorts_outer(mp) ? TD_EMPTY_ALL : TD_EMPTY_UNSAFE;
		if (mp->innersortkeys == NIL || mp->path_mergeclauses == NIL)
			return TD_EMPTY_UNSAFE;
		if (provably_non_empty)
			return TD_EMPTY_SAFE;
		jd = find_single_dim(sh, co);
		if (jd == NULL || !sift_agg_join_strict_clauses_cover(root, jd, mp->path_mergeclauses, false))
			return TD_EMPTY_UNSAFE;
		return TD_EMPTY_NONE;
	}
	return TD_EMPTY_UNSAFE;
}

static void
merge_td_walk(TdWalk *dst, const TdWalk *src)
{
	dst->unsafe |= src->unsafe;
	dst->multi_empty_none |= src->multi_empty_none;
	dst->below_rels = bms_add_members(dst->below_rels, src->below_rels);
	dst->above_rels = bms_add_members(dst->above_rels, src->above_rels);
	dst->empty_none_rels = bms_add_members(dst->empty_none_rels, src->empty_none_rels);
	dst->empty_any_row_rels = bms_add_members(dst->empty_any_row_rels, src->empty_any_row_rels);
	dst->empty_all_rels = bms_add_members(dst->empty_all_rels, src->empty_all_rels);
	foreach_ptr(RestrictInfo, sri, src->resid_above)
		dst->resid_above = list_append_unique_ptr(dst->resid_above, sri);
	foreach_ptr(RestrictInfo, sri, src->resid_below)
		dst->resid_below = list_append_unique_ptr(dst->resid_below, sri);
}

static void
walk_td_path(PlannerInfo *root, const Path *p, const SiftAggJoinShape *sh, const RestrictInfo *ri, TdWalk *w)
{
	const Path *in = p != NULL ? (IsA(p, MemoizePath) ? ((const MemoizePath *) p)->subpath : sift_agg_join_whole_input(unconstify(Path *, p))) : NULL;

	*w = (TdWalk) {0};
	if (p == NULL)
		return;
	if (in != NULL)
	{
		walk_td_path(root, in, sh, ri, w);
		return;
	}
	if (sift_agg_join_scan_path(p))
	{
		if (p->parent == sh->fact)
			w->found = rinfo_list_member(p->parent->baserestrictinfo, ri);
		if (p->param_info != NULL)
		{
			if (!w->found)
				w->found = rinfo_list_member(p->param_info->ppi_clauses, ri);
			foreach_node(RestrictInfo, sri, sh->resid)
				if ((sh->elem == NULL || !bms_is_member(sh->elem->relid, sri->clause_relids)) &&
					rinfo_list_member(p->param_info->ppi_clauses, sri))
				{
					if (w->found)
						w->unsafe = true;
					else
						w->resid_below = list_append_unique_ptr(w->resid_below, sri);
				}
		}
		if (w->found)
		{
			if (p->param_info != NULL)
				w->ppi_outer = bms_copy(p->param_info->ppi_req_outer);
			w->below_rels = clean_rels_of(root, p, sh);
		}
		return;
	}
	if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
	{
		bool		first = true;

		foreach_ptr(Path, sub, IsA(p, AppendPath) ? ((const AppendPath *) p)->subpaths : ((const MergeAppendPath *) p)->subpaths)
		{
			TdWalk		sw;

			walk_td_path(root, sub, sh, ri, &sw);
			merge_td_walk(w, &sw);
			if (first)
			{
				w->found = sw.found;
				w->ppi_outer = sw.ppi_outer;
				first = false;
			}
			else
			{
				if (w->found != sw.found)
					w->unsafe = true;
				w->ppi_outer = bms_add_members(w->ppi_outer, sw.ppi_outer);
				bms_free(sw.ppi_outer);
			}
		}
		return;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
	{
		const JoinPath *jp = (const JoinPath *) p;
		TdWalk		wo, wi;
		Relids		or, ir;
		bool		has_resid;

		walk_td_path(root, jp->outerjoinpath, sh, ri, &wo);
		walk_td_path(root, jp->innerjoinpath, sh, ri, &wi);
		merge_td_walk(w, &wo);
		merge_td_walk(w, &wi);
		if (w->unsafe || (wo.found && wi.found))
		{
			w->unsafe = true;
			w->found = wo.found || wi.found;
			bms_free(wo.ppi_outer);
			bms_free(wi.ppi_outer);
			return;
		}
		w->found = wo.found || wi.found;
		or = sift_agg_join_rels_of(jp->outerjoinpath);
		ir = sift_agg_join_rels_of(jp->innerjoinpath);
		if (!w->found)
		{
			w->found = rinfo_list_member(jp->joinrestrictinfo, ri);
			has_resid = join_non_elem_resid(jp, sh, w->found ? NULL : &w->resid_below);
			if (w->found)
			{
				if ((sh->elem != NULL && (bms_overlap(or, sh->elem->relids) || bms_overlap(ir, sh->elem->relids))) ||
					has_resid || jp->jointype == JOIN_ANTI || jp->jointype == JOIN_RIGHT_ANTI || jp->jointype == JOIN_RIGHT)
					w->unsafe = true;
				else
				{
					Relids		co = clean_rels_of(root, jp->outerjoinpath, sh);
					Relids		ci = clean_rels_of(root, jp->innerjoinpath, sh);

					w->below_rels = bms_add_members(w->below_rels, co);
					w->below_rels = bms_add_members(w->below_rels, ci);
					bms_free(co);
					bms_free(ci);
				}
			}
		}
		else if (!bms_is_empty(wo.ppi_outer) || !bms_is_empty(wi.ppi_outer))
		{
			if (wi.found && !bms_is_empty(wi.ppi_outer) && IsA(p, NestPath) &&
				jp->jointype != JOIN_ANTI && jp->jointype != JOIN_RIGHT_ANTI && jp->jointype != JOIN_RIGHT &&
				jp->jointype != JOIN_FULL && bms_overlap(wi.ppi_outer, or))
			{
				has_resid = join_non_elem_resid(jp, sh, NULL);
				if ((sh->elem != NULL && bms_overlap(or, sh->elem->relids)) || has_resid)
					w->unsafe = true;
				else
				{
					Relids		co = clean_rels_of(root, jp->outerjoinpath, sh);

					w->below_rels = bms_add_members(w->below_rels, co);
					bms_free(co);
					w->ppi_outer = bms_difference(wi.ppi_outer, or);
				}
			}
			else if (wo.found && !bms_is_empty(wo.ppi_outer) && IsA(p, NestPath) &&
					 sh->elem != NULL && bms_equal(ir, sh->elem->relids) &&
					 !join_non_elem_resid(jp, sh, NULL))
			{
				w->ppi_outer = bms_copy(wo.ppi_outer);
			}
			else
				w->unsafe = true;
		}
		else if (!(IsA(p, NestPath) && wo.found && sh->elem != NULL && bms_equal(ir, sh->elem->relids)))
		{
			const Path *other = wo.found ? jp->innerjoinpath : jp->outerjoinpath;
			const Path *tested = wo.found ? jp->outerjoinpath : jp->innerjoinpath;
			Relids		co = clean_rels_of(root, other, sh);
			bool		any_row = false;
			TdEmptyKind ek = above_join_empty(root, sh, jp, wo.found, other, co, &any_row);

			has_resid = join_non_elem_resid(jp, sh, &w->resid_above);
			if (ek == TD_EMPTY_UNSAFE || (ri == sh->sub_qual && tested->param_info != NULL))
				w->unsafe = true;
			else if (ek == TD_EMPTY_NONE)
			{
				w->empty_none_rels = bms_add_members(w->empty_none_rels, co);
				if (any_row)
					w->empty_any_row_rels = bms_add_members(w->empty_any_row_rels, co);
				if (find_single_dim(sh, co) == NULL)
					w->multi_empty_none = true;
			}
			else if (ek == TD_EMPTY_ALL)
				w->empty_all_rels = bms_add_members(w->empty_all_rels, co);
			w->above_rels = bms_add_members(w->above_rels, co);
			(void) has_resid;
			bms_free(co);
		}
		bms_free(wo.ppi_outer);
		bms_free(wi.ppi_outer);
		bms_free(or);
		bms_free(ir);
	}
}

static bool
dim_depends_on(PlannerInfo *root, const SiftAggJoinDim *d, Relids rels)
{
	for (int k = 0; k < d->nkeys; k++)
		if (bms_overlap(pull_varnos(root, unconstify(Node *, d->probe[k])), rels))
			return true;
	foreach_node(RestrictInfo, ri, d->on)
		if (bms_overlap(ri->clause_relids, rels))
			return true;
	return false;
}

static List *
td_paths(PlannerInfo *root, RelOptInfo *upper, RelOptInfo *out)
{
	List	   *kept = NIL;

	if (upper != NULL && root->parse->limitCount == NULL && root->tuple_fraction <= 0.0)
	{
		foreach_ptr(Path, p, upper->pathlist)
			if (!sift_agg_join_has_custom_path(p))
				kept = lappend(kept, p);
		if (upper->consider_parallel && upper->partial_pathlist != NIL)
			foreach_ptr(Path, p, upper->partial_pathlist)
				if (!sift_agg_join_has_custom_path(p))
					kept = lappend(kept, p);
		if (kept != NIL)
			return kept;
	}
	kept = sift_agg_join_guard_paths(root, out);
	if (out != NULL && out->consider_parallel && out->partial_pathlist != NIL)
		foreach_ptr(Path, p, out->partial_pathlist)
			if (!sift_agg_join_has_custom_path(p))
				kept = lappend(kept, p);
	return kept;
}

static bool
preserved_exists_order(PlannerInfo *root, RelOptInfo *upper, RelOptInfo *out, SiftAggJoinShape *sh)
{
	const int	ci = sift_agg_join_closing_dim(sh);
	List	   *paths = td_paths(root, upper, out);
	Relids		preserved, below_expected = NULL;
	Path	   *cheapest = NULL;
	bool		seen = false, skip_empty = false, skip_nulls = false;

	if (ci < 0 || sh->dim[ci].mode != SAGG_J_RIGHT_EQUI || paths == NIL || sh->dim[ci].on != NIL ||
		root->parent_root != NULL || root->parse->limitCount != NULL || root->tuple_fraction > 0.0)
		return false;
	preserved = sh->dim[ci].rels;
	for (int d = 0; d < ci; d++)
		below_expected = bms_add_members(below_expected, sh->dim[d].rels);
	if (upper != NULL && upper->partial_pathlist == NIL && root->parse->sortClause == NIL && root->parse->distinctClause == NIL && !root->parse->hasWindowFuncs)
		foreach_ptr(Path, path, upper->pathlist)
			if (!sift_agg_join_has_custom_path(path) && (cheapest == NULL || compare_path_costs(path, cheapest, TOTAL_COST) < 0))
				cheapest = path;
	foreach_ptr(Path, path, paths)
	{
		TdWalk		w;
		bool		empty, nulls;

		if (cheapest != NULL && compare_path_costs(path, cheapest, TOTAL_COST) > 0)
			continue;
		walk_td_path(root, path, sh, sh->sub_qual, &w);
		if (!w.found || w.unsafe || !bms_is_empty(w.ppi_outer) || !bms_equal(w.below_rels, below_expected) ||
			!bms_equal(w.above_rels, preserved))
		{
			bms_free(below_expected);
			return false;
		}
		empty = bms_equal(w.empty_none_rels, preserved);
		nulls = empty && bms_is_empty(w.empty_any_row_rels);
		if (seen && (empty != skip_empty || nulls != skip_nulls))
		{
			bms_free(below_expected);
			return false;
		}
		seen = true;
		skip_empty = empty;
		skip_nulls = nulls;
	}
	bms_free(below_expected);
	sh->td_empty_none = skip_empty ? UINT32_C(1) << ci : 0;
	sh->td_empty_any_row = skip_empty && !skip_nulls ? sh->td_empty_none : 0;
	return seen;
}

bool
sift_agg_preserved_exists_reads(AggPlan *p, const SiftAggJoinShape *sh, bool fact_raises)
{
	SiftAggExt *x = p->xseed;

	x->quals_first = false;
	x->empty_reads = sh->td_empty_none != 0 ? SAGG_EMPTY_NONE : SAGG_EMPTY_ALL;
	x->dim_empty_none = sh->td_empty_none;
	x->dim_null_skips_fact = sh->td_empty_none & ~sh->td_empty_any_row;
	return fact_raises;
}

typedef struct TdSched
{
	SiftAggExistsTestDim *td;
	Relids		below,
				above,
				empty_none,
				empty_any_row,
				empty_all;
	List	   *res_above,
			   *res_below;
	uint32		pre_mask;
	bool		has_post_drop;
} TdSched;

static bool
topo_sort_main_dims(int nmain, const uint32 *after, int *order, int *pos)
{
	int			indeg[SIFT_STAR_MAX_DIMS] = {0};
	bool		used[SIFT_STAR_MAX_DIMS] = {0};
	int			n = 0;

	for (int a = 0; a < nmain; a++)
		for (int b = 0; b < nmain; b++)
			if ((after[a] >> b) & 1)
				indeg[b]++;
	while (n < nmain)
	{
		int			pick = -1;

		for (int d = 0; d < nmain; d++)
			if (!used[d] && indeg[d] == 0)
			{
				pick = d;
				break;
			}
		if (pick < 0)
			return false;
		used[pick] = true;
		pos[pick] = n;
		order[n++] = pick;
		for (int b = 0; b < nmain; b++)
			if ((after[pick] >> b) & 1)
				indeg[b]--;
	}
	return true;
}

bool
sift_agg_join_prep_test_dim(PlannerInfo *root, RelOptInfo *upper, RelOptInfo *out, SiftAggJoinShape *sh, bool *need_split)
{
	List	   *raising_tds = NIL;
	List	   *paths;
	TdSched		sched[SIFT_AGG_XTESTS];
	int			nt = 0;
	bool		any_post_drop = false;
	uint32		after[SIFT_STAR_MAX_DIMS] = {0};
	int			order[SIFT_STAR_MAX_DIMS];
	int			pos[SIFT_STAR_MAX_DIMS];
	int			min_stage = sh->nmain;

	*need_split = false;
	sh->td_split = false;
	sh->td_bad = false;
	sh->td_after = sh->nmain;
	sh->td_empty_none = 0;
	sh->td_empty_any_row = 0;
	if (sift_agg_join_preserved_exists(sh))
		return !(sh->td_bad = !preserved_exists_order(root, upper, out, sh));
	if (sh->test_dims == NIL)
		return true;
	foreach_ptr(SiftAggExistsTestDim, tdi, sh->test_dims)
	{
		tdi->stage = sh->nmain;
		if (tdi->ri != NULL && test_dim_may_raise(root, sh, tdi) && !bms_is_subset(tdi->ri->required_relids, sh->fact->relids))
			raising_tds = lappend(raising_tds, tdi);
	}
	if (raising_tds == NIL)
		return true;
	paths = td_paths(root, upper, out);
	if (paths == NIL || list_length(raising_tds) > SIFT_AGG_XTESTS)
	{
		list_free(raising_tds);
		sh->td_bad = true;
		return false;
	}
	foreach_ptr(SiftAggExistsTestDim, td, raising_tds)
	{
		TdSched    *ts = &sched[nt++];
		Relids		first_empty_none = NULL,
					first_empty_any_row = NULL,
					post_rels = NULL;
		bool		empty_disagree = false,
					multi_empty_none = false,
					has_unsafe = false,
					first_walk = true;

		memset(ts, 0, sizeof(*ts));
		ts->td = td;
		foreach_ptr(Path, path, paths)
		{
			TdWalk		w;

			walk_td_path(root, path, sh, td->ri, &w);
			if (!w.found || !bms_is_empty(w.ppi_outer) || (w.unsafe && sh->split_semi))
			{
				bms_free(w.ppi_outer);
				list_free(raising_tds);
				sh->td_bad = true;
				return false;
			}
			has_unsafe |= w.unsafe;
			if (first_walk)
			{
				first_empty_none = bms_copy(w.empty_none_rels);
				first_empty_any_row = bms_copy(w.empty_any_row_rels);
				first_walk = false;
			}
			else if (!bms_equal(w.empty_none_rels, first_empty_none) ||
					 !bms_equal(w.empty_any_row_rels, first_empty_any_row))
				empty_disagree = true;
			multi_empty_none |= w.multi_empty_none;
			ts->below = bms_add_members(ts->below, w.below_rels);
			ts->above = bms_add_members(ts->above, w.above_rels);
			ts->empty_none = bms_add_members(ts->empty_none, w.empty_none_rels);
			ts->empty_any_row = bms_add_members(ts->empty_any_row, w.empty_any_row_rels);
			ts->empty_all = bms_add_members(ts->empty_all, w.empty_all_rels);
			foreach_ptr(RestrictInfo, sri, w.resid_above)
				ts->res_above = list_append_unique_ptr(ts->res_above, sri);
			foreach_ptr(RestrictInfo, sri, w.resid_below)
				ts->res_below = list_append_unique_ptr(ts->res_below, sri);
		}
		for (int d = 0; d < sh->nmain; d++)
		{
			const SiftAggJoinDim *jd = &sh->dim[d];
			const bool	ov_below = bms_overlap(jd->rels, ts->below);
			const bool	ov_above = bms_overlap(jd->rels, ts->above);
			const bool	drops = !sift_star_keeps_fact(jd->mode);
			const bool	td_req = bms_overlap(td->ri->required_relids, jd->rels);

			if (drops && ov_below && ov_above)
			{
				if (!sh->split_semi && !bms_is_subset(jd->rels, ts->below))
					*need_split = true;
				list_free(raising_tds);
				sh->td_bad = true;
				return false;
			}
			if (ov_below && !ov_above)
				ts->pre_mask |= UINT32_C(1) << d;
			else if (td_req)
			{
				list_free(raising_tds);
				sh->td_bad = true;
				return false;
			}
			else
			{
				post_rels = bms_add_members(post_rels, jd->rels);
				ts->has_post_drop |= drops;
			}
		}
		if (has_unsafe)
		{
			list_free(raising_tds);
			sh->td_bad = true;
			return false;
		}
		ts->has_post_drop |= ts->res_above != NIL;
		if (!ts->has_post_drop)
			continue;
		any_post_drop = true;
		if (empty_disagree || multi_empty_none || bms_overlap(ts->empty_none, ts->empty_all) ||
			!bms_is_subset(ts->empty_none, post_rels) ||
			agg_planned_rinfos_may_raise(root, td->resid) || agg_planned_rinfos_may_raise(root, td->elem_quals))
		{
			list_free(raising_tds);
			sh->td_bad = true;
			return false;
		}
		for (int d = 0; d < sh->nmain; d++)
		{
			if (((ts->pre_mask >> d) & 1) && (sift_star_preserves_dim(sh->dim[d].mode) || sh->dim[d].closing))
			{
				list_free(raising_tds);
				sh->td_bad = true;
				return false;
			}
			if (!((ts->pre_mask >> d) & 1) && bms_overlap(sh->dim[d].rels, ts->empty_none) &&
				(!bms_is_subset(sh->dim[d].rels, ts->empty_none) || !sift_star_emptied_by_dim(sh->dim[d].mode)))
			{
				list_free(raising_tds);
				sh->td_bad = true;
				return false;
			}
		}
	}
	list_free(raising_tds);
	if (!any_post_drop)
		return true;
	for (int a = 0; a < sh->nmain; a++)
		for (int b = 0; b < sh->nmain; b++)
		{
			if (a == b)
				continue;
			if (dim_depends_on(root, &sh->dim[b], sh->dim[a].rels) ||
				sift_star_preserves_dim(sh->dim[b].mode) || sh->dim[b].closing)
				after[a] |= UINT32_C(1) << b;
		}
	for (int t = 0; t < nt; t++)
	{
		if (!sched[t].has_post_drop)
			continue;
		for (int a = 0; a < sh->nmain; a++)
			if ((sched[t].pre_mask >> a) & 1)
				for (int b = 0; b < sh->nmain; b++)
					if (!((sched[t].pre_mask >> b) & 1))
						after[a] |= UINT32_C(1) << b;
	}
	if (!topo_sort_main_dims(sh->nmain, after, order, pos))
	{
		sh->td_bad = true;
		return false;
	}
	for (int t = 0; t < nt; t++)
	{
		TdSched    *ts = &sched[t];
		Relids		fact_pre;
		int			stage = 0;

		if (!ts->has_post_drop)
			continue;
		for (int d = 0; d < sh->nmain; d++)
			if ((ts->pre_mask >> d) & 1)
				stage = Max(stage, pos[d] + 1);
		fact_pre = bms_copy(sh->fact->relids);
		for (int p = 0; p < stage; p++)
			fact_pre = bms_add_members(fact_pre, sh->dim[order[p]].rels);
		if (root->outer_join_rels != NULL)
			fact_pre = bms_add_members(fact_pre, root->outer_join_rels);
		foreach_node(RestrictInfo, sri, sh->resid)
		{
			if (sh->elem != NULL && bms_is_member(sh->elem->relid, sri->clause_relids))
				continue;
			if ((list_member_ptr(ts->res_above, sri) && bms_is_subset(sri->clause_relids, fact_pre)) ||
				(list_member_ptr(ts->res_below, sri) && !bms_is_subset(sri->clause_relids, fact_pre)))
			{
				sh->td_bad = true;
				return false;
			}
		}
		ts->td->stage = stage;
		min_stage = Min(min_stage, stage);
	}
	{
		SiftAggJoinDim reordered[SIFT_STAR_MAX_DIMS];

		for (int p = 0; p < sh->nmain; p++)
		{
			const int	d = order[p];

			reordered[p] = sh->dim[d];
			for (int t = 0; t < nt; t++)
				if (sched[t].has_post_drop && p >= sched[t].td->stage && bms_overlap(sh->dim[d].rels, sched[t].empty_none))
				{
					sh->td_empty_none |= UINT32_C(1) << p;
					if (bms_overlap(sh->dim[d].rels, sched[t].empty_any_row))
						sh->td_empty_any_row |= UINT32_C(1) << p;
				}
		}
		memcpy(sh->dim, reordered, (Size) sh->nmain * sizeof(SiftAggJoinDim));
		sh->td_after = min_stage;
		sh->td_split = true;
	}
	return true;
}

bool
sift_agg_join_test_dims_reordered(AggPlan *p, const SiftAggJoinShape *sh)
{
	if (sh->td_bad)
		sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "EXISTS test dimension error-order proof failed");
	return sh->td_bad;
}
