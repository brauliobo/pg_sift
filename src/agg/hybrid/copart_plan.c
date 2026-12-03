/*
 * agg/hybrid/copart_plan.c - Format 2.1 co-partitioned hybrid planning helpers:
 * partitions, joins, and parallel-aware Sift Hybrid Scan partial paths.
 */
#include "postgres.h"

#include "catalog/pg_proc.h"
#include "nodes/makefuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "miscadmin.h"

#include "agg/hybrid/int.h"
#include "bm25/planner/planner.h"
#include "bm25/planner/int.h"
#include "core/sift.h"

bool
sift_hybrid_copart_shape_ok(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, bool for_agg)
{
	const bool	f21 = sift_format_version >= SIFT_F2_FMT_2_1;
	bool		rel_ok,
				scope_ok;

	if (!sift_enable_scan || rte->rtekind != RTE_RELATION || rte->relkind != RELKIND_RELATION ||
		rte->inh || rte->tablesample != NULL || rte->securityQuals != NIL ||
		rel->lateral_relids != NULL || rel->indexlist == NIL ||
		root->parse->commandType != CMD_SELECT || root->rowMarks != NIL || rel_secured(root, rel))
		return false;
	if (for_agg)
		return rel->reloptkind == RELOPT_BASEREL && bms_membership(root->all_baserels) == BMS_SINGLETON;
	rel_ok = rel->reloptkind == RELOPT_BASEREL || (f21 && rel->reloptkind == RELOPT_OTHER_MEMBER_REL);
	scope_ok = bms_membership(root->all_baserels) == BMS_SINGLETON || f21;
	return rel_ok && scope_ok;
}

bool
sift_hybrid_copart_can_parallel(PlannerInfo *root, RelOptInfo *rel, bool disjunct, bool ranked, int64 k,
								Expr *keyset, List *queries, List *quals, List *clauses)
{
	if (sift_format_version < SIFT_F2_FMT_2_1 || !root->glob->parallelModeOK || !rel->consider_parallel ||
		disjunct || ranked || k > 0 || keyset != NULL)
		return false;
	if (score_exprs(root, rel) != NIL)
		return false;
	return is_parallel_safe(root, (Node *) queries) && is_parallel_safe(root, (Node *) quals) &&
		is_parallel_safe(root, (Node *) clauses) && is_parallel_safe(root, (Node *) rel->reltarget->exprs);
}

static double
copart_parallel_divisor(int nworkers)
{
	return 1.0 + (parallel_leader_participation ? (double) nworkers : Max(nworkers - 1, 0)) * 0.7;
}

void
sift_hybrid_copart_add_partial(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *text,
							   const CustomPath *serial, double cost, double rows)
{
	int			nworkers;
	CustomPath *pcp;
	double		divisor;

	if (max_parallel_workers_per_gather <= 0 || !rel->consider_parallel)
		return;
	nworkers = compute_parallel_worker(rel, -1, Max(text->pages, rel->pages), max_parallel_workers_per_gather);
	if (nworkers <= 0)
		return;
	pcp = makeNode(CustomPath);
	*pcp = *serial;
	pcp->path.parallel_safe = true;
	pcp->path.parallel_aware = true;
	pcp->path.parallel_workers = nworkers;
	divisor = copart_parallel_divisor(nworkers);
	pcp->path.rows = clamp_row_est(rows / divisor);
	pcp->path.startup_cost = (cost * 0.1) / divisor;
	pcp->path.total_cost = cost / divisor;
	add_partial_path(rel, &pcp->path);
}

/* Vars of the rel the scan hands to its parent and the quals read, then the sift.score expressions the query reads */
static List *
scan_tlist(PlannerInfo *root, RelOptInfo *rel, List *quals)
{
	List	   *vars = pull_var_clause((Node *) list_concat_copy(rel->reltarget->exprs, quals), PVC_RECURSE_PLACEHOLDERS),
			   *exprs = NIL,
			   *tlist = NIL;
	int			resno = 1;

	foreach_node(Var, v, vars)
		if ((Index) v->varno == rel->relid)
			exprs = list_append_unique(exprs, v);
	exprs = list_concat(exprs, list_copy(score_exprs(root, rel)));
	foreach_ptr(Node, e, exprs)
		tlist = lappend(tlist, makeTargetEntry((Expr *) e, resno++, NULL, false));
	return tlist;
}

static List *
score_outputs(PlannerInfo *root, RelOptInfo *rel, List *tlist)
{
	foreach_ptr(Node, e, score_exprs(root, rel))
		if (tlist_member((Expr *) e, tlist) == NULL)
			tlist = lappend(list_copy(tlist), makeTargetEntry((Expr *) e, list_length(tlist) + 1, NULL, true));
	return tlist;
}

static Plan *
sift_hybrid_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *ints = linitial(best->custom_private),
			   *exprs = lthird(best->custom_private),
			   *all = lfourth(best->custom_private),
			   *kept = NIL;

	foreach_node(RestrictInfo, ri, clauses)
		if (list_member(all, ri->clause))
			kept = lappend(kept, ri->clause);
	cs->scan.plan.targetlist = score_outputs(root, rel, tlist);
	cs->scan.plan.qual = kept;
	cs->scan.scanrelid = rel->relid;
	cs->flags = best->flags;
	cs->custom_scan_tlist = scan_tlist(root, rel, list_concat_copy(list_copy(all), exprs));
	cs->custom_exprs = exprs;
	cs->custom_private = list_make2(ints, lsecond(best->custom_private));
	cs->custom_private = lappend(cs->custom_private, list_nth(best->custom_private, 4));
	cs->methods = &sift_hybrid_plan_methods;
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, SIFT_HYBP_TEXT_INDEX));
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, SIFT_HYBP_STORE_OID));
	return &cs->scan.plan;
}

const CustomPathMethods sift_hybrid_path_methods = {"Sift Hybrid Scan", sift_hybrid_plan_path, NULL};
