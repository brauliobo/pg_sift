/*
 * agg/plan/cte/planner.c - the planner hook: which alternatives a statement is planned with, and the plan that stays
 */
#include "postgres.h"

#include "agg/plan/cte/int.h"

planner_hook_type cte_prev_planner_hook;

/*
 * A union the rewrite collapses, with a plain dimension CTE the rewrite would inline: the plan to beat is the collapsed statement that keeps the CTE, as it is planned when no dimension is
 * inlined, not the statement before the collapse. Inline, each reader of the dimension is a join the scan builds and validates; kept, the CTE is computed once and binds the route of
 * every arm. Both statements probe each ordered index range once. NULL when the kept statement runs no aggregate scan: the dimension rewrite is then priced against the plain plan.
 */
static PlannedStmt *
plan_kept_dimensions(SIFT_PLANNER_PARAMS, Query *dimensions, CteWalk *dw, MemoryContext dcx, MemoryContext caller,
					 PlannedStmt **plain_out, MemoryContext *plain_cx, bool *kept_done)
{
	CteWalk		w = {.memo = dw->memo, .join_origins = dw->join_origins};
	MemoryContext cx;
	Query	   *kept_q = cte_prepare_cte_variant(parse, caller, "sift kept dimensions plan", true, false, &w, &cx);
	PlannedStmt *kept,
			   *best = NULL;

	MemoryContextSwitchTo(caller);
	if ((kept = cte_plan_dimension_alternative(SIFT_PLANNER_ARGS(kept_q), parse, &w, false, cx, NULL, plain_out, plain_cx)) != NULL &&
		(best = cte_plan_dimension_alternative(SIFT_PLANNER_ARGS(dimensions), parse, dw, sift_agg_scope, dcx, kept, NULL, NULL)) != kept)
		MemoryContextDelete(cx);
	if (kept == NULL)
		*kept_done = !w.full_join_order_needed;
	return best;
}

