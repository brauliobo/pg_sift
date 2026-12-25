/*
 * host_pg/bm25_pg_a_fb.c - Thin PG leaf primitives for BM25 semi-join, keyed
 * ranked search, and score fallback scan (Rust `pg_a::{cscan_keyed,fallback}`).
 */
#include "host_pg/bm25_pg_a_scan.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "storage/predicate.h"
#include "utils/array.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "agg/cscan.h"
#include "bm25/doc.h"
#include "bm25/planner/int.h"
#include "bm25/planner/planner.h"
#include "bm25/score_fallback.h"
#include "bm25/semi_cache.h"
#include "bm25/segment/segment.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/float4.h"
#include "core/memtrack.h"
#include "core/sql/sql.h"

extern SiftStatus sift_rs_bm25a_fb_begin(CustomScanState *, EState *, int, void **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_exec(CustomScanState *, void *, TupleTableSlot **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_end(void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_rescan(CustomScanState *, void *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_fb_plan(PlannerInfo *, RelOptInfo *, CustomPath *, List *, List *, Index, Plan **, SiftErrBuf *);
extern Oid sift_rs_bm25a_fb_select_key_index(const Oid *, const bool *, int);

static void fb_begin_cb(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_begin(n, e, f, &((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static TupleTableSlot *fb_exec_cb(CustomScanState *n)
{
	TupleTableSlot *s = NULL;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_exec(n, ((Bm25aWrapState *) n)->rs, &s, &_sift_eb));
	return s;
}
static void fb_end_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_end(((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static void fb_rescan_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_rescan(n, ((Bm25aWrapState *) n)->rs, &_sift_eb)); }
static const CustomExecMethods bm25a_fb_methods = {"Sift BM25 Score Scan", fb_begin_cb, fb_exec_cb, fb_end_cb, fb_rescan_cb};
static Node *fb_create_state(CustomScan *cscan) { return sift_cscan_create_state(sizeof(Bm25aWrapState), &bm25a_fb_methods, cscan, NULL); }
static Plan *fb_plan_cb(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp)
{
	Plan *p = NULL;
	(void) cp;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_fb_plan(r, rel, b, tl, cl, r->qual_security_level, &p, &_sift_eb));
	return p;
}
const CustomPathMethods sift_fallback_path_methods = {"Sift BM25 Score Scan", fb_plan_cb, NULL};
const CustomScanMethods sift_fallback_plan_methods = {"Sift BM25 Score Scan", fb_create_state};


static bool csc_has_param(Node *n, void *c) { return n && (IsA(n, Param) || expression_tree_walker(n, csc_has_param, c)); }
static int csc_cmp_i64(const void *a, const void *b)
{
	int64 x = *(const int64 *) a, y = *(const int64 *) b;
	return (x > y) - (x < y);
}
static int csc_key_cmp(CScanPg *h, const Datum *a, const bool *an, const Datum *b, const bool *bn)
{
	for (int i = 0; i < h->nkeys; i++)
	{
		int c = ApplySortComparator(a[i], an[i], b[i], bn[i], &h->keysort[i]);
		if (c != 0)
			return c;
	}
	return 0;
}

static int csc_keyed_page(CScanPg *h, SiftKey key)
{
	const SiftPlan *pl = h->plan;
	BlockNumber blk = sift_key_block(key);
	uint32 sb = sift_block_sb(blk);
	int page = blk % SIFT_SB_PAGES, pg = page % SIFT_BLK_PAGES, off = (key & 0xFFFF) - 1;
	if (h->kcache.blk == blk && ((h->kcache.live[off / 64] >> (off % 64)) & 1))
		return pg;
	h->kcache.blk = InvalidBlockNumber;
	for (int i = 0; i < pl->nsegs; i++)
	{
		int s = (h->kcache.hint + i) % pl->nsegs;
		SiftSegment *seg = pl->seg[s];
		SiftDocChunk dc;
		if (sb < seg->hdr->sb_lo || sb > seg->hdr->sb_hi)
			continue;
		if (!sift_seg_docs(seg, sb, &dc))
		{
			sift_sr_release(&seg->sr);
			continue;
		}
		sift_seg_page_live(seg, &dc, page, h->kcache.live);
		if ((h->kcache.live[off / 64] >> (off % 64)) & 1)
		{
			for (int k = 0; k < h->nkeys; k++)
			{
				SiftAttrBlock *ab = &h->kcache.attrs[k];
				int col = h->keyinclude[k];
				ab->row[pg] = NULL;
				if (col < 0 || col >= sift_seg_attr_ncols(seg))
					continue;
				sift_seg_block_attr(seg, &dc, page / SIFT_BLK_PAGES, 1U << pg, col, ab);
				if (ab->row[pg])
				{
					Size nb = SIFT_OFFMASK_WORDS * 64 * (sizeof(int64) + 1) + sizeof(uint64);
					uint8 *row = h->kcache.rows + (Size) k * nb;
					Size bs = ab->width == SIFT_ATTR_RAW ? ab->nslots[pg] * (sizeof(int64) + 1) : ((Size) ab->nslots[pg] * ab->width + 7) / 8;
					memcpy(row, ab->row[pg], bs);
					memset(row + bs, 0, sizeof(uint64));
					ab->row[pg] = row;
				}
			}
			h->kcache.blk = blk;
			h->kcache.hint = s;
		}
		sift_sr_release(&seg->sr);
		if (h->kcache.blk == blk)
			return pg;
	}
	return -1;
}

static bool fb_match_ops(Node *cl, Node **doc, Node **q, bool *any, Oid *idx)
{
	const SiftCatalog *cat = sift_catalog();
	List *args;
	*any = false;
	*idx = InvalidOid;
	if (IsA(cl, OpExpr) && ((OpExpr *) cl)->opno == cat->match_op)
		args = ((OpExpr *) cl)->args;
	else if (IsA(cl, FuncExpr) && ((FuncExpr *) cl)->funcid == cat->match_func)
		args = ((FuncExpr *) cl)->args;
	else if (IsA(cl, FuncExpr) && ((FuncExpr *) cl)->funcid == cat->match_idx_func)
	{
		args = ((FuncExpr *) cl)->args;
		if (!IsA(lthird(args), Const) || ((Const *) lthird(args))->constisnull)
			return false;
		*idx = DatumGetObjectId(((Const *) lthird(args))->constvalue);
	}
	else if (IsA(cl, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) cl)->useOr && ((ScalarArrayOpExpr *) cl)->opno == cat->match_op)
	{
		args = ((ScalarArrayOpExpr *) cl)->args;
		*any = true;
	}
	else
		return false;
	*doc = linitial(args);
	*q = lsecond(args);
	return !contain_var_clause(*q) && !contain_volatile_functions(*q) && !contain_volatile_functions(*doc);
}

SiftStatus bm25a_leaf_fb(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 19)
		{
			CScanPg *h = a->p[0];
			EState *es = h->node->ss.ps.state;
			int i = (int) a->i[0], ms = (int) a->i[1];
			Oid roid = DatumGetObjectId(((Const *) list_nth(h->semi, 4 * i))->constvalue);
			int col = (int) DatumGetInt64(((Const *) list_nth(h->semi, 4 * i + 1))->constvalue);
			AttrNumber att = (AttrNumber) DatumGetInt64(((Const *) list_nth(h->semi, 4 * i + 2))->constvalue);
			List *qs = list_nth(h->semi, 4 * i + 3);
			char *key = (!contain_mutable_functions((Node *) qs) && !csc_has_param((Node *) qs, NULL)) ? nodeToString(qs) : NULL;
			int64 *set = NULL;
			int nset = 0;
			if (!key || !sift_semi_cache_get(roid, att, key, es->es_snapshot, es->es_query_cxt, &set, &nset))
			{
				MemoryContext old = MemoryContextSwitchTo(es->es_query_cxt);
				Relation dim = table_open(roid, AccessShareLock);
				Oid kt = TupleDescAttr(RelationGetDescr(dim), att - 1)->atttypid;
				ExprState *ql = ExecPrepareQual(qs, es);
				ExprContext *ec = CreateExprContext(es);
				TupleTableSlot *sl = table_slot_create(dim, NULL);
				TableScanDesc sc = sift_table_beginscan(dim, es->es_snapshot, 0, NULL);
				int cap = 64;
				int64 *buf = palloc(cap * sizeof(int64));
				while (table_scan_getnextslot(sc, ForwardScanDirection, sl))
				{
					bool isn;
					Datum d;
					CHECK_FOR_INTERRUPTS();
					ResetExprContext(ec);
					ec->ecxt_scantuple = sl;
					if (!ExecQual(ql, ec))
						continue;
					d = slot_getattr(sl, att, &isn);
					if (isn)
						continue;
					if (nset == cap)
					{
						cap *= 2;
						buf = repalloc(buf, cap * sizeof(int64));
					}
					buf[nset++] = sift_attr_datum(kt, d);
					if (nset > ms * 2)
					{
						nset = SIFT_SEMI_OVER;
						break;
					}
				}
				table_endscan(sc);
				ExecDropSingleTupleTableSlot(sl);
				FreeExprContext(ec, true);
				table_close(dim, AccessShareLock);
				if (nset > 0)
				{
					int u = 1;
					qsort(buf, (Size) nset, sizeof(int64), csc_cmp_i64);
					for (int j = 1; j < nset; j++)
						if (buf[j] != buf[u - 1])
							buf[u++] = buf[j];
					nset = u > ms ? SIFT_SEMI_OVER : u;
					if (nset != SIFT_SEMI_OVER)
						set = buf;
				}
				MemoryContextSwitchTo(old);
				if (key)
					sift_semi_cache_put(roid, att, key, es->es_snapshot, set, nset);
			}
			a->i[2] = col;
			a->p[1] = set;
			a->i[3] = nset;
		}
		else if (op == 20)
		{
			CScanPg *h = a->p[0];
			SIFT_REGROW_IN(h->node->ss.ps.state->es_query_cxt, h->attr, (h->nattr + 1) * sizeof(SiftAttrTest));
			h->attr[h->nattr++] = (SiftAttrTest) {.col = (int) a->i[0], .op = SIFT_AT_IN, .set = a->p[1], .nset = (int) a->i[1]};
		}
		else if (op == 21)
		{
			int sub = (int) a->i[0];
			CScanPg *h = a->p[0];
			if (sub == 0)
			{
				MemoryContext old;
				if (h->kcx)
					MemoryContextDelete(h->kcx);
				h->kcx = sift_mem_allocset_create(h->cxt, "sift keyed");
				old = MemoryContextSwitchTo(h->kcx);
				h->kkey = palloc(h->nkeys * sizeof(Datum));
				h->knull = palloc(h->nkeys * sizeof(bool));
				h->kincluded = false;
				h->kbytes = 0;
				h->kfilter = NULL;
				h->ktie_in = NULL;
				h->kcache.blk = InvalidBlockNumber;
				for (int i = 0; i < h->nkeys; i++)
					h->kincluded |= h->keyinclude[i] >= 0;
				if (h->kincluded)
				{
					h->kcache.attrs = palloc0(h->nkeys * sizeof(SiftAttrBlock));
					h->kcache.rows = palloc((Size) h->nkeys * (SIFT_OFFMASK_WORDS * 64 * (sizeof(int64) + 1) + sizeof(uint64)));
				}
				h->it = sift_iter_begin(h->plan);
				MemoryContextSwitchTo(old);
			}
			else if (sub == 1)
			{
				ExprContext *ec = h->node->ss.ps.ps_ExprContext;
				MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
				int pg = h->kincluded ? csc_keyed_page(h, a->u[0]) : -1;
				for (int i = 0; i < h->nkeys; i++)
				{
					int64 v = 0;
					int stv = pg < 0 ? SIFT_AV_UNKNOWN : sift_attr_get(&h->kcache.attrs[i], pg, (a->u[0] & 0xFFFF) - 1, &v);
					if (stv != SIFT_AV_UNKNOWN)
					{
						h->knull[i] = stv == SIFT_AV_NULL;
						h->kkey[i] = h->knull[i] ? 0 : sift_attr_to_datum(h->keytype[i], v);
					}
					else
						h->kkey[i] = ExecEvalExpr(h->keyexpr[i], ec, &h->knull[i]);
				}
				MemoryContextSwitchTo(old);
			}
			else if (sub == 2)
			{
				KeyRow *ra = a->p[2], *rb = a->p[3];
				MemoryContext old = MemoryContextSwitchTo(h->node->ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
				a->i[1] = csc_key_cmp(h, ra ? ra->key : h->kkey, ra ? ra->isnull : h->knull, rb->key, rb->isnull);
				MemoryContextSwitchTo(old);
			}
			else if (sub == 3)
			{
				MemoryContext old = MemoryContextSwitchTo(h->kcx);
				KeyRow *r = palloc(sizeof(KeyRow) + h->nkeys * (sizeof(Datum) + sizeof(bool)));
				sift_key_to_tid(a->u[0], &r->tid);
				r->key = (Datum *) (r + 1);
				r->isnull = (bool *) (r->key + h->nkeys);
				for (int i = 0; i < h->nkeys; i++)
				{
					r->isnull[i] = h->knull[i];
					r->key[i] = h->knull[i] ? 0 : datumCopy(h->kkey[i], h->keybyval[i], h->keylen[i]);
					if (!h->keybyval[i] && !r->isnull[i])
						h->kbytes += GetMemoryChunkSpace(DatumGetPointer(r->key[i]));
				}
				MemoryContextSwitchTo(old);
				sift_budget_check(a->u[1] * SIFT_KEYED_ROW_BYTES(h->nkeys) + h->kbytes, work_mem, "a search ordered by keys and score", "work_mem", "add a LIMIT, or order by fewer matches");
				a->p[5] = r;
			}
			else if (sub == 4)
			{
				KeyRow *r = a->p[2];
				for (int i = 0; i < h->nkeys; i++)
					if (!h->keybyval[i] && !r->isnull[i])
					{
						h->kbytes -= GetMemoryChunkSpace(DatumGetPointer(r->key[i]));
						pfree(DatumGetPointer(r->key[i]));
					}
				pfree(r);
			}
			else if (sub == 5)
			{
				if (!h->ktie_in)
					h->ktie_in = sift_hitspill_begin(h->kcx, work_mem / 2, false);
				sift_hitspill_put(h->ktie_in, a->u[0], a->u[0], 0);
			}
			else if (sub == 6 && h->ktie_in)
			{
				sift_hitspill_end(h->ktie_in);
				h->ktie_in = NULL;
			}
			else if (sub == 7 && h->ktie_in)
				sift_hitspill_finish(h->ktie_in);
			else if (sub == 8)
			{
				float4 sc = 0;
				a->b[0] = sift_hitspill_next(h->ktie_in, &a->u[0], &sc);
			}
			else if (sub == 9)
			{
				if (!h->kfilter)
					h->kfilter = sift_filter_create(h->kcx);
				sift_filter_add_page(h->kfilter, (BlockNumber) a->u[0], a->p[4]);
			}
			else if (sub == 10)
			{
				if (h->ktie_in)
				{
					sift_hitspill_end(h->ktie_in);
					h->ktie_in = NULL;
					h->kties = sift_hitspill_begin(h->kcx, work_mem / 2, false);
				}
				sift_plan_set_filter(h->plan, h->kfilter);
				h->rank = sift_rank_begin(h->plan, 0, bm25a_csc_verify_kept, h);
			}
			else if (sub == 11)
			{
				ItemPointerData tid;
				float4 sc = 0;
				a->b[0] = sift_rank_next(h->rank, &tid, &sc);
				if (a->b[0])
				{
					a->u[0] = sift_key_from_tid(&tid);
					a->f[0] = sc;
				}
			}
			else if (sub == 12)
				sift_hitspill_put(h->kties, a->u[0], a->u[0], (float4) a->f[0]);
			else if (sub == 13)
			{
				sift_rank_end(h->rank);
				h->rank = NULL;
				sift_plan_set_filter(h->plan, NULL);
				if (h->kties)
					sift_hitspill_finish(h->kties);
			}
			else if (sub == 14 && h->kincluded)
			{
				pfree(h->kcache.attrs);
				pfree(h->kcache.rows);
			}
			else if (sub == 15)
			{
				ItemPointerData tid;
				sift_key_to_tid(a->u[0], &tid);
				a->b[0] = bm25a_csc_ranked_vis(h, &tid);
			}
			else if (sub == 16)
			{
				float4 sc = 0;
				a->b[0] = h->kties && sift_hitspill_next(h->kties, &a->u[0], &sc);
				a->f[0] = sc;
				if (!a->b[0] && h->kties)
				{
					sift_hitspill_end(h->kties);
					h->kties = NULL;
				}
			}
			else if (sub == 17 && h->kties)
			{
				sift_hitspill_end(h->kties);
				h->kties = NULL;
			}
		}
		else if (op == 23)
			a->u[0] = SIFT_KEYED_ROW_BYTES((int) a->i[0]);
		else if (op == 24)
		{
			CustomScanState *n = a->p[0];
			EState *es = a->p[1];
			CustomScan *cs = (CustomScan *) n->ss.ps.plan;
			CScanPg *h = palloc0(sizeof(CScanPg));
			List *ds = ExecInitExprList(list_nth_node(List, cs->custom_exprs, 0), &n->ss.ps);
			List *qs = ExecInitExprList(list_nth_node(List, cs->custom_exprs, 1), &n->ss.ps);
			List *sec = list_nth_node(List, cs->custom_exprs, 2);
			TupleDesc td = CreateTemplateTupleDesc(1);
			TupleDescInitEntry(td, 1, "tid", TIDOID, -1, 0);
			sift_tupdesc_finalize(td);
			h->node = n;
			h->heap = n->ss.ss_currentRelation;
			h->heapslot = table_slot_create(h->heap, &es->es_tupleTable);
			h->loadslot = table_slot_create(h->heap, &es->es_tupleTable);
			h->rowslot = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple);
			h->secure_expr = ExecInitQual(sec, &n->ss.ps);
			h->quals = ExecInitQual(list_concat_copy(sec, list_nth_node(List, cs->custom_exprs, 3)), &n->ss.ps);
			h->cuts = ExecInitQual(list_nth_node(List, cs->custom_exprs, 4), &n->ss.ps);
			h->cxt = sift_mem_allocset_create(es->es_query_cxt, "sift score scan");
			h->nclause = list_length(ds);
			h->fb_doc = palloc0(Max(h->nclause, 1) * sizeof(ExprState *));
			h->fb_query = palloc0(Max(h->nclause, 1) * sizeof(ExprState *));
			h->fb_any = palloc0(Max(h->nclause, 1) * sizeof(bool));
			h->fb_index = palloc0(Max(h->nclause, 1) * sizeof(Oid));
			h->fb_an = palloc0(Max(h->nclause, 1) * sizeof(SiftAnalyzer *));
			h->fb_q = palloc0(Max(h->nclause, 1) * sizeof(SiftQuery *));
			for (int i = 0; i < h->nclause; i++)
			{
				h->fb_doc[i] = list_nth(ds, i);
				h->fb_query[i] = list_nth(qs, i);
				h->fb_any[i] = list_nth_int(linitial(cs->custom_private), i);
				h->fb_index[i] = list_nth_oid(lsecond(cs->custom_private), i);
			}
			bm25a_csc_init_cols(h, cs, 0);
			a->b[0] = false;
			for (int i = 0; i < h->ncols; i++)
				a->b[0] |= h->col[i].kind == COL_MAX_SCORE;
			if (!((int) a->i[0] & EXEC_FLAG_EXPLAIN_ONLY))
				PredicateLockRelation(h->heap, es->es_snapshot);
			a->i[1] = h->nclause;
			a->p[2] = h;
		}
		else if (op == 25)
		{
			CScanPg *h = a->p[0];
			int i = (int) a->i[0];
			bool isn;
			Datum d = ExecEvalExprSwitchContext(h->fb_query[i], h->node->ss.ps.ps_ExprContext, &isn);
			a->b[0] = false;
			if (!isn)
			{
				MemoryContext old = MemoryContextSwitchTo(h->cxt);
				SiftAnalyzerConfig cfg;
				SiftQuery *raw = NULL;
				float4 k1 = (float4) SIFT_DEFAULT_K1, bv = (float4) SIFT_DEFAULT_B;
				if (!OidIsValid(h->fb_index[i]))
					sift_analyzer_config_default(&cfg);
				else
				{
					Relation ix = index_open(sift_rel_must_exist(h->fb_index[i]), AccessShareLock);
					sift_analyzer_config_lookup_index(h->fb_index[i], &cfg);
					k1 = (float4) sift_index_options(ix)->k1;
					bv = (float4) sift_index_options(ix)->b;
					index_close(ix, AccessShareLock);
				}
				h->fb_an[i] = sift_analyzer_create(&cfg, h->cxt);
				if (!h->fb_any[i])
				{
					text *t = DatumGetTextPP(d);
					raw = sift_query_parse(VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
				}
				else
				{
					ArrayType *arr = DatumGetArrayTypeP(d);
					Datum *es;
					bool *ns;
					int n, m = 0;
					const char **src;
					int *ln;
					deconstruct_array(arr, ARR_ELEMTYPE(arr), -1, false, TYPALIGN_INT, &es, &ns, &n);
					src = palloc(Max(n, 1) * sizeof(char *));
					ln = palloc(Max(n, 1) * sizeof(int));
					for (int j = 0; j < n; j++)
						if (!ns[j])
						{
							text *t = DatumGetTextPP(es[j]);
							src[m] = VARDATA_ANY(t);
							ln[m++] = VARSIZE_ANY_EXHDR(t);
						}
					if (m > 0)
						raw = sift_query_parse_any(src, ln, m);
				}
				if (raw)
				{
					h->fb_q[i] = sift_query_analyze(raw, h->fb_an[i]);
					a->p[1] = h->fb_q[i]->root;
					a->f[0] = k1;
					a->f[1] = bv;
					a->b[0] = true;
				}
				MemoryContextSwitchTo(old);
			}
		}
		else if (op == 26)
		{
			CScanPg *h = a->p[0];
			int sub = (int) a->i[0];
			ExprContext *ec = h->node->ss.ps.ps_ExprContext;
			a->b[1] = false;
			a->p[1] = NULL;
			if (sub == 0)
			{
				if (a->b[0])
				{
					MemoryContext old = MemoryContextSwitchTo(h->cxt);
					h->fb_rows = tuplestore_begin_heap(true, false, work_mem);
					MemoryContextSwitchTo(old);
				}
				h->fb_saved_slot = h->heapslot;
				h->heapslot = h->loadslot;
				h->fb_scan = sift_table_beginscan(h->heap, h->node->ss.ps.state->es_snapshot, 0, NULL);
			}
			else if (sub == 1)
			{
				while (table_scan_getnextslot(h->fb_scan, ForwardScanDirection, h->loadslot))
				{
					CHECK_FOR_INTERRUPTS();
					ResetExprContext(ec);
					ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
					if (!ExecQual(h->secure_expr, ec))
						continue;
					if (a->b[0] && ExecQual(h->quals, ec))
					{
						ExecClearTuple(h->rowslot);
						h->rowslot->tts_values[0] = ItemPointerGetDatum(&h->loadslot->tts_tid);
						h->rowslot->tts_isnull[0] = false;
						tuplestore_puttupleslot(h->fb_rows, ExecStoreVirtualTuple(h->rowslot));
					}
					a->b[1] = true;
					break;
				}
			}
			else if (sub == 2)
			{
				if (h->fb_scan)
					table_endscan(h->fb_scan);
				h->fb_scan = NULL;
				h->heapslot = h->fb_saved_slot;
				ExecClearTuple(h->loadslot);
			}
			else if (sub == 3)
			{
				MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
				bool isn;
				Datum d = ExecEvalExprSwitchContext(h->fb_doc[a->i[1]], ec, &isn);
				if (!isn)
				{
					text *t = DatumGetTextPP(d);
					a->p[1] = sift_doc_open(h->fb_an[a->i[1]], VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
				}
				MemoryContextSwitchTo(old);
			}
			else if (sub == 4)
			{
				if (h->fb_rows && tuplestore_gettupleslot(h->fb_rows, true, false, h->rowslot))
				{
					bool isn;
					ItemPointerData tid = *DatumGetItemPointer(slot_getattr(h->rowslot, 1, &isn));
					TupleTableSlot *sv = h->heapslot;
					SIFT_INVARIANT(table_tuple_fetch_row_version(h->heap, &tid, h->node->ss.ps.state->es_snapshot, h->loadslot), "sift: the score scan lost a row it kept");
					h->heapslot = h->loadslot;
					ResetExprContext(ec);
					ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
					h->heapslot = sv;
					a->b[1] = true;
				}
			}
			else if (sub == 5 && h->fb_rows)
				tuplestore_rescan(h->fb_rows);
			else if (sub == 6)
			{
				TupleTableSlot *sl = h->node->ss.ss_ScanTupleSlot;
				for (int i = 0; i < h->ncols; i++)
					if (h->col[i].kind == COL_SCORE)
						sl->tts_values[i] = sift_f4_datum((float4) a->f[0]);
					else if (h->col[i].kind == COL_MAX_SCORE)
						sl->tts_values[i] = sift_f4_datum((float4) a->f[1]);
				a->b[1] = ExecQual(h->cuts, ec);
				a->p[1] = a->b[1] ? sl : NULL;
			}
			else if (sub == 7 || sub == 8)
			{
				if (h->fb_rows)
					tuplestore_end(h->fb_rows);
				h->fb_rows = NULL;
				MemoryContextReset(h->cxt);
				if (sub == 8)
				{
					ExecDropSingleTupleTableSlot(h->rowslot);
					MemoryContextDelete(h->cxt);
					pfree(h);
				}
			}
			else if (sub == 9)
				ec->ecxt_scantuple = bm25a_csc_fill_slot(h, 0, 0);
		}
		else if (op == 27)
		{
			PlannerInfo *rt = a->p[0];
			RelOptInfo *rel = a->p[1];
			List *cl = a->p[4];
			int n = 0;
			foreach_node(RestrictInfo, ri, cl)
			{
				if (n < (int) a->i[0])
				{
					((Index *) a->p[5])[n] = ri->security_level;
					((bool *) a->p[6])[n] = ri->pseudoconstant;
					((bool *) a->p[7])[n] = reads_score_of((Node *) ri->clause, rel->relid);
				}
				n++;
			}
			a->i[1] = n;
			a->u[0] = rt->qual_security_level;
		}
		else if (op == 28)
		{
			PlannerInfo *rt = a->p[0];
			RelOptInfo *rel = a->p[1];
			CustomPath *bp = a->p[2];
			List *cl = a->p[4], *sec = NIL, *pln = NIL, *cuts = NIL, *ds = NIL, *qs = NIL, *any = NIL, *ixs = NIL;
			const int *ord = a->p[5];
			const uint8 *bkt = a->p[6];
			CustomScan *cs = makeNode(CustomScan);
			List *vars, *ex = NIL, *stl = NIL;
			ScoreRefs refs = {rel->relid, score_exprs(rt, rel)};
			int rn = 1;
			for (int i = 0; i < (int) a->i[0]; i++)
			{
				RestrictInfo *ri = list_nth_node(RestrictInfo, cl, ord[i]);
				Node *c = (Node *) ri->clause, *doc, *q;
				bool ia;
				Oid ix;
				if (bkt[i] == 0)
					continue;
				if (bkt[i] == 3)
				{
					cuts = lappend(cuts, c);
					continue;
				}
				if (bkt[i] == 1)
					sec = lappend(sec, c);
				else
					pln = lappend(pln, c);
				if (fb_match_ops(c, &doc, &q, &ia, &ix))
				{
					if (!OidIsValid(ix))
					{
						int cap = list_length(rel->indexlist), k = 0;
						if (cap > 0)
						{
							Oid *os = palloc(cap * sizeof(Oid));
							bool *fs = palloc(cap * sizeof(bool));
							foreach_node(IndexOptInfo, ii, rel->indexlist)
								if (!ii->hypothetical && (ii->indpred == NIL || ii->predOK) && sift_index_matches_key(ii, doc))
								{
									os[k] = ii->indexoid;
									fs[k++] = ii->indpred == NIL;
								}
							ix = sift_rs_bm25a_fb_select_key_index(os, fs, k);
							pfree(os);
							pfree(fs);
						}
					}
					ds = lappend(ds, copyObject(doc));
					qs = lappend(qs, copyObject(q));
					any = lappend_int(any, ia);
					ixs = lappend_oid(ixs, ix);
				}
			}
			vars = pull_var_clause((Node *) list_concat(list_concat_copy(rel->reltarget->exprs, list_concat_copy(sec, pln)), list_copy(cuts)), PVC_RECURSE_PLACEHOLDERS);
			foreach_node(Var, v, vars)
				if (v->varno == rel->relid)
					ex = list_append_unique(ex, v);
			score_walker((Node *) cuts, &refs);
			ex = list_concat(ex, refs.found);
			foreach_ptr(Node, e, ex)
				stl = lappend(stl, makeTargetEntry((Expr *) e, rn++, NULL, false));
			cs->scan.plan.targetlist = score_outputs(rt, rel, a->p[3]);
			cs->scan.scanrelid = rel->relid;
			cs->flags = bp->flags;
			cs->custom_scan_tlist = stl;
			cs->custom_private = list_make2(any, ixs);
			cs->custom_exprs = list_make5(ds, qs, sec, pln, cuts);
			cs->methods = &sift_fallback_plan_methods;
			a->p[7] = &cs->scan.plan;
		}
		else if (op == 29)
		{
			RelOptInfo *rel = a->p[1];
			Path seq = {.parent = rel, .pathtarget = rel->reltarget};
			double ct = cpu_tuple_cost;
			cost_seqscan(&seq, a->p[0], rel, NULL);
			a->f[0] = seq.total_cost;
			a->f[1] = rel->tuples;
			a->f[2] = rel->rows;
			a->f[3] = cpu_operator_cost;
			memcpy(&a->u[0], &ct, sizeof(double));
		}
		else if (op == 30)
		{
			RelOptInfo *rel = a->p[0];
			CustomPath *cp = makeNode(CustomPath);
			cp->path.pathtype = T_CustomScan;
			cp->path.parent = rel;
			cp->path.pathtarget = rel->reltarget;
			cp->path.rows = rel->rows;
			cp->path.startup_cost = a->f[0];
			cp->path.total_cost = a->f[1];
			cp->flags = CUSTOMPATH_SUPPORT_PROJECTION;
			cp->methods = &sift_fallback_path_methods;
			rel->pathlist = list_make1(cp);
			rel->partial_pathlist = NIL;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
