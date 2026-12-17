/*
 * agg/join/rels.c - per-planning relation ownership cache and target-list lookup helpers (agg/join/join.h).
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"

#include "utils/hsearch.h"

#include "agg/join/batch_agg.h"
#include "agg/join/join.h"
#include "agg/join/pairs.h"
#include "agg/join/plan.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan_id.h"
#include "agg/vexpr.h"
#include "col/scope/scope.h"
#include "core/catalog.h"

typedef struct PathRaiseEntry
{
	const Path *path;
	const PathTarget *target;
	bool		raises;
} PathRaiseEntry;

typedef struct PlanRels
{
	MemoryContextCallback gone;
	PlannerInfo *root;
	Relids		decided;
	Relids		owned;
	Relids		touched;
	Relids		vol_rte_checked;
	Relids		vol_rte;
	Relids		vol_ri_checked;
	Relids		vol_ri;
	bool		join_quals_checked;
	bool		join_quals_raise;
	HTAB	   *path_raises;
} PlanRels;

static PlanRels *plan_rels;

static void
plan_rels_gone(void *arg)
{
	if (plan_rels == arg)
		plan_rels = NULL;
}

static PlanRels *
plan_rels_of(PlannerInfo *root)
{
	PlanRels   *pr = plan_rels;

	if (pr == NULL || pr->root != root)
	{
		pr = MemoryContextAllocZero(root->planner_cxt, sizeof(PlanRels));
		pr->root = root;
		pr->gone = (MemoryContextCallback) {.func = plan_rels_gone, .arg = pr};
		MemoryContextRegisterResetCallback(root->planner_cxt, &pr->gone);
		plan_rels = pr;
	}
	return pr;
}

bool
sift_agg_join_search_quals_raise(PlannerInfo *root)
{
	PlanRels   *pr = plan_rels_of(root);

	if (!pr->join_quals_checked)
	{
		pr->join_quals_raise = sift_agg_join_dim_quals_raise(root, root->all_baserels);
		pr->join_quals_checked = true;
	}
	return pr->join_quals_raise;
}

bool
sift_agg_path_raises_lookup(PlannerInfo *root, const Path *path, bool *raises)
{
	PlanRels   *pr = plan_rels_of(root);
	const PathRaiseEntry *entry;

	if (pr->path_raises == NULL)
		return false;
	entry = hash_search(pr->path_raises, &path, HASH_FIND, NULL);
	if (entry == NULL || entry->target != path->pathtarget)
		return false;
	*raises = entry->raises;
	return true;
}

void
sift_agg_path_raises_store(PlannerInfo *root, const Path *path, bool raises)
{
	PlanRels   *pr = plan_rels_of(root);
	PathRaiseEntry *entry;

	if (pr->path_raises == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(const Path *),.entrysize = sizeof(PathRaiseEntry),.hcxt = root->planner_cxt};

		pr->path_raises = hash_create("sift agg path raises", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	entry = hash_search(pr->path_raises, &path, HASH_ENTER, NULL);
	entry->target = path->pathtarget;
	entry->raises = raises;
}

static void
decide_rel(PlanRels *pr, const RelOptInfo *r)
{
	const Index	i = r->relid;
	const RangeTblEntry *rte = planner_rt_fetch(i, pr->root);
	const Oid	am = sift_catalog()->am;
	bool		owner = rte->rtekind == RTE_RELATION && sift_agg_rel_owned(rte->relid, true),
				sifted = false;
	int			part = -1;
	MemoryContext old = MemoryContextSwitchTo(pr->root->planner_cxt);

	foreach_ptr(IndexOptInfo, ix, r->indexlist)
	{
		const bool source = sift_agg_index_owned(ix);

		owner |= source && !sift_scope_journal_managed(ix->indexoid);
		sifted |= source || ix->relam == am;
	}
	while (!owner && (part = bms_next_member(r->live_parts, part)) >= 0)
	{
		const RelOptInfo *child = r->part_rels[part];

		if (!bms_is_member(child->relid, pr->decided))
			decide_rel(pr, child);
		owner = bms_is_member(child->relid, pr->owned);
	}
	pr->decided = bms_add_member(pr->decided, i);
	if (owner)
		pr->owned = bms_add_member(pr->owned, i);
	if (owner || sifted)
		pr->touched = bms_add_member(pr->touched, i);
	MemoryContextSwitchTo(old);
}

static bool
decidable(const RelOptInfo *r)
{
	return r != NULL && (r->reloptkind == RELOPT_BASEREL || r->reloptkind == RELOPT_OTHER_MEMBER_REL);
}

bool
sift_agg_rels_have_index(PlannerInfo *root, Relids relids)
{
	PlanRels   *pr;
	int			i = -1;

	if (!sift_db_has_extension() || !sift_store_ops_any())
		return false;
	pr = plan_rels_of(root);
	if (!bms_is_subset(relids, pr->decided))
		while ((i = bms_next_member(relids, i)) >= 0)
		{
			RelOptInfo *r = root->simple_rel_array[i];

			if (decidable(r) && !bms_is_member(i, pr->decided))
				decide_rel(pr, r);
		}
	return bms_overlap(relids, pr->owned);
}

bool
sift_query_touches_sift(PlannerInfo *root)
{
	PlanRels   *pr;

	if (!sift_db_has_extension())
		return false;
	pr = plan_rels_of(root);
	for (int i = 1; i < root->simple_rel_array_size; i++)
	{
		RelOptInfo *r = root->simple_rel_array[i];

		if (decidable(r) && !bms_is_member(i, pr->decided))
			decide_rel(pr, r);
	}
	return !bms_is_empty(pr->touched);
}

int
sift_agg_child_resno(const List *tlist, const Var *v)
{
	foreach_node(TargetEntry, te, (List *) tlist)
		if (IsA(te->expr, Var) && ((Var *) te->expr)->varno == v->varno && ((Var *) te->expr)->varattno == v->varattno)
			return te->resno;
	return 0;
}

bool
sift_agg_target_has(const PathTarget *target, const Var *v)
{
	foreach_ptr(Expr, e, target->exprs)
		if (IsA(e, Var) && ((Var *) e)->varno == v->varno && ((Var *) e)->varattno == v->varattno)
			return true;
	return false;
}

bool
sift_agg_relids_have_volatile_rte(PlannerInfo *root, Relids relids)
{
	PlanRels   *pr = plan_rels_of(root);
	int			rti = -1;
	MemoryContext old = NULL;

	if (!bms_is_subset(relids, pr->vol_rte_checked))
	{
		old = MemoryContextSwitchTo(root->planner_cxt);
		while ((rti = bms_next_member(relids, rti)) >= 0)
		{
			if (!bms_is_member(rti, pr->vol_rte_checked))
			{
				const RangeTblEntry *rte = planner_rt_fetch(rti, root);
				bool		vol = false;

				if (rte->rtekind == RTE_SUBQUERY)
					vol = contain_volatile_functions((Node *) rte->subquery);
				else if (rte->rtekind == RTE_VALUES)
					vol = contain_volatile_functions((Node *) rte->values_lists);
				else if (rte->rtekind == RTE_FUNCTION)
					vol = contain_volatile_functions((Node *) rte->functions);
				pr->vol_rte_checked = bms_add_member(pr->vol_rte_checked, rti);
				if (vol)
					pr->vol_rte = bms_add_member(pr->vol_rte, rti);
			}
		}
		MemoryContextSwitchTo(old);
	}
	return bms_overlap(relids, pr->vol_rte);
}

bool
sift_agg_relids_have_volatile_quals(PlannerInfo *root, Relids relids)
{
	PlanRels   *pr = plan_rels_of(root);
	int			rti = -1;
	MemoryContext old;

	if (!bms_is_subset(relids, pr->vol_ri_checked))
	{
		old = MemoryContextSwitchTo(root->planner_cxt);
		while ((rti = bms_next_member(relids, rti)) >= 0)
		{
			if (!bms_is_member(rti, pr->vol_ri_checked))
			{
				const RelOptInfo *r = rti < root->simple_rel_array_size ? root->simple_rel_array[rti] : NULL;

				pr->vol_ri_checked = bms_add_member(pr->vol_ri_checked, rti);
				if (r != NULL && r->baserestrictinfo != NIL &&
					contain_volatile_functions((Node *) r->baserestrictinfo))
					pr->vol_ri = bms_add_member(pr->vol_ri, rti);
			}
		}
		MemoryContextSwitchTo(old);
	}
	return bms_overlap(relids, pr->vol_ri);
}

typedef struct JoinVarCheck
{
	const PathTarget *ot;
	const PathTarget *it;
	bool		allow_inner;
	bool		ok;
} JoinVarCheck;

static bool
join_expr_vars_walker(Node *n, JoinVarCheck *vc)
{
	if (n == NULL || !vc->ok)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0)
		{
			vc->ok = false;
			return false;
		}
		if (!sift_agg_target_has(vc->ot, v) && (!vc->allow_inner || !sift_agg_target_has(vc->it, v)))
			vc->ok = false;
		return false;
	}
	if (IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, PlaceHolderVar) ||
		(IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC))
	{
		vc->ok = false;
		return false;
	}
	return expression_tree_walker(n, join_expr_vars_walker, vc);
}

bool
sift_agg_join_expr_in_targets(Node *n, const PathTarget *ot, const PathTarget *it, bool allow_inner)
{
	JoinVarCheck vc = {.ot = ot, .it = it, .allow_inner = allow_inner, .ok = true};

	if (n == NULL)
		return true;
	if (contain_volatile_functions(n))
		return false;
	join_expr_vars_walker(n, &vc);
	return vc.ok;
}

/* Match the execution puller's producers and unprojected SubqueryScan and Append wrappers. */
double
sift_agg_batch_path_rows(const Path *path)
{
	if (IsA(path, CustomPath))
	{
		const CustomPath *cp = sift_cast_const(CustomPath, path);

		if (cp->methods == &sift_agg_group_path_methods)
		{
			const SiftAggSpec *spec = sift_agg_spec_unpack(linitial(cp->custom_private), NULL);

			return sift_agg_has_numeric_paths(spec) ? 0 : path->rows;
		}
		return cp->methods == &sift_agg_batch_agg_path_methods || cp->methods == &sift_agg_join_path_methods ? path->rows : 0;
	}
	if (IsA(path, SubqueryScanPath) && path->parent->baserestrictinfo == NIL)
	{
		const Path *sub = sift_cast_const(SubqueryScanPath, path)->subpath;
		const List *exprs = path->pathtarget->exprs;

		if (list_length(exprs) != list_length(sub->pathtarget->exprs))
			return 0;
		foreach_ptr(Expr, e, exprs)
			if (!IsA(e, Var) || sift_cast_const(Var, e)->varattno != foreach_current_index(e) + 1)
				return 0;
		return Min(path->rows, sift_agg_batch_path_rows(sub));
	}
	if (IsA(path, AppendPath) && !path->parallel_aware)
	{
		double		rows = 0;

		foreach_ptr(Path, sub, sift_cast_const(AppendPath, path)->subpaths)
			rows += sift_agg_batch_path_rows(sub);
		return Min(rows, path->rows);
	}
	return 0;
}

