/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "table/f2/ffi.h"
#include "postgres/pg_storage.h"
extern void sift_add_path(RelOptInfo *rel, Path *path);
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
#include "agg/ext.h"
#include "agg/ffi.h"
#include "agg/star/ffi.h"
#include "col/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/meta.h"
#include "col/f2/del/pend.h"
#include "col/f2/ffi.h"
#include "col/f2/cube/int.h"
#include "core/ffi.h"
#include "utils/wait_event.h"
#include "core/cachebudget.h"
#include "access/subtrans.h"
#include "access/twophase.h"
#include "commands/tablespace.h"
#include "pgstat.h"
#include "utils/syscache.h"
#include "col/f2/l0/shard_dir.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/f2/part/ffi.h"
#include "core/f2/ffi.h"
#include "core/sift.h"
#include "postgres/ffi.h"

/*
 * host_pg/f2_agg_pg_custom_scan.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf
 * dispatcher, CustomScan/ParOps tables, and external C trampolines for
 * ProjSort, Scope, TwoPreagg, Unnest, UnnestTwo, and ProjMerge.
 */
/* check-memory: allow-allocs leaf primitives follow caller MemoryContext */

static inline bool sift_agg_col_same(const SiftAggCol *a, const SiftAggCol *b) {
	return a->attno == b->attno && a->typid == b->typid && a->jleaf == b->jleaf && a->jmember == b->jmember && a->jtype == b->jtype && a->jsonb_cast == b->jsonb_cast &&
		a->jint == b->jint && a->src == b->src && a->dim == b->dim && a->slot == b->slot && a->derive == b->derive;
}
typedef struct F2sVarFind {
	int			ninputs, max_dim;
	SiftScopeDerivedInput inputs[32];
	bool		bad;
} F2sVarFind;
typedef struct ProjSortState {
	CustomScanState css;
	uint64		body[32];
} ProjSortState;
typedef struct CExprMutCtx {
	int			mode, param;
	Index		rti;
	bool		ok, unsup;
	List	   *plans;
	const SiftAggExt *ax, *bx;
	bool		(*sc_cb) (void *, const SiftAggCol *, const SiftAggCol *);
	void	   *arg;
} CExprMutCtx;
typedef struct ULateCtx {
	UnRun	   *u;
	ErrorData *const *read;
} ULateCtx;
typedef struct UGateRun {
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
extern double sift_rs_two_whole_month_days(double lo_day, double hi_day);
extern SiftStatus sift_rs_unnest_morsel_begin(const SiftAggSpec *, Relation, Relation, ScanKey, int32, Snapshot, SiftAggScanStats *, struct SiftAggStarRun *, void **, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_plan(void *, const struct SiftScopeRouter *, Size, SiftPlanEmit, void *, SiftParPlan *, bool, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_start(void *, bool (*) (void *, uint64), void *, const uint64 *, uint32, bool, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_run(void *, SiftAggGroup *, const SiftParPartHdr *, uint32, uint32, SiftErrBuf *);
extern SiftStatus sift_rs_unnest_morsel_end(void *, SiftErrBuf *);
extern void sift_agg_proj_am_explain(Relation, ExplainState *, int);
extern bool sift_agg_vet_fetch_tid(IndexFetchTableData *, Snapshot, TupleTableSlot *, uint64);
extern void sift_agg_source_enter(Relation, bool, Snapshot);
extern bool agg_query_has_rls(PlannerInfo *);
extern bool agg_rel_security_ok(PlannerInfo *, RelOptInfo *);
extern bool sift_query_touches_sift(PlannerInfo *);
#define F2C_PROJ_MAX_COLS 32
#define F2C_PTR_TRAMP(ty, rel, call) do { ty _r = NULL; SIFT_RS_CALL((rel), (call)); return _r; } while (0)
static set_rel_pathlist_hook_type prev_pathlist_hook;
extern const CustomScanMethods sift_agg_proj_sort_plan_methods;
extern const CustomPathMethods sift_agg_proj_sort_path_methods;
static Plan * ps_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans pg_attribute_unused()) {
	CustomScan *cs = makeNode(CustomScan);
	List	   *ints = linitial(best->custom_private);
	Oid			ixoid = (Oid) list_nth_int(ints, 1), doid = (Oid) llast_int(ints);
	cs->scan.plan.targetlist = tlist, cs->scan.plan.qual = extract_actual_clauses(clauses, false),
	cs->scan.scanrelid = rel->relid, cs->flags = best->flags, cs->custom_private = best->custom_private,
	cs->methods = &sift_agg_proj_sort_plan_methods;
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
static const CustomExecMethods sort_exec_methods = {.CustomName = "Sift Projection Scan",
													.BeginCustomScan = sift_rs_projsort_begin,
													.ExecCustomScan = ps_exec_cb,
													.EndCustomScan = sift_rs_projsort_end,
													.ReScanCustomScan = sift_rs_projsort_rescan,
													.ExplainCustomScan = sift_rs_projsort_explain};
SIFT_CSCAN_CREATE_STATE(sort_create_state, ProjSortState, sort_exec_methods, list_nth_int(linitial(cscan->custom_private), 4) ? &TTSOpsVirtual : list_nth_int(linitial(cscan->custom_private), 0) ? sift_f2_slot_ops() : &TTSOpsBufferHeapTuple)
const CustomPathMethods sift_agg_proj_sort_path_methods = {"Sift Projection Scan", ps_plan_path, NULL};
const CustomScanMethods sift_agg_proj_sort_plan_methods = {"Sift Projection Scan", sort_create_state};
void sift_agg_proj_sort_plan_init(void) {
	RegisterCustomScanMethods(&sift_agg_proj_sort_plan_methods);
	prev_pathlist_hook = set_rel_pathlist_hook, set_rel_pathlist_hook = sort_pathlist;
}
static const CustomExecMethods scope_exec_methods = {.CustomName = "Sift Scope Summary",
													 .BeginCustomScan = sift_rs_scope_begin,
													 .ExecCustomScan = sift_rs_scope_exec,
													 .EndCustomScan = sift_rs_scope_end,
													 .ReScanCustomScan = sift_rs_scope_rescan,
													 .ExplainCustomScan = sift_rs_scope_explain};
SIFT_CSCAN_CREATE_STATE(scope_create_state, ScopeState, scope_exec_methods, NULL)
const CustomScanMethods sift_agg_scope_plan_methods = {"Sift Scope Summary", scope_create_state};
static struct SiftAggScan *
um_begin(const SiftAggSpec *sp, Relation h, Relation idx, ScanKey k, int nk,
		 const struct SiftStoreQuals *q pg_attribute_unused(), Snapshot sn, SiftAggScanStats *st,
		 struct SiftAggStarRun *star, struct SiftAggRows *r pg_attribute_unused(),
		 SiftAggBatchFn e pg_attribute_unused(), void *ea pg_attribute_unused())
{
	F2C_PTR_TRAMP(struct SiftAggScan *, idx,
				  sift_rs_unnest_morsel_begin(sp, h, idx, k, nk, sn, st, star, (void **) &_r, &_sift_eb));
}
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
	for (int i = 0; i < f->ninputs; i++) {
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
	if (c->mode == 0 && IsA(n, Var)) {
		Var		   *v = copyObject(castNode(Var, n));
		if (v->varno != INDEX_VAR)
			c->rti = c->rti ? c->rti : v->varno, c->ok &= v->varlevelsup == 0 && v->varno == c->rti && v->varno > 0 && !IS_SPECIAL_VARNO(v->varno), v->varno = 1;
		return (v->varnosyn = v->varattnosyn = 0, (Node *) v);
	}
	if (c->mode == 1 && IsA(n, SubPlan)) {
		SubPlan    *sp = copyObject(castNode(SubPlan, n));
		if (c->param >= 0 || list_length(sp->paramIds) != 1)
			return (c->unsup = true, n);
		c->plans = lappend_int(c->plans, sp->plan_id), c->param = linitial_int(sp->paramIds);
		sp->testexpr = leaf_c_expr_mut(sp->testexpr, c);
		return (c->param = -1, sp->paramIds = list_make1_int(0), sp->plan_id = 0, sp->plan_name = NULL, (Node *) sp);
	}
	if (c->mode == 1 && IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC && ((Param *) n)->paramid == c->param) {
		Param	   *p = copyObject(castNode(Param, n));
		return (p->paramid = 0, (Node *) p);
	}
	if ((c->mode == 2 || c->mode == 3) && IsA(n, Var)) {
		Var		   *v = castNode(Var, n);
		if (c->mode == 2 && (v->varattno <= 0 || v->varattno > c->ax->nrcol))
			return (c->ok = false, n);
		for (int i = 0; c->mode == 2 ? (i < c->bx->nrcol) : (v->varattno > 0 && v->varattno <= c->bx->nrcol && i < v->varattno - 1); i++) {
			if (c->mode == 2 ? c->sc_cb(c->arg, &c->ax->rcol[v->varattno - 1], &c->bx->rcol[i]) : sift_agg_col_same(&c->bx->rcol[v->varattno - 1], &c->bx->rcol[i])) {
				Var		   *o = copyObject(v);
				return (o->varattno = i + 1, (Node *) o);
			}
		}
		return (c->mode == 2 ? (c->ok = false) : false, n);
	}
	return expression_tree_mutator(n, leaf_c_expr_mut, c);
}
static void leaf_c_raise_read(const void *arg, int col) { sift_error_throw(((const ULateCtx *) arg)->read[col]); }
static Node * leaf_c_late_je_mut(Node *n, const ULateCtx *lj) {
	if (!n)
		return NULL;
	if (IsA(n, Var)) {
		int			sl = lj->u->pipe->rslot[((const Var *) n)->varattno - 1];
		const UnCol *c = (sl >= 0 && sl < lj->u->ncols) ? &lj->u->cols[sl] : NULL;
		const char *pay = NULL;
		uint32		len = 0;
		if (c && c->member && c->length && lj->read[sl]) {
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
		if (has) {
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
#include "postgres/ffi.h"

SiftStatus
sift_pg_f2exec_limit_or(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, uint64 *u_0,
						uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, int32 *s_0, bool *b_0,
						bool *b_1, bool *b_2, bool *b_3, bool *b_4, double *f_0, double *f_1, double *f_2,
						double *f_3, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(({
		void *result_p0 = ((PlannerInfo *) (*p_0))->parse->limitCount;
		void *result_p1 = ((PlannerInfo *) (*p_0))->parse->limitOffset;
		void *result_p2 = ((PlannerInfo *) (*p_0))->query_pathkeys;
		void *result_p3 = ((RelOptInfo *) (*p_1))->baserestrictinfo;
		void *result_p4 = ((RelOptInfo *) (*p_1))->reltarget;
		void *result_p5 = ((RelOptInfo *) (*p_1))->reltarget->exprs;
		uint32 result_w0 = ((RangeTblEntry *) (*p_2))->relid;
		uint32 result_w1 = ((RelOptInfo *) (*p_1))->pages;
		uint32 result_w2 = (uint32) sift_limit_or(proj_cols, F2C_PROJ_MAX_COLS);
		uint32 result_w3 = ((RelOptInfo *) (*p_1))->reltablespace;
		uint32 result_w4 =
			(uint32) (((PlannerInfo *) (*p_0))->parse->commandType == CMD_SELECT &&
					  !((PlannerInfo *) (*p_0))->parse->hasAggs &&
					  !((PlannerInfo *) (*p_0))->parse->hasWindowFuncs &&
					  !((PlannerInfo *) (*p_0))->parse->hasTargetSRFs &&
					  !((PlannerInfo *) (*p_0))->parse->groupClause &&
					  !((PlannerInfo *) (*p_0))->parse->distinctClause &&
					  !((PlannerInfo *) (*p_0))->parse->setOperations &&
					  !agg_query_has_rls((PlannerInfo *) (*p_0)) && !((PlannerInfo *) (*p_0))->parse->rowMarks &&
					  IS_SIMPLE_REL((RelOptInfo *) (*p_1)) &&
					  bms_equal(((PlannerInfo *) (*p_0))->all_baserels,
								((RelOptInfo *) (*p_1))->reloptkind == RELOPT_OTHER_MEMBER_REL
									? ((RelOptInfo *) (*p_1))->top_parent_relids
									: ((RelOptInfo *) (*p_1))->relids) &&
					  !((RelOptInfo *) (*p_1))->lateral_relids &&
					  ((RangeTblEntry *) (*p_2))->rtekind == RTE_RELATION &&
					  ((RangeTblEntry *) (*p_2))->relkind == RELKIND_RELATION && !((RangeTblEntry *) (*p_2))->inh &&
					  !((RangeTblEntry *) (*p_2))->tablesample &&
					  agg_rel_security_ok((PlannerInfo *) (*p_0), (RelOptInfo *) (*p_1)));
		int32 result_s0 = (int32) ((RelOptInfo *) (*p_1))->relid;
		double result_f0 = ((RelOptInfo *) (*p_1))->rows;
		double result_f1 = ((RelOptInfo *) (*p_1))->tuples;
		double result_f2 = ((RelOptInfo *) (*p_1))->allvisfrac;
		double result_f3 = cpu_operator_cost;
		uint64 result_u0 = (uint64) (uintptr_t) &cpu_tuple_cost;
		bool result_b0 = ((PlannerInfo *) (*p_0))->query_pathkeys != NIL;
		bool result_b1 = ((PlannerInfo *) (*p_0))->query_pathkeys == ((PlannerInfo *) (*p_0))->sort_pathkeys;
		bool result_b2 = ((PlannerInfo *) (*p_0))->parse->limitCount != NULL;
		bool result_b3 = ((PlannerInfo *) (*p_0))->parse->limitOffset != NULL;
		bool result_b4 = ((PlannerInfo *) (*p_0))->parse->limitOption == LIMIT_OPTION_COUNT;
		(*b_0) = result_b0;
		(*b_1) = result_b1;
		(*b_2) = result_b2;
		(*b_3) = result_b3;
		(*b_4) = result_b4;
		(*f_0) = result_f0;
		(*f_1) = result_f1;
		(*f_2) = result_f2;
		(*f_3) = result_f3;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*s_0) = result_s0;
		(*u_0) = result_u0;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(*w_2) = result_w2;
		(*w_3) = result_w3;
		(*w_4) = result_w4;
		(void) 0;
	}));
}
SiftStatus sift_pg_f2exec_pathkey_sortop(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const PathKey *pk = (const PathKey *) (*p_2);
		const EquivalenceClass *ec = pk->pk_eclass;
		const EquivalenceMember *only = NULL;
		foreach_node(EquivalenceMember, em, ec->ec_has_volatile ? NIL : ec->ec_members)
		{
			if (em->em_is_child)
				continue;
			if (only) {
				only = NULL;
				break;
			}
			only = em;
		}
		(*b_0) = only != NULL;
		if (only) {
			RelOptInfo *rl = (RelOptInfo *) (*p_1);
			({
				void *result_p0 =
					rl->reloptkind == RELOPT_OTHER_MEMBER_REL
						? adjust_appendrel_attrs_multilevel(
							  (PlannerInfo *) (*p_0), (Node *) only->em_expr, rl,
							  find_base_rel((PlannerInfo *) (*p_0), bms_singleton_member(rl->top_parent_relids)))
						: (Node *) only->em_expr;
				uint32 result_w0 = ec->ec_collation;
				uint32 result_w1 = sift_pathkey_sortop(pk, only->em_datatype);
				uint32 result_w2 = pk->pk_opfamily;
				int32 result_s0 = (int32) rl->relid;
				bool result_b0 = true;
				bool result_b1 = sift_pathkey_descending(pk);
				bool result_b2 = pk->pk_nulls_first;
				(*b_0) = result_b0;
				(*b_1) = result_b1;
				(*b_2) = result_b2;
				(*p_0) = result_p0;
				(*p_1) = 0;
				(*p_2) = 0;
				(*s_0) = result_s0;
				(*w_0) = result_w0;
				(*w_1) = result_w1;
				(*w_2) = result_w2;
				(void) 0;
			});
		}
	); }
SiftStatus sift_pg_f2exec_make_node(void *p_0, void *p_1, void *p_2, double f_0, double f_1, double f_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(CustomPath *cp = makeNode(CustomPath);
				  cp->path.pathtype = T_CustomScan, cp->path.parent = (RelOptInfo *) p_1,
				  cp->path.pathtarget = ((RelOptInfo *) p_1)->reltarget,
				  cp->path.pathkeys = ((PlannerInfo *) p_0)->query_pathkeys, cp->path.rows = f_0,
				  cp->path.startup_cost = f_1, cp->path.total_cost = f_2,
				  cp->methods = &sift_agg_proj_sort_path_methods, cp->custom_private = (List *) p_2,
				  sift_add_path((RelOptInfo *) p_1, &cp->path);
	); }
SiftStatus sift_pg_f2exec_scan_key_entry_initialize(void *p_0, uint64 u_0, uint32 w_1, uint32 w_2, uint32 w_3, int32 s_0, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(ScanKeyEntryInitialize((ScanKey) p_0, s_0, (AttrNumber) s_1, (StrategyNumber) s_2, (Oid) w_1,
										 (Oid) w_2, (RegProcedure) w_3, (Datum) u_0));
}
SiftStatus sift_pg_f2exec_clauselist_selectivity(void *p_0, void *p_1, void *p_2, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*f_0) = clauselist_selectivity((PlannerInfo *) p_0, (List *) p_1,
														  ((RelOptInfo *) p_2)->relid, JOIN_INNER, NULL)));
}
SiftStatus sift_pg_f2exec_min(void *p_0, void *p_1, void *p_2, double *f_0, double *f_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*f_0) = Min(index_pages_fetched((*f_0),
												   (BlockNumber) Min((double) ((RelOptInfo *) p_1)->pages,
																	 Max(((PlannerInfo *) p_0)->total_table_pages +
																			 (double) ((IndexOptInfo *) p_2)->pages,
																		 1.0)),
												   (double) ((IndexOptInfo *) p_2)->pages, (PlannerInfo *) p_0),
							   Max((double) ((RelOptInfo *) p_1)->pages, 1.0)),
				  get_tablespace_page_costs(((RelOptInfo *) p_1)->reltablespace, f_1, NULL));
}
SiftStatus sift_pg_f2exec_contain_volatile_functions(void **p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = !(((const RestrictInfo *) (*p_0))->pseudoconstant ||
							 ((const RestrictInfo *) (*p_0))->security_level > 0 ||
							 contain_volatile_functions((Node *) ((const RestrictInfo *) (*p_0))->clause)),
				  (void) ((*p_0) = ((const RestrictInfo *) (*p_0))->clause));
}
SiftStatus sift_pg_f2exec_planner_rt_fetch(void **p_0, void **p_1, void **p_2, void **p_3, uint32 *w_0, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) ? ({
			void *result_p0 = ((const IndexOptInfo *) (*p_2))->indpred;
			(*b_0) = 0;
			(*p_0) = result_p0;
			(*p_1) = 0;
			(*p_2) = 0;
			(*p_3) = 0;
			(*s_0) = 0;
			(*w_0) = 0;
			(void) 0;
		})
					   : ({
							 void *result_p0 = NULL;
							 void *result_p1 = (*p_1);
							 void *result_p2 = ((RelOptInfo *) (*p_1))->reltarget->exprs;
							 void *result_p3 = ((RelOptInfo *) (*p_1))->baserestrictinfo;
							 uint32 result_w0 =
								 planner_rt_fetch(((RelOptInfo *) (*p_1))->relid, (PlannerInfo *) (*p_0))->relid;
							 int32 result_s0 = (int32) ((RelOptInfo *) (*p_1))->relid;
							 (*b_0) = 0;
							 (*p_0) = result_p0;
							 (*p_1) = result_p1;
							 (*p_2) = result_p2;
							 (*p_3) = result_p3;
							 (*s_0) = result_s0;
							 (*w_0) = result_w0;
							 (void) 0;
						 })));
}
SiftStatus sift_pg_f2exec_custom_private(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((CustomScan *) ((CustomScanState *) (*p_0))->ss.ps.plan)->custom_private;
		void *result_p1 = ((CustomScanState *) (*p_0))->ss.ss_ScanTupleSlot;
		void *result_p2 = ((CustomScanState *) (*p_0))->ss.ps.state->es_snapshot;
		void *result_p3 = ((CustomScanState *) (*p_0))->ss.ss_currentRelation;
		void *result_p4 = ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext;
		void *result_p5 = ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext
							  ? ((CustomScanState *) (*p_0))->ss.ps.ps_ExprContext->ecxt_per_tuple_memory
							  : NULL;
		void *result_p6 = ((CustomScanState *) (*p_0))->ss.ps.state->es_query_cxt;
		void *result_p7 = ((CustomScanState *) (*p_0))->ss.ps.qual;
		void *result_p8 = &((ProjSortState *) (*p_0))->body;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*p_6) = result_p6;
		(*p_7) = result_p7;
		(*p_8) = result_p8;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2exec_table_beginscan(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_table_beginscan((Relation) (*p_0), (Snapshot) p_1, 0, NULL))); }
