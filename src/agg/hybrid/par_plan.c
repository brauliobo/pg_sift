/*
 * agg/hybrid/par_plan.c - Format 2.1 parallel superblock hybrid planning helpers:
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
sift_hybrid_par_shape_ok(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, bool for_agg)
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
sift_hybrid_par_can_parallel(PlannerInfo *root, RelOptInfo *rel, bool disjunct, bool ranked, int64 k,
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
par_divisor(int nworkers)
{
	return 1.0 + (parallel_leader_participation ? (double) nworkers : Max(nworkers - 1, 0)) * 0.7;
}

void
sift_hybrid_par_add_partial(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *text,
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
	divisor = par_divisor(nworkers);
	pcp->path.rows = clamp_row_est(rows / divisor);
	pcp->path.startup_cost = (cost * 0.1) / divisor;
	pcp->path.total_cost = cost / divisor;
	add_partial_path(rel, &pcp->path);
}
