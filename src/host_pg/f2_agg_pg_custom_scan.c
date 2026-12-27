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
typedef struct F2AggLeafArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
	uint32		w[6];
	int32		s[4];
	double		f[4];
	bool		b[6];
} F2AggLeafArgs;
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
static void
leaf_c_projsort_scope(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	int			sub = a->s[0];
	if (op == 200)
	{
		if (w == 0)
			*a = (F2AggLeafArgs) {
				.p = {((PlannerInfo *) a->p[0])->parse->limitCount, ((PlannerInfo *) a->p[0])->parse->limitOffset, ((PlannerInfo *) a->p[0])->query_pathkeys, ((RelOptInfo *) a->p[1])->baserestrictinfo, ((RelOptInfo *) a->p[1])->reltarget, ((RelOptInfo *) a->p[1])->reltarget->exprs},
				.w = {((RangeTblEntry *) a->p[2])->relid, ((RelOptInfo *) a->p[1])->pages, (uint32) sift_limit_or(proj_cols, F2C_PROJ_MAX_COLS), ((RelOptInfo *) a->p[1])->reltablespace, (uint32) (((PlannerInfo *) a->p[0])->parse->commandType == CMD_SELECT && !((PlannerInfo *) a->p[0])->parse->hasAggs && !((PlannerInfo *) a->p[0])->parse->hasWindowFuncs && !((PlannerInfo *) a->p[0])->parse->hasTargetSRFs && !((PlannerInfo *) a->p[0])->parse->groupClause && !((PlannerInfo *) a->p[0])->parse->distinctClause && !((PlannerInfo *) a->p[0])->parse->setOperations && !agg_query_has_rls((PlannerInfo *) a->p[0]) && !((PlannerInfo *) a->p[0])->parse->rowMarks && IS_SIMPLE_REL((RelOptInfo *) a->p[1]) && bms_equal(((PlannerInfo *) a->p[0])->all_baserels, ((RelOptInfo *) a->p[1])->reloptkind == RELOPT_OTHER_MEMBER_REL ? ((RelOptInfo *) a->p[1])->top_parent_relids : ((RelOptInfo *) a->p[1])->relids) && !((RelOptInfo *) a->p[1])->lateral_relids && ((RangeTblEntry *) a->p[2])->rtekind == RTE_RELATION && ((RangeTblEntry *) a->p[2])->relkind == RELKIND_RELATION && !((RangeTblEntry *) a->p[2])->inh && !((RangeTblEntry *) a->p[2])->tablesample && agg_rel_security_ok((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1]))},
				.s = {(int32) ((RelOptInfo *) a->p[1])->relid}, .f = {((RelOptInfo *) a->p[1])->rows, ((RelOptInfo *) a->p[1])->tuples, ((RelOptInfo *) a->p[1])->allvisfrac, cpu_operator_cost},
				.u = {(uint64) (uintptr_t) &cpu_tuple_cost},
				.b = {((PlannerInfo *) a->p[0])->query_pathkeys != NIL, ((PlannerInfo *) a->p[0])->query_pathkeys == ((PlannerInfo *) a->p[0])->sort_pathkeys, ((PlannerInfo *) a->p[0])->parse->limitCount != NULL, ((PlannerInfo *) a->p[0])->parse->limitOffset != NULL, ((PlannerInfo *) a->p[0])->parse->limitOption == LIMIT_OPTION_COUNT}
			};
		else if (w == 1)
		{
			const PathKey *pk = (const PathKey *) a->p[2];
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
			a->b[0] = only != NULL;
			if (only)
			{
				RelOptInfo *rl = (RelOptInfo *) a->p[1];
				*a = (F2AggLeafArgs) {.p = {rl->reloptkind == RELOPT_OTHER_MEMBER_REL ? adjust_appendrel_attrs_multilevel((PlannerInfo *) a->p[0], (Node *) only->em_expr, rl, find_base_rel((PlannerInfo *) a->p[0], bms_singleton_member(rl->top_parent_relids))) : (Node *) only->em_expr}, .w = {ec->ec_collation, sift_pathkey_sortop(pk, only->em_datatype), pk->pk_opfamily}, .s = {(int32) rl->relid}, .b = {true, sift_pathkey_descending(pk), pk->pk_nulls_first}};
			}
		}
		else if (w == 2)
		{
			CustomPath *cp = makeNode(CustomPath);
			cp->path.pathtype = T_CustomScan, cp->path.parent = (RelOptInfo *) a->p[1], cp->path.pathtarget = ((RelOptInfo *) a->p[1])->reltarget, cp->path.pathkeys = ((PlannerInfo *) a->p[0])->query_pathkeys, cp->path.rows = a->f[0], cp->path.startup_cost = a->f[1], cp->path.total_cost = a->f[2], cp->methods = &sift_agg_proj_sort_path_methods, cp->custom_private = (List *) a->p[2], add_path((RelOptInfo *) a->p[1], &cp->path);
		}
		else if (w == 5)
			a->f[0] = Min(index_pages_fetched(a->f[0], (BlockNumber) Min((double) ((RelOptInfo *) a->p[1])->pages, Max(((PlannerInfo *) a->p[0])->total_table_pages + (double) ((IndexOptInfo *) a->p[2])->pages, 1.0)), (double) ((IndexOptInfo *) a->p[2])->pages, (PlannerInfo *) a->p[0]), Max((double) ((RelOptInfo *) a->p[1])->pages, 1.0)), get_tablespace_page_costs(((RelOptInfo *) a->p[1])->reltablespace, &a->f[1], NULL);
		else if (w == 9)
			sub == 0 ? (void) (a->p[0] = sift_table_beginscan((Relation) a->p[0], (Snapshot) a->p[1], 0, NULL)) :
				sub == 1 ? (void) (a->b[0] = table_scan_getnextslot((TableScanDesc) a->p[0], ForwardScanDirection, (TupleTableSlot *) a->p[1])) :
				sub == 2 ? table_endscan((TableScanDesc) a->p[0]) :
				sub == 3 ? (void) (a->p[0] = sift_table_index_fetch_begin((Relation) a->p[0])) :
				sub == 4 ? table_index_fetch_end((IndexFetchTableData *) a->p[0]) :
				sub == 5 ? (void) (a->b[0] = sift_agg_vet_fetch_tid((IndexFetchTableData *) a->p[0], (Snapshot) a->p[1], (TupleTableSlot *) a->p[2], a->u[0])) :
				sub == 6 ? sift_agg_source_enter((Relation) a->p[0], a->b[0], (Snapshot) a->p[1]) :
				sub == 7 ? sift_cscan_rescan((CustomScanState *) a->p[0]) :
				sub == 8 ? (void) (a->p[0] = tuplesort_begin_heap((TupleDesc) a->p[0], a->s[1], (AttrNumber *) a->p[1], (Oid *) a->p[2], (Oid *) a->p[3], (bool *) a->p[4], a->s[2] > 0 ? a->s[2] : work_mem, NULL, TUPLESORT_ALLOWBOUNDED)) :
				sub == 9 ? tuplesort_set_bound((Tuplesortstate *) a->p[0], a->i[0]) :
				sub == 10 ? tuplesort_puttupleslot((Tuplesortstate *) a->p[0], (TupleTableSlot *) a->p[1]) :
				sub == 11 ? tuplesort_performsort((Tuplesortstate *) a->p[0]) :
				sub == 12 ? (void) (a->b[0] = tuplesort_gettupleslot((Tuplesortstate *) a->p[0], true, false, (TupleTableSlot *) a->p[1], NULL)) :
				sub == 13 ? tuplesort_end((Tuplesortstate *) a->p[0]) :
				sub == 14 ? (void) (a->p[0] = table_slot_create((Relation) a->p[0], NULL)) :
				sub == 15 ? (void) (a->p[0] = a->b[0] ? MakeSingleTupleTableSlot((TupleDesc) a->p[0], &TTSOpsMinimalTuple) : MakeSingleTupleTableSlot((TupleDesc) a->p[0], &TTSOpsVirtual)) :
				sub == 16 ? ExecDropSingleTupleTableSlot((TupleTableSlot *) a->p[0]) :
				sub == 17 ? (ExecCopySlot(a->p[0], a->p[1]),
					a->b[0] ? (void) (((TupleTableSlot *) a->p[0])->tts_tid = ((TupleTableSlot *) a->p[1])->tts_tid) : (void) 0) :
				sub == 18 ? (void) (a->b[0] = ((TupleTableSlot *) a->p[0])->tts_ops == ((TupleTableSlot *) a->p[1])->tts_ops) :
				sub == 19 ? (void) (a->b[0] = ExecQual((ExprState *) a->p[0], (ExprContext *) a->p[1])) :
				sub == 20 ? ResetExprContext((ExprContext *) a->p[0]) :
				sub == 21 ? (void) (((ExprContext *) a->p[0])->ecxt_scantuple = (TupleTableSlot *) a->p[1]) :
				sub == 22 ? ExecClearTuple((TupleTableSlot *) a->p[0]) :
				sub == 23 ? (void) (a->p[0] = ExecStoreVirtualTuple((TupleTableSlot *) a->p[0])) :
				sub == 24 ? (void) (a->p[0] = ExecStoreAllNullTuple((TupleTableSlot *) a->p[0])) :
				sub == 25 ? (BufferIsValid((Buffer) a->s[1]) ? ReleaseBuffer((Buffer) a->s[1]) : (void) 0) :
				sift_agg_proj_am_explain((Relation) a->p[0], (ExplainState *) a->p[1], a->s[1]);
		else if (w == 10)
			sub == 0 ? ExplainPropertyText((const char *) a->p[1], (const char *) a->p[2], (ExplainState *) a->p[0]) :
				sub == 1 ? ExplainPropertyBool((const char *) a->p[1], a->b[0], (ExplainState *) a->p[0]) :
				sub == 2 ? ExplainPropertyInteger((const char *) a->p[1], NULL, a->i[0], (ExplainState *) a->p[0]) :
				sub == 3 ? ExplainPropertyUInteger((const char *) a->p[1], NULL, a->u[0], (ExplainState *) a->p[0]) :
				(void) (a->b[0] = ((ExplainState *) a->p[0])->analyze);
		else
			w == 3 ? ScanKeyEntryInitialize((ScanKey) a->p[0], a->s[0], (AttrNumber) a->s[1], (StrategyNumber) a->s[2], (Oid) a->w[1], (Oid) a->w[2], (RegProcedure) a->w[3], (Datum) a->u[0]) :
				w == 4 ? (void) (a->f[0] = clauselist_selectivity((PlannerInfo *) a->p[0], (List *) a->p[1], ((RelOptInfo *) a->p[2])->relid, JOIN_INNER, NULL)) :
				w == 6 ? (a->b[0] = !(((const RestrictInfo *) a->p[0])->pseudoconstant || ((const RestrictInfo *) a->p[0])->security_level > 0 || contain_volatile_functions((Node *) ((const RestrictInfo *) a->p[0])->clause)), (void) (a->p[0] = ((const RestrictInfo *) a->p[0])->clause)) :
				w == 7 ? (void) (*a = a->b[0] ? (F2AggLeafArgs) {.p = {((const IndexOptInfo *) a->p[2])->indpred}} : (F2AggLeafArgs) {.p = {NULL, a->p[1], ((RelOptInfo *) a->p[1])->reltarget->exprs, ((RelOptInfo *) a->p[1])->baserestrictinfo}, .w = {planner_rt_fetch(((RelOptInfo *) a->p[1])->relid, (PlannerInfo *) a->p[0])->relid}, .s = {(int32) ((RelOptInfo *) a->p[1])->relid}}) :
				(void) (*a = (F2AggLeafArgs) {.p = {((CustomScan *) ((CustomScanState *) a->p[0])->ss.ps.plan)->custom_private, ((CustomScanState *) a->p[0])->ss.ss_ScanTupleSlot, ((CustomScanState *) a->p[0])->ss.ps.state->es_snapshot, ((CustomScanState *) a->p[0])->ss.ss_currentRelation, ((CustomScanState *) a->p[0])->ss.ps.ps_ExprContext, ((CustomScanState *) a->p[0])->ss.ps.ps_ExprContext ? ((CustomScanState *) a->p[0])->ss.ps.ps_ExprContext->ecxt_per_tuple_memory : NULL, ((CustomScanState *) a->p[0])->ss.ps.state->es_query_cxt, ((CustomScanState *) a->p[0])->ss.ps.qual, &((ProjSortState *) a->p[0])->body}});
	}
	else if (op == 201)
	{
		if (w == 0)
			*a = (F2AggLeafArgs) {.p = {&((ScopeState *) a->p[0])->spec, ((ScopeState *) a->p[0])->css.custom_ps, ((CustomScan *) ((ScopeState *) a->p[0])->css.ss.ps.plan)->custom_exprs, ((CustomScan *) ((ScopeState *) a->p[0])->css.ss.ps.plan)->custom_scan_tlist, ((ScopeState *) a->p[0])->css.ss.ps.ps_ExprContext, ((ScopeState *) a->p[0])->css.ss.ps.state ? ((ScopeState *) a->p[0])->css.ss.ps.state->es_snapshot : NULL, &((ScopeState *) a->p[0])->css.ss.ps, ((CustomScan *) ((ScopeState *) a->p[0])->css.ss.ps.plan)->custom_private, ((ScopeState *) a->p[0])->css.ss.ss_ScanTupleSlot, ((ScopeState *) a->p[0])->css.ss.ps.ps_ProjInfo ? ((ScopeState *) a->p[0])->css.ss.ps.ps_ProjInfo->pi_state.resultslot : ((ScopeState *) a->p[0])->css.ss.ss_ScanTupleSlot}, .u = {(uint64) (uintptr_t) &((ScopeState *) a->p[0])->xs, (uint64) (uintptr_t) ((CustomScan *) ((ScopeState *) a->p[0])->css.ss.ps.plan)->custom_plans}, .s = {list_length(((ScopeState *) a->p[0])->css.custom_ps), list_length(((CustomScan *) ((ScopeState *) a->p[0])->css.ss.ps.plan)->custom_exprs)}, .b = {((ScopeState *) a->p[0])->css.ss.ps.instrument != NULL}};
		else if (w == 1)
		{
			const SiftF2Scope *sc = (const SiftF2Scope *) a->p[0];
			const SiftF2ScopeParts *p = sc ? (const SiftF2ScopeParts *) sc->entity.arg : NULL;
			const void **ptrs = (const void **) a->p[1];
			int32	   *ints = (int32 *) a->p[3];
			memset(ptrs, 0, 15 * sizeof(void *)), memset(a->p[2], 0, sizeof(SiftScopeShape)), memset(ints, 0, 4 * sizeof(int32));
			if (sc)
				ptrs[0] = &sc->meta, ptrs[1] = &sc->entity, ptrs[2] = sc->entity.arg, ptrs[3] = sc->rel, ptrs[4] = sc->summary, ptrs[5] = sc->heap, ptrs[6] = sc->snap, ptrs[7] = sc->changed, ptrs[8] = sc->patched_leaves, ints[0] = (int32) sc->nchanged, ints[1] = sc->dset_filter_meas, ints[2] = sc->member_leaf, ints[3] = (int32) ((sc->entity.added_cube ? 1U : 0U) | (sc->entity.members_cubes ? 2U : 0U) | (sc->entity.member_cube ? 4U : 0U) | (p && p->any_dirty ? 8U : 0U) | (p && p->need_summary_excl ? 16U : 0U)), p ? (ptrs[9] = p->added, ptrs[10] = p->gone, p->sc ? (*(SiftScopeShape *) a->p[2] = p->sc->shape, (void) (ptrs[11] = p->sc->bin_cut)) : (void) 0, p->added ? (ptrs[12] = &p->added->rows, ptrs[13] = p->added->member, (void) (ptrs[14] = p->added->run_first)) : (void) 0) : (void) 0;
		}
		else if (w == 2 && sub == 0)
		{
			const bool	prev = sift_agg_defer_route_init;
			PlanState  *ps = NULL;
			if (a->b[0])
				sift_agg_defer_route_init = true;
			PG_TRY();
			{
				ps = ExecInitNode((Plan *) a->p[0], (EState *) a->p[1], a->s[1]);
			}
			PG_FINALLY();
			{
				sift_agg_defer_route_init = prev;
			}
			PG_END_TRY();
			a->p[0] = ps;
		}
		else if (w == 2)
			sub == 1 ? (a->p[0] = ExecProcNode((PlanState *) a->p[0]), (void) (a->b[0] = TupIsNull((TupleTableSlot *) a->p[0]))) :
				sub == 2 ? ExecReScan((PlanState *) a->p[0]) : sub == 3 ? ExecEndNode((PlanState *) a->p[0]) :
				sub == 4 ? (void) (a->p[0] = ExecInitExpr((Expr *) a->p[0], (PlanState *) a->p[1])) :
				sub == 5 ? (void) (a->u[0] = (uint64) ExecEvalExprSwitchContext((ExprState *) a->p[0], a->p[1] ? (ExprContext *) a->p[1] : ((PlanState *) a->p[2])->ps_ExprContext, &a->b[0])) :
				sub == 6 ? (a->p[0] = ExecGetResultType((PlanState *) a->p[0]), (void) (a->s[1] = a->p[0] ? ((TupleDesc) a->p[0])->natts : 0)) :
				sub == 7 ? (a->u[0] = (uint64) slot_getattr((TupleTableSlot *) a->p[0], (AttrNumber) a->s[1], &a->b[0]), (void) (a->p[1] = ((TupleTableSlot *) a->p[0])->tts_tupleDescriptor)) :
				sub == 8 ? slot_getallattrs((TupleTableSlot *) a->p[0]) :
				sub == 9 ? (void) (a->p[0] = CreateTemplateTupleDesc(a->s[1])) :
				sub == 10 ? TupleDescInitEntry((TupleDesc) a->p[0], (AttrNumber) a->s[1], (const char *) a->p[1], (Oid) a->w[1], a->s[2], 0) :
				sub == 11 ? TupleDescInitEntryCollation((TupleDesc) a->p[0], (AttrNumber) a->s[1], (Oid) a->w[1]) :
				sub == 12 ? sift_tupdesc_finalize((TupleDesc) a->p[0]) : sub == 13 ? FreeTupleDesc((TupleDesc) a->p[0]) :
				sub == 14 ? (void) (a->p[0] = a->b[0] ? CreateStandaloneExprContext() : CreateExprContext((EState *) a->p[0])) :
				sub == 15 ? FreeExprContext((ExprContext *) a->p[0], true) :
				sub == 16 ? (void) (a->p[0] = tuplestore_begin_heap(false, false, Max(work_mem / 2, 64))) :
				sub == 17 ? tuplestore_putvalues((Tuplestorestate *) a->p[0], (TupleDesc) a->p[1], (Datum *) a->p[2], (bool *) a->p[3]) :
				sub == 18 ? (void) (a->b[0] = tuplestore_gettupleslot((Tuplestorestate *) a->p[0], true, false, (TupleTableSlot *) a->p[1])) :
				sub == 19 ? tuplestore_end((Tuplestorestate *) a->p[0]) :
				sub == 20 ? (void) (a->p[0] = ExecScan(&((CustomScanState *) a->p[0])->ss, (ExecScanAccessMtd) a->p[1], leaf_c_recheck)) :
				(void) (*a = (F2AggLeafArgs) {.p = {((TupleTableSlot *) a->p[0])->tts_values, ((TupleTableSlot *) a->p[0])->tts_isnull, ((TupleTableSlot *) a->p[0])->tts_tupleDescriptor}, .s = {((TupleTableSlot *) a->p[0])->tts_tupleDescriptor->natts}});
		else if (w == 3)
			sub == 0 ? (void) (a->p[0] = (void *) sift_agg_scope_parts_kept((CustomScan *) a->p[0], (PlanState *) a->p[1], a->s[1])) :
				sub == 1 ? (void) (a->p[0] = sift_agg_scope_spec_unpack((List *) a->p[0])) :
				sub == 2 ? (void) (a->w[0] = (uint32) sift_agg_scope_expr_grain((const Node *) a->p[0])) :
				sub == 3 ? sift_agg_scope_input_layout((const ScopeSpec *) a->p[0], a->s[1], a->s[2], (SiftScopeInputLayout *) a->p[1]) :
				sub == 4 ? (void) (a->p[0] = sift_agg_spec_unpack((List *) a->p[0], ((EState *) a->p[1])->es_param_list_info)) :
				sub == 5 ? (void) (a->p[0] = sift_f2_scope_plan_keymap((Relation) a->p[0], (Oid) a->w[1], a->s[1])) :
				sub == 6 ? (void) (a->b[0] = sift_keymap_type((Oid) a->w[1])) : sub == 7 ? sift_keymap_forget((SiftKeyMap *) a->p[0]) :
				sub == 8 ? sift_scope_xs_count((SiftScopeExecStats *) a->p[1], leaf_c_scope_read, a->p[0]) :
				sub == 9 ? sift_scope_xs_explain((const SiftScopeExecStats *) a->p[0], (ExplainState *) a->p[1]) :
				sub == 10 ? sift_agg_scope_show((const ScopeShow *) a->p[0], (PlanState *) a->p[1], (List *) a->p[2], (ExplainState *) a->p[3]) :
				sub == 11 ? (void) (a->p[0] = (void *) (sift_scope_xs.fallback ? sift_scope_xs.fallback : sift_agg_scope_repair_reason(a->b[0], a->b[1], sift_scope_xs.delta.updates > 0))) :
				sub == 12 ? (void) (a->b[0] = sift_agg_scope_const_lists_equal((const List *) a->p[0], (const List *) a->p[1])) :
				sub == 13 ? (void) (a->i[0] = sift_scope_key_code((Oid) a->w[1], (SiftKeyMap *) a->p[0], (Datum) a->u[0])) :
				sub == 14 ? (void) (a->u[0] = (uint64) sift_scope_key_datum((Oid) a->w[1], (SiftKeyMap *) a->p[0], a->i[0])) :
				sub == 15 ? (void) (a->b[0] = ((EState *) a->p[0])->es_snapshot && ((EState *) a->p[0])->es_snapshot->curcid > FirstCommandId) :
				sub == 16 ? (memset(a->p[1], 0, sizeof(F2sVarFind)), (void) f2s_find_var_walk((Node *) a->p[0], (F2sVarFind *) a->p[1])) :
				(void) (((CustomScanState *) a->p[0])->custom_ps = (List *) a->p[1]);
		else if (w == 4)
		{
			SiftF2Scope *sc = (SiftF2Scope *) a->p[0];
			SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
			SiftScopeSpan sp = {.all = a->b[0], .hi_open = a->b[1], .lo = a->i[1], .hi = a->i[2]};
			sub == 0 ? sc->entity.members_cubes(p, (const int64 *) a->p[1], a->w[1], sp, (SiftScopeCubeAcc *) a->p[2], (bool *) a->p[3]) :
				sub == 1 ? (void) (a->b[0] = sc->entity.member_cube(p, a->i[0], sp, (SiftScopeCubeAcc *) a->p[1])) :
				sub == 2 ? (void) (a->b[0] = sc->entity.added_cube(p, a->i[0], sp, (SiftScopeCubeAcc *) a->p[1])) :
				sub == 3 ? (void) (a->b[0] = sc->entity.part_dirty(p, (uint64) a->i[0])) :
				sub == 4 ? (void) (a->w[0] = sc->entity.dead_count(p, a->w[1], (uint32 *) a->p[1])) :
				sub == 5 ? sc->entity.dead_rows(p, a->w[1], (SiftScopeRows *) a->p[1], (const SiftScopeDictMap **) a->p[2]) :
				sub == 6 ? (void) (a->p[0] = sift_f2s_key_runs(p, p->added, a->i[0], &a->w[0])) :
				sub == 7 ? sift_f2s_rowset_member_sink(a->w[1] == 0 ? p->gone : p->added, a->i[0], sp, &(SiftF2sSink) {.shape = ((SiftScopeCubeAcc *) a->p[1])->shape, .bin_cut = p->sc->bin_cut, .one = (SiftScopeCubeAcc *) a->p[1]}) :
				sub == 8 ? (void) (a->b[0] = sift_slc_read_header(&sc->meta.list_cube, (SiftScopeListCubeHdr *) a->p[1], (SiftScopeListCubeGroup *) a->p[2])) :
				sub == 9 ? sift_slc_read_dict(&sc->meta.list_cube, (const SiftScopeListCubeHdr *) a->p[1], (uint32 **) a->p[2], (char **) a->p[3]) :
				sub == 10 ? (void) (a->b[0] = sift_slc_read_key(&sc->meta.list_cube, (const SiftScopeListCubeHdr *) a->p[1], a->i[0], (SiftScopeListCubeCell **) a->p[2], &a->w[0])) :
				sub == 11 ? sift_scope_bytes_read(&sc->meta.list_cube, (uint64) a->i[0], (uint64) a->w[1], a->p[1]) :
				sub == 12 ? sift_f2_scope_close(sc) :
				sub == 13 ? (void) (*(SiftScopeNeedMask *) a->p[1] = sift_f2_scope_need(sc)) :
				sub == 14 ? (a->b[0] = sift_f2_scope_rings(sc), (void) (a->w[0] = (uint32) (a->b[0] ? sift_f2_scope_ring_of(sc, (int32) a->i[0]) : -1))) :
				sub == 15 ? (void) (a->b[0] = (sift_scope_legs((Relation) a->p[1], (int32) a->i[0], (SiftScopeLeg *) a->p[3]) == 1 && ((SiftScopeLeg *) a->p[3])[0].rel == ((const SiftScopeUnionProbe *) a->p[2])->legs[1].via_rel && ((SiftScopeLeg *) a->p[3])[0].member == ((const SiftScopeUnionProbe *) a->p[2])->legs[1].via_member && ((SiftScopeLeg *) a->p[3])[0].key == ((const SiftScopeUnionProbe *) a->p[2])->legs[1].via_join && (((const SiftScopeUnionProbe *) a->p[2])->legs[1].via_pred == NIL || equal(((const SiftScopeUnionProbe *) a->p[2])->legs[1].via_pred, ((SiftScopeLeg *) a->p[3])[0].pred)))) :
				sub == 16 ? (void) (a->w[0] = (uint32) sift_agg_route_keys((Oid) a->w[1], (Datum) a->i[0], (int64 *) a->p[1], (int32) (intptr_t) a->p[2], (int64 **) a->p[3])) :
				sub == 17 ? (void) (a->p[0] = sift_f2_scope_open_plan((Relation) ((void **) a->p[1])[0], ((const ScopeSpec *) ((void **) a->p[1])[1])->summary_oid, ((const ScopeSpec *) ((void **) a->p[1])[1])->summary_gen, ((const ScopeSpec *) ((void **) a->p[1])[1])->ord, (Snapshot) ((void **) a->p[1])[3], ((const ScopeSpec *) ((void **) a->p[1])[1])->excl_col, (const int64 *) a->p[2], a->w[1], (SiftKeyMap *) ((void **) a->p[1])[2], *(SiftMeasMask *) ((void **) a->p[1])[4], ((const ScopeSpec *) ((void **) a->p[1])[1])->dim_mask, ((const ScopeSpec *) ((void **) a->p[1])[1])->map_meas, sp, (a->i[0] & 1) != 0, ((const ScopeSpec *) ((void **) a->p[1])[1])->map_each, (a->i[0] & 2) != 0)) :
				(void) (a->p[0] = sift_f2_scope_open_storage((const SiftScopeStorage *) ((void **) a->p[1])[0], (int32) (a->i[0] >> 32), (Snapshot) ((void **) a->p[1])[1], (int32) ((a->i[0] >> 8) & 0xFFFF), (const int64 *) a->p[2], a->w[1], NULL, *(SiftMeasMask *) ((void **) a->p[1])[2], (uint32) (uintptr_t) ((void **) a->p[1])[3], NIL, SIFT_SPAN_ALL, (a->i[0] & 1) != 0, false, (a->i[0] & 2) != 0));
		}
		else if (w == 5)
		{
			if (sub == 10)
			{
				bool		nl = false;
				Datum		v;
				((ExprContext *) a->p[0])->ecxt_outertuple = (TupleTableSlot *) a->p[1], v = ExecEvalExpr((ExprState *) a->p[2], (ExprContext *) a->p[0], &nl), (!nl && a->p[3]) ? sift_agg_vec_put_datum((SiftVec *) a->p[3], (uint32) a->w[1], (Oid) a->s[1], v) : (void) 0, a->u[0] = (uint64) v, a->b[0] = nl;
			}
			else if (sub == 11)
			{
				AttrMap    *mp = make_attrmap(RelationGetDescr((Relation) a->p[1])->natts);
				Relation	rel = (Relation) a->p[0];
				bool		wr = false;
				for (int i = 0; i < rel->rd_index->indnatts; i++)
					(rel->rd_index->indkey.values[i] > 0 && mp->attnums[rel->rd_index->indkey.values[i] - 1] == 0) ? (void) (mp->attnums[rel->rd_index->indkey.values[i] - 1] = i + 1) : (void) 0;
				a->p[0] = map_variable_attnos((Node *) a->p[2], 1, 0, mp, InvalidOid, &wr), ChangeVarNodes((Node *) a->p[0], 1, INDEX_VAR, 0), free_attrmap(mp);
			}
			else if (sub == 16)
			{
				ScanKeyData key;
				ScanKeyInit(&key, 1, BTEqualStrategyNumber, (Oid) a->w[1], (Datum) a->u[0]), index_rescan((IndexScanDesc) a->p[0], &key, 1, NULL, 0), a->b[0] = index_getnext_slot((IndexScanDesc) a->p[0], ForwardScanDirection, (TupleTableSlot *) a->p[1]);
			}
			else
				sub == 0 ? (void) (a->i[0] = (int64) sift_f2s_readiness((Relation) a->p[0], (Snapshot) a->p[1])) :
					sub == 1 ? sift_f2s_storage_cfg(&(SiftScopeStorage) {.base = (Relation) a->p[0], .summaries = (Relation) a->p[1]}, (const SiftF2Store *) a->p[2], a->s[1], (SiftF2ScopeCfg *) a->p[3]) :
					sub == 2 ? (void) (a->b[0] = sift_f2s_lists_possible((const SiftF2Store *) a->p[0], (const SiftF2ScopeCfg *) a->p[1])) :
					sub == 3 ? (void) (a->b[0] = sift_f2s_list_value_leaf((const SiftF2Store *) a->p[0], a->s[1])) :
					sub == 4 ? (void) (a->b[0] = sift_f2_scope_excl_ok((Relation) a->p[0], a->s[1], a->s[2])) :
					sub == 5 ? (void) (a->b[0] = sift_two_payload_equal((const SiftStarDim *) a->p[0], (uint32) a->s[1], (uint32) a->s[2], (uint32) a->i[0])) :
					sub == 6 ? sift_f2s_key_members(((const SiftF2Scope *) a->p[0])->heap, ((const SiftF2Scope *) a->p[0])->rel, ((const SiftF2Scope *) a->p[0])->summary, ((const SiftF2Scope *) a->p[0])->ord, ((const SiftF2Scope *) a->p[0])->snap, NULL, &a->i[0], 1, INT8OID, false, (SiftScopeMembers *) a->p[1]) :
					sub == 7 ? (void) (a->b[0] = a->s[1] == 0 ? (sift_horizon_vacuum_read_begin((Relation) a->p[0]), true) : a->s[1] == 1 ? sift_scope_storage_open((const SiftScopeStorage *) a->p[0], a->s[2], (SiftScopeMeta *) a->p[1], 0) : a->s[1] == 2 ? sift_f2s_lists_of((SiftF2ScopeCfg *) a->p[0], (const SiftF2Store *) a->p[1], (const SiftScopeMeta *) a->p[2]) : (sift_f2s_dims_of((SiftF2ScopeCfg *) a->p[0], (const SiftF2Store *) a->p[1], (const SiftScopeMeta *) a->p[2]), true)) :
					sub == 8 ? (void) (a->p[0] = a->s[1] == 0 ? (sift_two_hash_probe((struct TwoHash *) a->p[0], (TupleTableSlot *) a->p[1]), NULL) : sift_two_hash_next((struct TwoHash *) a->p[0])) :
					sub == 9 ? (a->b[0] ? sift_agg_group_update_dist_cells((SiftAggGroup *) a->p[0], a->s[1], (const SiftBatchSel *) a->p[1], (SiftVec **) a->p[2], (SiftVec **) a->p[3], false) : sift_agg_group_update_cells((SiftAggGroup *) a->p[0], (const SiftBatchSel *) a->p[1], (SiftVec **) a->p[2], NULL, (const AggAcc *) a->p[3])) :
					sub == 12 ? (void) (a->p[0] = a->b[0] ? sift_f2s_fresh_snapshot() : (UnregisterSnapshot((Snapshot) a->p[0]), NULL)) :
					sub == 13 ? (void) (a->p[0] = (sift_scope_specs((Relation) a->p[0]) && a->s[1] < sift_scope_specs((Relation) a->p[0])->n) ? (void *) sift_scope_specs((Relation) a->p[0])->s[a->s[1]] : NULL) :
					sub == 14 ? sift_f2s_read_members((SiftF2MemberRead *) a->p[0], (Relation) a->p[1], (Relation) a->p[2], (const SiftScopeSpec *) a->p[3], (Snapshot) a->p[4], (SiftKeyMap *) a->p[5]) :
					sub == 15 ? (a->s[1] == 0 ? (void) (a->p[0] = sift_spool_budget((Size) a->u[0])) : a->s[1] == 1 ? sift_spool_write((SiftSpool *) a->p[0], a->p[1], (Size) a->u[0]) : a->s[1] == 2 ? sift_spool_rewind((SiftSpool *) a->p[0]) : a->s[1] == 3 ? (void) sift_spool_read((SiftSpool *) a->p[0], a->p[1], (Size) a->u[0]) : sift_spool_close((SiftSpool *) a->p[0])) :
					sub == 17 ? (void) (a->p[0] = sift_index_beginscan((Relation) a->p[0], (Relation) a->p[1], (Snapshot) a->p[2], a->s[1])) :
					index_endscan((IndexScanDesc) a->p[0]);
		}
	}
}
static void
leaf_c_two_unnest(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	int			sub = a->s[0];
	if (op == 202)
	{
		if (w == 0 && sub == 1)
		{
			SiftAggInput *inp = (SiftAggInput *) a->p[0];
			if (a->b[0])
				sift_agg_input_init_rel(inp, (Relation) a->p[1]);
			else
				sift_agg_input_init_table(inp, (Relation) a->p[1]);
		}
		else if (w == 0 && sub == 12)
			sift_derived_list_matches_view((SiftDerivedListPart *) a->p[0], &(SiftDerivedListBuildView) {.snapshot = ((SiftDerivedListCache *) a->p[1])->snap, .header = ((SiftDerivedListCache *) a->p[1])->h, .where = (char *) ((SiftDerivedListCache *) a->p[1])->r.where}) ? (a->b[0] = sift_lookup_granule_current_rdep((SiftDerivedListPart *) a->p[0], a->w[1], (SiftDerivedListCache *) a->p[1]), MemoryContextReset(((SiftDerivedListCache *) a->p[1])->scratch_cx)) : (void) (a->b[0] = false);
		else if (w == 0)
			sub == 0 ? (void) (a->b[0] = sift_agg_range_join_periods((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (const SiftAggSpec *) a->p[2], (AttrNumber *) a->p[3], leaf_c_wmd_cb, NULL, &a->f[0], &a->f[1])) :
				sub == 2 ? sift_agg_bounds_of((Node *) a->p[0], (Index) a->w[1], NULL, (SiftAggInput *) a->p[1], &a->s[1], (SiftAggBound *) a->p[2]) :
				sub == 3 ? (void) (a->b[0] = sift_agg_or_ranges_of(CurrentMemoryContext, (Node *) a->p[0], (Index) a->w[1], NULL, (SiftAggInput *) a->p[1], (SiftAggRangeSet *) a->p[2])) :
				sub == 4 ? (void) (a->s[1] = sift_agg_input_attno((const SiftAggInput *) a->p[0], (AttrNumber) a->s[1])) :
				sub == 5 ? (void) (*(SiftColMetaPageData *) a->p[1] = a->p[2] ? sift_preagg_cost_synopsis_read_meta((Relation) a->p[0], (SiftPreaggCostSynopsis *) a->p[2], &a->b[0]) : sift_col_meta_read((Relation) a->p[0])) :
				sub == 6 ? (void) (a->b[0] = sift_list_lookup_predicate((Relation) a->p[0], (Relation) a->p[1], (const char *) a->p[2], (List **) &a->p[3])) :
				sub == 7 ? (void) (a->p[0] = sift_list_lookup_simplify_notnull_coalesce((Relation) a->p[0], (Node *) a->p[1])) :
				sub == 8 ? (void) (a->b[0] = sift_list_lookup_notnull_tautology((Relation) a->p[0], (Node *) a->p[1])) :
				sub == 9 ? (void) (a->p[0] = (void *) sift_list_lookup_option((Relation) a->p[0])) :
				sub == 10 ? (void) (a->p[0] = sift_derived_cache_open(&(SiftListLookupSource) {.index = (Relation) a->p[0], .base = (Relation) a->p[1], .schema = (const SiftColSchema *) a->p[2], .decl = sift_list_lookup_parse((const char *) a->p[3], GET_STRING_RELOPTION((const SiftPreaggIndexOptions *) ((Relation) a->p[0])->rd_options, unnest))}, ((const SiftColSchema *) a->p[2])->ncols, NULL, (Snapshot) a->p[4], (MemoryContext) a->p[5], (SiftMemTracker *) a->p[6])) :
				sub == 11 ? sift_derived_cache_close((SiftDerivedListCache *) a->p[0], AccessShareLock) :
				sub == 13 ? two_preagg_sort_stored((TwoPreaggCtx *) a->p[0]) : sub == 14 ? sift_par_pool_wait() :
				sub == 15 ? (void) (a->p[0] = sift_preagg_stored_open_shared((Relation) a->p[0], (Relation) a->p[1], (const List *) a->p[2], a->s[1], (const List *const *) a->p[3], a->s[2])) :
				sub == 16 ? (void) (a->b[0] = sift_preagg_stored_can_open((Relation) a->p[0], (Relation) a->p[1], (Relation) a->p[2], (const List *) a->p[3], a->s[1], NULL, NULL)) :
				sub == 18 ? (void) (a->p[0] = sift_derived_list_open_query((Relation) a->p[0], (const SiftPart *) a->p[1])) :
				sub == 19 ? (void) (a->b[0] = sift_preagg_gran_nulls_read((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->w[1], (SiftPreaggGranNulls *) a->p[2])) :
				sub == 20 ? (void) (a->p[0] = sift_preagg_dist_span_read((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->u[0], a->u[1])) :
				sub == 21 ? sift_preagg_gran_read_projected_owned((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->w[1], (const struct SiftPreaggReadSpec *) a->p[2], (SiftPreaggGran *) a->p[3]) :
				sub == 22 ? sift_preagg_stored_close((SiftPreaggStored *) a->p[0]) : sub == 23 ? sift_preagg_stored_close_list((List *) a->p[0]) :
				sub == 24 ? sift_derived_list_close((SiftDerivedListPart *) a->p[0]) :
				sub == 25 ? (sift_derived_list_unlock((SiftDerivedListPart *) a->p[0]), sift_derived_list_close((SiftDerivedListPart *) a->p[0])) :
				sub == 26 ? sift_derived_list_release((SiftDerivedListPart **) a->p[0]) : sub == 27 ? sift_derived_list_load_deps((SiftDerivedListPart *) a->p[0]) :
				sub == 28 ? (void) (a->b[0] = sift_derived_list_mvcc_bypass((SiftDerivedListPart *) a->p[0], (Snapshot) a->p[1])) :
				sub == 29 ? (sift_agg_star_open_raw((struct SiftAggStarRun *) a->p[0]), sift_agg_star_attach((struct SiftAggStarRun *) a->p[0], (SiftAggPipe *) a->p[1])) :
				sub == 30 ? (void) (a->b[0] = sift_agg_star_next_raw((struct SiftAggStarRun *) a->p[0])) :
				sift_agg_star_attach((struct SiftAggStarRun *) a->p[0], (SiftAggPipe *) a->p[1]);
		else if (w == 1)
		{
			if (sub == 3)
			{
				ParamListInfo pli = (ParamListInfo) a->p[0];
				ParamExternData pd, *prm = (pli && a->s[1] > 0 && a->s[1] <= pli->numParams) ? (pli->paramFetch ? pli->paramFetch(pli, a->s[1], true, &pd) : &pli->params[a->s[1] - 1]) : NULL;
				*a = (prm && !prm->isnull && OidIsValid(prm->ptype)) ? (F2AggLeafArgs) {.u = {(uint64) prm->value}, .w = {prm->ptype}, .i = {(prm->ptype == INT2OID || prm->ptype == INT4OID || prm->ptype == INT8OID) ? sift_int_key(prm->ptype, prm->value) : 0}, .b = {true}} : (F2AggLeafArgs) {0};
			}
			else
				sub == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {((PlanState *) a->p[0])->plan->targetlist, ((PlanState *) a->p[0])->plan->qual, outerPlanState((PlanState *) a->p[0]), innerPlanState((PlanState *) a->p[0]), IsA(a->p[0], AppendState) ? ((AppendState *) a->p[0])->appendplans : IsA(a->p[0], MergeAppendState) ? ((MergeAppendState *) a->p[0])->mergeplans : NULL, IsA(a->p[0], SubqueryScanState) ? ((SubqueryScanState *) a->p[0])->subplan : IsA(a->p[0], CteScanState) ? ((CteScanState *) a->p[0])->cteplanstate : NULL, IsA(a->p[0], CustomScanState) ? ((CustomScan *) ((PlanState *) a->p[0])->plan)->custom_scan_tlist : IsA(a->p[0], IndexOnlyScanState) ? ((IndexOnlyScan *) ((PlanState *) a->p[0])->plan)->indextlist : IsA(((PlanState *) a->p[0])->plan, NestLoop) ? ((NestLoop *) ((PlanState *) a->p[0])->plan)->nestParams : IsA(((PlanState *) a->p[0])->plan, HashJoin) ? ((HashJoin *) ((PlanState *) a->p[0])->plan)->hashclauses : IsA(((PlanState *) a->p[0])->plan, MergeJoin) ? ((MergeJoin *) ((PlanState *) a->p[0])->plan)->mergeclauses : NULL, IsA(((PlanState *) a->p[0])->plan, IndexScan) ? ((IndexScan *) ((PlanState *) a->p[0])->plan)->indexqualorig : IsA(((PlanState *) a->p[0])->plan, IndexOnlyScan) ? ((IndexOnlyScan *) ((PlanState *) a->p[0])->plan)->indexqual : IsA(((PlanState *) a->p[0])->plan, BitmapHeapScan) ? ((BitmapHeapScan *) ((PlanState *) a->p[0])->plan)->bitmapqualorig : NULL, IsA(((PlanState *) a->p[0])->plan, IndexOnlyScan) ? ((IndexOnlyScan *) ((PlanState *) a->p[0])->plan)->recheckqual : IsA(a->p[0], CustomScanState) ? ((CustomScan *) ((PlanState *) a->p[0])->plan)->custom_plans : NULL, ((PlanState *) a->p[0])->state->es_param_list_info}, .w = {(uint32) ((IsA(a->p[0], AppendState) || IsA(a->p[0], MergeAppendState)) ? 1 : (IsA(a->p[0], SubqueryScanState) || IsA(a->p[0], CteScanState)) ? 2 : IsA(a->p[0], CustomScanState) ? 3 : IsA(a->p[0], IndexOnlyScanState) ? 4 : 0), (uint32) (IsA(((PlanState *) a->p[0])->plan, NestLoop) ? 1 : (IsA(((PlanState *) a->p[0])->plan, HashJoin) || IsA(((PlanState *) a->p[0])->plan, MergeJoin)) ? 2 : IsA(((PlanState *) a->p[0])->plan, IndexScan) ? 3 : IsA(((PlanState *) a->p[0])->plan, IndexOnlyScan) ? 4 : IsA(((PlanState *) a->p[0])->plan, BitmapHeapScan) ? 5 : 0), IsA(((PlanState *) a->p[0])->plan, NestLoop) ? (uint32) ((NestLoop *) ((PlanState *) a->p[0])->plan)->join.jointype : 0, (IsA(a->p[0], SubqueryScanState) || IsA(a->p[0], CteScanState) || IsA(a->p[0], IndexOnlyScanState)) ? ((Scan *) ((PlanState *) a->p[0])->plan)->scanrelid : 0}, .s = {IsA(a->p[0], AppendState) ? ((AppendState *) a->p[0])->as_nplans : IsA(a->p[0], MergeAppendState) ? ((MergeAppendState *) a->p[0])->ms_nplans : 0, list_length(((PlanState *) a->p[0])->state->es_range_table)}}) :
					sub == 1 ? (void) (*a = (F2AggLeafArgs) {.w = {exec_rt_fetch((Index) a->w[1], ((PlanState *) a->p[0])->state)->relid, (uint32) exec_rt_fetch((Index) a->w[1], ((PlanState *) a->p[0])->state)->rtekind}, .b = {exec_rt_fetch((Index) a->w[1], ((PlanState *) a->p[0])->state)->inh}}) :
					sub == 2 ? (void) (*a = (F2AggLeafArgs) {.s = {((const NestLoopParam *) a->p[0])->paramno, ((const NestLoopParam *) a->p[0])->paramval ? (int32) ((const NestLoopParam *) a->p[0])->paramval->varno : 0, ((const NestLoopParam *) a->p[0])->paramval ? ((const NestLoopParam *) a->p[0])->paramval->varattno : 0}, .b = {((const NestLoopParam *) a->p[0])->paramval != NULL}}) :
					(void) (a->i[0] = sift_int_key((Oid) a->w[1], (Datum) a->u[0]));
		}
		else
			sub == 0 ? (void) (a->b[0] = sift_agg_pgexpr_exec((const Node *) a->p[0])) :
				sub == 1 ? sift_agg_pgexpr_item((const SiftAggSpec *) a->p[0], (const SiftAggDerive *) a->p[1], (SiftAggPgItem *) a->p[2]) :
				sub == 2 ? sift_agg_pgexpr_reset_cache((SiftAggPgExpr *) a->p[0]) :
				sub == 3 ? (void) (a->p[0] = sift_agg_pgexpr_open((MemoryContext) a->p[0], (PlanState *) a->p[1], sift_agg_pgexpr_renumber((const Expr *) a->p[2], SIFT_AGG_PGX_RELID, 0, (List *) a->p[3]), a->s[1], (const SiftAggPgIn *) a->p[4])) :
				sub == 4 ? sift_agg_pgexpr_eval_one((SiftAggPgExpr *) a->p[0], (const SiftVec *const *) a->p[1], 0) :
				sub == 5 ? (void) (*a = (F2AggLeafArgs) {.b = {group_is_gen((const SiftAggCall *) a->p[0]), group_is_ext((const SiftAggCall *) a->p[0]), sift_agg_folds_overflow((const SiftAggCall *) a->p[0])}, .w = {(uint32) group_acc_op((const SiftAggCall *) a->p[0]), (uint32) sift_agg_nan_op((const SiftAggCall *) a->p[0])}}) :
				(void) (a->b[0] = sift_set_covers_i64((const int64 *) a->p[0], a->w[1], a->i[0], a->i[1]));
	}
	else if (op == 203)
	{
		if (w == 0)
			sub == 0 ? (void) (a->p[0] = sift_agg_star_scan_keys((SiftAggStarRun *) a->p[0], (Relation) a->p[1], (ScanKey) a->p[2], a->s[1], a->s[2], &a->s[3])) :
				sub == 1 ? ((SiftAggPipe *) a->p[0])->sink(((SiftAggPipe *) a->p[0])->sink_arg, (const SiftBatchSel *) a->p[1], ((SiftAggPipe *) a->p[0])->keyvec, ((SiftAggPipe *) a->p[0])->argvec) :
				sub == 2 ? sift_agg_vet_begin((SiftAggVet *) a->p[0], (Relation) a->p[1], (Snapshot) a->p[2], (SiftAggScanStats *) a->p[3]) :
				sub == 3 ? (void) (a->p[0] = sift_agg_bq_open(CurrentMemoryContext, ((UnRun *) a->p[0])->spec->vqual, (const SiftAggInput *) a->p[1], (const SiftVec *(*) (void *, const SiftAggInCol *)) a->p[2], a->p[3], ((UnRun *) a->p[0])->spec->exec, ((UnRun *) a->p[0])->spec->vqual_ordered)) :
				sub == 4 ? sift_agg_bq_filter((SiftAggBq *) a->p[0], (SiftBatchSel *) a->p[1]) :
				sub == 5 ? sift_agg_elem_eval((SiftAggElemEval *) a->p[0], (const SiftVec *) a->p[1], a->w[1], a->w[2], (const SiftUnnestIn *) a->p[2], (uint64 *) a->p[3]) :
				sub == 6 ? (void) (*(SiftVec *) a->p[4] = sift_agg_elem_col_vec((const SiftAggXElem *) a->p[0], a->s[1], (SiftVecType) a->w[1], a->p[1], (const uint64 *) a->p[2], a->w[2], (MemoryContext) a->p[3])) :
				sub == 7 ? (void) (a->p[0] = (void *) sift_f2_agg_zone_tests((const SiftAggSpec *) a->p[0], (Relation) a->p[1], (SiftAggStarRun *) a->p[2], &a->s[1], (SiftAggScanStats *) a->p[3])) :
				sub == 8 ? sift_un_setup((SiftUnEmit *) a->p[0], (const SiftUnLayout *) a->p[1], (SiftAggGroup *) a->p[2], (SiftAggStarRun *) a->p[3]) :
				sub == 9 ? sift_un_emit_pairs((SiftUnEmit *) a->p[0], (const SiftVec *) a->p[1], (const SiftVec *) a->p[2], a->w[1]) :
				sub == 10 ? sift_un_pair_buf_flush((SiftUnPairBuf *) a->p[0], (const SiftUnEmit *) a->p[1], (const SiftVec *) a->p[2]) :
				sub == 11 ? sift_un_pair_buf_push((SiftUnPairBuf *) a->p[0], (const SiftUnEmit *) a->p[1], (const SiftVec *) a->p[2], (const SiftVec *) a->p[3], a->w[1], a->w[2]) :
				sub == 12 ? (void) (a->w[0] = sift_un_emit_chunk_batched((SiftUnPairBuf *) a->p[0], (const SiftUnEmit *) a->p[1], (const SiftVec *) a->p[2], (const SiftVec *) a->p[3], (const uint64 *) a->p[4], a->w[1], a->w[2], (ErrorData *const *) a->p[5])) :
				sub == 13 ? (void) (*(SiftVec *) a->p[4] = sift_un_month_column((SiftUnEmit *) a->p[0], a->s[1], (const SiftVec *) a->p[1], (uint16) a->w[1], (const uint64 *) a->p[2], (MemoryContext) a->p[3])) :
				sub == 14 ? (void) (a->p[0] = sift_un_pairs_new(CurrentMemoryContext, (SiftAggPipe *) a->p[0], a->s[1], a->s[2], a->w[1])) :
				sub == 15 ? (void) (a->p[0] = CreateExecutorState()) : sub == 16 ? FreeExecutorState((EState *) a->p[0]) :
				sub == 17 ? (void) (a->p[0] = sift_agg_exec_context((const SiftAggSpec *) a->p[0])) :
				sub == 18 ? (void) (a->p[0] = sift_agg_recfn_new(CurrentMemoryContext, (const SiftAggXElem *) a->p[0], (List *) a->p[1])) :
				sub == 19 ? (void) (a->p[0] = ExecPrepareExpr((Expr *) a->p[0], (EState *) a->p[1])) :
				sub == 20 ? (a->p[3] ? (void) (((SiftAggRecFn *) a->p[3])->need_val = (a->p[1] != NULL)) : (void) 0, (void) (a->p[0] = sift_agg_late_probe_open((List *) a->p[0], (List *) a->p[1], (EState *) a->p[2], (SiftAggRecFn *) a->p[3]))) :
				sub == 21 ? sift_agg_recfn_free((SiftAggRecFn *) a->p[0]) :
				sub == 22 ? (((UnRun *) a->p[0])->tests = sift_agg_row_tests_open_exec(CurrentMemoryContext, ((UnRun *) a->p[0])->spec), sift_agg_row_tests_bind_dims(((UnRun *) a->p[0])->tests, ((UnRun *) a->p[0])->star, (int (*) (void *, const SiftAggCol *)) a->p[1], a->p[2])) :
				sub == 23 ? sift_agg_row_tests_eval_mask(((UnRun *) a->p[0])->tests, (const SiftAggStreamIn *) a->p[1], ((UnRun *) a->p[0])->fv, ((UnRun *) a->p[0])->outer_slot, ((UnRun *) a->p[0])->held, a->w[1], ((UnRun *) a->p[0])->yes, ((UnRun *) a->p[0])->known) :
				sub == 24 ? sift_vx_out_init((SiftVxOut *) a->p[0], (MemoryContext) a->p[1]) :
				sub == 25 ? (void) (a->p[0] = (void *) sift_pdel_lookup((bool (*) (void *, uint64)) a->p[0], a->p[1])) :
				sub == 26 ? (void) (*(SiftAggCol *) a->p[1] = sift_agg_spec_vatt_col((const SiftAggSpec *) a->p[0], a->s[1], (Oid) a->w[1], a->s[2])) :
				sub == 28 ? (void) (a->p[0] = (void *) sift_f2_agg_doc_cache_get(&((UnRun *) a->p[0])->vet, ((UnRun *) a->p[0])->stats, (MemoryContext) a->p[1], &((UnRun *) a->p[0])->doc_cache, &((UnRun *) a->p[0])->doc_cache_n, &((UnRun *) a->p[0])->doc_cache_cap, &((UnRun *) a->p[0])->doc_cache_has_tid, &((UnRun *) a->p[0])->doc_cache_last_tid, (AttrNumber) a->s[1], a->u[0])) :
				sub == 29 ? (void) (a->b[0] = sift_agg_json_payload_member((const char *) a->p[0], a->w[1], (List *) a->p[1], (MemoryContext) a->p[2], (const char **) &a->p[3], &a->w[2])) :
				sub == 30 ? (void) (a->b[0] = sift_agg_json_array_length((const char *) a->p[0], a->w[1], (MemoryContext) a->p[1], &a->i[0])) :
				sub == 31 ? sift_agg_json_array_length_raise((const char *) a->p[0], a->w[1], (MemoryContext) a->p[1]) :
				sub == 32 ? (void) (a->u[0] = (uint64) sift_agg_vec_datum((const SiftVec *) a->p[0], (uint16) a->w[1], (Oid) a->w[2], 0, &a->b[0])) :
				sub == 33 ? sift_agg_recfn_open((SiftAggRecFn *) a->p[0], (Datum) a->u[0], (MemoryContext) a->p[1], (ErrorData **) a->p[2]) :
				sub == 34 ? (void) (a->w[0] = sift_agg_recfn_next((SiftAggRecFn *) a->p[0], (MemoryContext) a->p[1], (SiftVec *) a->p[2], SIFT_VEC_LEN)) :
				sub == 35 ? (void) (a->p[0] = (void *) sift_agg_late_keep(((UnRun *) a->p[0])->probe, ((UnRun *) a->p[0])->eev, ((UnRun *) a->p[0])->st[0].rec, ((UnRun *) a->p[0])->econtext, ((UnRun *) a->p[0])->ccx, (SiftVec *) a->p[1], a->w[1], (ErrorData ***) a->p[2])) :
				sub == 36 ? (a->s[2] == -2 ? sift_un_emit_late_row(&((UnRun *) a->p[0])->em, (const SiftVec *) a->p[1], (const SiftVec *) a->p[2], a->w[1], (ErrorData *const *) a->p[3], (ErrorData *) a->p[4], (SiftUnFnAt) a->s[1]) : sift_un_emit_late_row_stage(&((UnRun *) a->p[0])->em, (const SiftVec *) a->p[1], (const SiftVec *) a->p[2], a->w[1], (ErrorData *const *) a->p[3], (ErrorData *) a->p[4], (SiftUnFnAt) a->s[1], a->s[2])) :
				sub == 37 ? sift_agg_recfn_values((SiftAggRecFn *) a->p[0], NULL, (MemoryContext) a->p[1], (SiftVec *) a->p[2], a->w[1], (ErrorData **) a->p[3]) :
				sub == 38 ? (void) (a->b[0] = sift_agg_row_test_one((SiftAggRowTests *) a->p[0], a->s[1], (const SiftVec *) a->p[1], a->w[1], (const SiftVec *) a->p[2], (const SiftVec *) a->p[3], a->w[2], (ErrorData *const *) a->p[4], a->b[0] ? (ErrorData **) a->p[5] : NULL)) :
				sub == 39 ? key_value(TEXTOID, -1, (Datum) a->u[0], (SiftColValue *) a->p[0]) :
				sub == 40 ? (void) (a->s[1] = sift_agg_elem_leaf_pred((const SiftAggXElem *) a->p[0], (const OpExpr *) a->p[1], (SiftColPred *) a->p[2], (SiftColValue *) a->p[3])) :
				sub == 41 ? (a->s[1] = (a->p[1] && !((const SiftAggExt *) a->p[0])->elem.left) ? sift_agg_star_elem_pushes((SiftAggStarRun *) a->p[1], (int *) a->p[2], (const SiftStarDim **) a->p[3], (int *) a->p[4], (SiftStarPush *) a->p[5]) : 0, (void) (a->p[0] = (void *) sift_agg_ext_required_elems((const SiftAggExt *) a->p[0], 0, &a->b[0]))) :
				sub == 42 ? (void) (a->p[0] = sift_par_unnest_new((MemoryContext) a->p[0], (const SiftParWordShape *) a->p[1], (const SiftAggPipe *) a->p[2], a->b[0], a->s[1], a->s[2], a->s[3], a->w[1])) :
				sub == 43 ? (void) (a->p[0] = sift_agg_gsink_new((MemoryContext) a->p[0], &((const SiftParWordShape *) a->p[1])->gs, a->s[1], (Size) a->u[0])) :
				sub == 44 ? (void) (a->p[0] = sift_par_arenas_create((MemoryContext) a->p[0], a->s[1], 64u << 10, (Size) a->u[0], 1u << 20)) :
				sub == 45 ? (a->b[0] = a->b[0] && !sift_agg_gsink_full((SiftAggGSink *) a->p[0]), a->b[0] ? sift_agg_gsink_drain((SiftAggGSink *) a->p[0], (void (*) (void *, const SiftParGroupRow *)) a->p[1], a->p[2]) : (void) 0) :
				(sift_f2_scan_set_scope_router((IndexScanDesc) a->p[0], (const struct SiftScopeRouter *) a->p[1]), a->p[2] ? sift_f2_par_plan_build((IndexScanDesc) a->p[0], (SiftParPlan *) a->p[2]) : sift_f2_par_plan_stream((IndexScanDesc) a->p[0], (Size) a->u[0], (SiftPlanEmit) a->p[3], a->p[4]));
		else if (w == 1)
		{
			ULateCtx	lj = {(UnRun *) a->p[0], (ErrorData *const *) a->p[2]};
			UGateRun	gr = {(SiftStatus (*) (void *, SiftErrBuf *)) a->p[3], a->p[4]};
			a->b[0] ? (((SiftAggPipeGate *) a->p[1])->raise = leaf_c_raise_read, ((SiftAggPipeGate *) a->p[1])->raise_jexpr = leaf_c_raise_jexpr, (void) (((SiftAggPipeGate *) a->p[1])->raise_arg = &lj)) : (void) 0;
			sift_agg_pipe_gated(((UnRun *) a->p[0])->pipe, (SiftAggPipeGate *) a->p[1], leaf_c_gate_tramp, &gr);
		}
		else if (w == 2)
		{
			EState	   *es = (EState *) a->p[0];
			const Param *p = (const Param *) a->p[1];
			a->b[0] = false;
			if (es && p->paramkind == PARAM_EXTERN && es->es_param_list_info)
				a->w[0] = p->paramtype, a->u[0] = (uint64) ExecEvalExpr(ExecInitExpr((Expr *) p, NULL), GetPerTupleExprContext(es), &a->b[1]), a->b[0] = true;
			else if (es && p->paramkind == PARAM_EXEC && es->es_param_exec_vals && es->es_plannedstmt && p->paramid >= 0 && p->paramid < list_length(es->es_plannedstmt->paramExecTypes))
				es->es_param_exec_vals[p->paramid].execPlan ? ExecSetParamPlan(es->es_param_exec_vals[p->paramid].execPlan, GetPerTupleExprContext(es)) : (void) 0, a->w[0] = p->paramtype, a->u[0] = (uint64) es->es_param_exec_vals[p->paramid].value, a->b[1] = es->es_param_exec_vals[p->paramid].isnull, a->b[0] = true;
		}
		else if (w == 3)
		{
			SiftAggJsonValue val = {0};
			Datum		d = 0;
			if (sub == 1)
				sift_agg_json_exception_raise((Oid) a->w[1], a->b[0], (const char *) a->p[0], a->w[2], (MemoryContext) a->p[1]);
			else if (sub == 2 || sub == 3)
				a->s[1] = (int) sift_agg_json_float_int((Oid) a->w[1], a->f[0], &d), (sub == 2 && a->s[1] == SAGG_JX_VALUE) ? (void) (a->i[0] = sift_agg_json_int((Oid) a->w[1], d)) : (void) 0;
			else if ((a->s[1] = (int) sift_agg_json_exception_read((Oid) a->w[1], a->b[0], (const char *) a->p[0], a->w[2], (MemoryContext) a->p[1], &val)) == SAGG_JX_VALUE)
				a->s[2] == SAGG_C_F64 ? (void) (a->f[0] = sift_agg_json_float((Oid) a->w[1], val.value)) : a->s[2] == SAGG_C_TEXT ? (a->p[2] = (void *) val.text, (void) (a->w[3] = val.tlen)) : (void) (a->i[0] = sift_agg_json_int((Oid) a->w[1], val.value));
		}
		else
			*a = a->b[0] ? (F2AggLeafArgs) {.p = {((const UnRun *) a->p[0])->econtext ? ((const UnRun *) a->p[0])->econtext->ecxt_estate : (((const UnRun *) a->p[0])->spec->exec && ((const UnRun *) a->p[0])->spec->exec->ps) ? ((const UnRun *) a->p[0])->spec->exec->ps->state : NULL}} : (F2AggLeafArgs) {.p = {sift_agg_member_path((const SiftAggSpec *) a->p[0], sub), (void *) sift_agg_member_numeric_match((const SiftAggSpec *) a->p[0], sub)}};
	}
	else if (op == 204)
	{
		if (w == 0)
		{
			CExprMutCtx c = {.mode = sub, .param = -1, .ok = true, .ax = (const SiftAggExt *) a->p[1], .bx = (const SiftAggExt *) a->p[2], .sc_cb = (bool (*) (void *, const SiftAggCol *, const SiftAggCol *)) a->p[3], .arg = a->p[4]};
			a->p[0] = leaf_c_expr_mut((Node *) a->p[0], &c), a->p[1] = c.plans, a->b[0] = c.ok, a->b[1] = c.unsup;
		}
		else if (w == 1)
			*a = (sub >= 1 && sub <= list_length(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans)) ? (F2AggLeafArgs) {.p = {((const Plan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->targetlist, ((const Plan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->qual, IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexqual : IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexqual : NULL, IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexqualorig : IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->recheckqual : NULL, IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexorderby : IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexorderby : NULL, IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexorderbyops : NULL}, .w = {(uint32) nodeTag(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1)), (IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), SeqScan) || IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexScan) || IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexOnlyScan)) ? rt_fetch(((const Scan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->scanrelid, ((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->rtable)->relid : InvalidOid, IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexScan) ? ((const IndexScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexid : IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexOnlyScan) ? ((const IndexOnlyScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexid : InvalidOid, IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexScan) ? (uint32) ((const IndexScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexorderdir : IsA(list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1), IndexOnlyScan) ? (uint32) ((const IndexOnlyScan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->indexorderdir : 0}, .b = {true, ((const Plan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->initPlan == NIL && bms_is_empty(((const Plan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->extParam) && !((const Plan *) list_nth(((const SiftAggState *) a->p[0])->css.ss.ps.state->es_plannedstmt->subplans, sub - 1))->parallel_aware}} : (F2AggLeafArgs) {0};
		else if (w == 2)
		{
			PlanState  *n = (PlanState *) a->p[0];
			List	   *sub_tl = NIL;
			if (IsA(n, SubqueryScanState))
			{
				if (n->qual)
					return (void) (a->b[0] = false);
				sub_tl = n->plan->targetlist, n = ((SubqueryScanState *) n)->subplan;
			}
			if (!IsA(n, CustomScanState) || n->qual || n->chgParam || strcmp(((CustomScanState *) n)->methods->CustomName, "Sift Aggregate") != 0)
				return (void) (a->b[0] = false);
			*a = (F2AggLeafArgs) {.p = {n, sub_tl, n->plan->targetlist}, .b = {true, ((SiftAggState *) n)->nsources == 1 && ((SiftAggState *) n)->sources[0].ops->jsonb && ((SiftAggState *) n)->sources[0].ops->jsonb->unnest_run == sift_agg_unnest_run}};
		}
		else if (w == 3)
			*a = (F2AggLeafArgs) {.p = {((const SiftAggState *) a->p[0])->css.ss.ps.state->es_snapshot, ((const SiftAggState *) a->p[0])->css.ss.ps.state->es_query_cxt}, .s = {((const SiftAggState *) a->p[0])->nsources > 0 ? ((const SiftAggState *) a->p[0])->sources[0].ops->zone->in_keys_max : 0}, .b = {((const SiftAggState *) a->p[0])->arm.started}};
		else
			sub == 0 ? (void) (a->b[0] = sift_agg_unique_column((Oid) a->w[1], (AttrNumber) a->s[1], (Oid) a->w[2])) :
				sub == 1 ? (void) (a->p[0] = sift_two_fold_direct_inputs((List *) a->p[0], a->s[1])) :
				sub == 2 ? (void) (a->p[0] = sift_two_fold_new((const SiftAggSpec *) a->p[0], (List *) a->p[1], (ExprContext *) a->p[2], (MemoryContext) a->p[3], (TupleDesc) a->p[4])) :
				sub == 3 ? (void) (a->p[0] = sift_agg_genkeys_new((MemoryContext) a->p[0], (const SiftAggSpec *) a->p[1], true)) :
				sub == 4 ? (void) (a->i[0] = sift_agg_genkeys_intern((SiftAggGenKeys *) a->p[0], a->s[1], (Datum) a->u[0])) :
				sub == 5 ? (void) (a->b[0] = (sift_batch_iter_init((SiftBatchIter *) a->p[3], (const SiftBatchSel *) a->p[1]), sift_agg_genkeys_slice((SiftAggGenKeys *) a->p[0], (const SiftBatchSel *) a->p[1], (SiftVec *const *) a->p[2], a->u[0], (SiftBatchIter *) a->p[3], (SiftBatchSel *) a->p[4]) && ((SiftBatchSel *) a->p[4])->n_active == ((const SiftBatchSel *) a->p[1])->n_active), a->p[0] = a->b[0] ? (void *) sift_agg_genkeys_apply((SiftAggGenKeys *) a->p[0], (const SiftBatchSel *) a->p[1], (SiftVec *const *) a->p[2], true) : NULL) :
				(a->b[0] = sift_agg_star_open(((SiftAggState *) a->p[0])->star, 0, ((SiftAggState *) a->p[0])->nsources) == SSO_SCAN && sift_agg_star_one_pass(((SiftAggState *) a->p[0])->star), a->b[0] ? sift_agg_scope_route_bind_star(((SiftAggState *) a->p[0])->spec, ((SiftAggState *) a->p[0])->sources, ((SiftAggState *) a->p[0])->nsources, ((SiftAggState *) a->p[0])->star, ((SiftAggState *) a->p[0])->css.ss.ps.state->es_snapshot, ((SiftAggState *) a->p[0])->css.ss.ps.state->es_query_cxt) : (void) 0);
	}
}
SiftStatus
sift_f2agg_leaf_c(uint32 op, F2AggLeafArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	if (op == 205)
	{
		volatile SiftStatus vst = SIFT_STATUS_OK;
		*(ErrorData **) a->p[1] = NULL;
		SIFT_PG_TRY_QUIET();
		{
			SIFT_RS_CALL(NULL, ((SiftStatus (*) (UnRun *, int, uint32, SiftErrBuf *)) a->p[2])((UnRun *) a->p[0], a->s[0], a->w[0], &_sift_eb));
		}
		SIFT_PG_CATCH_QUIET();
		{
			if (ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_DATA_EXCEPTION)
				*(ErrorData **) a->p[1] = CopyErrorData(), FlushErrorState();
			else
				vst = sift_pg_capture_error(err);
		}
		SIFT_PG_END_TRY_QUIET();
		return vst;
	}
	SIFT_HOST_TRY(err, st)
	{
		op <= 201 ? leaf_c_projsort_scope(op, a) : leaf_c_two_unnest(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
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