SiftStatus sift_pg_f2exec_table_scan_getnextslot(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = table_scan_getnextslot((TableScanDesc) p_0, ForwardScanDirection, (TupleTableSlot *) p_1))); }
SiftStatus sift_pg_f2exec_table_endscan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(table_endscan((TableScanDesc) p_0)); }
SiftStatus sift_pg_f2exec_table_index_fetch_begin(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_table_index_fetch_begin((Relation) (*p_0)))); }
SiftStatus sift_pg_f2exec_table_index_fetch_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(table_index_fetch_end((IndexFetchTableData *) p_0)); }
SiftStatus sift_pg_f2exec_agg_vet_fetch_tid(void *p_0, void *p_1, void *p_2, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_vet_fetch_tid((IndexFetchTableData *) p_0, (Snapshot) p_1,
														  (TupleTableSlot *) p_2, u_0)));
}
SiftStatus sift_pg_f2exec_agg_source_enter(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_source_enter((Relation) p_0, b_0, (Snapshot) p_1)); }
SiftStatus sift_pg_f2exec_cscan_rescan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cscan_rescan((CustomScanState *) p_0)); }
SiftStatus
sift_pg_f2exec_tuplesort_begin_heap(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, int32 s_2,
									SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*p_0) = tuplesort_begin_heap((TupleDesc) (*p_0), s_1, (AttrNumber *) p_1, (Oid *) p_2,
														(Oid *) p_3, (bool *) p_4, s_2 > 0 ? s_2 : work_mem, NULL,
														TUPLESORT_ALLOWBOUNDED)));
}
SiftStatus sift_pg_f2exec_tuplesort_set_bound(void *p_0, int64 i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_set_bound((Tuplesortstate *) p_0, i_0)); }
SiftStatus sift_pg_f2exec_tuplesort_puttupleslot(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_puttupleslot((Tuplesortstate *) p_0, (TupleTableSlot *) p_1)); }
SiftStatus sift_pg_f2exec_tuplesort_performsort(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_performsort((Tuplesortstate *) p_0)); }
SiftStatus sift_pg_f2exec_tuplesort_gettupleslot(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = tuplesort_gettupleslot((Tuplesortstate *) p_0, true, false, (TupleTableSlot *) p_1, NULL))); }
SiftStatus sift_pg_f2exec_tuplesort_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_end((Tuplesortstate *) p_0)); }
SiftStatus sift_pg_f2exec_table_slot_create(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = table_slot_create((Relation) (*p_0), NULL))); }
SiftStatus sift_pg_f2exec_make_single_tuple_table_slot(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = b_0 ? MakeSingleTupleTableSlot((TupleDesc) (*p_0), &TTSOpsMinimalTuple)
									   : MakeSingleTupleTableSlot((TupleDesc) (*p_0), &TTSOpsVirtual)));
}
SiftStatus sift_pg_f2exec_exec_drop_single_tuple_table_slot(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecDropSingleTupleTableSlot((TupleTableSlot *) p_0)); }
SiftStatus sift_pg_f2exec_exec_copy_slot(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(ExecCopySlot(p_0, p_1),
					b_0 ? (void) (((TupleTableSlot *) p_0)->tts_tid = ((TupleTableSlot *) p_1)->tts_tid) : (void) 0);
	); }
