/*
 * host_pg/bm25_pg_maint.c - Thin PG leaf primitives, staging/maint/planner hooks,
 * and SQL trampolines for BM25 Slice B (Rust `bm25::pg_b`).
 */
#include "host_pg/ffi_pg.h"
#include "access/nbtree.h"
#include "access/xact.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_statistic.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/prep.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "storage/lock.h"
#include "tcop/utility.h"
#include "utils/fmgroids.h"
#include "utils/selfuncs.h"
#include "utils/timestamp.h"
#include "agg/hybrid/int.h"
#include "agg/join/join.h"
#include "agg/join/push.h"
#include "agg/live.h"
#include "agg/scope/scope.h"
#include "bm25/build/int.h"
#include "bm25/doctext.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/merge/merge.h"
#include "bm25/planner/int.h"
#include "bm25/score_fallback.h"
#include "bm25/segment/sql.h"
#include "bm25/semi_cache.h"
#include "core/bounds.h"
#include "core/catalog.h"
#include "core/dispatch.h"
#include "core/f1/lane.h"
#include "core/maint/dir_maint.h"
#include "core/maint/int.h"
#include "core/maint/vacuum.h"
#include "core/reads.h"
#include "core/restrict.h"
#include "core/shm/dsmreg.h"
#include "core/spill_gate.h"
#include "core/sql/sql.h"
#include "core/subxact.h"

typedef struct Bm25PgCall {
	void *p[8];
	int64 i[8];
	uint64 u[8];
	double f[4];
	bool b[4];
} Bm25PgCall;
typedef struct Bm25VerifyWrap {
	Relation index;
	SiftDirSnapshot *snap;
	const SiftSegEntry *seg;
	MemoryContext cxt;
	Snapshot snapshot;
	void *rs_vctx;
	SiftErrCtx errctx;
} Bm25VerifyWrap;
typedef struct FailureNoteCb {
	const ErrorData *err;
	bool p0_drain;
	TimestampTz next_retry;
} FailureNoteCb;

