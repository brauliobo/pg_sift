/*
 * bm25/facet/f2_facet.c - Format 2.1 sift.facets() over f2 columnar doc-values.
 *
 * When a covering f2 columnar store (sift_table or non-partial sift_col index) holds the
 * column indexed by the keyword facet index, aggregate facet counts directly over decoded
 * f2 doc-values driven by a compact BM25 match bitmap (SiftTidBridge) in a single pass,
 * eliminating O(chunks * total_vocab) keyword-index dictionary walks.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_index.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "parser/parse_oper.h"
#include "port/pg_bitutils.h"
#include "storage/predicate.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"

#include "agg/hybrid/hybrid.h"
#include "bm25/analyze/analyze.h"
#include "bm25/doc.h"
#include "bm25/eval/eval.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/facet/rls.h"
#include "col/am.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/quarantine/quarantine.h"
#include "core/sift.h"
#include "core/store/ops.h"
#include "core/tidbridge.h"
#include "table/dispatch.h"

typedef struct F2FacetKey
{
	uint32		len;
	char		term[SIFT_MAX_TERM_BYTES];
} F2FacetKey;

typedef struct F2FacetEntry
{
	F2FacetKey	key;
	int64		count;
} F2FacetEntry;

typedef struct F2FacetRange
{
	uint32		lo;
	uint32		hi;
	bool		given;
} F2FacetRange;

typedef struct F2FacetCtx
{
	MemoryContext mcxt;
	MemoryContext chunkcx;
	MemoryContext hashcx;
	Relation	heap;
	Relation	index;
	Relation	findex;
	Relation	col_index;
	const SiftStoreOps *ops;
	bool		is_table;
	AttrNumber	attno;
	int			leaf;
	SiftAnalyzer *fan;
	SiftTidBridge *br;
	Size		budget;
	uint32		last_sb;
	uint32		cutoff_sb;
	bool		has_sb;
	bool		chunk_cut;
	int64		total;
	int64		counted;
	HTAB	   *htab;
	long		htab_max;
	Tuplesortstate *agg;
	TupleDesc	desc;
	TupleTableSlot *in_slot;
	/* visibility / phrase recheck / unsure-row fallback */
	SiftVis		vis;
	IndexInfo  *iinfo;
	TupleTableSlot *slot;
	EState	   *estate;
	SiftFacetRls *rls;
} F2FacetCtx;

static bool
find_f2_store(Relation heap, AttrNumber attno, const SiftStoreOps **ops_out,
			  Relation *col_idx_out, int *leaf_out, bool *is_table_out)
{
	Oid			heapoid = RelationGetRelid(heap);

	*ops_out = NULL;
	*col_idx_out = NULL;
	*leaf_out = -1;
	*is_table_out = false;

	if (sift_tbl_is_table(heap))
	{
		const SiftStoreOps *ops;
		SiftStoreSchema tsch;

		if (sift_index_quarantined(heap))
			return false;
		ops = sift_store_ops_for_oid(heapoid, true);
		if (sift_store_ops_serves_hybrid(ops) && ops->hybrid->facet_docvalues &&
			ops->zone != NULL && ops->schema(heapoid, true, &tsch) &&
			attno > 0 && attno <= tsch.natts && tsch.att_first[attno] >= 0)
		{
			int			leaf = tsch.att_first[attno];
			const SiftColDef *def = &tsch.leaves->cols[leaf];

			if (def->store == SIFT_COLS_STR)
			{
				*ops_out = ops;
				*leaf_out = leaf;
				*is_table_out = true;
				return true;
			}
		}
		return false;
	}

	foreach_oid(ixid, RelationGetIndexList(heap))
	{
		Relation	idx = index_open(ixid, AccessShareLock);
		const SiftStoreOps *ops;

		if (idx->rd_index->indisvalid && idx->rd_index->indisready &&
			heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL) &&
			sift_store_ops_may_own(idx->rd_rel->relam, false))
		{
			if (sift_index_quarantined(idx))
				sift_quarantine_planned(idx);
			else if (sift_store_ops_serves_hybrid(ops = sift_store_ops_for_oid(ixid, false)) &&
					 ops->hybrid->facet_docvalues)
			{
				for (int i = 0; i < idx->rd_index->indnatts; i++)
				{
					if (idx->rd_index->indkey.values[i] == attno)
					{
						int			leaf = sift_col_rel(idx)->first[i + 1];
						const SiftColDef *def = &sift_col_rel(idx)->schema->cols[leaf];

						if (def->store == SIFT_COLS_STR)
						{
							*ops_out = ops;
							*col_idx_out = idx;
							*leaf_out = leaf;
							return true;
						}
					}
				}
			}
		}
		index_close(idx, AccessShareLock);
	}
	return false;
}