SiftStatus sift_pg_f2exec_tts_ops_eq(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((TupleTableSlot *) p_0)->tts_ops == ((TupleTableSlot *) p_1)->tts_ops)); }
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
SiftStatus sift_pg_f2exec_custom_private_200_11(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, SiftErrBuf *err) {
	return sift_pg_f2exec_custom_private(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, err);
}
SiftStatus sift_pg_f2exec_spec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(({
		void *result_p0 = &((ScopeState *) (*p_0))->spec;
		void *result_p1 = ((ScopeState *) (*p_0))->css.custom_ps;
		void *result_p2 = ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_exprs;
		void *result_p3 = ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_scan_tlist;
		void *result_p4 = ((ScopeState *) (*p_0))->css.ss.ps.ps_ExprContext;
		void *result_p5 =
			((ScopeState *) (*p_0))->css.ss.ps.state ? ((ScopeState *) (*p_0))->css.ss.ps.state->es_snapshot : NULL;
		void *result_p6 = &((ScopeState *) (*p_0))->css.ss.ps;
		void *result_p7 = ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_private;
		void *result_p8 = ((ScopeState *) (*p_0))->css.ss.ss_ScanTupleSlot;
		void *result_p9 = ((ScopeState *) (*p_0))->css.ss.ps.ps_ProjInfo
							  ? ((ScopeState *) (*p_0))->css.ss.ps.ps_ProjInfo->pi_state.resultslot
							  : ((ScopeState *) (*p_0))->css.ss.ss_ScanTupleSlot;
		uint64 result_u0 = (uint64) (uintptr_t) &((ScopeState *) (*p_0))->xs;
		uint64 result_u1 =
			(uint64) (uintptr_t) ((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_plans;
		int32 result_s0 = list_length(((ScopeState *) (*p_0))->css.custom_ps);
		int32 result_s1 = list_length(((CustomScan *) ((ScopeState *) (*p_0))->css.ss.ps.plan)->custom_exprs);
		bool result_b0 = ((ScopeState *) (*p_0))->css.ss.ps.instrument != NULL;
		(*b_0) = result_b0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*p_6) = result_p6;
		(*p_7) = result_p7;
		(*p_8) = result_p8;
		(*p_9) = result_p9;
		(*s_0) = result_s0;
		(*s_1) = result_s1;
		(*u_0) = result_u0;
		(*u_1) = result_u1;
		(void) 0;
	}));
}
SiftStatus sift_pg_f2exec_entity(void *p_0, void *p_1, void **p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftF2Scope *sc = (const SiftF2Scope *) p_0;
		const SiftF2ScopeParts *p = sc ? (const SiftF2ScopeParts *) sc->entity.arg : NULL;
		const void **ptrs = (const void **) p_1;
		int32 *ints = (int32 *) p_3;
		memset(ptrs, 0, 15 * sizeof(void *)), memset((*p_2), 0, sizeof(SiftScopeShape)),
		memset(ints, 0, 4 * sizeof(int32));
		if (sc) ptrs[0] = &sc->meta, ptrs[1] = &sc->entity, ptrs[2] = sc->entity.arg, ptrs[3] = sc->rel,
		ptrs[4] = sc->summary, ptrs[5] = sc->heap, ptrs[6] = sc->snap, ptrs[7] = sc->changed,
		ptrs[8] = sc->patched_leaves, ints[0] = (int32) sc->nchanged, ints[1] = sc->dset_filter_meas,
		ints[2] = sc->member_leaf,
		ints[3] = (int32) ((sc->entity.added_cube ? 1U : 0U) | (sc->entity.members_cubes ? 2U : 0U) |
						   (sc->entity.member_cube ? 4U : 0U) | (p && p->any_dirty ? 8U : 0U) |
						   (p && p->need_summary_excl ? 16U : 0U)),
		p ? (ptrs[9] = p->added, ptrs[10] = p->gone,
			 p->sc ? (*(SiftScopeShape *) (*p_2) = p->sc->shape, (void) (ptrs[11] = p->sc->bin_cut)) : (void) 0,
			 p->added ? (ptrs[12] = &p->added->rows, ptrs[13] = p->added->member,
						 (void) (ptrs[14] = p->added->run_first))
					  : (void) 0)
		  : (void) 0;
	); }
