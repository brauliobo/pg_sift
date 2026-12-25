/*
 * host_pg/bm25_pg_a_facet.c - Thin PG leaf primitives for BM25 facets, RLS,
 * reduce, and F2 doc-value facets (Rust `r3_bm25_ffi::pg_a::facet*`).
 */
#include "host_pg/bm25_pg_a.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/objectaddress.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_index.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "parser/parse_oper.h"
#include "storage/predicate.h"
#include "utils/acl.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rls.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "agg/hybrid/hybrid.h"
#include "bm25/doc.h"
#include "bm25/eval/eval.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/facet/recheck.h"
#include "bm25/segment/segment.h"
#include "bm25/wbuf.h"
#include "col/am.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f1/lane.h"
#include "core/f1/live/live.h"
#include "core/f1/store/store.h"
#include "core/memtrack.h"
#include "core/quarantine/quarantine.h"
#include "core/spill_gate.h"
#include "core/spool.h"
#include "core/sql/sql.h"
#include "core/store/ops.h"
#include "core/tidbridge.h"
#include "table/dispatch.h"

extern SiftStatus bm25a_facet_eval_chunk_try(Relation h, Relation idx, SiftPlan *pl, MemoryContext cx, uint32 lo_sb, bool (*pcb) (void *, uint32, const uint64 *), void *parg, int64 *tot, SiftErrBuf *e);
extern SiftStatus bm25a_facet_wbuf_scan_try(SiftIndexState *fst, SiftStatus (*cb) (void *, uint32, uint16, const uint8 *, int), void *ctx, SiftErrBuf *e);
extern SiftStatus bm25a_facet_f2_chunk_run_try(Relation h, Relation idx, Relation cidx, const SiftStoreOps *ops, struct SiftStoreQuals *tq, MemoryContext cx, const uint8 *q, int ql, uint32 lo_sb, int leaf, bool (*pcb) (void *, uint32, const uint64 *), void *parg, SiftStatus (*rf) (void *), void *rarg, void (*scb) (void *, const Bm25aHybridBatch *), void *sarg, void **br_slot, void **rc_slot, uint64 *ntids, SiftErrBuf *e);

/* ---- Facet / RLS / Reduce / F2 leaves ---- */

typedef struct FctRls
{
	Relation heap;
	SiftVis vis;
	TupleTableSlot *slot;
	char *query;
} FctRls;

typedef struct FctSeg
{
	SiftSegment *seg;
	SiftDictIter *iter;
	const char *term;
	int len;
	SiftTermInfo info;
	SiftDocChunk dc;
} FctSeg;

typedef struct FctFwd
{
	Relation heap, findex;
	EState *estate;
	IndexInfo *fiinfo;
	TupleTableSlot *slot;
	SiftVis vis;
} FctFwd;

typedef struct FctBufSort
{
	TupleDesc desc;
	Tuplesortstate *sort;
	TupleTableSlot *put, *got;
} FctBufSort;

typedef struct FctRedSort
{
	Tuplesortstate *sort;
	TupleTableSlot *put, *got;
} FctRedSort;

static bool fct_next_range(void *arg, uint32 *lo, uint32 *hi)
{
	uint32 *f = arg;
	if (*f == UINT32_MAX)
		return false;
	*lo = *f;
	*hi = UINT32_MAX;
	*f = UINT32_MAX;
	return true;
}