static PlannedStmt *
plan_statement(SIFT_PLANNER_PARAMS)
{
	ScanMemo	memo = {0};
	ScanDiscovery discovery = {.memo = &memo};
	CteWalk		w = {.memo = &memo}, dw = {.memo = &memo};
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext cx = NULL, dcx = NULL, best_cx = NULL, plain_cx = NULL, lcx = NULL;
	Query	   *alt = NULL, *dimensions = NULL, *postgres = NULL, *lat = NULL;
	PlannedStmt *best = NULL, *plain = NULL;
	bool		collapsed,
				kept_done = false,
				try_lateral,
				probe_once = false;

	if (!sift_enable_agg || parse->rowMarks != NIL || parse->hasModifyingCTE || parse->commandType == CMD_UTILITY)
		return cte_plan_query(SIFT_PLANNER_ARGS(parse));
	memo.rels = sift_cte_scan_memo_table("sift scannable relations", sizeof(Oid), sizeof(RelRead));
	sift_cte_discover_scans((Node *) parse, &discovery);
	if (!discovery.scannable)
	{
		hash_destroy(memo.rels);
		return cte_plan_query(SIFT_PLANNER_ARGS(parse));
	}
	sift_agg_normalize_or_membership(parse);
	const bool	has_cte = discovery.has_cte;

	if (has_cte && parse->commandType == CMD_SELECT)
	{
		w.join_origins = dw.join_origins = sift_cte_mark_join_origins(parse);
		if (w.join_origins != NULL)
		{
			postgres = parse;
			parse = copyObject(parse);
		}
	}

	if (parse->commandType == CMD_SELECT)
	{
		sift_agg_drop_unused_laterals(parse);
		sift_agg_plain_grouping_sets(parse);
	}
	if (parse->commandType == CMD_SELECT && sift_json_build_object_calls(parse))
		sift_json_build_object_swap(parse);
	if (agg_query_reads_rls(parse))
	{
		hash_destroy(memo.rels);
		return cte_plan_query(SIFT_PLANNER_ARGS(parse));
	}
	if (parse->commandType == CMD_SELECT && sift_agg_prune_grouping_sets(parse))
		sift_agg_plain_grouping_sets(parse);
	if (has_cte)
		probe_once = sift_cte_probe_once_begin();
	if (parse->commandType == CMD_SELECT &&
		(best = cte_plan_union_buckets_alternative(SIFT_PLANNER_ARGS(parse), caller)) != NULL)
		goto done;
	dimensions = cte_prepare_cte_variant(parse, caller, "sift inlined dimensions plan",
										 has_cte, sift_agg_scope, &dw, &dcx);
	collapsed = dw.union_collapsed && dw.scope_keys == 0 && dw.union_raising_rels == NIL &&
		!dw.full_join_order_needed && !sift_agg_force;

	if (collapsed && dw.plain_dimension &&
		(best = plan_kept_dimensions(SIFT_PLANNER_ARGS(parse), dimensions, &dw, dcx, caller, &plain, &plain_cx, &kept_done)) != NULL)
		goto done;
	if (collapsed)
	{
		MemoryContextSwitchTo(caller);
		best = cte_plan_dimension_alternative(SIFT_PLANNER_ARGS(dimensions), parse, &dw, sift_agg_scope, dcx, NULL, &plain, &plain_cx);
		if (best != NULL)
			goto done;
		if (!dw.scope_dimensions)
			kept_done = true;
		dimensions = NULL;
		dcx = NULL;
	}
	else if (!dw.scope_dimensions)
	{
		w = dw;
		alt = dimensions;
		cx = dcx;
		dimensions = NULL;
		dcx = NULL;
		if (!w.full_join_order_needed)
			postgres = NULL;
	}
	try_lateral = has_cte && parse->commandType == CMD_SELECT && !sift_agg_force &&
		dw.lateral_share_eligible;

	if (try_lateral)
	{
		lcx = sift_mem_allocset_create(caller, "sift shared lateral cte plan");
		MemoryContextSwitchTo(lcx);
		SIFT_PLAN_COUNT(lateral_copies);
		lat = copyObject(parse);
	}
	MemoryContextSwitchTo(caller);
	if (dimensions != NULL)
	{
		if (!dw.full_join_order_needed)
			postgres = NULL;
		plain = cte_plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, &plain_cx, &dw, postgres, postgres == NULL, true);
		best = cte_plan_dimension_alternative(SIFT_PLANNER_ARGS(dimensions), parse, &dw, sift_agg_scope, dcx, plain, NULL, NULL);
		if (best != plain)
			best_cx = dcx;
		else
		{
			dimensions = NULL;
			dcx = NULL;
		}
	}
	if (dimensions == NULL)
	{
		if (alt == NULL)
		{
			if (plain != NULL && (kept_done || !sift_agg_union_scans_safe(plain, dw.union_raising_rels, true)))
				best = plain;
			else
			{
				alt = cte_prepare_cte_variant(parse, caller, "sift rewritten plan",
											  has_cte, false, &w, &cx);
				if (w.full_join_order_needed || dw.full_join_order_needed)
					w.full_join_order_needed = dw.full_join_order_needed = true;
				else
					postgres = NULL;
			}
		}
		if (alt != NULL)
		{
			MemoryContextSwitchTo(cx);
			best = cte_plan_cte_alternative(SIFT_PLANNER_ARGS(parse), alt, &w, caller, cx,
											&plain, &plain_cx, &best_cx, postgres);
		}
	}
	if (lat != NULL)
	{
		if (sift_cte_plan_has_repeated_lateral_work(best, &memo))
			best = cte_plan_lateral_share_alternative(SIFT_PLANNER_ARGS(parse), lat, lcx, &memo, dw.join_origins,
													  caller, best, best_cx, plain);
		else
			MemoryContextDelete(lcx);
	}
done:
	if (probe_once)
		sift_cte_probe_once_end(false);
	if (plain_cx != NULL && best != plain)
		MemoryContextDelete(plain_cx);
	hash_destroy(memo.rels);
	if (dw.join_origins != NULL)
		sift_cte_restore_join_origins(best, dw.join_origins);
	return best;
}

/* a planning validates the statistics of each column index once, and reads its directory only when it changed (sift_col_plan_begin) */
static PlannedStmt *
agg_planner(SIFT_PLANNER_PARAMS)
{
	const bool	col_plan = sift_col_plan_begin();
	const bool	probing = sift_cte_probe_once_open();
	PlannedStmt *stmt;

	PG_TRY();
	{
		if (col_plan)
			agg_refusals_begin();
		stmt = plan_statement(SIFT_PLANNER_ARGS(parse));
		if (cte_runs_agg_scan(stmt))
			sift_agg_rank_sorts(stmt);
		if (col_plan)
			agg_explain_planned(stmt);
	}
	PG_FINALLY();
	{
		sift_col_plan_end(col_plan);
		sift_cte_probe_once_end(probing);
	}
	PG_END_TRY();
	return stmt;
}

void
sift_agg_cte_init(void)
{
	RegisterCustomScanMethods(&sift_agg_batch_agg_plan_methods);
	cte_prev_planner_hook = planner_hook;
	planner_hook = agg_planner;
}
