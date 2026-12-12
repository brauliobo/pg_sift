/*
 * bm25/facet/f2_facet.c - Format 2.1 sift.facets() over f2 columnar doc-values.
 *
 * When a covering f2 columnar store (sift_table or non-partial sift_col index) holds the
 * column indexed by the keyword facet index, aggregate facet counts directly over decoded
 * f2 doc-values driven by a compact BM25 match bitmap (SiftTidBridge) in a single pass,
 * eliminating O(chunks * total_vocab) keyword-index dictionary walks.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/pg_index.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/predicate.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "agg/hybrid/hybrid.h"
#include "bm25/analyze/analyze.h"
#include "bm25/doc.h"
#include "bm25/eval/eval.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/facet/recheck.h"
#include "bm25/facet/rls.h"
#include "bm25/facet/reduce.h"
#include "col/am.h"
#include "core/memtrack.h"
#include "core/limits.h"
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
	AttrNumber	attno;
	int			leaf;
	SiftAnalyzer *fan;
	SiftTidBridge *br;
	Size		bridge_bytes;
	uint32		last_sb;
	uint32		cutoff_sb;
	uint32		chunk_sbs;
	uint32		nsbs;
	bool		chunk_cut;
	int64		total;
	int64		counted;
	HTAB	   *htab;
	ReturnSetInfo *rsinfo;
	int64		lim;
	SiftFacetReduce *reduce;
	SiftFacetRecheck rc;		/* visibility / phrase recheck / unsure-row fallback */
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

static HTAB *
create_htab(MemoryContext cx)
{
	HASHCTL		ctl;

	memset(&ctl, 0, sizeof(ctl));
	ctl.keysize = sizeof(F2FacetKey);
	ctl.entrysize = sizeof(F2FacetEntry);
	ctl.hcxt = cx;
	return hash_create("sift f2 facets", 32, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static void
flush_counts(F2FacetCtx *c, bool last)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, flush_counts_visits, count));
	HASH_SEQ_STATUS seq;
	F2FacetEntry *e;

	if (!c->reduce)
		c->reduce = sift_facet_begin(c->mcxt, c->rsinfo, c->lim, !last, 0);
	hash_seq_init(&seq, c->htab);
	while ((e = hash_seq_search(&seq)) != NULL)
		sift_facet_put(c->reduce, e->key.term, e->key.len, e->count);
	hash_destroy(c->htab);
	if (!last)
		c->htab = create_htab(c->mcxt);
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
	if (!found && MemoryContextMemAllocated(GetMemoryChunkContext(c->htab), false) >= c->bridge_bytes / 2)
		flush_counts(c, false);
}

static bool
f2_add_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	F2FacetCtx *c = arg;
	uint32		sb = sift_block_sb(blk);

	if (c->nsbs == 0 || sb != c->last_sb)
	{
		if (c->nsbs && (c->nsbs == c->chunk_sbs || sift_tidbridge_bytes(c->br) >= c->bridge_bytes))
		{
			c->cutoff_sb = sb;
			c->chunk_cut = true;
			return false;
		}
		c->last_sb = sb;
		c->nsbs++;
	}
	sift_tidbridge_add_page_mask(c->br, blk, offmask);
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
				if (sift_vis_fetch(&c->rc.vis, &tid, c->rc.slot))
				{
					d = slot_getattr(c->rc.slot, c->attno, &isnull);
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

	c.chunk_sbs = sift_limit(bm25_facet_chunk_sbs, UINT32_MAX);
	c.mcxt = mcxt;
	c.chunkcx = sift_mem_allocset_create(mcxt, "sift f2 facet chunk");
	c.attno = attno;
	c.leaf = leaf;
	c.rsinfo = rsinfo;
	c.lim = lim;
	c.bridge_bytes = (Size) work_mem * 1024 / 4;
	c.htab = create_htab(mcxt);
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
		c.nsbs = 0;
		c.chunk_cut = false;
		sift_facet_recheck_begin(&c.rc, heap, index, snapshot, sift_plan_dir_version(plan));
		c.rls = sift_facet_rls_begin(heap, snapshot, c.chunkcx, f2_add_page, &c);
		sift_eval_pages_ranges(plan, &c.rc.vis, sift_facet_recheck_verify, &c.rc,
							   c.rls ? f2_queue_page : f2_add_page, &c, f2_next_range, &fr);
		if (c.rls)
			sift_facet_rls_finish(c.rls);
		sift_tidbridge_finalize(c.br);
		c.total += (int64) c.br->ntids;
		if (c.br->ntids > 0)
		{
			SIFT_FACET_ADD(f2_chunks, 1);
			SIFT_FACET_ADD(f2_sbs, c.nsbs);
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
		sift_facet_recheck_end(&c.rc);
		sift_state_close(st);
		MemoryContextSwitchTo(old);
		MemoryContextReset(c.chunkcx);
		if (!c.chunk_cut)
			break;
		SIFT_INVARIANT(c.cutoff_sb > lo_sb, "sift.facets f2 chunk made no progress at sb %u", lo_sb);
		lo_sb = c.cutoff_sb;
	}

	flush_counts(&c, true);
	sift_facet_finish(c.reduce, nulls ? c.total - c.counted : 0);
	if (col_idx != NULL)
		index_close(col_idx, AccessShareLock);
#ifdef SIFT_TESTING
	sift_facet_f2_hits++;
#endif
	return true;
}
