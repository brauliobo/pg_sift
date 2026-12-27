#include "postgres.h"
#include "core/sift.h"
#include "utils/sortsupport.h"
#include "utils/typcache.h"
#include <math.h>
#include "access/table.h"
#include "catalog/pg_proc_d.h"
#include "parser/scansup.h"
#include "utils/datetime.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/ruleutils.h"
#include "utils/uuid.h"
#include "agg/cost/ffi.h"
#include "agg/ffi.h"
#include "agg/distinct/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/join/ffi.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/ffi.h"
#include "col/am/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/agg_exec_pg_group.h"
#include "host_pg/ffi_pg.h"

static inline bool
sift_calendar_stride_ok(int64 stride)
{
	return stride == SIFT_DATEBIN_DAY || stride == SIFT_DATEBIN_WEEK ||
		stride == SIFT_DATEBIN_MONTH || stride == SIFT_DATEBIN_QUARTER ||
		stride == SIFT_DATEBIN_YEAR;
}


SiftStatus sift_pg_plan_memory_context_alloc(void *p_0, void *p_1, int64 *i_1, uint64 u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const Jsonb *jb = memcpy(MemoryContextAlloc(p_1, u_0), p_0, u_0);
		(*i_1) = JB_ROOT_COUNT(jb);
		(*u_1) = JB_ROOT_IS_ARRAY(jb) && !JB_ROOT_IS_SCALAR(jb);
	);
}
SiftStatus sift_pg_plan_direct_function_call1(void *p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) DirectFunctionCall1(jsonb_array_length, PointerGetDatum(memcpy(MemoryContextAlloc(p_1, u_0), p_0, u_0)))); }
uint64 sift_pg_plan_read_uintptr_t(void) { return (uintptr_t) CurrentMemoryContext; }
uint64 sift_pg_plan_read_arg(const void *p0) { return (uintptr_t) ((const RelabelType *) p0)->arg; }
uint64 sift_pg_plan_read_clause(const void *p0) { return (uintptr_t) ((const RestrictInfo *) p0)->clause; }
uint64 sift_pg_plan_read_str_val(const void *p0) { return (uintptr_t) strVal(unconstify(void *, p0)); }
void *
sift_pg_plan_query_state(const void *query, void **plan)
{
	const QueryDesc *qd = query;

	*plan = qd->planstate;
	return qd->estate;
}