SiftStatus sift_pg_f2exec_pg_try(void **p_0, void *p_1, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
	); }
SiftStatus sift_pg_f2exec_exec_proc_node(void **p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = ExecProcNode((PlanState *) (*p_0)), (void) ((*b_0) = TupIsNull((TupleTableSlot *) (*p_0)))); }
SiftStatus sift_pg_f2exec_exec_re_scan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecReScan((PlanState *) p_0)); }
SiftStatus sift_pg_f2exec_exec_end_node(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecEndNode((PlanState *) p_0)); }
SiftStatus sift_pg_f2exec_exec_init_expr(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ExecInitExpr((Expr *) (*p_0), (PlanState *) p_1))); }
SiftStatus sift_pg_f2exec_exec_eval_expr_switch_context(void *p_0, void *p_1, void *p_2, uint64 *u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*u_0) = (uint64) ExecEvalExprSwitchContext(
					(ExprState *) p_0, p_1 ? (ExprContext *) p_1 : ((PlanState *) p_2)->ps_ExprContext, b_0)));
}
SiftStatus sift_pg_f2exec_exec_get_result_type(void **p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = ExecGetResultType((PlanState *) (*p_0)), (void) ((*s_1) = (*p_0) ? ((TupleDesc) (*p_0))->natts : 0)); }
SiftStatus sift_pg_f2exec_slot_getattr(void *p_0, void **p_1, uint64 *u_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) slot_getattr((TupleTableSlot *) p_0, (AttrNumber) s_1, b_0),
				  (void) ((*p_1) = ((TupleTableSlot *) p_0)->tts_tupleDescriptor));
}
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
SiftStatus sift_pg_f2exec_tts_values(void **p_0, void **p_1, void **p_2, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((TupleTableSlot *) (*p_0))->tts_values;
		void *result_p1 = ((TupleTableSlot *) (*p_0))->tts_isnull;
		void *result_p2 = ((TupleTableSlot *) (*p_0))->tts_tupleDescriptor;
		int32 result_s0 = ((TupleTableSlot *) (*p_0))->tts_tupleDescriptor->natts;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*s_0) = result_s0;
		(void) 0;
	})));
}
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
SiftStatus sift_pg_f2exec_agg_scope_repair_reason(void **p_0, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = (void *) (sift_scope_xs.fallback
									   ? sift_scope_xs.fallback
									   : sift_agg_scope_repair_reason(b_0, b_1, sift_scope_xs.delta.updates > 0))));
}
SiftStatus sift_pg_f2exec_agg_scope_const_lists_equal(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_scope_const_lists_equal((const List *) p_0, (const List *) p_1))); }
SiftStatus sift_pg_f2exec_scope_key_code(void *p_0, int64 *i_0, uint64 u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = sift_scope_key_code((Oid) w_1, (SiftKeyMap *) p_0, (Datum) u_0))); }
SiftStatus sift_pg_f2exec_scope_key_datum(void *p_0, int64 i_0, uint64 *u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_scope_key_datum((Oid) w_1, (SiftKeyMap *) p_0, i_0))); }
SiftStatus sift_pg_f2exec_es_snapshot(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((EState *) p_0)->es_snapshot && ((EState *) p_0)->es_snapshot->curcid > FirstCommandId)); }
SiftStatus sift_pg_f2exec_f2s_find_var_walk(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(memset(p_1, 0, sizeof(F2sVarFind)), (void) f2s_find_var_walk((Node *) p_0, (F2sVarFind *) p_1)); }
SiftStatus sift_pg_f2exec_custom_ps(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((CustomScanState *) p_0)->custom_ps = (List *) p_1)); }
SiftStatus sift_pg_f2exec_members_cubes(void *p_0, void *p_1, void *p_2, void *p_3, int64 i_1, int64 i_2, uint32 w_1, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = b_0, .hi_open = b_1, .lo = i_1, .hi = i_2};
		sc->entity.members_cubes(p, (const int64 *) p_1, w_1, sp, (SiftScopeCubeAcc *) p_2, (bool *) p_3);
	); }
