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
#include "agg/safety.h"
#include "agg/star/star.h"

typedef struct TdWalk
{
	bool		found;
	bool		unsafe;
	bool		in_ppi;
	Relids		below_rels;
	Relids		above_rels;
	List	   *resid_above;
	List	   *resid_below;
} TdWalk;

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
join_non_elem_resid(const JoinPath *jp, const SiftAggJoinShape *sh, List **list_out)
{
	bool		has = false;

	foreach_node(RestrictInfo, sri, sh->resid)
		if ((sh->elem == NULL || !bms_is_member(sh->elem->relid, sri->clause_relids)) &&
			list_member_ptr(jp->joinrestrictinfo, sri))
		{
			has = true;
			if (list_out != NULL)
				*list_out = list_append_unique_ptr(*list_out, sri);
		}
	return has;
}

static void
merge_td_walk(TdWalk *dst, const TdWalk *src)
{
	dst->unsafe |= src->unsafe;
	dst->below_rels = bms_add_members(dst->below_rels, src->below_rels);
	dst->above_rels = bms_add_members(dst->above_rels, src->above_rels);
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
		if (p->param_info != NULL)
		{
			foreach_node(RestrictInfo, pri, p->param_info->ppi_clauses)
				w->found |= pri == ri || equal(pri->clause, ri->clause);
			foreach_node(RestrictInfo, sri, sh->resid)
				if ((sh->elem == NULL || !bms_is_member(sh->elem->relid, sri->clause_relids)) &&
					list_member_ptr(p->param_info->ppi_clauses, sri))
				{
					if (w->found)
						w->unsafe = true;
					else
						w->resid_below = list_append_unique_ptr(w->resid_below, sri);
				}
		}
		if (w->found)
		{
			w->in_ppi = true;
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
				w->found = sw.found, first = false;
			else if (w->found != sw.found)
				w->unsafe = true;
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
			return;
		}
		w->found = wo.found || wi.found;
		or = sift_agg_join_rels_of(jp->outerjoinpath);
		ir = sift_agg_join_rels_of(jp->innerjoinpath);
		if (!w->found)
		{
			foreach_node(RestrictInfo, jri, jp->joinrestrictinfo)
				w->found |= jri == ri || equal(jri->clause, ri->clause);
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
		else if (wi.found && wi.in_ppi && IsA(p, NestPath) && bms_overlap(ri->required_relids, or))
		{
			has_resid = join_non_elem_resid(jp, sh, NULL);
			if ((sh->elem != NULL && bms_overlap(or, sh->elem->relids)) || has_resid)
				w->unsafe = true;
			else
			{
				Relids		co = clean_rels_of(root, jp->outerjoinpath, sh);

				w->below_rels = bms_add_members(w->below_rels, co);
				bms_free(co);
				w->in_ppi = false;
			}
		}
		else if (!(sh->elem != NULL && (bms_equal(ir, sh->elem->relids) || bms_equal(or, sh->elem->relids))))
		{
			const Path *other = wo.found ? jp->innerjoinpath : jp->outerjoinpath;
			Relids		co = clean_rels_of(root, other, sh);

			w->in_ppi = false;
			has_resid = join_non_elem_resid(jp, sh, &w->resid_above);
			w->above_rels = bms_add_members(w->above_rels, co);
			(void) has_resid;
			bms_free(co);
		}
		else
			w->in_ppi = false;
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
		if (kept != NIL)
			return kept;
	}
	return sift_agg_join_guard_paths(root, out);
}