uint64 sift_pg_plan_read_es_query_cxt(const void *p0) { return (uintptr_t) ((const EState *) p0)->es_query_cxt; }
uint64
sift_pg_plan_read_func_expr(const void *p0)
{
	return (uint64) (IsA(p0, Var)			 ? 1
					 : IsA(p0, Const)		 ? 2
					 : IsA(p0, FuncExpr)	 ? 3
					 : IsA(p0, OpExpr)		 ? 4
					 : IsA(p0, RelabelType)	 ? 5
					 : IsA(p0, Param)		 ? 6
					 : IsA(p0, NullTest)	 ? 7
					 : IsA(p0, BoolExpr)	 ? 8
					 : IsA(p0, Aggref)		 ? 9
					 : IsA(p0, RestrictInfo) ? 10
					 : IsA(p0, Query)		 ? 11
					 : IsA(p0, SubLink)		 ? 12
					 : IsA(p0, JoinExpr)	 ? 13
					 : IsA(p0, CustomPath)	 ? 14
					 : IsA(p0, IndexPath)	 ? 15
											 : 0);
}
uint64 sift_pg_plan_read_bms_membership(const void *p0) { return (uint64) (bms_membership((const Bitmapset *) p0) == BMS_MULTIPLE); }
uint64 sift_pg_plan_read_linitial(const void *p0) { return (uint64) (p0 != NULL && IsA(p0, List) && list_length((const List *) p0) > 0 && IsA(linitial((const List *) p0), Const)); }
uint64 sift_pg_plan_read_spec(const void *p0) { return (uint64) (((const SiftAggFuseArm *) p0)->spec != NULL && ((const SiftAggFuseArm *) p0)->spec->marker != NULL); }
uint64 sift_pg_plan_read_planner_rt_fetch(const void *p0, const void *p1) { return (uint64) planner_rt_fetch((Index) (uintptr_t) p1, (PlannerInfo *) p0)->inh; }
uint64 sift_pg_plan_read_col_def_arrlen_head(const void *p0, const void *p1) { return sift_col_def_arrlen_head(&((const SiftColSchema *) p0)->cols[(uintptr_t) p1]); }
uint64 sift_pg_plan_read_keymap_type(const void *p0, const void *p1) { return (uint64) sift_keymap_type(TupleDescAttr(RelationGetDescr((Relation) p0), (int) (uintptr_t) p1 - 1)->atttypid); }
uint64 sift_pg_plan_read_maxalign(void) { return (uint64) (MAXALIGN(sizeof(SiftJoinParDsm))); }
uint64 sift_pg_plan_read_sizeof(void) { return (uint64) (sizeof(SiftAggLeaves)); }
uint64 sift_pg_plan_read_offsetof(void) { return (uint64) (offsetof(SiftAggFuseCohort, arms)); }
uint64 sift_pg_plan_read_sizeof_1_17(void) { return (uint64) (sizeof(SiftCcPolicy)); }
uint64 sift_pg_plan_read_sizeof_1_18(void) { return (uint64) (sizeof(SiftStarDim)); }
uint64 sift_pg_plan_read_sizeof_1_19(void) { return (uint64) (sizeof(SiftDateBin)); }
uint64 sift_pg_plan_read_row_marks(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const Query *q = p0;
	uint64 fl = (q->rowMarks != NIL ? 1ULL : 0ULL) | (q->hasModifyingCTE ? 2ULL : 0ULL) |
				(q->cteList != NIL ? 4ULL : 0ULL) | (q->hasSubLinks ? 8ULL : 0ULL) |
				(q->hasWindowFuncs ? 16ULL : 0ULL) | (q->groupingSets != NIL ? 32ULL : 0ULL) |
				(q->distinctClause != NIL ? 64ULL : 0ULL) | (q->havingQual != NULL ? 128ULL : 0ULL) |
				(q->setOperations != NULL ? 256ULL : 0ULL) | (q->hasRowSecurity ? 512ULL : 0ULL) |
				(q->hasAggs ? 1024ULL : 0ULL) | (q->hasDistinctOn ? 2048ULL : 0ULL) |
				(q->hasTargetSRFs ? 4096ULL : 0ULL) | (q->groupClause != NIL ? 8192ULL : 0ULL) |
				(XactIsoLevel == XACT_SERIALIZABLE ? 16384ULL : 0ULL) | (sift_enable_agg ? 32768ULL : 0ULL) |
				(sift_agg_scope ? 65536ULL : 0ULL) | (sift_agg_force ? 131072ULL : 0ULL);
	memcpy(o, (uint64[8]) {q->commandType, fl, (uintptr_t) q->rtable, (uintptr_t) q->targetList, (uintptr_t) q->cteList, (uintptr_t) q->groupClause, (uintptr_t) q->distinctClause, (uintptr_t) (q->jointree ? q->jointree->fromlist : NIL)}, 64);
	return 1;
}
uint64 sift_pg_plan_read_lateral(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const RangeTblEntry *rte = p0;
	uint64 fl = (rte->lateral ? 1U : 0U) | (rte->securityQuals != NIL ? 2U : 0U) | (rte->inh ? 4U : 0U) |
				(rte->security_barrier ? 8U : 0U) | (rte->tablesample != NULL ? 16U : 0U);
#if PG_VERSION_NUM >= 180000
	if (rte->rtekind == RTE_GROUP)
		fl |= 32U;
#endif
	memcpy(o,
		   (uint64[7]){rte->rtekind, rte->relid, fl, rte->ctelevelsup,
					   (uintptr_t) (rte->eref && rte->eref->aliasname ? rte->eref->aliasname : ""),
					   (uintptr_t) (rte->rtekind == RTE_CTE ? rte->ctename : NULL), (uintptr_t) rte->subquery},
		   56);
	return 1;
}
uint64 sift_pg_plan_read_expr(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){
			   (uintptr_t) ((const TargetEntry *) p0)->expr, (uint64) (int64) ((const TargetEntry *) p0)->resno,
			   ((const TargetEntry *) p0)->resjunk, ((const TargetEntry *) p0)->ressortgroupref,
			   (uintptr_t) (((const TargetEntry *) p0)->resname ? ((const TargetEntry *) p0)->resname : "")},
		   40);
	return 1;
}
uint64 sift_pg_plan_read_parse(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){(uintptr_t) (p0 ? ((const PlannerInfo *) p0)->parse : NULL),
					   p0 ? ((const PlannerInfo *) p0)->query_level : 1,
					   p0 ? ((const PlannerInfo *) p0)->simple_rel_array_size : 0,
					   (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->simple_rel_array : NULL),
					   (uintptr_t) (p0 ? ((const PlannerInfo *) p0)->upper_targets[UPPERREL_DISTINCT] : NULL)},
		   40);
	return 1;
}
uint64 sift_pg_plan_read_max(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){(uintptr_t) ((const CommonTableExpr *) p0)->ctename,
					   ((const CommonTableExpr *) p0)->cterecursive,
					   ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeAlways	? 1
					   : ((const CommonTableExpr *) p0)->ctematerialized == CTEMaterializeNever ? 2
																								: 0,
					   Max(((const CommonTableExpr *) p0)->cterefcount, 0),
					   (uintptr_t) ((const CommonTableExpr *) p0)->ctequery},
		   40);
	return 1;
}
uint64 sift_pg_plan_read_tle_sort_group_ref(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[5]){((const SortGroupClause *) p0)->tleSortGroupRef, ((const SortGroupClause *) p0)->eqop,
					   ((const SortGroupClause *) p0)->sortop, ((const SortGroupClause *) p0)->nulls_first,
					   ((const SortGroupClause *) p0)->hashable},
		   40);
	return 1;
}
uint64 sift_pg_plan_read_lefttree(const void *p0, const void *p1) {
	Plan	   *p = (Plan *) p0;
	p->lefttree = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_righttree(const void *p0, const void *p1) {
	Plan	   *p = (Plan *) p0;
	p->righttree = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_subplan(const void *p0, const void *p1) {
	Plan	   *p = (Plan *) p0;
	((SubqueryScan *) p)->subplan = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_plan_tree(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[3]) {(uintptr_t) ((PlannedStmt *) p0)->planTree, (uintptr_t) ((PlannedStmt *) p0)->subplans, ((PlannedStmt *) p0)->parallelModeNeeded}, 24);
	return 1;
}
uint64 sift_pg_plan_read_plan_tree_5_5(const void *p0, const void *p1) {
	((PlannedStmt *) p0)->planTree = (Plan *) p1;
	return 1;
}
uint64 sift_pg_plan_read_group_clause(const void *p0, const void *p1) {
	((Query *) p0)->groupClause = (List *) p1;
	((Query *) p0)->distinctClause = NIL;
	((Query *) p0)->hasAggs = true;
	return 1;
}
uint64 sift_pg_plan_read_list_nth_cell(const void *p0, const void *p1, int64 i0) {
	list_nth_cell((List *) p0, (int) (i0 - 10))->ptr_value = (void *) p1;
	return 1;
}
uint64 sift_pg_plan_read_min(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const AggPlan *p = p0;
	memcpy(o,
		   (uint64[11]){p->xseed && p->xseed->unnest, p->xseed ? p->xseed->elem.fn : 0,
						p->xseed ? (uint64) (int64) p->xseed->elem.group_leaf : (uint64) (int64) -1,
						p->xseed ? (uint64) (int64) p->xseed->elem.attno : 0, p->rel ? p->rel->relid : 0,
						p->index ? (uint64) Min(p->index->ncolumns, INDEX_MAX_KEYS) : 0,
						(uintptr_t) (p->index ? p->index->indexkeys : NULL), (uint64) (int64) p->sch.natts,
						(uintptr_t) p->leaves.first, (uintptr_t) p->leaves.schema, p->why},
		   88);
	return 1;
}
uint64 sift_pg_plan_read_batch_ok(const void *p0) {
	((AggPlan *) p0)->batch_ok = true;
	return 1;
}
uint64 sift_pg_plan_read_agg_two_input_states(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const PlanState *ps = p0;
	const CustomScan *cs = IsA(ps->plan, CustomScan) ? (const CustomScan *) ps->plan : NULL;
	memcpy(o,
		   (uint64[4]){cs && cs->methods == &sift_agg_two_plan_methods,
					   (uintptr_t) (cs && cs->methods == &sift_agg_two_plan_methods
										? sift_agg_two_input_states((const CustomScanState *) ps)
										: NULL),
					   cs && sift_is_agg_scan(cs),
					   (uintptr_t) (IsA(ps, CteScanState) ? ((const CteScanState *) ps)->cteplanstate : NULL)},
		   32);
	return 1;
}
uint64 sift_pg_plan_read_table(const void *p0, const void *p1) {
	const SiftAggRel *rel = p0;
	if (rel->table != NULL || rel->ops == NULL || rel->ops->jsonb == NULL || !rel->ops->jsonb->array_length)
		return 0;
	*(SiftAggLeaves *) p1 = (SiftAggLeaves) {.schema = rel->colrel->schema, .first = rel->colrel->first, .nleaves = rel->colrel->nleaves, .json = rel->colrel->json};
	return 1;
}
uint64 sift_pg_plan_read_spec_6_5(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[9]){((const ScopeShow *) p0)->spec->summary_oid, (uintptr_t) ((const ScopeShow *) p0)->rel,
					   ((const ScopeShow *) p0)->spec->ord, ((const ScopeShow *) p0)->spec->key_rel,
					   (uintptr_t) ((const ScopeShow *) p0)->key, (uint64) (int64) ((const ScopeShow *) p0)->nkeys,
					   ((const ScopeShow *) p0)->spec->once,
					   ((const ScopeShow *) p0)->spec->by_key || ((const ScopeShow *) p0)->spec->grouped_const,
					   (uintptr_t) ((const ScopeShow *) p0)->fallback},
		   72);
	return 1;
}
uint64 sift_pg_plan_read_spec_6_6(const void *p0, const void *p1) {
	return sift_pg_plan_read_spec_6_5(p0, p1);
}
uint64 sift_pg_plan_read_spec_6_7(const void *p0, const void *p1) {
	return sift_pg_plan_read_spec_6_5(p0, p1);
}
uint64 sift_pg_plan_read_agg_part_prune_at_start(const void *p0) {
	const AggPlan *p = p0;
	return sift_agg_part_prune_at_start(&p->spec);
}
uint64 sift_pg_plan_read_heap_vet_rows(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const SiftAggScanStats *st = p0;
	memcpy(o, (uint64[8]) {st->heap_vet_rows, st->heap_vet_blocks, st->heap_rows_dead, (uintptr_t) st->heap_vet_why, st->heap_reread_rows, st->grans, st->grans_pruned_zone, st->grans_pruned_skip}, 64);
	return 1;
}
uint64 sift_pg_plan_read_agg_key_bin(const void *p0, const void *p1, int64 i0) {
	uint64 *o = (uint64 *) p1;
	const SiftAggBin *b = sift_agg_key_bin(p0, (int) (i0 - 10));
	if (b == NULL)
		return 0;
	memcpy(o, (uint64[3]) {(uint64) (int64) b->status, (uint64) b->origin, sift_calendar_stride_ok(b->stride_us)}, 24);
	return 1;
}
static IndexOptInfo *
plan_index(const RelOptInfo *rel, Oid oid)
{
	SIFT_LINEAR_WALK(walk, list_length(rel->indexlist));
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		SIFT_WALK_STEP(walk);
		if (ix->indexoid == oid)
			return ix;
	}
	return NULL;
}

uint64 sift_pg_plan_read_agg_spec_part_oid(const void *p0, const void *p1, int64 i0) {
	const AggPlan *p = p0;
	Oid			oid = sift_agg_spec_part_oid(&p->spec, (int) i0);
	IndexOptInfo *ix = plan_index(p1, oid);
	return ((uint64) oid << 32) | (sift_agg_spec_part_is_table(&p->spec, (int) i0) ? 1U : 0U) |
		   (ix && ix->indexprs != NIL ? 2U : 0U) | (ix && ix->indpred != NIL ? 4U : 0U) |
		   (ix ? ((uint64) ix->ncolumns << 8) | ((uint64) ix->nkeycolumns << 16) : 0);
}
uint64 sift_pg_plan_read_spec_part_info(const void *spec, int k) {
	return ((uint64) sift_agg_spec_part_oid(spec, k) << 1) | (sift_agg_spec_part_is_table(spec, k) ? 1U : 0U);
}
uint64 sift_pg_plan_read_foreach_ptr(const void *p0, const void *p1, int64 i0) {
	const IndexOptInfo *ix = plan_index(p0, (Oid) (uintptr_t) p1);
	return ix ? (uint64) (int64) ix->indexkeys[i0] : 0;
}
