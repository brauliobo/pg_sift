/*
 * host_pg/agg_plan_pg_join.c - Irreducible PG C-API leaf primitives, CustomScan
 * method tables, and SIFT_RS_CALL trampolines for join planning & execution.
 * All join planning, costing, AST analysis, and executor orchestration lives in Rust.
 */
/* check-memory: allow-allocs leaf primitives allocate per-statement/column PG AST/plan scratch */
#include "postgres.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "access/nbtree.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/joininfo.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/placeholder.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/rangetypes.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "agg/call_raises.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/dim_cache.h"
#include "agg/dim_keys.h"
#include "agg/distinct/pg.h"
#include "agg/exec/int.h"
#include "agg/exists_plan.h"
#include "agg/explain.h"
#include "agg/expr/num.h"
#include "agg/fuse/keys.h"
#include "agg/gen/gen.h"
#include "agg/int_bounds.h"
#include "agg/join/batch_agg.h"
#include "agg/join/batch_pipe.h"
#include "agg/join/join.h"
#include "agg/join/pairs.h"
#include "agg/join/par.h"
#include "agg/join/push.h"
#include "agg/join/series_plan.h"
#include "agg/jsonb_check.h"
#include "agg/lateral_plan.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/join.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/rows.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/session.h"
#include "agg/sort_raises.h"
#include "agg/source_rel.h"
#include "agg/unique_key.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/exists.h"
#include "bm25/planner/planner.h"
#include "col/am/conn_route.h"
#include "core/catalog.h"
#include "core/dispatch.h"
#include "core/int_key.h"
#include "host_pg/plan_bridge.h"

#pragma GCC diagnostic ignored "-Wmissing-prototypes"