SiftStatus sift_pg_f2exec_member_cube(void *p_0, void *p_1, int64 i_0, int64 i_1, int64 i_2, bool *b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = (*b_0), .hi_open = b_1, .lo = i_1, .hi = i_2};
		(void) ((*b_0) = sc->entity.member_cube(p, i_0, sp, (SiftScopeCubeAcc *) p_1));
	); }
SiftStatus sift_pg_f2exec_added_cube(void *p_0, void *p_1, int64 i_0, int64 i_1, int64 i_2, bool *b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = (*b_0), .hi_open = b_1, .lo = i_1, .hi = i_2};
		(void) ((*b_0) = sc->entity.added_cube(p, i_0, sp, (SiftScopeCubeAcc *) p_1));
	); }
SiftStatus sift_pg_f2exec_part_dirty(void *p_0, int64 i_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		(void) ((*b_0) = sc->entity.part_dirty(p, (uint64) i_0));
	); }
SiftStatus sift_pg_f2exec_dead_count(void *p_0, void *p_1, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		(void) ((*w_0) = sc->entity.dead_count(p, w_1, (uint32 *) p_1));
	); }
SiftStatus sift_pg_f2exec_dead_rows(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		sc->entity.dead_rows(p, w_1, (SiftScopeRows *) p_1, (const SiftScopeDictMap **) p_2);
	); }
