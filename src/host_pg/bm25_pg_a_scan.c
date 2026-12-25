/*
 * host_pg/bm25_pg_a_scan.c - Thin PG leaf primitives & CustomScan/Fallback
 * trampolines for BM25 CustomScan, Keyed, and Score Fallback (Rust `pg_a::{cscan*,fallback}`).
 */
#include "host_pg/bm25_pg_a_scan.h"
#include <math.h>
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/tidbitmap.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"
#include "utils/array.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/sortsupport.h"
#include "utils/tuplestore.h"
#include "agg/cscan.h"
#include "bm25/cscan/int.h"
#include "bm25/doc.h"
#include "bm25/eval/int.h"
#include "bm25/planner/int.h"
#include "bm25/planner/planner.h"
#include "bm25/score_fallback.h"
#include "bm25/semi_cache.h"
#include "bm25/segment/segment.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/explain.h"
#include "core/f1/store/store.h"
#include "core/float4.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/sql.h"
#include "table/dispatch.h"

extern SiftStatus sift_rs_bm25a_cscan_begin(CustomScanState *, EState *, int, void **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_exec(CustomScanState *, void *, TupleTableSlot **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_end(CustomScanState *, void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_rescan(CustomScanState *, void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_explain(CustomScanState *, void *, List *, ExplainState *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_cscan_dsm(int, CustomScanState *, void *, void *, void *, Size *, SiftErrBuf *);

static void csc_begin(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_begin(n, e, f, &((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static TupleTableSlot *csc_exec(CustomScanState *n)
{
	TupleTableSlot *s = NULL;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_exec(n, ((Bm25aWrapState *) n)->rs, &s, &_sift_eb));
	return s;
}
static void csc_end(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_end(n, ((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static void csc_rescan(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_rescan(n, ((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static void csc_explain(CustomScanState *n, List *a, ExplainState *e) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_explain(n, ((Bm25aWrapState *) n)->rs, a, e, &_sift_eb)); }
static Size csc_est_dsm(CustomScanState *n, ParallelContext *p)
{
	Size sz = 0;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(0, n, ((Bm25aWrapState *) n)->rs, p, NULL, &sz, &_sift_eb));
	return sz;
}
static void csc_init_dsm(CustomScanState *n, ParallelContext *p, void *c) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(1, n, ((Bm25aWrapState *) n)->rs, p, c, NULL, &_sift_eb)); }
static void csc_reinit_dsm(CustomScanState *n, ParallelContext *p, void *c) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(2, n, ((Bm25aWrapState *) n)->rs, p, c, NULL, &_sift_eb)); }
static void csc_init_wkr(CustomScanState *n, shm_toc *t, void *c) { SIFT_RS_CALL(NULL, sift_rs_bm25a_cscan_dsm(3, n, ((Bm25aWrapState *) n)->rs, t, c, NULL, &_sift_eb)); }
static const CustomExecMethods bm25a_cscan_methods = {"Sift BM25 Search", csc_begin, csc_exec, csc_end, csc_rescan, NULL, NULL, csc_est_dsm, csc_init_dsm, csc_reinit_dsm, csc_init_wkr, NULL, csc_explain};
Node *sift_create_scan_state(CustomScan *cscan) { return sift_cscan_create_state(sizeof(Bm25aWrapState), &bm25a_cscan_methods, cscan, NULL); }

/* ---- CScan / Keyed / Fallback helpers ---- */

void bm25a_csc_init_cols(CScanPg *h, CustomScan *cs, int mode)
{
	int i = 0;
	h->ncols = list_length(cs->custom_scan_tlist);
	h->col = palloc0(Max(h->ncols, 1) * sizeof(SiftCol));
	foreach_node(TargetEntry, te, cs->custom_scan_tlist)
	{
		Node *e = (Node *) te->expr;
		bool is_max;
		while (IsA(e, RelabelType))
			e = (Node *) ((RelabelType *) e)->arg;
		if (IsA(e, Var))
		{
			h->col[i] = (SiftCol) {COL_VAR, ((Var *) e)->varattno, -1};
			if (mode == SIFT_MODE_COUNT)
				for (int g = 0; g < h->ngcols; g++)
					if (h->gattno[g] == h->col[i].attno)
						h->col[i].gidx = g;
		}
		else if (IsA(e, Aggref))
			h->col[i].kind = COL_COUNT;
		else if (sift_is_score_expr(e, cs->scan.scanrelid, &is_max))
			h->col[i].kind = is_max ? COL_MAX_SCORE : COL_SCORE;
		i++;
	}
}

TupleTableSlot *bm25a_csc_fill_slot(CScanPg *h, float4 sc, float4 max_sc)
{
	TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
	ExecClearTuple(sl);
	for (int i = 0; i < h->ncols; i++)
	{
		const SiftCol *c = &h->col[i];
		sl->tts_isnull[i] = false;
		if (c->kind == COL_VAR)
			sl->tts_values[i] = c->attno > 0 ? sift_tbl_slot_getattr(h->heap, h->heapslot, c->attno, &sl->tts_isnull[i]) : c->attno == 0 ? ExecFetchSlotHeapTupleDatum(h->heapslot) : slot_getsysattr(h->heapslot, c->attno, &sl->tts_isnull[i]);
		else if (c->kind == COL_SCORE)
			sl->tts_values[i] = sift_f4_datum(sc);
		else if (c->kind == COL_MAX_SCORE)
			sl->tts_values[i] = sift_f4_datum(max_sc);
	}
	return ExecStoreVirtualTuple(sl);
}

static text *csc_index_text(CScanPg *h)
{
	EState *es = h->node->ss.ps.state;
	ResetPerTupleExprContext(es);
	return sift_bm25_slot_doc(h->heap, h->index, h->iinfo, h->heapslot, es);
}

bool bm25a_csc_ranked_vis(CScanPg *h, ItemPointer tid)
{
	bool ag = false, ad = false;
	h->vis.heap_checks++;
	if (table_index_fetch_tuple(h->vis.fetch, tid, h->vis.snapshot, h->heapslot, &ag, &ad))
		return true;
	if (ad && h->rank)
		sift_rank_dead_tid(h->rank, tid);
	return false;
}

static SiftQuery *csc_op_query(SiftIndexState *st, Datum d, bool any)
{
	if (!any)
	{
		text *q = DatumGetTextPP(d);
		return sift_state_query(st, VARDATA_ANY(q), VARSIZE_ANY_EXHDR(q));
	}
	else
	{
		ArrayType *arr = DatumGetArrayTypeP(d);
		Datum *es;
		bool *ns;
		int n, m = 0;
		text **ts;
		deconstruct_array(arr, ARR_ELEMTYPE(arr), -1, false, TYPALIGN_INT, &es, &ns, &n);
		ts = palloc(Max(n, 1) * sizeof(text *));
		for (int i = 0; i < n; i++)
			if (!ns[i])
				ts[m++] = DatumGetTextPP(es[i]);
		return m > 0 ? sift_state_query_any(st, ts, m) : NULL;
	}
}

static SiftPlan *csc_bind_queries(CScanPg *h, SiftIndexState *st, int mode, const void *shared)
{
	ExprContext *ec = h->node->ss.ps.ps_ExprContext;
	int n = list_length(h->queries), i = 0, fl = mode == SIFT_MODE_RANKED ? SIFT_BIND_SCORE : 0;
	SiftQuery **qs = palloc(n * sizeof(SiftQuery *));
	foreach_ptr(ExprState, es, h->queries)
	{
		bool isn;
		Datum d = ExecEvalExprSwitchContext(es, ec, &isn);
		if (isn || (qs[i] = csc_op_query(st, d, h->query_any[i])) == NULL)
			return NULL;
		i++;
	}
	return shared ? sift_plan_bind_shared(st, qs, n, fl, shared) : sift_plan_bind(st, qs, n, fl);
}

bool bm25a_csc_verify_kept(void *arg, ItemPointer tid, bool wd, text **doc)
{
	CScanPg *h = arg;
	return !wd || (bm25a_csc_ranked_vis(h, tid) && (*doc = csc_index_text(h)) != NULL);
}

static bool csc_group_verify(void *arg, ItemPointer tid, bool wd, text **doc, int64 *ks, uint8 *nm)
{
	CScanPg *h = arg;
	ExprContext *ec = h->node->ss.ps.ps_ExprContext;
	uint8 m = 0;
	if (!bm25a_csc_ranked_vis(h, tid))
		return false;
	if (h->quals)
	{
		ResetExprContext(ec);
		ec->ecxt_scantuple = h->heapslot;
		if (!ExecQual(h->quals, ec))
			return false;
	}
	if (wd && (*doc = csc_index_text(h)) == NULL)
		return false;
	for (int i = 0; i < h->ngcols; i++)
	{
		bool isn;
		Datum d = sift_tbl_slot_getattr(h->heap, h->heapslot, h->gattno[i], &isn);
		ks[i] = isn ? 0 : sift_attr_datum(h->gtype[i], d);
		if (isn)
			m |= (uint8) (1U << i);
	}
	*nm = m;
	return true;
}

static TupleTableSlot *csc_exec_tramp(ScanState *s) { return ((Bm25aWrapState *) s)->next_cb(((Bm25aWrapState *) s)->rs); }
static bool csc_recheck(ScanState *s, TupleTableSlot *sl) { return true; }

SiftStatus bm25a_cscan_exec_leaf_try(CustomScanState *node, Oid idxoid, CScanPg *h, TupleTableSlot *(*ncb) (void *), TupleTableSlot *(*ecb) (void *), bool *epq_out, TupleTableSlot **sl_out, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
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
		if (idxoid)
		{
			sift_errctx_pop(&ctx);
			if (TupIsNull(*sl_out))
			{
				SiftMemTracker tr;
				sift_mem_init_sub(&tr, "bm25_search", h->cxt, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1));
				sift_mem_assert_within(&tr);
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

static SiftFilter *csc_run_bitmap(CScanPg *h)
{
	MemoryContext old = MemoryContextSwitchTo(h->node->ss.ps.state->es_query_cxt);
	TIDBitmap *tbm = (TIDBitmap *) MultiExecProcNode(h->bitmap);
	SiftFilter *f;
	MemoryContextSwitchTo(old);
	f = sift_filter_build(tbm, (Size) work_mem * 1024, h->cxt);
	tbm_free(tbm);
	return f;
}

SiftStatus bm25a_cscan_start_op_try(int op, CScanPg *h, int mode, int64 k, bool ties, int nkeys, bool need_max, bool (*vcb) (void *, ItemPointer, bool, text **), void *varg, bool *empty_io, bool *nh_out, float4 *ms_out, double *pd_out, Bm25aScanStats *st_out, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			if (!h->par.sh)
				h->filter = csc_run_bitmap(h);
			else if (sift_par_filter_claim(&h->par))
			{
				h->filter = csc_run_bitmap(h);
				sift_par_filter_publish(&h->par, h->filter);
			}
			else
				h->filter = sift_par_filter_attach(&h->par, h->cxt);
			*empty_io = sift_filter_empty(h->filter);
		}
		else if (op == 1)
		{
			MemoryContext old = MemoryContextSwitchTo(h->cxt);
			Size len;
			const void *sh = h->par.sh ? sift_par_get_bind(&h->par, &len) : NULL;
			pgstat_count_index_scan(h->index);
			h->st = sift_state_open_dir(h->index, h->cxt, sh ? sift_shared_dir(sh) : NULL);
			sift_quarantine_net(h->index, h->st->dir->meta.flags);
			h->plan = csc_bind_queries(h, h->st, mode, mode == SIFT_MODE_RANKED ? sh : NULL);
			*empty_io = h->plan == NULL;
			MemoryContextSwitchTo(old);
		}
		else if (op == 3 && h->plan && h->nattr > 0)
		{
			MemoryContext old = MemoryContextSwitchTo(h->cxt);
			SiftAttrTest *at = h->attr;
			int nat = h->nattr;
			if (h->attr_param)
			{
				ExprContext *ec = h->node->ss.ps.ps_ExprContext;
				int m = 0;
				at = palloc(h->nattr * sizeof(SiftAttrTest));
				for (int i = 0; i < h->nattr; i++)
				{
					SiftAttrTest t = h->attr[i];
					if (i < h->nattr_base && h->attr_param[i])
					{
						bool isn;
						Datum d = ExecEvalExprSwitchContext(h->attr_param[i], ec, &isn);
						if (t.op == SIFT_AT_IN || t.op == SIFT_AT_NOT_IN)
						{
							int64 *set = NULL;
							bool an = false;
							int kk = isn ? 0 : sift_attr_array_set(d, (int) sift_limit(semi_set, SIFT_SEMI_MAX_SET), &set, &an);
							if (isn || (t.op == SIFT_AT_IN && kk == 0) || (t.op == SIFT_AT_NOT_IN && an))
							{
								if (set)
									pfree(set);
								*empty_io = true;
								break;
							}
							if (t.op == SIFT_AT_NOT_IN && kk == 0)
								continue;
							t.set = set;
							t.nset = kk;
						}
						else
						{
							if (isn)
							{
								*empty_io = true;
								break;
							}
							t.v = sift_attr_datum(h->attr_ptype[i], d);
						}
					}
					at[m++] = t;
				}
				nat = m;
			}
			if (!*empty_io && nat > 0)
				sift_plan_set_attrs(h->plan, at, nat);
			MemoryContextSwitchTo(old);
		}
		else if (op == 4)
		{
			MemoryContext old = MemoryContextSwitchTo(h->cxt);
			sift_vis_begin(&h->vis, h->heap, h->node->ss.ps.state->es_snapshot, h->index, sift_plan_dir_version(h->plan));
			h->vis_open = true;
			h->vcb = vcb;
			h->varg = varg;
			*nh_out = h->ncols > 0 || h->quals != NULL || sift_plan_recheck_needed(h->plan);
			if (mode == SIFT_MODE_RANKED && nkeys == 0)
			{
				if (h->filter)
					sift_plan_set_filter(h->plan, h->filter);
				h->rank = sift_rank_begin(h->plan, k, vcb, varg);
				if (ties)
					sift_rank_ties(h->rank);
				if (h->group_floor)
					sift_rank_group_floor(h->rank, h->group_floor);
				if (h->par.sh)
					sift_rank_parallel(h->rank, &h->par);
				if (need_max)
					*ms_out = sift_rank_max_score(h->rank);
			}
			else if (mode == SIFT_MODE_UNORDERED)
			{
				h->it = sift_iter_begin(h->plan);
				if (h->par.sh)
					sift_iter_ranges(h->it, sift_par_next_range, &h->par);
			}
			MemoryContextSwitchTo(old);
		}
		else if (op == 5)
		{
			const SiftPlanStats *ps = h->plan ? sift_plan_stats(h->plan) : NULL;
			*st_out = (Bm25aScanStats) {ps != NULL, ps ? ps->searches : 0, ps ? ps->sb_scanned : 0, ps ? ps->blocks_scored : 0, ps ? ps->blocks_skipped : 0, ps ? ps->candidates : 0, ps ? ps->verified : 0, h->vis_open ? h->vis.heap_checks : 0, h->vis_open ? h->vis.heap_pages : 0, h->filter != NULL, h->filter ? h->filter->nsb : 0, h->filter ? h->filter->exact_pages : 0, h->filter ? h->filter->lossy_pages : 0};
			if (h->rank)
				sift_rank_end(h->rank);
			if (h->it)
				sift_iter_end(h->it);
			if (h->vis_open)
				sift_vis_end(&h->vis);
			if (h->st)
				sift_state_close(h->st);
			h->rank = NULL;
			h->it = NULL;
			h->st = NULL;
			h->plan = NULL;
			h->filter = NULL;
			h->vis_open = false;
			h->ahead_pos = h->ahead_n = 0;
			h->ahead_blk = 0;
			h->ahead_done = false;
			MemoryContextReset(h->cxt);
			h->kcx = NULL;
		}
		else if (op == 6)
			*pd_out = sift_plan_docs(h->plan);
		else if (op == 7)
		{
			if (h->it)
				sift_iter_end(h->it);
			h->it = NULL;
			h->ahead_pos = h->ahead_n = 0;
			h->ahead_blk = 0;
			h->ahead_done = false;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

static char *csc_and_text(List *es, List *dc)
{
	StringInfoData b;
	initStringInfo(&b);
	foreach_ptr(Node, e, es)
		appendStringInfo(&b, "%s%s", b.len ? " AND " : "", deparse_expression(e, dc, false, false));
	return b.data;
}

SiftStatus bm25a_leaf_cscan(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			CustomScanState *n = a->p[0];
			EState *es = a->p[1];
			int ef = (int) a->i[0];
			CustomScan *cs = (CustomScan *) n->ss.ps.plan;
			Bm25aCScanPlanInfo *o = a->p[2];
			CScanPg *h = palloc0(sizeof(CScanPg));
			int grp = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GROUP))->constvalue);
			List *flat = list_nth_node(List, cs->custom_private, SIFT_PRIV_ATTR);
			List *ap = list_length(cs->custom_exprs) > SIFT_EXPR_ATTR_PARAMS ? list_nth_node(List, cs->custom_exprs, SIFT_EXPR_ATTR_PARAMS) : NIL;
			List *keys = lfourth_node(List, cs->custom_exprs), *kops = list_nth_node(List, cs->custom_private, SIFT_PRIV_KEYOPS);
			h->node = n;
			memset(o, 0, sizeof(*o));
			o->indexoid = DatumGetObjectId(((Const *) list_nth(cs->custom_private, SIFT_PRIV_INDEX_OID))->constvalue);
			o->mode = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_MODE))->constvalue);
			o->k = DatumGetInt64(((Const *) list_nth(cs->custom_private, SIFT_PRIV_K))->constvalue);
			o->late_rows = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_LATE))->constvalue);
			o->heapoid = DatumGetObjectId(((Const *) list_nth(cs->custom_private, SIFT_PRIV_HEAP_OID))->constvalue);
			o->gate = DatumGetFloat8(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GATE))->constvalue);
			o->gate_to = DatumGetFloat8(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GATE_TO))->constvalue);
			o->ties = DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_TIES))->constvalue) != 0;
			o->group_id = grp;
			o->secure = list_length(cs->custom_exprs) > SIFT_EXPR_SECURE;
			o->explain_only = (ef & EXEC_FLAG_EXPLAIN_ONLY) != 0;
			h->queries = ExecInitExprList(linitial_node(List, cs->custom_exprs), &n->ss.ps);
			h->query_any = palloc(Max(list_length(h->queries), 1) * sizeof(bool));
			foreach_ptr(Node, qn, linitial_node(List, cs->custom_exprs))
				h->query_any[foreach_current_index(qn)] = OidIsValid(get_element_type(exprType(qn)));
			h->quals = o->mode == SIFT_MODE_COUNT ? ExecPrepareQual(list_nth_node(List, cs->custom_private, SIFT_NPRIV), es) : ExecInitQual(lsecond_node(List, cs->custom_exprs), &n->ss.ps);
			h->cuts = ExecInitQual(list_nth_node(List, cs->custom_exprs, 4), &n->ss.ps);
			if (flat != NIL)
			{
				int nt = list_length(flat) / 5, na = 0;
				bool hp = false;
				ListCell *lc = list_head(flat);
				h->attr = palloc0(nt * sizeof(SiftAttrTest));
				if (ap != NIL)
				{
					h->attr_param = palloc0(nt * sizeof(ExprState *));
					h->attr_ptype = palloc0(nt * sizeof(Oid));
				}
				while (lc)
				{
					SiftAttrTest *t = &h->attr[na];
					Const *bl;
					int pi;
					t->col = (int) DatumGetInt64(((Const *) lfirst(lc))->constvalue);
					lc = lnext(flat, lc);
					t->op = (int) DatumGetInt64(((Const *) lfirst(lc))->constvalue);
					lc = lnext(flat, lc);
					t->v = DatumGetInt64(((Const *) lfirst(lc))->constvalue);
					lc = lnext(flat, lc);
					bl = (Const *) lfirst(lc);
					lc = lnext(flat, lc);
					pi = (int) DatumGetInt64(((Const *) lfirst(lc))->constvalue);
					lc = lnext(flat, lc);
					if (pi >= 0)
					{
						Node *pe = list_nth(ap, pi);
						Oid pt = exprType(pe);
						h->attr_param[na] = ExecInitExpr((Expr *) pe, &n->ss.ps);
						h->attr_ptype[na] = (t->op == SIFT_AT_IN || t->op == SIFT_AT_NOT_IN) ? get_element_type(pt) : pt;
						hp = true;
					}
					else if (!bl->constisnull)
					{
						bytea *b = DatumGetByteaPP(bl->constvalue);
						Size ln = VARSIZE_ANY_EXHDR(b);
						t->nset = (int) (ln / sizeof(int64));
						t->set = memcpy(palloc(ln), VARDATA_ANY(b), ln);
					}
					na++;
				}
				if (!hp)
					h->attr_param = NULL;
				h->nattr = h->nattr_base = na;
			}
			h->semi = list_nth_node(List, cs->custom_private, SIFT_PRIV_SEMI);
			if (grp != 0 && !o->explain_only)
			{
				ParamExecData *pe = &es->es_param_exec_vals[grp - 1];
				if (!DatumGetPointer(pe->value))
				{
					pe->value = PointerGetDatum(MemoryContextAlloc(es->es_query_cxt, sizeof(float4)));
					*(float4 *) DatumGetPointer(pe->value) = -INFINITY;
				}
				h->group_floor = (float4 *) DatumGetPointer(pe->value);
			}
			a->i[2] = 0;
			if (o->k == 0 && !o->explain_only)
			{
				List *lm = ExecInitExprList(lthird_node(List, cs->custom_exprs), &n->ss.ps);
				a->i[2] = list_length(lm);
				foreach_ptr(ExprState, le, lm)
				{
					int i = foreach_current_index(le);
					((int64 *) a->p[4])[i] = DatumGetInt64(ExecEvalExprSwitchContext(le, n->ss.ps.ps_ExprContext, &((bool *) a->p[5])[i]));
				}
			}
			h->heap = n->ss.ss_currentRelation;
			if (!h->heap)
			{
				h->heap = table_open(o->heapoid, AccessShareLock);
				h->heap_opened = true;
			}
			h->index = index_open(o->indexoid, AccessShareLock);
			h->iinfo = BuildIndexInfo(h->index);
			h->heapslot = table_slot_create(h->heap, &es->es_tupleTable);
			h->cxt = sift_mem_allocset_create(es->es_query_cxt, "sift scan");
			h->tmpcx = sift_mem_allocset_create(es->es_query_cxt, "sift recheck");
			if (o->mode == SIFT_MODE_COUNT)
			{
				List *gl = list_nth_node(List, cs->custom_private, SIFT_NPRIV + 1);
				for (ListCell *lc = list_head(gl); lc;)
				{
					int gi = h->ngcols++;
					h->gcol[gi] = DatumGetInt32(((Const *) lfirst(lc))->constvalue);
					lc = lnext(gl, lc);
					h->gattno[gi] = (AttrNumber) DatumGetInt32(((Const *) lfirst(lc))->constvalue);
					lc = lnext(gl, lc);
					h->gtype[gi] = DatumGetObjectId(((Const *) lfirst(lc))->constvalue);
					lc = lnext(gl, lc);
				}
			}
			bm25a_csc_init_cols(h, cs, o->mode);
			h->nkeys = list_length(keys);
			if (h->nkeys > 0)
			{
				int nk = IndexRelationGetNumberOfKeyAttributes(h->index), ni = Min(IndexRelationGetNumberOfAttributes(h->index) - nk, SIFT_ATTR_MAXCOLS), i = 0;
				h->keyexpr = palloc(h->nkeys * sizeof(ExprState *));
				h->keysort = palloc0(h->nkeys * sizeof(SortSupportData));
				h->keylen = palloc(h->nkeys * sizeof(int16));
				h->keytype = palloc(h->nkeys * sizeof(Oid));
				h->keyinclude = palloc(h->nkeys * sizeof(int));
				h->keybyval = palloc(h->nkeys * sizeof(bool));
				foreach_ptr(Expr, ke, keys)
				{
					Var *v = IsA(ke, Var) ? (Var *) ke : NULL;
					SortSupport ss = &h->keysort[i];
					h->keyexpr[i] = ExecInitExpr(ke, &n->ss.ps);
					h->keytype[i] = exprType((Node *) ke);
					h->keyinclude[i] = -1;
					if (v && v->varno == INDEX_VAR && v->varattno > 0 && h->col[v->varattno - 1].kind == COL_VAR)
						for (int c = 0; c < ni; c++)
							if (h->index->rd_index->indkey.values[nk + c] == h->col[v->varattno - 1].attno)
								h->keyinclude[i] = c;
					get_typlenbyval(h->keytype[i], &h->keylen[i], &h->keybyval[i]);
					ss->ssup_cxt = CurrentMemoryContext;
					ss->ssup_collation = DatumGetObjectId(list_nth_node(Const, kops, 3 * i + 1)->constvalue);
					ss->ssup_nulls_first = DatumGetBool(list_nth_node(Const, kops, 3 * i + 2)->constvalue);
					PrepareSortSupportFromOrderingOp(DatumGetObjectId(list_nth_node(Const, kops, 3 * i)->constvalue), ss);
					i++;
				}
			}
			foreach_ptr(Plan, ch, cs->custom_plans)
				n->custom_ps = lappend(n->custom_ps, ExecInitNode(ch, es, ef));
			if (n->custom_ps)
				h->bitmap = linitial(n->custom_ps);
			if (!o->explain_only)
				PredicateLockRelation(h->heap, es->es_snapshot);
			o->nqueries = list_length(h->queries);
			o->nattrs = h->nattr;
			o->nsemi = list_length(h->semi) / 4;
			o->nkeys = h->nkeys;
			o->ncols = h->ncols;
			o->ngcols = h->ngcols;
			o->has_quals = h->quals != NULL;
			o->has_cuts = h->cuts != NULL;
			o->has_bitmap = h->bitmap != NULL;
			o->has_param_attrs = h->attr_param != NULL;
			for (int i = 0; i < Min(h->ncols, (int) a->i[1]); i++)
				((Bm25aColDesc *) a->p[3])[i] = (Bm25aColDesc) {h->col[i].kind, h->col[i].attno, h->col[i].gidx};
			a->p[6] = h;
		}
		else if (op == 1)
		{
			CScanPg *h = a->p[0];
			CustomScanState *n = a->p[1];
			SiftMemTracker tr;
			sift_mem_init_sub(&tr, "bm25_search", h->cxt, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1));
			sift_mem_assert_within(&tr);
			foreach_ptr(PlanState, ch, n->custom_ps)
				ExecEndNode(ch);
			index_close(h->index, NoLock);
			if (h->heap_opened)
				table_close(h->heap, NoLock);
			MemoryContextDelete(h->tmpcx);
			MemoryContextDelete(h->cxt);
			pfree(h);
		}
		else if (op == 2)
		{
			CScanPg *h = a->p[0];
			if (h->group_floor)
				*h->group_floor = -INFINITY;
			sift_cscan_rescan(a->p[1]);
		}
		else if (op == 3)
		{
			CustomScanState *n = a->p[0];
			CScanPg *h = a->p[1];
			ExplainState *es = a->p[3];
			CustomScan *cs = (CustomScan *) n->ss.ps.plan;
			List *dc = set_deparse_context_plan(es->deparse_cxt, n->ss.ps.plan, a->p[2]);
			const SiftTotals *t = a->p[4];
			SiftExplainLine ln;
			ExplainPropertyText("Index", RelationGetRelationName(h->index), es);
			sift_explain_index(es, RelationGetRelid(h->index));
			ExplainPropertyText("Query", csc_and_text(linitial_node(List, cs->custom_exprs), dc), es);
			if (list_nth_node(List, cs->custom_exprs, 4) != NIL)
				ExplainPropertyText("Score Filter", csc_and_text(list_nth_node(List, cs->custom_exprs, 4), dc), es);
			if (a->i[0] == SIFT_MODE_RANKED)
			{
				List *ks = NIL;
				int i = 0;
				foreach_ptr(Node, e, lfourth_node(List, cs->custom_exprs))
				{
					const SortSupportData *k = &h->keysort[i++];
					ks = lappend(ks, psprintf("%s%s%s", deparse_expression(e, dc, false, false), k->ssup_reverse ? " DESC" : "", k->ssup_nulls_first == k->ssup_reverse ? "" : k->ssup_nulls_first ? " NULLS FIRST" : " NULLS LAST"));
				}
				ExplainPropertyList("Sort Key", lappend(ks, "score DESC"), es);
				if (a->i[1] > 0)
					ExplainPropertyInteger("Candidate Limit Hint", NULL, a->i[1], es);
				if (a->b[0])
					ExplainPropertyBool("Includes Ties", true, es);
				if (DatumGetInt32(((Const *) list_nth(cs->custom_private, SIFT_PRIV_GROUP))->constvalue) != 0)
					ExplainPropertyBool("Shared Score Threshold", true, es);
				if (a->i[2] > 0)
					ExplainPropertyInteger("Included-Column and Join Tests", NULL, a->i[2], es);
				if (h->bitmap && a->b[1] && es->verbose)
				{
					ExplainPropertyFloat("Filter Mask Match Threshold", NULL, a->f[0], 0, es);
					if (!isinf(a->f[1]))
						ExplainPropertyFloat("Filter Mask Match Cap", NULL, a->f[1], 0, es);
				}
			}
			if (es->analyze && !a->b[2])
			{
				SiftTotals tt = *t;
				if (h->plan)
				{
					const SiftPlanStats *ps = sift_plan_stats(h->plan);
					tt.searches += ps->searches;
					tt.sb_scanned += ps->sb_scanned;
					tt.blocks_scored += ps->blocks_scored;
					tt.blocks_skipped += ps->blocks_skipped;
					tt.candidates += ps->candidates;
					tt.verified += ps->verified;
				}
				if (h->vis_open)
				{
					tt.heap_checks += h->vis.heap_checks;
					tt.heap_pages += h->vis.heap_pages;
				}
				if (h->bitmap && h->filter)
				{
					tt.filter_sbs += h->filter->nsb;
					tt.filter_exact += h->filter->exact_pages;
					tt.filter_lossy += h->filter->lossy_pages;
				}
				sift_explain_begin(&ln, es, "Search Work");
				sift_explain_int(&ln, "Index Searches", NULL, "index searches", a->i[3], SIFT_XI_KEEP);
				if (a->i[4] > 0)
					sift_explain_int(&ln, "Key Passes", NULL, "key passes", a->i[5], SIFT_XI_KEEP);
				sift_explain_int(&ln, "Superblocks Scanned", NULL, "superblocks", tt.sb_scanned, SIFT_XI_KEEP);
				if (a->i[0] == SIFT_MODE_RANKED)
				{
					if (tt.searches > 1)
						sift_explain_int(&ln, "Ranking Searches", NULL, "ranking searches", tt.searches, SIFT_XI_KEEP);
					sift_explain_int(&ln, "Blocks Scored", NULL, "blocks scored", tt.blocks_scored, SIFT_XI_KEEP);
					sift_explain_int(&ln, "Blocks Skipped", NULL, "skipped", tt.blocks_skipped, SIFT_XI_SUB | SIFT_XI_KEEP);
				}
				if (a->i[0] != SIFT_MODE_COUNT || tt.candidates > 0)
					sift_explain_int(&ln, "Candidate Rows", NULL, "candidate rows", tt.candidates, SIFT_XI_KEEP);
				sift_explain_int(&ln, "Heap Checks", NULL, "heap checks", tt.heap_checks, 0);
				sift_explain_int(&ln, "Heap Pages", NULL, "heap pages", tt.heap_pages, 0);
				sift_explain_end(&ln);
				if (h->bitmap)
				{
					sift_explain_begin(&ln, es, "Filter Mask");
					sift_explain_int(&ln, "Filter Superblocks", NULL, "superblocks", tt.filter_sbs, SIFT_XI_KEEP);
					sift_explain_int(&ln, "Exact Filter Pages", NULL, "exact pages", tt.filter_exact, SIFT_XI_KEEP);
					sift_explain_int(&ln, "Lossy Filter Pages", NULL, "lossy pages", tt.filter_lossy, SIFT_XI_KEEP);
					sift_explain_end(&ln);
				}
			}
		}
		else if (op == 4)
		{
			int sub = (int) a->i[0];
			CustomScanState *n = a->p[0];
			CScanPg *h = a->p[1];
			if (sub == 0)
				a->u[0] = sift_par_estimate(((ParallelContext *) a->p[2])->nworkers);
			else if (sub == 3)
				h->par = (SiftPar) {.sh = a->p[3], .area = n->ss.ps.state->es_query_dsa};
			else
			{
				int nw = ((ParallelContext *) a->p[2])->nworkers;
				uint32 nb = sift_vis_nblocks(h->heap), hsbs = nb ? (nb - 1) / SIFT_SB_PAGES + 1 : 0;
				h->par = (SiftPar) {.sh = a->p[3], .area = n->ss.ps.state->es_query_dsa};
				if (sub == 2)
					sift_par_reinit(h->par.sh, h->par.area, nw, hsbs);
				else
					sift_par_init(h->par.sh, nw, hsbs);
				if (a->i[1] == SIFT_MODE_RANKED)
				{
					MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift parallel bind"), old = MemoryContextSwitchTo(tmp);
					SiftIndexState *ist = sift_state_open(h->index, tmp);
					SiftPlan *pl = csc_bind_queries(h, ist, (int) a->i[1], NULL);
					if (pl)
					{
						Size len;
						void *d = sift_plan_export(pl, &len);
						sift_par_set_bind(h->par.sh, h->par.area, d, len);
					}
					sift_state_close(ist);
					MemoryContextSwitchTo(old);
					MemoryContextDelete(tmp);
				}
				else
				{
					SiftDirSnapshot *dir = sift_dir_read(h->index);
					Size len;
					void *b = sift_dir_export(dir, &len);
					sift_par_set_bind(h->par.sh, h->par.area, b, len);
					pfree(b);
					pfree(dir);
					SIFT_TEST_GATE(sift_test_export_gate, 5);
				}
			}
		}
		else if (op == 5)
			a->p[1] = bm25a_csc_fill_slot(a->p[0], (float4) a->f[0], (float4) a->f[1]);
		else if (op == 6)
		{
			CScanPg *h = a->p[0];
			SiftPageMatch *out = a->p[1];
			if (!a->b[0] || !sift_prefetch || h->heap->rd_rel->relam != HEAP_TABLE_AM_OID)
				a->b[1] = sift_iter_next(h->it, out);
			else
			{
				while (h->ahead_n < PREFETCH_PAGES && !h->ahead_done)
				{
					SiftPageMatch *pm = &h->ahead[(h->ahead_pos + h->ahead_n) % PREFETCH_PAGES];
					if (!(h->ahead_done = !sift_iter_next(h->it, pm)))
					{
						if (pm->blk - h->ahead_blk > PREFETCH_GAP)
							PrefetchBuffer(h->heap, MAIN_FORKNUM, pm->blk);
						h->ahead_blk = pm->blk;
						h->ahead_n++;
					}
				}
				a->b[1] = h->ahead_n > 0;
				if (a->b[1])
				{
					*out = h->ahead[h->ahead_pos];
					h->ahead_pos = (h->ahead_pos + 1) % PREFETCH_PAGES;
					h->ahead_n--;
				}
			}
		}
		else if (op == 7)
		{
			CScanPg *h = a->p[0];
			BlockNumber blk = (BlockNumber) a->u[0];
			uint32 sb = sift_block_sb(blk), pg = blk & (SIFT_SB_PAGES - 1);
			uint64 *av = a->p[2];
			if (sb != (uint32) a->u[1])
			{
				a->u[1] = sb;
				sift_vis_sb_mask(&h->vis, sb, av);
			}
			if (!((av[pg / 64] >> (pg % 64)) & 1))
				sift_vis_filter_page(&h->vis, blk, a->p[1]);
		}
		else if (op == 8)
		{
			CScanPg *h = a->p[0];
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->b[1] = false;
			if (sift_vis_fetch(&h->vis, &tid, h->heapslot))
			{
				bool ok = true;
				if (a->b[0])
				{
					MemoryContext old = MemoryContextSwitchTo(h->tmpcx);
					text *doc = csc_index_text(h);
					ok = doc && sift_plan_recheck(h->plan, doc);
					MemoryContextSwitchTo(old);
					MemoryContextReset(h->tmpcx);
				}
				if (ok)
				{
					ExprContext *ec = h->node->ss.ps.ps_ExprContext;
					ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
					if (!h->quals || ExecQual(h->quals, ec))
					{
						a->b[1] = true;
						a->p[1] = ec->ecxt_scantuple;
					}
				}
			}
		}
		else if (op == 9)
		{
			CScanPg *h = a->p[0];
			ItemPointerData tid;
			float4 sc = 0;
			if (a->b[0])
				sift_rank_feedback(h->rank, a->i[0], a->i[1], a->i[2]);
			a->b[1] = sift_rank_next(h->rank, &tid, &sc);
			if (a->b[1])
			{
				a->u[0] = ItemPointerGetBlockNumber(&tid);
				a->u[1] = ItemPointerGetOffsetNumber(&tid);
				a->f[0] = sc;
			}
		}
		else if (op == 10)
		{
			CScanPg *h = a->p[0];
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->b[1] = false;
			if (bm25a_csc_ranked_vis(h, &tid))
			{
				ExprContext *ec = h->node->ss.ps.ps_ExprContext;
				ResetExprContext(ec);
				ec->ecxt_scantuple = bm25a_csc_fill_slot(h, (float4) a->f[0], (float4) a->f[1]);
				if (ExecQual(h->cuts, ec) && (!a->b[0] || ExecQual(h->quals, ec)))
				{
					a->b[1] = true;
					a->p[1] = ec->ecxt_scantuple;
				}
			}
		}
		else if (op == 11)
			sift_rank_reopen(((CScanPg *) a->p[0])->rank);
		else if (op == 12)
		{
			CScanPg *h = a->p[0];
			BlockNumber blk = (BlockNumber) a->u[0];
			ItemPointerData tid;
			bool wd = a->b[0], late = a->b[1], isc = a->b[2];
			ItemPointerSet(&tid, blk, (OffsetNumber) a->u[1]);
			if (late && !wd && !sift_plan_recheck_possible(h->plan))
				a->b[0] = true;
			else if (!wd && h->rank && sift_rank_tied(h->rank) && !h->quals && h->vis.use_vm && h->heap->rd_rel->relam == HEAP_TABLE_AM_OID)
			{
				uint32 sb = sift_block_sb(blk), pg = blk & (SIFT_SB_PAGES - 1);
				uint64 *av = a->p[1];
				if (sb != (uint32) a->u[2])
				{
					a->u[2] = sb;
					sift_vis_sb_mask(&h->vis, sb, av);
				}
				a->b[0] = ((av[pg / 64] >> (pg % 64)) & 1) || bm25a_csc_ranked_vis(h, &tid);
			}
			else if (!bm25a_csc_ranked_vis(h, &tid))
				a->b[0] = false;
			else if (h->quals && !late)
			{
				ExprContext *ec = h->node->ss.ps.ps_ExprContext;
				ResetExprContext(ec);
				ec->ecxt_scantuple = isc ? h->heapslot : bm25a_csc_fill_slot(h, 0, 0);
				a->b[0] = ExecQual(h->quals, ec) && (!wd || (a->p[2] = csc_index_text(h)) != NULL);
			}
			else
				a->b[0] = !wd || (a->p[2] = csc_index_text(h)) != NULL;
			a->u[0] = ItemPointerGetBlockNumber(&tid);
			a->u[1] = ItemPointerGetOffsetNumber(&tid);
		}
		else if (op == 13)
		{
			CScanPg *h = a->p[0];
			a->i[0] = 0;
			if (!a->b[0])
			{
				if (a->b[1])
				{
					MemoryContext old = MemoryContextSwitchTo(h->cxt);
					a->i[0] = sift_eval_count_grouped(h->plan, &h->vis, h->gcol, h->ngcols, csc_group_verify, h, a->p[1]);
					MemoryContextSwitchTo(old);
				}
				else
					a->i[0] = sift_eval_count_ranges(h->plan, &h->vis, h->vcb, h->varg, h->par.sh ? sift_par_next_range : NULL, &h->par);
			}
		}
		else if (op == 14)
		{
			CScanPg *h = a->p[0];
			TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
			const SiftGroupCounts *gc = a->p[1];
			int idx = (int) a->i[0];
			ExecClearTuple(sl);
			for (int i = 0; i < h->ncols; i++)
			{
				if (!a->b[0])
				{
					sl->tts_values[i] = Int64GetDatum(a->i[1]);
					sl->tts_isnull[i] = false;
				}
				else if (h->col[i].kind == COL_COUNT)
				{
					sl->tts_values[i] = Int64GetDatum(gc->counts[idx]);
					sl->tts_isnull[i] = false;
				}
				else
				{
					int g = h->col[i].gidx;
					bool isn = ((gc->nulls[idx] >> g) & 1) != 0;
					sl->tts_isnull[i] = isn;
					sl->tts_values[i] = isn ? 0 : sift_attr_to_datum(h->gtype[g], gc->keys[(Size) idx * h->ngcols + g]);
				}
			}
			a->p[2] = ExecStoreVirtualTuple(sl);
		}
		else if (op == 15)
			pgstat_count_index_tuples(((CScanPg *) a->p[0])->index, a->i[0]);
		else if (op == 16)
		{
			CScanPg *h = a->p[0];
			EPQState *epq = h->node->ss.ps.state->es_epq_active;
			Index rti = ((Scan *) h->node->ss.ps.plan)->scanrelid;
			TupleTableSlot *test = epq->relsubs_slot[rti - 1];
			a->b[0] = false;
			if (!epq->relsubs_done[rti - 1])
			{
				epq->relsubs_done[rti - 1] = true;
				if (test ? !TupIsNull(test) : EvalPlanQualFetchRowMark(epq, rti, h->heapslot) && !TupIsNull(h->heapslot))
				{
					if (test)
						ExecCopySlot(h->heapslot, test);
					a->b[0] = true;
				}
			}
		}
		else if (op == 17)
		{
			CScanPg *h = a->p[0];
			MemoryContext old = MemoryContextSwitchTo(h->tmpcx);
			text *doc = csc_index_text(h);
			float4 sc = 0;
			a->b[0] = doc && sift_plan_eval_doc(h->plan, doc, &sc);
			a->f[0] = sc;
			MemoryContextSwitchTo(old);
			MemoryContextReset(h->tmpcx);
		}
		else if (op == 18)
		{
			CScanPg *h = a->p[0];
			ExprContext *ec = h->node->ss.ps.ps_ExprContext;
			ResetExprContext(ec);
			ec->ecxt_scantuple = bm25a_csc_fill_slot(h, (float4) a->f[0], (float4) a->f[1]);
			a->p[1] = ExecQual(h->cuts, ec) && ExecQual(h->quals, ec) ? (h->node->ss.ps.ps_ProjInfo ? ExecProject(h->node->ss.ps.ps_ProjInfo) : ec->ecxt_scantuple) : NULL;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
