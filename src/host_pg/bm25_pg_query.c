/*
 * host_pg/bm25_pg_query.c - Consolidated thin PG leaf primitives, CustomScan and
 * SQL trampolines for BM25 Slice A Exec (cscan, keyed, fallback, funcs).
 */
/* check-memory: allow-allocs arrays follow query key count (<= INDEX_MAX_KEYS) */
#include "host_pg/bm25_pg_a_scan.h"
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
#include "agg/cscan.h"
#include "bm25/doc.h"
#include "bm25/planner/int.h"
#include "bm25/score_fallback.h"
#include "core/errctx.h"
#include "core/float4.h"
#include "core/memtrack.h"
#include "core/ops.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/sql.h"
#include "table/dispatch.h"
#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#define SIFT_LZ4_VER LZ4_versionString()
#else
#define SIFT_LZ4_VER "no"
#endif
#ifdef SIFT_HAVE_ZSTD
#include <zstd.h>
#define SIFT_ZSTD_VER ZSTD_versionString()
#else
#define SIFT_ZSTD_VER "no"
#endif
#ifdef USE_ASSERT_CHECKING
#define SIFT_ASSERTS_STR "on"
#else
#define SIFT_ASSERTS_STR "off"
#endif

#define RS_SQL_TEXT(fn, rs) Datum fn(PG_FUNCTION_ARGS) { text *_o = NULL; bool _n = false; SIFT_RS_CALL(NULL, rs(fcinfo, &_o, &_n, &_sift_eb)); if (_n) PG_RETURN_NULL(); PG_RETURN_TEXT_P(_o); }
#define RS_SQL_BOOL(fn, call) Datum fn(PG_FUNCTION_ARGS) { bool _h = false; SIFT_RS_CALL(NULL, call); PG_RETURN_BOOL(_h); }
#define RS_SQL_VOID(fn, call) Datum fn(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, call); return (Datum) 0; }
#define RS_SQL_F4(fn, call) Datum fn(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, call); PG_RETURN_FLOAT4(0.0f); }

