/*
 * host_pg/f2_agg_pg_custom_scan.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf
 * dispatcher, CustomScan/ParOps tables, and external C trampolines for
 * ProjSort, Scope, TwoPreagg, Unnest, UnnestTwo, and ProjMerge.
 */
/* check-memory: allow-allocs leaf primitives follow caller MemoryContext */
#include "host_pg/f2_agg_pg.h"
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
#include "col/f2/agg/scope/run.h"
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
typedef struct F2sVarFind
{
	int			ninputs, max_dim;
	SiftScopeDerivedInput inputs[32];
	bool		bad;
} F2sVarFind;
typedef struct ProjSortState
{
	CustomScanState css;
	uint64		body[32];
} ProjSortState;
typedef struct CExprMutCtx
{
	int			mode, param;
	Index		rti;
	bool		ok, unsup;
	List	   *plans;
	const SiftAggExt *ax, *bx;
	bool		(*sc_cb) (void *, const SiftAggCol *, const SiftAggCol *);
	void	   *arg;
} CExprMutCtx;
typedef struct ULateCtx
{
	UnRun	   *u;
	ErrorData *const *read;
} ULateCtx;
typedef struct UGateRun
{
	SiftStatus	(*fn) (void *, SiftErrBuf *);
	void	   *arg;
} UGateRun;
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
extern SiftStatus sift_rs_agg_unnest_two_level(const SiftAggSpec *, SiftAggGroup *, const SiftTwoCellsPlan *, const SiftAggSpec *, SiftAggGroup *, Relation, Relation, ScanKey, int, Snapshot, const struct SiftScopeRouter *, SiftAggScanStats *, struct SiftAggStarRun *, bool *, bool *, SiftErrBuf *);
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
extern SiftStatus sift_rs_two_stream_cov(const SiftAggSpec *, List *, List *, List *, List *, PlanState *, ExprContext *, ExprContext *, MemoryContext, TupleDesc, TwoHash *, TwoFold *, const SiftTwoCoverage *, int32 *, void **, SiftErrBuf *);
extern void sift_agg_proj_am_explain(Relation, ExplainState *, int);
extern bool sift_agg_vet_fetch_tid(IndexFetchTableData *, Snapshot, TupleTableSlot *, uint64);
extern void sift_agg_source_enter(Relation, bool, Snapshot);
extern bool agg_query_has_rls(PlannerInfo *);
extern bool agg_rel_security_ok(PlannerInfo *, RelOptInfo *);
extern bool sift_query_touches_sift(PlannerInfo *);
#define F2C_PROJ_MAX_COLS 32
#define F2C_BOOL_TRAMP(rel, call) do { bool _ok = false; SIFT_RS_CALL((rel), (call)); return _ok; } while (0)
#define F2C_PTR_TRAMP(ty, rel, call) do { ty _r = NULL; SIFT_RS_CALL((rel), (call)); return _r; } while (0)
#define F2C_UNRUN_TRAMP(rel, call) do { UnRun run; SIFT_RS_CALL((rel), (call)); } while (0)
static set_rel_pathlist_hook_type prev_pathlist_hook;
extern const CustomScanMethods sift_agg_proj_sort_plan_methods;
extern const CustomPathMethods sift_agg_proj_sort_path_methods;
static Plan *
ps_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans pg_attribute_unused())
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *ints = linitial(best->custom_private);
	Oid			ixoid = (Oid) list_nth_int(ints, 1), doid = (Oid) llast_int(ints);
	cs->scan.plan.targetlist = tlist, cs->scan.plan.qual = extract_actual_clauses(clauses, false), cs->scan.scanrelid = rel->relid, cs->flags = best->flags, cs->custom_private = best->custom_private, cs->methods = &sift_agg_proj_sort_plan_methods;
	OidIsValid(ixoid) ? (void) (root->glob->relationOids = lappend_oid(root->glob->relationOids, ixoid)) : (void) 0;
	OidIsValid(doid) ? (void) (root->glob->relationOids = lappend_oid(root->glob->relationOids, doid)) : (void) 0;
	return &cs->scan.plan;
}
Oid sift_agg_proj_sort_derived_oid(const CustomScan *s) { return s->methods == &sift_agg_proj_sort_plan_methods ? (Oid) llast_int(linitial(s->custom_private)) : InvalidOid; }
static void
sort_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	bool		has_proj = false;
	const Oid	am = sift_catalog()->proj_am;
	prev_pathlist_hook ? prev_pathlist_hook(root, rel, rti, rte) : (void) 0;
	foreach_node(IndexOptInfo, ix, OidIsValid(am) ? rel->indexlist : NIL)
		has_proj |= (ix->relam == am && !ix->hypothetical);
	((has_proj || sift_rs_projsort_shape_ok(root, rel, rte)) && sift_query_touches_sift(root)) ? sift_rs_projsort_pathlist(root, rel, rte, has_proj) : (void) 0;
}
static bool leaf_c_recheck(ScanState *s pg_attribute_unused(), TupleTableSlot *t pg_attribute_unused()) { return true; }
static TupleTableSlot *ps_exec_cb(CustomScanState *n) { return ExecScan(&n->ss, sift_rs_projsort_next, leaf_c_recheck); }
static const CustomExecMethods sort_exec_methods = {.CustomName = "Sift Projection Scan", .BeginCustomScan = sift_rs_projsort_begin, .ExecCustomScan = ps_exec_cb, .EndCustomScan = sift_rs_projsort_end, .ReScanCustomScan = sift_rs_projsort_rescan, .ExplainCustomScan = sift_rs_projsort_explain};
SIFT_CSCAN_CREATE_STATE(sort_create_state, ProjSortState, sort_exec_methods, list_nth_int(linitial(cscan->custom_private), 4) ? &TTSOpsVirtual : list_nth_int(linitial(cscan->custom_private), 0) ? sift_f2_slot_ops() : &TTSOpsBufferHeapTuple)
const CustomPathMethods sift_agg_proj_sort_path_methods = {"Sift Projection Scan", ps_plan_path, NULL};
const CustomScanMethods sift_agg_proj_sort_plan_methods = {"Sift Projection Scan", sort_create_state};
void
sift_agg_proj_sort_plan_init(void)
{
	RegisterCustomScanMethods(&sift_agg_proj_sort_plan_methods);
	prev_pathlist_hook = set_rel_pathlist_hook, set_rel_pathlist_hook = sort_pathlist;
}
static const CustomExecMethods scope_exec_methods = {.CustomName = "Sift Scope Summary", .BeginCustomScan = sift_rs_scope_begin, .ExecCustomScan = sift_rs_scope_exec, .EndCustomScan = sift_rs_scope_end, .ReScanCustomScan = sift_rs_scope_rescan, .ExplainCustomScan = sift_rs_scope_explain};
SIFT_CSCAN_CREATE_STATE(scope_create_state, ScopeState, scope_exec_methods, NULL)
const CustomScanMethods sift_agg_scope_plan_methods = {"Sift Scope Summary", scope_create_state};
static struct SiftAggScan *um_begin(const SiftAggSpec *sp, Relation h, Relation idx, ScanKey k, int nk, const struct SiftStoreQuals *q pg_attribute_unused(), Snapshot sn, SiftAggScanStats *st, struct SiftAggStarRun *star, struct SiftAggRows *r pg_attribute_unused(), SiftAggBatchFn e pg_attribute_unused(), void *ea pg_attribute_unused()) { F2C_PTR_TRAMP(struct SiftAggScan *, idx, sift_rs_unnest_morsel_begin(sp, h, idx, k, nk, sn, st, star, (void **) &_r, &_sift_eb)); }
static void um_ps(struct SiftAggScan *s, const struct SiftScopeRouter *r, Size b, SiftPlanEmit e, void *a) { SIFT_RS_CALL(NULL, sift_rs_unnest_morsel_plan(s, r, b, e, a, NULL, true, &_sift_eb)); }
static void um_ms(struct SiftAggScan *s, bool (*lk) (void *, uint64), void *a) { SIFT_RS_CALL(NULL, sift_rs_unnest_morsel_start(s, lk, a, NULL, 0, true, &_sift_eb)); }
static void um_pl(struct SiftAggScan *s, const struct SiftScopeRouter *r, SiftParPlan *o) { SIFT_RS_CALL(NULL, sift_rs_unnest_morsel_plan(s, r, 0, NULL, NULL, o, false, &_sift_eb)); }
static void um_mb(struct SiftAggScan *s, const uint64 *sd, uint32 n) { SIFT_RS_CALL(NULL, sift_rs_unnest_morsel_start(s, NULL, NULL, sd, n, false, &_sift_eb)); }
static void um_m(struct SiftAggScan *s, SiftAggGroup *g, const SiftParPartHdr *h, uint32 f, uint32 n) { SIFT_RS_CALL(NULL, sift_rs_unnest_morsel_run(s, g, h, f, n, &_sift_eb)); }
static void um_e(struct SiftAggScan *s) { SIFT_RS_CALL(NULL, sift_rs_unnest_morsel_end(s, &_sift_eb)); }
const SiftStoreParOps sift_f2_unnest_par_ops = {.begin = um_begin, .plan_window = sift_f2_plan_window, .plan_stream = um_ps, .morsel_begin_stream = um_ms, .plan = um_pl, .morsel_begin = um_mb, .morsel = um_m, .end = um_e};
static bool
f2s_find_var_walk(Node *n, F2sVarFind *f)
{
	if (!n || f->bad)
		return f->bad;
	if (!IsA(n, Var))
		return expression_tree_walker(n, f2s_find_var_walk, f);
	if (((const Var *) n)->varno != INDEX_VAR || ((const Var *) n)->varattno < 1)
		return false;
	if (((const Var *) n)->varattno - 1 >= 32 || f->ninputs >= 32)
		return (f->bad = true);
	for (int i = 0; i < f->ninputs; i++)
	{
		if (f->inputs[i].dim == ((const Var *) n)->varattno - 1)
			return false;
	}
	f->inputs[f->ninputs++] = (SiftScopeDerivedInput) {.dim = ((const Var *) n)->varattno - 1, .in_type = ((const Var *) n)->vartype, .in_typmod = ((const Var *) n)->vartypmod, .in_collid = ((const Var *) n)->varcollid};
	return (f->max_dim = ((const Var *) n)->varattno - 1 > f->max_dim ? ((const Var *) n)->varattno - 1 : f->max_dim, false);
}
static Node *
leaf_c_expr_mut(Node *n, CExprMutCtx *c)
{
	if (!n)
		return NULL;
	if (c->mode == 0 && IsA(n, Var))
	{
		Var		   *v = copyObject(castNode(Var, n));
		if (v->varno != INDEX_VAR)
			c->rti = c->rti ? c->rti : v->varno, c->ok &= v->varlevelsup == 0 && v->varno == c->rti && v->varno > 0 && !IS_SPECIAL_VARNO(v->varno), v->varno = 1;
		return (v->varnosyn = v->varattnosyn = 0, (Node *) v);
	}
	if (c->mode == 1 && IsA(n, SubPlan))
	{
		SubPlan    *sp = copyObject(castNode(SubPlan, n));
		if (c->param >= 0 || list_length(sp->paramIds) != 1)
			return (c->unsup = true, n);
		c->plans = lappend_int(c->plans, sp->plan_id), c->param = linitial_int(sp->paramIds);
		sp->testexpr = leaf_c_expr_mut(sp->testexpr, c);
		return (c->param = -1, sp->paramIds = list_make1_int(0), sp->plan_id = 0, sp->plan_name = NULL, (Node *) sp);
	}
	if (c->mode == 1 && IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC && ((Param *) n)->paramid == c->param)
	{
		Param	   *p = copyObject(castNode(Param, n));
		return (p->paramid = 0, (Node *) p);
	}
	if ((c->mode == 2 || c->mode == 3) && IsA(n, Var))
	{
		Var		   *v = castNode(Var, n);
		if (c->mode == 2 && (v->varattno <= 0 || v->varattno > c->ax->nrcol))
			return (c->ok = false, n);
		for (int i = 0; c->mode == 2 ? (i < c->bx->nrcol) : (v->varattno > 0 && v->varattno <= c->bx->nrcol && i < v->varattno - 1); i++)
		{
			if (c->mode == 2 ? c->sc_cb(c->arg, &c->ax->rcol[v->varattno - 1], &c->bx->rcol[i]) : sift_agg_col_same(&c->bx->rcol[v->varattno - 1], &c->bx->rcol[i]))
			{
				Var		   *o = copyObject(v);
				return (o->varattno = i + 1, (Node *) o);
			}
		}
		return (c->mode == 2 ? (c->ok = false) : false, n);
	}
	return expression_tree_mutator(n, leaf_c_expr_mut, c);
}
static void leaf_c_raise_read(const void *arg, int col) { sift_error_throw(((const ULateCtx *) arg)->read[col]); }
static Node *
leaf_c_late_je_mut(Node *n, const ULateCtx *lj)
{
	if (!n)
		return NULL;
	if (IsA(n, Var))
	{
		int			sl = lj->u->pipe->rslot[((const Var *) n)->varattno - 1];
		const UnCol *c = (sl >= 0 && sl < lj->u->ncols) ? &lj->u->cols[sl] : NULL;
		const char *pay = NULL;
		uint32		len = 0;
		if (c && c->member && c->length && lj->read[sl])
		{
			bool		isnull = false;
			Datum		doc = slot_getattr(lj->u->vet.slot, c->heap_att, &isnull);
			const Jsonb *jb = isnull ? NULL : DatumGetJsonbP(doc);
			if (jb && sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), c->path, CurrentMemoryContext, &pay, &len))
				return (Node *) makeFuncExpr(F_JSONB_ARRAY_LENGTH, INT4OID, list_make1(makeConst(JSONBOID, -1, InvalidOid, -1, PointerGetDatum(pay), false, false)), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
		}
		return copyObject(n);
	}
	return expression_tree_mutator(n, leaf_c_late_je_mut, (void *) lj);
}
static void
leaf_c_raise_jexpr(const void *arg, SiftAggPipe *p, SiftAggPipeBatch *b)
{
	const ULateCtx *lj = arg;
	foreach_ptr(Expr, je, p->spec->ext->jexpr)
	{
		bool		has = false;
		foreach_node(Var, v, pull_var_clause((Node *) je, PVC_RECURSE_PLACEHOLDERS))
			has |= (p->rslot[v->varattno - 1] >= 0 && p->rslot[v->varattno - 1] < lj->u->ncols && lj->u->cols[p->rslot[v->varattno - 1]].member && lj->u->cols[p->rslot[v->varattno - 1]].length && lj->read[p->rslot[v->varattno - 1]]);
		if (has)
		{
			MemoryContext old = MemoryContextSwitchTo(lj->u->rmt.root_cx);
			Expr	   *rw = (Expr *) leaf_c_late_je_mut((Node *) je, lj);
			MemoryContextSwitchTo(old);
			sift_agg_pipe_eval_expr(p, b, rw);
		}
	}
}
static void leaf_c_gate_tramp(void *arg) { SIFT_RS_CALL(NULL, ((UGateRun *) arg)->fn(((UGateRun *) arg)->arg, &_sift_eb)); }
static double leaf_c_wmd_cb(double lo, double hi, void *c) { return c != (void *) 1 ? sift_rs_two_whole_month_days(lo, hi) : 0.0; }
static void leaf_c_scope_read(void *arg) { SIFT_RS_CALL(((ScopeState *) arg)->rel, sift_rs_scope_run((ScopeState *) arg, ((ScopeState *) arg)->css.ss.ps.state, &_sift_eb)); }
#include "host_pg/f2_typed_leaves.h"
SiftStatus sift_pg_f2exec_limit_or(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, uint64 *u_0, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, int32 *s_0, bool *b_0, bool *b_1, bool *b_2, bool *b_3, bool *b_4, double *f_0, double *f_1, double *f_2, double *f_3, SiftErrBuf *err) { SIFT_LEAF_TRY(({ void * result_p0 = ((PlannerInfo *) (*p_0))->parse->limitCount; void * result_p1 = ((PlannerInfo *) (*p_0))->parse->limitOffset; void * result_p2 = ((PlannerInfo *) (*p_0))->query_pathkeys; void * result_p3 = ((RelOptInfo *) (*p_1))->baserestrictinfo; void * result_p4 = ((RelOptInfo *) (*p_1))->reltarget; void * result_p5 = ((RelOptInfo *) (*p_1))->reltarget->exprs; uint32 result_w0 = ((RangeTblEntry *) (*p_2))->relid; uint32 result_w1 = ((RelOptInfo *) (*p_1))->pages; uint32 result_w2 = (uint32) sift_limit_or(proj_cols, F2C_PROJ_MAX_COLS); uint32 result_w3 = ((RelOptInfo *) (*p_1))->reltablespace; uint32 result_w4 = (uint32) (((PlannerInfo *) (*p_0))->parse->commandType == CMD_SELECT && !((PlannerInfo *) (*p_0))->parse->hasAggs && !((PlannerInfo *) (*p_0))->parse->hasWindowFuncs && !((PlannerInfo *) (*p_0))->parse->hasTargetSRFs && !((PlannerInfo *) (*p_0))->parse->groupClause && !((PlannerInfo *) (*p_0))->parse->distinctClause && !((PlannerInfo *) (*p_0))->parse->setOperations && !agg_query_has_rls((PlannerInfo *) (*p_0)) && !((PlannerInfo *) (*p_0))->parse->rowMarks && IS_SIMPLE_REL((RelOptInfo *) (*p_1)) && bms_equal(((PlannerInfo *) (*p_0))->all_baserels, ((RelOptInfo *) (*p_1))->reloptkind == RELOPT_OTHER_MEMBER_REL ? ((RelOptInfo *) (*p_1))->top_parent_relids : ((RelOptInfo *) (*p_1))->relids) && !((RelOptInfo *) (*p_1))->lateral_relids && ((RangeTblEntry *) (*p_2))->rtekind == RTE_RELATION && ((RangeTblEntry *) (*p_2))->relkind == RELKIND_RELATION && !((RangeTblEntry *) (*p_2))->inh && !((RangeTblEntry *) (*p_2))->tablesample && agg_rel_security_ok((PlannerInfo *) (*p_0), (RelOptInfo *) (*p_1))); int32 result_s0 = (int32) ((RelOptInfo *) (*p_1))->relid; double result_f0 = ((RelOptInfo *) (*p_1))->rows; double result_f1 = ((RelOptInfo *) (*p_1))->tuples; double result_f2 = ((RelOptInfo *) (*p_1))->allvisfrac; double result_f3 = cpu_operator_cost; uint64 result_u0 = (uint64) (uintptr_t) &cpu_tuple_cost; bool result_b0 = ((PlannerInfo *) (*p_0))->query_pathkeys != NIL; bool result_b1 = ((PlannerInfo *) (*p_0))->query_pathkeys == ((PlannerInfo *) (*p_0))->sort_pathkeys; bool result_b2 = ((PlannerInfo *) (*p_0))->parse->limitCount != NULL; bool result_b3 = ((PlannerInfo *) (*p_0))->parse->limitOffset != NULL; bool result_b4 = ((PlannerInfo *) (*p_0))->parse->limitOption == LIMIT_OPTION_COUNT; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*b_3) = result_b3; (*b_4) = result_b4; (*f_0) = result_f0; (*f_1) = result_f1; (*f_2) = result_f2; (*f_3) = result_f3; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*s_0) = result_s0; (*u_0) = result_u0; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (*w_4) = result_w4; (void) 0; })); }
SiftStatus sift_pg_f2exec_pathkey_sortop(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const PathKey *pk = (const PathKey *) (*p_2);
		const EquivalenceClass *ec = pk->pk_eclass;
		const EquivalenceMember *only = NULL;
		foreach_node(EquivalenceMember, em, ec->ec_has_volatile ? NIL : ec->ec_members)
		{
			if (em->em_is_child)
				continue;
			if (only)
			{
				only = NULL;
				break;
			}
			only = em;
		}
		(*b_0) = only != NULL;
		if (only)
		{
			RelOptInfo *rl = (RelOptInfo *) (*p_1);
			({ void * result_p0 = rl->reloptkind == RELOPT_OTHER_MEMBER_REL ? adjust_appendrel_attrs_multilevel((PlannerInfo *) (*p_0), (Node *) only->em_expr, rl, find_base_rel((PlannerInfo *) (*p_0), bms_singleton_member(rl->top_parent_relids))) : (Node *) only->em_expr; uint32 result_w0 = ec->ec_collation; uint32 result_w1 = sift_pathkey_sortop(pk, only->em_datatype); uint32 result_w2 = pk->pk_opfamily; int32 result_s0 = (int32) rl->relid; bool result_b0 = true; bool result_b1 = sift_pathkey_descending(pk); bool result_b2 = pk->pk_nulls_first; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*p_0) = result_p0; (*p_1) = 0; (*p_2) = 0; (*s_0) = result_s0; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2exec_make_node(void *p_0, void *p_1, void *p_2, double f_0, double f_1, double f_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		CustomPath *cp = makeNode(CustomPath);
		cp->path.pathtype = T_CustomScan, cp->path.parent = (RelOptInfo *) p_1, cp->path.pathtarget = ((RelOptInfo *) p_1)->reltarget, cp->path.pathkeys = ((PlannerInfo *) p_0)->query_pathkeys, cp->path.rows = f_0, cp->path.startup_cost = f_1, cp->path.total_cost = f_2, cp->methods = &sift_agg_proj_sort_path_methods, cp->custom_private = (List *) p_2, add_path((RelOptInfo *) p_1, &cp->path);
	);
}
SiftStatus sift_pg_f2exec_scan_key_entry_initialize(void *p_0, uint64 u_0, uint32 w_1, uint32 w_2, uint32 w_3, int32 s_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(ScanKeyEntryInitialize((ScanKey) p_0, s_0, (AttrNumber) s_1, (StrategyNumber) s_2, (Oid) w_1, (Oid) w_2, (RegProcedure) w_3, (Datum) u_0)); }
SiftStatus sift_pg_f2exec_clauselist_selectivity(void *p_0, void *p_1, void *p_2, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*f_0) = clauselist_selectivity((PlannerInfo *) p_0, (List *) p_1, ((RelOptInfo *) p_2)->relid, JOIN_INNER, NULL))); }
SiftStatus sift_pg_f2exec_min(void *p_0, void *p_1, void *p_2, double *f_0, double *f_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*f_0) = Min(index_pages_fetched((*f_0), (BlockNumber) Min((double) ((RelOptInfo *) p_1)->pages, Max(((PlannerInfo *) p_0)->total_table_pages + (double) ((IndexOptInfo *) p_2)->pages, 1.0)), (double) ((IndexOptInfo *) p_2)->pages, (PlannerInfo *) p_0), Max((double) ((RelOptInfo *) p_1)->pages, 1.0)), get_tablespace_page_costs(((RelOptInfo *) p_1)->reltablespace, f_1, NULL)); }
SiftStatus sift_pg_f2exec_contain_volatile_functions(void **p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = !(((const RestrictInfo *) (*p_0))->pseudoconstant || ((const RestrictInfo *) (*p_0))->security_level > 0 || contain_volatile_functions((Node *) ((const RestrictInfo *) (*p_0))->clause)), (void) ((*p_0) = ((const RestrictInfo *) (*p_0))->clause)); }
SiftStatus sift_pg_f2exec_planner_rt_fetch(void **p_0, void **p_1, void **p_2, void **p_3, uint32 *w_0, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) ? ({ void * result_p0 = ((const IndexOptInfo *) (*p_2))->indpred; (*b_0) = 0; (*p_0) = result_p0; (*p_1) = 0; (*p_2) = 0; (*p_3) = 0; (*s_0) = 0; (*w_0) = 0; (void) 0; }) : ({ void * result_p0 = NULL; void * result_p1 = (*p_1); void * result_p2 = ((RelOptInfo *) (*p_1))->reltarget->exprs; void * result_p3 = ((RelOptInfo *) (*p_1))->baserestrictinfo; uint32 result_w0 = planner_rt_fetch(((RelOptInfo *) (*p_1))->relid, (PlannerInfo *) (*p_0))->relid; int32 result_s0 = (int32) ((RelOptInfo *) (*p_1))->relid; (*b_0) = 0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*s_0) = result_s0; (*w_0) = result_w0; (void) 0; }))); }
SiftStatus sift_pg_f2exec_custom_private(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((CustomScan *) ((CustomScanState *) (*p_0))->ss.ps.plan)->custom_private; void * result_p1 = ((CustomScanState *) (*p_0))->ss.ss_ScanTupleSlot; void * result_p2 = ((CustomScanState *) (*p_0))->ss.ps.state->es_snapshot; void * result_p3 = ((CustomScanState *) (*p_0))->ss.ss_currentRelation; void * result_p4 = ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext; void * result_p5 = ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext ? ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext->ecxt_per_tuple_memory : NULL; void * result_p6 = ((CustomScanState *) (*p_0))->ss.ps.state->es_query_cxt; void * result_p7 = ((CustomScanState *) (*p_0))->ss.ps.qual; void * result_p8 = &((ProjSortState *) (*p_0))->body; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (void) 0; }))); }
SiftStatus sift_pg_f2exec_table_beginscan(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_table_beginscan((Relation) (*p_0), (Snapshot) p_1, 0, NULL))); }
SiftStatus sift_pg_f2exec_table_scan_getnextslot(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = table_scan_getnextslot((TableScanDesc) p_0, ForwardScanDirection, (TupleTableSlot *) p_1))); }
SiftStatus sift_pg_f2exec_table_endscan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(table_endscan((TableScanDesc) p_0)); }
SiftStatus sift_pg_f2exec_table_index_fetch_begin(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_table_index_fetch_begin((Relation) (*p_0)))); }
SiftStatus sift_pg_f2exec_table_index_fetch_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(table_index_fetch_end((IndexFetchTableData *) p_0)); }
SiftStatus sift_pg_f2exec_agg_vet_fetch_tid(void *p_0, void *p_1, void *p_2, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_vet_fetch_tid((IndexFetchTableData *) p_0, (Snapshot) p_1, (TupleTableSlot *) p_2, u_0))); }
SiftStatus sift_pg_f2exec_agg_source_enter(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_source_enter((Relation) p_0, b_0, (Snapshot) p_1)); }
SiftStatus sift_pg_f2exec_cscan_rescan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cscan_rescan((CustomScanState *) p_0)); }
SiftStatus sift_pg_f2exec_tuplesort_begin_heap(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = tuplesort_begin_heap((TupleDesc) (*p_0), s_1, (AttrNumber *) p_1, (Oid *) p_2, (Oid *) p_3, (bool *) p_4, s_2 > 0 ? s_2 : work_mem, NULL, TUPLESORT_ALLOWBOUNDED))); }
SiftStatus sift_pg_f2exec_tuplesort_set_bound(void *p_0, int64 i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_set_bound((Tuplesortstate *) p_0, i_0)); }
SiftStatus sift_pg_f2exec_tuplesort_puttupleslot(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_puttupleslot((Tuplesortstate *) p_0, (TupleTableSlot *) p_1)); }
SiftStatus sift_pg_f2exec_tuplesort_performsort(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_performsort((Tuplesortstate *) p_0)); }
SiftStatus sift_pg_f2exec_tuplesort_gettupleslot(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = tuplesort_gettupleslot((Tuplesortstate *) p_0, true, false, (TupleTableSlot *) p_1, NULL))); }
SiftStatus sift_pg_f2exec_tuplesort_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_end((Tuplesortstate *) p_0)); }
SiftStatus sift_pg_f2exec_table_slot_create(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = table_slot_create((Relation) (*p_0), NULL))); }
SiftStatus sift_pg_f2exec_make_single_tuple_table_slot(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = b_0 ? MakeSingleTupleTableSlot((TupleDesc) (*p_0), &TTSOpsMinimalTuple) : MakeSingleTupleTableSlot((TupleDesc) (*p_0), &TTSOpsVirtual))); }
SiftStatus sift_pg_f2exec_exec_drop_single_tuple_table_slot(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecDropSingleTupleTableSlot((TupleTableSlot *) p_0)); }
SiftStatus sift_pg_f2exec_exec_copy_slot(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		(ExecCopySlot(p_0, p_1),
					b_0 ? (void) (((TupleTableSlot *) p_0)->tts_tid = ((TupleTableSlot *) p_1)->tts_tid) : (void) 0);
	);
}
SiftStatus sift_pg_f2exec_tts_ops(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((TupleTableSlot *) p_0)->tts_ops == ((TupleTableSlot *) p_1)->tts_ops)); }
SiftStatus sift_pg_f2exec_exec_qual(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ExecQual((ExprState *) p_0, (ExprContext *) p_1))); }
SiftStatus sift_pg_f2exec_reset_expr_context(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ResetExprContext((ExprContext *) p_0)); }
SiftStatus sift_pg_f2exec_ecxt_scantuple(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((ExprContext *) p_0)->ecxt_scantuple = (TupleTableSlot *) p_1)); }
SiftStatus sift_pg_f2exec_exec_clear_tuple(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecClearTuple((TupleTableSlot *) p_0)); }
SiftStatus sift_pg_f2exec_exec_store_virtual_tuple(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ExecStoreVirtualTuple((TupleTableSlot *) (*p_0)))); }
SiftStatus sift_pg_f2exec_exec_store_all_null_tuple(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ExecStoreAllNullTuple((TupleTableSlot *) (*p_0)))); }
SiftStatus sift_pg_f2exec_buffer_is_valid(int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(BufferIsValid((Buffer) s_1) ? ReleaseBuffer((Buffer) s_1) : (void) 0); }
SiftStatus sift_pg_f2exec_agg_proj_am_explain(void *p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_proj_am_explain((Relation) p_0, (ExplainState *) p_1, s_1)); }
SiftStatus sift_pg_f2exec_explain_property_text(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(ExplainPropertyText((const char *) p_1, (const char *) p_2, (ExplainState *) p_0)); }
SiftStatus sift_pg_f2exec_explain_property_bool(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExplainPropertyBool((const char *) p_1, b_0, (ExplainState *) p_0)); }
SiftStatus sift_pg_f2exec_explain_property_integer(void *p_0, void *p_1, int64 i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExplainPropertyInteger((const char *) p_1, NULL, i_0, (ExplainState *) p_0)); }
SiftStatus sift_pg_f2exec_explain_property_uinteger(void *p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExplainPropertyUInteger((const char *) p_1, NULL, u_0, (ExplainState *) p_0)); }
SiftStatus sift_pg_f2exec_analyze(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((ExplainState *) p_0)->analyze)); }
SiftStatus sift_pg_f2exec_custom_private_200_11(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((CustomScan *) ((CustomScanState *) (*p_0))->ss.ps.plan)->custom_private; void * result_p1 = ((CustomScanState *) (*p_0))->ss.ss_ScanTupleSlot; void * result_p2 = ((CustomScanState *) (*p_0))->ss.ps.state->es_snapshot; void * result_p3 = ((CustomScanState *) (*p_0))->ss.ss_currentRelation; void * result_p4 = ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext; void * result_p5 = ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext ? ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext->ecxt_per_tuple_memory : NULL; void * result_p6 = ((CustomScanState *) (*p_0))->ss.ps.state->es_query_cxt; void * result_p7 = ((CustomScanState *) (*p_0))->ss.ps.qual; void * result_p8 = &((ProjSortState *) (*p_0))->body; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (void) 0; }))); }
SiftStatus sift_pg_f2exec_spec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(({ void * result_p0 = &((ScopeState *) (*p_0))->spec; void * result_p1 = ((ScopeState *) (*p_0))->css.custom_ps; void * result_p2 = ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_exprs; void * result_p3 = ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_scan_tlist; void * result_p4 = ((ScopeState *) (*p_0))->css.ss.ps.ps_ExprContext; void * result_p5 = ((ScopeState *) (*p_0))->css.ss.ps.state ? ((ScopeState *) (*p_0))->css.ss.ps.state->es_snapshot : NULL; void * result_p6 = &((ScopeState *) (*p_0))->css.ss.ps; void * result_p7 = ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_private; void * result_p8 = ((ScopeState *) (*p_0))->css.ss.ss_ScanTupleSlot; void * result_p9 = ((ScopeState *) (*p_0))->css.ss.ps.ps_ProjInfo ? ((ScopeState *) (*p_0))->css.ss.ps.ps_ProjInfo->pi_state.resultslot : ((ScopeState *) (*p_0))->css.ss.ss_ScanTupleSlot; uint64 result_u0 = (uint64) (uintptr_t) &((ScopeState *) (*p_0))->xs; uint64 result_u1 = (uint64) (uintptr_t) ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_plans; int32 result_s0 = list_length(((ScopeState *) (*p_0))->css.custom_ps); int32 result_s1 = list_length(((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_exprs); bool result_b0 = ((ScopeState *) (*p_0))->css.ss.ps.instrument != NULL; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (*p_9) = result_p9; (*s_0) = result_s0; (*s_1) = result_s1; (*u_0) = result_u0; (*u_1) = result_u1; (void) 0; })); }
SiftStatus sift_pg_f2exec_entity(void *p_0, void *p_1, void **p_2, void *p_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftF2Scope *sc = (const SiftF2Scope *) p_0;
		const SiftF2ScopeParts *p = sc ? (const SiftF2ScopeParts *) sc->entity.arg : NULL;
		const void **ptrs = (const void **) p_1;
		int32	   *ints = (int32 *) p_3;
		memset(ptrs, 0, 15 * sizeof(void *)), memset((*p_2), 0, sizeof(SiftScopeShape)), memset(ints, 0, 4 * sizeof(int32));
		if (sc)
			ptrs[0] = &sc->meta, ptrs[1] = &sc->entity, ptrs[2] = sc->entity.arg, ptrs[3] = sc->rel, ptrs[4] = sc->summary, ptrs[5] = sc->heap, ptrs[6] = sc->snap, ptrs[7] = sc->changed, ptrs[8] = sc->patched_leaves, ints[0] = (int32) sc->nchanged, ints[1] = sc->dset_filter_meas, ints[2] = sc->member_leaf, ints[3] = (int32) ((sc->entity.added_cube ? 1U : 0U) | (sc->entity.members_cubes ? 2U : 0U) | (sc->entity.member_cube ? 4U : 0U) | (p && p->any_dirty ? 8U : 0U) | (p && p->need_summary_excl ? 16U : 0U)), p ? (ptrs[9] = p->added, ptrs[10] = p->gone, p->sc ? (*(SiftScopeShape *) (*p_2) = p->sc->shape, (void) (ptrs[11] = p->sc->bin_cut)) : (void) 0, p->added ? (ptrs[12] = &p->added->rows, ptrs[13] = p->added->member, (void) (ptrs[14] = p->added->run_first)) : (void) 0) : (void) 0;
	);
}
SiftStatus sift_pg_f2exec_pg_try(void **p_0, void *p_1, int32 s_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const bool	prev = sift_agg_defer_route_init;
		PlanState  *ps = NULL;
		if (b_0)
			sift_agg_defer_route_init = true;
		PG_TRY();
		{
			ps = ExecInitNode((Plan *) (*p_0), (EState *) p_1, s_1);
		}
		PG_FINALLY();
		{
			sift_agg_defer_route_init = prev;
		}
		PG_END_TRY();
		(*p_0) = ps;
	);
}
SiftStatus sift_pg_f2exec_exec_proc_node(void **p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = ExecProcNode((PlanState *) (*p_0)), (void) ((*b_0) = TupIsNull((TupleTableSlot *) (*p_0)))); }
SiftStatus sift_pg_f2exec_exec_re_scan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecReScan((PlanState *) p_0)); }
SiftStatus sift_pg_f2exec_exec_end_node(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecEndNode((PlanState *) p_0)); }
SiftStatus sift_pg_f2exec_exec_init_expr(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ExecInitExpr((Expr *) (*p_0), (PlanState *) p_1))); }
SiftStatus sift_pg_f2exec_exec_eval_expr_switch_context(void *p_0, void *p_1, void *p_2, uint64 *u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) ExecEvalExprSwitchContext((ExprState *) p_0, p_1 ? (ExprContext *) p_1 : ((PlanState *) p_2)->ps_ExprContext, b_0))); }
SiftStatus sift_pg_f2exec_exec_get_result_type(void **p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = ExecGetResultType((PlanState *) (*p_0)), (void) ((*s_1) = (*p_0) ? ((TupleDesc) (*p_0))->natts : 0)); }
SiftStatus sift_pg_f2exec_slot_getattr(void *p_0, void **p_1, uint64 *u_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) slot_getattr((TupleTableSlot *) p_0, (AttrNumber) s_1, b_0), (void) ((*p_1) = ((TupleTableSlot *) p_0)->tts_tupleDescriptor)); }
SiftStatus sift_pg_f2exec_slot_getallattrs(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(slot_getallattrs((TupleTableSlot *) p_0)); }
SiftStatus sift_pg_f2exec_create_template_tuple_desc(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = CreateTemplateTupleDesc(s_1))); }
SiftStatus sift_pg_f2exec_tuple_desc_init_entry(void *p_0, void *p_1, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(TupleDescInitEntry((TupleDesc) p_0, (AttrNumber) s_1, (const char *) p_1, (Oid) w_1, s_2, 0)); }
SiftStatus sift_pg_f2exec_tuple_desc_init_entry_collation(void *p_0, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(TupleDescInitEntryCollation((TupleDesc) p_0, (AttrNumber) s_1, (Oid) w_1)); }
SiftStatus sift_pg_f2exec_tupdesc_finalize(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tupdesc_finalize((TupleDesc) p_0)); }
SiftStatus sift_pg_f2exec_free_tuple_desc(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(FreeTupleDesc((TupleDesc) p_0)); }
SiftStatus sift_pg_f2exec_create_standalone_expr_context(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = b_0 ? CreateStandaloneExprContext() : CreateExprContext((EState *) (*p_0)))); }
SiftStatus sift_pg_f2exec_free_expr_context(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(FreeExprContext((ExprContext *) p_0, true)); }
SiftStatus sift_pg_f2exec_tuplestore_begin_heap(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = tuplestore_begin_heap(false, false, Max(work_mem / 2, 64)))); }
SiftStatus sift_pg_f2exec_tuplestore_putvalues(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplestore_putvalues((Tuplestorestate *) p_0, (TupleDesc) p_1, (Datum *) p_2, (bool *) p_3)); }
SiftStatus sift_pg_f2exec_tuplestore_gettupleslot(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = tuplestore_gettupleslot((Tuplestorestate *) p_0, true, false, (TupleTableSlot *) p_1))); }
SiftStatus sift_pg_f2exec_tuplestore_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplestore_end((Tuplestorestate *) p_0)); }
SiftStatus sift_pg_f2exec_exec_scan(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ExecScan(&((CustomScanState *) (*p_0))->ss, (ExecScanAccessMtd) p_1, leaf_c_recheck))); }
SiftStatus sift_pg_f2exec_tts_values(void **p_0, void **p_1, void **p_2, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((TupleTableSlot *) (*p_0))->tts_values; void * result_p1 = ((TupleTableSlot *) (*p_0))->tts_isnull; void * result_p2 = ((TupleTableSlot *) (*p_0))->tts_tupleDescriptor; int32 result_s0 = ((TupleTableSlot *) (*p_0))->tts_tupleDescriptor->natts; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*s_0) = result_s0; (void) 0; }))); }
SiftStatus sift_pg_f2exec_agg_scope_parts_kept(void **p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_scope_parts_kept((CustomScan *) (*p_0), (PlanState *) p_1, s_1))); }
SiftStatus sift_pg_f2exec_agg_scope_spec_unpack(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_scope_spec_unpack((List *) (*p_0)))); }
SiftStatus sift_pg_f2exec_agg_scope_expr_grain(void *p_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_agg_scope_expr_grain((const Node *) p_0))); }
SiftStatus sift_pg_f2exec_agg_scope_input_layout(void *p_0, void *p_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_scope_input_layout((const ScopeSpec *) p_0, s_1, s_2, (SiftScopeInputLayout *) p_1)); }
SiftStatus sift_pg_f2exec_agg_spec_unpack(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_spec_unpack((List *) (*p_0), ((EState *) p_1)->es_param_list_info))); }
SiftStatus sift_pg_f2exec_f2_scope_plan_keymap(void **p_0, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_scope_plan_keymap((Relation) (*p_0), (Oid) w_1, s_1))); }
SiftStatus sift_pg_f2exec_keymap_type(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_keymap_type((Oid) w_1))); }
SiftStatus sift_pg_f2exec_keymap_forget(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_keymap_forget((SiftKeyMap *) p_0)); }
SiftStatus sift_pg_f2exec_scope_xs_count(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_xs_count((SiftScopeExecStats *) p_1, leaf_c_scope_read, p_0)); }
SiftStatus sift_pg_f2exec_scope_xs_explain(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scope_xs_explain((const SiftScopeExecStats *) p_0, (ExplainState *) p_1)); }
SiftStatus sift_pg_f2exec_agg_scope_show(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_scope_show((const ScopeShow *) p_0, (PlanState *) p_1, (List *) p_2, (ExplainState *) p_3)); }
SiftStatus sift_pg_f2exec_agg_scope_repair_reason(void **p_0, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) (sift_scope_xs.fallback ? sift_scope_xs.fallback : sift_agg_scope_repair_reason(b_0, b_1, sift_scope_xs.delta.updates > 0)))); }
SiftStatus sift_pg_f2exec_agg_scope_const_lists_equal(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_scope_const_lists_equal((const List *) p_0, (const List *) p_1))); }
SiftStatus sift_pg_f2exec_scope_key_code(void *p_0, int64 *i_0, uint64 u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = sift_scope_key_code((Oid) w_1, (SiftKeyMap *) p_0, (Datum) u_0))); }
SiftStatus sift_pg_f2exec_scope_key_datum(void *p_0, int64 i_0, uint64 *u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_scope_key_datum((Oid) w_1, (SiftKeyMap *) p_0, i_0))); }
SiftStatus sift_pg_f2exec_es_snapshot(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((EState *) p_0)->es_snapshot && ((EState *) p_0)->es_snapshot->curcid > FirstCommandId)); }
SiftStatus sift_pg_f2exec_f2s_find_var_walk(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(memset(p_1, 0, sizeof(F2sVarFind)), (void) f2s_find_var_walk((Node *) p_0, (F2sVarFind *) p_1)); }
SiftStatus sift_pg_f2exec_custom_ps(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((CustomScanState *) p_0)->custom_ps = (List *) p_1)); }
SiftStatus sift_pg_f2exec_members_cubes(void *p_0, void *p_1, void *p_2, void *p_3, int64 i_1, int64 i_2, uint32 w_1, bool b_0, bool b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = b_0, .hi_open = b_1, .lo = i_1, .hi = i_2};
		sc->entity.members_cubes(p, (const int64 *) p_1, w_1, sp, (SiftScopeCubeAcc *) p_2, (bool *) p_3);
	);
}
SiftStatus sift_pg_f2exec_member_cube(void *p_0, void *p_1, int64 i_0, int64 i_1, int64 i_2, bool *b_0, bool b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = (*b_0), .hi_open = b_1, .lo = i_1, .hi = i_2};
		(void) ((*b_0) = sc->entity.member_cube(p, i_0, sp, (SiftScopeCubeAcc *) p_1));
	);
}
SiftStatus sift_pg_f2exec_added_cube(void *p_0, void *p_1, int64 i_0, int64 i_1, int64 i_2, bool *b_0, bool b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = (*b_0), .hi_open = b_1, .lo = i_1, .hi = i_2};
		(void) ((*b_0) = sc->entity.added_cube(p, i_0, sp, (SiftScopeCubeAcc *) p_1));
	);
}
SiftStatus sift_pg_f2exec_part_dirty(void *p_0, int64 i_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		(void) ((*b_0) = sc->entity.part_dirty(p, (uint64) i_0));
	);
}
SiftStatus sift_pg_f2exec_dead_count(void *p_0, void *p_1, uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		(void) ((*w_0) = sc->entity.dead_count(p, w_1, (uint32 *) p_1));
	);
}
SiftStatus sift_pg_f2exec_dead_rows(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		sc->entity.dead_rows(p, w_1, (SiftScopeRows *) p_1, (const SiftScopeDictMap **) p_2);
	);
}
SiftStatus sift_pg_f2exec_f2s_key_runs(void **p_0, int64 i_0, uint32 *w_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) (*p_0);
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		(void) ((*p_0) = sift_f2s_key_runs(p, p->added, i_0, w_0));
	);
}
SiftStatus sift_pg_f2exec_f2s_rowset_member_sink(void *p_0, void *p_1, int64 i_0, int64 i_1, int64 i_2, uint32 w_1, bool b_0, bool b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = b_0, .hi_open = b_1, .lo = i_1, .hi = i_2};
		sift_f2s_rowset_member_sink(w_1 == 0 ? p->gone : p->added, i_0, sp, &(SiftF2sSink) {.shape = ((SiftScopeCubeAcc *) p_1)->shape, .bin_cut = p->sc->bin_cut, .one = (SiftScopeCubeAcc *) p_1});
	);
}
SiftStatus sift_pg_f2exec_slc_read_header(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		(void) ((*b_0) = sift_slc_read_header(&sc->meta.list_cube, (SiftScopeListCubeHdr *) p_1, (SiftScopeListCubeGroup *) p_2));
	);
}
SiftStatus sift_pg_f2exec_slc_read_dict(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		sift_slc_read_dict(&sc->meta.list_cube, (const SiftScopeListCubeHdr *) p_1, (uint32 **) p_2, (char **) p_3);
	);
}
SiftStatus sift_pg_f2exec_slc_read_key(void *p_0, void *p_1, void *p_2, int64 i_0, uint32 *w_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		(void) ((*b_0) = sift_slc_read_key(&sc->meta.list_cube, (const SiftScopeListCubeHdr *) p_1, i_0, (SiftScopeListCubeCell **) p_2, w_0));
	);
}
SiftStatus sift_pg_f2exec_scope_bytes_read(void *p_0, void *p_1, int64 i_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		sift_scope_bytes_read(&sc->meta.list_cube, (uint64) i_0, (uint64) w_1, p_1);
	);
}
SiftStatus sift_pg_f2exec_f2_scope_close(void *p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		sift_f2_scope_close(sc);
	);
}
SiftStatus sift_pg_f2exec_f2_scope_need(void *p_0, void **p_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		(void) (*(SiftScopeNeedMask *) (*p_1) = sift_f2_scope_need(sc));
	);
}
SiftStatus sift_pg_f2exec_f2_scope_rings(void *p_0, int64 i_0, uint32 *w_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		((*b_0) = sift_f2_scope_rings(sc), (void) ((*w_0) = (uint32) ((*b_0) ? sift_f2_scope_ring_of(sc, (int32) i_0) : -1)));
	);
}
SiftStatus sift_pg_f2exec_scope_legs(void *p_1, void *p_2, void *p_3, int64 i_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = (sift_scope_legs((Relation) p_1, (int32) i_0, (SiftScopeLeg *) p_3) == 1 && ((SiftScopeLeg *) p_3)[0].rel == ((const SiftScopeUnionProbe *) p_2)->legs[1].via_rel && ((SiftScopeLeg *) p_3)[0].member == ((const SiftScopeUnionProbe *) p_2)->legs[1].via_member && ((SiftScopeLeg *) p_3)[0].key == ((const SiftScopeUnionProbe *) p_2)->legs[1].via_join && (((const SiftScopeUnionProbe *) p_2)->legs[1].via_pred == NIL || equal(((const SiftScopeUnionProbe *) p_2)->legs[1].via_pred, ((SiftScopeLeg *) p_3)[0].pred))))); }
SiftStatus sift_pg_f2exec_agg_route_keys(void *p_1, void *p_2, void *p_3, int64 i_0, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_agg_route_keys((Oid) w_1, (Datum) i_0, (int64 *) p_1, (int32) (intptr_t) p_2, (int64 **) p_3))); }
SiftStatus sift_pg_f2exec_f2_scope_open_plan(void **p_0, void *p_1, void *p_2, int64 i_0, int64 i_1, int64 i_2, uint32 w_1, bool b_0, bool b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftScopeSpan sp = {.all = b_0, .hi_open = b_1, .lo = i_1, .hi = i_2};
		(void) ((*p_0) = sift_f2_scope_open_plan((Relation) ((void **) p_1)[0], ((const ScopeSpec *) ((void **) p_1)[1])->summary_oid, ((const ScopeSpec *) ((void **) p_1)[1])->summary_gen, ((const ScopeSpec *) ((void **) p_1)[1])->ord, (Snapshot) ((void **) p_1)[3], ((const ScopeSpec *) ((void **) p_1)[1])->excl_col, (const int64 *) p_2, w_1, (SiftKeyMap *) ((void **) p_1)[2], *(SiftMeasMask *) ((void **) p_1)[4], ((const ScopeSpec *) ((void **) p_1)[1])->dim_mask, ((const ScopeSpec *) ((void **) p_1)[1])->map_meas, sp, (i_0 & 1) != 0, ((const ScopeSpec *) ((void **) p_1)[1])->map_each, (i_0 & 2) != 0));
	);
}
SiftStatus sift_pg_f2exec_f2_scope_open_storage(void **p_0, void *p_1, void *p_2, int64 i_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_scope_open_storage((const SiftScopeStorage *) ((void **) p_1)[0], (int32) (i_0 >> 32), (Snapshot) ((void **) p_1)[1], (int32) ((i_0 >> 8) & 0xFFFF), (const int64 *) p_2, w_1, NULL, *(SiftMeasMask *) ((void **) p_1)[2], (uint32) (uintptr_t) ((void **) p_1)[3], NIL, SIFT_SPAN_ALL, (i_0 & 1) != 0, false, (i_0 & 2) != 0))); }
SiftStatus sift_pg_f2exec_f2s_readiness(void *p_0, void *p_1, int64 *i_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = (int64) sift_f2s_readiness((Relation) p_0, (Snapshot) p_1))); }
SiftStatus sift_pg_f2exec_f2s_storage_cfg(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2s_storage_cfg(&(SiftScopeStorage) {.base = (Relation) p_0, .summaries = (Relation) p_1}, (const SiftF2Store *) p_2, s_1, (SiftF2ScopeCfg *) p_3)); }
SiftStatus sift_pg_f2exec_f2s_lists_possible(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2s_lists_possible((const SiftF2Store *) p_0, (const SiftF2ScopeCfg *) p_1))); }
SiftStatus sift_pg_f2exec_f2s_list_value_leaf(void *p_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2s_list_value_leaf((const SiftF2Store *) p_0, s_1))); }
SiftStatus sift_pg_f2exec_f2_scope_excl_ok(void *p_0, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_scope_excl_ok((Relation) p_0, s_1, s_2))); }
SiftStatus sift_pg_f2exec_two_payload_equal(void *p_0, int64 i_0, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_two_payload_equal((const SiftStarDim *) p_0, (uint32) s_1, (uint32) s_2, (uint32) i_0))); }
SiftStatus sift_pg_f2exec_f2s_key_members(void *p_0, void *p_1, int64 *i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2s_key_members(((const SiftF2Scope *) p_0)->heap, ((const SiftF2Scope *) p_0)->rel, ((const SiftF2Scope *) p_0)->summary, ((const SiftF2Scope *) p_0)->ord, ((const SiftF2Scope *) p_0)->snap, NULL, i_0, 1, INT8OID, false, (SiftScopeMembers *) p_1)); }
SiftStatus sift_pg_f2exec_horizon_vacuum_read_begin(void *p_0, void *p_1, void *p_2, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = s_1 == 0 ? (sift_horizon_vacuum_read_begin((Relation) p_0), true) : s_1 == 1 ? sift_scope_storage_open((const SiftScopeStorage *) p_0, s_2, (SiftScopeMeta *) p_1, 0) : s_1 == 2 ? sift_f2s_lists_of((SiftF2ScopeCfg *) p_0, (const SiftF2Store *) p_1, (const SiftScopeMeta *) p_2) : (sift_f2s_dims_of((SiftF2ScopeCfg *) p_0, (const SiftF2Store *) p_1, (const SiftScopeMeta *) p_2), true))); }
SiftStatus sift_pg_f2exec_two_hash_probe(void **p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = s_1 == 0 ? (sift_two_hash_probe((struct TwoHash *) (*p_0), (TupleTableSlot *) p_1), NULL) : sift_two_hash_next((struct TwoHash *) (*p_0)))); }
SiftStatus sift_pg_f2exec_agg_group_update_dist_cells(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(b_0 ? sift_agg_group_update_dist_cells((SiftAggGroup *) p_0, s_1, (const SiftBatchSel *) p_1, (SiftVec **) p_2, (SiftVec **) p_3, false) : sift_agg_group_update_cells((SiftAggGroup *) p_0, (const SiftBatchSel *) p_1, (SiftVec **) p_2, NULL, (const AggAcc *) p_3)); }
SiftStatus sift_pg_f2exec_agg_vec_put_datum(void *p_0, void *p_1, void *p_2, void *p_3, uint64 *u_0, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		bool		nl = false;
		Datum		v;
		((ExprContext *) p_0)->ecxt_outertuple = (TupleTableSlot *) p_1, v = ExecEvalExpr((ExprState *) p_2, (ExprContext *) p_0, &nl), (!nl && p_3) ? sift_agg_vec_put_datum((SiftVec *) p_3, (uint32) w_1, (Oid) s_1, v) : (void) 0, (*u_0) = (uint64) v, (*b_0) = nl;
	);
}
SiftStatus sift_pg_f2exec_make_attrmap(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AttrMap    *mp = make_attrmap(RelationGetDescr((Relation) p_1)->natts);
		Relation	rel = (Relation) (*p_0);
		bool		wr = false;
		for (int i = 0; i < rel->rd_index->indnatts; i++)
			(rel->rd_index->indkey.values[i] > 0 && mp->attnums[rel->rd_index->indkey.values[i] - 1] == 0) ? (void) (mp->attnums[rel->rd_index->indkey.values[i] - 1] = i + 1) : (void) 0;
		(*p_0) = map_variable_attnos((Node *) p_2, 1, 0, mp, InvalidOid, &wr), ChangeVarNodes((Node *) (*p_0), 1, INDEX_VAR, 0), free_attrmap(mp);
	);
}
SiftStatus sift_pg_f2exec_f2s_fresh_snapshot(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = b_0 ? sift_f2s_fresh_snapshot() : (UnregisterSnapshot((Snapshot) (*p_0)), NULL))); }
SiftStatus sift_pg_f2exec_scope_specs(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (sift_scope_specs((Relation) (*p_0)) && s_1 < sift_scope_specs((Relation) (*p_0))->n) ? (void *) sift_scope_specs((Relation) (*p_0))->s[s_1] : NULL)); }
SiftStatus sift_pg_f2exec_f2s_read_members(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2s_read_members((SiftF2MemberRead *) p_0, (Relation) p_1, (Relation) p_2, (const SiftScopeSpec *) p_3, (Snapshot) p_4, (SiftKeyMap *) p_5)); }
SiftStatus sift_pg_f2exec_spool_budget(void **p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(s_1 == 0 ? (void) ((*p_0) = sift_spool_budget((Size) u_0)) : s_1 == 1 ? sift_spool_write((SiftSpool *) (*p_0), p_1, (Size) u_0) : s_1 == 2 ? sift_spool_rewind((SiftSpool *) (*p_0)) : s_1 == 3 ? (void) sift_spool_read((SiftSpool *) (*p_0), p_1, (Size) u_0) : sift_spool_close((SiftSpool *) (*p_0))); }
SiftStatus sift_pg_f2exec_scan_key_init(void *p_0, void *p_1, uint64 u_0, uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		ScanKeyData key;
		ScanKeyInit(&key, 1, BTEqualStrategyNumber, (Oid) w_1, (Datum) u_0), index_rescan((IndexScanDesc) p_0, &key, 1, NULL, 0), (*b_0) = index_getnext_slot((IndexScanDesc) p_0, ForwardScanDirection, (TupleTableSlot *) p_1);
	);
}
SiftStatus sift_pg_f2exec_index_beginscan(void **p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_index_beginscan((Relation) (*p_0), (Relation) p_1, (Snapshot) p_2, s_1))); }
SiftStatus sift_pg_f2exec_index_endscan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(index_endscan((IndexScanDesc) p_0)); }
SiftStatus sift_pg_f2exec_agg_range_join_periods(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, double *f_0, double *f_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_range_join_periods((PlannerInfo *) p_0, (RelOptInfo *) p_1, (const SiftAggSpec *) p_2, (AttrNumber *) p_3, leaf_c_wmd_cb, NULL, f_0, f_1))); }
SiftStatus sift_pg_f2exec_agg_input_init_rel(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggInput *inp = (SiftAggInput *) p_0;
		if (b_0)
			sift_agg_input_init_rel(inp, (Relation) p_1);
		else
			sift_agg_input_init_table(inp, (Relation) p_1);
	);
}
SiftStatus sift_pg_f2exec_agg_bounds_of(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_bounds_of((Node *) p_0, (Index) w_1, NULL, (SiftAggInput *) p_1, s_1, (SiftAggBound *) p_2)); }
SiftStatus sift_pg_f2exec_agg_or_ranges_of(void *p_0, void *p_1, void *p_2, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_or_ranges_of(CurrentMemoryContext, (Node *) p_0, (Index) w_1, NULL, (SiftAggInput *) p_1, (SiftAggRangeSet *) p_2))); }
SiftStatus sift_pg_f2exec_agg_input_attno(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_input_attno((const SiftAggInput *) p_0, (AttrNumber) (*s_1)))); }
SiftStatus sift_pg_f2exec_preagg_cost_synopsis_read_meta(void *p_0, void **p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftColMetaPageData *) (*p_1) = p_2 ? sift_preagg_cost_synopsis_read_meta((Relation) p_0, (SiftPreaggCostSynopsis *) p_2, b_0) : sift_col_meta_read((Relation) p_0))); }
SiftStatus sift_pg_f2exec_list_lookup_predicate(void *p_0, void *p_1, void *p_2, void **p_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_list_lookup_predicate((Relation) p_0, (Relation) p_1, (const char *) p_2, (List **) p_3))); }
SiftStatus sift_pg_f2exec_list_lookup_simplify_notnull_coalesce(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_list_lookup_simplify_notnull_coalesce((Relation) (*p_0), (Node *) p_1))); }
SiftStatus sift_pg_f2exec_list_lookup_notnull_tautology(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_list_lookup_notnull_tautology((Relation) p_0, (Node *) p_1))); }
SiftStatus sift_pg_f2exec_list_lookup_option(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_list_lookup_option((Relation) (*p_0)))); }
SiftStatus sift_pg_f2exec_derived_cache_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_cache_open(&(SiftListLookupSource) {.index = (Relation) (*p_0), .base = (Relation) p_1, .schema = (const SiftColSchema *) p_2, .decl = sift_list_lookup_parse((const char *) p_3, GET_STRING_RELOPTION((const SiftPreaggIndexOptions *) ((Relation) (*p_0))->rd_options, unnest))}, ((const SiftColSchema *) p_2)->ncols, NULL, (Snapshot) p_4, (MemoryContext) p_5, (SiftMemTracker *) p_6))); }
SiftStatus sift_pg_f2exec_derived_cache_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_cache_close((SiftDerivedListCache *) p_0, AccessShareLock)); }
SiftStatus sift_pg_f2exec_derived_list_matches_view(void *p_0, void *p_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_matches_view((SiftDerivedListPart *) p_0, &(SiftDerivedListBuildView) {.snapshot = ((SiftDerivedListCache *) p_1)->snap, .header = ((SiftDerivedListCache *) p_1)->h, .where = (char *) ((SiftDerivedListCache *) p_1)->r.where}) ? ((*b_0) = sift_lookup_granule_current_rdep((SiftDerivedListPart *) p_0, w_1, (SiftDerivedListCache *) p_1), MemoryContextReset(((SiftDerivedListCache *) p_1)->scratch_cx)) : (void) ((*b_0) = false)); }
SiftStatus sift_pg_f2exec_two_preagg_sort_stored(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(two_preagg_sort_stored((TwoPreaggCtx *) p_0)); }
SiftStatus sift_pg_f2exec_par_pool_wait(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_pool_wait()); }
SiftStatus sift_pg_f2exec_preagg_stored_open_shared(void **p_0, void *p_1, void *p_2, void *p_3, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_stored_open_shared((Relation) (*p_0), (Relation) p_1, (const List *) p_2, s_1, (const List *const *) p_3, s_2))); }
SiftStatus sift_pg_f2exec_preagg_stored_can_open(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_stored_can_open((Relation) p_0, (Relation) p_1, (Relation) p_2, (const List *) p_3, s_1, NULL, NULL))); }
SiftStatus sift_pg_f2exec_derived_list_open_query(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_list_open_query((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2exec_preagg_gran_nulls_read(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_gran_nulls_read((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1, (SiftPreaggGranNulls *) p_2))); }
SiftStatus sift_pg_f2exec_preagg_dist_span_read(void **p_0, void *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_dist_span_read((Relation) (*p_0), (const SiftPreaggPart *) p_1, u_0, u_1))); }
SiftStatus sift_pg_f2exec_preagg_gran_read_projected_owned(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_gran_read_projected_owned((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1, (const struct SiftPreaggReadSpec *) p_2, (SiftPreaggGran *) p_3)); }
SiftStatus sift_pg_f2exec_preagg_stored_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_stored_close((SiftPreaggStored *) p_0)); }
SiftStatus sift_pg_f2exec_preagg_stored_close_list(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_stored_close_list((List *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_close((SiftDerivedListPart *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_unlock(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_unlock((SiftDerivedListPart *) p_0), sift_derived_list_close((SiftDerivedListPart *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_release(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_release((SiftDerivedListPart **) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_load_deps(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_load_deps((SiftDerivedListPart *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_mvcc_bypass(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_list_mvcc_bypass((SiftDerivedListPart *) p_0, (Snapshot) p_1))); }
SiftStatus sift_pg_f2exec_agg_star_open_raw(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_star_open_raw((struct SiftAggStarRun *) p_0), sift_agg_star_attach((struct SiftAggStarRun *) p_0, (SiftAggPipe *) p_1)); }
SiftStatus sift_pg_f2exec_agg_star_next_raw(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_star_next_raw((struct SiftAggStarRun *) p_0))); }
SiftStatus sift_pg_f2exec_agg_star_attach(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_star_attach((struct SiftAggStarRun *) p_0, (SiftAggPipe *) p_1)); }
SiftStatus sift_pg_f2exec_outer_plan_state(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, int32 *s_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((PlanState *) (*p_0))->plan->targetlist; void * result_p1 = ((PlanState *) (*p_0))->plan->qual; void * result_p2 = outerPlanState((PlanState *) (*p_0)); void * result_p3 = innerPlanState((PlanState *) (*p_0)); void * result_p4 = IsA((*p_0), AppendState) ? ((AppendState *) (*p_0))->appendplans : IsA((*p_0), MergeAppendState) ? ((MergeAppendState *) (*p_0))->mergeplans : NULL; void * result_p5 = IsA((*p_0), SubqueryScanState) ? ((SubqueryScanState *) (*p_0))->subplan : IsA((*p_0), CteScanState) ? ((CteScanState *) (*p_0))->cteplanstate : NULL; void * result_p6 = IsA((*p_0), CustomScanState) ? ((CustomScan *) ((PlanState *) (*p_0))->plan)->custom_scan_tlist : IsA((*p_0), IndexOnlyScanState) ? ((IndexOnlyScan *) ((PlanState *) (*p_0))->plan)->indextlist : IsA(((PlanState *) (*p_0))->plan, NestLoop) ? ((NestLoop *) ((PlanState *) (*p_0))->plan)->nestParams : IsA(((PlanState *) (*p_0))->plan, HashJoin) ? ((HashJoin *) ((PlanState *) (*p_0))->plan)->hashclauses : IsA(((PlanState *) (*p_0))->plan, MergeJoin) ? ((MergeJoin *) ((PlanState *) (*p_0))->plan)->mergeclauses : NULL; void * result_p7 = IsA(((PlanState *) (*p_0))->plan, IndexScan) ? ((IndexScan *) ((PlanState *) (*p_0))->plan)->indexqualorig : IsA(((PlanState *) (*p_0))->plan, IndexOnlyScan) ? ((IndexOnlyScan *) ((PlanState *) (*p_0))->plan)->indexqual : IsA(((PlanState *) (*p_0))->plan, BitmapHeapScan) ? ((BitmapHeapScan *) ((PlanState *) (*p_0))->plan)->bitmapqualorig : NULL; void * result_p8 = IsA(((PlanState *) (*p_0))->plan, IndexOnlyScan) ? ((IndexOnlyScan *) ((PlanState *) (*p_0))->plan)->recheckqual : IsA((*p_0), CustomScanState) ? ((CustomScan *) ((PlanState *) (*p_0))->plan)->custom_plans : NULL; void * result_p9 = ((PlanState *) (*p_0))->state->es_param_list_info; uint32 result_w0 = (uint32) ((IsA((*p_0), AppendState) || IsA((*p_0), MergeAppendState)) ? 1 : (IsA((*p_0), SubqueryScanState) || IsA((*p_0), CteScanState)) ? 2 : IsA((*p_0), CustomScanState) ? 3 : IsA((*p_0), IndexOnlyScanState) ? 4 : 0); uint32 result_w1 = (uint32) (IsA(((PlanState *) (*p_0))->plan, NestLoop) ? 1 : (IsA(((PlanState *) (*p_0))->plan, HashJoin) || IsA(((PlanState *) (*p_0))->plan, MergeJoin)) ? 2 : IsA(((PlanState *) (*p_0))->plan, IndexScan) ? 3 : IsA(((PlanState *) (*p_0))->plan, IndexOnlyScan) ? 4 : IsA(((PlanState *) (*p_0))->plan, BitmapHeapScan) ? 5 : 0); uint32 result_w2 = IsA(((PlanState *) (*p_0))->plan, NestLoop) ? (uint32) ((NestLoop *) ((PlanState *) (*p_0))->plan)->join.jointype : 0; uint32 result_w3 = (IsA((*p_0), SubqueryScanState) || IsA((*p_0), CteScanState) || IsA((*p_0), IndexOnlyScanState)) ? ((Scan *) ((PlanState *) (*p_0))->plan)->scanrelid : 0; int32 result_s0 = IsA((*p_0), AppendState) ? ((AppendState *) (*p_0))->as_nplans : IsA((*p_0), MergeAppendState) ? ((MergeAppendState *) (*p_0))->ms_nplans : 0; int32 result_s1 = list_length(((PlanState *) (*p_0))->state->es_range_table); (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (*p_9) = result_p9; (*s_0) = result_s0; (*s_1) = result_s1; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (void) 0; }))); }
SiftStatus sift_pg_f2exec_exec_rt_fetch(void **p_0, uint32 *w_0, uint32 *w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ uint32 result_w0 = exec_rt_fetch((Index) (*w_1), ((PlanState *) (*p_0))->state)->relid; uint32 result_w1 = (uint32) exec_rt_fetch((Index) (*w_1), ((PlanState *) (*p_0))->state)->rtekind; bool result_b0 = exec_rt_fetch((Index) (*w_1), ((PlanState *) (*p_0))->state)->inh; (*b_0) = result_b0; (*p_0) = 0; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; }))); }
SiftStatus sift_pg_f2exec_paramno(void **p_0, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ int32 result_s0 = ((const NestLoopParam *) (*p_0))->paramno; int32 result_s1 = ((const NestLoopParam *) (*p_0))->paramval ? (int32) ((const NestLoopParam *) (*p_0))->paramval->varno : 0; int32 result_s2 = ((const NestLoopParam *) (*p_0))->paramval ? ((const NestLoopParam *) (*p_0))->paramval->varattno : 0; bool result_b0 = ((const NestLoopParam *) (*p_0))->paramval != NULL; (*b_0) = result_b0; (*p_0) = 0; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (void) 0; }))); }
SiftStatus sift_pg_f2exec_int_key(void **p_0, int64 *i_0, uint64 *u_0, uint32 *w_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		ParamListInfo pli = (ParamListInfo) (*p_0);
		ParamExternData pd, *prm = (pli && (*s_1) > 0 && (*s_1) <= pli->numParams) ? (pli->paramFetch ? pli->paramFetch(pli, (*s_1), true, &pd) : &pli->params[(*s_1) - 1]) : NULL;
		(prm && !prm->isnull && OidIsValid(prm->ptype)) ? ({ uint64 result_u0 = (uint64) prm->value; uint32 result_w0 = prm->ptype; int64 result_i0 = (prm->ptype == INT2OID || prm->ptype == INT4OID || prm->ptype == INT8OID) ? sift_int_key(prm->ptype, prm->value) : 0; bool result_b0 = true; (*b_0) = result_b0; (*i_0) = result_i0; (*p_0) = 0; (*s_1) = 0; (*u_0) = result_u0; (*w_0) = result_w0; (void) 0; }) : ({ (*b_0) = 0; (*i_0) = 0; (*p_0) = 0; (*s_1) = 0; (*u_0) = 0; (*w_0) = 0; (void) 0; });
	);
}
SiftStatus sift_pg_f2exec_int_key_202_1(int64 *i_0, uint64 u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = sift_int_key((Oid) w_1, (Datum) u_0))); }
SiftStatus sift_pg_f2exec_agg_pgexpr_exec(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_pgexpr_exec((const Node *) p_0))); }
SiftStatus sift_pg_f2exec_agg_pgexpr_item(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_item((const SiftAggSpec *) p_0, (const SiftAggDerive *) p_1, (SiftAggPgItem *) p_2)); }
SiftStatus sift_pg_f2exec_agg_pgexpr_reset_cache(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_reset_cache((SiftAggPgExpr *) p_0)); }
SiftStatus sift_pg_f2exec_agg_pgexpr_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pgexpr_open((MemoryContext) (*p_0), (PlanState *) p_1, sift_agg_pgexpr_renumber((const Expr *) p_2, SIFT_AGG_PGX_RELID, 0, (List *) p_3), s_1, (const SiftAggPgIn *) p_4))); }
SiftStatus sift_pg_f2exec_agg_pgexpr_eval_one(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_eval_one((SiftAggPgExpr *) p_0, (const SiftVec *const *) p_1, 0)); }
SiftStatus sift_pg_f2exec_agg_folds_overflow(void **p_0, uint32 *w_0, uint32 *w_1, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ bool result_b0 = group_is_gen((const SiftAggCall *) (*p_0)); bool result_b1 = group_is_ext((const SiftAggCall *) (*p_0)); bool result_b2 = sift_agg_folds_overflow((const SiftAggCall *) (*p_0)); uint32 result_w0 = (uint32) group_acc_op((const SiftAggCall *) (*p_0)); uint32 result_w1 = (uint32) sift_agg_nan_op((const SiftAggCall *) (*p_0)); (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*p_0) = 0; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; }))); }
SiftStatus sift_pg_f2exec_set_covers_i64(void *p_0, int64 i_0, int64 i_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_set_covers_i64((const int64 *) p_0, w_1, i_0, i_1))); }
SiftStatus sift_pg_f2exec_agg_star_scan_keys(void **p_0, void *p_1, void *p_2, int32 s_1, int32 s_2, int32 *s_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_star_scan_keys((SiftAggStarRun *) (*p_0), (Relation) p_1, (ScanKey) p_2, s_1, s_2, s_3))); }
SiftStatus sift_pg_f2exec_sink(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftAggPipe *) p_0)->sink(((SiftAggPipe *) p_0)->sink_arg, (const SiftBatchSel *) p_1, ((SiftAggPipe *) p_0)->keyvec, ((SiftAggPipe *) p_0)->argvec)); }
SiftStatus sift_pg_f2exec_agg_vet_begin(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vet_begin((SiftAggVet *) p_0, (Relation) p_1, (Snapshot) p_2, (SiftAggScanStats *) p_3)); }
SiftStatus sift_pg_f2exec_agg_bq_open(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_bq_open(CurrentMemoryContext, ((UnRun *) (*p_0))->spec->vqual, (const SiftAggInput *) p_1, (const SiftVec *(*) (void *, const SiftAggInCol *)) p_2, p_3, ((UnRun *) (*p_0))->spec->exec, ((UnRun *) (*p_0))->spec->vqual_ordered))); }
SiftStatus sift_pg_f2exec_agg_bq_filter(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_bq_filter((SiftAggBq *) p_0, (SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2exec_agg_elem_eval(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, uint32 w_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_elem_eval((SiftAggElemEval *) p_0, (const SiftVec *) p_1, w_1, w_2, (const SiftUnnestIn *) p_2, (uint64 *) p_3)); }
SiftStatus sift_pg_f2exec_agg_elem_col_vec(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint32 w_1, uint32 w_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftVec *) (*p_4) = sift_agg_elem_col_vec((const SiftAggXElem *) p_0, s_1, (SiftVecType) w_1, p_1, (const uint64 *) p_2, w_2, (MemoryContext) p_3))); }
SiftStatus sift_pg_f2exec_f2_agg_zone_tests(void **p_0, void *p_1, void *p_2, void *p_3, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_agg_zone_tests((const SiftAggSpec *) (*p_0), (Relation) p_1, (SiftAggStarRun *) p_2, s_1, (SiftAggScanStats *) p_3))); }
SiftStatus sift_pg_f2exec_un_setup(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_setup((SiftUnEmit *) p_0, (const SiftUnLayout *) p_1, (SiftAggGroup *) p_2, (SiftAggStarRun *) p_3)); }
SiftStatus sift_pg_f2exec_un_emit_pairs(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_pairs((SiftUnEmit *) p_0, (const SiftVec *) p_1, (const SiftVec *) p_2, w_1)); }
SiftStatus sift_pg_f2exec_un_pair_buf_flush(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_pair_buf_flush((SiftUnPairBuf *) p_0, (const SiftUnEmit *) p_1, (const SiftVec *) p_2)); }
SiftStatus sift_pg_f2exec_un_pair_buf_push(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, uint32 w_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_pair_buf_push((SiftUnPairBuf *) p_0, (const SiftUnEmit *) p_1, (const SiftVec *) p_2, (const SiftVec *) p_3, w_1, w_2)); }
SiftStatus sift_pg_f2exec_un_emit_chunk_batched(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint32 *w_0, uint32 w_1, uint32 w_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_un_emit_chunk_batched((SiftUnPairBuf *) p_0, (const SiftUnEmit *) p_1, (const SiftVec *) p_2, (const SiftVec *) p_3, (const uint64 *) p_4, w_1, w_2, (ErrorData *const *) p_5))); }
SiftStatus sift_pg_f2exec_un_month_column(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftVec *) (*p_4) = sift_un_month_column((SiftUnEmit *) p_0, s_1, (const SiftVec *) p_1, (uint16) w_1, (const uint64 *) p_2, (MemoryContext) p_3))); }
SiftStatus sift_pg_f2exec_un_pairs_new(void **p_0, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_un_pairs_new(CurrentMemoryContext, (SiftAggPipe *) (*p_0), s_1, s_2, w_1))); }
SiftStatus sift_pg_f2exec_create_executor_state(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = CreateExecutorState())); }
SiftStatus sift_pg_f2exec_free_executor_state(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(FreeExecutorState((EState *) p_0)); }
SiftStatus sift_pg_f2exec_agg_exec_context(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_exec_context((const SiftAggSpec *) (*p_0)))); }
SiftStatus sift_pg_f2exec_agg_recfn_new(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_recfn_new(CurrentMemoryContext, (const SiftAggXElem *) (*p_0), (List *) p_1))); }
SiftStatus sift_pg_f2exec_exec_prepare_expr(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ExecPrepareExpr((Expr *) (*p_0), (EState *) p_1))); }
SiftStatus sift_pg_f2exec_agg_late_probe_open(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(p_3 ? (void) (((SiftAggRecFn *) p_3)->need_val = (p_1 != NULL)) : (void) 0, (void) ((*p_0) = sift_agg_late_probe_open((List *) (*p_0), (List *) p_1, (EState *) p_2, (SiftAggRecFn *) p_3))); }
SiftStatus sift_pg_f2exec_agg_recfn_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_recfn_free((SiftAggRecFn *) p_0)); }
SiftStatus sift_pg_f2exec_agg_row_tests_open_exec(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(((UnRun *) p_0)->tests = sift_agg_row_tests_open_exec(CurrentMemoryContext, ((UnRun *) p_0)->spec), sift_agg_row_tests_bind_dims(((UnRun *) p_0)->tests, ((UnRun *) p_0)->star, (int (*) (void *, const SiftAggCol *)) p_1, p_2)); }
SiftStatus sift_pg_f2exec_agg_row_tests_eval_mask(void *p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_row_tests_eval_mask(((UnRun *) p_0)->tests, (const SiftAggStreamIn *) p_1, ((UnRun *) p_0)->fv, ((UnRun *) p_0)->outer_slot, ((UnRun *) p_0)->held, w_1, ((UnRun *) p_0)->yes, ((UnRun *) p_0)->known)); }
SiftStatus sift_pg_f2exec_vx_out_init(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vx_out_init((SiftVxOut *) p_0, (MemoryContext) p_1)); }
SiftStatus sift_pg_f2exec_pdel_lookup(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_pdel_lookup((bool (*) (void *, uint64)) (*p_0), p_1))); }
SiftStatus sift_pg_f2exec_agg_spec_vatt_col(void *p_0, void **p_1, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftAggCol *) (*p_1) = sift_agg_spec_vatt_col((const SiftAggSpec *) p_0, s_1, (Oid) w_1, s_2))); }
SiftStatus sift_pg_f2exec_f2_agg_doc_cache_get(void **p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_agg_doc_cache_get(&((UnRun *) (*p_0))->vet, ((UnRun *) (*p_0))->stats, (MemoryContext) p_1, &((UnRun *) (*p_0))->doc_cache, &((UnRun *) (*p_0))->doc_cache_n, &((UnRun *) (*p_0))->doc_cache_cap, &((UnRun *) (*p_0))->doc_cache_has_tid, &((UnRun *) (*p_0))->doc_cache_last_tid, (AttrNumber) s_1, u_0))); }
SiftStatus sift_pg_f2exec_agg_json_payload_member(void *p_0, void *p_1, void *p_2, void **p_3, uint32 w_1, uint32 *w_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_json_payload_member((const char *) p_0, w_1, (List *) p_1, (MemoryContext) p_2, (const char **) p_3, w_2))); }
SiftStatus sift_pg_f2exec_agg_json_array_length(void *p_0, void *p_1, int64 *i_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_json_array_length((const char *) p_0, w_1, (MemoryContext) p_1, i_0))); }
SiftStatus sift_pg_f2exec_agg_json_array_length_raise(void *p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_json_array_length_raise((const char *) p_0, w_1, (MemoryContext) p_1)); }
SiftStatus sift_pg_f2exec_agg_vec_datum(void *p_0, uint64 *u_0, uint32 w_1, uint32 w_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_agg_vec_datum((const SiftVec *) p_0, (uint16) w_1, (Oid) w_2, 0, b_0))); }
SiftStatus sift_pg_f2exec_agg_recfn_open(void *p_0, void *p_1, void *p_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_recfn_open((SiftAggRecFn *) p_0, (Datum) u_0, (MemoryContext) p_1, (ErrorData **) p_2)); }
SiftStatus sift_pg_f2exec_agg_recfn_next(void *p_0, void *p_1, void *p_2, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_agg_recfn_next((SiftAggRecFn *) p_0, (MemoryContext) p_1, (SiftVec *) p_2, SIFT_VEC_LEN))); }
SiftStatus sift_pg_f2exec_agg_late_keep(void **p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_late_keep(((UnRun *) (*p_0))->probe, ((UnRun *) (*p_0))->eev, ((UnRun *) (*p_0))->st[0].rec, ((UnRun *) (*p_0))->econtext, ((UnRun *) (*p_0))->ccx, (SiftVec *) p_1, w_1, (ErrorData ***) p_2))); }
SiftStatus sift_pg_f2exec_un_emit_late_row(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(s_2 == -2 ? sift_un_emit_late_row(&((UnRun *) p_0)->em, (const SiftVec *) p_1, (const SiftVec *) p_2, w_1, (ErrorData *const *) p_3, (ErrorData *) p_4, (SiftUnFnAt) s_1) : sift_un_emit_late_row_stage(&((UnRun *) p_0)->em, (const SiftVec *) p_1, (const SiftVec *) p_2, w_1, (ErrorData *const *) p_3, (ErrorData *) p_4, (SiftUnFnAt) s_1, s_2)); }
SiftStatus sift_pg_f2exec_agg_recfn_values(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_recfn_values((SiftAggRecFn *) p_0, NULL, (MemoryContext) p_1, (SiftVec *) p_2, w_1, (ErrorData **) p_3)); }
SiftStatus sift_pg_f2exec_agg_row_test_one(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint32 w_1, uint32 w_2, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_row_test_one((SiftAggRowTests *) p_0, s_1, (const SiftVec *) p_1, w_1, (const SiftVec *) p_2, (const SiftVec *) p_3, w_2, (ErrorData *const *) p_4, (*b_0) ? (ErrorData **) p_5 : NULL))); }
SiftStatus sift_pg_f2exec_key_value(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(key_value(TEXTOID, -1, (Datum) u_0, (SiftColValue *) p_0)); }
SiftStatus sift_pg_f2exec_agg_elem_leaf_pred(void *p_0, void *p_1, void *p_2, void *p_3, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_elem_leaf_pred((const SiftAggXElem *) p_0, (const OpExpr *) p_1, (SiftColPred *) p_2, (SiftColValue *) p_3))); }
SiftStatus sift_pg_f2exec_agg_star_elem_pushes(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, int32 *s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*s_1) = (p_1 && !((const SiftAggExt *) (*p_0))->elem.left) ? sift_agg_star_elem_pushes((SiftAggStarRun *) p_1, (int *) p_2, (const SiftStarDim **) p_3, (int *) p_4, (SiftStarPush *) p_5) : 0, (void) ((*p_0) = (void *) sift_agg_ext_required_elems((const SiftAggExt *) (*p_0), 0, b_0))); }
SiftStatus sift_pg_f2exec_par_unnest_new(void **p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, int32 s_2, int32 s_3, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_par_unnest_new((MemoryContext) (*p_0), (const SiftParWordShape *) p_1, (const SiftAggPipe *) p_2, b_0, s_1, s_2, s_3, w_1))); }
SiftStatus sift_pg_f2exec_agg_gsink_new(void **p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_gsink_new((MemoryContext) (*p_0), &((const SiftParWordShape *) p_1)->gs, s_1, (Size) u_0))); }
SiftStatus sift_pg_f2exec_par_arenas_create(void **p_0, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_par_arenas_create((MemoryContext) (*p_0), s_1, 64u << 10, (Size) u_0, 1u << 20))); }
SiftStatus sift_pg_f2exec_agg_gsink_full(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = (*b_0) && !sift_agg_gsink_full((SiftAggGSink *) p_0), (*b_0) ? sift_agg_gsink_drain((SiftAggGSink *) p_0, (void (*) (void *, const SiftParGroupRow *)) p_1, p_2) : (void) 0); }
SiftStatus sift_pg_f2exec_f2_scan_set_scope_router(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_scan_set_scope_router((IndexScanDesc) p_0, (const struct SiftScopeRouter *) p_1), p_2 ? sift_f2_par_plan_build((IndexScanDesc) p_0, (SiftParPlan *) p_2) : sift_f2_par_plan_stream((IndexScanDesc) p_0, (Size) u_0, (SiftPlanEmit) p_3, p_4)); }
SiftStatus sift_pg_f2exec_agg_pipe_gated(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		ULateCtx	lj = {(UnRun *) p_0, (ErrorData *const *) p_2};
		UGateRun	gr = {(SiftStatus (*) (void *, SiftErrBuf *)) p_3, p_4};
		b_0 ? (((SiftAggPipeGate *) p_1)->raise = leaf_c_raise_read, ((SiftAggPipeGate *) p_1)->raise_jexpr = leaf_c_raise_jexpr, (void) (((SiftAggPipeGate *) p_1)->raise_arg = &lj)) : (void) 0;
		sift_agg_pipe_gated(((UnRun *) p_0)->pipe, (SiftAggPipeGate *) p_1, leaf_c_gate_tramp, &gr);
	);
}
SiftStatus sift_pg_f2exec_exec_eval_expr(void *p_0, void *p_1, uint64 *u_0, uint32 *w_0, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		EState	   *es = (EState *) p_0;
		const Param *p = (const Param *) p_1;
		(*b_0) = false;
		if (es && p->paramkind == PARAM_EXTERN && es->es_param_list_info)
			(*w_0) = p->paramtype, (*u_0) = (uint64) ExecEvalExpr(ExecInitExpr((Expr *) p, NULL), GetPerTupleExprContext(es), b_1), (*b_0) = true;
		else if (es && p->paramkind == PARAM_EXEC && es->es_param_exec_vals && es->es_plannedstmt && p->paramid >= 0 && p->paramid < list_length(es->es_plannedstmt->paramExecTypes))
			es->es_param_exec_vals[p->paramid].execPlan ? ExecSetParamPlan(es->es_param_exec_vals[p->paramid].execPlan, GetPerTupleExprContext(es)) : (void) 0, (*w_0) = p->paramtype, (*u_0) = (uint64) es->es_param_exec_vals[p->paramid].value, (*b_1) = es->es_param_exec_vals[p->paramid].isnull, (*b_0) = true;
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
SiftStatus sift_pg_f2exec_agg_member_path(void **p_0, void **p_1, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) ? ({ void * result_p0 = ((const UnRun *) (*p_0))->econtext ? ((const UnRun *) (*p_0))->econtext->ecxt_estate : (((const UnRun *) (*p_0))->spec->exec && ((const UnRun *) (*p_0))->spec->exec->ps) ? ((const UnRun *) (*p_0))->spec->exec->ps->state : NULL; (*b_0) = 0; (*p_0) = result_p0; (*p_1) = 0; (*s_0) = 0; (void) 0; }) : ({ void * result_p0 = sift_agg_member_path((const SiftAggSpec *) (*p_0), (*s_0)); void * result_p1 = (void *) sift_agg_member_numeric_match((const SiftAggSpec *) (*p_0), (*s_0)); (*b_0) = 0; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = 0; (void) 0; })); }
SiftStatus sift_pg_f2exec_leaf_c_expr_mut(void **p_0, void **p_1, void *p_2, void *p_3, void *p_4, int32 s_0, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		CExprMutCtx c = {.mode = s_0, .param = -1, .ok = true, .ax = (const SiftAggExt *) (*p_1), .bx = (const SiftAggExt *) p_2, .sc_cb = (bool (*) (void *, const SiftAggCol *, const SiftAggCol *)) p_3, .arg = p_4};
		(*p_0) = leaf_c_expr_mut((Node *) (*p_0), &c), (*p_1) = c.plans, (*b_0) = c.ok, (*b_1) = c.unsup;
	);
}
SiftStatus sift_pg_f2exec_list_nth(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, int32 *s_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((*s_0) >= 1 && (*s_0) <= list_length(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans)) ? ({ void * result_p0 = ((const Plan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->targetlist; void * result_p1 = ((const Plan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->qual; void * result_p2 = IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexqual : IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexqual : NULL; void * result_p3 = IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexqualorig : IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->recheckqual : NULL; void * result_p4 = IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexorderby : IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexorderby : NULL; void * result_p5 = IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexorderbyops : NULL; uint32 result_w0 = (uint32) nodeTag(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1)); uint32 result_w1 = (IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), SeqScan) || IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexScan) || IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexOnlyScan)) ? rt_fetch(((const Scan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->scanrelid, ((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->rtable)->relid : InvalidOid; uint32 result_w2 = IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexid : IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexid : InvalidOid; uint32 result_w3 = IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexScan) ? (uint32) ((const IndexScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexorderdir : IsA(list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1), IndexOnlyScan) ? (uint32) ((const IndexOnlyScan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->indexorderdir : 0; bool result_b0 = true; bool result_b1 = ((const Plan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->initPlan == NIL && bms_is_empty(((const Plan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->extParam) && !((const Plan *) list_nth(((const SiftAggState *) (*p_0))->css.ss.ps.state->es_plannedstmt->subplans, (*s_0) - 1))->parallel_aware; (*b_0) = result_b0; (*b_1) = result_b1; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*s_0) = 0; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (void) 0; }) : ({ (*b_0) = 0; (*b_1) = 0; (*p_0) = 0; (*p_1) = 0; (*p_2) = 0; (*p_3) = 0; (*p_4) = 0; (*p_5) = 0; (*s_0) = 0; (*w_0) = 0; (*w_1) = 0; (*w_2) = 0; (*w_3) = 0; (void) 0; })); }
SiftStatus sift_pg_f2exec_strcmp(void **p_0, void **p_1, void **p_2, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		PlanState  *n = (PlanState *) (*p_0);
		List	   *sub_tl = NIL;
		if (IsA(n, SubqueryScanState))
		{
			if (n->qual)
				{ *b_0 = false; goto done; }
			sub_tl = n->plan->targetlist, n = ((SubqueryScanState *) n)->subplan;
		}
		if (!IsA(n, CustomScanState) || n->qual || n->chgParam || strcmp(((CustomScanState *) n)->methods->CustomName, "Sift Aggregate") != 0)
			{ *b_0 = false; goto done; }
		({ void * result_p0 = n; void * result_p1 = sub_tl; void * result_p2 = n->plan->targetlist; bool result_b0 = true; bool result_b1 = ((SiftAggState *) n)->nsources == 1 && ((SiftAggState *) n)->sources[0].ops->jsonb && ((SiftAggState *) n)->sources[0].ops->jsonb->unnest_run == sift_agg_unnest_run; (*b_0) = result_b0; (*b_1) = result_b1; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (void) 0; });
		done: ;
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f2exec_css(void **p_0, void **p_1, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(({ void * result_p0 = ((const SiftAggState *) (*p_0))->css.ss.ps.state->es_snapshot; void * result_p1 = ((const SiftAggState *) (*p_0))->css.ss.ps.state->es_query_cxt; int32 result_s0 = ((const SiftAggState *) (*p_0))->nsources > 0 ? ((const SiftAggState *) (*p_0))->sources[0].ops->zone->in_keys_max : 0; bool result_b0 = ((const SiftAggState *) (*p_0))->arm.started; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = result_s0; (void) 0; })); }
SiftStatus sift_pg_f2exec_agg_unique_column(uint32 w_1, uint32 w_2, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_unique_column((Oid) w_1, (AttrNumber) s_1, (Oid) w_2))); }
SiftStatus sift_pg_f2exec_two_fold_direct_inputs(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_two_fold_direct_inputs((List *) (*p_0), s_1))); }
SiftStatus sift_pg_f2exec_two_fold_new(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_two_fold_new((const SiftAggSpec *) (*p_0), (List *) p_1, (ExprContext *) p_2, (MemoryContext) p_3, (TupleDesc) p_4))); }
SiftStatus sift_pg_f2exec_agg_genkeys_new(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_genkeys_new((MemoryContext) (*p_0), (const SiftAggSpec *) p_1, true))); }
SiftStatus sift_pg_f2exec_agg_genkeys_intern(void *p_0, int64 *i_0, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = sift_agg_genkeys_intern((SiftAggGenKeys *) p_0, s_1, (Datum) u_0))); }
SiftStatus sift_pg_f2exec_batch_iter_init(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = (sift_batch_iter_init((SiftBatchIter *) p_3, (const SiftBatchSel *) p_1), sift_agg_genkeys_slice((SiftAggGenKeys *) (*p_0), (const SiftBatchSel *) p_1, (SiftVec *const *) p_2, u_0, (SiftBatchIter *) p_3, (SiftBatchSel *) p_4) && ((SiftBatchSel *) p_4)->n_active == ((const SiftBatchSel *) p_1)->n_active), (*p_0) = (*b_0) ? (void *) sift_agg_genkeys_apply((SiftAggGenKeys *) (*p_0), (const SiftBatchSel *) p_1, (SiftVec *const *) p_2, true) : NULL)); }
SiftStatus sift_pg_f2exec_agg_star_open(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_star_open(((SiftAggState *) p_0)->star, 0, ((SiftAggState *) p_0)->nsources) == SSO_SCAN && sift_agg_star_one_pass(((SiftAggState *) p_0)->star), (*b_0) ? sift_agg_scope_route_bind_star(((SiftAggState *) p_0)->spec, ((SiftAggState *) p_0)->sources, ((SiftAggState *) p_0)->nsources, ((SiftAggState *) p_0)->star, ((SiftAggState *) p_0)->css.ss.ps.state->es_snapshot, ((SiftAggState *) p_0)->css.ss.ps.state->es_query_cxt) : (void) 0); }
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
extern SiftStatus sift_f2agg_unnest_qual(UnRun *, uint64, bool *, bool *, SiftErrBuf *);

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