extern SiftStatus sift_rs_join_cscan_plan(uint32 kind, PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out, SiftErrBuf *err);
extern SiftStatus sift_rs_join_cscan_exec(uint32 kind, uint32 op, void *node, void *a, void *b, int flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_join_cb_dispatch(uint32 kind, void *ctx, uint64 a, uint64 b, uint64 *out, SiftErrBuf *err);

typedef struct SiftRsJoinCScanState
{
	CustomScanState css;
	void	   *rs;
} SiftRsJoinCScanState;

typedef struct JpgTagCode
{
	NodeTag		tag;
	uint32		code;
} JpgTagCode;

static bool always_recheck(ScanState *ss, TupleTableSlot *slot) { return true; }

static uint64
jpg_call_rs(uint32 mode, uint32 kind, uint32 op, void *a, void *b, void *c, int flags)
{
	uint64		out = 0;

	if (mode == 0)
		SIFT_RS_CALL(NULL, sift_rs_join_cscan_exec(kind, op, a, b, c, flags, &out, &_sift_eb));
	else
		SIFT_RS_CALL(NULL, sift_rs_join_cb_dispatch(kind, a, (uintptr_t) b, (uintptr_t) c, &out, &_sift_eb));
	return out;
}

static Plan *
jpg_plan_path(uint32 kind, PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	Plan	   *res = NULL;

	SIFT_RS_CALL(NULL, sift_rs_join_cscan_plan(kind, root, rel, best, tlist, clauses, custom_plans, &res, &_sift_eb));
	return res;
}

#define jpg_cscan_call(k, op, n, a, b, f) jpg_call_rs(0, (k), (op), (n), (a), (b), (f))
#define jpg_cb_call(k, ctx, a, b) jpg_call_rs(1, (k), 0, (ctx), (void *) (uintptr_t) (a), (void *) (uintptr_t) (b), 0)

static Plan *join_plan_path(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return jpg_plan_path(0, r, rl, b, tl, cl, cp); }
static Plan *asof_plan_path(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return jpg_plan_path(1, r, rl, b, tl, cl, cp); }
static Plan *bagg_plan_path(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return jpg_plan_path(2, r, rl, b, tl, cl, cp); }
static Plan *push_plan_path(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return jpg_plan_path(3, r, rl, b, tl, cl, cp); }

const CustomPathMethods sift_agg_join_path_methods = {"Sift Hash Join", join_plan_path, NULL};
const CustomPathMethods sift_agg_asof_path_methods = {"Sift As-Of Join", asof_plan_path, NULL};
const CustomPathMethods sift_agg_batch_agg_path_methods = {"Sift Batch Aggregate", bagg_plan_path, NULL};
const CustomPathMethods sift_agg_push_path_methods = {"Sift Join Key Aggregate", push_plan_path, NULL};
const CustomPathMethods *sift_agg_push_methods(void) { return &sift_agg_push_path_methods; }

#define JPG_EXEC_FNS(pfx, k) \
	static void pfx##_begin(CustomScanState *n, EState *e, int f) { jpg_cscan_call(k, 1, n, e, NULL, f); } \
	static TupleTableSlot *pfx##_next(ScanState *s) { return (TupleTableSlot *) (uintptr_t) jpg_cscan_call(k, 2, s, NULL, NULL, 0); } \
	static void pfx##_end(CustomScanState *n) { jpg_cscan_call(k, 3, n, NULL, NULL, 0); } \
	static void pfx##_rescan(CustomScanState *n) { jpg_cscan_call(k, 4, n, NULL, NULL, 0); } \
	static void pfx##_explain(CustomScanState *n, List *a, ExplainState *e) { jpg_cscan_call(k, 5, n, a, e, 0); }

JPG_EXEC_FNS(join, 0)
JPG_EXEC_FNS(asof, 1)
JPG_EXEC_FNS(bagg, 2)
JPG_EXEC_FNS(push, 3)

static TupleTableSlot *join_exec(CustomScanState *n) { return ExecScan(&n->ss, join_next, always_recheck); }
static TupleTableSlot *asof_exec(CustomScanState *n) { return ExecScan(&n->ss, asof_next, always_recheck); }
static TupleTableSlot *bagg_exec(CustomScanState *n) { return ExecScan(&n->ss, bagg_next, always_recheck); }

static TupleTableSlot *
push_exec(CustomScanState *n)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot = ExecScan(&n->ss, push_next, always_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static Size join_par_est(CustomScanState *n, ParallelContext *p) { return (Size) jpg_cscan_call(0, 6, n, p, NULL, p->nworkers); }
static void join_par_init(CustomScanState *n, ParallelContext *p, void *c) { jpg_cscan_call(0, 7, n, p, c, p->nworkers); }
static void join_par_reinit(CustomScanState *n, ParallelContext *p, void *c) { jpg_cscan_call(0, 8, n, p, c, p->nworkers); }
static void join_par_worker(CustomScanState *n, shm_toc *t, void *c) { jpg_cscan_call(0, 9, n, t, c, 0); }
static void join_par_shut(CustomScanState *n) { jpg_cscan_call(0, 10, n, NULL, NULL, 0); }

static const CustomExecMethods join_exec_methods = {"Sift Hash Join", join_begin, join_exec, join_end, join_rescan, NULL, NULL, join_par_est, join_par_init, join_par_reinit, join_par_worker, join_par_shut, join_explain};
static const CustomExecMethods asof_exec_methods = {.CustomName = "Sift As-Of Join", .BeginCustomScan = asof_begin, .ExecCustomScan = asof_exec, .EndCustomScan = asof_end, .ReScanCustomScan = asof_rescan, .ExplainCustomScan = asof_explain};
static const CustomExecMethods bagg_exec_methods = {.CustomName = "Sift Batch Aggregate", .BeginCustomScan = bagg_begin, .ExecCustomScan = bagg_exec, .EndCustomScan = bagg_end, .ReScanCustomScan = bagg_rescan, .ExplainCustomScan = bagg_explain};
static const CustomExecMethods push_exec_methods = {.CustomName = "Sift Join Key Aggregate", .BeginCustomScan = push_begin, .ExecCustomScan = push_exec, .EndCustomScan = push_end, .ReScanCustomScan = push_rescan, .ExplainCustomScan = push_explain};

SIFT_CSCAN_CREATE_STATE(join_create_state, SiftRsJoinCScanState, join_exec_methods, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(asof_create_state, SiftRsJoinCScanState, asof_exec_methods, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(bagg_create_state, SiftRsJoinCScanState, bagg_exec_methods, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(push_create_state, SiftRsJoinCScanState, push_exec_methods, NULL)

const CustomScanMethods sift_agg_join_plan_methods = {"Sift Hash Join", join_create_state};
const CustomScanMethods sift_agg_asof_plan_methods = {"Sift As-Of Join", asof_create_state};
const CustomScanMethods sift_agg_batch_agg_plan_methods = {"Sift Batch Aggregate", bagg_create_state};
const CustomScanMethods sift_agg_push_plan_methods = {"Sift Join Key Aggregate", push_create_state};

static bool jpg_fact_compile_cb(AggPlan *p, const void *arg) { return jpg_cb_call(1, unconstify(void *, arg), (uintptr_t) p, 0) != 0; }
static void jpg_fact_add_cb(AggPlan *p, const void *arg) { jpg_cb_call(2, unconstify(void *, arg), (uintptr_t) p, 0); }
static bool jpg_gjoin_filter_cb(void *ctx, const SiftJoinPair *pair) { return jpg_cb_call(3, ctx, (uintptr_t) pair, 0) != 0; }
static void jpg_jpar_build_cb(void *ctx, bool to_dsm, bool *dsm_ok) { jpg_cb_call(4, ctx, to_dsm, (uintptr_t) dsm_ok); }
static bool jpg_asof_dim_next_cb(void *ctx, SiftAsofBatch *out) { return jpg_cb_call(5, ctx, (uintptr_t) out, 0) != 0; }
static void jpg_asof_dim_retain_cb(void *ctx, uint64 tag) { jpg_cb_call(6, ctx, tag, 0); }
static bool jpg_push_group_next_cb(void *ctx, TupleTableSlot *slot) { return jpg_cb_call(7, ctx, (uintptr_t) slot, 0) != 0; }
static bool jpg_join_batch_next_cb(void *ctx, SiftPipeBatch *out) { return jpg_cb_call(8, ctx, (uintptr_t) out, 0) != 0; }
static void jpg_join_batch_reset_cb(void *ctx) { jpg_cb_call(9, ctx, 0, 0); }
static bool jpg_bagg_batch_next_cb(void *ctx, SiftPipeBatch *out) { return jpg_cb_call(10, ctx, (uintptr_t) out, 0) != 0; }
static void jpg_bagg_batch_reset_cb(void *ctx) { jpg_cb_call(11, ctx, 0, 0); }
static void jpg_rels_reset_cb(void *arg) { jpg_cb_call(12, arg, 0, 0); }
static void jpg_batch_reg_gone_cb(void *arg) { jpg_cb_call(13, arg, 0, 0); }
static void jpg_shared_dim_forget_cb(void *arg) { jpg_cb_call(14, arg, 0, 0); }
static Node *jpg_expr_mutate_cb(Node *n, void *ctx) { return (Node *) (uintptr_t) jpg_cb_call(15, ctx, (uintptr_t) n, 0); }
static bool jpg_expr_walk_cb(Node *n, void *ctx) { return jpg_cb_call(16, ctx, (uintptr_t) n, 0) != 0; }
static bool jpg_ps_walk_cb(PlanState *ps, void *ctx) { return jpg_cb_call(17, ctx, (uintptr_t) ps, 0) != 0; }

static bool jpg_collect_child_cb(Node *child, List **acc) { return (*acc = child != NULL ? lappend(*acc, child) : *acc, false); }
static inline uint64 out4(uint64 *out, uint64 v0, uint64 v1, uint64 v2, uint64 v3) { return (out[0] = v0, out[1] = v1, out[2] = v2, out[3] = v3, v0); }
typedef union JpgBits
{
	double		f;
	uint64		u;
} JpgBits;

static void
jpg_cfi(uint64 mode)
{
	if (mode == 2)
		SIFT_PLAN_COUNT(joins);
	else
	{
		CHECK_FOR_INTERRUPTS();
		if (mode == 1)
			check_stack_depth();
	}
}

static uint64
jpg_cscan_rw(SiftRsJoinCScanState *st, uint64 b, uint64 c, uint64 *out)
{
	if (c == 1)
		st->css.custom_ps = (List *) (uintptr_t) b;
	else if (c == 2)
		st->rs = (void *) (uintptr_t) b;
	return out4(out, SIFT_U64_PTR(st->css.ss.ss_ScanTupleSlot), SIFT_U64_PTR(st->css.custom_ps), SIFT_U64_PTR(st->rs), 0);
}

static inline uint64 f64_u64(double v) { return ((JpgBits) {.f = v}).u; }
static inline double u64_f64(uint64 u) { return ((JpgBits) {.u = u}).f; }
static int64 datum_i64_leaf(Oid t, Datum v) { return (t == DATEOID || t == DATERANGEOID) ? (int64) DatumGetDateADT(v) : (t == INT4OID || t == INT4RANGEOID) ? (int64) DatumGetInt32(v) : t == BOOLOID ? (int64) DatumGetBool(v) : DatumGetInt64(v); }

static uint32
jpg_lookup_tag(NodeTag t, const JpgTagCode *tbl, size_t n, uint32 def)
{
	for (size_t i = 0; i < n; i++)
		if (tbl[i].tag == t)
			return tbl[i].code;
	return def;
}

static uint32
jpg_node_tag_code(const Node *n)
{
	static const JpgTagCode tbl[] = {
		{T_Var, 1}, {T_Const, 2}, {T_Param, 3}, {T_OpExpr, 4}, {T_FuncExpr, 5}, {T_RelabelType, 6}, {T_List, 7},
		{T_SubPlan, 8}, {T_AlternativeSubPlan, 9}, {T_PlaceHolderVar, 10}, {T_SubLink, 11}, {T_Aggref, 12},
		{T_WindowFunc, 13}, {T_NullTest, 14}, {T_NullIfExpr, 15}, {T_CaseExpr, 16}, {T_CoalesceExpr, 17},
		{T_MinMaxExpr, 18}, {T_RowCompareExpr, 19}, {T_JsonExpr, 20}, {T_ScalarArrayOpExpr, 24},
		{T_CoerceViaIO, 25}, {T_DistinctExpr, 26}, {T_ArrayExpr, 28}, {T_BooleanTest, 29}, {T_CoerceToDomain, 30},
		{T_GroupingFunc, 31}, {T_SQLValueFunction, 32}, {T_Query, 33}, {T_RangeTblRef, 34},
		{T_SetOperationStmt, 35}, {T_IntList, 36}, {T_OidList, 37}, {T_XidList, 38}, {T_Integer, 39},
		{T_Float, 40}, {T_String, 41}, {T_Boolean, 42}, {T_BitString, 43},
	};

	if (n == NULL)
		return 0;
	if (is_andclause(n) || is_orclause(n) || is_notclause(n))
		return is_andclause(n) ? 21 : is_orclause(n) ? 22 : 23;
	return jpg_lookup_tag(nodeTag(n), tbl, lengthof(tbl), 27);
}

static uint32
jpg_plan_tag_code(const Plan *p)
{
	static const JpgTagCode tbl[] = {
		{T_SeqScan, 1}, {T_IndexScan, 2}, {T_IndexOnlyScan, 3}, {T_BitmapHeapScan, 4}, {T_BitmapIndexScan, 5},
		{T_CustomScan, 6}, {T_NestLoop, 7}, {T_HashJoin, 8}, {T_Hash, 9}, {T_SubqueryScan, 10},
		{T_CteScan, 11}, {T_ValuesScan, 12}, {T_Append, 13}, {T_MergeAppend, 14}, {T_Limit, 15},
	};
	return jpg_lookup_tag(nodeTag(p), tbl, lengthof(tbl), 0);
}

static bool
jpg_scan_path_tag(const Path *p)
{
	return IsA(p, Path) || IsA(p, IndexPath) || IsA(p, BitmapHeapPath) || IsA(p, TidPath) || IsA(p, TidRangePath) ||
		IsA(p, SubqueryScanPath) || IsA(p, ForeignPath) || IsA(p, GroupResultPath) || IsA(p, MinMaxAggPath) ||
		(IsA(p, CustomPath) && ((const CustomPath *) p)->custom_paths == NIL);
}

static uint32
jpg_path_tag_code(const Path *p, uint64 *sub_out)
{
	static const JpgTagCode tbl[] = {
		{T_NestPath, 2}, {T_HashPath, 3}, {T_MergePath, 4}, {T_AppendPath, 5}, {T_MergeAppendPath, 6},
		{T_MemoizePath, 7}, {T_LimitPath, 8}, {T_LockRowsPath, 9}, {T_ModifyTablePath, 10}, {T_SetOpPath, 11},
		{T_RecursiveUnionPath, 12}, {T_CustomPath, 13}, {T_SubqueryScanPath, 14}, {T_SortPath, 15},
		{T_AggPath, 16}, {T_UniquePath, 17}, {T_ProjectionPath, 18}, {T_GatherMergePath, 19}, {T_IndexPath, 20},
		{T_BitmapHeapPath, 21}, {T_BitmapAndPath, 22}, {T_BitmapOrPath, 23}, {T_GatherPath, 24},
		{T_MaterialPath, 25}, {T_GroupPath, 26}, {T_GroupingSetsPath, 27}, {T_WindowAggPath, 28},
		{T_IncrementalSortPath, 29}, {T_ProjectSetPath, 30},
	};
	const NodeTag t = nodeTag(p);

	*sub_out = t == T_MemoizePath ? SIFT_U64_PTR(((const MemoizePath *) p)->subpath)
		: t == T_LimitPath ? SIFT_U64_PTR(((const LimitPath *) p)->subpath)
		: t == T_LockRowsPath ? SIFT_U64_PTR(((const LockRowsPath *) p)->subpath)
		: t == T_ModifyTablePath ? SIFT_U64_PTR(((const ModifyTablePath *) p)->subpath)
		: t == T_BitmapHeapPath ? SIFT_U64_PTR(((const BitmapHeapPath *) p)->bitmapqual)
		: t == T_BitmapAndPath ? SIFT_U64_PTR(((const BitmapAndPath *) p)->bitmapquals)
		: t == T_BitmapOrPath ? SIFT_U64_PTR(((const BitmapOrPath *) p)->bitmapquals) : 0;
	return jpg_lookup_tag(t, tbl, lengthof(tbl), jpg_scan_path_tag(p) ? 1 : 0);
}

static uint64
jpg_path_whole_sub(const Path *p, uint64 mode)
{
	if (sift_is_sorted_unique_path(p))
		return SIFT_U64_PTR(((const SiftSortedUniquePath *) p)->subpath);
	return IsA(p, AggPath) ? SIFT_U64_PTR(((const AggPath *) p)->subpath)
		: IsA(p, GroupPath) ? SIFT_U64_PTR(((const GroupPath *) p)->subpath)
		: IsA(p, GroupingSetsPath) ? SIFT_U64_PTR(((const GroupingSetsPath *) p)->subpath)
		: IsA(p, WindowAggPath) ? SIFT_U64_PTR(((const WindowAggPath *) p)->subpath)
		: IsA(p, SortPath) ? SIFT_U64_PTR(((const SortPath *) p)->subpath)
		: IsA(p, IncrementalSortPath) ? SIFT_U64_PTR(((const IncrementalSortPath *) p)->spath.subpath)
		: IsA(p, ProjectionPath) ? SIFT_U64_PTR(((const ProjectionPath *) p)->subpath)
		: IsA(p, ProjectSetPath) ? SIFT_U64_PTR(((const ProjectSetPath *) p)->subpath)
		: IsA(p, MaterialPath) ? SIFT_U64_PTR(((const MaterialPath *) p)->subpath)
		: IsA(p, UniquePath) ? SIFT_U64_PTR(((const UniquePath *) p)->subpath)
		: IsA(p, GatherPath) ? SIFT_U64_PTR(((const GatherPath *) p)->subpath)
		: IsA(p, GatherMergePath) ? SIFT_U64_PTR(((const GatherMergePath *) p)->subpath)
		: (IsA(p, MemoizePath) && mode == 1) ? SIFT_U64_PTR(((const MemoizePath *) p)->subpath)
		: (IsA(p, LimitPath) && mode == 2) ? SIFT_U64_PTR(((const LimitPath *) p)->subpath) : 0;
}

#define JP(T, x) ((T *) (uintptr_t) (x))
#define JCP(T, x) ((const T *) (uintptr_t) (x))
#define JRUN(expr) ((expr), UINT64CONST(0))

/* ---- Flat 1-line PG & external Sift leaf ops (op 1..259) ---- */
static uint64
jpg_flat(uint32 op, uint64 a, uint64 b, uint64 c, const uint64 *in, uint64 *out, bool *hit)
{
	*hit = true;
	switch (op)
	{
		/* List & BMS (1..7) */
		case 1: return c == 0 ? (uint64) list_length(JCP(List, a)) : c == 1 ? SIFT_U64_PTR(list_nth(JCP(List, a), (int) b)) : c == 2 ? (uint64) list_nth_oid(JCP(List, a), (int) b) : (uint64) (int64) list_nth_int(JCP(List, a), (int) b);
		case 2: return c == 0 ? SIFT_U64_PTR(lappend(JP(List, a), (void *) (uintptr_t) b)) : c == 1 ? SIFT_U64_PTR(lappend_int(JP(List, a), (int) (int64) b)) : c == 2 ? SIFT_U64_PTR(lappend_oid(JP(List, a), (Oid) b)) : SIFT_U64_PTR(list_append_unique_ptr(JP(List, a), (void *) (uintptr_t) b));
		case 3: return c == 0 ? SIFT_U64_PTR(list_concat_copy(JCP(List, a), JCP(List, b))) : c == 1 ? SIFT_U64_PTR(list_concat_unique_ptr(JP(List, a), JCP(List, b))) : c == 2 ? SIFT_U64_PTR(list_concat(JP(List, a), JCP(List, b))) : c == 3 ? SIFT_U64_PTR(list_copy(JCP(List, a))) : SIFT_U64_PTR(list_copy_head(JCP(List, a), (int) b));
		case 4: return c == 0 ? list_member_ptr(JCP(List, a), (const void *) (uintptr_t) b) : c == 1 ? list_member_oid(JCP(List, a), (Oid) b) : list_member(JCP(List, a), (const void *) (uintptr_t) b);
		case 5: return c == 0 ? SIFT_U64_PTR(bms_add_member(JP(Bitmapset, a), (int) b)) : c == 1 ? SIFT_U64_PTR(bms_del_member(JP(Bitmapset, a), (int) b)) : c == 2 ? SIFT_U64_PTR(bms_copy(JCP(Bitmapset, a))) : c == 3 ? SIFT_U64_PTR(bms_union(JCP(Bitmapset, a), JCP(Bitmapset, b))) : c == 4 ? SIFT_U64_PTR(bms_intersect(JCP(Bitmapset, a), JCP(Bitmapset, b))) : c == 5 ? SIFT_U64_PTR(bms_add_members(JP(Bitmapset, a), JCP(Bitmapset, b))) : SIFT_U64_PTR(bms_make_singleton((int) a));
		case 6: return c == 0 ? bms_overlap(JCP(Bitmapset, a), JCP(Bitmapset, b)) : c == 1 ? bms_is_subset(JCP(Bitmapset, a), JCP(Bitmapset, b)) : c == 2 ? bms_equal(JCP(Bitmapset, a), JCP(Bitmapset, b)) : c == 3 ? bms_is_member((int) b, JCP(Bitmapset, a)) : (uint64) bms_num_members(JCP(Bitmapset, a));
		case 7: return JRUN(c == 1 ? bms_free(JP(Bitmapset, a)) : list_free(JP(List, a)));
		/* AST / Expr / Query / Catalog / Planner (10..25) */
		case 10: return jpg_node_tag_code(JCP(Node, a));
		case 11: return c == 0 ? equal((const void *) (uintptr_t) a, (const void *) (uintptr_t) b) : c == 1 ? SIFT_U64_PTR(copyObject((const void *) (uintptr_t) a)) : c == 2 ? SIFT_U64_PTR(nodeToString((const void *) (uintptr_t) a)) : c == 3 ? SIFT_U64_PTR(eval_const_expressions(JP(PlannerInfo, a), JP(Node, b))) : c == 4 ? SIFT_U64_PTR(make_ands_implicit(JP(Expr, a))) : c == 5 ? SIFT_U64_PTR(make_ands_explicit(JP(List, a))) : SIFT_U64_PTR(extract_actual_clauses(JP(List, a), b != 0));
		case 12: return c == 0 ? expression_returns_set(JP(Node, a)) : c == 1 ? checkExprHasSubLink(JP(Node, a)) : c == 2 ? contain_volatile_functions(JP(Node, a)) : c == 3 ? contain_var_clause(JP(Node, a)) : c == 4 ? contain_subplans(JP(Node, a)) : c == 5 ? contain_agg_clause(JP(Node, a)) : contain_window_function(JP(Node, a));
		case 13: return c == 0 ? SIFT_U64_PTR(pull_varnos(JP(PlannerInfo, a), JP(Node, b))) : SIFT_U64_PTR(pull_var_clause(JP(Node, a), PVC_RECURSE_PLACEHOLDERS));
		case 14: return c == 0 ? SIFT_U64_PTR(makeNullConst((Oid) a, -1, (Oid) b)) : c == 1 ? SIFT_U64_PTR(makeConst((Oid) a, -1, (Oid) b, (int) (int64) in[0], (Datum) in[1], in[2] != 0, in[3] != 0)) : c == 2 ? SIFT_U64_PTR(b == 1 ? (Node *) makeBoolean(a != 0) : (Node *) makeInteger((int) (int64) a)) : b == 1 ? (uint64) boolVal(JP(Node, a)) : (uint64) (int64) intVal(JP(Node, a));
		case 15: return c == 0 ? SIFT_U64_PTR(JCP(OpExpr, a)->args) : c == 1 ? (JCP(SQLValueFunction, a)->op == SVFOP_CURRENT_TIMESTAMP) : c == 2 ? SIFT_U64_PTR(JCP(RelabelType, a)->arg) : c == 3 ? SIFT_U64_PTR(JCP(CoerceViaIO, a)->arg) : c == 4 ? SIFT_U64_PTR(JCP(BooleanTest, a)->arg) : c == 5 ? (uint64) JCP(SubPlan, a)->plan_id : is_notclause(JCP(Node, a)) ? SIFT_U64_PTR(get_notclausearg(JP(Expr, a))) : IsA(JCP(Node, a), ScalarArrayOpExpr) ? SIFT_U64_PTR(linitial(JCP(ScalarArrayOpExpr, a)->args)) : SIFT_U64_PTR(JCP(BoolExpr, a)->args);
		case 16: return c == 0 ? SIFT_U64_PTR(make_andclause(JP(List, a))) : c == 1 ? SIFT_U64_PTR(makeBoolExpr(NOT_EXPR, list_make1(JP(Node, a)), -1)) : c == 2 ? SIFT_U64_PTR(makeTargetEntry(JP(Expr, a), (AttrNumber) b, NULL, false)) : c == 3 ? SIFT_U64_PTR(make_simple_restrictinfo(JP(PlannerInfo, a), JP(Expr, b))) : SIFT_U64_PTR(makeFuncExpr((Oid) a, (Oid) b, list_make3(JP(Node, in[0]), JP(Node, in[1]), makeConst(TEXTOID, -1, DEFAULT_COLLATION_OID, -1, CStringGetTextDatum(JCP(char, in[2])), false, false)), InvalidOid, DEFAULT_COLLATION_OID, COERCE_EXPLICIT_CALL));
		case 17: return c == 0 ? SIFT_U64_PTR(expression_tree_mutator(JP(Node, a), jpg_expr_mutate_cb, (void *) (uintptr_t) b)) : c == 1 ? expression_tree_walker(JP(Node, a), jpg_expr_walk_cb, (void *) (uintptr_t) b) : c == 2 ? query_tree_walker(JP(Query, a), jpg_expr_walk_cb, (void *) (uintptr_t) b, 0) : SIFT_U64_PTR(sift_agg_short_mutator(JP(Node, a), jpg_expr_mutate_cb, (void *) (uintptr_t) b, JP(PlannerInfo, in[0]), JP(int, in[1])));
		case 18: return c == 0 ? get_opfamily_member((Oid) a, (Oid) b, (Oid) in[0], (int16) in[1]) : c == 1 ? (uint64) (int64) get_op_opfamily_strategy((Oid) a, (Oid) b) : c == 2 ? type_is_range((Oid) a) : c == 3 ? RangeIsEmpty(DatumGetRangeTypeP((Datum) a)) : c == 4 ? DatumGetBool(OidFunctionCall2Coll((Oid) a, (Oid) b, (Datum) in[0], (Datum) in[1])) : c == 5 ? SIFT_U64_PTR(DatumGetRangeTypeP((Datum) a)) : c == 6 ? SIFT_U64_PTR(format_type_be((Oid) a)) : (uint64) sift_agg_join_type_code((JoinType) a);
		case 19: return c == 0 ? SIFT_U64_PTR(get_tle_by_resno(JP(List, a), (AttrNumber) b)) : c == 1 ? JCP(RangeTblRef, a)->rtindex : c == 2 ? SIFT_U64_PTR(JCP(RangeTblFunction, a)->funcexpr) : SIFT_U64_PTR(JCP(EquivalenceClass, a)->ec_relids);
		case 20: return c == 0 ? SIFT_U64_PTR(find_base_rel(JP(PlannerInfo, a), (int) b)) : c == 1 ? SIFT_U64_PTR(find_join_rel(JP(PlannerInfo, a), (Relids) (uintptr_t) b)) : have_relevant_joinclause(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(RelOptInfo, in[0]));
		case 21: return jpg_path_whole_sub(JCP(Path, a), b);
		case 22: return c == 0 ? match_index_to_operand(JP(Node, b), (int) in[0], JP(IndexOptInfo, a)) : c == 1 ? SIFT_U64_PTR(adjust_appendrel_attrs_multilevel(JP(PlannerInfo, a), JP(Node, b), JP(RelOptInfo, in[0]), JP(RelOptInfo, in[1]))) : c == 2 ? SIFT_U64_PTR(JCP(PathKey, a)->pk_eclass) : pathkeys_contained_in(JP(List, a), JP(List, b));
		case 23: return c == 0 ? (uint64) (int64) compare_path_costs(JP(Path, a), JP(Path, b), TOTAL_COST) : c == 1 ? (uint64) (int64) compare_path_costs(JP(Path, a), JP(Path, b), STARTUP_COST) : (uint64) (int64) compare_fractional_path_costs(JP(Path, a), JP(Path, b), u64_f64(in[0]));
		case 24: return c == 0 ? f64_u64(clauselist_selectivity(JP(PlannerInfo, a), JP(List, b), 0, JOIN_INNER, NULL)) : c == 1 ? f64_u64(estimate_num_groups(JP(PlannerInfo, a), JP(List, b), u64_f64(in[0]), NULL, NULL)) : f64_u64(clamp_row_est(u64_f64(a)));
		case 25: return c == 0 ? SIFT_U64_PTR(create_sort_path(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(Path, in[0]), JP(List, in[1]), -1.0)) : c == 1 ? SIFT_U64_PTR(copy_pathtarget(JP(PathTarget, a))) : c == 2 ? SIFT_U64_PTR(create_projection_path(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(Path, in[0]), JP(PathTarget, in[1]))) : c == 3 ? SIFT_U64_PTR(get_cheapest_parallel_safe_total_inner(JP(List, a))) : c == 4 ? (a != 0 ? SIFT_U64_PTR(JCP(GroupPathExtraData, a)->havingQual) : 0) : SIFT_U64_PTR(JCP(PathTarget, a)->exprs);
		/* Struct multi-field reads via out4 (30..99) */
		case 30: return out4(out, exprType(JCP(Node, a)), (uint64) (int64) exprTypmod(JCP(Node, a)), exprCollation(JCP(Node, a)), 0);
		case 31: return out4(out, (uint64) (uint32) JCP(Var, a)->varno | ((uint64) (uint32) (int32) JCP(Var, a)->varattno << 32), (uint64) JCP(Var, a)->vartype | ((uint64) JCP(Var, a)->varlevelsup << 32), (uint64) (uint32) JCP(Var, a)->vartypmod | ((uint64) JCP(Var, a)->varcollid << 32), JCP(Var, a)->varnullingrels != NULL);
		case 32: return out4(out, (uint64) JCP(Const, a)->consttype | ((uint64) JCP(Const, a)->constisnull << 32), (uint64) JCP(Const, a)->constvalue, JCP(Const, a)->constisnull ? 0 : (uint64) datum_i64_leaf(JCP(Const, a)->consttype, JCP(Const, a)->constvalue), 0);
		case 33: return out4(out, JCP(OpExpr, a)->opno, (uint64) (uint32) list_length(JCP(OpExpr, a)->args) | ((uint64) JCP(OpExpr, a)->inputcollid << 32), list_length(JCP(OpExpr, a)->args) >= 1 ? SIFT_U64_PTR(linitial(JCP(OpExpr, a)->args)) : 0, list_length(JCP(OpExpr, a)->args) >= 2 ? SIFT_U64_PTR(lsecond(JCP(OpExpr, a)->args)) : 0);
		case 34: return out4(out, (uint64) JCP(FuncExpr, a)->funcid | ((uint64) JCP(FuncExpr, a)->funcvariadic << 32), (uint64) list_length(JCP(FuncExpr, a)->args), SIFT_U64_PTR(JCP(FuncExpr, a)->args), JCP(FuncExpr, a)->args != NIL ? SIFT_U64_PTR(linitial(JCP(FuncExpr, a)->args)) : 0);
		case 35: return out4(out, a != 0 ? (uint64) JCP(Param, a)->paramkind | ((uint64) (uint32) JCP(Param, a)->paramid << 32) : 0, a != 0 ? (uint64) JCP(Param, a)->paramtype | ((uint64) JCP(Param, a)->paramcollid << 32) : 0, SIFT_U64_PTR(b != 0 ? JCP(NullTest, b)->arg : NULL), b != 0 ? JCP(NullTest, b)->argisrow : 0);
		case 36: return out4(out, SIFT_U64_PTR(JCP(CaseExpr, a)->args), SIFT_U64_PTR(JCP(CaseExpr, a)->arg), SIFT_U64_PTR(JCP(CaseExpr, a)->defresult), (uint64) JCP(CaseExpr, a)->casetype | ((uint64) JCP(CaseExpr, a)->casecollid << 32));
		case 37: return out4(out, SIFT_U64_PTR(a != 0 ? JCP(CaseWhen, a)->expr : NULL), SIFT_U64_PTR(a != 0 ? JCP(CaseWhen, a)->result : NULL), SIFT_U64_PTR(b != 0 ? JCP(RowCompareExpr, b)->largs : NULL), SIFT_U64_PTR(b != 0 ? JCP(RowCompareExpr, b)->rargs : NULL));
		case 38: return out4(out, SIFT_U64_PTR(JCP(PlaceHolderVar, a)->phexpr), JCP(PlaceHolderVar, a)->phlevelsup, b != 0 ? SIFT_U64_PTR(find_placeholder_info(JP(PlannerInfo, b), JP(PlaceHolderVar, a))->ph_eval_at) : 0, 0);
		case 39: return out4(out, get_opcode((Oid) a), get_commutator((Oid) a), op_strict((Oid) a), b != 0 ? op_in_opfamily((Oid) a, (Oid) b) : 0);
		case 40: return out4(out, SIFT_U64_PTR(JCP(TargetEntry, a)->expr), (uint64) (int64) JCP(TargetEntry, a)->resno, JCP(TargetEntry, a)->resjunk, JCP(TargetEntry, a)->ressortgroupref);
		case 41: return out4(out, SIFT_U64_PTR(get_sortgroupclause_expr(JP(SortGroupClause, a), JP(List, b))), SIFT_U64_PTR(get_sortgroupclause_tle(JP(SortGroupClause, a), JP(List, b))), JCP(SortGroupClause, a)->sortop, JCP(SortGroupClause, a)->tleSortGroupRef);
		case 42: return out4(out, (uint64) JCP(Query, a)->commandType | ((uint64) JCP(Query, a)->hasAggs << 8) | ((uint64) JCP(Query, a)->hasWindowFuncs << 9) | ((uint64) JCP(Query, a)->hasTargetSRFs << 10) | ((uint64) JCP(Query, a)->hasSubLinks << 11) | ((uint64) JCP(Query, a)->hasModifyingCTE << 12) | ((uint64) JCP(Query, a)->hasDistinctOn << 13) | ((uint64) (JCP(Query, a)->rowMarks != NIL) << 14) | ((uint64) JCP(Query, a)->limitOption << 16), SIFT_U64_PTR(JCP(Query, a)->rtable), SIFT_U64_PTR(JCP(Query, a)->targetList), SIFT_U64_PTR(JCP(Query, a)->jointree));
		case 43: return out4(out, SIFT_U64_PTR(JCP(Query, a)->sortClause), SIFT_U64_PTR(JCP(Query, a)->groupClause), SIFT_U64_PTR(JCP(Query, a)->distinctClause), SIFT_U64_PTR(JCP(Query, a)->groupingSets));
		case 44: return out4(out, SIFT_U64_PTR(JCP(Query, a)->havingQual), SIFT_U64_PTR(JCP(Query, a)->limitCount), SIFT_U64_PTR(JCP(Query, a)->limitOffset), SIFT_U64_PTR(JCP(Query, a)->setOperations));
		case 45: return out4(out, SIFT_U64_PTR(JCP(Query, a)->cteList), JCP(Query, a)->jointree != NULL ? SIFT_U64_PTR(JCP(Query, a)->jointree->fromlist) : 0, JCP(Query, a)->jointree != NULL ? SIFT_U64_PTR(JCP(Query, a)->jointree->quals) : 0, 0);
		case 46: return out4(out, (uint64) (JCP(SetOperationStmt, a)->op == SETOP_UNION && JCP(SetOperationStmt, a)->all), SIFT_U64_PTR(JCP(SetOperationStmt, a)->larg), SIFT_U64_PTR(JCP(SetOperationStmt, a)->rarg), 0);
		case 47: return out4(out, SIFT_U64_PTR(JCP(CommonTableExpr, a)->ctequery), b != 0 ? strcmp(JCP(CommonTableExpr, a)->ctename, JCP(char, b)) == 0 : 0, 0, 0);
		case 48: return out4(out, SIFT_U64_PTR(JCP(RestrictInfo, a)->clause), (uint64) JCP(RestrictInfo, a)->can_join | ((uint64) (OidIsValid(JCP(RestrictInfo, a)->hashjoinoperator) || JCP(RestrictInfo, a)->mergeopfamilies != NIL) << 1) | ((uint64) JCP(RestrictInfo, a)->is_pushed_down << 2) | ((uint64) JCP(RestrictInfo, a)->pseudoconstant << 3) | ((uint64) JCP(RestrictInfo, a)->is_clone << 4) | ((uint64) (b != 0 && RINFO_IS_PUSHED_DOWN(JCP(RestrictInfo, a), (Relids) (uintptr_t) b)) << 5), SIFT_U64_PTR(JCP(RestrictInfo, a)->clause_relids), SIFT_U64_PTR(JCP(RestrictInfo, a)->required_relids));
		case 49: return out4(out, SIFT_U64_PTR(JCP(RestrictInfo, a)->outer_relids), SIFT_U64_PTR(JCP(RestrictInfo, a)->left_relids), SIFT_U64_PTR(JCP(RestrictInfo, a)->right_relids), b == 1 ? (uint64) JCP(RestrictInfo, a)->hashjoinoperator : b == 2 ? SIFT_U64_PTR(JCP(RestrictInfo, a)->mergeopfamilies) : SIFT_U64_PTR(JCP(RestrictInfo, a)->parent_ec));
		case 50: return out4(out, (uint64) JCP(EquivalenceClass, a)->ec_has_const | ((uint64) JCP(EquivalenceClass, a)->ec_has_volatile << 1) | ((uint64) JCP(EquivalenceClass, a)->ec_broken << 2) | ((uint64) JCP(EquivalenceClass, a)->ec_collation << 32), SIFT_U64_PTR(JCP(EquivalenceClass, a)->ec_members), SIFT_U64_PTR(JCP(EquivalenceClass, a)->ec_opfamilies), SIFT_U64_PTR(JCP(EquivalenceClass, a)->ec_sources));
		case 51: return out4(out, SIFT_U64_PTR(JCP(EquivalenceMember, a)->em_expr), JCP(EquivalenceMember, a)->em_is_child, 0, 0);
		case 52: return out4(out, SIFT_U64_PTR(JCP(PlannerInfo, a)->parse), SIFT_U64_PTR(JCP(PlannerInfo, a)->parent_root), (uint64) JCP(PlannerInfo, a)->simple_rel_array_size, (uint64) JCP(PlannerInfo, a)->hasLateralRTEs | ((uint64) JCP(PlannerInfo, a)->hasPseudoConstantQuals << 1) | ((uint64) (JCP(PlannerInfo, a)->qual_security_level > 0) << 2));
		case 53: return out4(out, SIFT_U64_PTR(JCP(PlannerInfo, a)->all_baserels), SIFT_U64_PTR(JCP(PlannerInfo, a)->outer_join_rels), SIFT_U64_PTR(JCP(PlannerInfo, a)->join_info_list), SIFT_U64_PTR(JCP(PlannerInfo, a)->eq_classes));
		case 54: return out4(out, f64_u64(JCP(PlannerInfo, a)->tuple_fraction), SIFT_U64_PTR(JCP(PlannerInfo, a)->placeholder_list), SIFT_U64_PTR(JCP(PlannerInfo, a)->planner_cxt), SIFT_U64_PTR(JCP(PlannerInfo, a)->glob));
		case 55: return out4(out, SIFT_U64_PTR(JCP(PlannerInfo, a)->window_pathkeys), SIFT_U64_PTR(JCP(PlannerInfo, a)->distinct_pathkeys), SIFT_U64_PTR(JCP(PlannerInfo, a)->sort_pathkeys), SIFT_U64_PTR(JCP(PlannerInfo, a)->group_pathkeys));
		case 56: return out4(out, SIFT_U64_PTR(JCP(PlannerInfo, a)->query_pathkeys), SIFT_U64_PTR(JCP(PlannerInfo, a)->plan_params), SIFT_U64_PTR(JCP(PlannerInfo, a)->init_plans), SIFT_U64_PTR(JCP(PlannerInfo, a)->cte_plan_ids));
		case 57: return out4(out, ((int) b >= 0 && (int) b < JCP(PlannerInfo, a)->simple_rel_array_size) ? SIFT_U64_PTR(JCP(PlannerInfo, a)->simple_rel_array[(int) b]) : 0, ((int) b >= 0 && (int) b < JCP(PlannerInfo, a)->simple_rel_array_size && JCP(PlannerInfo, a)->simple_rte_array != NULL) ? SIFT_U64_PTR(JCP(PlannerInfo, a)->simple_rte_array[(int) b]) : 0, 0, 0);
		case 58: return out4(out, (uint64) JCP(RelOptInfo, a)->reloptkind | ((uint64) JCP(RelOptInfo, a)->rtekind << 8) | ((uint64) (JCP(RelOptInfo, a)->lateral_relids != NULL) << 16) | ((uint64) (JCP(RelOptInfo, a)->cheapest_total_path != NULL) << 17) | ((uint64) (JCP(RelOptInfo, a)->cheapest_total_path != NULL && JCP(RelOptInfo, a)->cheapest_total_path->param_info != NULL) << 18) | ((uint64) JCP(RelOptInfo, a)->consider_parallel << 19) | ((uint64) IS_OTHER_REL(JCP(RelOptInfo, a)) << 20) | ((uint64) JCP(RelOptInfo, a)->relid << 32), SIFT_U64_PTR(JCP(RelOptInfo, a)->relids), SIFT_U64_PTR(JCP(RelOptInfo, a)->baserestrictinfo), SIFT_U64_PTR(JCP(RelOptInfo, a)->reltarget != NULL ? JCP(RelOptInfo, a)->reltarget->exprs : NIL));
		case 59: return out4(out, f64_u64(JCP(RelOptInfo, a)->rows), f64_u64(JCP(RelOptInfo, a)->tuples), (uint64) (int64) (JCP(RelOptInfo, a)->reltarget != NULL ? JCP(RelOptInfo, a)->reltarget->width : 0), SIFT_U64_PTR(IS_OTHER_REL(JCP(RelOptInfo, a)) ? JCP(RelOptInfo, a)->top_parent_relids : JCP(RelOptInfo, a)->relids));
		case 60: return out4(out, SIFT_U64_PTR(JCP(RelOptInfo, a)->pathlist), SIFT_U64_PTR(JCP(RelOptInfo, a)->partial_pathlist), SIFT_U64_PTR(JCP(RelOptInfo, a)->cheapest_total_path), SIFT_U64_PTR(JCP(RelOptInfo, a)->joininfo));
		case 61: return out4(out, SIFT_U64_PTR(JCP(RelOptInfo, a)->subroot), SIFT_U64_PTR(JCP(RelOptInfo, a)->lateral_relids), SIFT_U64_PTR(JCP(RelOptInfo, a)->indexlist), SIFT_U64_PTR(JCP(RelOptInfo, a)->live_parts));
		case 62: return out4(out, b > 0 ? SIFT_U64_PTR(JCP(RelOptInfo, a)->part_rels[b - 1]) : 0, SIFT_U64_PTR(JCP(RelOptInfo, a)->top_parent), f64_u64(JCP(RelOptInfo, a)->allvisfrac), SIFT_U64_PTR(JCP(RelOptInfo, a)->reltarget));
		case 63: return out4(out, JCP(IndexOptInfo, a)->indexoid, JCP(IndexOptInfo, a)->relam, (uint64) JCP(IndexOptInfo, a)->nkeycolumns | ((uint64) JCP(IndexOptInfo, a)->ncolumns << 16) | ((uint64) JCP(IndexOptInfo, a)->hypothetical << 32) | ((uint64) (JCP(IndexOptInfo, a)->indpred != NIL) << 33), JCP(IndexOptInfo, a)->reltablespace);
		case 64: return out4(out, f64_u64(JCP(IndexOptInfo, a)->pages), f64_u64(JCP(IndexOptInfo, a)->tuples), b < (uint64) JCP(IndexOptInfo, a)->ncolumns ? (uint64) (int64) JCP(IndexOptInfo, a)->indexkeys[b] : 0, 0);
		case 65: return out4(out, (uint64) sift_agg_join_type_code(JCP(SpecialJoinInfo, a)->jointype), JCP(SpecialJoinInfo, a)->ojrelid, SIFT_U64_PTR(JCP(SpecialJoinInfo, a)->min_lefthand), SIFT_U64_PTR(JCP(SpecialJoinInfo, a)->min_righthand));
		case 66: return out4(out, SIFT_U64_PTR(JCP(SpecialJoinInfo, a)->syn_lefthand), SIFT_U64_PTR(JCP(SpecialJoinInfo, a)->syn_righthand), SIFT_U64_PTR(JCP(SpecialJoinInfo, a)->commute_above_l), b == 1 ? SIFT_U64_PTR(JCP(SpecialJoinInfo, a)->commute_below_r) : SIFT_U64_PTR(JCP(SpecialJoinInfo, a)->commute_above_r));
		case 67: return out4(out, f64_u64(JCP(Path, a)->rows), f64_u64(JCP(Path, a)->startup_cost), f64_u64(JCP(Path, a)->total_cost), (uint64) (uint32) JCP(Path, a)->parallel_workers | ((uint64) (uint32) sift_pg_path_disabled_nodes(JCP(Path, a)) << 32));
		case 68: return out4(out, SIFT_U64_PTR(JCP(Path, a)->pathtarget), JCP(Path, a)->pathtarget != NULL ? SIFT_U64_PTR(JCP(Path, a)->pathtarget->exprs) : 0, JCP(Path, a)->pathtarget != NULL ? (uint64) (int64) JCP(Path, a)->pathtarget->width : 0, SIFT_U64_PTR(JCP(Path, a)->pathkeys));
		case 69: return out4(out, (uint64) (uint32) sift_agg_join_type_code(JCP(JoinPath, a)->jointype) | ((uint64) JCP(JoinPath, a)->inner_unique << 32), SIFT_U64_PTR(JCP(JoinPath, a)->joinrestrictinfo), SIFT_U64_PTR(JCP(JoinPath, a)->outerjoinpath), SIFT_U64_PTR(JCP(JoinPath, a)->innerjoinpath));
		case 70: return out4(out, SIFT_U64_PTR(JCP(HashPath, a)->path_hashclauses), sift_agg_join_hash_outer_first(JCP(HashPath, a)), 0, 0);
		case 71: return out4(out, SIFT_U64_PTR(JCP(MergePath, a)->path_mergeclauses), sift_agg_join_merge_sorts_outer(JCP(MergePath, a)), JCP(MergePath, a)->innersortkeys != NIL, 0);
		case 72: return out4(out, SIFT_U64_PTR(JCP(MemoizePath, a)->param_exprs), SIFT_U64_PTR(JCP(MemoizePath, a)->subpath), JCP(MemoizePath, a)->subpath != NULL && JCP(MemoizePath, a)->subpath->parent != NULL ? SIFT_U64_PTR(JCP(MemoizePath, a)->subpath->parent->relids) : 0, 0);
		case 73: return out4(out, SIFT_U64_PTR(JCP(ParamPathInfo, a)->ppi_req_outer), SIFT_U64_PTR(JCP(ParamPathInfo, a)->ppi_clauses), 0, 0);
		case 74: return out4(out, f64_u64(seq_page_cost), f64_u64(cpu_tuple_cost), f64_u64(cpu_operator_cost), f64_u64(cpu_index_tuple_cost));
		case 75: return out4(out, f64_u64(disable_cost), (uint64) (int64) work_mem, (uint64) enable_sort | ((uint64) enable_hashjoin << 1) | ((uint64) enable_mergejoin << 2) | ((uint64) enable_nestloop << 3) | ((uint64) sift_enable_agg << 4) | ((uint64) sift_planning_without_sift_agg << 5) | ((uint64) (uint32) max_parallel_workers_per_gather << 16), (uint64) BLCKSZ | (sift_planner_epoch << 32));
		case 76: return out4(out, sift_pg_path_more_disabled(JCP(Path, a), JCP(Path, b)), sift_pg_path_less_disabled(JCP(Path, a), JCP(Path, b)), 0, 0);
		case 77: return out4(out, SIFT_U64_PTR(JCP(JoinPathExtraData, a)->restrictlist), JCP(JoinPathExtraData, a)->inner_unique, sift_nestloop_materialize_allowed(JCP(JoinPathExtraData, a)), 0);
		case 78: return out4(out, (uint64) jpg_plan_tag_code(JCP(Plan, a)) | ((uint64) JCP(Plan, a)->parallel_aware << 16) | ((uint64) nodeTag(JCP(Plan, a)) << 32), SIFT_U64_PTR(JCP(Plan, a)->targetlist), SIFT_U64_PTR(JCP(Plan, a)->qual), SIFT_U64_PTR(JCP(Plan, a)->lefttree));
		case 79: return out4(out, SIFT_U64_PTR(JCP(Plan, a)->righttree), SIFT_U64_PTR(JCP(Plan, a)->initPlan), SIFT_U64_PTR(JCP(Plan, a)->extParam), SIFT_U64_PTR(JCP(Plan, a)->allParam));
		case 80: return out4(out, SIFT_U64_PTR(JCP(Plan, a)->allParam), (uint64) JCP(Scan, a)->scanrelid, IsA(JCP(Plan, a), CustomScan) ? SIFT_U64_PTR(JCP(CustomScan, a)->custom_plans) : IsA(JCP(Plan, a), Append) ? SIFT_U64_PTR(JCP(Append, a)->appendplans) : IsA(JCP(Plan, a), MergeAppend) ? SIFT_U64_PTR(JCP(MergeAppend, a)->mergeplans) : 0, IsA(JCP(Plan, a), CustomScan) ? SIFT_U64_PTR(JCP(CustomScan, a)->custom_private) : 0);
		case 81: return out4(out, IsA(JCP(Plan, a), CustomScan) ? JCP(CustomScan, a)->flags : 0, IsA(JCP(Plan, a), CustomScan) && JCP(CustomScan, a)->methods == &sift_agg_plan_methods, IsA(JCP(Plan, a), CustomScan) && sift_is_agg_family_scan(JCP(CustomScan, a)), IsA(JCP(Plan, a), SubqueryScan) ? SIFT_U64_PTR(JCP(SubqueryScan, a)->subplan) : IsA(JCP(Plan, a), ValuesScan) ? SIFT_U64_PTR(JCP(ValuesScan, a)->values_lists) : IsA(JCP(Plan, a), Hash) ? SIFT_U64_PTR(JCP(Hash, a)->hashkeys) : 0);
		case 82: return out4(out, (uint64) nodeTag(JCP(PlanState, a)) | ((uint64) IsA(JCP(PlanState, a), SubqueryScanState) << 16) | ((uint64) IsA(JCP(PlanState, a), NestLoopState) << 17) | ((uint64) IsA(JCP(PlanState, a), LimitState) << 18) | ((uint64) IsA(JCP(PlanState, a), AppendState) << 19), SIFT_U64_PTR(JCP(PlanState, a)->plan), SIFT_U64_PTR(JCP(PlanState, a)->state), SIFT_U64_PTR(JCP(PlanState, a)->ps_ExprContext));
		case 83: return out4(out, SIFT_U64_PTR(JCP(PlanState, a)->subPlan), SIFT_U64_PTR(JCP(PlanState, a)->qual), SIFT_U64_PTR(JCP(PlanState, a)->ps_ProjInfo), b == 1 ? SIFT_U64_PTR(JCP(PlanState, a)->chgParam) : SIFT_U64_PTR(JCP(PlanState, a)->instrument));
		case 84: return out4(out, SIFT_U64_PTR(outerPlanState(JCP(PlanState, a))), SIFT_U64_PTR(innerPlanState(JCP(PlanState, a))), IsA(JCP(PlanState, a), SubqueryScanState) ? SIFT_U64_PTR(JCP(SubqueryScanState, a)->subplan) : 0, IsA(JCP(PlanState, a), CteScanState) ? SIFT_U64_PTR(JCP(CteScanState, a)->cteplanstate) : 0);
		case 85: return out4(out, (uint64) JCP(AppendState, a)->as_nplans, JCP(AppendState, a)->as_syncdone, SIFT_U64_PTR(JCP(AppendState, a)->as_pstate), SIFT_U64_PTR(JCP(AppendState, a)->appendplans));
		case 86: return out4(out, SIFT_U64_PTR(JP(EState, a)->es_query_cxt), SIFT_U64_PTR(JP(EState, a)->es_snapshot), SIFT_U64_PTR(JP(EState, a)->es_param_list_info), b != 0 ? exec_rt_fetch((Index) b, JP(EState, a))->relid : 0);
		case 87: return out4(out, RelationGetRelid((Relation) (uintptr_t) a), SIFT_U64_PTR(RelationGetDescr((Relation) (uintptr_t) a)), ((Relation) (uintptr_t) a)->rd_index != NULL ? ((Relation) (uintptr_t) a)->rd_index->indrelid : InvalidOid, 0);
		case 88: return out4(out, SIFT_U64_PTR(JCP(SiftAggState, a)->spec), SIFT_U64_PTR(JCP(SiftAggState, a)->pg_fallback), SIFT_U64_PTR(JCP(SiftAggState, a)->css.custom_ps), JCP(SiftAggState, a)->css.ss.ss_ScanTupleSlot != NULL ? SIFT_U64_PTR(JCP(SiftAggState, a)->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor) : 0);
		case 89: return out4(out, SIFT_U64_PTR(JCP(AggPlan, a)->root), SIFT_U64_PTR(JCP(AggPlan, a)->rel), SIFT_U64_PTR(JCP(AggPlan, a)->out), SIFT_U64_PTR(JCP(AggPlan, a)->xseed));
		case 90: return out4(out, SIFT_U64_PTR(&JP(AggPlan, a)->spec), SIFT_U64_PTR(JCP(AggPlan, a)->elem_rel), SIFT_U64_PTR(JCP(AggPlan, a)->elem_map), (uint64) (int64) JCP(AggPlan, a)->elem_stream);
		case 91: return out4(out, SIFT_U64_PTR(JCP(AggPlan, a)->test_dims), SIFT_U64_PTR(JCP(AggPlan, a)->ops), JCP(AggPlan, a)->relid, SIFT_U64_PTR(JCP(AggPlan, a)->index));
		case 92: return out4(out, (uint64) JCP(AggPlan, a)->is_table | ((uint64) JCP(AggPlan, a)->derive_raises << 1) | ((uint64) JCP(AggPlan, a)->kexpr_raises << 2) | ((uint64) (JCP(AggPlan, a)->ops != NULL && JCP(AggPlan, a)->ops->order != NULL && (JCP(AggPlan, a)->ops->order->rows_serves & SIFT_ROWS_MORSELS) != 0) << 3) | ((uint64) (JCP(AggPlan, a)->ops != NULL && JCP(AggPlan, a)->ops->jsonb != NULL && JCP(AggPlan, a)->ops->jsonb->unnest_raise_rows) << 4) | ((uint64) (JCP(AggPlan, a)->ops != NULL && JCP(AggPlan, a)->ops->zone != NULL && JCP(AggPlan, a)->ops->jsonb != NULL && JCP(AggPlan, a)->ops->jsonb->float8_paths_bounded != NULL) << 5), SIFT_U64_PTR(JCP(AggPlan, a)->dim_rels), SIFT_U64_PTR(JCP(AggPlan, a)->pair_src), (uint64) (int64) JCP(AggPlan, a)->dead_dim_idx);
		case 93: return out4(out, (int) b < ((TupleDesc) (uintptr_t) a)->natts ? TupleDescAttr((TupleDesc) (uintptr_t) a, (int) b)->atttypid : 0, (int) b < ((TupleDesc) (uintptr_t) a)->natts ? (uint64) (int64) TupleDescAttr((TupleDesc) (uintptr_t) a, (int) b)->atttypmod : 0, (int) b < ((TupleDesc) (uintptr_t) a)->natts ? TupleDescAttr((TupleDesc) (uintptr_t) a, (int) b)->attcollation : 0, (uint64) (((int) b < ((TupleDesc) (uintptr_t) a)->natts) ? ((uint64) (uint16) TupleDescAttr((TupleDesc) (uintptr_t) a, (int) b)->attlen | ((uint64) TupleDescAttr((TupleDesc) (uintptr_t) a, (int) b)->attbyval << 16)) : 0) | ((uint64) ((TupleDesc) (uintptr_t) a)->natts << 32));
		case 94: return jpg_cscan_rw(JP(SiftRsJoinCScanState, a), b, c, out);
		case 95: return c == 0 ? out4(out, (uint64) JCP(IndexScan, a)->indexid | ((uint64) (uint32) JCP(IndexScan, a)->indexorderdir << 32), SIFT_U64_PTR(JCP(IndexScan, a)->indexorderbyops), SIFT_U64_PTR(JCP(IndexScan, a)->indexqual), SIFT_U64_PTR(JCP(IndexScan, a)->indexqualorig)) : c == 1 ? out4(out, (uint64) JCP(IndexOnlyScan, a)->indexid | ((uint64) (uint32) JCP(IndexOnlyScan, a)->indexorderdir << 32), SIFT_U64_PTR(JCP(IndexOnlyScan, a)->indexqual), SIFT_U64_PTR(JCP(IndexOnlyScan, a)->recheckqual), SIFT_U64_PTR(JCP(IndexOnlyScan, a)->indextlist)) : c == 2 ? out4(out, (uint64) JCP(Join, a)->jointype | ((uint64) JCP(Join, a)->inner_unique << 32), SIFT_U64_PTR(JCP(Join, a)->joinqual), IsA(JCP(Plan, a), NestLoop) ? SIFT_U64_PTR(JCP(NestLoop, a)->nestParams) : SIFT_U64_PTR(JCP(HashJoin, a)->hashoperators), IsA(JCP(Plan, a), HashJoin) ? SIFT_U64_PTR(JCP(HashJoin, a)->hashcollations) : 0) : c == 3 ? out4(out, (uint64) (int64) JCP(CteScan, a)->ctePlanId, (uint64) (int64) JCP(CteScan, a)->cteParam, 0, 0) : out4(out, SIFT_U64_PTR(JCP(Limit, a)->limitCount), SIFT_U64_PTR(JCP(Limit, a)->limitOffset), (uint64) (JCP(Limit, a)->limitOption == LIMIT_OPTION_COUNT), 0);
		case 96: return c == 0 ? out4(out, SIFT_U64_PTR(JCP(IndexScan, a)->indexorderby), SIFT_U64_PTR(JCP(IndexScan, a)->indexorderbyorig), 0, 0) : c == 1 ? SIFT_U64_PTR(JCP(IndexOnlyScan, a)->indexorderby) : c == 2 ? out4(out, SIFT_U64_PTR(JCP(HashJoin, a)->hashclauses), SIFT_U64_PTR(JCP(HashJoin, a)->hashkeys), 0, 0) : out4(out, (uint64) (int64) JCP(NestLoopParam, a)->paramno, SIFT_U64_PTR(JCP(NestLoopParam, a)->paramval), 0, 0);
		case 97: return c == 0 ? out4(out, SIFT_U64_PTR(JCP(AggPath, a)->subpath->pathtarget), JCP(AggPath, a)->aggstrategy == AGG_HASHED || JCP(AggPath, a)->aggstrategy == AGG_PLAIN, 0, 0) : c == 1 ? out4(out, SIFT_U64_PTR(JCP(LimitPath, a)->limitOffset), SIFT_U64_PTR(JCP(LimitPath, a)->limitCount), SIFT_U64_PTR(JCP(LimitPath, a)->subpath), 0) : c == 2 ? SIFT_U64_PTR(JCP(SortPath, a)->subpath->pathtarget) : SIFT_U64_PTR(JCP(MaterialPath, a)->subpath);
		case 98: return c == 0 ? SIFT_U64_PTR(JCP(AggPlan, a)->pair_src[b]) : c == 1 ? JRUN(JP(AggPlan, a)->pair_src[b] = JP(Node, in[0])) : c == 2 ? JRUN(JP(AggPlan, a)->test_dims = JCP(List, b)) : c == 3 ? JRUN(JP(AggPlan, a)->dim_rels = JP(List, b)) : c == 4 ? JRUN(JP(AggPlan, a)->spec.ext = JP(AggPlan, a)->xseed = JP(SiftAggExt, b)) : JRUN((JP(Path, a)->startup_cost = u64_f64(b), JP(Path, a)->total_cost = u64_f64(in[0])));
		/* Executor / Slot / Mem / Rel / Explain / Side-effects (100..112) */
		case 100: return c == 0 ? SIFT_U64_PTR(ExecInitNode(JP(Plan, a), JP(EState, b), (int) in[0])) : c == 1 ? SIFT_U64_PTR(ExecGetResultType(JP(PlanState, a))) : c == 2 ? SIFT_U64_PTR(ExecInitExpr(JP(Expr, a), JP(PlanState, b))) : c == 3 ? SIFT_U64_PTR(ExecInitQual(JP(List, a), JP(PlanState, b))) : c == 4 ? SIFT_U64_PTR(ExecPrepareQual(JP(List, a), JP(EState, b))) : c == 5 ? ExecQual(JP(ExprState, a), JP(ExprContext, b)) : SIFT_U64_PTR(ExecProject(JP(ProjectionInfo, a)));
		case 101: return c == 0 ? SIFT_U64_PTR(CreateExecutorState()) : c == 1 ? SIFT_U64_PTR(CreateExprContext(JP(EState, a))) : c == 2 ? SIFT_U64_PTR(JP(ExprContext, a)->ecxt_per_tuple_memory) : c == 3 ? IsParallelWorker() : planstate_tree_walker(JP(PlanState, a), jpg_ps_walk_cb, (void *) (uintptr_t) b);
		case 102: return c == 0 ? SIFT_U64_PTR(MakeSingleTupleTableSlot((TupleDesc) (uintptr_t) a, b == 1 ? &TTSOpsMinimalTuple : &TTSOpsVirtual)) : c == 1 ? SIFT_U64_PTR(ExecStoreVirtualTuple(JP(TupleTableSlot, a))) : c == 2 ? SIFT_U64_PTR(ExecStoreAllNullTuple(JP(TupleTableSlot, a))) : SIFT_U64_PTR(CreateTemplateTupleDesc((int) a));
		case 103: return c == 0 ? (uint64) datumCopy((Datum) a, b != 0, (int) (int64) in[0]) : c == 1 ? (uint64) PointerGetDatum(construct_array(JP(Datum, a), (int) b, (Oid) in[0], (int) (int64) in[1], in[2] != 0, (char) in[3])) : c == 2 ? SIFT_U64_PTR(a != 0 ? MemoryContextSwitchTo((MemoryContext) (uintptr_t) a) : CurrentMemoryContext) : c == 3 ? SIFT_U64_PTR(in[0] == 1 ? sift_mem_allocset_exact_create((MemoryContext) (uintptr_t) a, JCP(char, b)) : sift_mem_allocset_create((MemoryContext) (uintptr_t) a, JCP(char, b))) : c == 4 ? SIFT_U64_PTR(MemoryContextAllocAligned((MemoryContext) (uintptr_t) a, (Size) b, (Size) in[0], MCXT_ALLOC_ZERO)) : c == 5 ? SIFT_U64_PTR(a != 0 ? MemoryContextAllocZero((MemoryContext) (uintptr_t) a, (Size) b) : palloc0((Size) b)) : c == 6 ? SIFT_U64_PTR(a != 0 ? repalloc((void *) (uintptr_t) a, (Size) b) : MemoryContextAlloc((MemoryContext) (uintptr_t) in[0], (Size) b)) : SIFT_U64_PTR(pstrdup(JCP(char, a)));
		case 104: return c == 0 ? SIFT_U64_PTR(b == 1 ? index_open((Oid) a, AccessShareLock) : table_open((Oid) a, AccessShareLock)) : c == 1 ? IndexGetRelation((Oid) a, false) : c == 2 ? tuplesort_gettupleslot(JP(Tuplesortstate, a), true, false, JP(TupleTableSlot, b), NULL) : JCP(ExplainState, a)->analyze;
		case 105: return JRUN(c == 0 ? fix_opfuncids(JP(Node, a)) : c == 1 ? add_column_to_pathtarget(JP(PathTarget, a), JP(Expr, b), 0) : c == 2 ? set_pathtarget_cost_width(JP(PlannerInfo, a), JP(PathTarget, b)) : c == 3 ? add_path(JP(RelOptInfo, a), JP(Path, b)) : add_partial_path(JP(RelOptInfo, a), JP(Path, b)));
		case 106: return JRUN(c == 0 ? ExecEndNode(JP(PlanState, a)) : c == 1 ? FreeExecutorState(JP(EState, a)) : c == 2 ? ResetExprContext(JP(ExprContext, a)) : c == 3 ? (void) (JP(ExprContext, a)->ecxt_scantuple = JP(TupleTableSlot, b)) : c == 4 ? (void) (JP(ExprContext, a)->ecxt_outertuple = JP(TupleTableSlot, b)) : c == 5 ? (void) (JP(ExprContext, a)->ecxt_innertuple = JP(TupleTableSlot, b)) : ExecIndexEvalRuntimeKeys(JP(ExprContext, a), JP(IndexRuntimeKeyInfo, b), (int) in[0]));
		case 107: return JRUN(c == 0 ? ExecDropSingleTupleTableSlot(JP(TupleTableSlot, a)) : c == 1 ? ExecClearTuple(JP(TupleTableSlot, a)) : c == 2 ? ExecCopySlot(JP(TupleTableSlot, a), JP(TupleTableSlot, b)) : c == 3 ? ExecStoreMinimalTuple((MinimalTuple) (uintptr_t) a, JP(TupleTableSlot, b), false) : c == 4 ? TupleDescInitEntry((TupleDesc) (uintptr_t) a, (AttrNumber) b, NULL, (Oid) in[0], -1, 0) : c == 5 ? sift_tupdesc_finalize((TupleDesc) (uintptr_t) a) : pfree((void *) (uintptr_t) a));
		case 108: return JRUN(c == 0 ? table_close((Relation) (uintptr_t) a, b != 0 ? AccessShareLock : NoLock) : c == 1 ? index_close((Relation) (uintptr_t) a, b != 0 ? AccessShareLock : NoLock) : c == 2 ? relation_close((Relation) (uintptr_t) a, b != 0 ? AccessShareLock : NoLock) : c == 3 ? tuplesort_puttupleslot(JP(Tuplesortstate, a), JP(TupleTableSlot, b)) : c == 4 ? tuplesort_performsort(JP(Tuplesortstate, a)) : tuplesort_end(JP(Tuplesortstate, a)));
		case 109: return JRUN(c == 0 ? ExplainPropertyText(JCP(char, b), JCP(char, in[0]), JP(ExplainState, a)) : c == 1 ? ExplainPropertyBool(JCP(char, b), in[0] != 0, JP(ExplainState, a)) : c == 2 ? ExplainPropertyInteger(JCP(char, b), JCP(char, in[0]), (int64) in[1], JP(ExplainState, a)) : ExplainPropertyUInteger(JCP(char, b), JCP(char, in[0]), in[1], JP(ExplainState, a)));
		case 110: return JRUN(c == 0 ? (void) (JP(CaseWhen, a)->result = JP(Expr, b)) : (void) (lsecond(JP(ScalarArrayOpExpr, a)->args) = JP(Node, b)));
		/* External non-owned Sift C calls (120..151) */
		case 120: return c == 0 ? agg_planned_qual_may_raise(JP(PlannerInfo, a), JP(Node, b)) : c == 1 ? agg_planned_expr_may_raise(JP(PlannerInfo, a), JP(Node, b)) : c == 2 ? agg_planned_rinfos_may_raise(JP(PlannerInfo, a), JCP(List, b)) : c == 3 ? agg_planned_expr_may_raise_after(JP(PlannerInfo, a), JP(Node, b), JP(Node, in[0])) : c == 4 ? agg_planned_virtual_expr_may_raise_after(JP(PlannerInfo, a), JP(Node, b), JP(Node, in[0])) : agg_planned_support_call_may_raise(JP(PlannerInfo, a), (Oid) b, JP(List, in[0]), (Oid) in[1], (Oid) in[2]);
		case 121: return c == 0 ? agg_node_may_raise(JP(Node, a)) : c == 1 ? agg_node_nonstrict(JP(Node, a)) : c == 2 ? agg_node_null_on_null(JP(Node, a)) : c == 3 ? agg_rinfos_may_raise(JCP(List, a)) : c == 4 ? agg_query_has_rls(JP(PlannerInfo, a)) : c == 5 ? agg_rte_has_rls(JP(PlannerInfo, a), JCP(RangeTblEntry, b)) : agg_rel_security_ok(JP(PlannerInfo, a), JP(RelOptInfo, b));
		case 122: return c == 0 ? agg_query_sorts_raise(JCP(Query, a)) : c == 1 ? agg_query_aggs_may_raise(JP(Query, a)) : c == 2 ? agg_sort_raises(JP(List, a), JP(List, b)) : c == 3 ? agg_query_expr_may_raise(JP(Query, a), JP(Node, b)) : c == 4 ? agg_planned_query_has_outer_refs(JP(PlannerInfo, a)) : c == 5 ? agg_type_user_compared((Oid) a) : c == 6 ? agg_btree_pair_user_proc((Oid) a, (Oid) b, (Oid) in[0]) : c == 7 ? agg_coll_det((Oid) a) : agg_refused_at(JP(AggPlan, a), (AggRefusal) b, JP(Node, in[0]));
		case 123: return c == 0 ? SIFT_U64_PTR(sift_agg_plain_var(JCP(Node, a))) : c == 1 ? SIFT_U64_PTR(sift_strip_relabel_const(JCP(Node, a))) : c == 2 ? sift_agg_pgexpr_plan_ok(JP(PlannerInfo, a), JCP(Expr, b)) : c == 3 ? sift_agg_session_dependent(JP(Node, a)) : c == 4 ? sift_agg_piped_keeps_fact(JCP(AggPlan, a)) : c == 5 ? SIFT_U64_PTR(sift_agg_ext_new()) : c == 6 ? SIFT_U64_PTR(sift_agg_spec_pack(JCP(SiftAggSpec, a))) : c == 7 ? SIFT_U64_PTR(sift_agg_spec_unpack(JP(List, a), (ParamListInfo) (uintptr_t) b)) : sift_agg_has_numeric_paths(JCP(SiftAggSpec, a));
		case 124: return c == 0 ? out4(out, (uint64) sift_agg_class((Oid) a), 0, sift_agg_type_native((Oid) a), 0) : out4(out, 0, sift_text_bytes_equal((Oid) a), 0, sift_distinct_collation_ok((Oid) a));
		case 125: return out4(out, a != 0 ? (uint64) sift_agg_result_vec_type((Oid) a) : 0, sift_vec_cell_size((SiftVecType) b), c != 0 ? SIFT_U64_PTR(sift_agg_placeholder_strip(JP(Node, c))) : 0, c != 0 ? sift_agg_placeholder_below_join(JP(Node, c)) : 0);
		case 126: return out4(out, a != 0 ? sift_agg_gen_raises(JCP(List, a)) : 0, b != 0 ? sift_agg_group_order_may_raise(JCP(SiftAggSpec, b)) : 0, c != 0 ? sift_agg_ext_piped(JCP(SiftAggExt, c)) : 0, 0);
		case 127: return out4(out, sift_catalog()->am, sift_catalog()->preagg_am, sift_catalog()->json_build_object_func, sift_db_has_extension());
		case 128: return out4(out, sift_hash_budget(), sift_work_budget(), a != 0 ? sift_agg_star_budget((int) a) : 0, 0);
		case 129: return c == 0 ? SIFT_U64_PTR(sift_vn_rewrite_tlist(JP(List, a))) : c == 1 ? SIFT_U64_PTR(sift_vn_rewrite_aggs(JP(Node, a))) : c == 2 ? SIFT_U64_PTR(sift_op_strategies((Oid) a)) : c == 3 ? (uint64) sift_int_key((Oid) a, (Datum) b) : c == 4 ? (uint64) sift_int_key_datum((Oid) a, (int64) b) : f64_u64(sift_agg_star_dim_bytes((SiftAggJoinMode) a, (Oid) b, JCP(Oid, in[0]), (int) in[1], u64_f64(in[2]), (int) in[3], u64_f64(in[4]), in[5]));
		case 130: return c == 0 ? sift_agg_rel_owned((Oid) a, b != 0) : c == 1 ? sift_agg_index_owned(JCP(IndexOptInfo, a)) : c == 2 ? sift_agg_rte_stored(JCP(RangeTblEntry, a)) : c == 3 ? sift_agg_rel_scannable((Oid) a) : c == 4 ? sift_agg_rel_ordered((Oid) a, b != 0) : c == 5 ? sift_agg_rel_sorted_by((Oid) a, b != 0, JCP(int, in[0]), (int) in[1]) : c == 6 ? sift_agg_rel_unique_on(JCP(RelOptInfo, a), (int) b, JCP(SiftAggKey, in[0])) : SIFT_U64_PTR(sift_agg_cte_root(JP(PlannerInfo, a), JP(RangeTblEntry, b)));
		case 131: return out4(out, sift_agg_att_not_null((Oid) a, (int) b), sift_att_notnull_validated((Oid) a, (int) b), 0, 0);
		case 132: return c == 0 ? f64_u64(sift_agg_lookups_guess(JP(PlannerInfo, a), JP(RelOptInfo, b), JCP(AttrNumber, in[0]), (RelOptInfo *const *) (uintptr_t) in[1], (int) in[2], u64_f64(in[3]))) : c == 1 ? f64_u64(sift_agg_lookup_keys_guess(JP(PlannerInfo, a), JP(RelOptInfo, b), (AttrNumber) in[0], JP(RelOptInfo, in[1]))) : c == 2 ? f64_u64(sift_agg_key_skew(JP(PlannerInfo, a), JP(RelOptInfo, b), (AttrNumber) in[0])) : c == 3 ? f64_u64(sift_agg_dim_cost(JP(PlannerInfo, a), JCP(Path, b), JCP(RelOptInfo, in[0]))) : f64_u64(sift_agg_read_cost(JP(PlannerInfo, a), JCP(Path, b), JCP(RelOptInfo, in[0])));
		case 133: return c == 0 ? SIFT_U64_PTR(sift_agg_dim_join_paths(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(Path, in[0]), JP(Path, in[1]), in[2] != 0)) : c == 1 ? SIFT_U64_PTR(sift_agg_dim_path(JP(PlannerInfo, a), JCP(RelOptInfo, b), JP(RelOptInfo, in[0]), (SiftAggJoinMode) in[1], (int) in[2], JCP(AttrNumber, in[3]), (const Var *const *) (uintptr_t) in[4])) : c == 2 ? SIFT_U64_PTR(sift_agg_dim_project_pexprs(JP(AggPlan, a), (int) b, JP(RelOptInfo, in[0]), JP(Path, in[1]))) : c == 3 ? sift_agg_lateral_join_dim(JP(PlannerInfo, a), JP(PlannerInfo, a), NULL, JP(RelOptInfo, b), (Index) in[0], JP(SiftAggJoinShape, in[1]), (int) in[2]) : sift_agg_is_lateral_arm_case(JP(PlannerInfo, a), JCP(CaseExpr, b));
		case 134: return c == 0 ? SIFT_U64_PTR(sift_agg_quals_in_order(JP(PlannerInfo, a), JP(List, b))) : c == 1 ? f64_u64(sift_agg_quals_sel(JP(PlannerInfo, a), JP(List, b), (int) in[0])) : c == 2 ? SIFT_U64_PTR(sift_agg_guarded_qual(JP(PlannerInfo, a), JCP(RelOptInfo, b), JCP(RestrictInfo, in[0]))) : c == 3 ? SIFT_U64_PTR(sift_agg_strip_safe_json_casts(JP(AggPlan, a), JP(Node, b))) : c == 4 ? SIFT_U64_PTR(sift_agg_group_exprs_of(JP(PlannerInfo, a))) : c == 5 ? sift_agg_reads_other_score(JP(PlannerInfo, a), (Index) b) : c == 6 ? (uint64) (int64) sift_agg_two_dead_left_dim(JCP(SiftAggExt, a)) : c == 7 ? sift_agg_json_cast_order_ok(JP(AggPlan, a)) : sift_agg_jsonb_expr_typeof_checked(JP(PlannerInfo, a), JCP(RelOptInfo, b), (Index) in[0], JCP(Expr, in[1]), JCP(char, in[2]));
		case 135: return c == 0 ? sift_agg_exists_join_clause(JP(PlannerInfo, a), JCP(SiftAggJoinShape, b), JCP(RestrictInfo, in[0])) : c == 1 ? SIFT_U64_PTR(sift_agg_exists_test_subplan(JP(PlannerInfo, a), JCP(SiftAggJoinShape, b), JCP(RestrictInfo, in[0]))) : c == 2 ? sift_agg_exists_join(JP(PlannerInfo, a), JP(SiftAggJoinShape, b), JP(RestrictInfo, in[0])) : c == 3 ? sift_agg_exists_test_dim(JP(PlannerInfo, a), JP(SiftAggJoinShape, b), JP(RestrictInfo, in[0])) : c == 4 ? SIFT_U64_PTR(sift_agg_exists_subplan(JCP(Expr, a))) : c == 5 ? sift_agg_exists_split(JP(PlannerInfo, a), JP(SiftAggJoinShape, b), JP(RestrictInfo, in[0])) : c == 6 ? SIFT_U64_PTR(sift_agg_exists_split_else(JCP(SiftAggExistsSplit, a))) : c == 7 ? sift_agg_exists_main_unique(JP(PlannerInfo, a), JCP(SiftAggJoinShape, b)) : c == 8 ? SIFT_U64_PTR(sift_agg_exists_test_dim_of(JCP(List, a), JCP(RestrictInfo, b))) : sift_agg_exists_in_stmt(JCP(RelOptInfo, a), JCP(RelOptInfo, b), JCP(GroupPathExtraData, in[0]));
		case 136: return c == 0 ? sift_agg_unnest_rte_joined(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(RelOptInfo, in[0]), JP(SiftAggElemRte, in[1])) : c == 1 ? sift_agg_series_rte(JP(PlannerInfo, a), JCP(RelOptInfo, b), JCP(RelOptInfo, in[0]), (const FuncExpr **) (uintptr_t) in[1]) : c == 2 ? sift_agg_series_quals(JP(SiftAggJoinShape, a)) : c == 3 ? f64_u64(sift_agg_series_cost(u64_f64(a))) : c == 4 ? f64_u64(sift_agg_unnest_pairs_cost(JP(AggPlan, a), JCP(RelOptInfo, b))) : c == 5 ? sift_agg_series_seed(JP(AggPlan, a), JP(RelOptInfo, b), JCP(FuncExpr, in[0]), in[1] != 0) : c == 6 ? sift_agg_unnest_seed(JP(AggPlan, a), JP(RelOptInfo, b), JCP(SiftAggElemRte, in[0]), in[1] != 0) : c == 7 ? sift_agg_unnest_tests_seed(JP(AggPlan, a), JP(GroupPathExtraData, b), JCP(List, in[0])) : sift_agg_unnest_seed_test_dims(JP(AggPlan, a), JCP(SiftAggJoinShape, b));
		case 137: return c == 0 ? sift_agg_unnest_ready(JP(AggPlan, a)) : c == 1 ? sift_agg_unnest_test_ri(JCP(AggPlan, a), JCP(RestrictInfo, b)) : c == 2 ? sift_agg_unnest_tests_exact_safe(JCP(AggPlan, a)) : c == 3 ? sift_agg_unnest_where_order_unsafe(JP(AggPlan, a), JP(List, b)) : c == 4 ? sift_agg_test_dim_keys_exact_safe(JCP(AggPlan, a)) : c == 5 ? (uint64) (int64) sift_agg_unnest_split_flag(JP(AggPlan, a), JCP(SubPlan, b), JCP(Const, in[0])) : c == 6 ? sift_agg_unnest_column(JP(AggPlan, a), JCP(Expr, b), JP(SiftAggCol, in[0])) : c == 7 ? sift_agg_unnest_test_elem_col(JP(AggPlan, a), (int) b, JCP(Var, in[0]), JP(SiftAggCol, in[1])) : sift_agg_unnest_test_info(JCP(AggPlan, a), (int) b, true, (RelOptInfo **) (uintptr_t) in[0], (const int **) (uintptr_t) in[1], JP(int, in[2]), NULL, NULL);
		case 138: return c == 0 ? sift_agg_plan_read_column(JP(AggPlan, a), JCP(Expr, b), in[0] != 0, JP(SiftAggCol, in[1])) : c == 1 ? sift_agg_plan_doc_column(JP(AggPlan, a), JCP(Expr, b), JP(SiftAggCol, in[0])) : c == 2 ? sift_agg_star_column(JP(AggPlan, a), JCP(Expr, b), JP(SiftAggCol, in[0])) : c == 3 ? sift_agg_pg_derived_col(JP(AggPlan, a), JP(Expr, b), false, JP(SiftAggCol, in[0])) : c == 4 ? sift_agg_read_of(JP(AggPlan, a), JCP(Expr, b), false, JP(SiftAggCol, in[0])) : c == 5 ? sift_agg_each_value_read(JP(AggPlan, a), JCP(Expr, b)) : c == 6 ? sift_agg_plan_unnest_keys(JCP(AggPlan, a)) : SIFT_U64_PTR(sift_agg_plan_json_vars(JP(AggPlan, a), JP(Expr, b), false));
		case 139: return c == 0 ? SIFT_U64_PTR(sift_agg_plan_base_relids(JP(PlannerInfo, a), JP(RelOptInfo, b))) : c == 1 ? sift_agg_plan_fact_ok(JP(PlannerInfo, a), JP(RelOptInfo, b)) : c == 2 ? sift_agg_partitioned_rel_ok(JP(PlannerInfo, a), JP(RelOptInfo, b)) : c == 3 ? sift_agg_plan_query_ok(JP(PlannerInfo, a), JP(RelOptInfo, b)) : c == 4 ? sift_agg_compile_on(JP(AggPlan, a), JP(GroupPathExtraData, b), JP(List, in[0])) : c == 5 ? sift_agg_rows_compile(JP(AggPlan, a), (uint32) b) : c == 6 ? sift_agg_compile_fact(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(RelOptInfo, in[0]), JP(IndexOptInfo, in[1]), (void *) (uintptr_t) in[2], JP(SiftAggSpec, in[3]), (List **) (uintptr_t) in[4]) : f64_u64(sift_agg_aggs_row_cost(JP(PlannerInfo, a), JCP(SiftAggSpec, b)));
		case 140: return c == 0 ? sift_cte_series_nonempty(JCP(Query, a), NIL) : c == 1 ? sift_cte_func_series_nonempty(JCP(RangeTblFunction, a)) : sift_agg_plan_scan_quals(JCP(PlanState, a), (List **) (uintptr_t) b, (List **) (uintptr_t) in[0]);
		case 141: return c == 0 ? SIFT_U64_PTR(in[0] != 0 ? sift_agg_group_new_within(JCP(SiftAggSpec, a), (MemoryContext) (uintptr_t) b, (TupleDesc) (uintptr_t) in[1], in[2]) : sift_agg_group_new(JCP(SiftAggSpec, a), (MemoryContext) (uintptr_t) b, (TupleDesc) (uintptr_t) in[1])) : c == 1 ? sift_agg_group_next(JP(SiftAggGroup, a), JP(Datum, b), JP(bool, in[0])) : c == 2 ? SIFT_U64_PTR(sift_agg_order_run((MemoryContext) (uintptr_t) a, JCP(SiftAggSpec, b), JP(TupleTableSlot, in[0]), NULL, jpg_push_group_next_cb, (void *) (uintptr_t) in[1])) : c == 3 ? sift_agg_order_next(JP(SiftAggOrder, a), JP(TupleTableSlot, b)) : c == 4 ? SIFT_U64_PTR(sift_agg_rel_open(JP(EState, a), JCP(SiftAggInput, b), NULL, in[0] != 0)) : c == 5 ? (uint64) (int64) (in[0] == 0 ? sift_agg_input_add_var(JP(SiftAggInput, a), JCP(Var, b)) : sift_agg_input_add_value(JP(SiftAggInput, a), JCP(Var, b))) : JP(SiftAggSource, a)->next(JP(SiftAggSource, a), JP(SiftAggBatch, b));
		case 142: return c == 0 ? SIFT_U64_PTR(sift_asof_open((MemoryContext) (uintptr_t) a, (SiftAsofSpec) {.dir = (SiftAsofDir) b, .strict = in[0] != 0}, jpg_asof_dim_next_cb, jpg_asof_dim_retain_cb, (void *) (uintptr_t) in[1])) : c == 1 ? SIFT_U64_PTR(sift_gjoin_create((MemoryContext) (uintptr_t) a, (SiftJoinType) b, in[0], in[1])) : c == 2 ? sift_gjoin_probe_next(JP(SiftGraceJoin, a), JP(SiftJoinPair, b)) : c == 3 ? sift_gjoin_next(JP(SiftGraceJoin, a), JP(SiftJoinPair, b)) : SIFT_U64_PTR(sift_gjoin_stats(JCP(SiftGraceJoin, a)));
		case 143: return c == 0 ? sift_jpar_worker_work_mem(JCP(SiftJoinParDsm, a)) : c == 1 ? sift_jpar_buf_append(JP(SiftJoinParDsm, a), JCP(uint8, b), (uint32) in[0], in[1] != 0, (const void *) (uintptr_t) in[2], (uint32) in[3]) : c == 2 ? sift_jpar_dsm_estimate(a, (int) b) : SIFT_U64_PTR(sift_jpar_worker_attach((void *) (uintptr_t) a));
		case 144: return c == 0 ? SIFT_U64_PTR(sift_agg_scope_route_build(JCP(SiftStoreOps, a), (Relation) (uintptr_t) b, (Oid) in[0], (int) in[1], JP(ExprState, in[2]), JP(ExprContext, in[3]), (Snapshot) (uintptr_t) in[4], (MemoryContext) (uintptr_t) in[5])) : c == 1 ? (uint64) sift_jrnl_vouches((Relation) (uintptr_t) a, (Relation) (uintptr_t) b, JCP(SiftConnStamp, in[0]), (Snapshot) (uintptr_t) in[1]) : c == 2 ? (uint64) sift_jrnl_inserted_rows((Relation) (uintptr_t) a, (Relation) (uintptr_t) b, JCP(SiftConnStamp, in[0]), (Snapshot) (uintptr_t) in[1]) : c == 3 ? (uint64) sift_jrnl_changed((Relation) (uintptr_t) a, (Relation) (uintptr_t) b, JCP(SiftConnStamp, in[0]), (Snapshot) (uintptr_t) in[1], (uint32) in[2], false, JP(SiftConnKeys, in[3])) : c == 4 ? SIFT_U64_PTR(sift_mem_alloc(JP(SiftMemTracker, a), (MemoryContext) (uintptr_t) b, (Size) in[0])) : c == 5 ? JCP(SiftStoreOps, a)->leaf_holds((Oid) b, in[0] != 0, (AttrNumber) in[1], (SiftAggClass) in[2]) : JCP(SiftStoreOps, a)->scope->route_key(JP(PlannerInfo, b), JP(RelOptInfo, in[0]), JP(RelOptInfo, in[1]), JP(IndexOptInfo, in[2]), (AttrNumber) in[3], (AttrNumber) in[4], JP(int, in[5]), (Expr **) (uintptr_t) in[6], JP(Oid, in[7]));
		case 145: return c == 0 ? ((bool (*)(RestrictInfo *, void *)) (uintptr_t) a)(JP(RestrictInfo, b), (void *) (uintptr_t) in[0]) : c == 1 ? ((SiftBatchNextFn) (uintptr_t) a)((void *) (uintptr_t) b, JP(SiftPipeBatch, in[0])) : out4(out, SIFT_U64_PTR(jpg_join_batch_next_cb), SIFT_U64_PTR(jpg_join_batch_reset_cb), SIFT_U64_PTR(jpg_bagg_batch_next_cb), SIFT_U64_PTR(jpg_bagg_batch_reset_cb));
		case 146: return JRUN(c == 0 ? sift_agg_pgexpr_item(JCP(SiftAggSpec, a), JCP(SiftAggDerive, b), JP(SiftAggPgItem, in[0])) : c == 1 ? sift_agg_spec_free(JP(SiftAggSpec, a)) : c == 2 ? sift_agg_spec_collect_params(JCP(SiftAggSpec, a), (List **) (uintptr_t) b) : c == 3 ? sift_agg_arm_refused_cat(JCP(char, a), (AggRefusal) b, (SiftAggRefusalCat) in[0], JCP(char, in[1])) : c == 4 ? sift_agg_arm_refused_rows(JCP(char, a), (AggRefusal) b, JCP(char, in[0]), u64_f64(in[1])) : c == 5 ? sift_agg_dim_keys_join(JP(PlannerInfo, a), JP(SiftAggJoinShape, b)) : c == 6 ? sift_agg_exists_collect_filter_dims(JP(PlannerInfo, a), JCP(RelOptInfo, b), JCP(GroupPathExtraData, in[0]), JP(SiftAggJoinShape, in[1])) : c == 7 ? sift_agg_unnest_tests_beside(JP(AggPlan, a), JCP(SiftAggElemRte, b), JP(RelOptInfo, in[0]), JP(GroupPathExtraData, in[1]), JCP(List, in[2])) : sift_agg_unnest_exists_seed(JP(AggPlan, a), JP(GroupPathExtraData, b)));
		case 147: return JRUN(c == 0 ? sift_agg_fact_paths(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(RelOptInfo, in[0]), jpg_fact_compile_cb, jpg_fact_add_cb, (void *) (uintptr_t) in[1]) : c == 1 ? sift_agg_rows_add(JP(AggPlan, a), (uint32) b, u64_f64(in[0]), u64_f64(in[0]), sift_agg_plan_rows_scan_price(JP(AggPlan, a), u64_f64(in[0])), JP(List, in[1]), u64_f64(in[2]), u64_f64(in[3])) : c == 2 ? sift_agg_add_join_path(JP(AggPlan, a), JP(List, b), sift_agg_having(JCP(GroupPathExtraData, in[0])), JP(List, in[1]), u64_f64(in[2]), u64_f64(in[3]), u64_f64(in[4])) : c == 3 ? sift_agg_star_upper_paths(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(RelOptInfo, in[0]), JP(GroupPathExtraData, in[1]), JP(List, in[2]), JP(double, in[3]), (Relids) (uintptr_t) in[4]) : c == 4 ? sift_agg_scope_route_price(JP(AggPlan, a), u64_f64(b)) : c == 5 ? sift_agg_scope_route_attach(JP(AggPlan, a)) : sift_agg_order_push_paths(JP(PlannerInfo, a), JP(RelOptInfo, b), JCP(CustomPath, in[0])));
		case 148: return JRUN(c == 0 ? sift_agg_result_put((Oid) a, (void *) (uintptr_t) b, (uint16) in[0], (Datum) in[1]) : c == 1 ? sift_agg_group_update(JP(SiftAggGroup, a), JCP(SiftBatchSel, b), (SiftVec *const *) (uintptr_t) in[0], (SiftVec *const *) (uintptr_t) in[1]) : c == 2 ? sift_agg_group_finish(JP(SiftAggGroup, a)) : c == 3 ? sift_agg_group_free(JP(SiftAggGroup, a)) : c == 4 ? sift_agg_order_end(JP(SiftAggOrder, a)) : c == 5 ? sift_agg_exec_begin(JP(SiftAggSpec, a), JP(PlanState, b)) : c == 6 ? sift_agg_exec_reset(JP(SiftAggSpec, a)) : c == 7 ? sift_agg_rescan_child(JP(PlanState, a), JP(PlanState, b)) : sift_cscan_rescan(JP(CustomScanState, a)));
		case 149: return JRUN(c == 0 ? sift_agg_source_enter((Relation) (uintptr_t) a, b != 0, (Snapshot) (uintptr_t) in[0]) : c == 1 ? sift_agg_input_init_table(JP(SiftAggInput, a), (Relation) (uintptr_t) b) : c == 2 ? sift_agg_input_init_info(JP(SiftAggInput, a), JCP(IndexOptInfo, b)) : c == 3 ? sift_agg_input_init_rel(JP(SiftAggInput, a), (Relation) (uintptr_t) b) : c == 4 ? JP(SiftAggSource, a)->close(JP(SiftAggSource, a)) : c == 5 ? sift_asof_close(JP(SiftAsofStream, a)) : c == 6 ? sift_gjoin_set_filter(JP(SiftGraceJoin, a), jpg_gjoin_filter_cb, (void *) (uintptr_t) b) : c == 7 ? sift_gjoin_build(JP(SiftGraceJoin, a), JCP(uint8, b), (uint32) in[0], in[1] != 0, (const void *) (uintptr_t) in[2], (uint32) in[3]) : c == 8 ? sift_gjoin_build_done(JP(SiftGraceJoin, a)) : c == 9 ? sift_gjoin_probe(JP(SiftGraceJoin, a), JCP(uint8, b), (uint32) in[0], in[1] != 0, (const void *) (uintptr_t) in[2], (uint32) in[3]) : sift_gjoin_free(JP(SiftGraceJoin, a)));
		case 150: return JRUN(c == 0 ? sift_distinct_row_key(JP(SiftDistinctKey, a), (int) b, JCP(Oid, in[0]), JCP(Datum, in[1]), JCP(bool, in[2])) : c == 1 ? sift_dkey_null(JP(SiftDistinctKey, a)) : c == 2 ? sift_jpar_run_build(JP(SiftJoinParDsm, a), JP(SiftGraceJoin, b), (MemoryContext) (uintptr_t) in[0], jpg_jpar_build_cb, (void *) (uintptr_t) in[1], JP(bool, in[2])) : c == 3 ? sift_jpar_record_stats(JP(SiftJoinParDsm, a), JCP(SiftGraceStats, b), in[0] != 0) : c == 4 ? sift_jpar_dsm_init((void *) (uintptr_t) a, b, (int) in[0]) : c == 5 ? sift_jpar_dsm_reinit((void *) (uintptr_t) a) : c == 6 ? sift_jpar_finish_stats(JP(SiftJoinParDsm, a), JP(SiftGraceStats, b)) : sift_jpar_read_stats(JCP(SiftJoinParDsm, a), JP(SiftGraceStats, b)));
		case 151: return JRUN(c == 0 ? sift_agg_explain_index(JP(ExplainState, a), (Oid) b, in[0] != 0) : c == 1 ? sift_agg_explain_count(JP(ExplainState, a), JCP(char, b), (int64) in[0]) : c == 2 ? sift_agg_explain_join_names(JP(List, a), (SiftAggJoinMode) b, JP(ExplainState, in[0])) : c == 3 ? sift_agg_explain_groups(JCP(SiftAggSpec, a), JCP(SiftAggOrder, b), 0, JP(ExplainState, in[0])) : c == 4 ? sift_agg_scope_route_explain(JCP(SiftAggScopeRoute, a), (Oid) b, JP(ExplainState, in[0])) : c == 5 ? sift_agg_explain(JP(ExplainState, a), JCP(SiftAggExplainStats, b), sift_simd_level_name(sift_cpu.active), 0, 0) : c == 6 ? sift_conn_probe_batch(sift_conn_probe_begin((MemoryContext) (uintptr_t) a, (Relation) (uintptr_t) b, (AttrNumber) in[0], (Snapshot) (uintptr_t) in[1]), JCP(int64, in[2]), NULL, (uint32) in[3], JP(bool, in[4])) : c == 7 ? sift_mem_assert_within(JP(SiftMemTracker, a)) : c == 8 ? sift_phase_visit(sift_resource_id(agg_join_collect, small_side_visits, count)) : ((SiftBatchResetFn) (uintptr_t) a)((void *) (uintptr_t) b));
		case 152: return JRUN(c == 0 ? (void) (JP(AggPlan, a)->elem_rel = JP(RelOptInfo, b), JP(AggPlan, a)->elem_map = JCP(int, in[0]), JP(AggPlan, a)->elem_stream = (int) (int64) in[1]) : c == 1 ? (void) (JP(AggPlan, a)->kexpr_raises |= b != 0, JP(AggPlan, a)->ext_no_fanout = in[0] != 0, JP(AggPlan, a)->ext_on_keeps_fact |= in[1] != 0) : c == 2 ? (void) (JP(AggPlan, a)->pg_input = JP(RelOptInfo, b), JP(AggPlan, a)->check_path_avg = in[0] != 0, JP(AggPlan, a)->sub_qual = JCP(RestrictInfo, in[1])) : c == 3 ? (void) (JP(AggPlan, a)->lift_rows = u64_f64(b), JP(AggPlan, a)->dead_dim_idx = (int) (int64) in[0], JP(AggPlan, a)->dead_dim_startup = u64_f64(in[1]), JP(AggPlan, a)->dead_dim_total = u64_f64(in[2])) : (void) (JP(AggPlan, a)->spec.key_share = u64_f64(b), JP(AggPlan, a)->spec.key_runs = (int) (int64) in[0]));
		case 153: return out4(out, (uint64) (JCP(CustomPath, a)->methods == &sift_agg_group_path_methods) | ((uint64) (JCP(CustomPath, a)->methods == &sift_agg_batch_agg_path_methods) << 1) | ((uint64) (JCP(CustomPath, a)->methods == &sift_agg_join_path_methods) << 2) | ((uint64) (JCP(CustomPath, a)->methods == &sift_agg_sip_path_methods) << 3) | ((uint64) (JCP(CustomPath, a)->methods == &sift_agg_topn_path_methods || JCP(CustomPath, a)->methods == &sift_agg_two_path_methods) << 4) | ((uint64) sift_is_agg_path(JCP(CustomPath, a)) << 5), SIFT_U64_PTR(JCP(CustomPath, a)->custom_paths), SIFT_U64_PTR(JCP(CustomPath, a)->custom_private), JCP(CustomPath, a)->flags);
		case 154: return JRUN(jpg_cfi(a));
		case 155: return c == 0 ? SIFT_U64_PTR(sift_rs_own((MemoryContext) (uintptr_t) a, (void *) (uintptr_t) b, (void (*)(void *)) (uintptr_t) in[0])) : JRUN(sift_rs_owned_drop(JP(SiftRsOwned, a)));
		case 156: return c == 0 ? sift_agg_join_dim_quals_raise(JP(PlannerInfo, a), (Relids) (uintptr_t) b) : c == 1 ? sift_agg_join_eclasses_raise(JP(PlannerInfo, a), (Relids) (uintptr_t) b) : c == 2 ? SIFT_U64_PTR(sift_agg_join_fact_probe_quals(JCP(PlannerInfo, a), JCP(SiftAggJoinShape, b))) : c == 3 ? sift_agg_join_dim_raises(JP(PlannerInfo, a), JCP(SiftAggJoinDim, b), JP(Node, in[0])) : c == 4 ? sift_agg_join_memoize_params_may_raise(JP(PlannerInfo, a), JCP(SiftAggJoinShape, b)) : c == 5 ? sift_agg_join_rel_raises(JP(PlannerInfo, a), JCP(RelOptInfo, b), (Relids) (uintptr_t) in[0]) : c == 6 ? sift_agg_join_path_always_read_first(JP(PlannerInfo, a), JP(Path, b), (Relids) (uintptr_t) in[0], in[1] != 0) : c == 7 ? sift_agg_join_dim_always_read(JP(PlannerInfo, a), JP(RelOptInfo, b), (Relids) (uintptr_t) in[0]) : SIFT_U64_PTR(initplan_of(JP(PlannerInfo, a), JCP(Param, b)));
		default:
			*hit = false;
			return 0;
	}
}

/* ---- Multi-statement PG leaf ops (op 500..507) ---- */
static void
jpg_complex(uint32 op, uint64 a, uint64 b, uint64 c, const uint64 *in, int32 nin, uint64 *out)
{
	bool		bf = false;
	int			iv = 0;
	double		dv = 0.0;

	switch (op)
	{
		case 500:
			if (c == 3)
				for (int r = (int) b - 1; (r = bms_next_member(JCP(Bitmapset, a), r)) >= 0;)
				{
					if (r >= (int) b + 192)
					{
						out[3] = (uint64) r;
						return;
					}
					out[(r - (int) b) >> 6] |= UINT64CONST(1) << ((r - (int) b) & 63);
				}
			else if (c == 2)
			{
				Bitmapset  *bs = NULL;
				for (int i = 0; i < nin; i++)
					bs = bms_add_member(bs, (int) (int64) in[i]);
				out[0] = SIFT_U64_PTR(bs);
			}
			else
			{
				List	   *l = NIL;
				for (int i = 0; i < nin; i++)
					l = c == 1 ? lappend_int(l, (int) (int64) in[i]) : lappend(l, (void *) (uintptr_t) in[i]);
				out[0] = SIFT_U64_PTR(l);
			}
			return;
		case 501:
			if (c == 0)
			{
				Bitmapset  *vars = NULL;
				pull_varattnos(JP(Node, a), (Index) b, &vars);
				out[0] = SIFT_U64_PTR(vars);
			}
			else if (c == 1)
			{
				List	   *acc = NIL;
				expression_tree_walker(JP(Node, a), jpg_collect_child_cb, &acc);
				out[0] = SIFT_U64_PTR(acc);
			}
			else if (c <= 5)
			{
				Var		   *v = c == 2 ? makeVar((Index) a, (AttrNumber) (int64) b, (Oid) in[0], (int32) in[1], (Oid) in[2], (Index) in[3]) : copyObject(JP(Var, a));
				if (c == 2 && nin >= 5 && in[4] != 0)
				{
					v->varnosyn = (Index) a;
					v->varattnosyn = (AttrNumber) (int64) b;
				}
				else if (c == 3 || c == 4)
				{
					v->varno = (Index) b;
					v->varnosyn = (Index) in[0];
					if (c == 3)
					{
						v->varattno = (AttrNumber) (int64) in[1];
						v->varattnosyn = (AttrNumber) (int64) in[2];
					}
					else if (in[1] != 0)
					{
						v->varattnosyn = 0;
						v->varnullingrels = NULL;
					}
				}
				else if (c == 5)
					v->varnullingrels = NULL;
				out[0] = SIFT_U64_PTR(v);
			}
			else if (c == 6 || c == 7)
			{
				Param	   *pa = c == 6 ? makeNode(Param) : copyObject(JP(Param, a));
				if (c == 6)
					*pa = (Param) {.xpr = {T_Param}, .paramkind = PARAM_EXTERN, .paramid = (int) a, .paramtype = (Oid) b, .paramtypmod = (int32) in[0], .paramcollid = (Oid) in[1], .location = -1};
				else
					pa->paramid = (int) b;
				out[0] = SIFT_U64_PTR(pa);
			}
			else if (c == 8)
			{
				NullTest   *cp = copyObject(JP(NullTest, a));
				cp->arg = JP(Expr, b);
				out[0] = SIFT_U64_PTR(cp);
			}
			else if (c == 9)
			{
				const Aggref *ag = JCP(Aggref, a);
				Aggref		plain = *ag;
				SiftAggKind pkind = SAGG_COUNT_STAR;
				const bool	pk_ok = (plain.aggfilter = NULL, sift_agg_agg_kind(&plain, &pkind));
				out4(out, (uint64) (ag->aggkind == AGGKIND_NORMAL) | ((uint64) (ag->aggorder != NIL) << 1) | ((uint64) (ag->aggdirectargs != NIL) << 2) | ((uint64) ag->aggvariadic << 3) | ((uint64) (ag->aggfilter != NULL) << 4) | ((uint64) pk_ok << 5) | ((uint64) (ag->aggdistinct != NIL) << 6) | ((uint64) pkind << 8) | ((uint64) ag->agglevelsup << 16) | ((uint64) list_length(ag->args) << 32), list_length(ag->args) == 1 ? SIFT_U64_PTR(((TargetEntry *) linitial(ag->args))->expr) : 0, SIFT_U64_PTR(ag->aggfilter), (uint64) ag->aggtype | ((uint64) ag->inputcollid << 32));
			}
			else
			{
				Aggref	   *gref = copyObject(JP(Aggref, a));
				gref->aggfilter = NULL;
				gref->args = list_make1(makeTargetEntry((Expr *) makeVar(1, (AttrNumber) b, (Oid) in[0], -1, InvalidOid, 0), 1, NULL, false));
				out[0] = SIFT_U64_PTR(gref);
			}
			return;
		case 502:
			if (c == 0)
			{
				OpExpr	   *e = (OpExpr *) make_opclause((Oid) a, (Oid) in[0], false, JP(Expr, b), JP(Expr, in[1]), InvalidOid, (Oid) in[2]);
				set_opfuncid(e);
				if (in[3] == 1)
				{
					NodeSetTag(e, T_NullIfExpr);
					e->opresulttype = (Oid) in[4];
				}
				else if (in[3] == 2)
					NodeSetTag(e, T_DistinctExpr);
				out[0] = SIFT_U64_PTR(e);
			}
			else if (c == 1 || c == 4)
			{
				CaseExpr   *cx = c == 1 ? makeNode(CaseExpr) : copyObject(JP(CaseExpr, a));
				cx->casetype = c == 1 ? (Oid) a : BOOLOID;
				cx->casecollid = c == 1 ? (Oid) b : InvalidOid;
				cx->defresult = JP(Expr, c == 1 ? in[0] : b);
				if (c == 1)
				{
					cx->location = -1;
					for (int i = 1; i + 1 < nin; i += 2)
					{
						CaseWhen   *w = makeNode(CaseWhen);
						*w = (CaseWhen) {.xpr = {T_CaseWhen}, .expr = JP(Expr, in[i]), .result = JP(Expr, in[i + 1]), .location = -1};
						cx->args = lappend(cx->args, w);
					}
				}
				out[0] = SIFT_U64_PTR(cx);
			}
			else if (c == 2)
			{
				CoerceViaIO *co = makeNode(CoerceViaIO);
				*co = (CoerceViaIO) {.xpr = {T_CoerceViaIO}, .arg = JP(Expr, a), .resulttype = TEXTOID, .resultcollid = C_COLLATION_OID, .coerceformat = COERCE_IMPLICIT_CAST, .location = -1};
				out[0] = SIFT_U64_PTR(co);
			}
			else
			{
				ScalarArrayOpExpr *q = makeNode(ScalarArrayOpExpr);
				*q = (ScalarArrayOpExpr) {.xpr = {T_ScalarArrayOpExpr}, .opno = (Oid) a, .opfuncid = get_opcode((Oid) a), .useOr = true, .inputcollid = InvalidOid, .location = -1, .args = list_make2(JP(Node, b), JP(Node, in[0]))};
				out[0] = SIFT_U64_PTR(q);
			}
			return;
		case 503:
			if (c == 0)
			{
				int16		len = 0;
				bool		byval = false;
				char		align = 0;
				get_typlenbyvalalign((Oid) a, &len, &byval, &align);
				out4(out, (uint64) (int64) len, byval, (uint64) (uint8) align, get_typcollation((Oid) a));
			}
			else if (c == 1)
			{
				TypeCacheEntry *tc = lookup_type_cache((Oid) a, TYPECACHE_BTREE_OPFAMILY | TYPECACHE_LT_OPR | TYPECACHE_RANGE_INFO);
				out4(out, tc->btree_opf, tc->lt_opr, tc->rngelemtype != NULL ? SIFT_U64_PTR(tc) : 0, 0);
			}
			else if (c == 2)
			{
				Oid			lh = InvalidOid, rh = InvalidOid;
				SIFT_OUT4(out, op_hashjoinable((Oid) a, (Oid) b) | ((uint64) op_mergejoinable((Oid) a, (Oid) b) << 1) | ((uint64) get_op_hash_functions((Oid) a, &lh, &rh) << 2), lh, rh, 0);
			}
			else if (c == 3)
			{
				Oid			opc = GetDefaultOpClass((Oid) a, BTREE_AM_OID);
				Oid			proc = OidIsValid(opc) ? get_opfamily_proc(get_opclass_family(opc), (Oid) a, (Oid) a, BTEQUALIMAGE_PROC) : InvalidOid;
				out[0] = OidIsValid(proc) && DatumGetBool(OidFunctionCall1(proc, ObjectIdGetDatum(get_opclass_input_type(opc))));
			}
			else if (c == 4)
			{
				Oid			typid = InvalidOid, collid = InvalidOid;
				int32		typmod = -1;
				if (b != 0)
					get_atttypetypmodcoll((Oid) a, (AttrNumber) b, &typid, &typmod, &collid);
				out4(out, b == 0 ? get_array_type((Oid) a) : typid, (uint64) (int64) typmod, collid, b != 0 ? get_atttype((Oid) a, (AttrNumber) b) : 0);
			}
			else if (c == 5)
			{
				RangeBound	lo, hi;
				bool		empty = false;
				range_deserialize(lookup_type_cache((Oid) a, TYPECACHE_RANGE_INFO), DatumGetRangeTypeP((Datum) b), &lo, &hi, &empty);
				out4(out, (uint64) empty | ((uint64) lo.infinite << 1) | ((uint64) lo.inclusive << 2) | ((uint64) hi.infinite << 3) | ((uint64) hi.inclusive << 4), lo.infinite ? 0 : (uint64) datum_i64_leaf((Oid) a, lo.val), hi.infinite ? 0 : (uint64) datum_i64_leaf((Oid) a, hi.val), 0);
			}
			else if (c == 6)
			{
				TypeCacheEntry *tc = JP(TypeCacheEntry, a);
				RangeType  *ra = JP(RangeType, b), *rb = JP(RangeType, in[0]);
				if (in[1] == 0)
				{
					RangeBound	la, ua, lb, ub;
					bool		ea, eb;
					range_deserialize(tc, ra, &la, &ua, &ea);
					range_deserialize(tc, rb, &lb, &ub, &eb);
					out[0] = (uint64) (int64) range_cmp_bounds(tc, &la, &lb);
				}
				else
					out[0] = range_overlaps_internal(tc, ra, rb);
			}
			else if (c == 7)
			{
				bool		rev = false;
				SIFT_OUT4(out, OidIsValid(get_equality_op_for_ordering_op((Oid) a, &rev)), rev, 0, 0);
			}
			else
			{
				const bool	in_tx = IsTransactionState();
				const TimestampTz ts = in_tx ? GetCurrentTransactionStartTimestamp() : 0;
				out4(out, a != 0 ? has_subclass((Oid) a) : 0, GetUserId(), in_tx && !TIMESTAMP_NOT_FINITE(ts), (uint64) ts);
			}
			return;
		case 504:
			if (c <= 1)
			{
				const RangeTblEntry *rte = in[0] == 1 ? rt_fetch((Index) b, JP(List, a)) : in[0] == 2 ? JCP(RangeTblEntry, a) : planner_rt_fetch((Index) b, JP(PlannerInfo, a));
				if (c == 0)
					out4(out, (uint64) rte->rtekind | ((uint64) rte->inh << 8) | ((uint64) rte->lateral << 9) | ((uint64) rte->self_reference << 10) | ((uint64) (rte->securityQuals != NIL) << 11) | ((uint64) (rte->tablesample != NULL) << 12) | ((uint64) (uint8) rte->relkind << 16), rte->relid, rte->ctelevelsup, SIFT_U64_PTR(rte));
				else
					out4(out, SIFT_U64_PTR(rte->subquery), SIFT_U64_PTR(rte->values_lists), SIFT_U64_PTR(rte->functions), SIFT_U64_PTR(rte->ctename));
			}
			else if (c == 2)
			{
				PlannerInfo *rt = JP(PlannerInfo, a);
				if (b != 0)
					rt->glob->relationOids = lappend_oid(rt->glob->relationOids, (Oid) b);
				if (rt->glob != NULL)
					out4(out, SIFT_U64_PTR(rt->glob->subroots), SIFT_U64_PTR(rt->glob->subplans), 0, 0);
			}
			else if (c == 3)
			{
				const Path *p = JCP(Path, a);
				uint64		sub = 0;
				SIFT_OUT4(out, (uint64) jpg_path_tag_code(p, &sub) | ((uint64) jpg_scan_path_tag(p) << 8) | ((uint64) (p->param_info != NULL) << 9) | ((uint64) (p->parent != NULL && IS_UPPER_REL(p->parent)) << 10) | ((uint64) p->parallel_safe << 11) | ((uint64) p->parallel_aware << 12) | ((uint64) (p->pathkeys != NIL) << 13) | ((uint64) (p->parent != NULL && p->parent->reloptkind == RELOPT_BASEREL) << 14) | ((uint64) (p->parent != NULL && p->parent->reloptkind == RELOPT_OTHER_MEMBER_REL) << 15) | ((uint64) (p->pathtype == T_SeqScan) << 16) | ((uint64) (p->pathtype == T_ValuesScan) << 17) | ((uint64) (p->pathtype == T_IndexOnlyScan) << 18), sub, SIFT_U64_PTR(p->parent), SIFT_U64_PTR(p->param_info));
			}
			else if (c == 4)
			{
				const Path *p = JCP(Path, a);
				if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
					out[0] = SIFT_U64_PTR(IsA(p, AppendPath) ? JCP(AppendPath, a)->subpaths : JCP(MergeAppendPath, a)->subpaths);
				else if (IsA(p, SubqueryScanPath))
					out[0] = SIFT_U64_PTR(JCP(SubqueryScanPath, a)->subpath);
				else if (IsA(p, RecursiveUnionPath))
					out4(out, SIFT_U64_PTR(JCP(RecursiveUnionPath, a)->leftpath), SIFT_U64_PTR(JCP(RecursiveUnionPath, a)->rightpath), 0, 0);
				else if (IsA(p, SetOpPath))
				{
#if PG_VERSION_NUM >= 180000
					out4(out, SIFT_U64_PTR(JCP(SetOpPath, a)->leftpath), SIFT_U64_PTR(JCP(SetOpPath, a)->rightpath), 0, 0);
#else
					out[0] = SIFT_U64_PTR(JCP(SetOpPath, a)->subpath);
#endif
				}
			}
			else if (c == 5)
			{
				const IndexPath *ip = JCP(IndexPath, a);
				List	   *rinfos = NIL;
				foreach_node(IndexClause, ic, ip->indexclauses)
					rinfos = lappend(rinfos, ic->rinfo);
				out4(out, SIFT_U64_PTR(rinfos), SIFT_U64_PTR(ip->indexinfo), ip->indexclauses != NIL ? SIFT_U64_PTR(linitial_node(IndexClause, ip->indexclauses)->rinfo) : 0, 0);
			}
			else
			{
#if PG_VERSION_NUM < 190000
				out4(out, SIFT_U64_PTR(JCP(UniquePath, a)->subpath->pathtarget), JCP(UniquePath, a)->umethod == UNIQUE_PATH_HASH, 0, 0);
#else
				out4(out, SIFT_U64_PTR(JCP(UniquePath, a)->subpath->pathtarget), 0, 0, 0);
#endif
			}
			return;
		case 505:
			if (c == 0)
			{
				QualCost	qc = {0};
				if (in[0] == 0)
					cost_qual_eval(&qc, JP(List, b), JP(PlannerInfo, a));
				else
					cost_qual_eval_node(&qc, JP(Node, b), JP(PlannerInfo, a));
				out4(out, f64_u64(qc.startup), f64_u64(qc.per_tuple), 0, 0);
			}
			else if (c == 1)
				SIFT_OUT4(out, pathkeys_count_contained_in(JP(List, a), JP(List, b), &iv), (uint64) iv, 0, 0);
			else if (c == 2)
			{
				get_tablespace_page_costs((Oid) a, &dv, NULL);
				out[0] = f64_u64(dv);
			}
			else if (c == 3)
			{
				Path		sort;
				const Path *tot = JCP(Path, b);
				sift_cost_internal_sort(&sort, JP(PlannerInfo, a), tot->total_cost, tot->rows, tot->pathtarget != NULL ? tot->pathtarget->width : 0, 0.0, work_mem, -1.0);
				out[0] = f64_u64(sort.total_cost);
			}
			else if (c == 4)
			{
				PlannerInfo *root = JP(PlannerInfo, a);
				RelOptInfo *outer = JP(RelOptInfo, b), *inner = JP(RelOptInfo, in[0]);
				SpecialJoinInfo *own = copyObject(JP(SpecialJoinInfo, in[1]));
				List	   *rlist = NIL;
				RelOptInfo *rel;
				own->min_lefthand = own->syn_lefthand = bms_copy(outer->relids);
				rel = build_join_rel(root, (Relids) (uintptr_t) in[2], outer, inner, own, NIL, &rlist);
				add_paths_to_joinrel(root, rel, outer, inner, JOIN_LEFT, own, rlist);
				set_cheapest(rel);
			}
			else if (c == 5)
			{
				const CustomPathMethods *ms[4] = {&sift_agg_join_path_methods, &sift_agg_asof_path_methods, &sift_agg_batch_agg_path_methods, &sift_agg_push_path_methods};
				RelOptInfo *rel = JP(RelOptInfo, a);
				CustomPath *cp = b == 0 ? makeNode(CustomPath) : (CustomPath *) sift_agg_make_path(rel, ms[b], u64_f64(in[0]), u64_f64(in[1]), u64_f64(in[2]), NIL, JP(List, in[3]), JP(List, in[4]));
				if (b == 0)
					*cp = (CustomPath) {.path = {.type = T_CustomPath, .pathtype = T_CustomScan, .parent = rel, .pathtarget = rel->reltarget, .rows = clamp_row_est(u64_f64(in[2])), .startup_cost = u64_f64(in[0]), .total_cost = u64_f64(in[1]), .parallel_aware = (in[6] & 1) != 0, .parallel_safe = (in[6] & 2) != 0, .parallel_workers = (int) (int64) in[7]}, .custom_paths = JP(List, in[4]), .custom_private = JP(List, in[3]), .methods = ms[0]};
				if (nin >= 6 && (int64) in[5] >= 0)
					sift_pg_path_set_disabled_nodes(&cp->path, (int32) in[5]);
				sift_agg_force_price(&cp->path);
				out[0] = SIFT_U64_PTR(cp);
			}
			else if (c == 6)
			{
				const CustomScanMethods *ms[4] = {&sift_agg_join_plan_methods, &sift_agg_asof_plan_methods, &sift_agg_batch_agg_plan_methods, &sift_agg_push_plan_methods};
				CustomScan *cs = makeNode(CustomScan);
				*cs = (CustomScan) {.scan = {.plan = {.type = T_CustomScan, .targetlist = JP(List, in[0]), .qual = JP(List, in[1])}}, .flags = (uint32) in[2], .custom_plans = JP(List, in[3]), .custom_scan_tlist = JP(List, in[4]), .custom_private = JP(List, in[5]), .custom_exprs = JP(List, in[6]), .methods = ms[b]};
				out[0] = SIFT_U64_PTR(&cs->scan.plan);
			}
			else
			{
				PlannerInfo *root = JP(PlannerInfo, a);
				RelOptInfo *jr = JP(RelOptInfo, b), *ir = JP(RelOptInfo, in[0]);
				JoinPathExtraData *ex = JP(JoinPathExtraData, in[1]);
				List	   *mat = NIL;
				ListCell   *lc;
				foreach(lc, jr->pathlist)
				{
					Path	   *p = lfirst(lc);
					bool		hit = false;
					for (int i = 3; i < nin && !hit; i++)
						hit = (uintptr_t) p == (uintptr_t) in[i];
					if (hit)
					{
						NestPath   *nest = memcpy(palloc(sizeof(NestPath)), p, sizeof(NestPath));
						Path	   *inner = &sift_create_material_path(ir, nest->jpath.innerjoinpath)->path;
						JoinCostWorkspace cost;
						nest->jpath.innerjoinpath = inner;
						sift_initial_cost_materialized_nestloop(root, &cost, (JoinType) (int) in[2], nest->jpath.outerjoinpath, inner, ex);
						final_cost_nestloop(root, nest, &cost, ex);
						mat = lappend(mat, nest);
						jr->pathlist = foreach_delete_current(jr->pathlist, lc);
					}
				}
				foreach_ptr(Path, p, mat)
					add_path(jr, p);
				list_free(mat);
			}
			return;
		case 506:
			if (c == 0)
			{
				TupleTableSlot *s = ExecProcNode(JP(PlanState, a));
				out4(out, SIFT_U64_PTR(s), TupIsNull(s), 0, 0);
			}
			else if (c == 1 || c == 2)
				SIFT_OUT4(out, (uint64) (c == 1 ? ExecEvalExpr(JP(ExprState, a), JP(ExprContext, b), &bf) : slot_getattr(JP(TupleTableSlot, a), (int) b, &bf)), bf, 0, 0);
			else if (c == 3)
			{
				TupleTableSlot *s = JP(TupleTableSlot, a);
				if (b != 0)
					slot_getallattrs(s);
				out4(out, SIFT_U64_PTR(s->tts_values), SIFT_U64_PTR(s->tts_isnull), SIFT_U64_PTR(s->tts_tupleDescriptor), s->tts_tupleDescriptor != NULL ? (uint64) s->tts_tupleDescriptor->natts : 0);
			}
			else if (c == 4)
			{
				MinimalTuple mt = ExecFetchSlotMinimalTuple(JP(TupleTableSlot, a), &bf);
				out4(out, SIFT_U64_PTR(mt), mt->t_len, 0, 0);
			}
			else if (c == 5)
			{
				struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) a));
				out4(out, SIFT_U64_PTR(VARDATA_ANY(t)), VARSIZE_ANY_EXHDR(t), 0, 0);
			}
			else if (c == 6)
			{
				AttrNumber	cols[2] = {(AttrNumber) in[0], (AttrNumber) in[1]};
				Oid			ops[2] = {(Oid) in[2], (Oid) in[3]}, colls[2] = {InvalidOid, InvalidOid};
				bool		nf[2] = {false, false};
				out[0] = SIFT_U64_PTR(tuplesort_begin_heap((TupleDesc) (uintptr_t) a, 2, cols, ops, colls, nf, work_mem, NULL, TUPLESORT_NONE));
			}
			else if (c == 7)
			{
				SiftNodeInstr *ins = JP(SiftNodeInstr, a);
				InstrEndLoop(ins);
				out4(out, f64_u64(ins->ntuples), f64_u64(ins->nfiltered1), f64_u64(ins->nfiltered2), f64_u64(ins->nloops));
			}
			else
			{
				MemoryContextCallback *cb = MemoryContextAllocZero((MemoryContext) (uintptr_t) a, sizeof(MemoryContextCallback));
				cb->func = in[0] == 2 ? jpg_rels_reset_cb : in[0] == 1 ? jpg_shared_dim_forget_cb : jpg_batch_reg_gone_cb;
				cb->arg = (void *) (uintptr_t) b;
				MemoryContextRegisterResetCallback((MemoryContext) (uintptr_t) a, cb);
			}
			return;
		case 507:
			if (c == 0 || c == 1)
			{
				int64		lo = 0, hi = 0;
				SIFT_OUT4(out, c == 0 ? sift_agg_stat_int_span(JP(PlannerInfo, a), JCP(Var, b), true, &lo, &hi, NULL, NULL) : agg_interval_day_bounds(JP(Node, a), JP(List, b), JP(List, in[0]), &lo, &hi), (uint64) lo, (uint64) hi, 0);
			}
			else if (c == 2)
			{
				const AttrNumber lead = in[2] != 0 ? sift_agg_lead_heap_att(JCP(IndexOptInfo, in[3])) : sift_agg_base_lead_att((Oid) in[3], in[4] != 0, JCP(IndexOptInfo, in[5]));
				SIFT_OUT4(out, f64_u64(sift_agg_join_key_share(JP(PlannerInfo, a), JP(RelOptInfo, b), lead, JCP(Var, in[0]), JP(RelOptInfo, in[1]), JCP(Var, in[6]), &dv)), f64_u64(dv), 0, 0);
			}
			else if (c == 3)
			{
				Cost		open = 0.0, scan = 0.0;
				if (in[3] == 0)
					sift_agg_agg_cost(JP(PlannerInfo, a), JP(RelOptInfo, b), JP(IndexOptInfo, in[0]), JP(SiftAggSpec, in[1]), u64_f64(in[2]), &open, &scan);
				else
					sift_agg_table_spec_cost(JP(PlannerInfo, a), JP(RelOptInfo, b), (Oid) in[0], JP(SiftAggSpec, in[1]), u64_f64(in[2]), &open, &scan);
				out4(out, f64_u64(open), f64_u64(scan), 0, 0);
			}
			else if (c == 4)
			{
				Node	   *f = NULL;
				SIFT_OUT4(out, sift_cte_fold_consts(JP(Node, a), &f), SIFT_U64_PTR(f), 0, 0);
			}
			else if (c == 5)
				SIFT_OUT4(out, (uint64) sift_agg_vec_datum(JCP(SiftVec, a), (uint32) b, (Oid) in[0], (int16) in[1], &bf), bf, 0, 0);
			else if (c == 6)
			{
				SiftAsofHit h = sift_asof_probe(JP(SiftAsofStream, a), (int64) b, (in[1] & 1) != 0, (int64) in[0], (in[1] & 2) != 0);
				out4(out, h.found, h.tag, (uint64) h.ts, 0);
			}
			else if (c == 7)
			{
				const SiftStoreOps *ops = in[0] == 1 ? sift_store_ops_require((Oid) a, b != 0) : sift_store_ops_for_oid((Oid) a, b != 0);
				out4(out, SIFT_U64_PTR(ops), ops != NULL && ops->zone != NULL, ops != NULL && ops->conn != NULL, ops != NULL && ops->scope != NULL && ops->scope->route_key != NULL);
			}
			else if (c == 8)
			{
				const SiftStoreOps *ops = JCP(SiftStoreOps, a);
				if (b == 10)
					out[0] = ops != NULL && ops->conn != NULL;
				else if (b == 0)
				{
					Oid			pidx = InvalidOid;
					SIFT_OUT4(out, (uint64) (int64) ops->conn->conn((Relation) (uintptr_t) in[0], (Relation) (uintptr_t) in[1], (AttrNumber) in[2], (Oid) in[3], (AttrNumber) in[4], &pidx), pidx, 0, 0);
				}
				else if (b == 1)
					SIFT_OUT4(out, SIFT_U64_PTR(ops->conn->proof((Relation) (uintptr_t) in[0], (int) in[1], JP(SiftConnStamp, in[2]), &bf)), bf, 0, 0);
				else if (b == 2)
					ops->scope->router_counts(JCP(struct SiftScopeRouter, in[0]), JP(int64, in[1]), JP(int64, in[2]));
				else if (b == 3)
				{
					SiftAggSpec *sp = JP(SiftAggSpec, in[0]);
					struct SiftStoreQuals *sq = ops->zone->compile_quals((Relation) (uintptr_t) in[1], sp->indexqual, sp->jsonqual, CurrentMemoryContext);
					ops->zone->bind_quals((Relation) (uintptr_t) in[1], sq, JP(ExprContext, in[2]));
					ops->zone->scan_table(sp, JP(SiftAggGroup, in[3]), (Relation) (uintptr_t) in[1], sq, (Snapshot) (uintptr_t) in[4], NULL, 0, JP(SiftAggScanStats, in[5]), NULL, NULL, NULL);
				}
				else
				{
					SiftAggSpec *sp = JP(SiftAggSpec, in[0]);
					IndexRuntimeKeyInfo *rtkeys = NULL;
					ScanKey		keys;
					int			nkeys = 0, nrt = 0;
					sift_agg_qual_scankeys(JP(PlanState, in[1]), sp->jsonqual, (Relation) (uintptr_t) in[3], sp->indexqual, 0, &keys, &nkeys, &rtkeys, &nrt);
					if (nrt > 0)
						ExecIndexEvalRuntimeKeys(JP(ExprContext, in[2]), rtkeys, nrt);
					ops->zone->scan_run(sp, JP(SiftAggGroup, in[4]), (Relation) (uintptr_t) in[5], (Relation) (uintptr_t) in[3], keys, nkeys, (Snapshot) (uintptr_t) in[6], NULL, 0, sift_agg_scope_router(sp), JP(SiftAggScanStats, in[7]), NULL, NULL, NULL);
				}
			}
			else if (c == 9)
			{
				AttrNumber	att = 0;
				SIFT_OUT4(out, SIFT_U64_PTR(sift_dimcache_whole_table(JP(PlanState, a), (AttrNumber) b, &att)), (uint64) (int64) att, 0, 0);
			}
			else if (c == 10)
				out[0] = SIFT_U64_PTR(sift_agg_doc_present_var(JP(AggPlan, a), JP(Expr, b), &iv));
			else
				out[0] = f64_u64(sift_agg_group_spill_cost(JCP(SiftAggSpec, a), u64_f64(b), u64_f64(in[0]), &dv));
			return;
		default: return;
	}
}

SiftStatus
sift_jpg_op(uint32 op, uint64 a, uint64 b, uint64 c, const uint64 *in, int32 nin, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		bool		hit = false;
		out[0] = jpg_flat(op, a, b, c, in, out, &hit);
		if (!hit)
			jpg_complex(op, a, b, c, in, nin, out);
	}
	SIFT_HOST_CATCH();
	return st;
}