extern SiftStatus sift_rs_bm25a_cscan_begin(CustomScanState *, EState *, int, void **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_exec(CustomScanState *, void *, TupleTableSlot **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_end(CustomScanState *, void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_rescan(CustomScanState *, void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_explain(CustomScanState *, void *, List *, ExplainState *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_dsm(int, CustomScanState *, void *, void *, void *, Size *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_begin(CustomScanState *, EState *, int, void **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_exec(CustomScanState *, void *, TupleTableSlot **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_end(void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_rescan(CustomScanState *, void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_plan(PlannerInfo *, RelOptInfo *, CustomPath *, List *, List *, Index, Plan **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_parse_query(FunctionCallInfo, text **, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_field_query(FunctionCallInfo, text **, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_match(FunctionCallInfo, bool, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_match_any(FunctionCallInfo, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_key_equal(FunctionCallInfo, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_highlight(FunctionCallInfo, text **, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_score_only(FunctionCallInfo, bool, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_match_support(Node *, Node **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_matchsel(FunctionCallInfo, double *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_build_info(FunctionCallInfo, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_facet_counts(FunctionCallInfo, SiftErrBuf *);
extern bool sift_rs_bm25a_test_syn_lookup(const char *, const char *, int, const char **, int *);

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
			sl->tts_values[i] = c->attno > 0 ? sift_tbl_slot_getattr(h->hd.heap, h->hd.heapslot, c->attno, &sl->tts_isnull[i]) : c->attno == 0 ? ExecFetchSlotHeapTupleDatum(h->hd.heapslot) : slot_getsysattr(h->hd.heapslot, c->attno, &sl->tts_isnull[i]);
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

SiftStatus bm25a_leaf_cscan(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			CustomScanState *n = a->p[0];
			EState *es = a->p[1];
			int ef = (int) a->i[0];
			CustomScan *cs = (CustomScan *) n->ss.ps.plan;
			Bm25aCScanPlanInfo *o = a->p[2];
			CScanPg *h = palloc0(sizeof(CScanPg));
			int grp = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GROUP))->constvalue);
			List *flat = list_nth_node(List, cs->custom_private, SIFT_PRIV_ATTR), *ap = list_length(cs->custom_exprs) > SIFT_EXPR_ATTR_PARAMS ? list_nth_node(List, cs->custom_exprs, SIFT_EXPR_ATTR_PARAMS) : NIL, *keys = lfourth_node(List, cs->custom_exprs), *kops = list_nth_node(List, cs->custom_private, SIFT_PRIV_KEYOPS);
			h->node = n;
			h->hd.vis_ptr = &h->vis;
			h->hd.par_ptr = &h->par;
			*o = (Bm25aCScanPlanInfo) {.indexoid = DatumGetObjectId(((Const *) list_nth(cs->custom_private, SIFT_PRIV_INDEX_OID))->constvalue), .heapoid = DatumGetObjectId(((Const *) list_nth(cs->custom_private, SIFT_PRIV_HEAP_OID))->constvalue), .mode = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_MODE))->constvalue), .k = DatumGetInt64(((Const *) list_nth(cs->custom_private, SIFT_PRIV_K))->constvalue), .late_rows = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_LATE))->constvalue), .gate = DatumGetFloat8(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GATE))->constvalue), .gate_to = DatumGetFloat8(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GATE_TO))->constvalue), .ties = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_TIES))->constvalue) != 0, .group_id = grp, .secure = list_length(cs->custom_exprs) > SIFT_EXPR_SECURE, .explain_only = (ef & EXEC_FLAG_EXPLAIN_ONLY) != 0};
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
					at[na] = (SiftAttrTest) {.col = (int) DatumGetInt64(list_nth_node(Const, flat, 5 * na)->constvalue), .op = (int) DatumGetInt64(list_nth_node(Const, flat, 5 * na + 1)->constvalue), .v = DatumGetInt64(list_nth_node(Const, flat, 5 * na + 2)->constvalue)};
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
			a->i[2] = 0;
			if (o->k == 0 && !o->explain_only) {
				List *lm = ExecInitExprList(lthird_node(List, cs->custom_exprs), &n->ss.ps);
				a->i[2] = list_length(lm);
				foreach_ptr(ExprState, le, lm)
					((int64 *) a->p[4])[foreach_current_index(le)] = DatumGetInt64(ExecEvalExprSwitchContext(le, n->ss.ps.ps_ExprContext, &((bool *) a->p[5])[foreach_current_index(le)]));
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
			*o = (Bm25aCScanPlanInfo) {.indexoid = o->indexoid, .heapoid = o->heapoid, .mode = o->mode, .k = o->k, .late_rows = o->late_rows, .gate = o->gate, .gate_to = o->gate_to, .ties = o->ties, .group_id = o->group_id, .secure = o->secure, .explain_only = o->explain_only, .nqueries = list_length(h->queries), .nattrs = h->hd.nattr, .nsemi = list_length(h->semi) / 4, .nkeys = h->hd.nkeys, .ncols = h->hd.ncols, .ngcols = h->hd.ngcols, .has_quals = h->hd.quals != NULL, .has_cuts = h->cuts != NULL, .has_bitmap = h->hd.bitmap != NULL, .has_param_attrs = h->hd.has_attr_param};
			for (int i = 0; i < Min(h->hd.ncols, (int) a->i[1]); i++)
				((Bm25aColDesc *) a->p[3])[i] = (Bm25aColDesc) {h->col[i].kind, h->col[i].attno, h->col[i].gidx};
			a->p[6] = h;
		} else if (op == 1) {
			CScanPg *h = a->p[0];
			*a = (Bm25aCall) {.p = {h, a->p[1], h->hd.cxt, h->hd.tmpcx, h->hd.index, h->hd.heap, ((CustomScanState *) a->p[1])->custom_ps}, .b = {h->heap_opened}};
		} else if (op == 2) {
			if (((CScanPg *) a->p[0])->hd.group_floor)
				*((CScanPg *) a->p[0])->hd.group_floor = -INFINITY;
			sift_cscan_rescan(a->p[1]);
		} else if (op == 3) {
			CustomScanState *n = a->p[0];
			CScanPg *h = a->p[1];
			ExplainState *es = a->p[3];
			CustomScan *cs = (CustomScan *) n->ss.ps.plan;
			List *dc = set_deparse_context_plan(es->deparse_cxt, n->ss.ps.plan, a->p[2]), *ks = NIL;
			int i = 0;
			if (a->i[0] == SIFT_MODE_RANKED)
				foreach_ptr(Node, e, lfourth_node(List, cs->custom_exprs)) {
					const SortSupportData *k = &h->keysort[i++];
					ks = lappend(ks, psprintf("%s%s%s", deparse_expression(e, dc, false, false), k->ssup_reverse ? " DESC" : "", k->ssup_nulls_first == k->ssup_reverse ? "" : k->ssup_nulls_first ? " NULLS FIRST" : " NULLS LAST"));
				}
			*a = (Bm25aCall) {
				.p = {h->hd.index, csc_and_text(linitial_node(List, cs->custom_exprs), dc), list_nth_node(List, cs->custom_exprs, 4) != NIL ? csc_and_text(list_nth_node(List, cs->custom_exprs, 4), dc) : NULL, ks, h->hd.plan},
				.u = {RelationGetRelid(h->hd.index)},
				.i = {0, h->hd.vis_open ? h->vis.heap_checks : 0, h->hd.vis_open ? h->vis.heap_pages : 0, (h->hd.bitmap && h->hd.filter) ? h->hd.filter->nsb : 0, (h->hd.bitmap && h->hd.filter) ? h->hd.filter->exact_pages : 0, (h->hd.bitmap && h->hd.filter) ? h->hd.filter->lossy_pages : 0},
				.b = {DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GROUP))->constvalue) != 0, h->hd.bitmap != NULL, es->verbose, es->analyze},
			};
		} else if (op == 5)
			a->p[1] = bm25a_csc_fill_slot(a->p[0], (float4) a->f[0], (float4) a->f[1]);
		else if (op == 10) {
			CScanPg *h = a->p[0];
			ExprContext *ec = h->node->ss.ps.ps_ExprContext;
			int sub = (int) a->i[0];
			if (sub != 0)
				ResetExprContext(ec);
			ec->ecxt_scantuple = (sub == 2 && a->b[0]) ? h->hd.heapslot : bm25a_csc_fill_slot(h, (float4) a->f[0], (float4) a->f[1]);
			if (sub == 0)
				a->b[1] = !h->hd.quals || ExecQual((ExprState *) h->hd.quals, ec);
			else if (sub == 1)
				a->b[1] = ExecQual(h->cuts, ec) && (!a->b[0] || ExecQual((ExprState *) h->hd.quals, ec));
			else if (sub == 2)
				a->b[1] = ExecQual((ExprState *) h->hd.quals, ec);
			else
				a->b[1] = ExecQual(h->cuts, ec) && ExecQual((ExprState *) h->hd.quals, ec);
			a->p[1] = !a->b[1] ? NULL : (sub == 3 && h->node->ss.ps.ps_ProjInfo) ? ExecProject(h->node->ss.ps.ps_ProjInfo) : ec->ecxt_scantuple;
		} else if (op == 14) {
			CScanPg *h = a->p[0];
			TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
			const SiftGroupCounts *gc = a->p[1];
			int idx = (int) a->i[0];
			ExecClearTuple(sl);
			for (int i = 0; i < h->hd.ncols; i++) {
				int g = h->col[i].gidx;
				bool isc = !a->b[0] || h->col[i].kind == COL_COUNT, isn = !isc && ((gc->nulls[idx] >> g) & 1) != 0;
				sl->tts_isnull[i] = isn;
				sl->tts_values[i] = isc ? Int64GetDatum(a->b[0] ? gc->counts[idx] : a->i[1]) : isn ? 0 : sift_attr_to_datum(h->gtype[g], gc->keys[(Size) idx * h->hd.ngcols + g]);
			}
			a->p[2] = ExecStoreVirtualTuple(sl);
		} else if (op == 15)
			pgstat_count_index_tuples(((CScanPg *) a->p[0])->hd.index, a->i[0]);
		else if (op == 16) {
			CScanPg *h = a->p[0];
			EPQState *epq = h->node->ss.ps.state->es_epq_active;
			Index rti = ((Scan *) h->node->ss.ps.plan)->scanrelid;
			TupleTableSlot *test = epq->relsubs_slot[rti - 1];
			a->b[0] = false;
			if (!epq->relsubs_done[rti - 1]) {
				epq->relsubs_done[rti - 1] = true;
				if (test ? !TupIsNull(test) : EvalPlanQualFetchRowMark(epq, rti, h->hd.heapslot) && !TupIsNull(h->hd.heapslot)) {
					if (test)
						ExecCopySlot(h->hd.heapslot, test);
					a->b[0] = true;
				}
			}
		} else if (op == 20) {
			int sub = (int) a->i[0];
			CScanPg *h = a->p[0];
			if (sub == 0) {
				MemoryContext old = MemoryContextSwitchTo(h->node->ss.ps.state->es_query_cxt);
				TIDBitmap *tbm = (TIDBitmap *) MultiExecProcNode((PlanState *) h->hd.bitmap);
				MemoryContextSwitchTo(old);
				a->p[1] = sift_filter_build(tbm, (Size) work_mem * 1024, h->hd.cxt);
				tbm_free(tbm);
			} else if (sub == 1) {
				if (a->i[1] < 0) {
					pgstat_count_index_scan(h->hd.index);
					sift_quarantine_net(h->hd.index, ((SiftIndexState *) a->p[1])->dir->meta.flags);
					a->i[2] = list_length(h->queries);
				} else {
					int idx = (int) a->i[1];
					a->u[0] = (uint64) ExecEvalExprSwitchContext(list_nth(h->queries, idx), h->node->ss.ps.ps_ExprContext, &a->b[0]);
					a->b[1] = h->query_any[idx];
				}
			} else if (sub == 2) {
				int idx = (int) a->i[1];
				a->b[0] = h->attr_param[idx] != NULL;
				if (a->b[0]) {
					a->u[0] = (uint64) ExecEvalExprSwitchContext(h->attr_param[idx], h->node->ss.ps.ps_ExprContext, &a->b[1]);
					a->u[1] = h->attr_ptype[idx];
				}
			} else if (sub == 3)
				sift_vis_begin(&h->vis, h->hd.heap, h->node->ss.ps.state->es_snapshot, h->hd.index, (uint32) a->u[0]);
			else if (sub == 4) {
				int kind = (int) a->i[1];
				if (kind == 9)
					SIFT_TEST_GATE(sift_test_export_gate, 5);
				else if (kind == 0)
					a->i[2] = ((ParallelContext *) a->p[2])->nworkers;
				else {
					CScanPg *hh = a->p[1];
					hh->par = (SiftPar) {.sh = a->p[3], .area = ((CustomScanState *) a->p[0])->ss.ps.state->es_query_dsa};
					a->i[2] = kind != 3 ? ((ParallelContext *) a->p[2])->nworkers : 0;
					a->u[0] = kind != 3 ? sift_vis_nblocks(hh->hd.heap) : 0;
				}
			} else if (sub == 5)
				a->b[0] = a->i[1] == 0 ? sift_prefetch : (PrefetchBuffer(a->p[0], MAIN_FORKNUM, (BlockNumber) a->u[0]), false); else if (sub == 6)
				a->p[1] = csc_index_text(h);
			else if (sub == 7) {
				h->hd.vcb = (bool (*) (void *, ItemPointer, bool, text **)) a->p[1];
				h->hd.varg = a->p[2];
			}
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_fb(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 19) {
			CScanPg *h = a->p[0];
			EState *es = h->node->ss.ps.state;
			int i = (int) a->i[0];
			List *qs = list_nth(h->semi, 4 * i + 3);
			*a = (Bm25aCall) {.p = {h, es, es->es_snapshot, es->es_query_cxt, qs, (!contain_mutable_functions((Node *) qs) && !csc_has_param((Node *) qs, NULL)) ? nodeToString(qs) : NULL}, .u = {DatumGetObjectId(((Const *) list_nth(h->semi, 4 * i))->constvalue)}, .i = {0, DatumGetInt64(((Const *) list_nth(h->semi, 4 * i + 1))->constvalue), DatumGetInt64(((Const *) list_nth(h->semi, 4 * i + 2))->constvalue)}};
		} else if (op == 31) {
			a->p[6] = sift_table_beginscan(a->p[0], a->p[5], 0, NULL);
			a->p[7] = ExecPrepareQual(a->p[1], a->p[2]);
			a->u[0] = TupleDescAttr(RelationGetDescr((Relation) a->p[0]), (int) a->i[0] - 1)->atttypid;
		} else if (op == 32) {
			a->b[0] = table_scan_getnextslot(a->p[0], ForwardScanDirection, a->p[1]);
			a->b[1] = false;
			if (a->b[0]) {
				ExprContext *ec = a->p[2];
				bool isn = false;
				ResetExprContext(ec);
				ec->ecxt_scantuple = a->p[1];
				if (ExecQual(a->p[3], ec)) {
					Datum d = slot_getattr(a->p[1], (AttrNumber) a->i[0], &isn);
					if (!isn) {
						a->b[1] = true;
						a->i[1] = sift_attr_datum((Oid) a->u[0], d);
					}
				}
			}
		} else if (op == 33)
			table_endscan(a->p[0]);
		else if (op == 20) {
			CScanPg *h = a->p[0];
			SiftAttrTest *at = h->hd.attr_ptr;
			SIFT_REGROW_IN(h->node->ss.ps.state->es_query_cxt, at, (h->hd.nattr + 1) * sizeof(SiftAttrTest));
			h->hd.attr_ptr = at;
			at[h->hd.nattr++] = (SiftAttrTest) {.col = (int) a->i[0], .op = SIFT_AT_IN, .set = a->p[1], .nset = (int) a->i[1]};
		} else if (op == 21) {
			int sub = (int) a->i[0];
			CScanPg *h = a->p[0];
			if (sub == 0) {
				h->kkey = palloc(h->hd.nkeys * sizeof(Datum));
				h->knull = palloc(h->hd.nkeys * sizeof(bool));
				h->hd.kincluded = false;
				h->kbytes = 0;
				for (int i = 0; i < h->hd.nkeys; i++)
					h->hd.kincluded |= h->keyinclude[i] >= 0;
				*a = (Bm25aCall) {.p = {h, h->kkey, h->knull, h->keyinclude, h->keytype}};
			} else if (sub == 1) {
				ExprContext *ec = h->node->ss.ps.ps_ExprContext;
				MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
				int i = (int) a->i[1];
				h->kkey[i] = ExecEvalExpr(h->keyexpr[i], ec, &h->knull[i]);
				MemoryContextSwitchTo(old);
			} else if (sub == 2) {
				KeyRow *ra = a->p[2], *rb = a->p[3];
				MemoryContext old = MemoryContextSwitchTo(h->node->ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
				a->i[1] = csc_key_cmp(h, ra ? ra->key : h->kkey, ra ? ra->isnull : h->knull, rb->key, rb->isnull);
				MemoryContextSwitchTo(old);
			} else if (sub == 3) {
				MemoryContext old = MemoryContextSwitchTo(h->hd.kcx);
				KeyRow *r = palloc(sizeof(KeyRow) + h->hd.nkeys * (sizeof(Datum) + sizeof(bool)));
				sift_key_to_tid(a->u[0], &r->tid);
				r->key = (Datum *) (r + 1);
				r->isnull = (bool *) (r->key + h->hd.nkeys);
				for (int i = 0; i < h->hd.nkeys; i++) {
					r->isnull[i] = h->knull[i];
					r->key[i] = h->knull[i] ? 0 : datumCopy(h->kkey[i], h->keybyval[i], h->keylen[i]);
					if (!h->keybyval[i] && !r->isnull[i])
						h->kbytes += GetMemoryChunkSpace(DatumGetPointer(r->key[i]));
				}
				MemoryContextSwitchTo(old);
				sift_budget_check(a->u[1] * SIFT_KEYED_ROW_BYTES(h->hd.nkeys) + h->kbytes, work_mem, "a search ordered by keys and score", "work_mem", "add a LIMIT, or order by fewer matches");
				a->p[5] = r;
			} else if (sub == 4) {
				KeyRow *r = a->p[2];
				for (int i = 0; i < h->hd.nkeys; i++)
					if (!h->keybyval[i] && !r->isnull[i]) {
						h->kbytes -= GetMemoryChunkSpace(DatumGetPointer(r->key[i]));
						pfree(DatumGetPointer(r->key[i]));
					}
				pfree(r);
			} else if (sub == 11) {
				ItemPointerData tid;
				float4 sc = 0;
				if ((a->b[0] = sift_rank_next(h->hd.rank, &tid, &sc))) {
					a->u[0] = sift_key_from_tid(&tid);
					a->f[0] = sc;
				}
			}
		} else if (op == 24) {
			if (a->i[0] == 1) {
				CScanPg *h = a->p[0];
				h->hd.heapslot = a->p[1];
				h->loadslot = a->p[2];
				h->rowslot = a->p[3];
				h->hd.cxt = a->p[4];
			} else {
				CustomScanState *n = a->p[0];
				EState *es = a->p[1];
				CustomScan *cs = (CustomScan *) n->ss.ps.plan;
				CScanPg *h = palloc0(sizeof(CScanPg));
				List *ds = ExecInitExprList(list_nth_node(List, cs->custom_exprs, 0), &n->ss.ps), *qs = ExecInitExprList(list_nth_node(List, cs->custom_exprs, 1), &n->ss.ps), *sec = list_nth_node(List, cs->custom_exprs, 2);
				int nc = Max(list_length(ds), 1);
				bool need_max = false;
				sift_tupdesc_finalize(a->p[2]);
				*h = (CScanPg) {.hd = {.heap = n->ss.ss_currentRelation, .quals = ExecInitQual(list_concat_copy(sec, list_nth_node(List, cs->custom_exprs, 3)), &n->ss.ps)}, .node = n, .secure_expr = ExecInitQual(sec, &n->ss.ps), .cuts = ExecInitQual(list_nth_node(List, cs->custom_exprs, 4), &n->ss.ps), .nclause = list_length(ds), .fb_doc = palloc0(nc * sizeof(ExprState *)), .fb_query = palloc0(nc * sizeof(ExprState *)), .fb_any = palloc0(nc * sizeof(bool)), .fb_index = palloc0(nc * sizeof(Oid)), .fb_an = palloc0(nc * sizeof(SiftAnalyzer *)), .fb_q = palloc0(nc * sizeof(SiftQuery *))};
				for (int i = 0; i < h->nclause; i++) {
					h->fb_doc[i] = list_nth(ds, i);
					h->fb_query[i] = list_nth(qs, i);
					h->fb_any[i] = list_nth_int(linitial(cs->custom_private), i);
					h->fb_index[i] = list_nth_oid(lsecond(cs->custom_private), i);
				}
				bm25a_csc_init_cols(h, cs, 0);
				for (int i = 0; i < h->hd.ncols; i++)
					need_max |= h->col[i].kind == COL_MAX_SCORE;
				*a = (Bm25aCall) {.p = {h, h->hd.heap, &es->es_tupleTable, es->es_query_cxt, es->es_snapshot, (void *) &TTSOpsMinimalTuple}, .i = {0, h->nclause}, .b = {need_max}};
			}
		} else if (op == 25) {
			if (a->i[0] == -1) {
				const SiftOptions *o = sift_index_options(a->p[0]);
				a->f[0] = (float4) o->k1;
				a->f[1] = (float4) o->b;
			} else if (a->i[0] == -2) {
				CScanPg *h = a->p[0];
				h->fb_an[a->i[1]] = a->p[1];
				h->fb_q[a->i[1]] = a->p[2];
			} else {
				CScanPg *h = a->p[0];
				bool isn;
				Datum d = ExecEvalExprSwitchContext(h->fb_query[a->i[0]], h->node->ss.ps.ps_ExprContext, &isn);
				*a = (Bm25aCall) {.p = {h, h->hd.cxt}, .u = {(uint64) d, h->fb_index[a->i[0]]}, .b = {isn, h->fb_any[a->i[0]]}};
			}
		} else if (op == 26) {
			CScanPg *h = a->p[0];
			int sub = (int) a->i[0];
			ExprContext *ec = h->node->ss.ps.ps_ExprContext;
			a->b[1] = false;
			a->p[1] = NULL;
			if (sub == 0) {
				if (a->b[0]) {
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
					if (a->b[0] && ExecQual((ExprState *) h->hd.quals, ec)) {
						ExecClearTuple(h->rowslot);
						h->rowslot->tts_values[0] = ItemPointerGetDatum(&h->loadslot->tts_tid);
						h->rowslot->tts_isnull[0] = false;
						tuplestore_puttupleslot(h->fb_rows, ExecStoreVirtualTuple(h->rowslot));
					}
					a->b[1] = true;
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
				Datum d = ExecEvalExprSwitchContext(h->fb_doc[a->i[1]], ec, &isn);
				*a = (Bm25aCall) {.p = {h, ec->ecxt_per_tuple_memory, h->fb_an[a->i[1]]}, .u = {(uint64) d}, .b = {false, !isn}};
			} else if (sub == 4 && h->fb_rows && tuplestore_gettupleslot(h->fb_rows, true, false, h->rowslot)) {
				bool isn;
				ItemPointerData tid = *DatumGetItemPointer(slot_getattr(h->rowslot, 1, &isn));
				TupleTableSlot *sv = h->hd.heapslot;
				SIFT_INVARIANT(table_tuple_fetch_row_version(h->hd.heap, &tid, h->node->ss.ps.state->es_snapshot, h->loadslot), "sift: the score scan lost a row it kept");
				h->hd.heapslot = h->loadslot;
				ResetExprContext(ec);
				ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
				h->hd.heapslot = sv;
				a->b[1] = true;
			} else if (sub == 5 || sub == 7 || sub == 8) {
				Tuplestorestate *rows = h->fb_rows;
				if (sub != 5)
					h->fb_rows = NULL;
				*a = (Bm25aCall) {.p = {h, rows, h->hd.cxt, h->rowslot}};
			} else if (sub == 6) {
				TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
				for (int i = 0; i < h->hd.ncols; i++)
					if (h->col[i].kind == COL_SCORE || h->col[i].kind == COL_MAX_SCORE)
						sl->tts_values[i] = sift_f4_datum((float4) a->f[h->col[i].kind == COL_SCORE ? 0 : 1]);
				a->p[1] = (a->b[1] = ExecQual(h->cuts, ec)) ? sl : NULL;
			} else if (sub == 9)
				ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
		} else if (op == 27) {
			RelOptInfo *rel = a->p[1];
			int n = 0;
			foreach_node(RestrictInfo, ri, (List *) a->p[4]) {
				if (n < (int) a->i[0]) {
					((Index *) a->p[5])[n] = ri->security_level;
					((bool *) a->p[6])[n] = ri->pseudoconstant;
					((bool *) a->p[7])[n] = reads_score_of((Node *) ri->clause, rel->relid);
				}
				n++;
			}
			a->i[1] = n;
			a->u[0] = ((PlannerInfo *) a->p[0])->qual_security_level;
		} else if (op == 28) {
			RelOptInfo *rel = a->p[0];
			Node *c = (Node *) list_nth_node(RestrictInfo, a->p[1], (int) a->i[0])->clause, *doc = NULL, *q = NULL;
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
			*a = (Bm25aCall) {.p = {rel, a->p[1], c, doc, q, os, fs}, .u = {ix}, .i = {0, k}, .b = {m, ia}};
		} else if (op == 35) {
			RelOptInfo *rel = a->p[1];
			ScoreRefs refs = {rel->relid, score_exprs(a->p[0], rel)};
			score_walker(a->p[6], &refs);
			*a = (Bm25aCall) {.p = {0, 0, 0, 0, rel->reltarget->exprs, refs.found}, .i = {rel->relid}};
		} else if (op == 36) {
			CustomScan *cs = makeNode(CustomScan);
			*cs = (CustomScan) {.scan = {.plan = {.type = T_CustomScan, .targetlist = score_outputs(a->p[0], a->p[1], a->p[3])}, .scanrelid = ((RelOptInfo *) a->p[1])->relid}, .flags = ((CustomPath *) a->p[2])->flags, .custom_scan_tlist = a->p[4], .custom_private = list_make2(a->p[5], a->p[6]), .methods = &sift_fallback_plan_methods};
			a->p[0] = &cs->scan.plan;
		} else if (op == 37)
			((CustomScan *) a->p[0])->custom_exprs = list_make5(a->p[1], a->p[2], a->p[3], a->p[4], a->p[5]);
		else if (op == 29) {
			RelOptInfo *rel = a->p[1];
			Path seq = {.parent = rel, .pathtarget = rel->reltarget};
			double ct = cpu_tuple_cost;
			cost_seqscan(&seq, a->p[0], rel, NULL);
			*a = (Bm25aCall) {.f = {seq.total_cost, rel->tuples, rel->rows, cpu_operator_cost}};
			memcpy(&a->u[0], &ct, sizeof(double));
		} else if (op == 30) {
			RelOptInfo *rel = a->p[0];
			CustomPath *cp = makeNode(CustomPath);
			*cp = (CustomPath) {.path = {.type = T_CustomPath, .pathtype = T_CustomScan, .parent = rel, .pathtarget = rel->reltarget, .rows = rel->rows, .startup_cost = a->f[0], .total_cost = a->f[1]}, .flags = CUSTOMPATH_SUPPORT_PROJECTION, .methods = &sift_fallback_path_methods};
			rel->pathlist = list_make1(cp);
			rel->partial_pathlist = NIL;
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_funcs(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			FunctionCallInfo fc = a->p[0];
			Bm25aFuncArgs *o = a->p[1];
			*o = (Bm25aFuncArgs) {.nargs = fc->nargs, .arg0_type = get_fn_expr_argtype(fc->flinfo, 0), .collation = fc->fncollation, .fn_mcxt = fc->flinfo->fn_mcxt, .fn_extra = fc->flinfo->fn_extra, .rsinfo = fc->resultinfo, .arg0_is_const = fc->flinfo->fn_expr && IsA(fc->flinfo->fn_expr, FuncExpr) && list_length(((FuncExpr *) fc->flinfo->fn_expr)->args) >= 1 && IsA(linitial(((FuncExpr *) fc->flinfo->fn_expr)->args), Const)};
			for (int i = 0; i < Min(fc->nargs, 6); i++) {
				o->isnull[i] = fc->args[i].isnull;
				o->vals[i] = fc->args[i].value;
			}
		} else if (op == 1)
			((FunctionCallInfo) a->p[0])->flinfo->fn_extra = a->p[1];
		else if (op == 10) {
			TypeCacheEntry *tc = lookup_type_cache((Oid) a->u[0], TYPECACHE_EQ_OPR_FINFO);
			if (!OidIsValid(tc->eq_opr))
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an equality operator for type %s", format_type_be((Oid) a->u[0]))));
			a->b[0] = DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, (Oid) a->u[1], (Datum) a->u[2], (Datum) a->u[3]));
		} else if (op == 11) {
			const SiftCatalog *cat = sift_catalog();
			Oid fid = (Oid) a->u[0];
			List *args = a->p[0];
			const Query *q = a->p[1];
			a->i[0] = 0;
			if (fid == cat->score_func || fid == cat->max_score_func) {
				const Var *v = linitial(args);
				const RangeTblRef *only = (q && q->jointree && q->jointree->quals && list_length(q->jointree->fromlist) == 1 && IsA(v, Var) && v->varlevelsup == 0 && v->varattno == SelfItemPointerAttributeNumber) ? linitial(q->jointree->fromlist) : NULL;
				const RangeTblEntry *rte = (only && IsA(only, RangeTblRef) && only->rtindex == (int) v->varno && v->varno >= 1 && v->varno <= (Index) list_length(q->rtable)) ? rt_fetch(v->varno, q->rtable) : NULL;
				if (rte && rte->rtekind == RTE_RELATION && rte->tablesample == NULL)
					*a = (Bm25aCall) {.p = {0, 0, q->jointree->quals}, .u = {rte->relid, cat->match_func, cat->match_idx_func}, .i = {1, v->varno}, .b = {rte->inh, fid == cat->max_score_func}};
			} else {
				const Const *qc = list_length(args) >= 2 ? lsecond(args) : NULL, *ic = fid == cat->match_idx_func && list_length(args) == 3 ? lthird(args) : NULL;
				if ((fid == cat->match_func || ic != NULL) && qc && IsA(qc, Const) && qc->consttype == TEXTOID && (!ic || (IsA(ic, Const) && !ic->constisnull && ic->consttype == OIDOID)) && !IsInParallelMode())
					*a = (Bm25aCall) {.u = {qc->constisnull ? 0 : (uint64) qc->constvalue, ic ? DatumGetObjectId(ic->constvalue) : InvalidOid}, .i = {2}, .b = {qc->constisnull}};
			}
		} else if (op == 24) {
			Node *n = a->p[0];
			bool is_and = IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop == AND_EXPR;
			*a = (is_and || IsA(n, List)) ? (Bm25aCall) {.p = {n, is_and ? ((BoolExpr *) n)->args : (List *) n}, .i = {1}} : IsA(n, OpExpr) ? (Bm25aCall) {.p = {n, ((OpExpr *) n)->args}, .u = {((OpExpr *) n)->opfuncid}, .i = {2, 1}} : IsA(n, FuncExpr) ? (Bm25aCall) {.p = {n, ((FuncExpr *) n)->args}, .u = {((FuncExpr *) n)->funcid}, .i = {2, 0}} : (Bm25aCall) {.i = {0}};
		} else if (op == 25)
			a->u[0] = list_nth_oid(a->p[0], (int) a->i[0]);
		else if (op == 12) {
			RelOptInfo *rel = a->p[1];
			int n = 0;
			a->f[0] = rel->tuples;
			if (rel->rtekind == RTE_RELATION && planner_rt_fetch(rel->relid, (PlannerInfo *) a->p[0])->securityQuals == NIL && !rel_secured(a->p[0], rel))
				foreach_node(IndexOptInfo, ii, rel->indexlist)
					if (ii->indpred == NIL && !ii->hypothetical && sift_index_matches_key(ii, a->p[2]) && n < (int) a->i[0])
						((Oid *) a->p[3])[n++] = ii->indexoid;
			a->i[1] = n;
		} else if (op == 13) {
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			Node *other = NULL;
			bool left = false, ok = get_restriction_variable(a->p[0], a->p[1], (int) a->i[0], vd, &other, &left);
			*a = (Bm25aCall) {.p = {0, 0, (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull) ? vd->rel : NULL, (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull) ? vd->var : NULL, (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull) ? DatumGetTextPP(((Const *) other)->constvalue) : NULL, vd}, .b = {ok}};
		} else if (op == 14 && a->p[0]) {
			ReleaseVariableStats(*(VariableStatData *) a->p[0]);
			pfree(a->p[0]);
		} else if (op == 15) {
			Node *req = a->p[0];
			const SiftCatalog *cat = sift_catalog();
			if (IsA(req, SupportRequestSimplify)) {
				SupportRequestSimplify *r = (SupportRequestSimplify *) req;
				*(Bm25aSupportInfo *) a->p[1] = (Bm25aSupportInfo) {.kind = 1, .funcid = r->fcall->funcid, .is_match_func = r->fcall->funcid == cat->match_func, .has_root = r->root != NULL, .root = r->root, .arg0 = list_length(r->fcall->args) >= 1 ? linitial(r->fcall->args) : NULL};
			} else if (IsA(req, SupportRequestIndexCondition)) {
				SupportRequestIndexCondition *r = (SupportRequestIndexCondition *) req;
				List *args = ((FuncExpr *) r->node)->args;
				bool c2 = list_length(args) >= 3 && IsA(lthird(args), Const);
				*(Bm25aSupportInfo *) a->p[1] = (Bm25aSupportInfo) {.kind = 2, .funcid = r->funcid, .is_match_func = r->funcid == cat->match_func, .is_match_idx_func = r->funcid == cat->match_idx_func, .idx_matches_am_single = r->index->relam == cat->am && r->index->nkeycolumns == 1 && r->indexarg == 0, .idx_oid = r->index->indexoid, .idx_collation = r->indexcollation, .arg2_is_const = c2, .arg2_oid = c2 ? DatumGetObjectId(((Const *) lthird(args))->constvalue) : InvalidOid};
			} else if (IsA(req, SupportRequestSelectivity)) {
				SupportRequestSelectivity *r = (SupportRequestSelectivity *) req;
				Node *q = list_length(r->args) >= 2 ? lsecond(r->args) : NULL, *i3 = list_length(r->args) >= 3 ? lthird(r->args) : NULL;
				bool c2 = i3 && IsA(i3, Const);
				*(Bm25aSupportInfo *) a->p[1] = (Bm25aSupportInfo) {.kind = 3, .funcid = r->funcid, .is_match_idx_func = r->funcid == cat->match_idx_func, .is_join = r->is_join, .root = r->root, .var_relid = r->varRelid, .arg1_is_nonnull_const = q && IsA(q, Const) && !((Const *) q)->constisnull, .arg2_is_const = c2, .arg2_oid = c2 ? DatumGetObjectId(((Const *) i3)->constvalue) : InvalidOid};
			} else
				memset(a->p[1], 0, sizeof(Bm25aSupportInfo));
		} else if (op == 16) {
			PlannerInfo *root = a->p[0];
			int relid;
			a->b[0] = bms_get_singleton_member(pull_varnos(root, a->p[1]), &relid) && rt_fetch(relid, root->parse->rtable)->rtekind == RTE_RELATION;
			if (a->b[0])
				*a = (Bm25aCall) {.u = {rt_fetch(relid, root->parse->rtable)->relid, sift_catalog()->am}, .i = {relid}, .b = {true}};
		} else if (op == 17) {
			SupportRequestSimplify *r = a->p[0];
			*a = (Bm25aCall) {.p = {r, r->fcall->args}, .u = {sift_catalog()->match_idx_func, r->fcall->inputcollid}};
		} else if (op == 18) {
			SupportRequestIndexCondition *r = a->p[0];
			List *args = ((FuncExpr *) r->node)->args;
			r->lossy = false;
			*a = (Bm25aCall) {.p = {r, linitial(args), lsecond(args)}, .u = {sift_catalog()->match_op, r->indexcollation}};
		} else if (op == 19) {
			SupportRequestSelectivity *r = a->p[0];
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			examine_variable(r->root, linitial(r->args), r->varRelid, vd);
			*a = (Bm25aCall) {.p = {r, vd->rel, vd->var, DatumGetTextPP(((Const *) lsecond(r->args))->constvalue), vd}};
		} else if (op == 20)
			((SupportRequestSelectivity *) a->p[0])->selectivity = a->f[0];
		else if (op == 21) {
			ReturnSetInfo *rs = (ReturnSetInfo *) ((FunctionCallInfo) a->p[0])->resultinfo;
			InitMaterializedSRF(a->p[0], 0);
			*a = (Bm25aCall) {.p = {a->p[0], rs->setResult, rs->setDesc, (void *) SIFT_MODULE_VERSION, (void *) PG_VERSION, (void *) SIFT_LZ4_VER, (void *) SIFT_ZSTD_VER, (void *) SIFT_ASSERTS_STR}};
		} else if (op == 22) {
			int n = 0;
			foreach_oid(oid, RelationGetIndexList((Relation) a->p[0]))
				if (n < (int) a->i[0])
					((Oid *) a->p[1])[n++] = oid;
			a->i[1] = n;
		} else if (op == 23) {
			Relation idx = a->p[0];
			for (int k = 0; k < idx->rd_index->indnkeyatts; k++)
				((int *) a->p[1])[k] = idx->rd_index->indkey.values[k];
			a->p[2] = RelationGetIndexExpressions(idx);
		}
	} SIFT_HOST_CATCH();
	return st;
}