extern SiftStatus sift_rs_bm25_pg_entry(int32 id, Bm25PgCall *c, SiftErrBuf *err);
extern SiftStatus sift_rs_bm25_sql_entry(int32 id, FunctionCallInfo fcinfo, uint64 *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_bm25_pg_op(int32 op, Bm25PgCall *c, SiftErrBuf *err);
extern void sift_rs_bm25_merge_worker(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_bm25_upper_paths(PlannerInfo *r, int st, RelOptInfo *in, RelOptInfo *out, void *ex, int qlevel, bool is_base_rel);
extern void sift_rs_bm25_score_planner_prep(Query *parse, bool enable_scan, bool has_am);
extern void sift_rs_bm25_stage_xact(int kind, int *speculating);
extern Node *bm25_returning_lookup_rs(Node *node, List **seen, List *tlist);
extern void bm25_v_step_store_rs(void *arg);
extern void bm25_heap_check_tramp_rs(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state);
extern void bm25_run_with_agg_force(void (*cb) (void *), void *ctx);
extern bool sift_col_is_index_oid(Oid oid);
extern PGDLLEXPORT Datum sift_col_verify(PG_FUNCTION_ARGS);
extern void bm25_wbuf_dsm_init_cb(void *base, Size stride);
extern bool bm25_wbuf_page_skip_cb(void *arg, Page page);
extern int bm25_wbuf_collect_docs_cb(void *arg, Page page, Size *offs, ItemPointerData *tids);
extern void bm25_wbuf_flag_doc_cb(Page page, Size off);
extern void bm25_v_step_seg(void *arg);
extern void bm25_v_step_totals(void *arg);
extern void bm25_v_step_heap(void *arg);
extern void bm25_bd_imm_cb(Relation i, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *s, IndexBulkDeleteResult *st);
extern void bm25_refresh_dead_cb(Relation i);
extern Plan *bm25_plan_scan_cb(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp);
extern Plan *bm25_plan_count_cb(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp);
#ifdef SIFT_TESTING
extern bool bm25_mem_watch_gone_cb(void *arg);
extern void bm25_test_merge_term_cb(uint32 nterms, uint64 df);
#endif

bool sift_test_wbuf_narrow = false;
uint64 sift_planner_epoch = 0;
int sift_filter_pushdown = SIFT_PUSHDOWN_ON;
#ifdef SIFT_TESTING
int sift_test_build_peak = 0, sift_test_page_text = 0, sift_test_fail_merge = 0, sift_test_fail_who = 0, sift_test_phase_gate = 0;
static MemoryContextCallback mem_watch_cb;
#endif
static _Thread_local SiftPageEdit pg_b_ed;
static _Thread_local SiftMemTracker pg_b_mt, pg_b_mt_promote, pg_b_mt_merge, pg_b_mt_inner;
static _Thread_local SiftMaintInputs pg_b_mi;
static int pg_b_speculating = 0;
static ExecutorRun_hook_type prev_run;
static ProcessUtility_hook_type prev_utility;
static set_rel_pathlist_hook_type prev_pathlist_hook;
static set_join_pathlist_hook_type prev_join_hook;
static create_upper_paths_hook_type prev_upper_hook;
static planner_hook_type prev_planner_hook;

extern void bm25_pg_start_xact_cmd(void);
static void pg_b_call(int32 id, Bm25PgCall *c) { SIFT_RS_CALL(NULL, sift_rs_bm25_pg_entry(id, c, &_sift_eb)); }
void bm25_pg_start_xact_cmd(void) {
	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
}
static Datum pg_b_sql(int32 id, FunctionCallInfo fcinfo) {
	uint64 out = 0;
	bool isnull = false;
	SIFT_RS_CALL(NULL, sift_rs_bm25_sql_entry(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return (Datum) out;
}
static bytea *mk_bytea(const void *p, Size n) {
	bytea *b = palloc(VARHDRSZ + n);
	SET_VARSIZE(b, VARHDRSZ + n);
	memcpy(VARDATA(b), p, n);
	return b;
}
static void v_after_store(void *arg) { (void) arg; }
static const SiftF1VerifyOps bm25_vops = {.tracker_name = "bm25_verify", .cxt_name = "sift verify", .step_store = bm25_v_step_store_rs, .after_store = v_after_store, .step_segment = bm25_v_step_seg, .step_totals = bm25_v_step_totals, .step_heap = bm25_v_step_heap};
#ifdef SIFT_TESTING
static void mem_watch_gone(void *arg) {
	if (bm25_mem_watch_gone_cb(arg))
		sift_test_merge_term = NULL;
}
#endif
static void wbuf_dsm_init_cb(SIFT_DSM_INIT_ARGS) { bm25_wbuf_dsm_init_cb((void *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr), PG_CACHE_LINE_SIZE); }
static void run_step_tramp(void *arg) { ((StepFn) ((void **) arg)[2]) (((void **) arg)[0], ((void **) arg)[1], ((void **) arg)[3]); }
static bool stamp_failure_tramp(SiftMetaPageData *meta, void *arg) {
	FailureNoteCb *fn = arg;
	Bm25PgCall c = {.p = {(void *) fn->err->message}, .i = {0, GetCurrentTimestamp(), fn->err->sqlerrcode, meta->maint_failed_at, meta->maint_requested_at}, .u = {meta->flags, meta->failures_total}, .b = {fn->p0_drain}};
	pg_b_call(46, &c);
	meta->flags = (uint32) c.u[1];
	meta->failures_total = c.u[2];
	meta->maint_failed_at = c.i[1];
	meta->maint_requested_at = c.i[2];
	meta->maint_errcode = (int32) c.i[3];
	strlcpy(meta->maint_errmsg, fn->err->message ? fn->err->message : "", sizeof(meta->maint_errmsg));
	fn->next_retry = meta->maint_requested_at + sift_maint_kind_backoff_ms(meta, fn->p0_drain) * INT64CONST(1000);
	return true;
}
static void warn_failure_msg(const char *kind, const char *name, Relation index, ErrorData *err) {
	ereport(WARNING, (errcode(err->sqlerrcode), errmsg("%s index \"%s\": maintenance failed: %s", kind, name, err->message), errdetail("It is retried later, after a growing delay."), index ? errhint("Inspect SELECT * FROM sift.health(%s); or retry with SELECT sift.merge(%s);", quote_literal_cstr(sift_index_ident(index)), quote_literal_cstr(sift_index_ident(index))) : 0));
}
static bool semi_bad_walker(Node *n, void *c) { return n && (IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, Param) || expression_tree_walker(n, semi_bad_walker, c)); }
static bool score_node_walker(Node *node, ScoreRefs *refs) {
	const SiftCatalog *cat;
	if (node == NULL)
		return false;
	if (IsA(node, FuncExpr) && (cat = sift_catalog(), ((FuncExpr *) node)->funcid == cat->score_func || ((FuncExpr *) node)->funcid == cat->max_score_func) && sift_is_score_expr(node, refs->relid, NULL)) {
		refs->found = list_append_unique(refs->found, node);
		return false;
	}
	return expression_tree_walker(node, score_node_walker, refs);
}
static bool score_func_walker(Node *node, List **found) {
	const SiftCatalog *cat = sift_catalog();
	if (node == NULL)
		return false;
	if (IsA(node, Query))
		return query_tree_walker((Query *) node, score_func_walker, found, 0);
	if (IsA(node, FuncExpr) && (((FuncExpr *) node)->funcid == cat->score_func || ((FuncExpr *) node)->funcid == cat->max_score_func)) {
		if (found == NULL)
			return true;
		*found = list_append_unique(*found, node);
		return false;
	}
	return expression_tree_walker(node, score_func_walker, found);
}
static Node *returning_mut_cb(Node *node, void **rs) {
	const SiftCatalog *cat = sift_catalog();
	Node *r;
	if (node == NULL)
		return NULL;
	if (IsA(node, FuncExpr) && (((FuncExpr *) node)->funcid == cat->score_func || ((FuncExpr *) node)->funcid == cat->max_score_func) && (r = bm25_returning_lookup_rs(node, (List **) &rs[1], ((ModifyTable *) rs[0])->plan.lefttree->targetlist)) != NULL)
		return r;
	return expression_tree_mutator(node, returning_mut_cb, rs);
}
static Bm25PgCall plan_node_info(Node *n) {
	switch (nodeTag(n)) {
		case T_Var: return (Bm25PgCall) {.p = {n, ((Var *) n)->varnullingrels}, .i = {0, 1, ((Var *) n)->varno, ((Var *) n)->varattno, ((Var *) n)->varlevelsup}, .u = {((Var *) n)->vartype}};
		case T_Const: return (Bm25PgCall) {.p = {n}, .i = {0, 2}, .u = {((Const *) n)->consttype, (uint64) ((Const *) n)->constvalue, ((Const *) n)->constcollid}, .b = {((Const *) n)->constisnull}};
		case T_Param: return (Bm25PgCall) {.p = {n}, .i = {0, 3, ((Param *) n)->paramkind}, .u = {((Param *) n)->paramtype}};
		case T_OpExpr: return (Bm25PgCall) {.p = {n, ((OpExpr *) n)->args}, .i = {0, 4}, .u = {((OpExpr *) n)->opno}};
		case T_FuncExpr: return (Bm25PgCall) {.p = {n, ((FuncExpr *) n)->args}, .i = {0, 5}, .u = {((FuncExpr *) n)->funcid}, .b = {((FuncExpr *) n)->funcid == F_FLOAT8_FLOAT4}};
		case T_BoolExpr: return (Bm25PgCall) {.p = {n, ((BoolExpr *) n)->args}, .i = {0, 6, ((BoolExpr *) n)->boolop}};
		case T_NullTest: return (Bm25PgCall) {.p = {n, ((NullTest *) n)->arg}, .i = {0, 7, ((NullTest *) n)->nulltesttype}, .b = {((NullTest *) n)->argisrow}};
		case T_ScalarArrayOpExpr: return (Bm25PgCall) {.p = {n, ((ScalarArrayOpExpr *) n)->args}, .i = {0, 8}, .u = {((ScalarArrayOpExpr *) n)->opno}, .b = {((ScalarArrayOpExpr *) n)->useOr}};
		case T_RelabelType: return (Bm25PgCall) {.p = {n, ((RelabelType *) n)->arg}, .i = {0, 9}};
		case T_RestrictInfo: return (Bm25PgCall) {.p = {n, ((RestrictInfo *) n)->clause, ((RestrictInfo *) n)->mergeopfamilies}, .i = {0, 10}, .u = {((RestrictInfo *) n)->security_level}};
		case T_ArrayExpr: return (Bm25PgCall) {.p = {n, ((ArrayExpr *) n)->elements}, .i = {0, 11}};
		case T_Aggref: return (Bm25PgCall) {.p = {n, ((Aggref *) n)->args}, .i = {0, 12}, .b = {((Aggref *) n)->aggdistinct == NIL && ((Aggref *) n)->aggorder == NIL && ((Aggref *) n)->aggfilter == NULL && ((Aggref *) n)->aggkind == AGGKIND_NORMAL && ((Aggref *) n)->agglevelsup == 0 && ((Aggref *) n)->aggsplit == AGGSPLIT_SIMPLE, ((Aggref *) n)->aggfnoid == F_COUNT_, ((Aggref *) n)->aggfnoid == F_COUNT_ANY}};
		case T_TargetEntry: return (Bm25PgCall) {.p = {n, ((TargetEntry *) n)->expr, ((TargetEntry *) n)->resname}, .i = {0, 13, ((TargetEntry *) n)->resno}, .b = {((TargetEntry *) n)->resjunk}};
		case T_Limit: return (Bm25PgCall) {.p = {n, ((Limit *) n)->plan.lefttree, ((Limit *) n)->plan.qual, ((Limit *) n)->limitCount, ((Limit *) n)->limitOffset, ((Limit *) n)->plan.righttree}, .i = {0, 14, ((Limit *) n)->limitOption}};
		case T_CustomScan: return (Bm25PgCall) {.p = {n, ((CustomScan *) n)->scan.plan.lefttree, ((CustomScan *) n)->scan.plan.qual, ((CustomScan *) n)->custom_private, ((CustomScan *) n)->custom_plans, ((CustomScan *) n)->scan.plan.righttree}, .i = {0, 15, ((CustomScan *) n)->methods == &sift_scan_plan_methods ? 1 : (((CustomScan *) n)->methods == &sift_count_plan_methods ? 2 : (((CustomScan *) n)->methods == &sift_hybrid_plan_methods ? 3 : 0))}};
		case T_CustomPath: return (Bm25PgCall) {.p = {n, ((CustomPath *) n)->path.pathkeys, ((CustomPath *) n)->custom_private}, .i = {0, 16, ((CustomPath *) n)->methods == &sift_scan_path_methods ? 1 : (((CustomPath *) n)->methods == &sift_count_path_methods ? 2 : (((CustomPath *) n)->methods == &sift_fallback_path_methods ? 4 : 0)), ((CustomPath *) n)->path.parallel_workers}, .u = {((CustomPath *) n)->flags}, .f = {((CustomPath *) n)->path.rows, ((CustomPath *) n)->path.startup_cost, ((CustomPath *) n)->path.total_cost}, .b = {((CustomPath *) n)->path.parallel_safe, ((CustomPath *) n)->path.parallel_aware}};
		case T_ProjectionPath: return (Bm25PgCall) {.p = {n, ((ProjectionPath *) n)->subpath}, .i = {0, 17}};
		case T_AppendPath: return (Bm25PgCall) {.p = {n, ((AppendPath *) n)->subpaths}, .i = {0, 18}};
		case T_MergeAppendPath: return (Bm25PgCall) {.p = {n, ((MergeAppendPath *) n)->subpaths}, .i = {0, 19}};
		case T_SortPath: return (Bm25PgCall) {.p = {n, ((SortPath *) n)->subpath}, .i = {0, 20}};
		case T_GatherPath: return (Bm25PgCall) {.p = {n, ((GatherPath *) n)->subpath}, .i = {0, 21}};
		case T_BitmapHeapPath: return (Bm25PgCall) {.p = {n, ((BitmapHeapPath *) n)->bitmapqual, ((BitmapHeapPath *) n)->path.param_info}, .i = {0, 22}, .f = {0, ((BitmapHeapPath *) n)->path.total_cost}, .b = {((BitmapHeapPath *) n)->path.parallel_safe}};
		case T_BitmapAndPath: return (Bm25PgCall) {.p = {n, ((BitmapAndPath *) n)->bitmapquals}, .i = {0, 23}};
		case T_BitmapOrPath: return (Bm25PgCall) {.p = {n, ((BitmapOrPath *) n)->bitmapquals}, .i = {0, 24}};
		case T_IndexPath: return (Bm25PgCall) {.p = {n, ((IndexPath *) n)->indexinfo, ((IndexPath *) n)->indexclauses}, .i = {0, 25}, .f = {((IndexPath *) n)->indextotalcost}};
		case T_Result: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 26}, .b = {((Result *) n)->resconstantqual != NULL}};
		case T_Gather: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 27}};
		case T_GatherMerge: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 28}};
		case T_IncrementalSort: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 29}};
		case T_MergeAppend: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, ((MergeAppend *) n)->mergeplans, 0, ((Plan *) n)->righttree}, .i = {0, 30}};
		case T_Append: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, ((Append *) n)->appendplans, 0, ((Plan *) n)->righttree}, .i = {0, 31}};
		case T_SubqueryScan: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, ((SubqueryScan *) n)->subplan, 0, ((Plan *) n)->righttree}, .i = {0, 32}};
		case T_ModifyTable: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, ((ModifyTable *) n)->returningLists, ((Plan *) n)->righttree}, .i = {0, 33}};
		case T_BitmapHeapScan: return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 34}};
		case T_BitmapIndexScan: return (Bm25PgCall) {.p = {n, ((BitmapIndexScan *) n)->indexqualorig, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 35}, .u = {((BitmapIndexScan *) n)->indexid}};
		case T_BitmapAnd: return (Bm25PgCall) {.p = {n, ((BitmapAnd *) n)->bitmapplans, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 36}};
		case T_BitmapOr: return (Bm25PgCall) {.p = {n, ((BitmapOr *) n)->bitmapplans, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 37}};
		default: return (Bm25PgCall) {.p = {n}};
	}
}
static void exec_wbuf_d(int32 op, Bm25PgCall *c) {
	int sub = (int) c->i[0];
	if (op == 1)
		*c = (Bm25PgCall) {.p = {(void *) TYPEALIGN(PG_CACHE_LINE_SIZE, sift_dsm_join("sift_bm25_wbuf_open", 257 * PG_CACHE_LINE_SIZE, wbuf_dsm_init_cb))}, .u = {PG_CACHE_LINE_SIZE}};
	else if (op == 2 && (sub == 0 || sub == 3)) {
		Buffer hb = sift_lane_read_locked(c->p[0], (BlockNumber) c->u[0], sub == 3 ? SIFT_BUF_LOCK_SHARE : (int) c->i[1]);
		Page hp = BufferGetPage(hb);
		bool ok = sift_page_layout_ok(hp);
		if (sub == 3)
			sift_store_check_page(c->p[0], hb, SIFT_PT_WBUFHEADER, c->u[1]);
		*c = (Bm25PgCall) {.p = {c->p[0], SiftPageGetData(hp)}, .i = {0, 0, hb}, .u = {0, ok ? SiftPageGetOpaque(hp)->type : 0, sub == 3 ? 1 + sift_lane_npages(SiftLaneHdr(hp)) : (ok ? SiftPageGetOpaque(hp)->gen : 0), SiftPageGetUsed(hp)}, .b = {ok}};
	} else if (op == 2 && sub == 2) {
		SiftXlog st = sift_xlog_start(c->p[0]);
		Page hp = sift_xlog_register(&st, (Buffer) c->i[1], 0);
		memcpy(SiftPageGetData(hp) + SIFT_WBUF_SUMMARY_OFF, c->p[1], sizeof(SiftWbufSummaryData));
		if (c->b[0])
			SiftPageSetUsed(hp, SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData));
		sift_xlog_finish(&st);
	} else if (op == 3) {
		if (sub == 0) {
			SiftLaneIter *it = MemoryContextAllocZero(c->p[0], sizeof(*it));
			sift_lane_iter_init(it, c->p[1], c->p[2]);
			it->skip = bm25_wbuf_page_skip_cb;
			it->skip_arg = c->p[3];
			c->p[4] = it;
		} else if (sub == 1) {
			SiftLaneIter *it = c->p[0];
			bool ok = sift_lane_iter_next(it, c->p[1], (Size) c->u[0]);
			*c = (Bm25PgCall) {.p = {it, c->p[1], ok ? SiftPageGetData(c->p[1]) : NULL}, .u = {0, ok ? SiftPageGetUsed(c->p[1]) : 0}, .b = {ok, ok && it->skipped, ok && BlockNumberIsValid(it->nextblk)}};
		} else if (sub == 2)
			c->i[1] = sift_lane_bulkdelete(c->p[0], c->p[1], (Size) c->u[0], sizeof(SiftWbufDocData), c->p[2], bm25_wbuf_collect_docs_cb, bm25_wbuf_flag_doc_cb, c->p[3], (IndexBulkDeleteCallback) c->p[4], c->p[5], c->p[6]);
		else if (sub == 4)
			c->b[0] = DatumGetBool(((FunctionCallInfo) c->p[0])->args[0].value);
		else if (sub == 5)
			c->b[0] = ((SiftWbufPageFilter) c->p[0]) (c->p[1], c->p[2], (int) c->i[1]);
	} else if (op == 4) {
		Relation idx = c->p[0];
		if (sub == 8) {
			const SiftOptions *o = sift_index_options(idx);
			*c = (Bm25PgCall) {.p = {idx, (void *) o}, .b = {sift_test_wbuf_narrow, o->positions && !TEST_KNOB(sift_test_no_heap_positions, 0), IndexRelationGetNumberOfKeyAttributes(idx) > 1 || *sift_options_fields(o)}};
		} else if (sub == 1)
			*c = (Bm25PgCall) {.u = {sift_index_options(idx)->write_buffer_limit}, .b = {idx->rd_index->indisunique}};
		else if (sub == 5) {
			if (idx->rd_amcache == NULL)
				idx->rd_amcache = MemoryContextAllocZero(idx->rd_indexcxt, (Size) c->u[0]);
			c->p[1] = idx->rd_amcache;
		}
	} else if (op == 5) {
		if (sub == 0)
			*c = (Bm25PgCall) {.p = {BufferGetPage((Buffer) c->i[1]), SiftPageGetData(BufferGetPage((Buffer) c->i[1]))}, .u = {SiftPageGetUsed(BufferGetPage((Buffer) c->i[1]))}};
		else if (sub == 1)
			SiftPageSetUsed(c->p[0], (Size) c->u[0]);
		else if (sub == 2) {
			sift_page_edit_begin(&pg_b_ed, (Buffer) c->i[1], SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufPageHeaderData));
			if (c->u[0] >= SIFT_WBUF_FORMAT_FIELDS)
				sift_page_edit_extra(&pg_b_ed, SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufWideHeaderData), sizeof(SiftWbufFieldHeaderData) - sizeof(SiftWbufWideHeaderData));
			*c = (Bm25PgCall) {.p = {&pg_b_ed, pg_b_ed.page, SiftPageGetData(pg_b_ed.page)}, .u = {SiftPageGetUsed(pg_b_ed.page)}};
		} else if (sub == 6)
			*c = (Bm25PgCall) {.p = {c->p[0], SiftPageGetData(c->p[0])}, .u = {SiftPageGetUsed(c->p[0])}};
	} else if (op == 6 && sub == 9) {
		int k = (int) c->i[1];
		if (k == 0) {
			Relation idx = c->p[0];
			IndexInfo *ii = c->p[1];
			*c = (Bm25PgCall) {.p = {idx, ii, ii->ii_AmCache, ii->ii_Context, idx->rd_amcache, idx->rd_indexcxt}, .u = {RelationGetRelid(idx)}, .b = {idx->rd_index->indisunique, sift_index_options(idx)->positions, sift_test_wbuf_narrow || TEST_KNOB(sift_test_no_heap_positions, 0), pg_b_speculating > 0}};
		} else if (k == 1)
			((IndexInfo *) c->p[0])->ii_AmCache = c->p[1];
		else if (k == 2)
			((Relation) c->p[0])->rd_amcache = c->p[1];
		else if (k == 3) {
			Relation heap = c->p[0];
			if (heap->rd_rel->relam != HEAP_TABLE_AM_OID)
				c->b[0] = false;
			else {
				Buffer b = ReadBuffer(heap, ItemPointerGetBlockNumber((ItemPointer) c->p[1]));
				LockBuffer(b, BUFFER_LOCK_SHARE);
				c->b[0] = !HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(BufferGetPage(b), PageGetItemId(BufferGetPage(b), ItemPointerGetOffsetNumber((ItemPointer) c->p[1]))));
				UnlockReleaseBuffer(b);
			}
		} else if (k == 4)
			c->p[1] = MemoryContextAllocZero(c->p[0], sizeof(SiftDocKeys));
		else if (k == 5)
			c->p[2] = ((IndexInfo *) c->p[1])->ii_AmCache;
	}
}
static void exec_maint_d(int32 op, Bm25PgCall *c) {
	int sub = (int) c->i[0];
	if (op == 10 && sub == 4)
		c->u[1] = sift_cwbuf_decoded(c->p[0], &((const SiftDirSnapshot *) c->p[1])->meta, c->u[0]);
	else if (op == 10 && sub == 5) {
		Relation idx = c->p[0];
		sift_cwbuf_decoded_note(idx, c->u[0], c->u[1]);
		*c = (Bm25PgCall) {.i = {0, GetCurrentTimestamp(), sift_maintenance_naptime}, .u = {0, 0, RelationGetRelid(idx)}, .b = {sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() && idx->rd_rel->relpersistence != RELPERSISTENCE_TEMP}};
	} else if (op == 11 && sub == 5) {
		static ErrorContextCallback errctx;
		Oid oid = sift_maint_worker_connect((Datum) c->u[0], &errctx);
		*c = (Bm25PgCall) {.i = {0, 0, GetCurrentTimestamp()}, .u = {0, oid}, .b = {sift_maint_stay_begin(oid, (SiftWorkerKind) c->i[1])}};
	} else if (op == 11 && sub == 9) {
		sift_mem_init_sub(&pg_b_mt, "maint_worker_step", c->p[0], false, (Size) c->u[0]);
		c->p[1] = &pg_b_mt;
	} else if (op == 12) {
		if (sub == 0) {
			FailureNoteCb fn = {.err = c->p[1], .p0_drain = sift_maint_f1_has_sealed(c->p[0])};
			sift_meta_update(c->p[0], stamp_failure_tramp, &fn);
			if (((const ErrorData *) c->p[1])->sqlerrcode != ERRCODE_CONFIGURATION_LIMIT_EXCEEDED)
				sift_maint_schedule_f1_retry(c->p[0], fn.next_retry);
		} else if (sub == 6)
			warn_failure_msg("sift", RelationGetRelationName((Relation) c->p[0]), c->p[0], c->p[1]);
		else if (sub == 7) {
			if (c->b[0])
				ereport(WARNING, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("%s index \"%s\" is quarantined; maintenance stopped", (const char *) c->p[0], (const char *) c->p[1]), c->p[2] ? errhint("Queries and maintenance run without it. Rebuild online: REINDEX INDEX CONCURRENTLY %s;", sift_index_ident(c->p[2])) : 0));
			else
				warn_failure_msg(c->p[0], c->p[1], c->p[2], c->p[3]);
		} else if (sub == 8)
			c->p[4] = sift_run_in_subxact(run_step_tramp, c->p, NULL, NULL, SIFT_SUBXACT_CATCH_CANCEL);
	} else if (op == 13) {
		if (sub == 0)
			*c = (Bm25PgCall) {.i = {0, max_parallel_maintenance_workers}, .b = {sift_in_vacuum() || sift_xid_unassignable()}};
		else if (sub == 7)
			c->i[1] = TEST_KNOB(sift_test_range_bytes, 0);
		else if (sub == 13)
#ifdef SIFT_TESTING
			mem_watch(c->p[0]);
#else
			(void) 0;
#endif
		else if (sub == 14) {
			sift_mem_init_sub(&pg_b_mt_inner, "bm25_merge", c->p[0], false, (Size) c->u[0]);
#ifdef SIFT_TESTING
			mem_watch_tracker(&pg_b_mt_inner);
#endif
			c->p[1] = &pg_b_mt_inner;
		} else if (sub == 15) {
			SiftParWorker *w = c->p[0];
			sift_par_worker_begin(w, c->p[1]);
			SharedFileSetAttach(&((SiftBuildShared *) w->shared)->fileset, c->p[2]);
			c->p[3] = w->shared;
			c->p[4] = w->index;
		} else if (sub == 16)
			c->u[0] = sizeof(SiftBuildShared);
		else if (sub == 17) {
			SiftParLeader *ldr = c->p[0];
			SiftBuildShared *sh = ldr->shared;
			*sh = (SiftBuildShared) {.common = {InvalidOid, RelationGetRelid((Relation) c->p[1]), false}, .nparticipants = (int) c->i[3] + 1, .budget = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, (int) c->i[3] + 1, 1), .f21 = sift_wt_bm25_f21(c->p[2]), .ranges = {.nsegs = (int) c->i[1]}};
			ConditionVariableInit(&sh->ranges.cv);
			SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
			SpinLockInit(&sh->mutex);
			memcpy(sh->ranges.seg, c->p[3], (Size) c->i[1] * sizeof(SiftSegEntry));
			memcpy(sh->ranges.cut, c->p[4], (Size) c->i[2] * sizeof(SiftTermCut));
			c->p[5] = sh;
		}
	} else if (op == 14) {
		if (sub == 0 || sub == 1) {
			LOCKTAG tag;
			SET_LOCKTAG_OBJECT(tag, MyDatabaseId, RelationGetRelid((Relation) c->p[0]), (uint32) c->u[0], (uint16) (c->u[0] >> 32));
			if (sub == 0)
				c->b[0] = LockAcquire(&tag, ExclusiveLock, false, !c->b[0]) != LOCKACQUIRE_NOT_AVAIL;
			else
				LockRelease(&tag, ExclusiveLock, false);
		} else if (sub == 9)
			c->p[1] = ((DocText *) c->p[0])->an;
		else if (sub == 10) {
			const SiftOptions *opts = sift_index_options(c->p[0]);
			TuplesortInstrumentation tst;
			tuplesort_get_stats(c->p[1], &tst);
			*c = (Bm25PgCall) {.u = {(uint64) tst.spaceUsed}, .f = {(double) (float4) opts->k1, (double) (float4) opts->b}, .b = {tst.sortMethod == SORT_TYPE_QUICKSORT}};
		} else if (sub == 11) {
			sift_mem_init_sub(&pg_b_mt_promote, "bm25_promote", c->p[0], false, (Size) c->u[0]);
			*c = (Bm25PgCall) {.p = {0, &pg_b_mt_promote}, .i = {0, temp_file_limit}, .b = {!TEST_KNOB(sift_test_no_heap_positions, 0)}};
		}
	} else if (op == 15) {
		if (sub == 1)
			*c = (Bm25PgCall) {.i = {0, temp_file_limit}, .u = {merge_max_bytes()}, .b = {sift_store_meta_has_flag(c->p[0], SIFT_META_BM25_64BIT)}};
		else if (sub == 3) {
			const SiftOptions *o = sift_index_options(c->p[0]);
			*c = (Bm25PgCall) {.i = {0, o->merge_fanin, o->dead_rewrite_pct, o->vacuum_segments, (int64) sift_phase_inputs().lim_bm25_merge_inputs.value}, .u = {o->write_buffer_limit, (SiftMergeGoal) c->i[1] == SIFT_GOAL_VACUUM ? sift_vacuum_rewrite_budget(false) : PG_UINT64_MAX}};
		} else if (sub == 5) {
			SiftPhaseInputs inp = sift_phase_inputs();
			inp.fanin = sift_bound_value((int) c->i[1]);
			inp.feasible_readers = sift_bound_value((int) c->i[2]);
			c->i[3] = (int64) sift_resource_bound(sift_resource_id(bm25_merge_step_select, inputs_segments, segments), &inp).value;
		} else if (sub == 10)
			((SiftDirSnapshot *) c->p[0])->version++;
		else if (sub == 11)
			sift_phase_visit(c->i[1] == 0 ? sift_resource_id(bm25_merge_choose, claim_all_visits, count) : sift_resource_id(bm25_merge_choose, merge_locked_visits, count));
		else if (sub == 13) {
			const SiftOptions *o = sift_index_options(c->p[0]);
			sift_mem_init_sub(&pg_b_mt_merge, "bm25_merge", c->p[1], false, (Size) c->u[0]);
			SIFT_TEST_GATE(sift_test_merge_gate && MyBackendType == B_BG_WORKER, 4);
			*c = (Bm25PgCall) {.p = {0, &pg_b_mt_merge, &pg_b_mi}, .f = {(double) (float4) o->k1, (double) (float4) o->b}};
		}
	} else if (op == 16) {
		if (sub == 0 || sub == 2)
			*c = (Bm25PgCall) {.i = {0, pgBufferUsage.shared_blks_hit, pgBufferUsage.shared_blks_read, pgBufferUsage.shared_blks_dirtied, pgBufferUsage.shared_blks_written, pgBufferUsage.temp_blks_read, sub == 2 ? (int64) (MemoryContextMemAllocated(c->p[0], false) + sizeof(SiftMergeQueue) + sizeof(SiftSegReadPlan) + sizeof(SiftPhaseInputs) + sizeof(BufferUsage) + sizeof(WalUsage) + 128) : 0}, .u = {(uint64) pgBufferUsage.temp_blks_written, (uint64) pgWalUsage.wal_bytes}};
		else if (sub == 9)
			*c = (Bm25PgCall) {.i = {0, SIFT_MERGE_ENTRIES(sift_index_options(c->p[0])->merge_fanin), c->p[2] ? ((SiftMergeQueue *) c->p[2])->irreducible : 0}};
		else if (sub == 10)
			ereport(WARNING, (errmsg("sift index \"%s\" merge exhausted: %d/%d segments irreducible under the merge size cap (%llu B)", RelationGetRelationName((Relation) c->p[0]), (int) c->i[1], (int) c->i[2], (unsigned long long) c->u[0]), errdetail("Remaining directory entries exceed the merge pressure threshold, but no pair fits within the merge size cap."), errhint("Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.")));
		else if (sub == 8) {
			FunctionCallInfo fcinfo = c->p[0];
			*c = (Bm25PgCall) {.p = {fcinfo, index_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock)}, .u = {(uint64) PG_GETARG_INT64(1)}};
		}
	}
}
static void exec_plan_d(int32 op, Bm25PgCall *c) {
	int sub = (int) c->i[0], k = (int) c->i[1];
	if (op == 20) {
		if (sub == 0)
			*c = plan_node_info(c->p[0]);
		else if (sub == 1) {
			if (k == 0)
				c->i[2] = list_length(c->p[0]);
			else if (k == 1)
				c->p[1] = list_nth(c->p[0], (int) c->i[2]);
			else if (k == 2)
				c->i[3] = list_nth_int(c->p[0], (int) c->i[2]);
			else if (k == 3)
				c->u[0] = list_nth_oid(c->p[0], (int) c->i[2]);
			else if (k == 16)
				lfirst(list_nth_cell(c->p[0], (int) c->i[2])) = c->p[1];
			else if (k == 17)
				lfirst_int(list_nth_cell(c->p[0], (int) c->i[2])) = (int) c->i[3];
		} else if (sub == 3 && k == 5)
			c->p[0] = makeConst(BYTEAOID, -1, InvalidOid, -1, c->i[2] ? PointerGetDatum(mk_bytea(c->p[0], (Size) c->i[2] * sizeof(int64))) : (Datum) 0, c->i[2] == 0, false);
		else if (sub == 4) {
			if (k == 0) {
				const SiftCatalog *cat = sift_catalog();
				*c = (Bm25PgCall) {.u = {cat->am, cat->match_op, cat->match_func, cat->match_idx_func, cat->score_func, cat->max_score_func}};
			} else if (k == 1)
				*c = (Bm25PgCall) {.i = {0, 0, sift_filter_pushdown, work_mem, max_parallel_workers_per_gather}, .f = {cpu_operator_cost, cpu_tuple_cost, random_page_cost, seq_page_cost}, .b = {sift_enable_scan, sift_parallel_scan, sift_rls_scores, enable_bitmapscan}};
			else if (k == 2)
				c->f[0] = parallel_setup_cost;
			else if (k == 8)
				c->b[0] = contain_volatile_functions(c->p[0]) || semi_bad_walker(c->p[0], NULL);
		}
	} else if (op == 21) {
		if (sub == 0) {
			RelOptInfo *r = c->p[0];
			*c = k == 0 ? (Bm25PgCall) {.p = {r, r->baserestrictinfo, r->indexlist, r->joininfo, r->eclass_indexes, r->top_parent_relids, r->lateral_relids, r->relids}, .i = {0, 0, r->reloptkind}, .u = {r->relid}} : k == 1 ? (Bm25PgCall) {.p = {r, r->top_parent}, .i = {0, 0, r->reloptkind, r->rel_parallel_workers}, .u = {r->pages}, .f = {r->tuples, r->allvisfrac, r->rows}, .b = {r->consider_parallel}} : (Bm25PgCall) {.p = {r, r->pathlist, r->partial_pathlist}};
		} else if (sub == 1) {
			if (k == 0)
				*c = (Bm25PgCall) {.p = {c->p[0], ((PlannerInfo *) c->p[0])->all_baserels, ((PlannerInfo *) c->p[0])->join_info_list, ((PlannerInfo *) c->p[0])->eq_classes, ((PlannerInfo *) c->p[0])->processed_tlist, ((PlannerInfo *) c->p[0])->parse->havingQual, ((PlannerInfo *) c->p[0])->query_pathkeys}, .u = {((PlannerInfo *) c->p[0])->qual_security_level}, .f = {((PlannerInfo *) c->p[0])->limit_tuples, ((PlannerInfo *) c->p[0])->tuple_fraction}};
			else if (k == 2) {
				IndexOptInfo *ii = c->p[0];
				*c = (Bm25PgCall) {.p = {ii, ii->indexkeys, ii->indexprs, ii->rel, ii->indpred}, .i = {0, 0, ii->nkeycolumns, ii->ncolumns, ii->tree_height}, .u = {ii->indexoid, ii->rel->relid, ii->relam, ii->pages, ii->reltablespace}, .f = {ii->tuples}, .b = {ii->hypothetical, ii->amhasgetbitmap, ii->predOK}};
			} else if (k == 3) {
				PlannerInfo *rt = c->p[0];
				Index x = (Index) c->u[0];
				RelOptInfo *d = rt->simple_rel_array[x];
				RangeTblEntry *rte = planner_rt_fetch(x, rt);
				*c = (Bm25PgCall) {.p = {rt, d, d ? d->baserestrictinfo : NIL}, .i = {0, 0, d ? d->reloptkind : 0, rte->rtekind, rte->relkind, sift_limit(semi_set, SIFT_SEMI_MAX_SET)}, .u = {x, rte->relid, d ? d->pages : 0}, .f = {d ? d->tuples : 0, d ? d->rows : 0}, .b = {rte->inh}};
			} else if (k == 4)
				*c = (Bm25PgCall) {.p = {c->p[0], ((SpecialJoinInfo *) c->p[0])->min_lefthand, ((SpecialJoinInfo *) c->p[0])->syn_lefthand, ((SpecialJoinInfo *) c->p[0])->min_righthand, ((SpecialJoinInfo *) c->p[0])->syn_righthand}, .i = {0, 0, ((SpecialJoinInfo *) c->p[0])->jointype}};
			else if (k == 5)
				*c = (Bm25PgCall) {.p = {c->p[0], ((EquivalenceClass *) c->p[0])->ec_members, ((EquivalenceClass *) c->p[0])->ec_opfamilies}, .b = {((EquivalenceClass *) c->p[0])->ec_has_const, ((EquivalenceClass *) c->p[0])->ec_broken}};
			else if (k == 6)
				*c = (Bm25PgCall) {.p = {c->p[0], ((EquivalenceMember *) c->p[0])->em_expr}, .u = {((EquivalenceMember *) c->p[0])->em_datatype}, .b = {((EquivalenceMember *) c->p[0])->em_is_child}};
			else if (k == 7)
				*c = (Bm25PgCall) {.p = {c->p[0], ((IndexClause *) c->p[0])->indexquals}, .i = {0, 0, ((IndexClause *) c->p[0])->indexcol}};
		} else if (sub == 3)
			*c = (Bm25PgCall) {.i = {0, ((IndexOptInfo *) c->p[2])->indexkeys[0]}, .u = {((RelOptInfo *) c->p[1])->relid, planner_rt_fetch(((RelOptInfo *) c->p[1])->relid, (PlannerInfo *) c->p[0])->relid, ((IndexOptInfo *) c->p[2])->opfamily[0]}};
		else if (sub == 4) {
			IndexOptInfo *ii = c->p[0];
			Expr *q = c->p[1];
			bool is_op = IsA(q, OpExpr) && list_length(((OpExpr *) q)->args) == 2, is_sa = !is_op && IsA(q, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) q)->useOr;
			Node *arg = (is_op || is_sa) ? sift_strip_relabel(lsecond(is_op ? ((OpExpr *) q)->args : ((ScalarArrayOpExpr *) q)->args)) : NULL;
			ArrayType *arr = (is_sa && arg && IsA(arg, Const) && !((Const *) arg)->constisnull) ? DatumGetArrayTypeP(((Const *) arg)->constvalue) : NULL;
			*c = (arg && IsA(arg, Const) && !((Const *) arg)->constisnull) ? (Bm25PgCall) {.p = {0, 0, arr}, .u = {is_op ? ((OpExpr *) q)->opno : ((ScalarArrayOpExpr *) q)->opno, ii->opfamily[0], ii->indexcollations[0], is_sa ? ARR_ELEMTYPE(arr) : ((Const *) arg)->consttype, (uint64) ((Const *) arg)->constvalue}, .b = {true, is_sa}} : (Bm25PgCall) {.b = {false}};
		} else if (sub == 5)
			c->i[1] = DatumGetInt32(FunctionCall2Coll((FmgrInfo *) c->p[0], (Oid) c->u[0], (Datum) c->u[1], (Datum) c->u[2]));
		else if (sub == 6) {
			if (c->p[0] == NULL)
				c->i[1] = STATRELATTINH;
			else {
				AttStatsSlot s = {0};
				if (get_attstatsslot(&s, c->p[0], STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
					c->f[0] = s.numbers[0];
					free_attstatsslot(&s);
				}
			}
		} else if (sub == 2) {
			if (k == 1) {
				RelOptInfo *rel = c->p[1];
				List *paths = rel->pathlist, *partial = rel->partial_pathlist, *idxlist = rel->indexlist, *jinfo = rel->joininfo, *volatile out = NIL;
				bool ej = rel->has_eclass_joins;
				uint64 saved = sift_plain_index_scans_off(rel);
				rel->pathlist = rel->partial_pathlist = rel->joininfo = NIL;
				rel->indexlist = c->p[2];
				rel->has_eclass_joins = false;
				PG_TRY(); {
					create_index_paths(c->p[0], rel);
					out = rel->pathlist;
				} PG_FINALLY(); {
					sift_plain_index_scans_restore(rel, saved);
					rel->pathlist = paths;
					rel->partial_pathlist = partial;
					rel->indexlist = idxlist;
					rel->joininfo = jinfo;
					rel->has_eclass_joins = ej;
				} PG_END_TRY();
				c->p[3] = out;
			} else if (k == 6) {
				Cost st, tot;
				Selectivity sel;
				double cor, pg;
				((IndexPath *) c->p[1])->indexinfo->amcostestimate(c->p[0], c->p[1], 1.0, &st, &tot, &sel, &cor, &pg);
				*c = (Bm25PgCall) {.f = {tot, pg}};
			} else if (k == 8)
				((PlannerInfo *) c->p[0])->glob->relationOids = lappend_oid(((PlannerInfo *) c->p[0])->glob->relationOids, (Oid) c->u[0]);
		}
	} else if (op == 22) {
		if (sub == 4)
			c->p[1] = is_orclause(c->p[0]) ? ((BoolExpr *) c->p[0])->args : NIL;
		else if (sub == 8) {
			ScoreRefs refs = {(Index) c->u[0], c->p[1]};
			score_node_walker(c->p[0], &refs);
			c->p[1] = refs.found;
		} else if (sub == 10) {
			EquivalenceMemberIterator it;
			EquivalenceMember *em;
			List *m = NIL;
			setup_eclass_member_iterator(&it, ((PathKey *) c->p[0])->pk_eclass, ((RelOptInfo *) c->p[1])->relids);
			while ((em = eclass_member_iterator_next(&it)) != NULL)
				m = lappend(m, em);
			c->p[2] = m;
		} else if (sub == 12)
			c->b[0] = sift_pathkey_descending((PathKey *) c->p[0]);
		else if (sub == 13) {
			Query *q = ((PlannerInfo *) c->p[0])->parse;
			*c = (Bm25PgCall) {.p = {c->p[0], q->limitCount, q->limitOffset}, .b = {q->limitCount != NULL && q->limitOption == LIMIT_OPTION_COUNT && !q->groupClause && !q->groupingSets && !q->distinctClause && !q->hasAggs && !q->hasWindowFuncs && !q->havingQual && !q->hasTargetSRFs}};
		} else if (sub == 16)
			*c = (Bm25PgCall) {.u = {0, sift_pathkey_sortop((PathKey *) c->p[0], (Oid) c->u[0]), ((PathKey *) c->p[0])->pk_opfamily, ((PathKey *) c->p[0])->pk_eclass->ec_collation}, .b = {((PathKey *) c->p[0])->pk_nulls_first}};
		else if (sub == 17) {
			PlannedStmt *s = c->p[0];
			s->paramExecTypes = lappend_oid(s->paramExecTypes, (Oid) c->u[0]);
			c->i[1] = list_length(s->paramExecTypes);
		} else if (sub == 18)
			c->i[1] = sift_limit_or(cscan_limit_hint, 1048576);
		else if (sub == 19) {
			ArrayExpr *ae = makeNode(ArrayExpr);
			*ae = (ArrayExpr) {.xpr = {.type = T_ArrayExpr}, .array_typeid = TEXTARRAYOID, .array_collid = (Oid) c->u[0], .element_typeid = TEXTOID, .elements = c->p[0], .location = -1};
			c->p[1] = ae;
		}
	} else if (op == 23) {
		if (sub == 4) {
			QualCost q;
			RelOptInfo *rel = c->p[1];
			cost_qual_eval(&q, c->p[2], c->p[0]);
			*c = (Bm25PgCall) {.f = {q.per_tuple, rel->tuples, rel->rows, clauselist_selectivity(c->p[0], c->p[2], rel->relid, JOIN_INNER, NULL)}};
		} else if (sub == 6)
			c->i[1] = sift_limit_or(any_list_rows, 100000);
		else if (sub == 7 || sub == 11 || sub == 17) {
			CustomPath *cp = sub == 7 ? makeNode(CustomPath) : (CustomPath *) c->p[0];
			if (sub == 7) {
				*cp = (CustomPath) {.path = {.type = T_CustomPath, .pathtype = T_CustomScan, .parent = c->p[0], .pathtarget = ((RelOptInfo *) c->p[0])->reltarget}, .flags = (uint32) c->u[0], .methods = c->b[0] ? &sift_count_path_methods : &sift_scan_path_methods, .custom_private = c->p[1]};
				c->p[2] = cp;
			} else {
				if (sub == 11) {
					cp->path.pathkeys = c->p[1];
					cp->custom_paths = c->p[2];
				} else
					cp->custom_private = c->p[1];
				cp->path.rows = c->f[0];
				cp->path.startup_cost = c->f[1];
				cp->path.total_cost = c->f[2];
				cp->path.parallel_safe = c->b[0];
				cp->path.parallel_aware = c->b[1];
				cp->path.parallel_workers = (int) c->i[1];
			}
		} else if (sub == 10)
			c->u[0] = planner_rt_fetch(((RelOptInfo *) c->p[1])->relid, (PlannerInfo *) c->p[0])->relid;
		else if (sub == 13) {
			((CustomPath *) c->p[0])->custom_paths = list_make1(c->p[1]);
			((Const *) c->p[2])->constvalue = Float8GetDatum(c->f[0]);
			((Const *) c->p[3])->constvalue = Float8GetDatum(c->f[1]);
		} else if (sub == 19) {
			GenericCosts gc = {0};
			genericcostestimate(c->p[0], c->p[1], c->f[0], &gc);
			*c = (Bm25PgCall) {.f = {gc.indexStartupCost, gc.indexTotalCost, gc.indexSelectivity, gc.numIndexPages}};
		} else if (sub == 20)
			*c = (Bm25PgCall) {.u = {((RelOptInfo *) c->p[1])->pages, planner_rt_fetch(((RelOptInfo *) c->p[1])->relid, (PlannerInfo *) c->p[0])->relid, ((RelOptInfo *) c->p[1])->reltablespace, ((IndexOptInfo *) c->p[2])->pages}, .f = {((RelOptInfo *) c->p[1])->rows, ((RelOptInfo *) c->p[1])->tuples, ((PlannerInfo *) c->p[0])->total_table_pages}};
		else if (sub == 21) {
			AggClauseCosts fc = {0};
			double rows = c->f[0];
			((CustomPath *) c->p[2])->path.pathtarget = c->p[3];
			get_agg_clause_costs(c->p[0], AGGSPLIT_FINAL_DESERIAL, &fc);
			add_path(c->p[1], (Path *) create_agg_path(c->p[0], c->p[1], (Path *) create_gather_path(c->p[0], c->p[1], c->p[2], c->p[3], NULL, &rows), ((RelOptInfo *) c->p[1])->reltarget, AGG_PLAIN, AGGSPLIT_FINAL_DESERIAL, NIL, NIL, &fc, 1));
		}
	} else if (op == 24) {
		if (sub == 2) {
			CustomScan *cs = makeNode(CustomScan);
			*cs = (CustomScan) {.scan = {.plan = {.type = T_CustomScan, .targetlist = c->p[1]}, .scanrelid = (Index) c->u[0]}, .flags = (uint32) c->u[2], .custom_scan_tlist = c->p[2], .custom_private = c->p[3], .custom_exprs = c->p[4], .methods = c->b[0] ? &sift_count_plan_methods : &sift_scan_plan_methods, .custom_plans = (!c->b[0] && c->p[5] != NIL) ? list_make1(outerPlan(linitial(c->p[5]))) : NIL};
			((PlannerInfo *) c->p[0])->glob->relationOids = lappend_oid(((PlannerInfo *) c->p[0])->glob->relationOids, (Oid) c->u[1]);
			c->p[6] = cs;
		} else if (sub == 3)
			*c = (Bm25PgCall) {.p = {c->p[0], ((RelOptInfo *) c->p[0])->reltarget->exprs}, .u = {((RelOptInfo *) c->p[0])->relid}};
	} else if (op == 25) {
		if (sub == 6) {
			RelOptInfo *rel = c->p[0];
			rel->pathlist = c->p[2] ? list_make2(c->p[1], c->p[2]) : list_make1(c->p[1]);
			rel->partial_pathlist = c->p[3] ? list_make1(c->p[3]) : NIL;
		} else if (sub == 10)
			((RelOptInfo *) c->p[0])->pathlist = c->p[1];
		else if (sub == 11) {
			BitmapHeapScan *s = c->p[0];
			s->scan.plan.qual = list_delete_ptr(s->scan.plan.qual, c->p[1]);
			s->bitmapqualorig = lappend(s->bitmapqualorig, c->p[1]);
		} else if (sub == 12)
			c->p[1] = ((ModifyTable *) c->p[0])->plan.lefttree->targetlist;
		else if (sub == 28) {
			void *rs[2] = {c->p[0], NIL};
			c->p[2] = expression_tree_mutator(c->p[1], returning_mut_cb, rs);
		} else if (sub == 29)
			((ModifyTable *) c->p[0])->returningLists = c->p[1];
		else if (sub == 15)
			*c = (Bm25PgCall) {.p = {c->p[0], ((PlannedStmt *) c->p[0])->planTree, ((PlannedStmt *) c->p[0])->subplans}, .b = {sift_db_has_extension()}};
		else if (sub == 16)
			*c = (Bm25PgCall) {.p = {c->p[0], ((Plan *) c->p[0])->lefttree, 0, 0, 0, ((Plan *) c->p[0])->righttree}};
		else if (sub == 17)
			*c = (Bm25PgCall) {.p = {c->p[0], c->p[1], c->p[2], ((RelOptInfo *) c->p[0])->relids, ((RelOptInfo *) c->p[1])->lateral_relids, ((RelOptInfo *) c->p[2])->lateral_relids, ((RelOptInfo *) c->p[1])->cheapest_total_path, ((RelOptInfo *) c->p[2])->cheapest_total_path}, .i = {0, ((RelOptInfo *) c->p[2])->reloptkind}};
		else if (sub == 18) {
			PlannerInfo *rt = c->p[0];
			RelOptInfo *rel = c->p[1];
			RangeTblEntry *rte = c->p[2];
			*c = (Bm25PgCall) {.p = {rt, rel, rte, rt->parse->returningList, rel->relids}, .i = {0, rte->rtekind, rte->relkind, rel->reloptkind, rt->parse->commandType}, .u = {rte->tablesample != NULL ? 1 : 0, rte->relid, rte->lateral ? 1 : 0}, .b = {rte->inh, IS_DUMMY_REL(rel), rt->parse->returningList != NIL, rt->rowMarks != NIL}};
		} else if (sub == 19)
			*c = (Bm25PgCall) {.p = {c->p[0], ((PlannerInfo *) c->p[0])->planner_cxt, ((PlannerInfo *) c->p[0])->all_baserels}, .i = {0, ((PlannerInfo *) c->p[0])->simple_rel_array_size}};
		else if (sub == 20) {
			RelOptInfo *r = ((PlannerInfo *) c->p[0])->simple_rel_array[c->i[1]];
			*c = (Bm25PgCall) {.p = {c->p[0], r, r ? r->pathlist : NIL, r ? r->cheapest_total_path : NULL}, .i = {0, 0, r ? r->reloptkind : -1}};
		} else if (sub == 21)
			sift_agg_union_semi_probe_paths(c->p[0], c->p[1], c->p[2], c->p[3], (JoinType) c->i[1], c->p[4]);
		else if (sub == 22) {
			PlannerInfo *rt = c->p[0];
			Query *p = rt->parse;
			RelOptInfo *in = c->p[1], *out = c->p[2];
			RangeTblEntry *rte = in->reloptkind == RELOPT_BASEREL ? planner_rt_fetch(in->relid, rt) : NULL;
			bool ok = p->hasAggs && p->groupingSets == NIL && !p->hasWindowFuncs && !p->hasTargetSRFs && p->havingQual == NULL && p->commandType == CMD_SELECT && rt->rowMarks == NIL && in->reloptkind == RELOPT_BASEREL && !(p->groupClause != NIL && p->distinctClause != NIL) && rte != NULL && rte->rtekind == RTE_RELATION && (rte->relkind == RELKIND_RELATION || rte->relkind == RELKIND_MATVIEW) && !rte->tablesample && !rte->inh;
			*c = (Bm25PgCall) {.p = {rt, in, out, p->groupClause, p->targetList, out->reltarget->exprs, in->relids}, .u = {rte ? rte->relid : InvalidOid}, .b = {ok}};
		} else if (sub == 23)
			*c = (Bm25PgCall) {.i = {0, ((RelOptInfo *) c->p[1])->reloptkind}, .b = {((RelOptInfo *) c->p[1])->reloptkind == RELOPT_BASEREL && planner_rt_fetch(((RelOptInfo *) c->p[1])->relid, (PlannerInfo *) c->p[0])->inh}};
		else if (sub == 24) {
			Query *q = c->p[0];
			*c = (Bm25PgCall) {.p = {q, q->rtable, q->cteList, q->mergeActionList, q->targetList, q->returningList}, .i = {0, q->commandType}, .b = {q->rowMarks != NIL}};
		} else if (sub == 25) {
			if (k == 0) {
				RangeTblEntry *rte = c->p[0];
				c->b[0] = rte->rtekind == RTE_SUBQUERY && rte->subquery->limitOffset == NULL && rte->subquery->limitCount == NULL && score_func_walker((Node *) rte->subquery, NULL);
				c->p[1] = c->b[0] ? rte->subquery : NULL;
			} else if (k == 1)
				((Query *) c->p[0])->limitOffset = c->p[1];
			else if (k == 2 && ((CommonTableExpr *) c->p[0])->ctematerialized == CTEMaterializeDefault && score_func_walker(((CommonTableExpr *) c->p[0])->ctequery, NULL))
				((CommonTableExpr *) c->p[0])->ctematerialized = CTEMaterializeAlways;
			else if (k == 3) {
				List *found = NIL;
				score_func_walker(c->p[0], &found);
				c->p[1] = found;
			} else if (k == 4)
				((Query *) c->p[0])->targetList = c->p[1];
			else if (k == 5)
				c->p[1] = IsA(((CommonTableExpr *) c->p[0])->ctequery, Query) ? ((CommonTableExpr *) c->p[0])->ctequery : NULL;
		} else if (sub == 27) {
			Path *p = c->p[0];
			if (c->b[0])
				p->pathtarget = copy_pathtarget(p->pathtarget);
			*c = (Bm25PgCall) {.p = {p, p->pathtarget, p->pathtarget->exprs}, .b = {p->pathtarget == p->parent->reltarget}};
		}
	}
}
static void exec_sql_d(int32 op, Bm25PgCall *c) {
	int sub = (int) c->i[0];
	if (op == 30) {
		if (sub == 1 || sub == 2) {
			Datum v[20];
			const uint8 *kd = c->p[1];
			const uint64 *rw = c->p[2];
			const bool *nl = c->p[3];
			for (int i = 0; i < (int) c->i[1]; i++)
				v[i] = nl[i] ? 0 : kd[i] == 0 ? Int64GetDatum((int64) rw[i]) : kd[i] == 1 ? Int32GetDatum((int32) rw[i]) : kd[i] == 2 ? BoolGetDatum(rw[i] != 0) : kd[i] == 3 ? Float8GetDatum(*(const double *) &rw[i]) : kd[i] == 4 ? CStringGetTextDatum((const char *) (uintptr_t) rw[i]) : kd[i] == 5 ? TimestampTzGetDatum((TimestampTz) rw[i]) : kd[i] == 6 ? (Datum) rw[i] : sift_f4_datum(*(const float4 *) &rw[i]);
			if (sub == 1)
				tuplestore_putvalues(((ReturnSetInfo *) ((FunctionCallInfo) c->p[0])->resultinfo)->setResult, ((ReturnSetInfo *) ((FunctionCallInfo) c->p[0])->resultinfo)->setDesc, v, (bool *) nl);
			else
				c->u[0] = (uint64) sift_result_row(c->p[0], v, (bool *) nl);
		} else if (sub == 15)
			sift_seg_walk(c->p[0], c->p[1], c->b[0], c->p[2], (SiftWalkVisit) c->p[3], c->p[4]);
		else if (sub == 7) {
			FunctionCallInfo fcinfo = c->p[0];
			Oid oid = PG_GETARG_OID(0);
			bool is_col = sift_col_is_index_oid(oid);
			*c = (Bm25PgCall) {.u = {is_col ? (uint64) sift_col_verify(fcinfo) : 0, oid}, .b = {is_col, PG_GETARG_BOOL(1)}};
		} else if (sub == 9)
			*c = (Bm25PgCall) {.u = {((const SiftDirSnapshot *) c->p[0])->meta.ndocs, ((const SiftDirSnapshot *) c->p[0])->meta.sum_dl}};
		else if (sub == 10)
			c->u[0] = ((FunctionCallInfo) c->p[0])->args[0].value;
		else if (sub == 11)
			*c = (Bm25PgCall) {.u = {((const SiftDirSnapshot *) c->p[0])->meta.format_minor, ((const SiftDirSnapshot *) c->p[0])->meta.high_water, ((const SiftDirSnapshot *) c->p[0])->meta.ndocs, ((const SiftDirSnapshot *) c->p[0])->meta.sum_dl}};
		else if (sub == 12) {
			Bm25VerifyWrap *bv = palloc0(sizeof(*bv));
			*bv = (Bm25VerifyWrap) {.index = c->p[1], .rs_vctx = c->p[2]};
			sift_f1_verify_run(c->p[0], c->p[1], c->b[0], &bm25_vops, bv, &bv->snap, &bv->seg, &bv->cxt, &bv->snapshot, &bv->errctx);
		} else if (sub == 13) {
			SiftDocKeys keys;
			void *st[3] = {&keys, c->p[4], c->p[5]};
			IndexInfo *ii = c->p[2];
			sift_bm25_doc_keys(c->p[0], &keys, c->p[6]);
			ii->ii_Concurrent = true;
			table_index_build_scan(c->p[1], c->p[0], ii, true, false, bm25_heap_check_tramp_rs, st, table_beginscan_strat(c->p[1], c->p[3], 0, NULL, true, false));
		} else if (sub == 16) {
			const SiftOptions *opts = sift_index_options(c->p[0]);
			const SiftDirSnapshot *snap = c->p[1];
			const char *ts = c->p[2];
			if (snap->meta.k1 != (float4) opts->k1 || snap->meta.b != (float4) opts->b || sift_dir_layout_differs(snap, (uint32) c->u[0]))
				ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\" was built with other options", RelationGetRelationName((Relation) c->p[0])), snap->meta.analyzer_config[0] || ts[0] ? errdetail("The index was built with text search configuration \"%s\", the stemmer option names \"%s\".", snap->meta.analyzer_config[0] ? snap->meta.analyzer_config : "(none)", ts[0] ? ts : "(none)") : 0, errhint("REINDEX the index after changing k1, b or analyzer options.")));
		} else if (sub == 14) {
			const SiftDirSnapshot *s = c->p[0];
			if (c->b[0])
				*c = (Bm25PgCall) {.i = {0, s->meta.maint_ok_at, s->meta.maint_ok_ms, s->meta.maint_ok_job}, .u = {s->meta.failures_total}};
			else {
				static char msg[SIFT_MAINT_ERRMSG_LEN];
				uint32 fails = s->meta.flags & SIFT_META_FAILURES_MASK;
				memcpy(msg, s->meta.maint_errmsg, sizeof(msg));
				msg[sizeof(msg) - 1] = '\0';
				*c = (Bm25PgCall) {.p = {0, msg}, .i = {0, s->meta.maint_errcode, s->meta.maint_failed_at, fails ? s->meta.maint_requested_at + backoff_ms(&s->meta) * INT64CONST(1000) : 0}, .u = {fails}};
			}
		}
	}