SiftStatus sift_pg_f2exec_f2s_key_runs(void **p_0, int64 i_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) (*p_0);
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;

		(void) ((*p_0) = sift_f2s_key_runs(p, p->added, i_0, w_0));
	); }
SiftStatus sift_pg_f2exec_f2s_rowset_member_sink(void *p_0, void *p_1, int64 i_0, int64 i_1, int64 i_2, uint32 w_1, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;
		SiftF2ScopeParts *p = sc ? (SiftF2ScopeParts *) sc->entity.arg : NULL;
		SiftScopeSpan sp = {.all = b_0, .hi_open = b_1, .lo = i_1, .hi = i_2};
		sift_f2s_rowset_member_sink(w_1 == 0 ? p->gone : p->added, i_0, sp, &(SiftF2sSink) {.shape = ((SiftScopeCubeAcc *) p_1)->shape, .bin_cut = p->sc->bin_cut, .one = (SiftScopeCubeAcc *) p_1});
	); }
SiftStatus sift_pg_f2exec_slc_read_header(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		(void) ((*b_0) = sift_slc_read_header(&sc->meta.list_cube, (SiftScopeListCubeHdr *) p_1, (SiftScopeListCubeGroup *) p_2));
	); }
SiftStatus sift_pg_f2exec_slc_read_dict(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		sift_slc_read_dict(&sc->meta.list_cube, (const SiftScopeListCubeHdr *) p_1, (uint32 **) p_2, (char **) p_3);
	); }
