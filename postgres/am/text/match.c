/* check-memory: allow-allocs arrays follow query key count (<= INDEX_MAX_KEYS) */
#include "postgres/requests.h"
#include <math.h>
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "funcapi.h"
#include "nodes/nodeFuncs.h"
#include "nodes/supportnodes.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"
#include "tsearch/ts_public.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"
#include "agg/ffi.h"
#include "bm25/ffi.h"
#include "core/pg.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "col/ffi.h"
#include "postgres/callbacks/am.h"
extern const struct {
	SiftStatus (*sift_rs_bm25a_cscan_begin)(CustomScanState *, EState *, int, void **, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_cscan_exec)(CustomScanState *, void *, TupleTableSlot **, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_cscan_end)(CustomScanState *, void *, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_cscan_rescan)(CustomScanState *, void *, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_cscan_explain)(CustomScanState *, void *, List *, ExplainState *, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_cscan_dsm)(int, CustomScanState *, void *, void *, void *, Size *, SiftErrBuf *);
} sift_fn_tbl_17_custom_scan;
#define sift_rs_bm25a_cscan_begin (sift_fn_tbl_17_custom_scan.sift_rs_bm25a_cscan_begin)
#define sift_rs_bm25a_cscan_exec (sift_fn_tbl_17_custom_scan.sift_rs_bm25a_cscan_exec)
#define sift_rs_bm25a_cscan_end (sift_fn_tbl_17_custom_scan.sift_rs_bm25a_cscan_end)
#define sift_rs_bm25a_cscan_rescan (sift_fn_tbl_17_custom_scan.sift_rs_bm25a_cscan_rescan)
#define sift_rs_bm25a_cscan_explain (sift_fn_tbl_17_custom_scan.sift_rs_bm25a_cscan_explain)
#define sift_rs_bm25a_cscan_dsm (sift_fn_tbl_17_custom_scan.sift_rs_bm25a_cscan_dsm)
extern const struct {
	SiftStatus (*sift_rs_bm25a_match)(FunctionCallInfo, bool, bool *, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_match_any)(FunctionCallInfo, bool *, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_key_equal)(FunctionCallInfo, bool *, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_score_only)(FunctionCallInfo, bool, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_match_support)(Node *, Node **, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_matchsel)(FunctionCallInfo, double *, SiftErrBuf *);
	SiftStatus (*sift_rs_bm25a_build_info)(FunctionCallInfo, SiftErrBuf *);
} sift_fn_tbl_9_funcs;
#define sift_rs_bm25a_match (sift_fn_tbl_9_funcs.sift_rs_bm25a_match)
#define sift_rs_bm25a_match_any (sift_fn_tbl_9_funcs.sift_rs_bm25a_match_any)
#define sift_rs_bm25a_key_equal (sift_fn_tbl_9_funcs.sift_rs_bm25a_key_equal)
#define sift_rs_bm25a_score_only (sift_fn_tbl_9_funcs.sift_rs_bm25a_score_only)
#define sift_rs_bm25a_match_support (sift_fn_tbl_9_funcs.sift_rs_bm25a_match_support)
#define sift_rs_bm25a_matchsel (sift_fn_tbl_9_funcs.sift_rs_bm25a_matchsel)
#define sift_rs_bm25a_build_info (sift_fn_tbl_9_funcs.sift_rs_bm25a_build_info)
#define RS_SQL_TEXT(fn, rs) Datum fn(PG_FUNCTION_ARGS) { text *_o = NULL; bool _n = false; SIFT_RS_CALL(NULL, rs(fcinfo, &_o, &_n, &_sift_eb)); if (_n) PG_RETURN_NULL(); PG_RETURN_TEXT_P(_o); }
#define RS_SQL_BOOL(fn, call) Datum fn(PG_FUNCTION_ARGS) { bool _h = false; SIFT_RS_CALL(NULL, call); PG_RETURN_BOOL(_h); }
#define RS_SQL_VOID(fn, call) Datum fn(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, call); return (Datum) 0; }
#define RS_SQL_F4(fn, call) Datum fn(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, call); PG_RETURN_FLOAT4(0.0f); }
#define sift_rs_bm25a_fb_begin ((SiftStatus (*)(CustomScanState *, EState *, int, void **, SiftErrBuf *)) sift_vtbl_bm25_host_pg[27])
#define sift_rs_bm25a_fb_exec ((SiftStatus (*)(CustomScanState *, void *, TupleTableSlot **, SiftErrBuf *)) sift_vtbl_bm25_host_pg[29])
#define sift_rs_bm25a_fb_end ((SiftStatus (*)(void *, SiftErrBuf *)) sift_vtbl_bm25_host_pg[28])
#define sift_rs_bm25a_fb_rescan ((SiftStatus (*)(CustomScanState *, void *, SiftErrBuf *)) sift_vtbl_bm25_host_pg[31])
#define sift_rs_bm25a_fb_plan ((SiftStatus (*)(PlannerInfo *, RelOptInfo *, CustomPath *, List *, List *, Index, Plan **, SiftErrBuf *)) sift_vtbl_bm25_host_pg[30])
#define sift_rs_bm25a_parse_query ((SiftStatus (*)(FunctionCallInfo, text **, bool *, SiftErrBuf *)) sift_vtbl_bm25_host_pg[34])
#define sift_rs_bm25a_field_query ((SiftStatus (*)(FunctionCallInfo, text **, bool *, SiftErrBuf *)) sift_vtbl_bm25_host_pg[32])
#define sift_rs_bm25a_highlight ((SiftStatus (*)(FunctionCallInfo, text **, bool *, SiftErrBuf *)) sift_vtbl_bm25_host_pg[33])
#define sift_rs_bm25a_facet_counts ((SiftStatus (*)(FunctionCallInfo, SiftErrBuf *)) sift_vtbl_bm25_host_pg[26])
#define sift_rs_bm25a_test_syn_lookup ((bool (*)(const char *, const char *, int, const char **, int *)) sift_vtbl_bm25_host_pg[35])
static void csc_begin(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_begin(n, e, f, &((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static TupleTableSlot *csc_exec(CustomScanState *n) {
	TupleTableSlot *s = NULL;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_exec(n, ((Bm25aWrapState *) n)->rs, &s, &_sift_eb));
	return s;
}
static void csc_end(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_end(n, ((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static void csc_rescan(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_rescan(n, ((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static void csc_explain(CustomScanState *n, List *a, ExplainState *e) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_explain(n, ((Bm25aWrapState *) n)->rs, a, e, &_sift_eb)); }
static Size csc_est_dsm(CustomScanState *n, ParallelContext *p) {
	Size sz = 0;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(0, n, ((Bm25aWrapState *) n)->rs, p, NULL, &sz, &_sift_eb));
	return sz;
}
static void csc_init_dsm(CustomScanState *n, ParallelContext *p, void *c) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(1, n, ((Bm25aWrapState *) n)->rs, p, c, NULL, &_sift_eb)); }
static void csc_reinit_dsm(CustomScanState *n, ParallelContext *p, void *c) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(2, n, ((Bm25aWrapState *) n)->rs, p, c, NULL, &_sift_eb)); }
static void csc_init_wkr(CustomScanState *n, shm_toc *t, void *c) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(3, n, ((Bm25aWrapState *) n)->rs, t, c, NULL, &_sift_eb)); }
static const CustomExecMethods bm25a_cscan_methods = {"Sift BM25 Search", csc_begin, csc_exec, csc_end, csc_rescan, NULL, NULL, csc_est_dsm, csc_init_dsm, csc_reinit_dsm, csc_init_wkr, NULL, csc_explain};
Node *sift_create_scan_state(CustomScan *cscan) { return sift_cscan_create_state(sizeof(Bm25aWrapState), &bm25a_cscan_methods, cscan, NULL); }

static void fb_begin_cb(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_begin(n, e, f, &((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static TupleTableSlot *fb_exec_cb(CustomScanState *n) {
	TupleTableSlot *s = NULL;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_exec(n, ((Bm25aWrapState *) n)->rs, &s, &_sift_eb));
	return s;
}
static void fb_end_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_end(((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static void fb_rescan_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_rescan(n, ((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static const CustomExecMethods bm25a_fb_methods = {"Sift BM25 Score Scan", fb_begin_cb, fb_exec_cb, fb_end_cb, fb_rescan_cb};
static Node *fb_create_state(CustomScan *cscan) { return sift_cscan_create_state(sizeof(Bm25aWrapState), &bm25a_fb_methods, cscan, NULL); }
static Plan *fb_plan_cb(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp) {
	Plan *p = NULL;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_plan(r, rel, b, tl, cl, r->qual_security_level, &p, &_sift_eb));
	return p;
}
const CustomPathMethods sift_fallback_path_methods = {"Sift BM25 Score Scan", fb_plan_cb, NULL};
const CustomScanMethods sift_fallback_plan_methods = {"Sift BM25 Score Scan", fb_create_state};
RS_SQL_TEXT(sift_parse_query, sift_rs_bm25a_parse_query)
RS_SQL_TEXT(sift_field_query, sift_rs_bm25a_field_query)
RS_SQL_TEXT(sift_highlight, sift_rs_bm25a_highlight)
RS_SQL_BOOL(sift_match, sift_rs_bm25a_match(fcinfo, false, &_h, &_sift_eb))
RS_SQL_BOOL(sift_match_idx, sift_rs_bm25a_match(fcinfo, true, &_h, &_sift_eb))
PG_FUNCTION_INFO_V1(sift_match_any);
RS_SQL_BOOL(sift_match_any, sift_rs_bm25a_match_any(fcinfo, &_h, &_sift_eb))
PG_FUNCTION_INFO_V1(sift_key_equal);
RS_SQL_BOOL(sift_key_equal, sift_rs_bm25a_key_equal(fcinfo, &_h, &_sift_eb))
Datum sift_version(PG_FUNCTION_ARGS) { PG_RETURN_TEXT_P(cstring_to_text(SIFT_MODULE_VERSION)); }
RS_SQL_F4(sift_score, sift_rs_bm25a_score_only(fcinfo, false, &_sift_eb))
RS_SQL_F4(sift_max_score, sift_rs_bm25a_score_only(fcinfo, true, &_sift_eb))
RS_SQL_VOID(sift_build_info, sift_rs_bm25a_build_info(fcinfo, &_sift_eb))
RS_SQL_VOID(sift_facet_counts, sift_rs_bm25a_facet_counts(fcinfo, &_sift_eb))
Datum sift_match_support(PG_FUNCTION_ARGS) {
	Node *r = NULL;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_match_support((Node *) PG_GETARG_POINTER(0), &r, &_sift_eb));
	PG_RETURN_POINTER(r);
}
Datum sift_matchsel(PG_FUNCTION_ARGS) {
	double s = 0.05;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_matchsel(fcinfo, &s, &_sift_eb));
	PG_RETURN_FLOAT8(s);
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_syn_init);
PG_FUNCTION_INFO_V1(sift_test_syn_lexize);
typedef struct SynDict {
	char *map;
	bool filter;
} SynDict;
Datum sift_test_syn_init(PG_FUNCTION_ARGS) {
	SynDict *d = palloc0(sizeof(SynDict));
	foreach_ptr(DefElem, e, (List *) PG_GETARG_POINTER(0))
		if (strcmp(e->defname, "map") == 0)
			d->map = defGetString(e);
		else if (strcmp(e->defname, "filter") == 0)
			d->filter = defGetBoolean(e);
		else
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("unrecognized synonym parameter: \"%s\"", e->defname)));
	PG_RETURN_POINTER(d);
}
Datum sift_test_syn_lexize(PG_FUNCTION_ARGS) {
	SynDict *d = (SynDict *) PG_GETARG_POINTER(0);
	const char *val = NULL;
	int vlen = 0;
	if (!sift_rs_bm25a_test_syn_lookup(d->map, (const char *) PG_GETARG_POINTER(1), PG_GETARG_INT32(2), &val, &vlen))
		PG_RETURN_POINTER(NULL);
	TSLexeme *res = palloc0(2 * sizeof(TSLexeme));
	res[0] = (TSLexeme) {.lexeme = pnstrdup(val, vlen), .flags = d->filter ? TSL_FILTER : 0};
	PG_RETURN_POINTER(res);
}
#endif
void bm25a_csc_init_cols(CScanPg *h, CustomScan *cs, int mode) {
	int i = 0;
	h->hd.ncols = list_length(cs->custom_scan_tlist);
	h->col = palloc0(Max(h->hd.ncols, 1) * sizeof(SiftCol));
	foreach_node(TargetEntry, te, cs->custom_scan_tlist) {
		Node *e = (Node *) te->expr;
		bool is_max;
		while (IsA(e, RelabelType))
			e = (Node *) ((RelabelType *) e)->arg;
		if (IsA(e, Var)) {
			h->col[i] = (SiftCol) {COL_VAR, ((Var *) e)->varattno, -1};
			if (mode == SIFT_MODE_COUNT)
				for (int g = 0; g < h->hd.ngcols; g++)
					if (h->gattno[g] == h->col[i].attno)
						h->col[i].gidx = g;
		} else if (IsA(e, Aggref))
			h->col[i].kind = COL_COUNT;
		else if (sift_is_score_expr(e, cs->scan.scanrelid, &is_max))
			h->col[i].kind = is_max ? COL_MAX_SCORE : COL_SCORE;
		i++;
	}
}
TupleTableSlot *bm25a_csc_fill_slot(CScanPg *h, float4 sc, float4 max_sc) {
	TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
	ExecClearTuple(sl);
	for (int i = 0; i < h->hd.ncols; i++) {
		const SiftCol *c = &h->col[i];
		sl->tts_isnull[i] = false;
		if (c->kind == COL_VAR)
			sl->tts_values[i] =
				c->attno > 0	? sift_tbl_slot_getattr(h->hd.heap, h->hd.heapslot, c->attno, &sl->tts_isnull[i])
				: c->attno == 0 ? ExecFetchSlotHeapTupleDatum(h->hd.heapslot)
								: slot_getsysattr(h->hd.heapslot, c->attno, &sl->tts_isnull[i]);
		else if (c->kind == COL_SCORE || c->kind == COL_MAX_SCORE)
			sl->tts_values[i] = sift_f4_datum(c->kind == COL_SCORE ? sc : max_sc);
	}
	return ExecStoreVirtualTuple(sl);
}
static text *csc_index_text(CScanPg *h) {
	EState *es = h->node->ss.ps.state;
	ResetPerTupleExprContext(es);
	return sift_bm25_slot_doc(h->hd.heap, h->hd.index, h->iinfo, h->hd.heapslot, es);
}
bool bm25a_csc_ranked_vis(CScanPg *h, ItemPointer tid) {
	bool ag = false, ad = false;
	h->vis.heap_checks++;
	if (table_index_fetch_tuple(h->vis.fetch, tid, h->vis.snapshot, h->hd.heapslot, &ag, &ad))
		return true;
	if (ad && h->hd.rank)
		sift_rank_dead_tid(h->hd.rank, tid);
	return false;
}
bool bm25a_csc_verify_kept(void *arg, ItemPointer tid, bool wd, text **doc) { return !wd || (bm25a_csc_ranked_vis(arg, tid) && (*doc = csc_index_text(arg)) != NULL); }
bool bm25a_csc_group_verify(void *arg, ItemPointer tid, bool wd, text **doc, int64 *ks, uint8 *nm) {
	CScanPg *h = arg;
	ExprContext *ec = h->node->ss.ps.ps_ExprContext;
	uint8 m = 0;
	if (!bm25a_csc_ranked_vis(h, tid))
		return false;
	if (h->hd.quals) {
		ResetExprContext(ec);
		ec->ecxt_scantuple = h->hd.heapslot;
		if (!ExecQual((ExprState *) h->hd.quals, ec))
			return false;
	}
	if (wd && (*doc = csc_index_text(h)) == NULL)
		return false;
	for (int i = 0; i < h->hd.ngcols; i++) {
		bool isn;
		Datum d = sift_tbl_slot_getattr(h->hd.heap, h->hd.heapslot, h->gattno[i], &isn);
		ks[i] = isn ? 0 : sift_attr_datum(h->gtype[i], d);
		m |= isn ? (uint8) (1U << i) : 0;
	}
	*nm = m;
	return true;
}
static TupleTableSlot *csc_exec_tramp(ScanState *s) { return ((Bm25aWrapState *) s)->next_cb(((Bm25aWrapState *) s)->rs); }
static bool csc_recheck(ScanState *s, TupleTableSlot *sl) { return true; }
SiftStatus bm25a_cscan_exec_leaf_try(CustomScanState *node, Oid idxoid, CScanPg *h, TupleTableSlot *(*ncb) (void *), TupleTableSlot *(*ecb) (void *), bool *epq_out, TupleTableSlot **sl_out, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		EPQState *epq = node->ss.ps.state->es_epq_active;
		Index rti = ((const Scan *) node->ss.ps.plan)->scanrelid;
		bool is_epq = epq && rti > 0 && (epq->relsubs_done[rti - 1] || epq->relsubs_slot[rti - 1] || epq->relsubs_rowmark[rti - 1]);
		SiftErrCtx ctx;
		Bm25aWrapState *w = (Bm25aWrapState *) node;
		*epq_out = is_epq;
		w->next_cb = ncb;
		if (idxoid)
			sift_errctx_push(&ctx, idxoid);
		*sl_out = is_epq ? ecb(w->rs) : ExecScan(&node->ss, csc_exec_tramp, csc_recheck);
		if (idxoid) {
			sift_errctx_pop(&ctx);
			if (TupIsNull(*sl_out)) {
				SiftMemTracker tr;
				sift_mem_init_sub(&tr, "bm25_search", h->hd.cxt, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1));
				sift_mem_assert_within(&tr);
			}
		}
	} SIFT_HOST_CATCH();
	return st;
}
static char *csc_and_text(List *es, List *dc) {
	StringInfoData b;
	initStringInfo(&b);
	foreach_ptr(Node, e, es)
		appendStringInfo(&b, "%s%s", b.len ? " AND " : "", deparse_expression(e, dc, false, false));
	return b.data;
}
static bool csc_has_param(Node *n, void *c) { return n && (IsA(n, Param) || expression_tree_walker(n, csc_has_param, c)); }
static int csc_key_cmp(CScanPg *h, const Datum *a, const bool *an, const Datum *b, const bool *bn) {
	for (int i = 0; i < h->hd.nkeys; i++) {
		int c = ApplySortComparator(a[i], an[i], b[i], bn[i], &h->keysort[i]);
		if (c != 0)
			return c;
	}
	return 0;
}
static bool fb_match_ops(Node *cl, Node **doc, Node **q, bool *any, Oid *idx) {
	const SiftCatalog *cat = sift_catalog();
	List *args;
	*any = false;
	*idx = InvalidOid;
	if (IsA(cl, OpExpr) && ((OpExpr *) cl)->opno == cat->match_op)
		args = ((OpExpr *) cl)->args;
	else if (IsA(cl, FuncExpr) && ((FuncExpr *) cl)->funcid == cat->match_func)
		args = ((FuncExpr *) cl)->args;
	else if (IsA(cl, FuncExpr) && ((FuncExpr *) cl)->funcid == cat->match_idx_func) {
		args = ((FuncExpr *) cl)->args;
		if (!IsA(lthird(args), Const) || ((Const *) lthird(args))->constisnull)
			return false;
		*idx = DatumGetObjectId(((Const *) lthird(args))->constvalue);
	} else if (IsA(cl, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) cl)->useOr && ((ScalarArrayOpExpr *) cl)->opno == cat->match_op) {
		args = ((ScalarArrayOpExpr *) cl)->args;
		*any = true;
	} else
		return false;
	*doc = linitial(args);
	*q = lsecond(args);
	return !contain_var_clause(*q) && !contain_volatile_functions(*q) && !contain_volatile_functions(*doc);
}

BM25_REQUEST_BEGIN(bm25_pg_init_scan, Bm25PgInitScan)
		CustomScanState *n = a->node;
		EState *es = a->estate;
		int ef = (int) a->flags;
		CustomScan *cs = (CustomScan *) n->ss.ps.plan;
		Bm25aCScanPlanInfo *o = a->scan;
		CScanPg *h = palloc0(sizeof(CScanPg));
		int grp = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GROUP))->constvalue);
		List *flat = list_nth_node(List, cs->custom_private, SIFT_PRIV_ATTR),
			 *ap = list_length(cs->custom_exprs) > SIFT_EXPR_ATTR_PARAMS
					   ? list_nth_node(List, cs->custom_exprs, SIFT_EXPR_ATTR_PARAMS)
					   : NIL,
			 *keys = lfourth_node(List, cs->custom_exprs),
			 *kops = list_nth_node(List, cs->custom_private, SIFT_PRIV_KEYOPS);
		h->node = n;
		h->hd.vis_ptr = &h->vis;
		h->hd.par_ptr = &h->par;
		*o = (Bm25aCScanPlanInfo){
			.indexoid =
				DatumGetObjectId(((Const *) list_nth(cs->custom_private, SIFT_PRIV_INDEX_OID))->constvalue),
			.heapoid =
				DatumGetObjectId(((Const *) list_nth(cs->custom_private, SIFT_PRIV_HEAP_OID))->constvalue),
			.mode = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_MODE))->constvalue),
			.k = DatumGetInt64(((Const *) list_nth(cs->custom_private, SIFT_PRIV_K))->constvalue),
			.late_rows = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_LATE))->constvalue),
			.gate = DatumGetFloat8(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GATE))->constvalue),
			.gate_to = DatumGetFloat8(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GATE_TO))->constvalue),
			.ties = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_TIES))->constvalue) != 0,
			.group_id = grp,
			.secure = list_length(cs->custom_exprs) > SIFT_EXPR_SECURE,
			.explain_only = (ef & EXEC_FLAG_EXPLAIN_ONLY) != 0};
		h->queries = ExecInitExprList(linitial_node(List, cs->custom_exprs), &n->ss.ps);
		h->query_any = palloc(Max(list_length(h->queries), 1) * sizeof(bool));
		foreach_ptr(Node, qn, linitial_node(List, cs->custom_exprs))
			h->query_any[foreach_current_index(qn)] = OidIsValid(get_element_type(exprType(qn)));
		h->hd.quals = o->mode == SIFT_MODE_COUNT ? ExecPrepareQual(list_nth_node(List, cs->custom_private, SIFT_NPRIV), es) : ExecInitQual(lsecond_node(List, cs->custom_exprs), &n->ss.ps);
		h->cuts = ExecInitQual(list_nth_node(List, cs->custom_exprs, 4), &n->ss.ps);
		if (flat != NIL) {
			int nt = list_length(flat) / 5;
			bool hp = false;
			SiftAttrTest *at = h->hd.attr_ptr = palloc0(nt * sizeof(SiftAttrTest));
			h->attr_param = ap != NIL ? palloc0(nt * sizeof(ExprState *)) : NULL;
			h->attr_ptype = ap != NIL ? palloc0(nt * sizeof(Oid)) : NULL;
			for (int na = 0; na < nt; na++) {
				Const *bl = list_nth_node(Const, flat, 5 * na + 3);
				int pi = (int) DatumGetInt64(list_nth_node(Const, flat, 5 * na + 4)->constvalue);
				at[na] = (SiftAttrTest){
					.col = (int) DatumGetInt64(list_nth_node(Const, flat, 5 * na)->constvalue),
					.op = (int) DatumGetInt64(list_nth_node(Const, flat, 5 * na + 1)->constvalue),
					.v = DatumGetInt64(list_nth_node(Const, flat, 5 * na + 2)->constvalue)};
				if (pi >= 0) {
					Node *pe = list_nth(ap, pi);
					Oid pt = exprType(pe);
					h->attr_param[na] = ExecInitExpr((Expr *) pe, &n->ss.ps);
					h->attr_ptype[na] = (at[na].op == SIFT_AT_IN || at[na].op == SIFT_AT_NOT_IN) ? get_element_type(pt) : pt;
					hp = true;
				} else if (!bl->constisnull) {
					bytea *b = DatumGetByteaPP(bl->constvalue);
					Size ln = VARSIZE_ANY_EXHDR(b);
					at[na].nset = (int) (ln / sizeof(int64));
					at[na].set = memcpy(palloc(ln), VARDATA_ANY(b), ln);
				}
			}
			if (!hp)
				h->attr_param = NULL;
			h->hd.has_attr_param = hp;
			h->hd.nattr = h->hd.nattr_base = nt;
		}
		h->semi = list_nth_node(List, cs->custom_private, SIFT_PRIV_SEMI);
		if (grp != 0 && !o->explain_only) {
			ParamExecData *pe = &es->es_param_exec_vals[grp - 1];
			if (!DatumGetPointer(pe->value)) {
				pe->value = PointerGetDatum(MemoryContextAlloc(es->es_query_cxt, sizeof(float4)));
				*(float4 *) DatumGetPointer(pe->value) = -INFINITY;
			}
			h->hd.group_floor = (float4 *) DatumGetPointer(pe->value);
		}
		a->limit = 0;
		if (o->k == 0 && !o->explain_only) {
			List *lm = ExecInitExprList(lthird_node(List, cs->custom_exprs), &n->ss.ps);
			a->limit = list_length(lm);
			foreach_ptr(ExprState, le, lm)
				((int64 *) a->index)[foreach_current_index(le)] = DatumGetInt64(ExecEvalExprSwitchContext(le, n->ss.ps.ps_ExprContext, &((bool *) a->heap)[foreach_current_index(le)]));
		}
		h->hd.heap = n->ss.ss_currentRelation ? n->ss.ss_currentRelation : (h->heap_opened = true, table_open(o->heapoid, AccessShareLock));
		h->hd.heap_is_pg_heap = h->hd.heap->rd_rel->relam == HEAP_TABLE_AM_OID;
		h->hd.index = index_open(o->indexoid, AccessShareLock);
		h->iinfo = BuildIndexInfo(h->hd.index);
		h->hd.heapslot = table_slot_create(h->hd.heap, &es->es_tupleTable);
		h->hd.cxt = sift_mem_allocset_create(es->es_query_cxt, "sift scan");
		h->hd.tmpcx = sift_mem_allocset_create(es->es_query_cxt, "sift recheck");
		if (o->mode == SIFT_MODE_COUNT) {
			List *gl = list_nth_node(List, cs->custom_private, SIFT_NPRIV + 1);
			h->hd.ngcols = list_length(gl) / 3;
			for (int gi = 0; gi < h->hd.ngcols; gi++) {
				h->hd.gcol[gi] = DatumGetInt32(list_nth_node(Const, gl, 3 * gi)->constvalue);
				h->gattno[gi] = (AttrNumber) DatumGetInt32(list_nth_node(Const, gl, 3 * gi + 1)->constvalue);
				h->gtype[gi] = DatumGetObjectId(list_nth_node(Const, gl, 3 * gi + 2)->constvalue);
			}
		}
		bm25a_csc_init_cols(h, cs, o->mode);
		h->hd.nkeys = list_length(keys);
		if (h->hd.nkeys > 0) {
			int nk = IndexRelationGetNumberOfKeyAttributes(h->hd.index), ni = Min(IndexRelationGetNumberOfAttributes(h->hd.index) - nk, SIFT_ATTR_MAXCOLS), i = 0;
			h->keyexpr = palloc(h->hd.nkeys * sizeof(ExprState *));
			h->keysort = palloc0(h->hd.nkeys * sizeof(SortSupportData));
			h->keylen = palloc(h->hd.nkeys * sizeof(int16));
			h->keytype = palloc(h->hd.nkeys * sizeof(Oid));
			h->keyinclude = palloc(h->hd.nkeys * sizeof(int));
			h->keybyval = palloc(h->hd.nkeys * sizeof(bool));
			foreach_ptr(Expr, ke, keys) {
				Var *v = IsA(ke, Var) ? (Var *) ke : NULL;
				SortSupport ss = &h->keysort[i];
				h->keyexpr[i] = ExecInitExpr(ke, &n->ss.ps);
				h->keytype[i] = exprType((Node *) ke);
				h->keyinclude[i] = -1;
				if (v && v->varno == INDEX_VAR && v->varattno > 0 && h->col[v->varattno - 1].kind == COL_VAR)
					for (int c = 0; c < ni; c++)
						if (h->hd.index->rd_index->indkey.values[nk + c] == h->col[v->varattno - 1].attno)
							h->keyinclude[i] = c;
				get_typlenbyval(h->keytype[i], &h->keylen[i], &h->keybyval[i]);
				*ss = (SortSupportData) {.ssup_cxt = CurrentMemoryContext, .ssup_collation = DatumGetObjectId(list_nth_node(Const, kops, 3 * i + 1)->constvalue), .ssup_nulls_first = DatumGetBool(list_nth_node(Const, kops, 3 * i + 2)->constvalue)};
				PrepareSortSupportFromOrderingOp(DatumGetObjectId(list_nth_node(Const, kops, 3 * i)->constvalue), ss);
				i++;
			}
		}
		foreach_ptr(Plan, ch, cs->custom_plans)
			n->custom_ps = lappend(n->custom_ps, ExecInitNode(ch, es, ef));
		if (n->custom_ps)
			h->hd.bitmap = linitial(n->custom_ps);
		if (!o->explain_only)
			PredicateLockRelation(h->hd.heap, es->es_snapshot);
		*o = (Bm25aCScanPlanInfo){.indexoid = o->indexoid,
								  .heapoid = o->heapoid,
								  .mode = o->mode,
								  .k = o->k,
								  .late_rows = o->late_rows,
								  .gate = o->gate,
								  .gate_to = o->gate_to,
								  .ties = o->ties,
								  .group_id = o->group_id,
								  .secure = o->secure,
								  .explain_only = o->explain_only,
								  .nqueries = list_length(h->queries),
								  .nattrs = h->hd.nattr,
								  .nsemi = list_length(h->semi) / 4,
								  .nkeys = h->hd.nkeys,
								  .ncols = h->hd.ncols,
								  .ngcols = h->hd.ngcols,
								  .has_quals = h->hd.quals != NULL,
								  .has_cuts = h->cuts != NULL,
								  .has_bitmap = h->hd.bitmap != NULL,
								  .has_param_attrs = h->hd.has_attr_param};
		for (int i = 0; i < Min(h->hd.ncols, (int) a->count); i++)
			((Bm25aColDesc *) a->context)[i] = (Bm25aColDesc) {h->col[i].kind, h->col[i].attno, h->col[i].gidx};
		a->slot = h;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_inspect_scan, Bm25PgInspectScan)
		CScanPg *h = a->scan;
		*a = (Bm25PgInspectScan){.scan = h, .node = a->node, .context = h->hd.cxt, .temporary = h->hd.tmpcx, .index = h->hd.index, .heap = h->hd.heap, .slot = ((CustomScanState *) a->node)->custom_ps, .flag = h->heap_opened};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_rescan, Bm25PgRescan)
		if (((CScanPg *) a->scan)->hd.group_floor)
			*((CScanPg *) a->scan)->hd.group_floor = -INFINITY;
		sift_cscan_rescan(a->state);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_explain_scan, Bm25PgExplainScan)
		CustomScanState *n = a->node;
		CScanPg *h = a->scan;
		ExplainState *es = a->explain;
		CustomScan *cs = (CustomScan *) n->ss.ps.plan;
		List *dc = set_deparse_context_plan(es->deparse_cxt, n->ss.ps.plan, a->state), *ks = NIL;
		int i = 0;
		if (a->kind == SIFT_MODE_RANKED)
			foreach_ptr(Node, e, lfourth_node(List, cs->custom_exprs)) {
				const SortSupportData *k = &h->keysort[i++];
				ks = lappend(ks, psprintf("%s%s%s", deparse_expression(e, dc, false, false), k->ssup_reverse ? " DESC" : "", k->ssup_nulls_first == k->ssup_reverse ? "" : k->ssup_nulls_first ? " NULLS FIRST" : " NULLS LAST"));
			}
		*a = (Bm25PgExplainScan){
			.node = h->hd.index,
			.scan = csc_and_text(linitial_node(List, cs->custom_exprs), dc),
			.state = list_nth_node(List, cs->custom_exprs, 4) != NIL
					  ? csc_and_text(list_nth_node(List, cs->custom_exprs, 4), dc)
					  : NULL,
			.explain = ks,
			.info = h->hd.plan,
			.value = RelationGetRelid(h->hd.index),
			.kind = 0,
			.count = h->hd.vis_open ? h->vis.heap_checks : 0,
			.limit = h->hd.vis_open ? h->vis.heap_pages : 0,
			.keys = (h->hd.bitmap && h->hd.filter) ? h->hd.filter->nsb : 0,
			.rows = (h->hd.bitmap && h->hd.filter) ? h->hd.filter->exact_pages : 0,
			.mode = (h->hd.bitmap && h->hd.filter) ? h->hd.filter->lossy_pages : 0,
			.verbose = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GROUP))->constvalue) != 0,
			.analyze = h->hd.bitmap != NULL,
			.costs = es->verbose,
			.buffers = es->analyze
		};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_fill_slot, Bm25PgFillSlot)
		a->slot = bm25a_csc_fill_slot(a->scan, (float4) a->score, (float4) a->max_score);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_scan_expression, Bm25PgScanExpression)
		CScanPg *h = a->scan;
		ExprContext *ec = h->node->ss.ps.ps_ExprContext;
		int sub = (int) a->action;
		if (sub != 0)
			ResetExprContext(ec);
		ec->ecxt_scantuple = (sub == 2 && a->valid) ? h->hd.heapslot : bm25a_csc_fill_slot(h, (float4) a->score, (float4) a->max_score);
		if (sub == 0)
			a->matched = !h->hd.quals || ExecQual((ExprState *) h->hd.quals, ec);
		else if (sub == 1)
			a->matched = ExecQual(h->cuts, ec) && (!a->valid || ExecQual((ExprState *) h->hd.quals, ec));
		else if (sub == 2)
			a->matched = ExecQual((ExprState *) h->hd.quals, ec);
		else
			a->matched = ExecQual(h->cuts, ec) && ExecQual((ExprState *) h->hd.quals, ec);
		a->result = !a->matched ? NULL : (sub == 3 && h->node->ss.ps.ps_ProjInfo) ? ExecProject(h->node->ss.ps.ps_ProjInfo) : ec->ecxt_scantuple;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_count_slot, Bm25PgCountSlot)
		CScanPg *h = a->scan;
		TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
		const SiftGroupCounts *gc = a->counts;
		int idx = (int) a->index;
		ExecClearTuple(sl);
		for (int i = 0; i < h->hd.ncols; i++) {
			int g = h->col[i].gidx;
			bool isc = !a->found || h->col[i].kind == COL_COUNT, isn = !isc && ((gc->nulls[idx] >> g) & 1) != 0;
			sl->tts_isnull[i] = isn;
			sl->tts_values[i] = isc ? Int64GetDatum(a->found ? gc->counts[idx] : a->count) : isn ? 0 : sift_attr_to_datum(h->gtype[g], gc->keys[(Size) idx * h->hd.ngcols + g]);
		}
		a->slot = ExecStoreVirtualTuple(sl);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_count_tuples, Bm25PgCountTuples)
		pgstat_count_index_tuples(((CScanPg *) a->scan)->hd.index, a->count);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_fetch_epq, Bm25PgFetchEpq)
		CScanPg *h = a->scan;
		EPQState *epq = h->node->ss.ps.state->es_epq_active;
		Index rti = ((Scan *) h->node->ss.ps.plan)->scanrelid;
		TupleTableSlot *test = epq->relsubs_slot[rti - 1];
		a->found = false;
		if (!epq->relsubs_done[rti - 1]) {
			epq->relsubs_done[rti - 1] = true;
			if (test ? !TupIsNull(test) : EvalPlanQualFetchRowMark(epq, rti, h->hd.heapslot) && !TupIsNull(h->hd.heapslot)) {
				if (test)
					ExecCopySlot(h->hd.heapslot, test);
				a->found = true;
			}
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_scan_action, Bm25PgScanAction)
		int sub = (int) a->action;
		CScanPg *h = a->scan;
		if (sub == 0) {
			MemoryContext old = MemoryContextSwitchTo(h->node->ss.ps.state->es_query_cxt);
			TIDBitmap *tbm = (TIDBitmap *) MultiExecProcNode((PlanState *) h->hd.bitmap);
			MemoryContextSwitchTo(old);
			a->state = sift_filter_build(tbm, (Size) work_mem * 1024, h->hd.cxt);
			tbm_free(tbm);
		} else if (sub == 1) {
			if (a->index < 0) {
				pgstat_count_index_scan(h->hd.index);
				sift_quarantine_net(h->hd.index, ((SiftIndexState *) a->state)->dir->meta.flags);
				a->count = list_length(h->queries);
			} else {
				int idx = (int) a->index;
				a->value = (uint64) ExecEvalExprSwitchContext(list_nth(h->queries, idx), h->node->ss.ps.ps_ExprContext, &a->is_null);
				a->is_array = h->query_any[idx];
			}
		} else if (sub == 2) {
			int idx = (int) a->index;
			a->is_null = h->attr_param[idx] != NULL;
			if (a->is_null) {
				a->value = (uint64) ExecEvalExprSwitchContext(h->attr_param[idx], h->node->ss.ps.ps_ExprContext, &a->is_array);
				a->size = h->attr_ptype[idx];
			}
		} else if (sub == 3)
			sift_vis_begin(&h->vis, h->hd.heap, h->node->ss.ps.state->es_snapshot, h->hd.index, (uint32) a->value);
		else if (sub == 4) {
			int kind = (int) a->index;
			if (kind == 9)
				SIFT_TEST_GATE(sift_test_export_gate, 5);
			else if (kind == 0)
				a->count = ((ParallelContext *) a->data)->nworkers;
			else {
				CScanPg *hh = a->state;
				hh->par = (SiftPar) {.sh = a->result, .area = ((CustomScanState *) a->scan)->ss.ps.state->es_query_dsa};
				a->count = kind != 3 ? ((ParallelContext *) a->data)->nworkers : 0;
				a->value = kind != 3 ? sift_vis_nblocks(hh->hd.heap) : 0;
			}
		} else if (sub == 5)
			a->is_null = a->index == 0 ? sift_prefetch : (PrefetchBuffer(a->scan, MAIN_FORKNUM, (BlockNumber) a->value), false); else if (sub == 6)
			a->state = csc_index_text(h);
		else if (sub == 7) {
			h->hd.vcb = (bool (*) (void *, ItemPointer, bool, text **)) a->state;
			h->hd.varg = a->data;
		}