#ifdef SIFT_TESTING
	else if (op == 32) {
		FunctionCallInfo fcinfo = c->p[0];
		if (sub == 0) {
			int k = (int) c->i[1];
			if (k == 0)
				c->p[1] = sift_test_open_index_am(PG_GETARG_OID(0), c->b[0] ? RowExclusiveLock : AccessShareLock, "sift");
			else if (k == 2 || k == 3) {
				struct varlena *v = k == 2 ? PG_GETARG_BYTEA_PP(0) : PG_GETARG_TEXT_PP(1);
				*c = (Bm25PgCall) {.p = {fcinfo, VARDATA_ANY(v)}, .u = {VARSIZE_ANY_EXHDR(v)}};
			} else if (k == 4)
				*c = (Bm25PgCall) {.i = {0, 0, PG_GETARG_INT32(1)}, .u = {(uint64) PG_GETARG_INT64(0)}};
			else if (k == 7)
				c->u[0] = (uint64) PointerGetDatum(mk_bytea(c->p[0], (Size) c->u[0]));
			else if (k == 8) {
				bytea *b = PG_GETARG_BYTEA_PP(0);
				*c = (Bm25PgCall) {.p = {fcinfo, VARDATA_ANY(b)}, .i = {0, 0, PG_GETARG_INT32(1), PG_GETARG_INT32(2), PG_GETARG_INT32(3), PG_GETARG_INT32(4)}, .u = {VARSIZE_ANY_EXHDR(b)}};
			}
		} else if (sub == 4) {
			text *q = PG_GETARG_TEXT_PP(1);
			*c = (Bm25PgCall) {.p = {fcinfo, VARDATA_ANY(q), PG_GETARG_ARRAYTYPE_P(2)}, .i = {0, PG_GETARG_INT64(3)}, .u = {PG_GETARG_OID(0), VARSIZE_ANY_EXHDR(q), (uint64) PG_GETARG_INT32(4)}};
		} else if (sub == 5) {
			uint64 *o = c->p[1];
			const uint64 mid[] = {sift_facet_f2_hits, sift_facet_f2_fallbacks, 0, 0, sift_docdir_stats.loads, sift_docdir_stats.hits, sift_docdir_stats.bytes_read, sift_semi_cache_hits, 0, 0, sift_segcache_stats.evicted, sift_segcache_stats.refused};
			memcpy(o, &sift_facet_stats, sizeof(sift_facet_stats));
			memcpy(o + 23, mid, sizeof(mid));
			memcpy(o + 35, &sift_preagg_read_stats, sizeof(sift_preagg_read_stats));
			if (c->b[0]) {
				sift_semi_cache_hits = sift_facet_f2_hits = sift_facet_f2_fallbacks = 0;
				memset(&sift_facet_stats, 0, sizeof(sift_facet_stats));
				memset(&sift_docdir_stats, 0, sizeof(sift_docdir_stats));
				memset(&sift_segcache_stats, 0, sizeof(sift_segcache_stats));
				memset(&sift_preagg_read_stats, 0, sizeof(sift_preagg_read_stats));
			}
		} else if (sub == 6) {
			SiftBuildShared *sh = c->p[2];
			if (sh == NULL)
				sift_test_build_peak = Max(sift_test_build_peak, (int) c->u[1]);
			else {
				Size *parts = (Size *) ((char *) sh + sh->part_live_offset), local = (Size) c->u[0];
				SpinLockAcquire(&sh->mutex);
				sh->parts_live = sh->parts_live - parts[c->i[2]] + local;
				parts[c->i[2]] = local;
				local = sh->parts_live + sift_spool_arena_used(sift_build_spool_arena(sh)) + sh->spool_offset + sift_spool_arena_size(0) + (sh->nparticipants - 1) * (sizeof(SiftBuildPart) + RANGE_QUEUE_BYTES);
				sh->peak_kb = Max(sh->peak_kb, (int) Min((local + 1023) / 1024, INT_MAX));
				sift_test_build_peak = Max(sift_test_build_peak, sh->peak_kb);
				SpinLockRelease(&sh->mutex);
			}
		} else if (sub == 3) {
			if (c->i[1] == 1)
				*c = (Bm25PgCall) {.i = {0, 0, sift_test_fail_merge}, .b = {sift_test_merge_participant()}};
			else if (c->i[1] == 2) {
				sift_test_merge_term = bm25_test_merge_term_cb;
				mem_watch_cb = (MemoryContextCallback) {.func = mem_watch_gone, .arg = c->p[0]};
				MemoryContextRegisterResetCallback(c->p[0], &mem_watch_cb);
			} else
				ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to sift.test_fail_merge")));
		}
	}