bool
sift_agg_join_prep_test_dim(PlannerInfo *root, RelOptInfo *upper, RelOptInfo *out, SiftAggJoinShape *sh, bool *need_split)
{
	const SiftAggExistsTestDim *td;
	List	   *paths;
	Relids		all_below = NULL,
				all_above = NULL,
				pre_rels = NULL,
				post_rels = NULL;
	List	   *res_above = NIL,
			   *res_below = NIL;
	bool		in_pre[SIFT_STAR_MAX_DIMS] = {0};
	bool		has_post_drop = false;

	*need_split = false;
	sh->td_split = false;
	sh->td_bad = false;
	sh->td_after = sh->nmain;
	if (sh->test_dims == NIL)
		return true;
	if (list_length(sh->test_dims) > 1)
	{
		foreach_ptr(SiftAggExistsTestDim, tdi, sh->test_dims)
			if (test_dim_may_raise(root, sh, tdi))
			{
				sh->td_bad = true;
				return false;
			}
		return true;
	}
	td = linitial(sh->test_dims);
	if (!test_dim_may_raise(root, sh, td) || bms_is_subset(td->ri->required_relids, sh->fact->relids))
		return true;
	paths = td_paths(root, upper, out);
	if (paths == NIL)
	{
		sh->td_bad = true;
		return false;
	}
	foreach_ptr(Path, path, paths)
	{
		TdWalk		w;

		walk_td_path(root, path, sh, td->ri, &w);
		if (!w.found || w.unsafe)
		{
			sh->td_bad = true;
			return false;
		}
		all_below = bms_add_members(all_below, w.below_rels);
		all_above = bms_add_members(all_above, w.above_rels);
		foreach_ptr(RestrictInfo, sri, w.resid_above)
			res_above = list_append_unique_ptr(res_above, sri);
		foreach_ptr(RestrictInfo, sri, w.resid_below)
			res_below = list_append_unique_ptr(res_below, sri);
	}
	for (int d = 0; d < sh->nmain; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		const bool	ov_below = bms_overlap(jd->rels, all_below);
		const bool	ov_above = bms_overlap(jd->rels, all_above);
		const bool	drops = !sift_star_keeps_fact(jd->mode);

		if (drops && ov_below && ov_above)
		{
			if (!sh->split_semi && !bms_is_subset(jd->rels, all_below))
				*need_split = true;
			sh->td_bad = true;
			return false;
		}
		if (ov_below && !ov_above)
		{
			in_pre[d] = true;
			pre_rels = bms_add_members(pre_rels, jd->rels);
		}
		else if (bms_overlap(td->ri->required_relids, jd->rels))
		{
			sh->td_bad = true;
			return false;
		}
		else
		{
			post_rels = bms_add_members(post_rels, jd->rels);
			has_post_drop |= drops;
		}
	}
	has_post_drop |= res_above != NIL;
	if (!has_post_drop)
		return true;
	if (agg_planned_rinfos_may_raise(root, td->resid) || agg_planned_rinfos_may_raise(root, td->elem_quals))
	{
		sh->td_bad = true;
		return false;
	}
	for (int d = 0; d < sh->nmain; d++)
	{
		if (in_pre[d] && (sift_star_preserves_dim(sh->dim[d].mode) || sh->dim[d].closing || dim_depends_on(root, &sh->dim[d], post_rels)))
		{
			sh->td_bad = true;
			return false;
		}
	}
	{
		Relids		fact_pre = bms_union(sh->fact->relids, pre_rels);

		if (root->outer_join_rels != NULL)
			fact_pre = bms_add_members(fact_pre, root->outer_join_rels);
		foreach_node(RestrictInfo, sri, sh->resid)
		{
			if (sh->elem != NULL && bms_is_member(sh->elem->relid, sri->clause_relids))
				continue;
			if (list_member_ptr(res_above, sri) && bms_is_subset(sri->clause_relids, fact_pre))
			{
				sh->td_bad = true;
				return false;
			}
			if (list_member_ptr(res_below, sri) && !bms_is_subset(sri->clause_relids, fact_pre))
			{
				sh->td_bad = true;
				return false;
			}
		}
	}
	{
		SiftAggJoinDim reordered[SIFT_STAR_MAX_DIMS];
		int			n = 0;

		for (int d = 0; d < sh->nmain; d++)
			if (in_pre[d] && n < SIFT_STAR_MAX_DIMS)
				reordered[n++] = sh->dim[d];
		sh->td_after = n;
		for (int d = 0; d < sh->nmain; d++)
			if (!in_pre[d] && n < SIFT_STAR_MAX_DIMS)
				reordered[n++] = sh->dim[d];
		memcpy(sh->dim, reordered, (Size) sh->nmain * sizeof(SiftAggJoinDim));
		sh->td_split = true;
	}
	return true;
}

bool
sift_agg_join_test_dims_reordered(AggPlan *p, const SiftAggJoinShape *sh)
{
	return sh->td_bad;
}