static void
put_tuple(Tuplesortstate *ts, TupleTableSlot *slot, const char *term, int len, int64 count)
{
	ExecClearTuple(slot);
	if (term != NULL)
	{
		slot->tts_values[0] = PointerGetDatum(cstring_to_text_with_len(term, len));
		slot->tts_isnull[0] = false;
	}
	else
		slot->tts_isnull[0] = true;
	slot->tts_values[1] = Int64GetDatum(count);
	slot->tts_isnull[1] = false;
	ExecStoreVirtualTuple(slot);
	tuplesort_puttupleslot(ts, slot);
	if (term != NULL)
		pfree(DatumGetPointer(slot->tts_values[0]));
}

static HTAB *
create_htab(MemoryContext cx, long nelem)
{
	HASHCTL		ctl;

	memset(&ctl, 0, sizeof(ctl));
	ctl.keysize = sizeof(F2FacetKey);
	ctl.entrysize = sizeof(F2FacetEntry);
	ctl.hcxt = cx;
	return hash_create("sift f2 facets", nelem, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static void
flush_htab_to_agg(F2FacetCtx *c)
{
	HASH_SEQ_STATUS seq;
	F2FacetEntry *e;

	if (c->agg == NULL)
	{
		AttrNumber	col = 1;
		Oid			op = TextLessOperator,
					coll = C_COLLATION_OID;
		bool		nf = false;

		c->agg = tuplesort_begin_heap(c->desc, 1, &col, &op, &coll, &nf, work_mem, NULL, TUPLESORT_NONE);
	}
	hash_seq_init(&seq, c->htab);
	while ((e = hash_seq_search(&seq)) != NULL)
		put_tuple(c->agg, c->in_slot, e->key.term, (int) e->key.len, e->count);
	MemoryContextReset(c->hashcx);
	c->htab = create_htab(c->hashcx, 1024);
}

static void
add_value(F2FacetCtx *c, const char *str, int len)
{
	SiftTermFreq *terms;
	uint32		dl;
	int			nterms;
	F2FacetKey	k;
	F2FacetEntry *e;
	bool		found;

	nterms = sift_analyze_doc(c->fan, str, len, &terms, &dl);
	if (nterms <= 0)
		return;
	memset(&k, 0, sizeof(k));
	k.len = terms[0].len;
	memcpy(k.term, terms[0].term, k.len);
	e = hash_search(c->htab, &k, HASH_ENTER, &found);
	if (!found)
		e->count = 0;
	e->count++;
	c->counted++;
	if (!found && hash_get_num_entries(c->htab) >= c->htab_max)
		flush_htab_to_agg(c);
}

static bool
f2_facet_verify(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	F2FacetCtx *c = arg;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	if (!sift_vis_fetch(&c->vis, tid, c->slot))
		return false;
	if (!want_doc)
		return true;
	ResetPerTupleExprContext(c->estate);
	GetPerTupleExprContext(c->estate)->ecxt_scantuple = c->slot;
	FormIndexDatum(c->iinfo, c->slot, c->estate, values, isnull);
	*doc = sift_bm25_assemble_doc(c->index, values, isnull, CurrentMemoryContext);
	return *doc != NULL;
}

static bool
f2_add_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	F2FacetCtx *c = arg;
	uint32		sb = sift_block_sb(blk);

	if (c->has_sb && sb != c->last_sb && sift_tidbridge_bytes(c->br) >= c->budget)
	{
		c->cutoff_sb = sb;
		c->chunk_cut = true;
		return false;
	}
	sift_tidbridge_add_page_mask(c->br, blk, offmask);
	c->last_sb = sb;
	c->has_sb = true;
	return true;
}

static bool
f2_queue_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	return sift_facet_rls_page(((F2FacetCtx *) arg)->rls, blk, offmask);
}

static bool
f2_next_range(void *arg, uint32 *lo, uint32 *hi)
{
	F2FacetRange *r = arg;

	if (r->given)
		return false;
	r->given = true;
	*lo = r->lo;
	*hi = r->hi;
	return true;
}

