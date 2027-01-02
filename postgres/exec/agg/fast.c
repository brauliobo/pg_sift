#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "postgres/pg_plan.h"
StaticAssertDecl(sizeof(SiftSipStats) == 32 && sizeof(SiftSipProbeState) == 80 &&
					 sizeof(SiftAggBatch) == 48 && sizeof(SiftAggSource) == 48 && sizeof(SiftAggCol) == 44 &&
					 sizeof(SiftAggBin) == 32 && sizeof(SiftAggBound) == 32 && sizeof(SiftAggRange) == 264 &&
					 sizeof(SiftAggRangeSet) == 24 && sizeof(SiftPageMatch) == 208 &&
					 offsetof(SiftAggInSet, has_empty) == 60,
				 "ILE struct ABI");
StaticAssertDecl(jpiNull == 0 && jpiEqual == 8 && jpiNotEqual == 9 && jpiLess == 10 && jpiGreater == 11 &&
					 jpiLessOrEqual == 12 && jpiGreaterOrEqual == 13 && jpiAnyArray == 21 &&
					 jpiAnyKey == 22 && jpiAny == 24 && jpiKey == 25 && jpiCurrent == 26 && jpiRoot == 27 &&
					 jpiFilter == 29 && jpiExists == 30 && jpiType == 31 && jpiStartsWith == 41 &&
					 sizeof(JsonPathItem) <= 64,
				 "JsonPathItem ABI");
typedef struct ChildBuf {
	uint64 *out;
	int n, cap;
} ChildBuf;
static bool collect_child_cb(Node *n, ChildBuf *b) { return n != NULL ? ((b->n < b->cap ? (b->out[b->n] = U(n)) : 0), b->n++, false) : false; }
static bool collect_child_visit_cb(Node *n, void *ctx) { return collect_child_cb(n, (ChildBuf *) ctx); }
static bool collect_expr_fields(Node *n, ChildBuf *b) {
	bool stopped = false;
	return sift_expr_visit_children(n, true, collect_child_visit_cb, b, &stopped);
}
static bool
collect_rte_fields(RangeTblEntry *rte, int flags, ChildBuf *b)
{
	if (rte == NULL)
		return true;
	if (flags & QTW_EXAMINE_RTES_BEFORE)
		collect_child_cb((Node *) rte, b);
	switch (rte->rtekind)
	{
		case RTE_RELATION:
			collect_child_cb((Node *) rte->tablesample, b);
			break;
		case RTE_SUBQUERY:
			if (!(flags & QTW_IGNORE_RT_SUBQUERIES))
				collect_child_cb((Node *) rte->subquery, b);
			break;
		case RTE_JOIN:
			if (!(flags & QTW_IGNORE_JOINALIASES))
				collect_child_cb((Node *) rte->joinaliasvars, b);
			break;
		case RTE_FUNCTION:
			collect_child_cb((Node *) rte->functions, b);
			break;
		case RTE_TABLEFUNC:
			collect_child_cb((Node *) rte->tablefunc, b);
			break;
		case RTE_VALUES:
			collect_child_cb((Node *) rte->values_lists, b);
			break;
		case RTE_CTE:
		case RTE_NAMEDTUPLESTORE:
		case RTE_RESULT:
			break;
		default:
			return false;
	}
	collect_child_cb((Node *) rte->securityQuals, b);
	if (flags & QTW_EXAMINE_RTES_AFTER)
		collect_child_cb((Node *) rte, b);
	return true;
}

static bool
collect_query_fields(Query *q, int flags, ChildBuf *b)
{
	if (q->commandType != CMD_SELECT)
		return false;
#if PG_VERSION_NUM >= 180000
	if (q->hasGroupRTE && !(flags & QTW_IGNORE_GROUPEXPRS))
		return false;
#endif
	collect_child_cb((Node *) q->targetList, b);
	collect_child_cb((Node *) q->jointree, b);
	collect_child_cb(q->setOperations, b);
	collect_child_cb(q->havingQual, b);
	collect_child_cb(q->limitOffset, b);
	collect_child_cb(q->limitCount, b);
	collect_child_cb((Node *) q->windowClause, b);
	if (flags & QTW_EXAMINE_SORTGROUP)
	{
		collect_child_cb((Node *) q->distinctClause, b);
		collect_child_cb((Node *) q->groupClause, b);
		collect_child_cb((Node *) q->sortClause, b);
	}
	if (!(flags & QTW_IGNORE_CTE_SUBQUERIES))
		collect_child_cb((Node *) q->cteList, b);
	if (!(flags & QTW_IGNORE_RANGE_TABLE))
	{
		foreach_ptr(RangeTblEntry, rte, q->rtable)
		{
			if (!collect_rte_fields(rte, flags, b))
				return false;
		}
	}
	return true;
}