SiftStatus
sift_f2agg_unnest_qual(UnRun *run, uint64 tid, bool *found, bool *kept, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		*found = sift_agg_vet_fetch(&run->vet, tid);
		if (run->econtext)
		{
			run->hrow->tts_tid = run->vet.slot->tts_tid;
			run->econtext->ecxt_scantuple = ExecCopySlot(run->hrow, run->vet.slot);
			ResetExprContext(run->econtext);
		}
		*kept = !run->hqual || ExecQual(run->hqual, run->econtext);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- Irreducible external C trampolines (TwoPreagg / Unnest / UnnestTwo / ProjMerge) ---- */
SiftVec two_preagg_scratch_vec(SiftVecType t) { return (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0), .valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)), .dense = true, .type = t}; }
bool sift_agg_unnest_two_level(const SiftAggSpec *os, SiftAggGroup *og, const SiftTwoCellsPlan *pl, const SiftAggSpec *is, SiftAggGroup *ig, Relation h, Relation idx, ScanKey k, int nk, Snapshot sn, const struct SiftScopeRouter *rt, SiftAggScanStats *st, struct SiftAggStarRun *star, bool *uf) { F2C_BOOL_TRAMP(NULL, sift_rs_agg_unnest_two_level(os, og, pl, is, ig, h, idx, k, nk, sn, rt, st, star, uf, &_ok, &_sift_eb)); }
bool sift_agg_unnest_two_level_multi(SiftTwoSharedArm *a, int n, Relation h, Relation idx, ScanKey k, int nk, Snapshot sn, const struct SiftScopeRouter *rt) { F2C_BOOL_TRAMP(NULL, sift_rs_agg_unnest_two_level_multi(a, n, h, idx, k, nk, sn, rt, &_ok, &_sift_eb)); }
bool sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *sp, int n, double ss, double dp) { F2C_BOOL_TRAMP(NULL, sift_rs_cohort_worth_stored(sp, n, ss, dp, &_ok, &_sift_eb)); }
bool sift_agg_spec_range_days(PlannerInfo *rt, RelOptInfo *rl, Relation h, Relation idx, const SiftAggSpec *sp, double *fd, double *wd, double *sd) { F2C_BOOL_TRAMP(NULL, sift_rs_agg_spec_range_days(rt, rl, h, idx, sp, fd, wd, sd, &_ok, &_sift_eb)); }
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
SiftDerivedListPart *sift_derived_list_bind_part(SiftDerivedListBindCtx *l, const SiftF2GranOffer *o, Relation s, const SiftPart *p, const SiftPreaggStored *st, const SiftDerivedRecord *r) { F2C_PTR_TRAMP(SiftDerivedListPart *, NULL, sift_rs_derived_list_bind_part(l, o, s, p, st, r, &_r, &_sift_eb)); }
void sift_agg_unnest_run(const SiftAggSpec *sp, SiftAggGroup *g, Relation h, Relation i, ScanKey k, int nk, Snapshot sn, const struct SiftScopeRouter *rt, SiftAggScanStats *st, SiftAggStarRun *star) { F2C_UNRUN_TRAMP(i, sift_rs_agg_unnest_run(&run, sp, g, h, i, k, nk, sn, rt, st, star, &_sift_eb)); }
void sift_agg_unnest_run_arms(SiftAggFuseCohort *c, const SiftAggScanArm *a, Relation h, Relation i, Snapshot s, bool *al) { SIFT_RS_CALL(i, sift_rs_agg_unnest_run_arms(c, a, h, i, s, al, &_sift_eb)); }
void sift_f2_unnest_open(UnRun *u, const SiftAggSpec *sp, SiftAggGroup *g, Relation h, Relation i, ScanKey k, int nk, Snapshot sn, SiftAggScanStats *st, SiftAggStarRun *star) { SIFT_RS_CALL(i, sift_rs_unnest_open_run(u, sp, g, NULL, h, i, k, nk, sn, st, star, &_sift_eb)); }
void sift_f2_unnest_batch(UnRun *u, const SiftF2ExtBatch *b) { SIFT_RS_CALL(NULL, sift_rs_unnest_batch(u, b, &_sift_eb)); }
void sift_f2_unnest_scope_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *k, SiftVec *const *a) { sift_agg_scope_fold(((UnRun *) arg)->spec->scope_weights, ((UnRun *) arg)->em.out[((UnRun *) arg)->scope_col], ((UnRun *) arg)->pipe->group, bs, k, a); }
bool sift_two_stream_specs(const SiftAggSpec *const *s, int n) { F2C_BOOL_TRAMP(NULL, sift_rs_two_stream_specs(s, n, &_ok, &_sift_eb)); }
bool sift_two_stream_can_add(List *a, List *ia, PlanState *c, int cid, MemoryContext cx) { F2C_BOOL_TRAMP(NULL, sift_rs_two_stream_can_add(a, ia, c, cid, cx, &_ok, &_sift_eb)); }
TwoFold *sift_two_stream_cov(const SiftAggSpec *sp, List *in, List *a, List *ia, List *d, PlanState *sn, ExprContext *fc, ExprContext *hc, MemoryContext cx, TupleDesc td, TwoHash *sh, TwoFold *ef, const SiftTwoCoverage *cov, int *st) { F2C_PTR_TRAMP(TwoFold *, NULL, sift_rs_two_stream_cov(sp, in, a, ia, d, sn, fc, hc, cx, td, sh, ef, cov, st, (void **) &_r, &_sift_eb)); }
TwoFold *sift_two_stream(const SiftAggSpec *sp, List *in, List *a, List *ia, List *d, PlanState *sn, ExprContext *fc, ExprContext *hc, MemoryContext cx, TupleDesc td, TwoHash *sh, int *st) { return sift_two_stream_cov(sp, in, a, ia, d, sn, fc, hc, cx, td, sh, NULL, NULL, st); }
typedef struct SiftProjMerge SiftProjMerge;
typedef struct SiftProjStream
{
	bool		(*next) (void *arg, uint64 *tid, const SiftCell **row);
	void	   *arg;
} SiftProjStream;
extern void sift_rs_proj_merge_push(SiftProjMerge *, SiftProjStream, uint64, const SiftCell *);
extern int	sift_rs_proj_merge_step(SiftProjMerge *, SiftProjStream *);
extern void sift_rs_proj_merge_advance(SiftProjMerge *, bool, uint64, const SiftCell *);
extern bool sift_rs_proj_merge_take(SiftProjMerge *, uint64 *, const SiftCell **);
void
sift_proj_merge_add(SiftProjMerge *m, SiftProjStream s)
{
	uint64		tid = 0;
	const SiftCell *row = NULL;
	s.next(s.arg, &tid, &row) ? sift_rs_proj_merge_push(m, s, tid, row) : (void) 0;
}
bool
sift_proj_merge_next(SiftProjMerge *m, uint64 *tid, const SiftCell **row)
{
	SiftProjStream src = {0};
	int			act;

	while ((act = sift_rs_proj_merge_step(m, &src)) > 1)
	{
		uint64		ntid = 0;
		const SiftCell *nrow = NULL;
		bool		has_next = src.next(src.arg, &ntid, &nrow);

		sift_rs_proj_merge_advance(m, has_next, ntid, nrow);
	}
	return act == 1 && sift_rs_proj_merge_take(m, tid, row);
}