static void
f2_facet_sink(void *arg, const SiftHybridBatch *b)
{
	F2FacetCtx *c = arg;
	const ColView *cv = &((const ColView *) b->cols)[c->leaf];
	const int	nw = (b->n + 63) / 64;
	const uint64 *live;
	uint64	   *probed = NULL;

	if (b->n <= 0)
		return;
	if (b->score != NULL)
		live = b->live;
	else
	{
		probed = palloc(Max(nw, 1) * sizeof(uint64));
		if (sift_tidbridge_probe_vec(c->br, b->tid, b->live, b->n, probed, NULL) == 0)
		{
			pfree(probed);
			return;
		}
		live = probed;
	}
	for (int w = 0; w < nw; w++)
	{
		for (uint64 m = live[w]; m; m &= m - 1)
		{
			int			r = w * 64 + pg_rightmost_one_pos64(m);

			if (cv->tag != NULL && cv->tag[r] != 0)
			{
				ItemPointerData tid;
				bool		isnull;
				Datum		d;

				sift_f2_tid_set(&tid, b->tid[r]);
				if (sift_vis_fetch(&c->vis, &tid, c->slot))
				{
					d = slot_getattr(c->slot, c->attno, &isnull);
					if (!isnull)
					{
						text	   *t = DatumGetTextPP(d);

						add_value(c, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
						if ((Pointer) t != DatumGetPointer(d))
							pfree(t);
					}
				}
			}
			else if (cv->isnull == NULL || !cv->isnull[r])
				add_value(c, cv->s[r], (int) cv->slen[r]);
		}
	}
	if (probed != NULL)
		pfree(probed);
}

static void
finish_sort(F2FacetCtx *c, ReturnSetInfo *rsinfo, int64 lim, bool nulls)
{
	AttrNumber	cols[] = {2, 1};
	Oid			ops[] = {InvalidOid, TextLessOperator},
				colls[] = {InvalidOid, C_COLLATION_OID};
	bool		nf[] = {false, false};
	Tuplesortstate *sort;
	TupleTableSlot *out = MakeSingleTupleTableSlot(c->desc, &TTSOpsMinimalTuple);

	get_sort_group_operators(INT8OID, false, false, true, NULL, NULL, &ops[0], NULL);
	sort = tuplesort_begin_heap(c->desc, 2, cols, ops, colls, nf, work_mem, NULL,
								lim > 0 ? TUPLESORT_ALLOWBOUNDED : TUPLESORT_NONE);
	if (lim > 0)
		tuplesort_set_bound(sort, lim);
	if (c->agg != NULL)
	{
		TupleTableSlot *aslot = MakeSingleTupleTableSlot(c->desc, &TTSOpsMinimalTuple);
		char		cur_term[SIFT_MAX_TERM_BYTES];
		int			cur_len = 0;
		int64		cur_sum = 0;
		bool		has_cur = false;

		flush_htab_to_agg(c);
		tuplesort_performsort(c->agg);
		while (tuplesort_gettupleslot(c->agg, true, false, aslot, NULL))
		{
			bool		isnull;
			Datum		d0 = slot_getattr(aslot, 1, &isnull);
			text	   *t = DatumGetTextPP(d0);
			int			len = VARSIZE_ANY_EXHDR(t);
			int64		cnt = DatumGetInt64(slot_getattr(aslot, 2, &isnull));

			CHECK_FOR_INTERRUPTS();
			if (has_cur && sift_term_cmp(cur_term, cur_len, VARDATA_ANY(t), len) == 0)
				cur_sum += cnt;
			else
			{
				if (has_cur)
					put_tuple(sort, c->in_slot, cur_term, cur_len, cur_sum);
				memcpy(cur_term, VARDATA_ANY(t), len);
				cur_len = len;
				cur_sum = cnt;
				has_cur = true;
			}
			if ((Pointer) t != DatumGetPointer(d0))
				pfree(t);
		}
		if (has_cur)
			put_tuple(sort, c->in_slot, cur_term, cur_len, cur_sum);
		ExecDropSingleTupleTableSlot(aslot);
		tuplesort_end(c->agg);
	}
	else
	{
		HASH_SEQ_STATUS seq;
		F2FacetEntry *e;

		hash_seq_init(&seq, c->htab);
		while ((e = hash_seq_search(&seq)) != NULL)
			put_tuple(sort, c->in_slot, e->key.term, (int) e->key.len, e->count);
	}
	if (nulls && c->total > c->counted)
		put_tuple(sort, c->in_slot, NULL, 0, c->total - c->counted);
	tuplesort_performsort(sort);
	for (int64 i = 0; (lim < 0 || i < lim) && tuplesort_gettupleslot(sort, true, false, out, NULL); i++)
	{
		CHECK_FOR_INTERRUPTS();
		tuplestore_puttupleslot(rsinfo->setResult, out);
	}
	ExecDropSingleTupleTableSlot(out);
	tuplesort_end(sort);
}

#ifdef SIFT_TESTING
uint64		sift_facet_f2_hits;
uint64		sift_facet_f2_fallbacks;
#endif

static inline bool
facet_f2_miss(void)
{
#ifdef SIFT_TESTING
	sift_facet_f2_fallbacks++;
#endif
	return false;
}

bool
sift_facets_try_f2(ReturnSetInfo *rsinfo, Relation heap, Relation index, Relation findex,
				   const char *query, int qlen, int64 lim, bool nulls, MemoryContext mcxt)
{
	AttrNumber	attno;
	Oid			typid;
	const SiftStoreOps *ops;
	Relation	col_idx;
	int			leaf;
	bool		is_table;
	F2FacetCtx	c = {0};
	SiftAnalyzerConfig fcfg;
	Snapshot	snapshot = GetActiveSnapshot();
	struct SiftStoreQuals *tquals = NULL;
	uint32		lo_sb = 0;

	if (sift_format_version < SIFT_F2_FMT_2_1)
		return facet_f2_miss();
	if (IndexRelationGetNumberOfKeyAttributes(findex) != 1 || findex->rd_index->indkey.values[0] <= 0)
		return facet_f2_miss();
	attno = findex->rd_index->indkey.values[0];
	typid = TupleDescAttr(RelationGetDescr(heap), attno - 1)->atttypid;
	if (typid != TEXTOID && typid != VARCHAROID)
		return facet_f2_miss();
	if (!find_f2_store(heap, attno, &ops, &col_idx, &leaf, &is_table))
		return facet_f2_miss();

	c.mcxt = mcxt;
	c.chunkcx = sift_mem_allocset_create(mcxt, "sift f2 facet chunk");
	c.hashcx = sift_mem_allocset_create(mcxt, "sift f2 facet hash");
	c.heap = heap;
	c.index = index;
	c.findex = findex;
	c.col_index = col_idx;
	c.ops = ops;
	c.is_table = is_table;
	c.attno = attno;
	c.leaf = leaf;
	c.desc = rsinfo->setDesc;
	c.in_slot = MakeSingleTupleTableSlot(c.desc, &TTSOpsVirtual);
	c.budget = Max((Size) work_mem * 1024 / 2, (Size) 64 * 1024);
	c.htab_max = Max((long) ((Size) work_mem * 1024 / 2 / sizeof(F2FacetEntry)), 256L);
	c.htab = create_htab(c.hashcx, 1024);
	sift_analyzer_config_from_options(sift_index_options(findex), &fcfg);
	c.fan = sift_analyzer_create(&fcfg, mcxt);
	if (is_table)
		tquals = ops->zone->compile_quals(heap, NIL, NIL, mcxt);

	PredicateLockRelation(heap, snapshot);
	for (;;)
	{
		MemoryContext old = MemoryContextSwitchTo(c.chunkcx);
		SiftIndexState *st = sift_state_open(index, c.chunkcx);
		SiftQuery  *q = sift_state_query(st, query, qlen);
		SiftPlan   *plan = sift_plan_bind(st, &q, 1, 0);
		F2FacetRange fr = {.lo = lo_sb,.hi = UINT32_MAX};
		SiftHybridScan scan;

		c.br = sift_tidbridge_create(c.chunkcx, SIZE_MAX, SIFT_TBR_COMPACT);
		c.has_sb = false;
		c.chunk_cut = false;
		c.estate = CreateExecutorState();
		c.iinfo = BuildIndexInfo(index);
		c.slot = table_slot_create(heap, NULL);
		sift_vis_begin(&c.vis, heap, snapshot, index, sift_plan_dir_version(plan));
		c.rls = sift_facet_rls_begin(heap, snapshot, c.chunkcx, f2_add_page, &c);
		sift_eval_pages_ranges(plan, &c.vis, f2_facet_verify, &c,
							   c.rls ? f2_queue_page : f2_add_page, &c, f2_next_range, &fr);
		if (c.rls)
			sift_facet_rls_finish(c.rls);
		sift_tidbridge_finalize(c.br);
		c.total += (int64) c.br->ntids;
		if (c.br->ntids > 0)
		{
			scan = (SiftHybridScan) {
				.heap = heap,
				.index = col_idx,
				.snap = snapshot,
				.leaves = &c.leaf,
				.nleaves = 1,
				.bridge = c.br,
				.quals = tquals
			};
			ops->hybrid->scan(&scan, f2_facet_sink, &c);
		}
		sift_vis_end(&c.vis);
		sift_state_close(st);
		ExecDropSingleTupleTableSlot(c.slot);
		FreeExecutorState(c.estate);
		MemoryContextSwitchTo(old);
		MemoryContextReset(c.chunkcx);
		if (!c.chunk_cut)
			break;
		SIFT_INVARIANT(c.cutoff_sb > lo_sb, "sift.facets f2 chunk made no progress at sb %u", lo_sb);
		lo_sb = c.cutoff_sb;
	}

	finish_sort(&c, rsinfo, lim, nulls);
	ExecDropSingleTupleTableSlot(c.in_slot);
	if (col_idx != NULL)
		index_close(col_idx, AccessShareLock);
#ifdef SIFT_TESTING
	sift_facet_f2_hits++;
#endif
	return true;
}
