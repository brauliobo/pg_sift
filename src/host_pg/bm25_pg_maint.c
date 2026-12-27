/*
 * host_pg/bm25_pg_maint.c - Thin PG leaf primitives, staging/maint/planner hooks,
 * and SQL trampolines for BM25 Slice B (Rust `bm25::pg_b`).
 */
#include "host_pg/bm25_pg_a.h"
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
#include "agg/hybrid/hybrid.h"
#include "agg/join/ffi.h"
#include "agg/ffi.h"
#include "agg/scope/ffi.h"
#include "bm25/build/int.h"
#include "bm25/ffi.h"
#include "bm25/merge/merge.h"
#include "core/runtime.h"
#include "utils/syscache.h"
#include "core/bounds.h"
#include "core/ffi.h"
#include "core/f1/lane.h"
#include "core/maint/ffi.h"
#include "core/maint/int.h"
#include "core/shm/ffi.h"
#include "core/spill_gate.h"
#include "core/sql/inspect_ops.h"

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

extern void bm25_stamp_failure(uint32 *flags, uint32 *total);
extern void bm25_flush_stages(void);
extern void bm25_stage_subxact(bool commit, bool aborting, uint32 mine, uint32 parent);
extern int32 bm25_run_step(Relation index, bool propagate, StepFn fn, const void *arg, ErrorData **rethrow);
extern void bm25_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte);
extern void bm25_join_paths(PlannerInfo *root, RelOptInfo *join, RelOptInfo *outer, RelOptInfo *inner, JoinType kind, JoinPathExtraData *extra);
extern SiftStatus sift_rs_bm25_sql_entry(int32 id, FunctionCallInfo fcinfo, uint64 *out, bool *isnull, SiftErrBuf *err);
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
	bm25_stamp_failure(&meta->flags, &meta->failures_total);
	meta->maint_failed_at = GetCurrentTimestamp();
	meta->maint_errcode = fn->err->sqlerrcode;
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
#define BM25_TRY(name, args) \
 extern SiftStatus name args; \
 SiftStatus name args { SiftStatus status; SIFT_HOST_TRY(err, status)
#define BM25_END SIFT_HOST_CATCH(); return status; }
#define BM25_LEAF(type, name, args) extern type name args; type name args
typedef struct { void *child; void *detail; void *extra; void *lists; void *right; int64 tag; int64 kind; int64 number; int64 level; uint64 oid; uint64 value; uint64 collation; bool is_null; bool float_cast; bool row_test; bool use_or; bool simple_agg; bool junk; bool parallel_safe; bool constant_qual; bool parallel_aware; bool count_all; bool count_any; double rows; double startup; double total; } NodeInfo;
BM25_LEAF(NodeInfo, bm25_pg_node_info, (Node *n)) {
	if (!n) return (NodeInfo) {0};
	switch (nodeTag(n)) {
		case T_Var: return (NodeInfo) {.child = ((Var *) n)->varnullingrels, .tag = 1, .kind = ((Var *) n)->varno, .number = ((Var *) n)->varattno, .level = ((Var *) n)->varlevelsup, .oid = ((Var *) n)->vartype};
		case T_Const: return (NodeInfo) {.tag = 2, .oid = ((Const *) n)->consttype, .value = (uint64) ((Const *) n)->constvalue, .collation = ((Const *) n)->constcollid, .is_null = ((Const *) n)->constisnull};
		case T_Param: return (NodeInfo) {.tag = 3, .kind = ((Param *) n)->paramkind, .oid = ((Param *) n)->paramtype};
		case T_OpExpr: return (NodeInfo) {.child = ((OpExpr *) n)->args, .tag = 4, .oid = ((OpExpr *) n)->opno};
		case T_FuncExpr: return (NodeInfo) {.child = ((FuncExpr *) n)->args, .tag = 5, .oid = ((FuncExpr *) n)->funcid, .float_cast = ((FuncExpr *) n)->funcid == F_FLOAT8_FLOAT4};
		case T_BoolExpr: return (NodeInfo) {.child = ((BoolExpr *) n)->args, .tag = 6, .kind = ((BoolExpr *) n)->boolop};
		case T_NullTest: return (NodeInfo) {.child = ((NullTest *) n)->arg, .tag = 7, .kind = ((NullTest *) n)->nulltesttype, .row_test = ((NullTest *) n)->argisrow};
		case T_ScalarArrayOpExpr: return (NodeInfo) {.child = ((ScalarArrayOpExpr *) n)->args, .tag = 8, .oid = ((ScalarArrayOpExpr *) n)->opno, .use_or = ((ScalarArrayOpExpr *) n)->useOr};
		case T_RelabelType: return (NodeInfo) {.child = ((RelabelType *) n)->arg, .tag = 9};
		case T_RestrictInfo: return (NodeInfo) {.child = ((RestrictInfo *) n)->clause, .detail = ((RestrictInfo *) n)->mergeopfamilies, .tag = 10, .oid = ((RestrictInfo *) n)->security_level};
		case T_ArrayExpr: return (NodeInfo) {.child = ((ArrayExpr *) n)->elements, .tag = 11};
		case T_Aggref: return (NodeInfo) {.child = ((Aggref *) n)->args, .tag = 12, .simple_agg = ((Aggref *) n)->aggdistinct == NIL && ((Aggref *) n)->aggorder == NIL && ((Aggref *) n)->aggfilter == NULL && ((Aggref *) n)->aggkind == AGGKIND_NORMAL && ((Aggref *) n)->agglevelsup == 0 && ((Aggref *) n)->aggsplit == AGGSPLIT_SIMPLE, .count_all = ((Aggref *) n)->aggfnoid == F_COUNT_, .count_any = ((Aggref *) n)->aggfnoid == F_COUNT_ANY};
		case T_TargetEntry: return (NodeInfo) {.child = ((TargetEntry *) n)->expr, .detail = ((TargetEntry *) n)->resname, .tag = 13, .kind = ((TargetEntry *) n)->resno, .junk = ((TargetEntry *) n)->resjunk};
		case T_Limit: return (NodeInfo) {.child = ((Limit *) n)->plan.lefttree, .detail = ((Limit *) n)->plan.qual, .extra = ((Limit *) n)->limitCount, .lists = ((Limit *) n)->limitOffset, .right = ((Limit *) n)->plan.righttree, .tag = 14, .kind = ((Limit *) n)->limitOption};
		case T_CustomScan: return (NodeInfo) {.child = ((CustomScan *) n)->scan.plan.lefttree, .detail = ((CustomScan *) n)->scan.plan.qual, .extra = ((CustomScan *) n)->custom_private, .lists = ((CustomScan *) n)->custom_plans, .right = ((CustomScan *) n)->scan.plan.righttree, .tag = 15, .kind = ((CustomScan *) n)->methods == &sift_scan_plan_methods ? 1 : (((CustomScan *) n)->methods == &sift_count_plan_methods ? 2 : (((CustomScan *) n)->methods == &sift_hybrid_plan_methods ? 3 : 0))};
		case T_CustomPath: return (NodeInfo) {.child = ((CustomPath *) n)->path.pathkeys, .detail = ((CustomPath *) n)->custom_private, .tag = 16, .kind = ((CustomPath *) n)->methods == &sift_scan_path_methods ? 1 : (((CustomPath *) n)->methods == &sift_count_path_methods ? 2 : (((CustomPath *) n)->methods == &sift_fallback_path_methods ? 4 : 0)), .number = ((CustomPath *) n)->path.parallel_workers, .oid = ((CustomPath *) n)->flags, .rows = ((CustomPath *) n)->path.rows, .startup = ((CustomPath *) n)->path.startup_cost, .total = ((CustomPath *) n)->path.total_cost, .parallel_safe = ((CustomPath *) n)->path.parallel_safe, .parallel_aware = ((CustomPath *) n)->path.parallel_aware};
		case T_ProjectionPath: return (NodeInfo) {.child = ((ProjectionPath *) n)->subpath, .tag = 17};
		case T_AppendPath: return (NodeInfo) {.child = ((AppendPath *) n)->subpaths, .tag = 18};
		case T_MergeAppendPath: return (NodeInfo) {.child = ((MergeAppendPath *) n)->subpaths, .tag = 19};
		case T_SortPath: return (NodeInfo) {.child = ((SortPath *) n)->subpath, .tag = 20};
		case T_GatherPath: return (NodeInfo) {.child = ((GatherPath *) n)->subpath, .tag = 21};
		case T_BitmapHeapPath: return (NodeInfo) {.child = ((BitmapHeapPath *) n)->bitmapqual, .detail = ((BitmapHeapPath *) n)->path.param_info, .tag = 22, .startup = ((BitmapHeapPath *) n)->path.total_cost, .parallel_safe = ((BitmapHeapPath *) n)->path.parallel_safe};
		case T_BitmapAndPath: return (NodeInfo) {.child = ((BitmapAndPath *) n)->bitmapquals, .tag = 23};
		case T_BitmapOrPath: return (NodeInfo) {.child = ((BitmapOrPath *) n)->bitmapquals, .tag = 24};
		case T_IndexPath: return (NodeInfo) {.child = ((IndexPath *) n)->indexinfo, .detail = ((IndexPath *) n)->indexclauses, .tag = 25, .rows = ((IndexPath *) n)->indextotalcost};
		case T_Result: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 26, .constant_qual = ((Result *) n)->resconstantqual != NULL};
		case T_Gather: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 27};
		case T_GatherMerge: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 28};
		case T_IncrementalSort: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 29};
		case T_MergeAppend: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .extra = ((MergeAppend *) n)->mergeplans, .right = ((Plan *) n)->righttree, .tag = 30};
		case T_Append: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .extra = ((Append *) n)->appendplans, .right = ((Plan *) n)->righttree, .tag = 31};
		case T_SubqueryScan: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .extra = ((SubqueryScan *) n)->subplan, .right = ((Plan *) n)->righttree, .tag = 32};
		case T_ModifyTable: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .lists = ((ModifyTable *) n)->returningLists, .right = ((Plan *) n)->righttree, .tag = 33};
		case T_BitmapHeapScan: return (NodeInfo) {.child = ((Plan *) n)->lefttree, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 34};
		case T_BitmapIndexScan: return (NodeInfo) {.child = ((BitmapIndexScan *) n)->indexqualorig, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 35, .oid = ((BitmapIndexScan *) n)->indexid};
		case T_BitmapAnd: return (NodeInfo) {.child = ((BitmapAnd *) n)->bitmapplans, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 36};
		case T_BitmapOr: return (NodeInfo) {.child = ((BitmapOr *) n)->bitmapplans, .detail = ((Plan *) n)->qual, .right = ((Plan *) n)->righttree, .tag = 37};
		default: return (NodeInfo) {0};
	}
}
typedef struct { void *base; uint64 stride; } JoinWbuf;
BM25_TRY(bm25_pg_join_wbuf, (JoinWbuf *result, SiftErrBuf *err)) { *result = (JoinWbuf) {.base = (void *) TYPEALIGN(PG_CACHE_LINE_SIZE, sift_dsm_join("sift_bm25_wbuf_open", 257 * PG_CACHE_LINE_SIZE, wbuf_dsm_init_cb)), .stride = PG_CACHE_LINE_SIZE}; } BM25_END
typedef struct { void *data; int64 buffer; uint64 page_type; uint64 generation; uint64 used; bool valid; } ReadLane;
BM25_TRY(bm25_pg_read_lane, (Relation index, uint64 block, int64 mode, ReadLane *result, SiftErrBuf *err)) {
	Buffer hb = sift_lane_read_locked(index, (BlockNumber) block, (int) mode);
	Page hp = BufferGetPage(hb);
	bool ok = sift_page_layout_ok(hp);
	*result = (ReadLane) {.data = SiftPageGetData(hp), .buffer = hb, .page_type = ok ? SiftPageGetOpaque(hp)->type : 0, .generation = (ok ? SiftPageGetOpaque(hp)->gen : 0), .used = SiftPageGetUsed(hp), .valid = ok};
} BM25_END
typedef struct { void *data; int64 buffer; uint64 page_type; uint64 pages; uint64 used; bool valid; } ReadHeader;
BM25_TRY(bm25_pg_read_header, (Relation index, uint64 block, uint64 generation, ReadHeader *result, SiftErrBuf *err)) {
	Buffer hb = sift_lane_read_locked(index, (BlockNumber) block, SIFT_BUF_LOCK_SHARE);
	Page hp = BufferGetPage(hb);
	bool ok = sift_page_layout_ok(hp);
	sift_store_check_page(index, hb, SIFT_PT_WBUFHEADER, generation);
	*result = (ReadHeader) {.data = SiftPageGetData(hp), .buffer = hb, .page_type = ok ? SiftPageGetOpaque(hp)->type : 0, .pages = 1 + sift_lane_npages(SiftLaneHdr(hp)), .used = SiftPageGetUsed(hp), .valid = ok};
} BM25_END
BM25_TRY(bm25_pg_write_summary, (Relation index, void *summary, int64 buffer, bool extend, SiftErrBuf *err)) {
	SiftXlog st = sift_xlog_start(index);
	Page hp = sift_xlog_register(&st, (Buffer) buffer, 0);
	memcpy(SiftPageGetData(hp) + SIFT_WBUF_SUMMARY_OFF, summary, sizeof(SiftWbufSummaryData));
	if (extend)
		SiftPageSetUsed(hp, SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData));
	sift_xlog_finish(&st);
} BM25_END
BM25_TRY(bm25_pg_lane_iter, (MemoryContext context, Relation index, const SiftSegEntry *entry, void *reader, void **result, SiftErrBuf *err)) {
	SiftLaneIter *it = MemoryContextAllocZero(context, sizeof(*it));
	sift_lane_iter_init(it, index, entry);
	it->skip = bm25_wbuf_page_skip_cb;
	it->skip_arg = reader;
	*result = it;
} BM25_END
typedef struct { void *data; uint64 used; bool valid; bool skipped; bool more; } LaneNext;
BM25_TRY(bm25_pg_lane_next, (SiftLaneIter *iter, Page page, uint64 size, LaneNext *result, SiftErrBuf *err)) {
	SiftLaneIter *it = iter;
	bool ok = sift_lane_iter_next(it, page, (Size) size);
	*result = (LaneNext) {.data = ok ? SiftPageGetData(page) : NULL, .used = ok ? SiftPageGetUsed(page) : 0, .valid = ok, .skipped = ok && it->skipped, .more = ok && BlockNumberIsValid(it->nextblk)};
} BM25_END
BM25_TRY(bm25_pg_lane_delete, (Relation index, const SiftSegEntry *entry, void *reader, void *state, void *callback, void *arg, void *stats, uint64 size, int64 *result, SiftErrBuf *err)) { *result = sift_lane_bulkdelete(index, entry, (Size) size, sizeof(SiftWbufDocData), reader, bm25_wbuf_collect_docs_cb, bm25_wbuf_flag_doc_cb, state, (IndexBulkDeleteCallback) callback, arg, stats); } BM25_END
BM25_LEAF(bool, bm25_pg_bool_arg, (FunctionCallInfo fcinfo)) { return DatumGetBool(fcinfo->args[0].value); }
BM25_TRY(bm25_pg_filter_page, (void *filter, void *arg, void *data, int64 count, bool *result, SiftErrBuf *err)) { *result = ((SiftWbufPageFilter) filter) (arg, data, (int) count); } BM25_END
typedef struct { void *options; bool narrow; bool positions; bool fields; } WbufOptions;
BM25_LEAF(WbufOptions, bm25_pg_wbuf_options, (Relation index)) {
	Relation idx = index;
		const SiftOptions *o = sift_index_options(idx);
		return (WbufOptions) {.options = (void *) o, .narrow = sift_test_wbuf_narrow, .positions = o->positions && !TEST_KNOB(sift_test_no_heap_positions, 0), .fields = IndexRelationGetNumberOfKeyAttributes(idx) > 1 || *sift_options_fields(o)};
}
typedef struct { uint64 limit; bool unique; } WbufLimit;
BM25_LEAF(WbufLimit, bm25_pg_wbuf_limit, (Relation index)) { Relation idx = index; return (WbufLimit) {.limit = sift_index_options(idx)->write_buffer_limit, .unique = idx->rd_index->indisunique}; }
BM25_TRY(bm25_pg_wbuf_cache, (Relation index, uint64 size, void **result, SiftErrBuf *err)) {
	Relation idx = index;
		if (idx->rd_amcache == NULL)
			idx->rd_amcache = MemoryContextAllocZero(idx->rd_indexcxt, (Size) size);
		*result = idx->rd_amcache;
} BM25_END
typedef struct { void *page; void *data; uint64 used; } BufferPage;
BM25_LEAF(BufferPage, bm25_pg_buffer_page, (int64 buffer)) { return (BufferPage) {.page = BufferGetPage((Buffer) buffer), .data = SiftPageGetData(BufferGetPage((Buffer) buffer)), .used = SiftPageGetUsed(BufferGetPage((Buffer) buffer))}; }
BM25_LEAF(void, bm25_pg_set_used, (Page page, uint64 used)) { SiftPageSetUsed(page, (Size) used); }
typedef struct { void *edit; void *page; void *data; uint64 used; } EditPage;
BM25_TRY(bm25_pg_edit_page, (uint64 format, int64 buffer, EditPage *result, SiftErrBuf *err)) {
	sift_page_edit_begin(&pg_b_ed, (Buffer) buffer, SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufPageHeaderData));
	if (format >= SIFT_WBUF_FORMAT_FIELDS)
		sift_page_edit_extra(&pg_b_ed, SIFT_PAGE_DATA_OFFSET + sizeof(SiftWbufWideHeaderData), sizeof(SiftWbufFieldHeaderData) - sizeof(SiftWbufWideHeaderData));
	*result = (EditPage) {.edit = &pg_b_ed, .page = pg_b_ed.page, .data = SiftPageGetData(pg_b_ed.page), .used = SiftPageGetUsed(pg_b_ed.page)};
} BM25_END
typedef struct { void *data; uint64 used; } PageView;
BM25_LEAF(PageView, bm25_pg_page_view, (Page page)) { return (PageView) {.data = SiftPageGetData(page), .used = SiftPageGetUsed(page)}; }
typedef struct { void *cache; void *context; void *amcache; void *index_context; uint64 relid; bool unique; bool positions; bool narrow; bool speculating; } InsertInfo;
BM25_LEAF(InsertInfo, bm25_pg_insert_info, (Relation index, IndexInfo *info)) {
	Relation idx = index;
	IndexInfo *ii = info;
	return (InsertInfo) {.cache = ii->ii_AmCache, .context = ii->ii_Context, .amcache = idx->rd_amcache, .index_context = idx->rd_indexcxt, .relid = RelationGetRelid(idx), .unique = idx->rd_index->indisunique, .positions = sift_index_options(idx)->positions, .narrow = sift_test_wbuf_narrow || TEST_KNOB(sift_test_no_heap_positions, 0), .speculating = pg_b_speculating > 0};
}
BM25_LEAF(void, bm25_pg_set_insert_cache, (IndexInfo *info, void *cache)) { info->ii_AmCache = cache; }
BM25_LEAF(void, bm25_pg_set_index_cache, (Relation index, void *cache)) { index->rd_amcache = cache; }
BM25_TRY(bm25_pg_heap_committed, (Relation relation, ItemPointer tid, bool *result, SiftErrBuf *err)) {
	Relation heap = relation;
	if (heap->rd_rel->relam != HEAP_TABLE_AM_OID)
		*result = false;
	else {
		Buffer b = ReadBuffer(heap, ItemPointerGetBlockNumber((ItemPointer) tid));
		LockBuffer(b, BUFFER_LOCK_SHARE);
		*result = !HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(BufferGetPage(b), PageGetItemId(BufferGetPage(b), ItemPointerGetOffsetNumber((ItemPointer) tid))));
		UnlockReleaseBuffer(b);
	}
} BM25_END
BM25_TRY(bm25_pg_alloc_doc_keys, (MemoryContext context, void **result, SiftErrBuf *err)) { *result = MemoryContextAllocZero(context, sizeof(SiftDocKeys)); } BM25_END
BM25_LEAF(void *, bm25_pg_insert_cache, (IndexInfo *info)) { return info->ii_AmCache; }
BM25_LEAF(uint64, bm25_pg_decoded, (Relation index, SiftDirSnapshot *snap, uint64 generation)) { return sift_cwbuf_decoded(index, &((const SiftDirSnapshot *) snap)->meta, generation); }
typedef struct { int64 now; int64 naptime; uint64 oid; bool enabled; } NoteDecoded;
BM25_TRY(bm25_pg_note_decoded, (Relation index, uint64 generation, uint64 docs, NoteDecoded *result, SiftErrBuf *err)) {
	Relation idx = index;
	sift_cwbuf_decoded_note(idx, generation, docs);
	*result = (NoteDecoded) {.now = GetCurrentTimestamp(), .naptime = sift_maintenance_naptime, .oid = RelationGetRelid(idx), .enabled = sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() && idx->rd_rel->relpersistence != RELPERSISTENCE_TEMP};
} BM25_END
typedef struct { int64 start; uint64 relid; bool stay; } WorkerConnect;
BM25_TRY(bm25_pg_worker_connect, (uint64 arg, int64 kind, WorkerConnect *result, SiftErrBuf *err)) {
	static ErrorContextCallback errctx;
	Oid oid = sift_maint_worker_connect((Datum) arg, &errctx);
	*result = (WorkerConnect) {.start = GetCurrentTimestamp(), .relid = oid, .stay = sift_maint_stay_begin(oid, (SiftWorkerKind) kind)};
} BM25_END
BM25_TRY(bm25_pg_worker_tracker, (MemoryContext context, uint64 budget, void **result, SiftErrBuf *err)) { sift_mem_init_sub(&pg_b_mt, "maint_worker_step", context, false, (Size) budget); *result = &pg_b_mt; } BM25_END
BM25_TRY(bm25_pg_record_failure, (Relation index, ErrorData *error, SiftErrBuf *err)) {
	FailureNoteCb fn = {.err = error, .p0_drain = sift_maint_f1_has_sealed(index)};
	sift_meta_update(index, stamp_failure_tramp, &fn);
	if (((const ErrorData *) error)->sqlerrcode != ERRCODE_CONFIGURATION_LIMIT_EXCEEDED)
		sift_maint_schedule_f1_retry(index, fn.next_retry);
} BM25_END
BM25_TRY(bm25_pg_warn_index, (Relation index, ErrorData *error, SiftErrBuf *err)) { warn_failure_msg("sift", RelationGetRelationName(index), index, error); } BM25_END
BM25_TRY(bm25_pg_warn_failure, (const char *kind, const char *name, Relation index, ErrorData *error, bool damaged, SiftErrBuf *err)) {
	if (damaged)
		ereport(WARNING, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("%s index \"%s\" is quarantined; maintenance stopped", (const char *) kind, (const char *) name), index ? errhint("Queries and maintenance run without it. Rebuild online: REINDEX INDEX CONCURRENTLY %s;", sift_index_ident(index)) : 0));
	else
		warn_failure_msg(kind, name, index, error);
} BM25_END
BM25_TRY(bm25_pg_run_subxact, (Relation index, SiftWriteTarget *writer, void *callback, void *arg, void **result, SiftErrBuf *err)) { void *step[] = {index, writer, callback, arg}; *result = sift_run_in_subxact(run_step_tramp, step, NULL, NULL, SIFT_SUBXACT_CATCH_CANCEL); } BM25_END
typedef struct { int64 workers; bool restricted; } WorkerLimits;
BM25_LEAF(WorkerLimits, bm25_pg_worker_limits, (void)) { return (WorkerLimits) {.workers = max_parallel_maintenance_workers, .restricted = sift_in_vacuum() || sift_xid_unassignable()}; }
BM25_LEAF(int64, bm25_pg_range_bytes, (void)) { return TEST_KNOB(sift_test_range_bytes, 0); }
#ifdef SIFT_TESTING
BM25_TRY(bm25_pg_watch_memory, (MemoryContext context, SiftErrBuf *err)) { mem_watch(context); } BM25_END
#endif
BM25_TRY(bm25_pg_inner_tracker, (MemoryContext context, uint64 budget, void **result, SiftErrBuf *err)) {
	sift_mem_init_sub(&pg_b_mt_inner, "bm25_merge", context, false, (Size) budget);
#ifdef SIFT_TESTING
	mem_watch_tracker(&pg_b_mt_inner);
#endif
	*result = &pg_b_mt_inner;
} BM25_END
typedef struct { void *shared; void *index; } WorkerBegin;
BM25_TRY(bm25_pg_worker_begin, (SiftParWorker *worker, shm_toc *toc, dsm_segment *segment, WorkerBegin *result, SiftErrBuf *err)) {
	SiftParWorker *w = worker;
	sift_par_worker_begin(w, toc);
	SharedFileSetAttach(&((SiftBuildShared *) w->shared)->fileset, segment);
	result->shared = w->shared;
	result->index = w->index;
} BM25_END
void
bm25a_build_storage(const void *shared, BuildStorage *out)
{
	SiftBuildShared *sh = (SiftBuildShared *) shared;
	SiftBuildRanges *rg = &sh->ranges;

	*out = (BuildStorage) {&sh->fileset.fs, sift_build_spool_arena(sh), &rg->ref,
						   rg->cut, rg->seg, sh->budget, sh->nparticipants, sh->f21};
}

