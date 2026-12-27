#include "host_pg/f2_root_pg.h"
#include "access/attmap.h"
#include "utils/tuplesort.h"
#include "executor/nodeSubplan.h"
#include "nodes/makefuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/spccache.h"
#include "agg/par/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/ffi.h"
#include "agg/scope/ffi.h"
#include "col/am/ffi.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/scope/int.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/agg/unnest/ffi.h"
#include "col/f2/cube/list_cube.h"
#include "col/f2/lookup/ffi.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/ffi.h"
#include "col/f2/scope/ffi.h"
#include "core/ffi.h"
#include "table/f2/ffi.h"
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/ffi_pg.h"

static inline int64
sift_agg_json_int(Oid typid, Datum value)
{
	switch (typid)
	{
		case INT2OID:
			return DatumGetInt16(value);
		case INT4OID:
			return DatumGetInt32(value);
		case INT8OID:
			return DatumGetInt64(value);
		default:
			return DatumGetBool(value);
	}
}

static inline double
sift_agg_json_float(Oid typid, Datum value)
{
	return typid == FLOAT4OID ? sift_f4_datum_wide(value) : DatumGetFloat8(value);
}

static inline void
sift_batch_iter_init(SiftBatchIter *it, const SiftBatchSel *bs)
{
	it->bs = bs;
	it->i = 0;
	it->word = 0;
	it->bits = (bs->has_sel || bs->all_active) ? 0 : bs->mask[0];
}