SiftStatus sift_agg_pg_children(uint64 node, int kind, int flags, bool skip_const_list, uint64 *out, int cap, int *n_out, SiftErrBuf *err) {
	Node *n = P(Node, node);
	ChildBuf b = {.out = out, .n = 0, .cap = cap};
	*n_out = 0;
	if (n == NULL || (kind == 0 && (IsA(n, Var) || IsA(n, Const) || IsA(n, Param))) || (skip_const_list && sift_const_list(n)))
		return SIFT_STATUS_OK;
	if (!InterruptPending && !stack_is_too_deep()) {
		if (kind == 0 && collect_expr_fields(n, &b)) {
			*n_out = b.n;
			return SIFT_STATUS_OK;
		}
		if (kind == 1 && collect_query_fields((Query *) n, flags, &b)) {
			*n_out = b.n;
			return SIFT_STATUS_OK;
		}
		if (kind == 2 && collect_rte_fields((RangeTblEntry *) n, flags, &b)) {
			*n_out = b.n;
			return SIFT_STATUS_OK;
		}
		if (kind == 3) {
			bool ok = true;
			foreach_ptr(RangeTblEntry, rte, (List *) n) {
				if (!collect_rte_fields(rte, flags, &b)) {
					ok = false;
					break;
				}
			}
			if (ok) {
				*n_out = b.n;
				return SIFT_STATUS_OK;
			}
		}
		b.n = 0;
	}
	SIFT_LEAF_TRY(
		CHECK_FOR_INTERRUPTS();
		(void)(kind == 0   ? expression_tree_walker(n, collect_child_cb, &b)
			   : kind == 1 ? query_tree_walker((Query *)n, collect_child_cb, &b, flags)
			   : kind == 2 ? range_table_entry_walker((RangeTblEntry *)n, collect_child_cb, &b, flags)
			   : kind == 3 ? range_table_walker((List *)n, collect_child_cb, &b, flags)
						   : false);
		*n_out = b.n;
	
	);
}
static const SiftResourceId pwt_phase_res[18] = {
	sift_resource_id(agg_parallel_fold, batch_growth_visits, count),
	sift_resource_id(agg_parallel_fold, batch_to_local_visits, count),
	sift_resource_id(agg_parallel_fold, scan_into_visits, count),
	sift_resource_id(agg_parallel_fold, par_scan_morsel_visits, count),
	sift_resource_id(agg_parallel_stream, node_begin_visits, count),
	sift_resource_id(agg_parallel_rows, scan_reserved_rows_visits, count),
	sift_resource_id(agg_parallel_stream, write_page_visits, count),
	sift_resource_id(agg_parallel_stream, delete_units_visits, count),
	sift_resource_id(agg_parallel_stream, stream_units_visits, count),
	sift_resource_id(agg_parallel_stream, reader_visits, count),
	sift_resource_id(table_delta_coverage, par_read_cdview_visits, count),
	sift_resource_id(agg_parallel_stream, contains_dead_visits, count),
	sift_resource_id(agg_parallel_stream, begin_unit_visits, count),
	sift_resource_id(agg_parallel_stream, locate_visits, count),
	sift_resource_id(agg_parallel_distinct, dist_out_new_visits, count),
	sift_resource_id(agg_parallel_distinct, dist_export_visits, count),
	sift_resource_id(agg_topn_execute, topn_run_visits, count),
	SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens};
uint64 sift_fast_phase(uint64 index) {
	if (index < 17)
		sift_phase_visit(pwt_phase_res[index]);
	return index < 18 ? (uint64)pwt_phase_res[index] : (uint64)SIFT_PHASE_agg_topn_f2_expand;
}
uint64 sift_fast_grant(SiftParMemBudget *b) {
	SiftPhaseInputs in = sift_phase_inputs();
	SiftBoundValue gr;
	in.budget = sift_bound_value(b->total_budget);
	in.shared =
		sift_bound_value(pg_atomic_read_u64((pg_atomic_uint64 *)&b->reserved_bytes) - b->leader_bytes);
	in.leader = sift_bound_value(b->leader_bytes);
	in.active = sift_bound_value(0);
	in.consumers = sift_bound_value(b->slots);
	gr = sift_resource_bound(SIFT_RESOURCE_agg_group_hash_admit_grant_bytes, &in);
	return (sift_resources[SIFT_RESOURCE_agg_group_hash_admit_grant_bytes].phase == SIFT_PHASE_agg_group_hash_admit && gr.known && gr.value >= SIFT_PAR_MIN_SHARE_BYTES)
			   ? gr.value
			   : 0;
}