SiftStatus sift_pg_f2exec_slc_read_key(void *p_0, void *p_1, void *p_2, int64 i_0, uint32 *w_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		(void) ((*b_0) = sift_slc_read_key(&sc->meta.list_cube, (const SiftScopeListCubeHdr *) p_1, i_0, (SiftScopeListCubeCell **) p_2, w_0));
	); }
SiftStatus sift_pg_f2exec_scope_bytes_read(void *p_0, void *p_1, int64 i_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		sift_scope_bytes_read(&sc->meta.list_cube, (uint64) i_0, (uint64) w_1, p_1);
	); }
SiftStatus sift_pg_f2exec_f2_scope_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		sift_f2_scope_close(sc);
	); }
SiftStatus sift_pg_f2exec_f2_scope_need(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		(void) (*(SiftScopeNeedMask *) (*p_1) = sift_f2_scope_need(sc));
	); }
SiftStatus sift_pg_f2exec_f2_scope_rings(void *p_0, int64 i_0, uint32 *w_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Scope *sc = (SiftF2Scope *) p_0;

		((*b_0) = sift_f2_scope_rings(sc), (void) ((*w_0) = (uint32) ((*b_0) ? sift_f2_scope_ring_of(sc, (int32) i_0) : -1)));
	); }
SiftStatus sift_pg_f2exec_agg_range_join_periods(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, double *f_0, double *f_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_range_join_periods((PlannerInfo *) p_0, (RelOptInfo *) p_1,
															   (const SiftAggSpec *) p_2, (AttrNumber *) p_3,
															   leaf_c_wmd_cb, NULL, f_0, f_1)));
}
SiftStatus sift_pg_f2exec_agg_pipe_gated(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ULateCtx	lj = {(UnRun *) p_0, (ErrorData *const *) p_2};
		UGateRun	gr = {(SiftStatus (*) (void *, SiftErrBuf *)) p_3, p_4};
		b_0 ? (((SiftAggPipeGate *) p_1)->raise = leaf_c_raise_read, ((SiftAggPipeGate *) p_1)->raise_jexpr = leaf_c_raise_jexpr, (void) (((SiftAggPipeGate *) p_1)->raise_arg = &lj)) : (void) 0;
		sift_agg_pipe_gated(((UnRun *) p_0)->pipe, (SiftAggPipeGate *) p_1, leaf_c_gate_tramp, &gr);
	); }
SiftStatus sift_pg_f2exec_leaf_c_expr_mut(void **p_0, void **p_1, void *p_2, void *p_3, void *p_4, int32 s_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		CExprMutCtx c = {.mode = s_0, .param = -1, .ok = true, .ax = (const SiftAggExt *) (*p_1), .bx = (const SiftAggExt *) p_2, .sc_cb = (bool (*) (void *, const SiftAggCol *, const SiftAggCol *)) p_3, .arg = p_4};
		(*p_0) = leaf_c_expr_mut((Node *) (*p_0), &c), (*p_1) = c.plans, (*b_0) = c.ok, (*b_1) = c.unsup;
	); }