BM25_REQUEST_END

BM25_REQUEST_BEGIN(bm25_pg_semi_info, Bm25PgSemiInfo)
		CScanPg *h = a->scan;
		EState *es = h->node->ss.ps.state;
		int i = (int) a->index;
		List *qs = list_nth(h->semi, 4 * i + 3);
		*a = (Bm25PgSemiInfo){
			.scan = h,
			.estate = es,
			.snapshot = es->es_snapshot,
			.context = es->es_query_cxt,
			.quals = qs,
			.key = (!contain_mutable_functions((Node *) qs) && !csc_has_param((Node *) qs, NULL))
								   ? nodeToString(qs)
								   : NULL,
			.relid = DatumGetObjectId(((Const *) list_nth(h->semi, 4 * i))->constvalue),
			.index = 0,
			.column = DatumGetInt64(((Const *) list_nth(h->semi, 4 * i + 1))->constvalue),
			.attribute = DatumGetInt64(((Const *) list_nth(h->semi, 4 * i + 2))->constvalue)
		};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_semi_begin, Bm25PgSemiBegin)
		a->scan = sift_table_beginscan(a->heap, a->snapshot, 0, NULL);
		a->qual = ExecPrepareQual(a->quals, a->estate);
		a->type_id = TupleDescAttr(RelationGetDescr((Relation) a->heap), (int) a->column - 1)->atttypid;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_semi_next, Bm25PgSemiNext)
		a->found = table_scan_getnextslot(a->scan, ForwardScanDirection, a->slot);
		a->valid = false;
		if (a->found) {
			ExprContext *ec = a->context;
			bool isn = false;
			ResetExprContext(ec);
			ec->ecxt_scantuple = a->slot;
			if (ExecQual(a->qual, ec)) {
				Datum d = slot_getattr(a->slot, (AttrNumber) a->column, &isn);
				if (!isn) {
					a->valid = true;
					a->index = sift_attr_datum((Oid) a->value, d);
				}
			}
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_semi_end, Bm25PgSemiEnd)
		table_endscan(a->scan);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_append_attribute, Bm25PgAppendAttribute)
		CScanPg *h = a->scan;
		SiftAttrTest *at = h->hd.attr_ptr;
		SIFT_REGROW_IN(h->node->ss.ps.state->es_query_cxt, at, (h->hd.nattr + 1) * sizeof(SiftAttrTest));
		h->hd.attr_ptr = at;
		at[h->hd.nattr++] = (SiftAttrTest) {.col = (int) a->column, .op = SIFT_AT_IN, .set = a->data, .nset = (int) a->kind};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_key_action, Bm25PgKeyAction)
		int sub = (int) a->action;
		CScanPg *h = a->scan;
		if (sub == 0) {
			h->kkey = palloc(h->hd.nkeys * sizeof(Datum));
			h->knull = palloc(h->hd.nkeys * sizeof(bool));
			h->hd.kincluded = false;
			h->kbytes = 0;
			for (int i = 0; i < h->hd.nkeys; i++)
				h->hd.kincluded |= h->keyinclude[i] >= 0;
			*a = (Bm25PgKeyAction){.scan = h, .slot = h->kkey, .key = h->knull, .data = h->keyinclude, .output = h->keytype};
		} else if (sub == 1) {
			ExprContext *ec = h->node->ss.ps.ps_ExprContext;
			MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
			int i = (int) a->index;
			h->kkey[i] = ExecEvalExpr(h->keyexpr[i], ec, &h->knull[i]);
			MemoryContextSwitchTo(old);
		} else if (sub == 2) {
			KeyRow *ra = a->key, *rb = a->data;
			MemoryContext old = MemoryContextSwitchTo(h->node->ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
			a->index = csc_key_cmp(h, ra ? ra->key : h->kkey, ra ? ra->isnull : h->knull, rb->key, rb->isnull);
			MemoryContextSwitchTo(old);
		} else if (sub == 3) {
			MemoryContext old = MemoryContextSwitchTo(h->hd.kcx);
			KeyRow *r = palloc(sizeof(KeyRow) + h->hd.nkeys * (sizeof(Datum) + sizeof(bool)));
			sift_key_to_tid(a->value, &r->tid);
			r->key = (Datum *) (r + 1);
			r->isnull = (bool *) (r->key + h->hd.nkeys);
			for (int i = 0; i < h->hd.nkeys; i++) {
				r->isnull[i] = h->knull[i];
				r->key[i] = h->knull[i] ? 0 : datumCopy(h->kkey[i], h->keybyval[i], h->keylen[i]);
				if (!h->keybyval[i] && !r->isnull[i])
					h->kbytes += GetMemoryChunkSpace(DatumGetPointer(r->key[i]));
			}
			MemoryContextSwitchTo(old);
			sift_budget_check(a->size * SIFT_KEYED_ROW_BYTES(h->hd.nkeys) + h->kbytes, work_mem, "a search ordered by keys and score", "work_mem", "add a LIMIT, or order by fewer matches");
			a->context = r;
		} else if (sub == 4) {
			KeyRow *r = a->key;
			for (int i = 0; i < h->hd.nkeys; i++)
				if (!h->keybyval[i] && !r->isnull[i]) {
					h->kbytes -= GetMemoryChunkSpace(DatumGetPointer(r->key[i]));
					pfree(DatumGetPointer(r->key[i]));
				}
			pfree(r);
		} else if (sub == 11) {
			ItemPointerData tid;
			float4 sc = 0;
			if ((a->flag = sift_rank_next(h->hd.rank, &tid, &sc))) {
				a->value = sift_key_from_tid(&tid);
				a->score = sc;
			}
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_fallback_init, Bm25PgFallbackInit)
		if (a->action == 1) {
			CScanPg *h = a->scan;
			h->hd.heapslot = a->heap_slot;
			h->loadslot = a->load_slot;
			h->rowslot = a->row_slot;
			h->hd.cxt = a->context;
		} else {
			CustomScanState *n = a->scan;
			EState *es = a->heap_slot;
			CustomScan *cs = (CustomScan *) n->ss.ps.plan;
			CScanPg *h = palloc0(sizeof(CScanPg));
			List *ds = ExecInitExprList(list_nth_node(List, cs->custom_exprs, 0), &n->ss.ps), *qs = ExecInitExprList(list_nth_node(List, cs->custom_exprs, 1), &n->ss.ps), *sec = list_nth_node(List, cs->custom_exprs, 2);
			int nc = Max(list_length(ds), 1);
			bool need_max = false;
			sift_tupdesc_finalize(a->load_slot);
			*h = (CScanPg){
				.hd = {.heap = n->ss.ss_currentRelation,
					   .quals = ExecInitQual(list_concat_copy(sec, list_nth_node(List, cs->custom_exprs, 3)),
											 &n->ss.ps)},
				.node = n,
				.secure_expr = ExecInitQual(sec, &n->ss.ps),
				.cuts = ExecInitQual(list_nth_node(List, cs->custom_exprs, 4), &n->ss.ps),
				.nclause = list_length(ds),
				.fb_doc = palloc0(nc * sizeof(ExprState *)),
				.fb_query = palloc0(nc * sizeof(ExprState *)),
				.fb_any = palloc0(nc * sizeof(bool)),
				.fb_index = palloc0(nc * sizeof(Oid)),
				.fb_an = palloc0(nc * sizeof(SiftAnalyzer *)),
				.fb_q = palloc0(nc * sizeof(SiftQuery *))};
			for (int i = 0; i < h->nclause; i++) {
				h->fb_doc[i] = list_nth(ds, i);
				h->fb_query[i] = list_nth(qs, i);
				h->fb_any[i] = list_nth_int(linitial(cs->custom_private), i);
				h->fb_index[i] = list_nth_oid(lsecond(cs->custom_private), i);
			}
			bm25a_csc_init_cols(h, cs, 0);
			for (int i = 0; i < h->hd.ncols; i++)
				need_max |= h->col[i].kind == COL_MAX_SCORE;
			*a = (Bm25PgFallbackInit){
				.scan = h,
				.heap_slot = h->hd.heap,
				.load_slot = &es->es_tupleTable,
				.row_slot = es->es_query_cxt,
				.context = es->es_snapshot,
				.node = (void *) &TTSOpsMinimalTuple,
				.action = 0,
				.count = h->nclause,
				.valid = need_max
			};
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_bind_clause, Bm25PgBindClause)
		if (a->action == -1) {
			const SiftOptions *o = sift_index_options(a->scan);
			a->k1 = (float4) o->k1;
			a->b = (float4) o->b;
		} else if (a->action == -2) {
			CScanPg *h = a->scan;
			h->fb_an[a->index] = a->clause;
			h->fb_q[a->index] = a->data;
		} else {
			CScanPg *h = a->scan;
			bool isn;
			Datum d = ExecEvalExprSwitchContext(h->fb_query[a->action], h->node->ss.ps.ps_ExprContext, &isn);
			*a = (Bm25PgBindClause){.scan = h, .clause = h->hd.cxt, .value = (uint64) d, .type_id = h->fb_index[a->action], .valid = isn, .flag = h->fb_any[a->action]};
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_fallback_scan, Bm25PgFallbackScan)
		CScanPg *h = a->scan;
		int sub = (int) a->action;
		ExprContext *ec = h->node->ss.ps.ps_ExprContext;
		a->matched = false;
		a->slot = NULL;
		if (sub == 0) {
			if (a->valid) {
				MemoryContext old = MemoryContextSwitchTo(h->hd.cxt);
				h->fb_rows = tuplestore_begin_heap(true, false, work_mem);
				MemoryContextSwitchTo(old);
			}
			h->fb_saved_slot = h->hd.heapslot;
			h->hd.heapslot = h->loadslot;
			h->fb_scan = sift_table_beginscan(h->hd.heap, h->node->ss.ps.state->es_snapshot, 0, NULL);
		} else if (sub == 1) {
			while (table_scan_getnextslot(h->fb_scan, ForwardScanDirection, h->loadslot)) {
				CHECK_FOR_INTERRUPTS();
				ResetExprContext(ec);
				ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
				if (!ExecQual(h->secure_expr, ec))
					continue;
				if (a->valid && ExecQual((ExprState *) h->hd.quals, ec)) {
					ExecClearTuple(h->rowslot);
					h->rowslot->tts_values[0] = ItemPointerGetDatum(&h->loadslot->tts_tid);
					h->rowslot->tts_isnull[0] = false;
					tuplestore_puttupleslot(h->fb_rows, ExecStoreVirtualTuple(h->rowslot));
				}
				a->matched = true;
				break;
			}
		} else if (sub == 2) {
			if (h->fb_scan)
				table_endscan(h->fb_scan);
			h->fb_scan = NULL;
			h->hd.heapslot = h->fb_saved_slot;
			ExecClearTuple(h->loadslot);
		} else if (sub == 3) {
			bool isn;
			Datum d = ExecEvalExprSwitchContext(h->fb_doc[a->count], ec, &isn);
			*a = (Bm25PgFallbackScan){.scan = h, .slot = ec->ecxt_per_tuple_memory, .context = h->fb_an[a->count], .value = (uint64) d, .valid = false, .matched = !isn};
		} else if (sub == 4 && h->fb_rows && tuplestore_gettupleslot(h->fb_rows, true, false, h->rowslot)) {
			bool isn;
			ItemPointerData tid = *DatumGetItemPointer(slot_getattr(h->rowslot, 1, &isn));
			TupleTableSlot *sv = h->hd.heapslot;
			SIFT_INVARIANT(table_tuple_fetch_row_version(h->hd.heap, &tid, h->node->ss.ps.state->es_snapshot, h->loadslot), "sift: the score scan lost a row it kept");
			h->hd.heapslot = h->loadslot;
			ResetExprContext(ec);
			ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
			h->hd.heapslot = sv;
			a->matched = true;
		} else if (sub == 5 || sub == 7 || sub == 8) {
			Tuplestorestate *rows = h->fb_rows;
			if (sub != 5)
				h->fb_rows = NULL;
			*a = (Bm25PgFallbackScan){.scan = h, .slot = rows, .context = h->hd.cxt, .data = h->rowslot};
		} else if (sub == 6) {
			TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
			for (int i = 0; i < h->hd.ncols; i++)
				if (h->col[i].kind == COL_SCORE || h->col[i].kind == COL_MAX_SCORE)
					sl->tts_values[i] = sift_f4_datum((float4) (h->col[i].kind == COL_SCORE ? a->score : a->max_score));
			a->slot = (a->matched = ExecQual(h->cuts, ec)) ? sl : NULL;
		} else if (sub == 9)
			ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_plan_clauses, Bm25PgPlanClauses)
		RelOptInfo *rel = a->relation;
		int n = 0;
		foreach_node(RestrictInfo, ri, (List *) a->clauses) {
			if (n < (int) a->capacity) {
				((Index *) a->security_levels)[n] = ri->security_level;
				((bool *) a->pseudo)[n] = ri->pseudoconstant;
				((bool *) a->reads_score)[n] = reads_score_of((Node *) ri->clause, rel->relid);
			}
			n++;
		}
		a->count = n;
		a->security_level = ((PlannerInfo *) a->root)->qual_security_level;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_inspect_clause, Bm25PgInspectClause)
		RelOptInfo *rel = a->relation;
		Node *c = (Node *) list_nth_node(RestrictInfo, a->clauses, (int) a->index)->clause, *doc = NULL, *q = NULL;
		Oid ix = InvalidOid, *os = NULL;
		bool ia = false, *fs = NULL, m = fb_match_ops(c, &doc, &q, &ia, &ix);
		int k = 0;
		if (m && !OidIsValid(ix) && list_length(rel->indexlist) > 0) {
			int cap = list_length(rel->indexlist);
			os = palloc(cap * sizeof(Oid));
			fs = palloc(cap * sizeof(bool));
			foreach_node(IndexOptInfo, ii, rel->indexlist)
				if (!ii->hypothetical && (ii->indpred == NIL || ii->predOK) && sift_index_matches_key(ii, doc)) {
					os[k] = ii->indexoid;
					fs[k++] = ii->indpred == NIL;
				}
		}
		*a = (Bm25PgInspectClause){.relation = rel, .clauses = a->clauses, .document = c, .query = doc, .expression = q, .args = os, .output = fs, .oid = ix, .index = 0, .kind = k, .valid = m, .flag = ia};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_score_references, Bm25PgScoreReferences)
		RelOptInfo *rel = a->relation;
		ScoreRefs refs = {rel->relid, score_exprs(a->root, rel)};
		score_walker(a->node, &refs);
		*a = (Bm25PgScoreReferences){.root = 0, .relation = 0, .target = 0, .expressions = 0, .refs = rel->reltarget->exprs, .output = refs.found, .count = rel->relid};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_make_scan, Bm25PgMakeScan)
		CustomScan *cs = makeNode(CustomScan);
		*cs = (CustomScan){
			.scan = {.plan = {.type = T_CustomScan, .targetlist = score_outputs(a->root, a->relation, a->clauses)},
					 .scanrelid = ((RelOptInfo *) a->relation)->relid},
			.flags = ((CustomPath *) a->target)->flags,
			.custom_scan_tlist = a->expressions,
			.custom_private = list_make2(a->scan, a->output),
			.methods = &sift_fallback_plan_methods};
		a->root = &cs->scan.plan;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_set_expressions, Bm25PgSetExpressions)
		((CustomScan *) a->scan)->custom_exprs = list_make5(a->keys, a->queries, a->weights, a->filters, a->scores);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_cost_scan, Bm25PgCostScan)
		RelOptInfo *rel = a->relation;
		Path seq = {.parent = rel, .pathtarget = rel->reltarget};
		double ct = cpu_tuple_cost;
		cost_seqscan(&seq, a->root, rel, NULL);
		*a = (Bm25PgCostScan){.total_cost = seq.total_cost, .tuples = rel->tuples, .rows = rel->rows, .operator_cost = cpu_operator_cost};
		memcpy(&a->tuple_cost_bits, &ct, sizeof(double));
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_publish_path, Bm25PgPublishPath)
		RelOptInfo *rel = a->relation;
		CustomPath *cp = makeNode(CustomPath);
		*cp = (CustomPath){.path = {.type = T_CustomPath,
									.pathtype = T_CustomScan,
									.parent = rel,
									.pathtarget = rel->reltarget,
									.rows = rel->rows,
									.startup_cost = a->startup,
									.total_cost = a->total},
						   .flags = CUSTOMPATH_SUPPORT_PROJECTION,
						   .methods = &sift_fallback_path_methods};
		rel->pathlist = list_make1(cp);
		rel->partial_pathlist = NIL;
BM25_REQUEST_END