BM25_LEAF(uint64, bm25_pg_shared_size, (void)) { return sizeof(SiftBuildShared); }
BM25_TRY(bm25_pg_init_shared, (SiftParLeader *leader, Relation index, SiftWriteTarget *writer, void *entries, void *cuts, int64 nsegs, int64 ncuts, int64 workers, void **result, SiftErrBuf *err)) {
	SiftParLeader *ldr = leader;
	SiftBuildShared *sh = ldr->shared;
	*sh = (SiftBuildShared) {.common = {InvalidOid, RelationGetRelid(index), false}, .nparticipants = (int) workers + 1, .budget = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, (int) workers + 1, 1), .f21 = sift_wt_bm25_f21(writer), .ranges = {.nsegs = (int) nsegs}};
	ConditionVariableInit(&sh->ranges.cv);
	SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
	SpinLockInit(&sh->mutex);
	memcpy(sh->ranges.seg, entries, (Size) nsegs * sizeof(SiftSegEntry));
	memcpy(sh->ranges.cut, cuts, (Size) ncuts * sizeof(SiftTermCut));
	*result = sh;
} BM25_END
BM25_TRY(bm25_pg_claim_segment, (Relation index, uint64 generation, bool wait, bool *result, SiftErrBuf *err)) {
	LOCKTAG tag;
	SET_LOCKTAG_OBJECT(tag, MyDatabaseId, RelationGetRelid(index), (uint32) generation, (uint16) (generation >> 32));
	*result = LockAcquire(&tag, ExclusiveLock, false, !wait) != LOCKACQUIRE_NOT_AVAIL;
} BM25_END
BM25_TRY(bm25_pg_release_segment, (Relation index, uint64 generation, SiftErrBuf *err)) {
	LOCKTAG tag;
	SET_LOCKTAG_OBJECT(tag, MyDatabaseId, RelationGetRelid(index), (uint32) generation, (uint16) (generation >> 32));
	LockRelease(&tag, ExclusiveLock, false);
} BM25_END
typedef struct { void *tracker; int64 temp_limit; bool positions; } PromoteTracker;
BM25_TRY(bm25_pg_promote_tracker, (MemoryContext context, uint64 budget, PromoteTracker *result, SiftErrBuf *err)) { sift_mem_init_sub(&pg_b_mt_promote, "bm25_promote", context, false, (Size) budget); *result = (PromoteTracker) {.tracker = &pg_b_mt_promote, .temp_limit = temp_file_limit, .positions = !TEST_KNOB(sift_test_no_heap_positions, 0)}; } BM25_END
typedef struct { int64 temp_limit; uint64 max_bytes; bool wide; } MergeLimits;
BM25_TRY(bm25_pg_merge_limits, (Relation index, MergeLimits *result, SiftErrBuf *err)) { *result = (MergeLimits) {.temp_limit = temp_file_limit, .max_bytes = merge_max_bytes(), .wide = sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT)}; } BM25_END
typedef struct { int64 fanin; int64 rewrite_pct; int64 vacuum_segments; int64 input_limit; uint64 buffer_limit; uint64 budget; } MergeOptions;
BM25_LEAF(MergeOptions, bm25_pg_merge_options, (Relation index, int64 goal)) { const SiftOptions *o = sift_index_options(index); return (MergeOptions) {.fanin = o->merge_fanin, .rewrite_pct = o->dead_rewrite_pct, .vacuum_segments = o->vacuum_segments, .input_limit = (int64) sift_phase_inputs().lim_bm25_merge_inputs.value, .buffer_limit = o->write_buffer_limit, .budget = (SiftMergeGoal) goal == SIFT_GOAL_VACUUM ? sift_vacuum_rewrite_budget(false) : PG_UINT64_MAX}; }
BM25_LEAF(int64, bm25_pg_merge_bound, (int64 fanin, int64 readers)) {
	SiftPhaseInputs inp = sift_phase_inputs();
	inp.fanin = sift_bound_value((int) fanin);
	inp.feasible_readers = sift_bound_value((int) readers);
	return (int64) sift_resource_bound(sift_resource_id(bm25_merge_step_select, inputs_segments, segments), &inp).value;
}
BM25_LEAF(void, bm25_pg_advance_version, (SiftDirSnapshot *snap)) { snap->version++; }
BM25_LEAF(void, bm25_pg_visit_merge_phase, (bool claim)) { sift_phase_visit(claim ? sift_resource_id(bm25_merge_choose, claim_all_visits, count) : sift_resource_id(bm25_merge_choose, merge_locked_visits, count)); }
typedef struct { void *tracker; void *inputs; double k1; double b; } MergeTracker;
BM25_TRY(bm25_pg_merge_tracker, (Relation index, MemoryContext context, uint64 budget, MergeTracker *result, SiftErrBuf *err)) {
	const SiftOptions *o = sift_index_options(index);
	sift_mem_init_sub(&pg_b_mt_merge, "bm25_merge", context, false, (Size) budget);
	SIFT_TEST_GATE(sift_test_merge_gate && MyBackendType == B_BG_WORKER, 4);
	*result = (MergeTracker) {.tracker = &pg_b_mt_merge, .inputs = &pg_b_mi, .k1 = (double) (float4) o->k1, .b = (double) (float4) o->b};
} BM25_END
typedef struct { int64 hits; int64 reads; int64 dirtied; int64 written; int64 temp_reads; int64 allocated; uint64 temp_writes; uint64 wal; } IoUsage;
BM25_LEAF(IoUsage, bm25_pg_io_usage, (MemoryContext context)) { return (IoUsage) {.hits = pgBufferUsage.shared_blks_hit, .reads = pgBufferUsage.shared_blks_read, .dirtied = pgBufferUsage.shared_blks_dirtied, .written = pgBufferUsage.shared_blks_written, .temp_reads = pgBufferUsage.temp_blks_read, .allocated = context != NULL ? (int64) (MemoryContextMemAllocated(context, false) + sizeof(SiftMergeQueue) + sizeof(SiftSegReadPlan) + sizeof(SiftPhaseInputs) + sizeof(BufferUsage) + sizeof(WalUsage) + 128) : 0, .temp_writes = (uint64) pgBufferUsage.temp_blks_written, .wal = (uint64) pgWalUsage.wal_bytes}; }
typedef struct { int64 entries; int64 irreducible; } QueueLimits;
BM25_LEAF(QueueLimits, bm25_pg_queue_limits, (Relation index, SiftMergeQueue *queue)) { return (QueueLimits) {.entries = SIFT_MERGE_ENTRIES(sift_index_options(index)->merge_fanin), .irreducible = queue ? queue->irreducible : 0}; }
BM25_TRY(bm25_pg_warn_exhausted, (Relation index, uint64 bytes, int64 count, int64 total, SiftErrBuf *err)) { ereport(WARNING, (errmsg("sift index \"%s\" merge exhausted: %d/%d segments irreducible under the merge size cap (%llu B)", RelationGetRelationName(index), (int) count, (int) total, (unsigned long long) bytes), errdetail("Remaining directory entries exceed the merge pressure threshold, but no pair fits within the merge size cap."), errhint("Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index."))); } BM25_END
typedef struct { void *index; uint64 generation; } OpenClaim;
BM25_TRY(bm25_pg_open_claim, (FunctionCallInfo fcinfo, OpenClaim *result, SiftErrBuf *err)) { *result = (OpenClaim) {.index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock), .generation = (uint64) PG_GETARG_INT64(1)}; } BM25_END
BM25_LEAF(Size, bm25_pg_list_len, (List *list)) { return list_length(list); }
BM25_LEAF(void *, bm25_pg_list_nth, (List *list, Size pos)) { return list_nth(list, (int) pos); }
BM25_LEAF(int32, bm25_pg_list_nth_int, (List *list, Size pos)) { return list_nth_int(list, (int) pos); }
BM25_LEAF(Oid, bm25_pg_list_nth_oid, (List *list, Size pos)) { return list_nth_oid(list, (int) pos); }
BM25_LEAF(void, bm25_pg_list_set_nth, (List *list, Size pos, void *value)) { lfirst(list_nth_cell(list, (int) pos)) = value; }
BM25_LEAF(void, bm25_pg_list_set_nth_int, (List *list, Size pos, int32 value)) { lfirst_int(list_nth_cell(list, (int) pos)) = (int) value; }
BM25_TRY(bm25_pg_make_set, (void *data, int64 count, void **result, SiftErrBuf *err)) { *result = makeConst(BYTEAOID, -1, InvalidOid, -1, count ? PointerGetDatum(mk_bytea(data, (Size) count * sizeof(int64))) : (Datum) 0, count == 0, false); } BM25_END
typedef struct { Oid am; Oid match_op; Oid match_func; Oid match_idx_func; Oid score_func; Oid max_score_func; } Catalog;
BM25_TRY(bm25_pg_catalog, (Catalog *result, SiftErrBuf *err)) { const SiftCatalog *cat = sift_catalog(); *result = (Catalog) {.am = cat->am, .match_op = cat->match_op, .match_func = cat->match_func, .match_idx_func = cat->match_idx_func, .score_func = cat->score_func, .max_score_func = cat->max_score_func}; } BM25_END
typedef struct { int32 filter_pushdown; int32 work_mem; int32 max_parallel_workers_per_gather; double cpu_operator_cost; double cpu_tuple_cost; double random_page_cost; double seq_page_cost; double parallel_setup_cost; bool enable_scan; bool parallel_scan; bool rls_scores; bool enable_bitmapscan; } Settings;
BM25_LEAF(Settings, bm25_pg_settings, (void)) { return (Settings) {.filter_pushdown = sift_filter_pushdown, .work_mem = work_mem, .max_parallel_workers_per_gather = max_parallel_workers_per_gather, .cpu_operator_cost = cpu_operator_cost, .cpu_tuple_cost = cpu_tuple_cost, .random_page_cost = random_page_cost, .seq_page_cost = seq_page_cost, .parallel_setup_cost = parallel_setup_cost, .enable_scan = sift_enable_scan, .parallel_scan = sift_parallel_scan, .rls_scores = sift_rls_scores, .enable_bitmapscan = enable_bitmapscan}; }
BM25_TRY(bm25_pg_semi_bad, (Node *node, bool *result, SiftErrBuf *err)) { *result = contain_volatile_functions(node) || semi_bad_walker(node, NULL); } BM25_END
typedef struct { void *restricts; void *indexes; void *joins; void *eclasses; void *parents; void *lateral; void *relids; int64 kind; uint64 relid; } RelInfo;
BM25_LEAF(RelInfo, bm25_pg_rel_info, (RelOptInfo *rel)) { RelOptInfo *r = rel; return (RelInfo) {.restricts = r->baserestrictinfo, .indexes = r->indexlist, .joins = r->joininfo, .eclasses = r->eclass_indexes, .parents = r->top_parent_relids, .lateral = r->lateral_relids, .relids = r->relids, .kind = r->reloptkind, .relid = r->relid}; }
typedef struct { void *parent; int64 kind; int64 workers; uint64 pages; double tuples; double visible; double rows; bool parallel; } RelStats;
BM25_LEAF(RelStats, bm25_pg_rel_stats, (RelOptInfo *rel)) { RelOptInfo *r = rel; return (RelStats) {.parent = r->top_parent, .kind = r->reloptkind, .workers = r->rel_parallel_workers, .pages = r->pages, .tuples = r->tuples, .visible = r->allvisfrac, .rows = r->rows, .parallel = r->consider_parallel}; }
typedef struct { void *paths; void *partial; } RelPaths;
BM25_LEAF(RelPaths, bm25_pg_rel_paths, (RelOptInfo *rel)) { RelOptInfo *r = rel; return (RelPaths) {.paths = r->pathlist, .partial = r->partial_pathlist}; }
typedef struct { void *baserels; void *joins; void *classes; void *targets; void *having; void *pathkeys; uint64 security; double limit; double fraction; } RootInfo;
BM25_LEAF(RootInfo, bm25_pg_root_info, (PlannerInfo *root)) { return (RootInfo) {.baserels = root->all_baserels, .joins = root->join_info_list, .classes = root->eq_classes, .targets = root->processed_tlist, .having = root->parse->havingQual, .pathkeys = root->query_pathkeys, .security = root->qual_security_level, .limit = root->limit_tuples, .fraction = root->tuple_fraction}; }
typedef struct { void *keys; void *expressions; void *rel; void *predicate; int64 nkeys; int64 columns; int64 height; uint64 oid; uint64 relid; uint64 am; uint64 pages; uint64 tablespace; double tuples; bool hypothetical; bool bitmap; bool pred_ok; } IdxInfo;
BM25_LEAF(IdxInfo, bm25_pg_idx_info, (IndexOptInfo *index)) { IndexOptInfo *ii = index; return (IdxInfo) {.keys = ii->indexkeys, .expressions = ii->indexprs, .rel = ii->rel, .predicate = ii->indpred, .nkeys = ii->nkeycolumns, .columns = ii->ncolumns, .height = ii->tree_height, .oid = ii->indexoid, .relid = ii->rel->relid, .am = ii->relam, .pages = ii->pages, .tablespace = ii->reltablespace, .tuples = ii->tuples, .hypothetical = ii->hypothetical, .bitmap = ii->amhasgetbitmap, .pred_ok = ii->predOK}; }
typedef struct { void *rel; void *restricts; int64 kind; int64 rtekind; int64 relkind; int64 max_set; uint64 oid; uint64 pages; double tuples; double rows; bool inherit; } RangeInfo;
BM25_LEAF(RangeInfo, bm25_pg_range_info, (PlannerInfo *root, uint64 rti)) {
	PlannerInfo *rt = root;
	Index x = (Index) rti;
	RelOptInfo *d = rt->simple_rel_array[x];
	RangeTblEntry *rte = planner_rt_fetch(x, rt);
	return (RangeInfo) {.rel = d, .restricts = d ? d->baserestrictinfo : NIL, .kind = d ? d->reloptkind : 0, .rtekind = rte->rtekind, .relkind = rte->relkind, .max_set = sift_limit(semi_set, SIFT_SEMI_MAX_SET), .oid = rte->relid, .pages = d ? d->pages : 0, .tuples = d ? d->tuples : 0, .rows = d ? d->rows : 0, .inherit = rte->inh};
}
typedef struct { void *min_left; void *left; void *min_right; void *right; int64 kind; } JoinInfo;
BM25_LEAF(JoinInfo, bm25_pg_join_info, (SpecialJoinInfo *join)) { return (JoinInfo) {.min_left = ((SpecialJoinInfo *) join)->min_lefthand, .left = ((SpecialJoinInfo *) join)->syn_lefthand, .min_right = ((SpecialJoinInfo *) join)->min_righthand, .right = ((SpecialJoinInfo *) join)->syn_righthand, .kind = ((SpecialJoinInfo *) join)->jointype}; }
typedef struct { void *members; void *families; bool has_const; bool broken; } ClassInfo;
BM25_LEAF(ClassInfo, bm25_pg_class_info, (EquivalenceClass *class)) { return (ClassInfo) {.members = class->ec_members, .families = class->ec_opfamilies, .has_const = class->ec_has_const, .broken = class->ec_broken}; }
typedef struct { void *expr; uint64 datatype; bool child; } MemberInfo;
BM25_LEAF(MemberInfo, bm25_pg_member_info, (EquivalenceMember *member)) { return (MemberInfo) {.expr = member->em_expr, .datatype = member->em_datatype, .child = member->em_is_child}; }
typedef struct { void *quals; int64 column; } IndexClauseInfo;
BM25_LEAF(IndexClauseInfo, bm25_pg_index_clause_info, (IndexClause *clause)) { return (IndexClauseInfo) {.quals = clause->indexquals, .column = clause->indexcol}; }
typedef struct { int64 key; uint64 relid; uint64 oid; uint64 family; } IndexKey;
BM25_LEAF(IndexKey, bm25_pg_index_key, (PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *index)) { return (IndexKey) {.key = ((IndexOptInfo *) index)->indexkeys[0], .relid = rel->relid, .oid = planner_rt_fetch(rel->relid, (PlannerInfo *) root)->relid, .family = ((IndexOptInfo *) index)->opfamily[0]}; }
typedef struct { void *array; uint64 operator; uint64 family; uint64 collation; uint64 datatype; uint64 value; bool valid; bool scalar_array; } QualInfo;
BM25_TRY(bm25_pg_qual_info, (IndexOptInfo *index, Expr *qual, QualInfo *result, SiftErrBuf *err)) {
	IndexOptInfo *ii = index;
	Expr *q = qual;
	bool is_op = IsA(q, OpExpr) && list_length(((OpExpr *) q)->args) == 2, is_sa = !is_op && IsA(q, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) q)->useOr;
	Node *arg = (is_op || is_sa) ? sift_strip_relabel(lsecond(is_op ? ((OpExpr *) q)->args : ((ScalarArrayOpExpr *) q)->args)) : NULL;
	ArrayType *arr = (is_sa && arg && IsA(arg, Const) && !((Const *) arg)->constisnull) ? DatumGetArrayTypeP(((Const *) arg)->constvalue) : NULL;
	*result = (arg && IsA(arg, Const) && !((Const *) arg)->constisnull) ? (QualInfo) {.array = arr, .operator = is_op ? ((OpExpr *) q)->opno : ((ScalarArrayOpExpr *) q)->opno, .family = ii->opfamily[0], .collation = ii->indexcollations[0], .datatype = is_sa ? ARR_ELEMTYPE(arr) : ((Const *) arg)->consttype, .value = (uint64) ((Const *) arg)->constvalue, .valid = true, .scalar_array = is_sa} : (QualInfo) {.valid = false};
} BM25_END
BM25_TRY(bm25_pg_compare_values, (FmgrInfo *func, uint64 collation, uint64 lhs, uint64 rhs, int64 *result, SiftErrBuf *err)) { *result = DatumGetInt32(FunctionCall2Coll((FmgrInfo *) func, (Oid) collation, (Datum) lhs, (Datum) rhs)); } BM25_END
typedef struct { int64 cache; double value; } Correlation;
BM25_TRY(bm25_pg_correlation, (HeapTuple tuple, Correlation *result, SiftErrBuf *err)) {
	*result = (Correlation) {0};
	if (tuple == NULL)
		result->cache = STATRELATTINH;
	else {
		AttStatsSlot s = {0};
		if (get_attstatsslot(&s, tuple, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
			result->value = s.numbers[0];
			free_attstatsslot(&s);
		}
	}
} BM25_END
BM25_TRY(bm25_pg_index_paths, (PlannerInfo *root, RelOptInfo *relation, List *indexes, void **result, SiftErrBuf *err)) {
	RelOptInfo *rel = relation;
	List *paths = rel->pathlist, *partial = rel->partial_pathlist, *idxlist = rel->indexlist, *jinfo = rel->joininfo, *volatile out = NIL;
	bool ej = rel->has_eclass_joins;
	uint64 saved = sift_plain_index_scans_off(rel);
	rel->pathlist = rel->partial_pathlist = rel->joininfo = NIL;
	rel->indexlist = indexes;
	rel->has_eclass_joins = false;
	PG_TRY(); {
		create_index_paths(root, rel);
		out = rel->pathlist;
	} PG_FINALLY(); {
		sift_plain_index_scans_restore(rel, saved);
		rel->pathlist = paths;
		rel->partial_pathlist = partial;
		rel->indexlist = idxlist;
		rel->joininfo = jinfo;
		rel->has_eclass_joins = ej;
	} PG_END_TRY();
	*result = out;
} BM25_END
typedef struct { double total; double pages; } IndexCost;
BM25_TRY(bm25_pg_index_cost, (PlannerInfo *root, IndexPath *path, IndexCost *result, SiftErrBuf *err)) {
	Cost st, tot;
	Selectivity sel;
	double cor, pg;
	((IndexPath *) path)->indexinfo->amcostestimate(root, path, 1.0, &st, &tot, &sel, &cor, &pg);
	*result = (IndexCost) {.total = tot, .pages = pg};
} BM25_END
BM25_TRY(bm25_pg_depend_on, (PlannerInfo *root, uint64 oid, SiftErrBuf *err)) { root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) oid); } BM25_END
BM25_LEAF(void *, bm25_pg_or_args, (Node *node)) { return is_orclause(node) ? ((BoolExpr *) node)->args : NIL; }
BM25_TRY(bm25_pg_score_refs, (Node *node, void *found, uint64 relid, void **result, SiftErrBuf *err)) {
	ScoreRefs refs = {(Index) relid, found};
	score_node_walker(node, &refs);
	*result = refs.found;
} BM25_END
BM25_TRY(bm25_pg_path_members, (PathKey *key, RelOptInfo *rel, void **result, SiftErrBuf *err)) {
	EquivalenceMemberIterator it;
	EquivalenceMember *em;
	List *m = NIL;
	setup_eclass_member_iterator(&it, key->pk_eclass, rel->relids);
	while ((em = eclass_member_iterator_next(&it)) != NULL)
		m = lappend(m, em);
	*result = m;
} BM25_END
BM25_LEAF(bool, bm25_pg_descending, (PathKey *key)) { return sift_pathkey_descending(key); }
typedef struct { void *count; void *offset; bool simple; } QueryLimit;
BM25_LEAF(QueryLimit, bm25_pg_query_limit, (PlannerInfo *root)) { Query *q = root->parse; return (QueryLimit) {.count = q->limitCount, .offset = q->limitOffset, .simple = q->limitCount != NULL && q->limitOption == LIMIT_OPTION_COUNT && !q->groupClause && !q->groupingSets && !q->distinctClause && !q->hasAggs && !q->hasWindowFuncs && !q->havingQual && !q->hasTargetSRFs}; }
typedef struct { uint64 operator; uint64 family; uint64 collation; bool nulls_first; } SortKey;
BM25_TRY(bm25_pg_sort_key, (PathKey *key, uint64 datatype, SortKey *result, SiftErrBuf *err)) { *result = (SortKey) {.operator = sift_pathkey_sortop((PathKey *) key, (Oid) datatype), .family = key->pk_opfamily, .collation = key->pk_eclass->ec_collation, .nulls_first = key->pk_nulls_first}; } BM25_END
BM25_TRY(bm25_pg_add_param, (PlannedStmt *stmt, uint64 datatype, int64 *result, SiftErrBuf *err)) {
	PlannedStmt *s = stmt;
	s->paramExecTypes = lappend_oid(s->paramExecTypes, (Oid) datatype);
	*result = list_length(s->paramExecTypes);
} BM25_END
BM25_LEAF(int64, bm25_pg_limit_hint, (void)) { return sift_limit_or(cscan_limit_hint, 1048576); }
BM25_TRY(bm25_pg_array_expr, (List *elements, uint64 collation, void **result, SiftErrBuf *err)) {
	ArrayExpr *ae = makeNode(ArrayExpr);
	*ae = (ArrayExpr) {.xpr = {.type = T_ArrayExpr}, .array_typeid = TEXTARRAYOID, .array_collid = (Oid) collation, .element_typeid = TEXTOID, .elements = elements, .location = -1};
	*result = ae;
} BM25_END
typedef struct { double per_tuple; double tuples; double rows; double selectivity; } ClauseCost;
BM25_TRY(bm25_pg_clause_cost, (PlannerInfo *root, RelOptInfo *relation, List *clauses, ClauseCost *result, SiftErrBuf *err)) {
	QualCost q;
	RelOptInfo *rel = relation;
	cost_qual_eval(&q, clauses, root);
	*result = (ClauseCost) {.per_tuple = q.per_tuple, .tuples = rel->tuples, .rows = rel->rows, .selectivity = clauselist_selectivity(root, clauses, rel->relid, JOIN_INNER, NULL)};
} BM25_END
BM25_LEAF(int64, bm25_pg_any_rows, (void)) { return sift_limit_or(any_list_rows, 100000); }
BM25_TRY(bm25_pg_custom_path, (RelOptInfo *rel, List *private_data, uint64 flags, bool count, void **result, SiftErrBuf *err)) {
	CustomPath *cp = makeNode(CustomPath);
		*cp = (CustomPath) {.path = {.type = T_CustomPath, .pathtype = T_CustomScan, .parent = rel, .pathtarget = rel->reltarget}, .flags = (uint32) flags, .methods = count ? &sift_count_path_methods : &sift_scan_path_methods, .custom_private = private_data};
		*result = cp;
} BM25_END
BM25_LEAF(void, bm25_pg_set_path_cost, (CustomPath *path, List *keys, List *children, int64 workers, double rows, double startup, double total, bool safe, bool aware)) {
	CustomPath *cp = path;
			cp->path.pathkeys = keys;
			cp->custom_paths = children;
		cp->path.rows = rows;
		cp->path.startup_cost = startup;
		cp->path.total_cost = total;
		cp->path.parallel_safe = safe;
		cp->path.parallel_aware = aware;
		cp->path.parallel_workers = (int) workers;
}
BM25_LEAF(void, bm25_pg_set_private_cost, (CustomPath *path, List *private_data, int64 workers, double rows, double startup, double total, bool safe, bool aware)) {
	CustomPath *cp = path;
			cp->custom_private = private_data;
		cp->path.rows = rows;
		cp->path.startup_cost = startup;
		cp->path.total_cost = total;
		cp->path.parallel_safe = safe;
		cp->path.parallel_aware = aware;
		cp->path.parallel_workers = (int) workers;
}
BM25_LEAF(uint64, bm25_pg_relation_oid, (PlannerInfo *root, RelOptInfo *rel)) { return planner_rt_fetch(rel->relid, (PlannerInfo *) root)->relid; }
BM25_TRY(bm25_pg_attach_child, (CustomPath *path, void *child, void *first, void *second, double startup, double total, SiftErrBuf *err)) {
	((CustomPath *) path)->custom_paths = list_make1(child);
	((Const *) first)->constvalue = Float8GetDatum(startup);
	((Const *) second)->constvalue = Float8GetDatum(total);
} BM25_END
typedef struct { double startup; double total; double selectivity; double pages; } GenericCost;
BM25_TRY(bm25_pg_generic_cost, (PlannerInfo *root, IndexPath *path, double loops, GenericCost *result, SiftErrBuf *err)) {
	GenericCosts gc = {0};
	genericcostestimate(root, path, loops, &gc);
	*result = (GenericCost) {.startup = gc.indexStartupCost, .total = gc.indexTotalCost, .selectivity = gc.indexSelectivity, .pages = gc.numIndexPages};
} BM25_END
typedef struct { uint64 pages; uint64 oid; uint64 tablespace; uint64 index_pages; double rows; double tuples; double total_pages; } TableStats;
BM25_LEAF(TableStats, bm25_pg_table_stats, (PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *index)) { return (TableStats) {.pages = rel->pages, .oid = planner_rt_fetch(rel->relid, (PlannerInfo *) root)->relid, .tablespace = rel->reltablespace, .index_pages = ((IndexOptInfo *) index)->pages, .rows = rel->rows, .tuples = rel->tuples, .total_pages = root->total_table_pages}; }
BM25_TRY(bm25_pg_add_agg, (PlannerInfo *root, RelOptInfo *rel, CustomPath *path, PathTarget *target, double estimate, SiftErrBuf *err)) {
	AggClauseCosts fc = {0};
	double rows = estimate;
	((CustomPath *) path)->path.pathtarget = target;
	get_agg_clause_costs(root, AGGSPLIT_FINAL_DESERIAL, &fc);
	add_path(rel, (Path *) create_agg_path(root, rel, (Path *) create_gather_path(root, rel, &path->path, target, NULL, &rows), rel->reltarget, AGG_PLAIN, AGGSPLIT_FINAL_DESERIAL, NIL, NIL, &fc, 1));
} BM25_END
BM25_TRY(bm25_pg_custom_scan, (PlannerInfo *root, List *targets, List *scan_targets, List *private_data, List *exprs, List *plans, uint64 rti, uint64 oid, uint64 flags, bool count, void **result, SiftErrBuf *err)) {
	CustomScan *cs = makeNode(CustomScan);
	*cs = (CustomScan) {.scan = {.plan = {.type = T_CustomScan, .targetlist = targets}, .scanrelid = (Index) rti}, .flags = (uint32) flags, .custom_scan_tlist = scan_targets, .custom_private = private_data, .custom_exprs = exprs, .methods = count ? &sift_count_plan_methods : &sift_scan_plan_methods, .custom_plans = (!count && plans != NIL) ? list_make1(outerPlan(linitial(plans))) : NIL};
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) oid);
	*result = cs;
} BM25_END
typedef struct { void *exprs; uint64 relid; } RelTarget;
BM25_LEAF(RelTarget, bm25_pg_rel_target, (RelOptInfo *rel)) { return (RelTarget) {.exprs = rel->reltarget->exprs, .relid = rel->relid}; }
BM25_TRY(bm25_pg_replace_paths, (RelOptInfo *relation, void *best, void *keyed, void *partial, SiftErrBuf *err)) {
	RelOptInfo *rel = relation;
	rel->pathlist = keyed ? list_make2(best, keyed) : list_make1(best);
	rel->partial_pathlist = partial ? list_make1(partial) : NIL;
} BM25_END
BM25_LEAF(void, bm25_pg_set_paths, (RelOptInfo *rel, List *paths)) { rel->pathlist = paths; }
BM25_TRY(bm25_pg_move_bitmap_qual, (BitmapHeapScan *scan, Expr *qual, SiftErrBuf *err)) {
	BitmapHeapScan *s = scan;
	s->scan.plan.qual = list_delete_ptr(s->scan.plan.qual, qual);
	s->bitmapqualorig = lappend(s->bitmapqualorig, qual);
} BM25_END
BM25_LEAF(void *, bm25_pg_modify_targets, (ModifyTable *plan)) { return ((ModifyTable *) plan)->plan.lefttree->targetlist; }
BM25_TRY(bm25_pg_mutate_returning, (ModifyTable *plan, void *expr, void **result, SiftErrBuf *err)) { void *rs[2] = {plan, NIL}; *result = expression_tree_mutator(expr, returning_mut_cb, rs); } BM25_END
BM25_LEAF(void, bm25_pg_set_returning, (ModifyTable *plan, List *lists)) { ((ModifyTable *) plan)->returningLists = lists; }
typedef struct { void *tree; void *subplans; bool installed; } Statement;
BM25_TRY(bm25_pg_statement, (PlannedStmt *stmt, Statement *result, SiftErrBuf *err)) { *result = (Statement) {.tree = stmt->planTree, .subplans = stmt->subplans, .installed = sift_db_has_extension()}; } BM25_END
typedef struct { void *left; void *right; } Children;
BM25_LEAF(Children, bm25_pg_children, (Plan *plan)) { return (Children) {.left = ((Plan *) plan)->lefttree, .right = ((Plan *) plan)->righttree}; }
typedef struct { void *relids; void *outer_lateral; void *inner_lateral; void *outer_path; void *inner_path; int64 kind; } JoinPaths;
BM25_LEAF(JoinPaths, bm25_pg_join_paths, (RelOptInfo *join, RelOptInfo *outer, RelOptInfo *inner)) { return (JoinPaths) {.relids = ((RelOptInfo *) join)->relids, .outer_lateral = outer->lateral_relids, .inner_lateral = inner->lateral_relids, .outer_path = outer->cheapest_total_path, .inner_path = inner->cheapest_total_path, .kind = inner->reloptkind}; }
typedef struct { void *returning; void *relids; int64 rtekind; int64 relkind; int64 kind; int64 command; uint64 sample; uint64 oid; uint64 lateral; bool inherit; bool dummy; bool has_returning; bool rowmarks; } RelQuery;
BM25_LEAF(RelQuery, bm25_pg_rel_query, (PlannerInfo *root, RelOptInfo *relation, RangeTblEntry *entry)) {
	PlannerInfo *rt = root;
	RelOptInfo *rel = relation;
	RangeTblEntry *rte = entry;
	return (RelQuery) {.returning = rt->parse->returningList, .relids = rel->relids, .rtekind = rte->rtekind, .relkind = rte->relkind, .kind = rel->reloptkind, .command = rt->parse->commandType, .sample = rte->tablesample != NULL ? 1 : 0, .oid = rte->relid, .lateral = rte->lateral ? 1 : 0, .inherit = rte->inh, .dummy = IS_DUMMY_REL(rel), .has_returning = rt->parse->returningList != NIL, .rowmarks = rt->rowMarks != NIL};
}
typedef struct { void *context; void *baserels; int64 size; } RootRels;
BM25_LEAF(RootRels, bm25_pg_root_rels, (PlannerInfo *root)) { return (RootRels) {.context = root->planner_cxt, .baserels = root->all_baserels, .size = root->simple_rel_array_size}; }
typedef struct { void *rel; void *paths; void *cheapest; int64 kind; } SimpleRel;
BM25_LEAF(SimpleRel, bm25_pg_simple_rel, (PlannerInfo *root, int64 pos)) { RelOptInfo *r = root->simple_rel_array[pos]; return (SimpleRel) {.rel = r, .paths = r ? r->pathlist : NIL, .cheapest = r ? r->cheapest_total_path : NULL, .kind = r ? r->reloptkind : -1}; }
BM25_TRY(bm25_pg_semi_paths, (PlannerInfo *root, RelOptInfo *join, RelOptInfo *outer, RelOptInfo *inner, JoinPathExtraData *extra, int64 kind, SiftErrBuf *err)) { sift_agg_union_semi_probe_paths(root, join, outer, inner, (JoinType) kind, extra); } BM25_END
typedef struct { void *group; void *targets; void *exprs; void *relids; uint64 oid; bool eligible; } AggQuery;
BM25_LEAF(AggQuery, bm25_pg_agg_query, (PlannerInfo *root, RelOptInfo *input, RelOptInfo *output)) {
	PlannerInfo *rt = root;
	Query *p = rt->parse;
	RelOptInfo *in = input, *out = output;
	RangeTblEntry *rte = in->reloptkind == RELOPT_BASEREL ? planner_rt_fetch(in->relid, rt) : NULL;
	bool ok = p->hasAggs && p->groupingSets == NIL && !p->hasWindowFuncs && !p->hasTargetSRFs && p->havingQual == NULL && p->commandType == CMD_SELECT && rt->rowMarks == NIL && in->reloptkind == RELOPT_BASEREL && !(p->groupClause != NIL && p->distinctClause != NIL) && rte != NULL && rte->rtekind == RTE_RELATION && (rte->relkind == RELKIND_RELATION || rte->relkind == RELKIND_MATVIEW) && !rte->tablesample && !rte->inh;
	return (AggQuery) {.group = p->groupClause, .targets = p->targetList, .exprs = out->reltarget->exprs, .relids = in->relids, .oid = rte ? rte->relid : InvalidOid, .eligible = ok};
}
typedef struct { int64 kind; bool inherit; } Inherited;
BM25_LEAF(Inherited, bm25_pg_inherited, (PlannerInfo *root, RelOptInfo *rel)) { return (Inherited) {.kind = rel->reloptkind, .inherit = rel->reloptkind == RELOPT_BASEREL && planner_rt_fetch(rel->relid, (PlannerInfo *) root)->inh}; }
typedef struct { void *rtable; void *ctes; void *actions; void *targets; void *returning; int64 command; bool rowmarks; } QueryInfo;
BM25_LEAF(QueryInfo, bm25_pg_query_info, (Query *query)) { Query *q = query; return (QueryInfo) {.rtable = q->rtable, .ctes = q->cteList, .actions = q->mergeActionList, .targets = q->targetList, .returning = q->returningList, .command = q->commandType, .rowmarks = q->rowMarks != NIL}; }
typedef struct { bool found; void *query; } ScoreSubquery;
BM25_TRY(bm25_pg_score_subquery, (RangeTblEntry *entry, ScoreSubquery *result, SiftErrBuf *err)) {
	RangeTblEntry *rte = entry;
	result->found = rte->rtekind == RTE_SUBQUERY && rte->subquery->limitOffset == NULL && rte->subquery->limitCount == NULL && score_func_walker((Node *) rte->subquery, NULL);
	result->query = result->found ? rte->subquery : NULL;
} BM25_END
BM25_LEAF(void, bm25_pg_set_offset, (Query *query, void *offset)) { query->limitOffset = offset; }
BM25_TRY(bm25_pg_materialize_score, (CommonTableExpr *cte, SiftErrBuf *err)) {
	if (cte->ctematerialized == CTEMaterializeDefault && score_func_walker(cte->ctequery, NULL))
		cte->ctematerialized = CTEMaterializeAlways;
} BM25_END
BM25_TRY(bm25_pg_find_scores, (Node *node, void **result, SiftErrBuf *err)) {
	List *found = NIL;
	score_func_walker(node, &found);
	*result = found;
} BM25_END
BM25_LEAF(void, bm25_pg_set_targets, (Query *query, List *targets)) { query->targetList = targets; }
BM25_LEAF(void *, bm25_pg_cte_query, (CommonTableExpr *cte)) { return IsA(cte->ctequery, Query) ? cte->ctequery : NULL; }
typedef struct { void *target; void *exprs; bool shared; } InspectTarget;
BM25_TRY(bm25_pg_inspect_target, (Path *path, bool copy, InspectTarget *result, SiftErrBuf *err)) {
	Path *p = path;
	if (copy)
		p->pathtarget = copy_pathtarget(p->pathtarget);
	*result = (InspectTarget) {.target = p->pathtarget, .exprs = p->pathtarget->exprs, .shared = p->pathtarget == p->parent->reltarget};
} BM25_END
typedef struct { uint64 result; uint64 oid; bool columnar; bool heap; } VerifyArgs;
BM25_TRY(bm25_pg_verify_args, (FunctionCallInfo fcinfo, VerifyArgs *result, SiftErrBuf *err)) {
	Oid oid = PG_GETARG_OID(0);
	bool is_col = sift_col_is_index_oid(oid);
	*result = (VerifyArgs) {.result = is_col ? (uint64) sift_col_verify(fcinfo) : 0, .oid = oid, .columnar = is_col, .heap = PG_GETARG_BOOL(1)};
} BM25_END
typedef struct { uint64 docs; uint64 length; } Corpus;
BM25_LEAF(Corpus, bm25_pg_corpus, (SiftDirSnapshot *snap)) { return (Corpus) {.docs = ((const SiftDirSnapshot *) snap)->meta.ndocs, .length = ((const SiftDirSnapshot *) snap)->meta.sum_dl}; }
BM25_LEAF(uint64, bm25_pg_first_arg, (FunctionCallInfo fcinfo)) { return fcinfo->args[0].value; }
typedef struct { uint64 minor; uint64 high_water; uint64 docs; uint64 length; } Metadata;
BM25_LEAF(Metadata, bm25_pg_metadata, (SiftDirSnapshot *snap)) { return (Metadata) {.minor = ((const SiftDirSnapshot *) snap)->meta.format_minor, .high_water = ((const SiftDirSnapshot *) snap)->meta.high_water, .docs = ((const SiftDirSnapshot *) snap)->meta.ndocs, .length = ((const SiftDirSnapshot *) snap)->meta.sum_dl}; }
BM25_TRY(bm25_pg_verify, (void *check, Relation index, MemoryContext context, bool heap, SiftErrBuf *err)) {
	Bm25VerifyWrap *bv = palloc0(sizeof(*bv));
	*bv = (Bm25VerifyWrap) {.index = index, .rs_vctx = context};
	sift_f1_verify_run(check, index, heap, &bm25_vops, bv, &bv->snap, &bv->seg, &bv->cxt, &bv->snapshot, &bv->errctx);
} BM25_END
BM25_TRY(bm25_pg_heap_check, (Relation index, void *heap, IndexInfo *info, void *snapshot, void *row_context, void *state, MemoryContext context, SiftErrBuf *err)) {
	SiftDocKeys keys;
	void *st[3] = {&keys, row_context, state};
	IndexInfo *ii = info;
	sift_bm25_doc_keys(index, &keys, context);
	ii->ii_Concurrent = true;
	table_index_build_scan(heap, index, ii, true, false, bm25_heap_check_tramp_rs, st, table_beginscan_strat(heap, snapshot, 0, NULL, true, false));
} BM25_END
BM25_TRY(bm25_pg_check_options, (Relation index, void *snapshot, void *config, uint64 layout, SiftErrBuf *err)) {
	const SiftOptions *opts = sift_index_options(index);
	const SiftDirSnapshot *snap = snapshot;
	const char *ts = config;
	if (snap->meta.k1 != (float4) opts->k1 || snap->meta.b != (float4) opts->b || sift_dir_layout_differs(snap, (uint32) layout))
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\" was built with other options", RelationGetRelationName(index)), snap->meta.analyzer_config[0] || ts[0] ? errdetail("The index was built with text search configuration \"%s\", the stemmer option names \"%s\".", snap->meta.analyzer_config[0] ? snap->meta.analyzer_config : "(none)", ts[0] ? ts : "(none)") : 0, errhint("REINDEX the index after changing k1, b or analyzer options.")));
} BM25_END
typedef struct { int64 code; int64 timestamp; int64 retry; uint64 failures; void *message; } WorkerHistory;
BM25_LEAF(WorkerHistory, bm25_pg_worker_history, (void *snapshot, bool success)) {
	const SiftDirSnapshot *s = snapshot;
	if (success)
		return (WorkerHistory) {.code = s->meta.maint_ok_at, .timestamp = s->meta.maint_ok_ms, .retry = s->meta.maint_ok_job, .failures = s->meta.failures_total};
	else {
		static char msg[SIFT_MAINT_ERRMSG_LEN];
		uint32 fails = s->meta.flags & SIFT_META_FAILURES_MASK;
		memcpy(msg, s->meta.maint_errmsg, sizeof(msg));
		msg[sizeof(msg) - 1] = '\0';
		return (WorkerHistory) {.message = msg, .code = s->meta.maint_errcode, .timestamp = s->meta.maint_failed_at, .retry = fails ? s->meta.maint_requested_at + backoff_ms(&s->meta) * INT64CONST(1000) : 0, .failures = fails};
	}
}
#ifdef SIFT_TESTING
BM25_TRY(bm25_pg_test_index, (FunctionCallInfo fcinfo, bool exclusive, void **result, SiftErrBuf *err)) { *result = sift_test_open_index_am(PG_GETARG_OID(0), exclusive ? RowExclusiveLock : AccessShareLock, "sift"); } BM25_END
typedef struct { void *data; uint64 len; } BlobArg;
BM25_TRY(bm25_pg_blob_arg, (FunctionCallInfo fcinfo, BlobArg *result, SiftErrBuf *err)) {
	struct varlena *v = PG_GETARG_BYTEA_PP(0);
	*result = (BlobArg) {.data = VARDATA_ANY(v), .len = VARSIZE_ANY_EXHDR(v)};
} BM25_END
typedef struct { void *data; uint64 len; } TextArg;
BM25_TRY(bm25_pg_text_arg, (FunctionCallInfo fcinfo, TextArg *result, SiftErrBuf *err)) {
	struct varlena *v = PG_GETARG_TEXT_PP(1);
	*result = (TextArg) {.data = VARDATA_ANY(v), .len = VARSIZE_ANY_EXHDR(v)};
} BM25_END
typedef struct { int64 count; uint64 value; } PositionArgs;
BM25_LEAF(PositionArgs, bm25_pg_position_args, (FunctionCallInfo fcinfo)) { return (PositionArgs) {.count = PG_GETARG_INT32(1), .value = (uint64) PG_GETARG_INT64(0)}; }
BM25_TRY(bm25_pg_bytea, (void *data, uint64 len, uint64 *result, SiftErrBuf *err)) { *result = (uint64) PointerGetDatum(mk_bytea(data, (Size) len)); } BM25_END
typedef struct { void *data; int64 a; int64 b; int64 c; int64 d; uint64 len; } WalkArgs;
BM25_TRY(bm25_pg_walk_args, (FunctionCallInfo fcinfo, WalkArgs *result, SiftErrBuf *err)) {
	bytea *b = PG_GETARG_BYTEA_PP(0);
	*result = (WalkArgs) {.data = VARDATA_ANY(b), .a = PG_GETARG_INT32(1), .b = PG_GETARG_INT32(2), .c = PG_GETARG_INT32(3), .d = PG_GETARG_INT32(4), .len = VARSIZE_ANY_EXHDR(b)};
} BM25_END
typedef struct { void *query; void *array; int64 limit; uint64 oid; uint64 len; uint64 flags; } BridgeArgs;
BM25_TRY(bm25_pg_bridge_args, (FunctionCallInfo fcinfo, BridgeArgs *result, SiftErrBuf *err)) {
	text *q = PG_GETARG_TEXT_PP(1);
	*result = (BridgeArgs) {.query = VARDATA_ANY(q), .array = PG_GETARG_ARRAYTYPE_P(2), .limit = PG_GETARG_INT64(3), .oid = PG_GETARG_OID(0), .len = VARSIZE_ANY_EXHDR(q), .flags = (uint64) PG_GETARG_INT32(4)};
} BM25_END
BM25_LEAF(void, bm25_pg_read_stats, (uint64 *output, bool reset)) {
	uint64 *o = output;
	const uint64 mid[] = {sift_facet_f2_hits, sift_facet_f2_fallbacks, 0, 0, sift_docdir_stats.loads, sift_docdir_stats.hits, sift_docdir_stats.bytes_read, sift_semi_cache_hits, 0, 0, sift_segcache_stats.evicted, sift_segcache_stats.refused};
	memcpy(o, &sift_facet_stats, sizeof(sift_facet_stats));
	memcpy(o + 23, mid, sizeof(mid));
	memcpy(o + 35, &sift_preagg_read_stats, sizeof(sift_preagg_read_stats));
	if (reset) {
		sift_semi_cache_hits = sift_facet_f2_hits = sift_facet_f2_fallbacks = 0;
		memset(&sift_facet_stats, 0, sizeof(sift_facet_stats));
		memset(&sift_docdir_stats, 0, sizeof(sift_docdir_stats));
		memset(&sift_segcache_stats, 0, sizeof(sift_segcache_stats));
		memset(&sift_preagg_read_stats, 0, sizeof(sift_preagg_read_stats));
	}
}
BM25_LEAF(void, bm25_pg_build_peak, (void *shared, uint64 bytes, uint64 peak, int64 part)) {
	SiftBuildShared *sh = shared;
	if (sh == NULL)
		sift_test_build_peak = Max(sift_test_build_peak, (int) peak);
	else {
		Size *parts = (Size *) ((char *) sh + sh->part_live_offset), local = (Size) bytes;
		SpinLockAcquire(&sh->mutex);
		sh->parts_live = sh->parts_live - parts[part] + local;
		parts[part] = local;
		local = sh->parts_live + sift_spool_arena_used(sift_build_spool_arena(sh)) + sh->spool_offset + sift_spool_arena_size(0) + (sh->nparticipants - 1) * (sizeof(SiftBuildPart) + RANGE_QUEUE_BYTES);
		sh->peak_kb = Max(sh->peak_kb, (int) Min((local + 1023) / 1024, INT_MAX));
		sift_test_build_peak = Max(sift_test_build_peak, sh->peak_kb);
		SpinLockRelease(&sh->mutex);
	}
}
typedef struct { int64 fail; bool participant; } TestMerge;
BM25_LEAF(TestMerge, bm25_pg_test_merge, (void)) { return (TestMerge) {.fail = sift_test_fail_merge, .participant = sift_test_merge_participant()}; }
BM25_LEAF(void, bm25_pg_watch_merge, (MemoryContext context)) {
	sift_test_merge_term = bm25_test_merge_term_cb;
	mem_watch_cb = (MemoryContextCallback) {.func = mem_watch_gone, .arg = context};
	MemoryContextRegisterResetCallback(context, &mem_watch_cb);
}
BM25_TRY(bm25_pg_cancel_merge, (SiftErrBuf *err)) { ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to sift.test_fail_merge"))); } BM25_END
#endif
BM25_LEAF(void *, bm25_pg_analyzer, (void *doc)) { return ((DocText *) doc)->an; }
typedef struct { uint64 space; double k1; double b; bool quick; } SortStats;
BM25_LEAF(SortStats, bm25_pg_sort_stats, (Relation index, Tuplesortstate *sort)) {
	const SiftOptions *opts = sift_index_options(index);
	TuplesortInstrumentation tst;
	tuplesort_get_stats(sort, &tst);
	return (SortStats) {.space = (uint64) tst.spaceUsed, .k1 = (double) (float4) opts->k1, .b = (double) (float4) opts->b, .quick = tst.sortMethod == SORT_TYPE_QUICKSORT};
}

BM25_TRY(bm25_pg_row, (FunctionCallInfo fcinfo, const uint8 *kd, const uint64 *rw, const bool *nl, int count, uint64 *result, SiftErrBuf *err)) {
 Datum v[20];
 for (int i = 0; i < count; i++)
  v[i] = nl[i] ? 0 : kd[i] == 0 ? Int64GetDatum((int64) rw[i]) : kd[i] == 1 ? Int32GetDatum((int32) rw[i]) : kd[i] == 2 ? BoolGetDatum(rw[i] != 0) : kd[i] == 3 ? Float8GetDatum(*(const double *) &rw[i]) : kd[i] == 4 ? CStringGetTextDatum((const char *) (uintptr_t) rw[i]) : kd[i] == 5 ? TimestampTzGetDatum((TimestampTz) rw[i]) : kd[i] == 6 ? (Datum) rw[i] : sift_f4_datum(*(const float4 *) &rw[i]);
 if (result)
  *result = (uint64) sift_result_row(fcinfo, v, (bool *) nl);
 else {
  ReturnSetInfo *rs = (ReturnSetInfo *) fcinfo->resultinfo;
  tuplestore_putvalues(rs->setResult, rs->setDesc, v, (bool *) nl);
 }
} BM25_END
static void stage_flush_all(void) { bm25_flush_stages(); }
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
		bm25_stage_subxact(ev == SUBXACT_EVENT_COMMIT_SUB, ev == SUBXACT_EVENT_ABORT_SUB, mine, parent);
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
	ErrorData *rethrow = NULL;
	int32 result = bm25_run_step(i, prop, fn, arg, &rethrow);
	if (rethrow)
		sift_subxact_rethrow(rethrow);
	return (SiftStepResult) result;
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
	bm25_rel_paths(r, rel, rti, rte);
}
static void sift_set_join_pathlist_cb(PlannerInfo *r, RelOptInfo *jr, RelOptInfo *o, RelOptInfo *i, JoinType jt, JoinPathExtraData *ex) {
	if (prev_join_hook)
		prev_join_hook(r, jr, o, i, jt, ex);
	bm25_join_paths(r, jr, o, i, jt, ex);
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