/* ---- Irreducible external C trampolines (TwoPreagg / Unnest / UnnestTwo / ProjMerge) ---- */
typedef struct SiftProjMerge SiftProjMerge;
typedef struct SiftProjStream {
	bool		(*next) (void *arg, uint64 *tid, const SiftCell **row);
	void	   *arg;
} SiftProjStream;
extern void sift_rs_proj_merge_push(SiftProjMerge *, SiftProjStream, uint64, const SiftCell *);
extern int	sift_rs_proj_merge_step(SiftProjMerge *, SiftProjStream *);
extern void sift_rs_proj_merge_advance(SiftProjMerge *, bool, uint64, const SiftCell *);
extern bool sift_rs_proj_merge_take(SiftProjMerge *, uint64 *, const SiftCell **);
void sift_proj_merge_add(SiftProjMerge *m, SiftProjStream s) {
	uint64		tid = 0;
	const SiftCell *row = NULL;
	s.next(s.arg, &tid, &row) ? sift_rs_proj_merge_push(m, s, tid, row) : (void) 0;
}
bool
sift_proj_merge_next(SiftProjMerge *m, uint64 *tid, const SiftCell **row)
{
	SiftProjStream src = {0};
	int			act;

	while ((act = sift_rs_proj_merge_step(m, &src)) > 1) {
		uint64		ntid = 0;
		const SiftCell *nrow = NULL;
		bool		has_next = src.next(src.arg, &ntid, &nrow);

		sift_rs_proj_merge_advance(m, has_next, ntid, nrow);
	}
	return act == 1 && sift_rs_proj_merge_take(m, tid, row);
}

void sift_cd_pg_stage_fields(SiftTxnStage *stage, bool set_cache, void *cache, void **cd, const void **host, uint64 *part_id) {
	if (set_cache)
		stage->cd_cache = cache;
	if (cd)
		*cd = stage->cd_cache;
	if (host)
		*host = stage->host_stage;
	if (part_id)
		*part_id = stage->routing.entry.part_id;
}
SiftStatus sift_cd_pg_stage_peek_route(Relation rel, SiftTxnStage *stage, const uint8 *key, SiftErrBuf *err) { SIFT_LEAF_TRY((void) sift_plan_cache_peek_route(rel, key, &stage->routing)); }
SiftStatus sift_cd_pg_upd_tuple_info(const SiftF2DiffEnv *env, HeapTuple oldt, HeapTuple newt, Relation *index, uint64 *tid, bool *all_keys, TransactionId *xid, CommandId *cmax, bool *sub, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*index = env->index;
		*tid = sift_f2_tid(&newt->t_self);
		*all_keys = IndexRelationGetNumberOfKeyAttributes(env->index) == IndexRelationGetNumberOfAttributes(env->index);
		*sub = GetCurrentTransactionNestLevel() > 1;
		*xid = GetCurrentTransactionId();
		*cmax = HeapTupleHeaderGetCmax(oldt->t_data);
	); }
uint64 sift_cd_pg_top_xid(void) { return U64FromFullTransactionId(GetTopFullTransactionIdIfAny()); }
SiftStatus sift_cd_pg_tmp_open(File *fd, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PrepareTempTablespaces();
		*fd = OpenTemporaryFile(false);
	); }
SiftStatus sift_cd_pg_tmp_close(File *fd, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (*fd >= 0) {
			FileClose(*fd);
			*fd = -1;
		}
	); }
SiftStatus sift_cd_pg_tmp_read(File fd, void *buf, int64 off, int64 *nread, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ssize_t r = FileRead(fd, buf, BLCKSZ, (off_t) off, WAIT_EVENT_BUFFILE_READ);
		if (r < 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read validation remaps: %m")));
		*nread = (int64) r;
	); }
SiftStatus sift_cd_pg_tmp_write(File fd, void *buf, int64 off, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (FileWrite(fd, buf, BLCKSZ, (off_t) off, WAIT_EVENT_BUFFILE_WRITE) != BLCKSZ)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write validation remaps: %m")));
	); }
SiftStatus sift_cd_pg_l0_scan_try(Relation index, uint32 part_id, BlockNumber head, void (*page)(void *, BlockNumber, const char *), void (*after_page)(void *, BlockNumber), void *arg, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftHrefIo io;
		SiftL0ScanVisitor v = {.page = page, .after_page = after_page, .ctx = arg};
		sift_href_io_init(&io, index, part_id);
		sift_l0_scan(&io.io, head, &v, true);
	); }
void sift_cd_pg_validate_consts(uint64 *tuples, int *worker, Size *kb) {
	*tuples = (uint64) MaxHeapTuplesPerPage;
	*worker = ParallelWorkerNumber;
	*kb = (uint64) sift_limit_or(validation_tid_kb, 32);
}
const SiftF2Rel *sift_cd_pg_diff_env_info(const SiftF2DiffEnv *env, Relation *index, const SiftF2KeyRange **range) {
	*index = env->index;
	*range = env->range;
	return env->f;
}
const char *sift_cd_pg_rel_name(Relation rel) { return RelationGetRelationName(rel); }
SiftStatus sift_cd_pg_corrupt_try(Relation rel, const char *msg, uint64 part_id, bool has_part, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (has_part)
			SIFT_CORRUPT((Relation) rel, "%s (partition %llu).", (const char *) msg, (unsigned long long) part_id);
		else
			SIFT_CORRUPT((Relation) rel, "%s", (const char *) msg);
	); }
void sift_cd_pg_locate_gate(void) { SIFT_F2_GATE(SIFT_F2_GATE_CD_LOCATE); }
void sift_cd_pg_moved_gate(void) { SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_MOVED); }
void sift_scan_pg_set(F2Scan *s, int field, uintptr_t val) {
	if (field == 0)
		s->collected = val != 0;
	else if (field == 1)
		s->tids_unneeded = val != 0;
	else if (field == 2)
		s->part = (const SiftPartDesc *) val;
	else if (field == 3)
		s->cands = (const struct SiftPointCands *) val;
	else if (field == 4)
		s->caller_cx = (MemoryContext) val;
	else if (field == 5)
		s->pinned_plan = (const struct SiftPlanSnapshot *) val;
	else if (field == 6)
		s->part_cx = (MemoryContext) val;
	else if (field == 7)
		s->ntids += (int64) val;
	else if (field == 8)
		s->compiled = val != 0;
	else if (field == 9)
		s->last_manifest_ver = (uint64) val;
}