#ifdef SIFT_TESTING
static int64 join_try_fact_calls;

void sift_agg_join_note_try_fact(void) { join_try_fact_calls++; }

int64
sift_agg_join_test_try_fact_calls(bool reset)
{
	int64		n = join_try_fact_calls;

	if (reset)
		join_try_fact_calls = 0;
	return n;
}
#endif

void
sift_agg_join_collect_lateral(PlannerInfo *root, Relids base, bool topk, Relids *lat_fns, Relids *lat_non_subq)
{
	int			r = -1;

	*lat_fns = NULL;
	*lat_non_subq = NULL;
	if (!root->hasLateralRTEs)
		return;
	while ((r = bms_next_member(base, r)) >= 0)
	{
		const RelOptInfo *rel = root->simple_rel_array[r];

		if (rel == NULL || rel->lateral_relids == NULL)
			continue;
		if (rel->rtekind != RTE_SUBQUERY)
			*lat_non_subq = bms_add_member(*lat_non_subq, r);
		if (!topk && rel->reloptkind == RELOPT_BASEREL && rel->rtekind == RTE_FUNCTION &&
			bms_membership(rel->lateral_relids) == BMS_SINGLETON)
			*lat_fns = bms_add_member(*lat_fns, r);
	}
}

bool
sift_agg_join_fact_needs_elem(PlannerInfo *root, Relids lat_non_subq, int fact_relid)
{
	int			e = -1;

	while ((e = bms_next_member(lat_non_subq, e)) >= 0)
	{
		const RelOptInfo *erel = root->simple_rel_array[e];

		if (e != fact_relid && erel != NULL && bms_is_member(fact_relid, erel->lateral_relids))
			return true;
	}
	return false;
}