extern SiftStatus sift_rs_scope_run(ScopeState *, EState *, SiftErrBuf *);
extern void sift_rs_scope_begin(CustomScanState *, EState *, int);
extern TupleTableSlot *sift_rs_scope_exec(CustomScanState *);
extern void sift_rs_scope_end(CustomScanState *);
extern void sift_rs_scope_rescan(CustomScanState *);
extern void sift_rs_scope_explain(CustomScanState *, List *, ExplainState *);
extern bool sift_rs_projsort_shape_ok(PlannerInfo *, RelOptInfo *, RangeTblEntry *);
extern void sift_rs_projsort_pathlist(PlannerInfo *, RelOptInfo *, RangeTblEntry *, bool);
extern void sift_rs_projsort_begin(CustomScanState *, EState *, int);
extern TupleTableSlot *sift_rs_projsort_next(ScanState *);
extern void sift_rs_projsort_end(CustomScanState *);
extern void sift_rs_projsort_rescan(CustomScanState *);
extern void sift_rs_projsort_explain(CustomScanState *, List *, ExplainState *);
extern SiftStatus sift_rs_agg_unnest_two_level(const SiftAggSpec *, SiftAggGroup *, const SiftTwoCellsPlan *,
											   const SiftAggSpec *, SiftAggGroup *, Relation, Relation, ScanKey,
											   int, Snapshot, const struct SiftScopeRouter *, SiftAggScanStats *,
											   struct SiftAggStarRun *, bool *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_agg_unnest_two_level_multi(SiftTwoSharedArm *, int, Relation, Relation, ScanKey, int, Snapshot, const struct SiftScopeRouter *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_cohort_worth_stored(const SiftAggSpec *const *, int, double, double, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_agg_spec_range_days(PlannerInfo *, RelOptInfo *, Relation, Relation, const SiftAggSpec *, double *, double *, double *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_derived_list_bind_part(SiftDerivedListBindCtx *, const SiftF2GranOffer *, Relation, const SiftPart *, const SiftPreaggStored *, const SiftDerivedRecord *, SiftDerivedListPart **, SiftErrBuf *);
extern SiftStatus sift_rs_derived_list_close_validations(List *, SiftErrBuf *);
extern SiftStatus sift_rs_derived_list_granule_current(SiftDerivedListBindCtx *, SiftDerivedListPart *, const SiftF2GranOffer *, const SiftDerivedRecord *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_try_granule(void *, const SiftF2GranOffer *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_batch_flush(void *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_open_stored(TwoPreaggCtx *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_close_stored(TwoPreaggCtx *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_spine_init(TwoPreaggCtx *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_spine_close(TwoPreaggCtx *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_const_keys(TwoPreaggCtx *, SiftErrBuf *);
extern SiftStatus sift_rs_two_preagg_alloc_key_vec(TwoPreaggCtx *, int, Oid, SiftErrBuf *);
extern SiftStatus sift_rs_two_solo_probe_cb(void *, const SiftF2GranOffer *, SiftErrBuf *);
extern SiftStatus sift_rs_two_shared_probe_cb(void *, const SiftF2GranOffer *, SiftErrBuf *);
extern SiftStatus sift_rs_two_shared_try_whole_cb(void *, const SiftF2GranOffer *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_two_shared_try_gran_cb(void *, const SiftF2GranOffer *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_two_shared_flush_all_cb(void *, SiftErrBuf *);
extern double sift_rs_two_whole_month_days(double lo_day, double hi_day);
extern SiftStatus sift_rs_agg_unnest_run(UnRun *, const SiftAggSpec *, SiftAggGroup *, Relation, Relation, ScanKey, int32, Snapshot, const struct SiftScopeRouter *, SiftAggScanStats *, SiftAggStarRun *, SiftErrBuf *);
extern SiftStatus sift_rs_agg_unnest_run_arms(SiftAggFuseCohort *, const SiftAggScanArm *, Relation, Relation, Snapshot, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_open_run(UnRun *, const SiftAggSpec *, SiftAggGroup *, SiftAggRows *, Relation, Relation, ScanKey, int32, Snapshot, SiftAggScanStats *, SiftAggStarRun *, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_batch(UnRun *, const SiftF2ExtBatch *, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_begin(const SiftAggSpec *, Relation, Relation, ScanKey, int32, Snapshot, SiftAggScanStats *, struct SiftAggStarRun *, void **, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_plan(void *, const struct SiftScopeRouter *, Size, SiftPlanEmit, void *, SiftParPlan *, bool, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_start(void *, bool (*) (void *, uint64), void *, const uint64 *, uint32, bool, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_run(void *, SiftAggGroup *, const SiftParPartHdr *, uint32, uint32, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_end(void *, SiftErrBuf *);
extern SiftStatus sift_rs_two_stream_specs(const SiftAggSpec *const *, int32, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_two_stream_can_add(List *, List *, PlanState *, int32, MemoryContext, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_two_stream_cov(const SiftAggSpec *, List *, List *, List *, List *, PlanState *,
										 ExprContext *, ExprContext *, MemoryContext, TupleDesc, TwoHash *,
										 TwoFold *, const SiftTwoCoverage *, int32 *, void **, SiftErrBuf *);
extern void sift_agg_proj_am_explain(Relation, ExplainState *, int);
extern bool sift_agg_vet_fetch_tid(IndexFetchTableData *, Snapshot, TupleTableSlot *, uint64);
extern void sift_agg_source_enter(Relation, bool, Snapshot);
extern bool agg_query_has_rls(PlannerInfo *);
extern bool agg_rel_security_ok(PlannerInfo *, RelOptInfo *);
extern bool sift_query_touches_sift(PlannerInfo *);
#define F2C_BOOL_TRAMP(rel, call) do { bool _ok = false; SIFT_RS_CALL((rel), (call)); return _ok; } while (0)
#define F2C_PTR_TRAMP(ty, rel, call) do { ty _r = NULL; SIFT_RS_CALL((rel), (call)); return _r; } while (0)
#define F2C_UNRUN_TRAMP(rel, call) do { UnRun run; SIFT_RS_CALL((rel), (call)); } while (0)

SiftStatus sift_pg_f2exec_agg_json_array_length_raise(void *p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_json_array_length_raise((const char *) p_0, w_1, (MemoryContext) p_1)); }
SiftStatus sift_pg_f2exec_agg_recfn_open(void *p_0, void *p_1, void *p_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_recfn_open((SiftAggRecFn *) p_0, (Datum) u_0, (MemoryContext) p_1, (ErrorData **) p_2)); }
SiftStatus sift_pg_f2exec_agg_recfn_next(void *p_0, void *p_1, void *p_2, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_agg_recfn_next((SiftAggRecFn *) p_0, (MemoryContext) p_1, (SiftVec *) p_2, SIFT_VEC_LEN))); }
SiftStatus
sift_pg_f2exec_agg_late_keep(void **p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_late_keep(
							  ((UnRun *) (*p_0))->probe, ((UnRun *) (*p_0))->eev, ((UnRun *) (*p_0))->st[0].rec,
							  ((UnRun *) (*p_0))->econtext, ((UnRun *) (*p_0))->ccx, (SiftVec *) p_1, w_1,
							  (ErrorData ***) p_2)));
}
SiftStatus
sift_pg_f2exec_un_emit_late_row(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint32 w_1, int32 s_1,
								int32 s_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(s_2 == -2
					  ? sift_un_emit_late_row(&((UnRun *) p_0)->em, (const SiftVec *) p_1, (const SiftVec *) p_2,
											  w_1, (ErrorData *const *) p_3, (ErrorData *) p_4, (SiftUnFnAt) s_1)
					  : sift_un_emit_late_row_stage(&((UnRun *) p_0)->em, (const SiftVec *) p_1,
													(const SiftVec *) p_2, w_1, (ErrorData *const *) p_3,
													(ErrorData *) p_4, (SiftUnFnAt) s_1, s_2));
}
SiftStatus
sift_pg_f2exec_agg_recfn_values(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_agg_recfn_values((SiftAggRecFn *) p_0, NULL, (MemoryContext) p_1, (SiftVec *) p_2, w_1,
										(ErrorData **) p_3));
}
SiftStatus
sift_pg_f2exec_agg_row_test_one(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint32 w_1,
								uint32 w_2, int32 s_1, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_agg_row_test_one((SiftAggRowTests *) p_0, s_1, (const SiftVec *) p_1, w_1,
											   (const SiftVec *) p_2, (const SiftVec *) p_3, w_2,
											   (ErrorData *const *) p_4, (*b_0) ? (ErrorData **) p_5 : NULL)));
}
SiftStatus sift_pg_f2exec_key_value(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(key_value(TEXTOID, -1, (Datum) u_0, (SiftColValue *) p_0)); }
SiftStatus
sift_pg_f2exec_agg_elem_leaf_pred(void *p_0, void *p_1, void *p_2, void *p_3, int32 *s_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_elem_leaf_pred((const SiftAggXElem *) p_0, (const OpExpr *) p_1,
														   (SiftColPred *) p_2, (SiftColValue *) p_3)));
}
SiftStatus
sift_pg_f2exec_agg_star_elem_pushes(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, int32 *s_1,
									bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((*s_1) =
					  (p_1 && !((const SiftAggExt *) (*p_0))->elem.left)
						  ? sift_agg_star_elem_pushes((SiftAggStarRun *) p_1, (int *) p_2,
													  (const SiftStarDim **) p_3, (int *) p_4, (SiftStarPush *) p_5)
						  : 0,
				  (void) ((*p_0) = (void *) sift_agg_ext_required_elems((const SiftAggExt *) (*p_0), 0, b_0)));
}
SiftStatus
sift_pg_f2exec_par_unnest_new(void **p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, int32 s_2, int32 s_3,
							  bool b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*p_0) = sift_par_unnest_new((MemoryContext) (*p_0), (const SiftParWordShape *) p_1,
													   (const SiftAggPipe *) p_2, b_0, s_1, s_2, s_3, w_1)));
}
SiftStatus sift_pg_f2exec_agg_gsink_new(void **p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_gsink_new((MemoryContext) (*p_0), &((const SiftParWordShape *) p_1)->gs, s_1, (Size) u_0))); }
SiftStatus sift_pg_f2exec_par_arenas_create(void **p_0, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_par_arenas_create((MemoryContext) (*p_0), s_1, 64u << 10, (Size) u_0, 1u << 20))); }
SiftStatus
sift_pg_f2exec_agg_gsink_full(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		(*b_0) = (*b_0) && !sift_agg_gsink_full((SiftAggGSink *) p_0),
		(*b_0) ? sift_agg_gsink_drain((SiftAggGSink *) p_0, (void (*)(void *, const SiftParGroupRow *)) p_1, p_2)
			   : (void) 0);
}
SiftStatus
sift_pg_f2exec_f2_scan_set_scope_router(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint64 u_0,
										SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_f2_scan_set_scope_router((IndexScanDesc) p_0, (const struct SiftScopeRouter *) p_1),
				  p_2 ? sift_f2_par_plan_build((IndexScanDesc) p_0, (SiftParPlan *) p_2)
					  : sift_f2_par_plan_stream((IndexScanDesc) p_0, (Size) u_0, (SiftPlanEmit) p_3, p_4));
}
SiftStatus sift_pg_f2exec_exec_eval_expr(void *p_0, void *p_1, uint64 *u_0, uint32 *w_0, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(EState *es = (EState *) p_0;
	const Param *p = (const Param *) p_1;
	(*b_0) = false;
				  if (es && p->paramkind == PARAM_EXTERN && es->es_param_list_info)(*w_0) = p->paramtype,
				  (*u_0) = (uint64) ExecEvalExpr(ExecInitExpr((Expr *) p, NULL), GetPerTupleExprContext(es), b_1),
				  (*b_0) = true;
				  else if (es && p->paramkind == PARAM_EXEC && es->es_param_exec_vals && es->es_plannedstmt &&
						   p->paramid >= 0 && p->paramid < list_length(es->es_plannedstmt->paramExecTypes))
						  es->es_param_exec_vals[p->paramid]
							  .execPlan
					  ? ExecSetParamPlan(es->es_param_exec_vals[p->paramid].execPlan, GetPerTupleExprContext(es))
					  : (void) 0,
				  (*w_0) = p->paramtype, (*u_0) = (uint64) es->es_param_exec_vals[p->paramid].value,
				  (*b_1) = es->es_param_exec_vals[p->paramid].isnull, (*b_0) = true;
				  );
}
SiftStatus sift_pg_f2exec_agg_json_exception_raise(void *p_0, void *p_1, uint32 w_1, uint32 w_2, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_json_exception_raise((Oid) w_1, b_0, (const char *) p_0, w_2, (MemoryContext) p_1)); }
SiftStatus sift_pg_f2exec_agg_json_float_int(int64 *i_0, uint32 w_1, int32 *s_1, double f_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		d = 0;
		(*s_1) = (int) sift_agg_json_float_int((Oid) w_1, f_0, &d), ((*s_1) == SAGG_JX_VALUE) ? (void) ((*i_0) = sift_agg_json_int((Oid) w_1, d)) : (void) 0;
	);
}
SiftStatus sift_pg_f2exec_agg_json_float_int_203_3(uint32 w_1, int32 *s_1, double f_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		d = 0;
		(*s_1) = (int) sift_agg_json_float_int((Oid) w_1, f_0, &d), (void) 0;
	);
}
SiftStatus sift_pg_f2exec_agg_json_exception_read(void *p_0, void *p_1, void **p_2, int64 *i_0, uint32 w_1, uint32 w_2, uint32 *w_3, int32 *s_1, int32 s_2, bool b_0, double *f_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggJsonValue val = {0};

		if (((*s_1) = (int) sift_agg_json_exception_read((Oid) w_1, b_0, (const char *) p_0, w_2, (MemoryContext) p_1, &val)) == SAGG_JX_VALUE)
			s_2 == SAGG_C_F64 ? (void) ((*f_0) = sift_agg_json_float((Oid) w_1, val.value)) : s_2 == SAGG_C_TEXT ? ((*p_2) = (void *) val.text, (void) ((*w_3) = val.tlen)) : (void) ((*i_0) = sift_agg_json_int((Oid) w_1, val.value));
	);
}
SiftStatus
sift_pg_f2exec_agg_member_path(void **p_0, void **p_1, int32 *s_0, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((*b_0) ? ({
		void *result_p0 = ((const UnRun *) (*p_0))->econtext ? ((const UnRun *) (*p_0))->econtext->ecxt_estate
						  : (((const UnRun *) (*p_0))->spec->exec && ((const UnRun *) (*p_0))->spec->exec->ps)
							  ? ((const UnRun *) (*p_0))->spec->exec->ps->state
							  : NULL;
		(*b_0) = 0;
		(*p_0) = result_p0;
		(*p_1) = 0;
		(*s_0) = 0;
		(void) 0;
	})
						 : ({
							   void *result_p0 = sift_agg_member_path((const SiftAggSpec *) (*p_0), (*s_0));
							   void *result_p1 =
								   (void *) sift_agg_member_numeric_match((const SiftAggSpec *) (*p_0), (*s_0));
							   (*b_0) = 0;
							   (*p_0) = result_p0;
							   (*p_1) = result_p1;
							   (*s_0) = 0;
							   (void) 0;
						   }));
}
SiftStatus
sift_pg_f2exec_list_nth(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, uint32 *w_0,
						uint32 *w_1, uint32 *w_2, uint32 *w_3, int32 *s_0, bool *b_0, bool *b_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const PlannedStmt *stmt = ((const SiftAggState *) *p_0)->css.ss.ps.state->es_plannedstmt;
		const Plan *plan = *s_0 >= 1 && *s_0 <= list_length(stmt->subplans)
			? list_nth(stmt->subplans, *s_0 - 1) : NULL;
		*s_0 = 0;
		*b_0 = plan != NULL;
		*b_1 = plan && plan->initPlan == NIL && bms_is_empty(plan->extParam) && !plan->parallel_aware;
		*p_0 = plan ? plan->targetlist : NIL;
		*p_1 = plan ? plan->qual : NIL;
		*p_2 = *p_3 = *p_4 = *p_5 = NIL;
		*w_0 = plan ? nodeTag(plan) : 0;
		*w_1 = *w_2 = InvalidOid;
		*w_3 = 0;
		if (plan && (IsA(plan, SeqScan) || IsA(plan, IndexScan) || IsA(plan, IndexOnlyScan)))
			*w_1 = rt_fetch(((const Scan *) plan)->scanrelid, stmt->rtable)->relid;
		if (plan && IsA(plan, IndexScan))
		{
			const IndexScan *scan = (const IndexScan *) plan;
			*p_2 = scan->indexqual;
			*p_3 = scan->indexqualorig;
			*p_4 = scan->indexorderby;
			*p_5 = scan->indexorderbyops;
			*w_2 = scan->indexid;
			*w_3 = scan->indexorderdir;
		}
		else if (plan && IsA(plan, IndexOnlyScan))
		{
			const IndexOnlyScan *scan = (const IndexOnlyScan *) plan;
			*p_2 = scan->indexqual;
			*p_3 = scan->recheckqual;
			*p_4 = scan->indexorderby;
			*w_2 = scan->indexid;
			*w_3 = scan->indexorderdir;
		}
	);
}
SiftStatus sift_pg_f2exec_strcmp(void **p_0, void **p_1, void **p_2, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		PlanState  *n = (PlanState *) (*p_0);
		List	   *sub_tl = NIL;
		if (IsA(n, SubqueryScanState))
		{
			if (n->qual)
			{
				*b_0 = false;
				goto done;
			}
			sub_tl = n->plan->targetlist, n = ((SubqueryScanState *) n)->subplan;
		}
		if (!IsA(n, CustomScanState) || n->qual || n->chgParam || strcmp(((CustomScanState *) n)->methods->CustomName, "Sift Aggregate") != 0)
		{
			*b_0 = false;
			goto done;
		}
		({
			void *result_p0 = n;
			void *result_p1 = sub_tl;
			void *result_p2 = n->plan->targetlist;
			bool result_b0 = true;
			bool result_b1 = ((SiftAggState *) n)->nsources == 1 && ((SiftAggState *) n)->sources[0].ops->jsonb &&
							 ((SiftAggState *) n)->sources[0].ops->jsonb->unnest_run == sift_agg_unnest_run;
			(*b_0) = result_b0;
			(*b_1) = result_b1;
			(*p_0) = result_p0;
			(*p_1) = result_p1;
			(*p_2) = result_p2;
			(void) 0;
		});
		done: ;
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus
sift_pg_f2exec_css(void **p_0, void **p_1, int32 *s_0, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(({
		void *result_p0 = ((const SiftAggState *) (*p_0))->css.ss.ps.state->es_snapshot;
		void *result_p1 = ((const SiftAggState *) (*p_0))->css.ss.ps.state->es_query_cxt;
		int32 result_s0 = ((const SiftAggState *) (*p_0))->nsources > 0
							  ? ((const SiftAggState *) (*p_0))->sources[0].ops->zone->in_keys_max
							  : 0;
		bool result_b0 = ((const SiftAggState *) (*p_0))->arm.started;
		(*b_0) = result_b0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*s_0) = result_s0;
		(void) 0;
	}));
}
SiftStatus sift_pg_f2exec_agg_unique_column(uint32 w_1, uint32 w_2, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_unique_column((Oid) w_1, (AttrNumber) s_1, (Oid) w_2))); }
SiftStatus sift_pg_f2exec_two_fold_direct_inputs(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_two_fold_direct_inputs((List *) (*p_0), s_1))); }
SiftStatus
sift_pg_f2exec_two_fold_new(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*p_0) = sift_two_fold_new((const SiftAggSpec *) (*p_0), (List *) p_1,
													 (ExprContext *) p_2, (MemoryContext) p_3, (TupleDesc) p_4)));
}
SiftStatus sift_pg_f2exec_agg_genkeys_new(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_genkeys_new((MemoryContext) (*p_0), (const SiftAggSpec *) p_1, true))); }
SiftStatus sift_pg_f2exec_agg_genkeys_intern(void *p_0, int64 *i_0, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = sift_agg_genkeys_intern((SiftAggGenKeys *) p_0, s_1, (Datum) u_0))); }
SiftStatus
sift_pg_f2exec_batch_iter_init(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint64 u_0, bool *b_0,
							   SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*b_0) = (sift_batch_iter_init((SiftBatchIter *) p_3, (const SiftBatchSel *) p_1),
									sift_agg_genkeys_slice((SiftAggGenKeys *) (*p_0), (const SiftBatchSel *) p_1,
														   (SiftVec *const *) p_2, u_0, (SiftBatchIter *) p_3,
														   (SiftBatchSel *) p_4) &&
										((SiftBatchSel *) p_4)->n_active == ((const SiftBatchSel *) p_1)->n_active),
						  (*p_0) = (*b_0) ? (void *) sift_agg_genkeys_apply((SiftAggGenKeys *) (*p_0),
																			(const SiftBatchSel *) p_1,
																			(SiftVec *const *) p_2, true)
										  : NULL));
}
SiftStatus
sift_pg_f2exec_agg_star_open(void *p_0, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		(*b_0) =
			sift_agg_star_open(((SiftAggState *) p_0)->star, 0, ((SiftAggState *) p_0)->nsources) == SSO_SCAN &&
			sift_agg_star_one_pass(((SiftAggState *) p_0)->star),
		(*b_0) ? sift_agg_scope_route_bind_star(((SiftAggState *) p_0)->spec, ((SiftAggState *) p_0)->sources,
												((SiftAggState *) p_0)->nsources, ((SiftAggState *) p_0)->star,
												((SiftAggState *) p_0)->css.ss.ps.state->es_snapshot,
												((SiftAggState *) p_0)->css.ss.ps.state->es_query_cxt)
			   : (void) 0);
}
SiftStatus sift_pg_f2exec_pg_capture_error(void *p_0, void **p_1, void *p_2, uint32 w_0, int32 s_0, SiftErrBuf *err) {
	volatile SiftStatus vst = SIFT_STATUS_OK;
			*(ErrorData **) (*p_1) = NULL;
			SIFT_PG_TRY_QUIET();
			{
				SIFT_RS_CALL(NULL, ((SiftStatus (*) (UnRun *, int, uint32, SiftErrBuf *)) p_2)((UnRun *) p_0, s_0, w_0, &_sift_eb));
			}
			SIFT_PG_CATCH_QUIET();
			{
				if (ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_DATA_EXCEPTION)
					*(ErrorData **) (*p_1) = CopyErrorData(), FlushErrorState();
				else
					vst = sift_pg_capture_error(err);
			}
			SIFT_PG_END_TRY_QUIET();
			return vst;
}
extern SiftStatus sift_f2agg_projection_qual(CustomScanState *, TupleTableSlot *, bool *, SiftErrBuf *);
SiftStatus
sift_f2agg_projection_qual(CustomScanState *node, TupleTableSlot *vet, bool *kept, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		TupleTableSlot *slot = node->ss.ss_ScanTupleSlot;
		ExprContext *ctx = node->ss.ps.ps_ExprContext;

		ctx->ecxt_scantuple = slot->tts_ops == vet->tts_ops ? vet : ExecCopySlot(slot, vet);
		*kept = ExecQual(node->ss.ps.qual, ctx);
		ResetExprContext(ctx);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_f2agg_unnest_qual(UnRun *, uint64, bool *, bool *, SiftErrBuf *);
SiftStatus
sift_f2agg_unnest_qual(UnRun *run, uint64 tid, bool *found, bool *kept, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		*found = sift_agg_vet_fetch(&run->vet, tid);
		if (run->econtext)
		{
			run->econtext->ecxt_scantuple = ExecCopySlot(run->hrow, run->vet.slot);
			run->hrow->tts_tid = run->vet.slot->tts_tid;
			ResetExprContext(run->econtext);
		}
		*kept = !run->hqual || ExecQual(run->hqual, run->econtext);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftVec
two_preagg_scratch_vec(SiftVecType t)
{
	return (SiftVec){.data = MemoryContextAllocAligned(
						 CurrentMemoryContext,
						 SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
					 .valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),
					 .dense = true,
					 .type = t};
}
bool
sift_agg_unnest_two_level(const SiftAggSpec *os, SiftAggGroup *og, const SiftTwoCellsPlan *pl,
						  const SiftAggSpec *is, SiftAggGroup *ig, Relation h, Relation idx, ScanKey k, int nk,
						  Snapshot sn, const struct SiftScopeRouter *rt, SiftAggScanStats *st,
						  struct SiftAggStarRun *star, bool *uf)
{
	F2C_BOOL_TRAMP(NULL, sift_rs_agg_unnest_two_level(os, og, pl, is, ig, h, idx, k, nk, sn, rt, st, star, uf, &_ok,
													  &_sift_eb));
}
bool
sift_agg_unnest_two_level_multi(SiftTwoSharedArm *a, int n, Relation h, Relation idx, ScanKey k, int nk,
								Snapshot sn, const struct SiftScopeRouter *rt)
{
	F2C_BOOL_TRAMP(NULL, sift_rs_agg_unnest_two_level_multi(a, n, h, idx, k, nk, sn, rt, &_ok, &_sift_eb));
}
bool sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *sp, int n, double ss, double dp) { F2C_BOOL_TRAMP(NULL, sift_rs_cohort_worth_stored(sp, n, ss, dp, &_ok, &_sift_eb)); }
bool
sift_agg_spec_range_days(PlannerInfo *rt, RelOptInfo *rl, Relation h, Relation idx, const SiftAggSpec *sp,
						 double *fd, double *wd, double *sd)
{
	F2C_BOOL_TRAMP(NULL, sift_rs_agg_spec_range_days(rt, rl, h, idx, sp, fd, wd, sd, &_ok, &_sift_eb));
}
bool sift_derived_list_granule_current(SiftDerivedListBindCtx *l, SiftDerivedListPart *lk, const SiftF2GranOffer *o, const SiftDerivedRecord *r) { F2C_BOOL_TRAMP(NULL, sift_rs_derived_list_granule_current(l, lk, o, r, &_ok, &_sift_eb)); }
bool two_preagg_try_granule(void *a, const SiftF2GranOffer *o) { F2C_BOOL_TRAMP(NULL, sift_rs_two_preagg_try_granule(a, o, &_ok, &_sift_eb)); }
bool two_preagg_spine_init(TwoPreaggCtx *c) { F2C_BOOL_TRAMP(NULL, sift_rs_two_preagg_spine_init(c, &_ok, &_sift_eb)); }
bool sift_f2pg_two_shared_try_whole_cb(void *a, const SiftF2GranOffer *o) { F2C_BOOL_TRAMP(NULL, sift_rs_two_shared_try_whole_cb(a, o, &_ok, &_sift_eb)); }
bool sift_f2pg_two_shared_try_gran_cb(void *a, const SiftF2GranOffer *o) { F2C_BOOL_TRAMP(NULL, sift_rs_two_shared_try_gran_cb(a, o, &_ok, &_sift_eb)); }
void sift_derived_list_close_validations(List *v) { SIFT_RS_CALL(NULL, sift_rs_derived_list_close_validations(v, &_sift_eb)); }
void two_preagg_batch_flush(void *a) { SIFT_RS_CALL(NULL, sift_rs_two_preagg_batch_flush(a, &_sift_eb)); }
void two_preagg_open_stored(TwoPreaggCtx *c) { SIFT_RS_CALL(NULL, sift_rs_two_preagg_open_stored(c, &_sift_eb)); }
void two_preagg_close_stored(TwoPreaggCtx *c) { SIFT_RS_CALL(NULL, sift_rs_two_preagg_close_stored(c, &_sift_eb)); }
void two_preagg_spine_close(TwoPreaggCtx *c) { SIFT_RS_CALL(NULL, sift_rs_two_preagg_spine_close(c, &_sift_eb)); }
void two_preagg_const_keys(TwoPreaggCtx *c) { SIFT_RS_CALL(NULL, sift_rs_two_preagg_const_keys(c, &_sift_eb)); }
void two_preagg_alloc_key_vec(TwoPreaggCtx *c, int i, Oid t) { SIFT_RS_CALL(NULL, sift_rs_two_preagg_alloc_key_vec(c, i, t, &_sift_eb)); }
void sift_f2pg_two_solo_probe_cb(void *a, const SiftF2GranOffer *o) { SIFT_RS_CALL(NULL, sift_rs_two_solo_probe_cb(a, o, &_sift_eb)); }
void sift_f2pg_two_shared_probe_cb(void *a, const SiftF2GranOffer *o) { SIFT_RS_CALL(NULL, sift_rs_two_shared_probe_cb(a, o, &_sift_eb)); }
void sift_f2pg_two_shared_flush_all_cb(void *a) { SIFT_RS_CALL(NULL, sift_rs_two_shared_flush_all_cb(a, &_sift_eb)); }
SiftDerivedListPart *
sift_derived_list_bind_part(SiftDerivedListBindCtx *l, const SiftF2GranOffer *o, Relation s, const SiftPart *p,
							const SiftPreaggStored *st, const SiftDerivedRecord *r)
{
	F2C_PTR_TRAMP(SiftDerivedListPart *, NULL, sift_rs_derived_list_bind_part(l, o, s, p, st, r, &_r, &_sift_eb));
}
void
sift_agg_unnest_run(const SiftAggSpec *sp, SiftAggGroup *g, Relation h, Relation i, ScanKey k, int nk, Snapshot sn,
					const struct SiftScopeRouter *rt, SiftAggScanStats *st, SiftAggStarRun *star)
{
	F2C_UNRUN_TRAMP(i, sift_rs_agg_unnest_run(&run, sp, g, h, i, k, nk, sn, rt, st, star, &_sift_eb));
}
void sift_agg_unnest_run_arms(SiftAggFuseCohort *c, const SiftAggScanArm *a, Relation h, Relation i, Snapshot s, bool *al) { SIFT_RS_CALL(i, sift_rs_agg_unnest_run_arms(c, a, h, i, s, al, &_sift_eb)); }
void
sift_f2_unnest_open(UnRun *u, const SiftAggSpec *sp, SiftAggGroup *g, Relation h, Relation i, ScanKey k, int nk,
					Snapshot sn, SiftAggScanStats *st, SiftAggStarRun *star)
{
	SIFT_RS_CALL(i, sift_rs_unnest_open_run(u, sp, g, NULL, h, i, k, nk, sn, st, star, &_sift_eb));
}
void sift_f2_unnest_batch(UnRun *u, const SiftF2ExtBatch *b) { SIFT_RS_CALL(NULL, sift_rs_unnest_batch(u, b, &_sift_eb)); }
void
sift_f2_unnest_scope_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *k, SiftVec *const *a)
{
	sift_agg_scope_fold(((UnRun *) arg)->spec->scope_weights, ((UnRun *) arg)->em.out[((UnRun *) arg)->scope_col],
						((UnRun *) arg)->pipe->group, bs, k, a);
}
bool sift_two_stream_specs(const SiftAggSpec *const *s, int n) { F2C_BOOL_TRAMP(NULL, sift_rs_two_stream_specs(s, n, &_ok, &_sift_eb)); }
bool sift_two_stream_can_add(List *a, List *ia, PlanState *c, int cid, MemoryContext cx) { F2C_BOOL_TRAMP(NULL, sift_rs_two_stream_can_add(a, ia, c, cid, cx, &_ok, &_sift_eb)); }
TwoFold *
sift_two_stream_cov(const SiftAggSpec *sp, List *in, List *a, List *ia, List *d, PlanState *sn, ExprContext *fc,
					ExprContext *hc, MemoryContext cx, TupleDesc td, TwoHash *sh, TwoFold *ef,
					const SiftTwoCoverage *cov, int *st)
{
	F2C_PTR_TRAMP(
		TwoFold *, NULL,
		sift_rs_two_stream_cov(sp, in, a, ia, d, sn, fc, hc, cx, td, sh, ef, cov, st, (void **) &_r, &_sift_eb));
}
TwoFold *
sift_two_stream(const SiftAggSpec *sp, List *in, List *a, List *ia, List *d, PlanState *sn, ExprContext *fc,
				ExprContext *hc, MemoryContext cx, TupleDesc td, TwoHash *sh, int *st)
{
	return sift_two_stream_cov(sp, in, a, ia, d, sn, fc, hc, cx, td, sh, NULL, NULL, st);
}