#endif
}
SiftStatus sift_bm25_pg_op(int32 op, Bm25PgCall *c, SiftErrBuf *err) {
	SiftStatus st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		if (op < 10)
			exec_wbuf_d(op, c);
		else if (op < 20)
			exec_maint_d(op, c);
		else if (op < 30)
			exec_plan_d(op, c);
		else
			exec_sql_d(op, c);
	} SIFT_HOST_CATCH();
	return st;
}
static void stage_flush_all(void) { pg_b_call(25, &(Bm25PgCall) {0}); }
static bool plan_on_conflict(const Plan *p) { return p != NULL && IsA(p, ModifyTable) && ((const ModifyTable *) p)->onConflictAction != ONCONFLICT_NONE; }
static bool stmt_speculates(const PlannedStmt *ps) {
	if (plan_on_conflict(ps->planTree))
		return true;
	foreach_ptr(Plan, sub, ps->subplans)
		if (plan_on_conflict(sub))
			return true;
	return false;
}
static void stage_run(SIFT_RUN_PARAMS) {
	bool spec = stmt_speculates(qd->plannedstmt);
	stage_flush_all();
	pg_b_speculating += spec;
	PG_TRY(); {
		(prev_run ? prev_run : standard_ExecutorRun)(SIFT_RUN_ARGS);
	} PG_FINALLY(); {
		pg_b_speculating -= spec;
	} PG_END_TRY();
	stage_flush_all();
}
static void stage_utility(PlannedStmt *ps, const char *q, bool ro, ProcessUtilityContext cx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc) {
	stage_flush_all();
	(prev_utility ? prev_utility : standard_ProcessUtility)(ps, q, ro, cx, p, e, d, qc);
	stage_flush_all();
}
static void stage_xact(XactEvent ev, void *arg) { sift_rs_bm25_stage_xact((ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE) ? 1 : (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_PREPARE || ev == XACT_EVENT_ABORT) ? 2 : 0, &pg_b_speculating); }
static void stage_subxact(SubXactEvent ev, SubTransactionId mine, SubTransactionId parent, void *arg) {
	if (ev == SUBXACT_EVENT_COMMIT_SUB || ev == SUBXACT_EVENT_ABORT_SUB)
		pg_b_call(28, &(Bm25PgCall) {.u = {mine, parent}, .b = {ev == SUBXACT_EVENT_COMMIT_SUB, ev == SUBXACT_EVENT_ABORT_SUB}});
}
void sift_wbuf_stage_init(void) {
	prev_run = ExecutorRun_hook;
	ExecutorRun_hook = stage_run;
	prev_utility = ProcessUtility_hook;
	ProcessUtility_hook = stage_utility;
	sift_xact_callback(stage_xact, NULL);
	sift_subxact_callback(stage_subxact, NULL);
}
static bool is_sift_rel(Relation idx) { return idx->rd_rel->relam == sift_catalog()->am; }
static bool vac_trunc(Relation idx) { return sift_index_options(idx)->vacuum_truncate; }
static void bd_wbuf_wrap(Relation i, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *s, IndexBulkDeleteResult *st) { (void) sift_wbuf_bulkdelete(i, e, cb, s, st); }
static const SiftMaintOps bm25_ops = {.name = "sift", .worker = SIFT_WK_BM25_READ_PROMOTE, .step_lock = RowExclusiveLock, .vacuum_to_fixed_point = true, .vacuum_budget = true, .is_index = is_sift_rel, .seal = sift_wbuf_seal, .vacuum_seal = sift_wbuf_seal_vacuum, .promote_next = promote_next, .merge_next = merge_next, .merge_locked = merge_locked, .bulkdelete_immutable = bm25_bd_imm_cb, .bulkdelete_wbuf = bd_wbuf_wrap, .vacuum_truncate = vac_trunc, .vacuum_refresh = bm25_refresh_dead_cb};
void sift_maint_after_seal(Relation i, bool a) { sift_mops_after_seal(&bm25_ops, i, a); }
void sift_maint_self_promote(Relation i) { sift_mops_self_promote(&bm25_ops, i); }
bool sift_maint_make_room(Relation i) {
	if (sift_mops_make_room(&bm25_ops, i))
		return true;
	sift_bm25_report_exhaustion(i);
	return false;
}
IndexBulkDeleteResult *sift_ambulkdelete(IndexVacuumInfo *i, IndexBulkDeleteResult *s, IndexBulkDeleteCallback cb, void *cs) {
	s = sift_mops_bulkdelete(&bm25_ops, i, s, cb, cs);
	sift_mem_trim_os();
	return s;
}
IndexBulkDeleteResult *sift_amvacuumcleanup(IndexVacuumInfo *i, IndexBulkDeleteResult *s) { return sift_mops_vacuumcleanup(&bm25_ops, i, s); }
void sift_bm25_maint_init(void) {
	sift_mops_register(&bm25_ops);
	sift_wbuf_stage_init();
}
SiftStepResult run_step(Relation i, bool prop, StepFn fn, const void *arg) {
	Bm25PgCall c = {.p = {i, (void *) fn, (void *) arg}, .b = {prop}};
	pg_b_call(48, &c);
	if (c.p[3] != NULL)
		sift_subxact_rethrow(c.p[3]);
	return (SiftStepResult) c.i[0];
}
PGDLLEXPORT void sift_merge_worker(dsm_segment *seg, shm_toc *toc);
void sift_merge_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_bm25_merge_worker(seg, toc); }
void bm25_run_with_agg_force(void (*cb) (void *), void *ctx) {
	const bool save_force = sift_agg_force;
	sift_agg_force = true;
	PG_TRY(); {
		cb(ctx);
	} PG_FINALLY(); {
		sift_agg_force = save_force;
	} PG_END_TRY();
}
static const struct config_enum_entry pd_opts[] = {{"off", SIFT_PUSHDOWN_OFF, false}, {"on", SIFT_PUSHDOWN_ON, false}, {"force", SIFT_PUSHDOWN_FORCE, false}, {"false", SIFT_PUSHDOWN_OFF, true}, {"true", SIFT_PUSHDOWN_ON, true}, {NULL, 0, false}};
void sift_pushdown_init(void) { DefineCustomEnumVariable("sift.filter_pushdown", "Ranked scans take the tuples a bitmap of the other quals keeps: off, on (by cost) or force.", NULL, &sift_filter_pushdown, SIFT_PUSHDOWN_ON, pd_opts, PGC_USERSET, 0, NULL, NULL, NULL); }
const CustomPathMethods sift_scan_path_methods = {.CustomName = "Sift BM25 Search", .PlanCustomPath = bm25_plan_scan_cb};
const CustomPathMethods sift_count_path_methods = {.CustomName = "Sift BM25 Count", .PlanCustomPath = bm25_plan_count_cb};
const CustomScanMethods sift_scan_plan_methods = {.CustomName = "Sift BM25 Search", .CreateCustomScanState = sift_create_scan_state};
const CustomScanMethods sift_count_plan_methods = {.CustomName = "Sift BM25 Count", .CreateCustomScanState = sift_create_scan_state};
static void sift_set_rel_pathlist_cb(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte) {
	if (prev_pathlist_hook)
		prev_pathlist_hook(r, rel, rti, rte);
	pg_b_call(93, &(Bm25PgCall) {.p = {r, rel, rte}, .u = {rti}});
}
static void sift_set_join_pathlist_cb(PlannerInfo *r, RelOptInfo *jr, RelOptInfo *o, RelOptInfo *i, JoinType jt, JoinPathExtraData *ex) {
	if (prev_join_hook)
		prev_join_hook(r, jr, o, i, jt, ex);
	pg_b_call(94, &(Bm25PgCall) {.p = {r, jr, o, i, ex}, .i = {0, jt}});
}
static void sift_upper_paths_cb(PlannerInfo *r, UpperRelationKind st, RelOptInfo *in, RelOptInfo *out, void *ex) {
	if (prev_upper_hook)
		prev_upper_hook(r, st, in, out, ex);
	sift_rs_bm25_upper_paths(r, st, in, out, ex, r->query_level, st == UPPERREL_GROUP_AGG && in != NULL && in->reloptkind == RELOPT_BASEREL && planner_rt_fetch(in->relid, r)->rtekind == RTE_RELATION);
}
static PlannedStmt *sift_score_planner_cb(SIFT_PLANNER_PARAMS) {
	PlannedStmt *stmt;
	sift_planner_epoch++;
	sift_rs_bm25_score_planner_prep(parse, sift_enable_scan, sift_catalog()->am != InvalidOid);
	sift_vis_scope(true);
	PG_TRY(); {
		stmt = (prev_planner_hook ? prev_planner_hook : standard_planner)(SIFT_PLANNER_ARGS(parse));
	} PG_FINALLY(); {
		sift_vis_scope(false);
	} PG_END_TRY();
	sift_finish_plan(stmt, sift_enable_scan);
	return stmt;
}
void sift_planner_init(void) {
	static const CustomScanMethods *const ms[] = {&sift_scan_plan_methods, &sift_count_plan_methods, &sift_fallback_plan_methods, &sift_agg_plan_methods, &sift_agg_ordered_plan_methods, &sift_agg_join_plan_methods, &sift_agg_asof_plan_methods, &sift_agg_push_plan_methods, &sift_agg_scope_union_semi_probe_methods};
	for (size_t i = 0; i < lengthof(ms); i++)
		RegisterCustomScanMethods(ms[i]);
	sift_agg_live_register();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = sift_set_rel_pathlist_cb;
	prev_join_hook = set_join_pathlist_hook;
	set_join_pathlist_hook = sift_set_join_pathlist_cb;
	prev_upper_hook = create_upper_paths_hook;
	create_upper_paths_hook = sift_upper_paths_cb;
	prev_planner_hook = planner_hook;
	planner_hook = sift_score_planner_cb;
}
#define BM25_SQL_DEF(fn, id) Datum fn(PG_FUNCTION_ARGS) { return pg_b_sql((id), fcinfo); }
#define BM25_SQL(fn, id) PG_FUNCTION_INFO_V1(fn); BM25_SQL_DEF(fn, id)
BM25_SQL_DEF(sift_segments, 4)
BM25_SQL_DEF(sift_index_info, 5)
BM25_SQL(sift_worker_state_dir, 6)
BM25_SQL(sift_worker_history_dir, 7)
BM25_SQL_DEF(sift_segment_postings, 8)
BM25_SQL_DEF(sift_verify, 9)
#ifdef SIFT_TESTING
BM25_SQL(sift_test_wbuf_walk_calls, 1)
BM25_SQL(sift_test_merge_work, 2)
BM25_SQL(sift_test_merge_claim, 3)
BM25_SQL(sift_test_wbuf_legacy_summary, 10)
BM25_SQL(sift_test_postings, 11)
BM25_SQL(sift_test_segment_parts, 12)
BM25_SQL(sift_test_attr_dump, 13)
BM25_SQL(sift_test_segment_formats, 14)
BM25_SQL(sift_test_bm25_upgrade_format, 15)
BM25_SQL(sift_test_blob_check, 16)
BM25_SQL(sift_test_term_blob, 17)
BM25_SQL(sift_test_blob_read, 18)
BM25_SQL(sift_test_posblk, 19)
BM25_SQL(sift_test_bridge_search, 20)
BM25_SQL(sift_test_read_stats, 21)
BM25_SQL(sift_test_wbuf_reads, 22)
BM25_SQL(sift_test_bm25_wbuf_seal, 23)
void sift_test_bm25_spool_wait(void) { if (!IsInParallelMode() && !IsParallelWorker()) SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL); }
void sift_test_phase_wait(int phase) { if (sift_test_phase_gate > 0) sift_test_hold(sift_test_phase_gate + phase); }
#endif