SiftStatus bm25a_facet_eval_chunk_try(Relation h, Relation idx, SiftPlan *pl, MemoryContext cx, uint32 lo_sb, bool (*pcb) (void *, uint32, const uint64 *), void *parg, int64 *tot, SiftErrBuf *e)
{
	SiftStatus st;
	SIFT_HOST_TRY(e, st)
	{
		SiftFacetRecheck rc;
		MemoryContext old = MemoryContextSwitchTo(cx);
		uint32 cur = lo_sb;
		sift_facet_recheck_begin(&rc, h, idx, GetActiveSnapshot(), sift_plan_dir_version(pl));
		*tot = sift_eval_pages_ranges(pl, &rc.vis, sift_facet_recheck_verify, &rc, pcb, parg, fct_next_range, &cur);
		sift_facet_recheck_end(&rc);
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_facet_wbuf_scan_try(SiftIndexState *fst, SiftStatus (*cb) (void *, uint32, uint16, const uint8 *, int), void *ctx, SiftErrBuf *e)
{
	SiftStatus st;
	SIFT_HOST_TRY(e, st)
	{
		for (int i = 0; i < fst->dir->nsegs; i++)
		{
			const SiftSegEntry *en = &fst->dir->segs[i];
			SiftWbufReader *r;
			SiftWbufDoc doc;
			if (en->kind == SIFT_SEG_IMMUTABLE)
				continue;
			r = sift_wbuf_open(fst->index, en, CurrentMemoryContext, NULL, NULL);
			while (sift_wbuf_next(r, &doc))
			{
				CHECK_FOR_INTERRUPTS();
				if (doc.deleted || doc.nterms == 0)
					continue;
				if (cb(ctx, ItemPointerGetBlockNumber(&doc.tid), ItemPointerGetOffsetNumber(&doc.tid), (const uint8 *) doc.terms, doc.len[0]) != SIFT_STATUS_OK)
					break;
			}
			sift_wbuf_close(r);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

typedef struct F2SinkWrap
{
	int leaf;
	void (*cb) (void *, const Bm25aHybridBatch *);
	void *arg;
} F2SinkWrap;

static void f2_sink_tramp(void *arg, const SiftHybridBatch *b)
{
	F2SinkWrap *w = arg;
	const ColView *cv = &((const ColView *) b->cols)[w->leaf];
	Bm25aHybridBatch hb = {b->n, b->score != NULL, b->tid, b->live, cv->tag, cv->isnull, (const char *const *) cv->s, cv->slen};
	w->cb(w->arg, &hb);
}

SiftStatus bm25a_facet_f2_chunk_run_try(Relation h, Relation idx, Relation cidx, const SiftStoreOps *ops, struct SiftStoreQuals *tq, MemoryContext cx, const uint8 *q, int ql, uint32 lo_sb, int leaf, bool (*pcb) (void *, uint32, const uint64 *), void *parg, SiftStatus (*rf) (void *), void *rarg, void (*scb) (void *, const Bm25aHybridBatch *), void *sarg, void **br_slot, void **rc_slot, uint64 *ntids, SiftErrBuf *e)
{
	SiftStatus st;
	SIFT_HOST_TRY(e, st)
	{
		Snapshot snap = GetActiveSnapshot();
		SiftIndexState *ist = sift_state_open(idx, cx);
		SiftQuery *sq = sift_state_query(ist, (const char *) q, ql);
		SiftPlan *pl = sift_plan_bind(ist, &sq, 1, 0);
		SiftTidBridge *br = sift_tidbridge_create(cx, SIZE_MAX, SIFT_TBR_COMPACT);
		SiftFacetRecheck rc;
		uint32 cur = lo_sb;
		*br_slot = br;
		*rc_slot = &rc;
		sift_facet_recheck_begin(&rc, h, idx, snap, sift_plan_dir_version(pl));
		sift_eval_pages_ranges(pl, &rc.vis, sift_facet_recheck_verify, &rc, pcb, parg, fct_next_range, &cur);
		rf(rarg);
		sift_tidbridge_finalize(br);
		*ntids = br->ntids;
		if (br->ntids > 0)
		{
			SiftHybridScan sc = {.heap = h, .index = cidx, .snap = snap, .leaves = &leaf, .nleaves = 1, .bridge = br, .quals = tq};
			F2SinkWrap sw = {leaf, scb, sarg};
			ops->hybrid->scan(&sc, f2_sink_tramp, &sw);
		}
		sift_facet_recheck_end(&rc);
		sift_state_close(ist);
		*br_slot = NULL;
		*rc_slot = NULL;
	}
	SIFT_HOST_CATCH();
	return st;
}

static Relation fct_open_idx(Oid oid)
{
	Relation i = index_open(sift_rel_must_exist(oid), AccessShareLock);
	if (i->rd_rel->relam != sift_catalog()->am || i->rd_rel->relkind != RELKIND_INDEX)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift index", RelationGetRelationName(i))));
	if (!i->rd_index->indisvalid)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("index \"%s\" is not valid", RelationGetRelationName(i)), errhint("Wait for its CREATE INDEX CONCURRENTLY to finish, or REINDEX it.")));
	return i;
}

SiftStatus bm25a_leaf_facet(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
#ifdef SIFT_TESTING
			uint64 *st_add[20] = {&sift_facet_stats.binds, &sift_facet_stats.chunks, &sift_facet_stats.superblocks, &sift_facet_stats.dict_chunks, &sift_facet_stats.terms, NULL, &sift_facet_stats.f2_chunks, &sift_facet_stats.f2_sbs, &sift_facet_f2_hits, &sift_facet_f2_fallbacks, &sift_facet_stats.opens, &sift_facet_stats.docs, &sift_facet_stats.ordered, &sift_facet_stats.consumed, &sift_facet_stats.partials, &sift_facet_stats.emitted, &sift_facet_stats.visits, &sift_facet_stats.comparisons, &sift_facet_stats.nulls, NULL};
			int k = (int) a->i[0];
			if (k == 5)
				sift_facet_stats.peak_bytes = Max((Size) a->u[0], sift_facet_stats.peak_bytes);
			else if (k == 19)
				sift_facet_stats.sort_kb = Max(sift_facet_stats.sort_kb, a->u[0]);
			else if (k >= 0 && k < 20 && st_add[k])
				*st_add[k] += a->u[0];
#endif
		}
		else if (op == 1)
		{
			Relation idx = fct_open_idx((Oid) a->u[0]), fidx = fct_open_idx((Oid) a->u[1]), h;
			sift_quarantine_require(idx, "sift.facets");
			sift_quarantine_require(fidx, "sift.facets");
			h = table_open(idx->rd_index->indrelid, AccessShareLock);
			if (fidx->rd_index->indrelid != idx->rd_index->indrelid)
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("indexes \"%s\" and \"%s\" are on different tables", RelationGetRelationName(idx), RelationGetRelationName(fidx)), errhint("Create the keyword index on the table of the main index.")));
			if (sift_index_options(fidx)->analyzer != SIFT_ANALYZER_KEYWORD)
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("index \"%s\" is not a keyword index", RelationGetRelationName(fidx)), errhint("Create it with WITH (analyzer = keyword).")));
			if (!heap_attisnull(fidx->rd_indextuple, Anum_pg_index_indpred, NULL))
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" is a partial index", RelationGetRelationName(fidx)), errdetail("Rows outside its predicate would be counted as having no value."), errhint("Create the keyword index without a predicate and filter in the query.")));
			if (pg_class_aclcheck(RelationGetRelid(h), GetUserId(), ACL_SELECT) != ACLCHECK_OK)
				aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(h->rd_rel->relkind), RelationGetRelationName(h));
			a->p[1] = idx;
			a->p[2] = fidx;
			a->p[3] = h;
		}
		else if (op == 2)
			InitMaterializedSRF(a->p[0], 0);
		else if (op == 3)
		{
			Relation h = a->p[0];
			a->p[3] = NULL;
			if (check_enable_rls(RelationGetRelid(h), InvalidOid, false) == RLS_ENABLED)
			{
				FctRls *r = MemoryContextAllocZero(a->p[2], sizeof(FctRls));
				r->heap = h;
				r->slot = table_slot_create(h, NULL);
				r->query = MemoryContextStrdup(a->p[2], psprintf("SELECT ctid FROM ONLY %s WHERE ctid OPERATOR(pg_catalog.=) ANY ($1)", quote_qualified_identifier(get_namespace_name(RelationGetNamespace(h)), RelationGetRelationName(h))));
				sift_vis_begin(&r->vis, h, a->p[1] ? a->p[1] : GetActiveSnapshot(), NULL, 0);
				a->p[3] = r;
			}
		}
		else if (op == 4)
		{
			FctRls *r = a->p[0];
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->u[2] = sift_vis_fetch(&r->vis, &tid, r->slot) ? (((uint64) ItemPointerGetBlockNumber(&tid) << 16) | ItemPointerGetOffsetNumber(&tid)) : 0;
		}
		else if (op == 5)
		{
			FctRls *r = a->p[0];
			uint64 *vs = a->p[1], n = a->u[0];
			Datum *es = palloc(n * sizeof(Datum));
			ItemPointerData *ts = palloc(n * sizeof(ItemPointerData));
			Oid at = TIDARRAYOID;
			Datum arg;
			for (uint64 i = 0; i < n; i++)
			{
				ItemPointerSet(&ts[i], (BlockNumber) (vs[i] >> 16), (OffsetNumber) (vs[i] & 0xFFFF));
				es[i] = PointerGetDatum(&ts[i]);
			}
			arg = PointerGetDatum(construct_array(es, (int) n, TIDOID, sizeof(ItemPointerData), false, TYPALIGN_SHORT));
			SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "sift.facets: SPI_connect failed");
			SIFT_INVARIANT(SPI_execute_with_args(r->query, 1, &at, &arg, NULL, true, 0) == SPI_OK_SELECT, "sift.facets: the row-level security read failed");
			a->u[1] = SPI_processed;
			for (uint64 i = 0; i < SPI_processed; i++)
			{
				bool isn;
				ItemPointer tp = DatumGetItemPointer(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isn));
				vs[i] = ((uint64) ItemPointerGetBlockNumber(tp) << 16) | ItemPointerGetOffsetNumber(tp);
			}
			SPI_finish();
			pfree(es);
			pfree(ts);
		}
		else if (op == 6 && a->p[0])
		{
			FctRls *r = a->p[0];
			sift_vis_end(&r->vis);
			ExecDropSingleTupleTableSlot(r->slot);
			pfree(r->query);
			pfree(r);
		}
		else if (op == 7)
		{
			SiftIndexState *ist = sift_state_open(a->p[0], a->p[2]);
			SiftQuery *q = sift_state_query(ist, a->p[3], (int) a->i[0]);
			Snapshot sn = GetActiveSnapshot();
			PredicateLockRelation(a->p[1], sn);
			a->p[4] = ist;
			a->p[5] = sift_plan_bind(ist, &q, 1, 0);
			a->p[6] = sn;
		}
		else if (op == 8)
		{
			SiftIndexState *ist = sift_state_open(a->p[0], a->p[1]);
			a->p[2] = ist;
			a->i[0] = ist->dir->nsegs;
		}
		else if (op == 10)
		{
			SiftIndexState *fst = a->p[1];
			uint64 n = 0;
			for (int i = 0; i < fst->dir->nsegs; i++)
				if (fst->dir->segs[i].kind == SIFT_SEG_IMMUTABLE)
				{
					SiftSegHeaderData *h = sift_seg_read_header(a->p[0], &fst->dir->segs[i]);
					n += h->nterms;
					pfree(h);
					if (n > a->u[0])
						break;
				}
			a->u[1] = n;
		}
		else if (op == 11)
		{
			SiftIndexState *fst = a->p[1];
			bool *df = a->p[3];
			FctSeg *fs = MemoryContextAllocZero(a->p[2], Max(fst->dir->nsegs, 1) * sizeof(FctSeg));
			int n = 0;
			for (int i = 0; i < fst->dir->nsegs; i++)
			{
				const SiftSegEntry *en = &fst->dir->segs[i];
				if (en->kind != SIFT_SEG_IMMUTABLE)
					continue;
				fs[n].seg = sift_seg_open(a->p[0], en, a->p[2]);
				if (n < (int) a->i[0])
					df[n] = (en->flags & SIFT_SEG_DIRTY) != 0;
				n++;
			}
			a->p[4] = fs;
			a->i[1] = n;
		}
		else if (op == 12)
		{
			FctSeg *fs = a->p[0];
			for (int i = 0; i < (int) a->i[0]; i++)
				sift_seg_close(fs[i].seg);
		}
		else if (op == 13)
		{
			FctSeg *fs = &((FctSeg *) a->p[0])[a->i[0]];
			if (!sift_seg_docs(fs->seg, (uint32) a->u[0], &fs->dc))
			{
				sift_sr_release(&fs->seg->sr);
				a->i[1] = -1;
			}
			else if (!fs->dc.dirty)
			{
				sift_sr_release(&fs->seg->sr);
				a->i[1] = 0;
			}
			else
				a->i[1] = 1;
		}
		else if (op == 14)
		{
			FctSeg *fs = &((FctSeg *) a->p[0])[a->i[0]];
			sift_seg_page_live(fs->seg, &fs->dc, (int) a->i[1], a->p[1]);
		}
		else if (op == 15)
			sift_sr_release(&((FctSeg *) a->p[0])[a->i[0]].seg->sr);
		else if (op == 16)
		{
			FctSeg *fs = a->p[0];
			for (int i = 0; i < (int) a->i[0]; i++)
				fs[i].iter = sift_dict_iter(fs[i].seg->dict, NULL, 0, a->p[1]);
		}
		else if (op == 17)
		{
			FctSeg *fs = &((FctSeg *) a->p[0])[a->i[0]];
			a->b[0] = sift_dict_iter_next(fs->iter, &fs->term, &fs->len, &fs->info);
			sift_sr_release(&fs->seg->sr);
			a->p[1] = (void *) fs->term;
			a->i[1] = fs->len;
		}
		else if (op == 18)
		{
			FctSeg *fs = &((FctSeg *) a->p[0])[a->i[0]];
			a->b[0] = (fs->info.flags & SIFT_TERM_INLINE) != 0;
			a->p[1] = fs->info.inline_keys;
			a->u[0] = fs->info.df;
		}
		else if (op == 19)
		{
			FctSeg *fs = &((FctSeg *) a->p[0])[a->i[0]];
			a->p[2] = sift_post_cursor(sift_post_open(&fs->seg->sr, &fs->info, a->p[1]));
		}
		else if (op == 21)
		{
			sift_sr_release(&((FctSeg *) a->p[0])[a->i[0]].seg->sr);
			MemoryContextReset(a->p[1]);
		}
		else if (op == 22)
		{
			FctFwd *fw = palloc0(sizeof(FctFwd));
			fw->heap = a->p[0];
			fw->findex = a->p[1];
			fw->estate = CreateExecutorState();
			fw->fiinfo = BuildIndexInfo(fw->findex);
			fw->slot = table_slot_create(fw->heap, NULL);
			sift_vis_begin(&fw->vis, fw->heap, GetActiveSnapshot(), NULL, 0);
			a->p[2] = fw;
		}
		else if (op == 23)
		{
			FctFwd *fw = a->p[0];
			ItemPointerData tid;
			a->i[0] = 0;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			if (sift_vis_fetch(&fw->vis, &tid, fw->slot))
			{
				MemoryContext old = MemoryContextSwitchTo(a->p[2]);
				text *doc;
				ResetPerTupleExprContext(fw->estate);
				doc = sift_bm25_slot_doc(fw->heap, fw->findex, fw->fiinfo, fw->slot, fw->estate);
				if (doc)
				{
					SiftTermFreq *ts;
					uint32 dl;
					if (sift_analyze_doc(((SiftIndexState *) a->p[1])->analyzer, VARDATA_ANY(doc), VARSIZE_ANY_EXHDR(doc), &ts, &dl) > 0)
					{
						memcpy(a->p[3], ts[0].term, ts[0].len);
						a->i[0] = ts[0].len;
					}
				}
				MemoryContextSwitchTo(old);
				MemoryContextReset(a->p[2]);
			}
		}
		else if (op == 24)
		{
			FctFwd *fw = a->p[0];
			sift_vis_end(&fw->vis);
			ExecDropSingleTupleTableSlot(fw->slot);
			FreeExecutorState(fw->estate);
			pfree(fw);
		}
		else if (op == 25)
		{
			int sub = (int) a->i[0];
			FctBufSort **sp = a->p[1];
			if (sub == 0)
			{
				FctBufSort *bs = palloc0(sizeof(*bs));
				AttrNumber col = 1;
				Oid sop = ByteaLessOperator, coll = InvalidOid;
				bool nf = false;
				bs->desc = CreateTemplateTupleDesc(1);
				TupleDescInitEntry(bs->desc, 1, "r", BYTEAOID, -1, 0);
				sift_tupdesc_finalize(bs->desc);
				bs->sort = tuplesort_begin_heap(bs->desc, 1, &col, &sop, &coll, &nf, (int) a->i[1], NULL, TUPLESORT_NONE);
				bs->put = MakeSingleTupleTableSlot(bs->desc, &TTSOpsVirtual);
				*sp = bs;
			}
			else if (sub == 1)
			{
				FctBufSort *bs = *sp;
				char raw[VARHDRSZ + 8 + SIFT_MAX_TERM_BYTES] pg_attribute_aligned(MAXIMUM_ALIGNOF);
				SET_VARSIZE(raw, VARHDRSZ + (Size) a->i[2]);
				memcpy(VARDATA(raw), a->p[0], (Size) a->i[2]);
				ExecClearTuple(bs->put);
				bs->put->tts_values[0] = PointerGetDatum(raw);
				bs->put->tts_isnull[0] = false;
				tuplesort_puttupleslot(bs->sort, ExecStoreVirtualTuple(bs->put));
			}
			else if (sub == 2)
			{
				FctBufSort *bs = *sp;
				ExecDropSingleTupleTableSlot(bs->put);
				bs->put = NULL;
				bs->got = MakeSingleTupleTableSlot(bs->desc, &TTSOpsMinimalTuple);
				tuplesort_performsort(bs->sort);
#ifdef SIFT_TESTING
				{
					TuplesortInstrumentation ti;
					tuplesort_get_stats(bs->sort, &ti);
					if (ti.spaceType == SORT_SPACE_TYPE_DISK)
						sift_facet_stats.order_disk_kb += ti.spaceUsed;
					else
						sift_facet_stats.order_mem_kb += ti.spaceUsed;
				}
#endif
			}
			else if (sub == 3)
			{
				FctBufSort *bs = *sp;
				a->b[0] = tuplesort_gettupleslot(bs->sort, true, false, bs->got, NULL);
				if (a->b[0])
				{
					bool isn;
					Datum v = slot_getattr(bs->got, 1, &isn);
					bytea *rc = DatumGetByteaPP(v);
					int ln = VARSIZE_ANY_EXHDR(rc);
					memcpy(a->p[2], VARDATA_ANY(rc), Min(ln, (int) a->i[3]));
					a->i[4] = ln;
					if ((Pointer) rc != DatumGetPointer(v))
						pfree(rc);
					ExecClearTuple(bs->got);
				}
			}
			else if (sub == 4 && *sp)
			{
				FctBufSort *bs = *sp;
				if (bs->got)
					ExecDropSingleTupleTableSlot(bs->got);
				if (bs->put)
					ExecDropSingleTupleTableSlot(bs->put);
				if (bs->sort)
					tuplesort_end(bs->sort);
				FreeTupleDesc(bs->desc);
				pfree(bs);
				*sp = NULL;
			}
		}
		else if (op == 26)
		{
			int sub = (int) a->i[0];
			ReturnSetInfo *rs = a->p[0];
			void **sp = a->p[2];
			if (sub == 0)
			{
				FctRedSort *rd = palloc0(sizeof(*rd));
				AttrNumber cols[] = {2, 1};
				Oid ops[] = {InvalidOid, TextLessOperator}, colls[] = {InvalidOid, C_COLLATION_OID};
				bool nf[] = {false, false}, bnd = !a->b[0] && a->i[2] > 0;
				int fst = a->b[0] ? 1 : 0;
				if (!a->b[0])
					get_sort_group_operators(INT8OID, false, false, true, NULL, NULL, &ops[0], NULL);
				rd->sort = tuplesort_begin_heap(rs->setDesc, 2 - fst, cols + fst, ops + fst, colls + fst, nf + fst, (int) a->i[1], NULL, bnd ? TUPLESORT_ALLOWBOUNDED : TUPLESORT_NONE);
				if (bnd)
					tuplesort_set_bound(rd->sort, a->i[2]);
				rd->put = MakeSingleTupleTableSlot(rs->setDesc, &TTSOpsVirtual);
				rd->got = MakeSingleTupleTableSlot(rs->setDesc, &TTSOpsMinimalTuple);
				*sp = rd;
			}
			else if (sub == 1)
			{
				FctRedSort *rd = *sp;
				text *t = a->p[1] ? cstring_to_text_with_len(a->p[1], (int) a->i[3]) : NULL;
				rd->put->tts_values[0] = PointerGetDatum(t);
				rd->put->tts_values[1] = Int64GetDatum(a->i[4]);
				rd->put->tts_isnull[0] = t == NULL;
				rd->put->tts_isnull[1] = false;
				tuplesort_puttupleslot(rd->sort, ExecStoreVirtualTuple(rd->put));
				ExecClearTuple(rd->put);
				if (t)
					pfree(t);
			}
			else if (sub == 2)
			{
				FctRedSort *rd = *sp;
				tuplesort_performsort(rd->sort);
#ifdef SIFT_TESTING
				{
					TuplesortInstrumentation ti;
					tuplesort_get_stats(rd->sort, &ti);
					if (ti.spaceType == SORT_SPACE_TYPE_DISK)
					{
						if (a->b[0])
						{
							sift_facet_stats.partial_disk_kb += ti.spaceUsed;
							SIFT_SPILL_GATE(SIFT_TEST_PHASE_FACET_SPILL);
						}
						else
							sift_facet_stats.final_disk_kb += ti.spaceUsed;
					}
				}
#endif
			}
			else if (sub == 3)
			{
				FctRedSort *rd = *sp;
				a->b[1] = tuplesort_gettupleslot(rd->sort, true, false, rd->got, NULL);
				if (a->b[1])
				{
					bool isn;
					Datum v = slot_getattr(rd->got, 1, &isn);
					text *t = DatumGetTextPP(v);
					int sz = VARSIZE_ANY_EXHDR(t);
					memcpy(a->p[3], VARDATA_ANY(t), Min(sz, (int) a->i[5]));
					a->i[3] = sz;
					a->i[4] = DatumGetInt64(slot_getattr(rd->got, 2, &isn));
					if ((Pointer) t != DatumGetPointer(v))
						pfree(t);
				}
			}
			else if (sub == 4 || sub == 5)
			{
				FctRedSort *rd = *sp;
				if (sub == 5)
					for (int64 i = 0; (a->i[2] < 0 || i < a->i[2]) && tuplesort_gettupleslot(rd->sort, true, false, rd->got, NULL); i++)
					{
						CHECK_FOR_INTERRUPTS();
						tuplestore_puttupleslot(rs->setResult, rd->got);
					}
				ExecDropSingleTupleTableSlot(rd->got);
				ExecDropSingleTupleTableSlot(rd->put);
				tuplesort_end(rd->sort);
				pfree(rd);
				*sp = NULL;
			}
			else if (sub == 6)
				*sp = sift_spool_budget((Size) a->i[1]);
			else if (sub == 7)
			{
				int ln = (int) a->i[3];
				sift_spool_write(*sp, &a->i[4], sizeof(int64));
				sift_spool_write(*sp, &ln, sizeof(int));
				sift_spool_write(*sp, a->p[1], ln);
			}
			else if (sub == 8)
			{
				a->i[4] = (int64) sift_spool_len(*sp);
#ifdef SIFT_TESTING
				sift_facet_stats.handoff_bytes += sift_spool_len(*sp);
#endif
				sift_spool_rewind(*sp);
			}
			else if (sub == 9)
			{
				int ln = 0;
				sift_spool_read(*sp, &a->i[4], sizeof(int64));
				sift_spool_read(*sp, &ln, sizeof(int));
				sift_spool_read(*sp, a->p[3], ln);
				a->i[3] = ln;
			}
			else if (sub == 10 && *sp)
			{
				sift_spool_close(*sp);
				*sp = NULL;
			}
		}
		else if (op == 27)
			a->i[1] = sift_mem_sort_kb((int) a->i[0]);
		else if (op == 28)
		{
			Relation h = a->p[0], fidx = a->p[1], cidx = NULL;
			const SiftStoreOps *ops = NULL;
			int leaf = -1;
			bool ok = false, ist = false;
			a->b[0] = false;
			if (IndexRelationGetNumberOfKeyAttributes(fidx) == 1 && fidx->rd_index->indkey.values[0] > 0)
			{
				AttrNumber att = fidx->rd_index->indkey.values[0];
				Oid typ = TupleDescAttr(RelationGetDescr(h), att - 1)->atttypid;
				if (typ == TEXTOID || typ == VARCHAROID)
				{
					if (sift_tbl_is_table(h))
					{
						SiftStoreSchema ts;
						if (!sift_index_quarantined(h) && sift_store_ops_serves_hybrid(ops = sift_store_ops_for_oid(RelationGetRelid(h), true)) && ops->hybrid->facet_docvalues && ops->zone && ops->schema(RelationGetRelid(h), true, &ts) && att <= ts.natts && ts.att_first[att] >= 0 && ts.leaves->cols[ts.att_first[att]].store == SIFT_COLS_STR)
						{
							leaf = ts.att_first[att];
							ist = ok = true;
						}
					}
					else
						foreach_oid(id, RelationGetIndexList(h))
						{
							Relation ix = index_open(id, AccessShareLock);
							if (ix->rd_index->indisvalid && ix->rd_index->indisready && heap_attisnull(ix->rd_indextuple, Anum_pg_index_indpred, NULL) && sift_store_ops_may_own(ix->rd_rel->relam, false))
							{
								if (sift_index_quarantined(ix))
									sift_quarantine_planned(ix);
								else if (sift_store_ops_serves_hybrid(ops = sift_store_ops_for_oid(id, false)) && ops->hybrid->facet_docvalues)
									for (int i = 0; i < ix->rd_index->indnatts; i++)
										if (ix->rd_index->indkey.values[i] == att && sift_col_rel(ix)->schema->cols[sift_col_rel(ix)->first[i + 1]].store == SIFT_COLS_STR)
										{
											leaf = sift_col_rel(ix)->first[i + 1];
											cidx = ix;
											ok = true;
											break;
										}
							}
							if (ok)
								break;
							index_close(ix, AccessShareLock);
						}
					if (ok)
					{
						SiftAnalyzerConfig cfg;
						sift_analyzer_config_from_options(sift_index_options(fidx), &cfg);
						a->b[0] = true;
						a->i[0] = att;
						a->i[1] = leaf;
						a->p[3] = cidx;
						a->p[4] = (void *) ops;
						a->p[5] = ist ? ops->zone->compile_quals(h, NIL, NIL, a->p[2]) : NULL;
						a->p[6] = sift_analyzer_create(&cfg, a->p[2]);
						PredicateLockRelation(h, GetActiveSnapshot());
					}
				}
			}
		}
		else if (op == 29)
		{
			if (a->p[1])
				sift_tidbridge_add_page_mask(a->p[0], (BlockNumber) a->u[0], a->p[1]);
			a->u[1] = sift_tidbridge_bytes(a->p[0]);
		}
		else if (op == 30)
			a->i[1] = sift_tidbridge_probe_vec(a->p[0], a->p[1], a->p[2], (int) a->i[0], a->p[3], NULL);
		else if (op == 31)
		{
			SiftFacetRecheck *rc = a->p[0];
			ItemPointerData tid;
			a->p[1] = NULL;
			a->b[0] = false;
			sift_f2_tid_set(&tid, a->u[0]);
			if (sift_vis_fetch(&rc->vis, &tid, rc->slot))
			{
				bool isn;
				Datum d = slot_getattr(rc->slot, (AttrNumber) a->i[0], &isn);
				if (!isn)
				{
					text *t = DatumGetTextPP(d);
					a->p[1] = t;
					a->b[0] = (Pointer) t != DatumGetPointer(d);
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
