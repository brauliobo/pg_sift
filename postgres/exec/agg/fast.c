#include "postgres.h"
#include "postgres/pg_exec_group.h"
static inline bool sift_par_budget_close(SiftParMemBudget *b, uint32 launched) {
	bool		ok;
	SpinLockAcquire(&b->lock);
	ok = launched >= b->claimed && launched <= b->slots;
	if (ok)
		b->slots = launched;
	SpinLockRelease(&b->lock);
	return ok;
}
static inline bool sift_par_budget_join(SiftParMemBudget *b, uint32 generation) {
	bool		ok;
	uint32		active;
	SpinLockAcquire(&b->lock);
	active = pg_atomic_read_u32(&b->active_workers);
	ok = generation == b->generation && b->claimed < b->slots && b->slot_bytes > 0;
	if (ok) {
		const uint64 reserved = pg_atomic_read_u64(&b->reserved_bytes) + (active + 1) * b->slot_bytes;
		Assert(reserved <= b->total_budget);
		b->claimed++;
		b->peak_reserved = Max(b->peak_reserved, reserved);
		pg_atomic_write_u32(&b->active_workers, active + 1);
	}
	SpinLockRelease(&b->lock);
	return ok;
}
static inline bool sift_par_budget_leave(SiftParMemBudget *b, uint32 generation) {
	bool		ok;
	uint32		active;
	SpinLockAcquire(&b->lock);
	active = pg_atomic_read_u32(&b->active_workers);
	ok = generation == b->generation && active > 0;
	if (ok)
		pg_atomic_write_u32(&b->active_workers, active - 1);
	SpinLockRelease(&b->lock);
	return ok;
}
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
typedef struct SiftRsScanState {
	CustomScanState css;
	void *rs;
} SiftRsScanState;
typedef SiftStatus (*IleMutCb)(void *node, void *ctx, void **res_out, bool *recurse_out, SiftErrBuf *err);
typedef struct ChildBuf {
	uint64 *out;
	int n, cap;
} ChildBuf;
static bool collect_child_cb(Node *n, ChildBuf *b) { return n != NULL ? ((b->n < b->cap ? (b->out[b->n] = U(n)) : 0), b->n++, false) : false; }
static bool collect_expr_fields(Node *n, ChildBuf *b) {
	List *args;
	switch (nodeTag(n)) {
		case T_List:
			args = (List *) n;
			break;
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			args = ((OpExpr *) n)->args;
			break;
		case T_FuncExpr:
			args = ((FuncExpr *) n)->args;
			break;
		case T_BoolExpr:
			args = ((BoolExpr *) n)->args;
			break;
		case T_ScalarArrayOpExpr:
			args = ((ScalarArrayOpExpr *) n)->args;
			break;
		case T_TargetEntry:
			collect_child_cb((Node *) ((TargetEntry *) n)->expr, b);
			return true;
		case T_RelabelType:
			collect_child_cb((Node *) ((RelabelType *) n)->arg, b);
			return true;
		case T_NullTest:
			collect_child_cb((Node *) ((NullTest *) n)->arg, b);
			return true;
		case T_BooleanTest:
			collect_child_cb((Node *) ((BooleanTest *) n)->arg, b);
			return true;
		case T_CoerceViaIO:
			collect_child_cb((Node *) ((CoerceViaIO *) n)->arg, b);
			return true;
		case T_FieldSelect:
			collect_child_cb((Node *) ((FieldSelect *) n)->arg, b);
			return true;
		case T_CollateExpr:
			collect_child_cb((Node *) ((CollateExpr *) n)->arg, b);
			return true;
		case T_CoerceToDomain:
			collect_child_cb((Node *) ((CoerceToDomain *) n)->arg, b);
			return true;
		case T_PlaceHolderVar:
			collect_child_cb((Node *) ((PlaceHolderVar *) n)->phexpr, b);
			return true;
		case T_CoalesceExpr:
			args = ((CoalesceExpr *) n)->args;
			break;
		case T_MinMaxExpr:
			args = ((MinMaxExpr *) n)->args;
			break;
		case T_RowExpr:
			args = ((RowExpr *) n)->args;
			break;
		case T_GroupingFunc:
			args = ((GroupingFunc *) n)->args;
			break;
		case T_ArrayExpr:
			args = ((ArrayExpr *) n)->elements;
			break;
		case T_CaseWhen:
			collect_child_cb((Node *) ((CaseWhen *) n)->expr, b);
			collect_child_cb((Node *) ((CaseWhen *) n)->result, b);
			return true;
		case T_CaseExpr:
			collect_child_cb((Node *) ((CaseExpr *) n)->arg, b);
			foreach_ptr(Node, child, ((CaseExpr *) n)->args)
				collect_child_cb(child, b);
			collect_child_cb((Node *) ((CaseExpr *) n)->defresult, b);
			return true;
		case T_FromExpr:
			foreach_ptr(Node, child, ((FromExpr *) n)->fromlist)
				collect_child_cb(child, b);
			collect_child_cb((Node *) ((FromExpr *) n)->quals, b);
			return true;
		case T_JoinExpr:
			collect_child_cb((Node *) ((JoinExpr *) n)->larg, b);
			collect_child_cb((Node *) ((JoinExpr *) n)->rarg, b);
			collect_child_cb((Node *) ((JoinExpr *) n)->quals, b);
			return true;
		case T_SubLink:
			collect_child_cb((Node *) ((SubLink *) n)->testexpr, b);
			collect_child_cb((Node *) ((SubLink *) n)->subselect, b);
			return true;
		case T_Aggref:
			foreach_ptr(Node, child, ((Aggref *) n)->aggdirectargs)
				collect_child_cb(child, b);
			foreach_ptr(Node, child, ((Aggref *) n)->args)
				collect_child_cb(child, b);
			foreach_ptr(Node, child, ((Aggref *) n)->aggorder)
				collect_child_cb(child, b);
			foreach_ptr(Node, child, ((Aggref *) n)->aggdistinct)
				collect_child_cb(child, b);
			collect_child_cb((Node *) ((Aggref *) n)->aggfilter, b);
			return true;
		case T_WindowFunc:
			foreach_ptr(Node, child, ((WindowFunc *) n)->args)
				collect_child_cb(child, b);
			collect_child_cb((Node *) ((WindowFunc *) n)->aggfilter, b);
			return true;
		case T_RestrictInfo:
			collect_child_cb((Node *) ((RestrictInfo *) n)->clause, b);
			return true;
		case T_RangeTblRef:
		case T_SortGroupClause:
		case T_CaseTestExpr:
		case T_CoerceToDomainValue:
		case T_SetToDefault:
		case T_CurrentOfExpr:
		case T_SQLValueFunction:
		case T_NextValueExpr:
			return true;
		default:
			return false;
	}
	foreach_ptr(Node, child, args)
		collect_child_cb(child, b);
	return true;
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
#if PG_VERSION_NUM >= 180000
	if (q->commandType != CMD_SELECT || (q->hasGroupRTE && !(flags & QTW_IGNORE_GROUPEXPRS)))
#else
	if (q->commandType != CMD_SELECT)
#endif
		return false;
	collect_child_cb((Node *) q->targetList, b);
	collect_child_cb((Node *) q->jointree, b);
	collect_child_cb(q->setOperations, b);
	collect_child_cb(q->havingQual, b);
	collect_child_cb(q->limitOffset, b);
	collect_child_cb(q->limitCount, b);
	collect_child_cb((Node *) q->groupingSets, b);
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
	SiftStatus st = SIFT_STATUS_OK;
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
	SIFT_HOST_TRY(err, st) {
		CHECK_FOR_INTERRUPTS();
		(void)(kind == 0   ? expression_tree_walker(n, collect_child_cb, &b)
			   : kind == 1 ? query_tree_walker((Query *)n, collect_child_cb, &b, flags)
			   : kind == 2 ? range_table_entry_walker((RangeTblEntry *)n, collect_child_cb, &b, flags)
			   : kind == 3 ? range_table_walker((List *)n, collect_child_cb, &b, flags)
						   : false);
		*n_out = b.n;
	}
	SIFT_HOST_CATCH();
	return st;
}
typedef struct IleMutCtx {
	IleMutCb cb;
	void *ctx;
	SiftStatus st;
	SiftErrBuf *err;
} IleMutCtx;
static Node * ile_mut_trampoline(Node *n, IleMutCtx *m) {
	void *res = NULL;
	bool rec = false;
	return (m->st != SIFT_STATUS_OK || n == NULL)								? NULL
		   : ((m->st = m->cb(n, m->ctx, &res, &rec, m->err)) != SIFT_STATUS_OK) ? NULL
		   : rec ? expression_tree_mutator(n, ile_mut_trampoline, m)
				 : (Node *)res;
}
SiftStatus sift_ile_tree_mutate(void *node, bool is_query, int flags, IleMutCb cb, void *ctx, void **out, SiftErrBuf *err) {
	SiftStatus st = SIFT_STATUS_OK;
	IleMutCtx m = {.cb = cb, .ctx = ctx, .st = SIFT_STATUS_OK, .err = err};
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		*out = is_query ? (void *)query_tree_mutator((Query *)node, ile_mut_trampoline, &m, flags)
						: (void *)ile_mut_trampoline((Node *)node, &m);
	}
	SIFT_HOST_CATCH();
	return st != SIFT_STATUS_OK ? st : m.st;
}
SiftStatus sift_agg_node_list(const uint64 *nodes, int count, bool conjunction, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;
	if (count <= 0) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st) {
		List *list = NIL;
		for (int i = 0; i < count; i++)
			list = lappend(list, P(void, nodes[i]));
		*out = conjunction && list ? U(make_ands_explicit(list)) : U(list);
	}
	SIFT_HOST_CATCH();
	return st;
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
uint64 sift_fast_parent(MemoryContext ctx) { return U(MemoryContextGetParent(ctx)); }
uint64 sift_fast_owner(void *chunk) { return U(GetMemoryChunkContext(chunk)); }
uint64 sift_fast_lock_init(slock_t *lock) {
	SpinLockInit(lock);
	return 0;
}
uint64 sift_fast_lock_acquire(slock_t *lock) {
	SpinLockAcquire(lock);
	return 0;
}
uint64 sift_fast_lock_release(slock_t *lock) {
	SpinLockRelease(lock);
	return 0;
}
uint64 sift_fast_barrier(void) {
	pg_read_barrier();
	return 0;
}
uint64 sift_fast_phase(uint64 index) {
	if (index < 17)
		sift_phase_visit(pwt_phase_res[index]);
	return index < 18 ? (uint64)pwt_phase_res[index] : (uint64)SIFT_PHASE_agg_topn_f2_expand;
}
uint64 sift_fast_clear(TupleTableSlot *slot) {
	ExecClearTuple(slot);
	return 0;
}
uint64 sift_fast_store(TupleTableSlot *slot) {
	ExecStoreVirtualTuple(slot);
	return 0;
}
uint64 sift_fast_item(const List *list, uint64 index) { return U(list_nth(list, index)); }
uint64 sift_fast_integer(const List *list, uint64 index) { return (uint64)(int64)list_nth_int(list, index); }
uint64 sift_fast_window_tag(uint64 window) { return window ? T_WindowFunc : T_Invalid; }
uint64 sift_fast_tag(const Node *node) {
	if (!node)
		return 0;
	switch (nodeTag(node)) {
	case T_Var:
		return 1;
	case T_Const:
		return 2;
	case T_Param:
		return 3;
	case T_OpExpr:
		return 4;
	case T_FuncExpr:
		return 5;
	case T_NullTest:
		return 6;
	case T_ScalarArrayOpExpr:
		return 7;
	case T_CaseExpr:
		return 8;
	case T_RelabelType:
		return 9;
	case T_CoerceViaIO:
		return 10;
	case T_PlaceHolderVar:
		return 11;
	case T_TargetEntry:
		return 12;
	case T_WindowFunc:
		return 13;
	case T_Aggref:
		return 14;
	case T_CustomPath:
		return 15;
	case T_SubqueryScanPath:
		return 16;
	case T_ProjectionPath:
		return 17;
	case T_MemoizePath:
		return 18;
	case T_LimitPath:
		return 19;
	case T_SortPath:
		return 20;
	case T_IncrementalSortPath:
		return 21;
	case T_GatherPath:
		return 22;
	case T_GatherMergePath:
		return 23;
	case T_NestPath:
		return 24;
	case T_IndexPath:
		return 25;
	default:
		return 255;
	}
}
uint64 sift_fast_mvcc(Snapshot snap) { return IsMVCCSnapshot(snap); }
uint64 sift_fast_disabled(const Path *path) { return sift_path_disabled(path); }
uint64 sift_fast_size(const void *datum) { return VARSIZE(datum); }
uint64 sift_fast_string(void *node) { return U(strVal(node)); }
uint64 sift_fast_natts(Relation rel) { return RelationGetNumberOfAttributes(rel); }
uint64 sift_fast_window_path(void) { return U(&sift_agg_window_path_methods); }
uint64 sift_fast_window_plan(void) { return U(&sift_agg_window_plan_methods); }
uint64 sift_fast_topn_path(void) { return U(&sift_agg_topn_path_methods); }
uint64 sift_fast_topn_plan(void) { return U(&sift_agg_topn_plan_methods); }
uint64 sift_fast_plan_state(CustomScanState *node) { return U(&node->ss.ps); }
uint64 sift_fast_state(const SiftRsScanState *node) { return U(node->rs); }
uint64 sift_fast_set_state(SiftRsScanState *node, void *state) {
	node->rs = state;
	return 0;
}
uint64 sift_fast_tuple(const TupleTableSlot *node, uint64 *out) {
	p4(out, U(node->tts_values), U(node->tts_isnull), U(node->tts_tupleDescriptor),
	   (uint64)(int64)node->tts_tupleDescriptor->natts);
	return 0;
}
uint64 sift_fast_scan(const CustomScanState *node, uint64 *out) {
	const EState *es = node->ss.ps.state;
	p4(out, U(((const CustomScan *)node->ss.ps.plan)->custom_private), U(node->ss.ss_ScanTupleSlot), U(es),
	   U(node->ss.ps.ps_ExprContext));
	out[4] = U(node->ss.ps.chgParam);
	p4(out + 5, es ? U(es->es_query_cxt) : 0, es ? U(es->es_snapshot) : 0, es ? U(es->es_param_list_info) : 0,
	   es ? (uint64)(es->es_instrument != 0) : 0);
	return 0;
}
uint64 sift_fast_flags(const ExplainState *node) { return (uint64)((node->verbose ? 1U : 0U) | (node->analyze ? 2U : 0U)); }
uint64 sift_fast_relation(RelationData *node, uint64 *out) {
	p4(out, node->rd_index != NULL ? (uint64)node->rd_index->indrelid : 0,
	   F64U((double)node->rd_rel->reltuples), (uint64)(int64)RelationGetNumberOfAttributes(node),
	   (uint64)(node->rd_tableam == GetHeapamTableAmRoutine()));
	return 0;
}
uint64 sift_fast_workers(const ParallelContext *node, uint64 *out) {
	p4(out, (uint64)(int64)node->nworkers, (uint64)(int64)node->nworkers_launched, U(node->seg),
	   U(node->toc));
	return 0;
}
uint64 sift_fast_worker(const ParallelContext *node, uint64 index) { return U(node->worker[(int)index].bgwhandle); }
uint64 sift_fast_estate(const EState *node, uint64 *out) {
	p2(out, U(node->es_snapshot), U(node->es_param_list_info));
	return 0;
}
uint64 sift_fast_budget_join(SiftParMemBudget *budget, uint64 slot) { return sift_par_budget_join(budget, slot); }
uint64 sift_fast_budget_leave(SiftParMemBudget *budget, uint64 slot) { return sift_par_budget_leave(budget, slot); }
uint64 sift_fast_budget_close(SiftParMemBudget *budget, uint64 slot) { return sift_par_budget_close(budget, slot); }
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
