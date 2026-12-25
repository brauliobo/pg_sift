/*
 * agg/plan/cte/ - a CTE that several readers share, or that the statement writes MATERIALIZED, planned inline when that puts the readers in the aggregate scan: PostgreSQL keeps such a
 * CTE as one shared copy (a CTE Scan), which no scan of the index reads. The statement is planned both ways and the inline plan stays when it runs the scan and costs less. An IN
 * sub-select of the inlined body that aggregates and reads nothing of the query around it would run once per copy: it becomes a MATERIALIZED CTE of the same WITH, computed once;
 * one that restates the condition the CTE it reads keeps its rows by drops it (agg/plan/lineage.h).
 */
#ifndef SIFT_AGG_PLAN_CTE_INT_H
#define SIFT_AGG_PLAN_CTE_INT_H

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/planner.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rls.h"

#include "core/dispatch.h"
#include "core/steps.h"
#include "agg/agg.h"
#include "agg/cost/card.h"
#include "agg/hybrid/hybrid.h"
#include "agg/plan_id.h"
#include "agg/plan/adaptive_keys.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_join_order.h"
#include "agg/plan/cte_policy.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/cte_rewrite.h"
#include "agg/plan/cte_scan.h"
#include "agg/plan/cte_scope.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/union_buckets.h"
#include "agg/plan/union_collapse.h"
#include "agg/join/batch_agg.h"
#include "agg/order/order.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "col/am.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sql/sql.h"

/* PostgreSQL's fuzz factor of path costs (STD_FUZZ_FACTOR, optimizer/util/pathnode.c): its planner takes plans this close as costing the same */
#define CTE_COST_FUZZ	1.01
#define CTE_PROPAGATE_SINGLE	1U
#define CTE_PROPAGATE_SCOPE		2U

typedef struct CteTrial
{
	PlannedStmt *stmt;
	MemoryContext cx;
	void	   *saved;
	bool		has_agg, has_family, has_scope, has_par_append;
} CteTrial;

extern planner_hook_type cte_prev_planner_hook;

extern void cte_inline_ctes(Query *q, CteWalk *w, bool scope_only, bool mark_dimensions);
extern bool cte_runs_agg_scan(const PlannedStmt *stmt);
extern PlannedStmt *cte_plan_query(SIFT_PLANNER_PARAMS);
extern PlannedStmt *cte_plan_plain_in(SIFT_PLANNER_PARAMS, MemoryContext caller, MemoryContext *plain_cx, CteWalk *w, Query *postgres, bool scope_inline, bool isolate);
extern Query *cte_prepare_cte_variant(const Query *parse, MemoryContext caller, const char *cx_name, bool has_cte, bool mark_dimensions, CteWalk *w, MemoryContext *cx_out);
extern PlannedStmt *cte_plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *alt_orig, CteWalk *w, MemoryContext caller, MemoryContext cx, PlannedStmt **plain_out, MemoryContext *plain_cx, MemoryContext *best_cx, Query *postgres);
extern PlannedStmt *cte_plan_dimension_alternative(SIFT_PLANNER_PARAMS, const Query *orig_parse, CteWalk *w, bool mark_dimensions, MemoryContext cx, PlannedStmt *plain, PlannedStmt **plain_out, MemoryContext *plain_cx);
extern PlannedStmt *cte_plan_lateral_share_alternative(SIFT_PLANNER_PARAMS, Query *lat, MemoryContext lcx, ScanMemo *memo, const SiftJoinOrigins *join_origins, MemoryContext caller, PlannedStmt *best, MemoryContext best_cx, const PlannedStmt *plain);
extern PlannedStmt *cte_plan_union_buckets_alternative(SIFT_PLANNER_PARAMS, MemoryContext caller);

#endif
