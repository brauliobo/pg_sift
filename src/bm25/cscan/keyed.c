/*
 * bm25/cscan/keyed.c - Sift BM25 Search ordered by leading sort keys, then score: the rounds of a keyed scan.
 */
/* check-memory: allow-allocs every array here follows the keys, predicates, slots or constants of one plan or query, not the rows of the table */
#include "postgres.h"
#include "core/memtrack.h"

#include "executor/executor.h"
#include "catalog/pg_type_d.h"
#include "lib/binaryheap.h"
#include "miscadmin.h"
#include "utils/datum.h"
#include "utils/sortsupport.h"

#include "bm25/eval/int.h"
#include "bm25/segment/segment.h"
#include "bm25/cscan/int.h"
#include "bm25/planner/planner.h"

/*
 * ORDER BY keys, score DESC: the score only breaks the ties of the keys, so the matches to score are those of
 * the best keys and the ones tied with the last of them. A round passes over the matches in heap order for the
 * kheld best (KeyTop, ties kept), has the ranker score just those through a filter of their entries, and sorts
 * them by keys, score and entry. A consumer that reads past them (a join that drops rows) makes the next round
 * keep more, as the ranker searches again for more hits.
 */
typedef struct KeyTop
{
	SiftScanState *ss;
	binaryheap *heap;			/* KeyRows, the worst keys at the top */
	SiftHitSpill *tie;
	int64		ntie,
				seen;
	Size		keybytes;		/* the copies of the keys of the heap that are not by value */
} KeyTop;

static int
key_compare(SiftScanState *ss, const Datum *a, const bool *an, const Datum *b, const bool *bn)
{
	for (int i = 0; i < ss->nkeys; i++)
	{
		int			c = ApplySortComparator(a[i], an[i], b[i], bn[i], &ss->keysort[i]);

		if (c != 0)
			return c;
	}
	return 0;
}

static int
keyrow_worse(Datum a, Datum b, void *arg)
{
	const KeyRow *x = (const KeyRow *) DatumGetPointer(a),
			   *y = (const KeyRow *) DatumGetPointer(b);

	return key_compare(arg, x->key, x->isnull, y->key, y->isnull);
}

/* The heap of distinct entries is bounded by work_mem. */
static void
keytop_budget(const KeyTop *t, int64 heap)
{
	sift_budget_check(heap * SIFT_KEYED_ROW_BYTES(t->ss->nkeys) + t->keybytes, work_mem,
					  "a search ordered by keys and score", "work_mem", "add a LIMIT, or order by fewer matches");
}

static Size
key_bytes(SiftScanState *ss, const KeyRow *r)
{
	Size		n = 0;

	for (int i = 0; i < ss->nkeys; i++)
		if (!ss->keybyval[i] && !r->isnull[i])
			n += GetMemoryChunkSpace(DatumGetPointer(r->key[i]));
	return n;
}

static KeyRow *
new_keyrow(KeyTop *t, const ItemPointerData *entry, const Datum *key, const bool *isnull)
{
	SiftScanState *ss = t->ss;
	MemoryContext old = MemoryContextSwitchTo(ss->kcx);
	KeyRow	   *r = palloc(sizeof(KeyRow) + ss->nkeys * (sizeof(Datum) + sizeof(bool)));

	r->tid = *entry;
	r->key = (Datum *) (r + 1);
	r->isnull = (bool *) (r->key + ss->nkeys);
	for (int i = 0; i < ss->nkeys; i++)
	{
		r->isnull[i] = isnull[i];
		r->key[i] = isnull[i] ? 0 : datumCopy(key[i], ss->keybyval[i], ss->keylen[i]);
	}
	MemoryContextSwitchTo(old);
	t->keybytes += key_bytes(ss, r);
	keytop_budget(t, binaryheap_size(t->heap) + 1);
	return r;
}

static void
free_keyrow(KeyTop *t, KeyRow *r)
{
	t->keybytes -= key_bytes(t->ss, r);
	for (int i = 0; i < t->ss->nkeys; i++)
		if (!t->ss->keybyval[i] && !r->isnull[i])
			pfree(DatumGetPointer(r->key[i]));
	pfree(r);
}

static void
add_tie(KeyTop *t, ItemPointer entry)
{
	const SiftKey key = sift_key_from_tid(entry);

	if (t->tie == NULL)
		t->tie = sift_hitspill_begin(t->ss->kcx, work_mem / 2, false);
	sift_hitspill_put(t->tie, key, key, 0);
	t->ntie++;
}

/* The match of index entry entry with keys key: kept when its keys are among the kheld best so far, or tied with the worst of them (the comparisons run in the memory of the row) */
static void
keytop_add(KeyTop *t, ItemPointer entry, const Datum *key, const bool *isnull)
{
	SiftScanState *ss = t->ss;
	KeyRow	   *worst,
			   *best;
	int			c;

	t->seen++;
	if (binaryheap_size(t->heap) < ss->kheld)
	{
		binaryheap_add(t->heap, PointerGetDatum(new_keyrow(t, entry, key, isnull)));
		return;
	}
	worst = (KeyRow *) DatumGetPointer(binaryheap_first(t->heap));
	if ((c = key_compare(ss, key, isnull, worst->key, worst->isnull)) > 0)
		return;
	if (c == 0)
	{
		add_tie(t, entry);
		return;
	}
	binaryheap_replace_first(t->heap, PointerGetDatum(new_keyrow(t, entry, key, isnull)));
	best = (KeyRow *) DatumGetPointer(binaryheap_first(t->heap));
	/* the ties were of the keys that left the top: they stay with the keys that took its place only when those are the same */
	if (key_compare(ss, worst->key, worst->isnull, best->key, best->isnull) == 0)
		add_tie(t, &worst->tid);
	else if (t->tie)
	{
		sift_hitspill_end(t->tie);
		t->tie = NULL;
		t->ntie = 0;
	}
	free_keyrow(t, worst);
}

#define KEYED_ATTR_BYTES (SIFT_OFFMASK_WORDS * 64 * (sizeof(int64) + 1) + sizeof(uint64))

typedef struct KeyedPage
{
	BlockNumber blk;
	int			hint;
	uint64		live[SIFT_OFFMASK_WORDS];
	SiftAttrBlock *attrs;
	uint8	   *rows;
} KeyedPage;

static int
keyed_page_load(SiftScanState *ss, KeyedPage *cache, SiftKey key)
{
	const SiftPlan *plan = ss->plan;
	BlockNumber blk = sift_key_block(key);
	uint32		sb = sift_block_sb(blk);
	int			page = blk % SIFT_SB_PAGES,
				pg = page % SIFT_BLK_PAGES,
				off = (key & 0xFFFF) - 1;

	if (cache->blk == blk && (cache->live[off / 64] >> (off % 64) & 1))
		return pg;
	cache->blk = InvalidBlockNumber;
	for (int i = 0; i < plan->nsegs; i++)
	{
		int			s = (cache->hint + i) % plan->nsegs;
		SiftSegment *seg = plan->seg[s];
		SiftDocChunk dc;

		if (sb < seg->hdr->sb_lo || sb > seg->hdr->sb_hi)
			continue;
		if (!sift_seg_docs(seg, sb, &dc))
		{
			sift_sr_release(&seg->sr);
			continue;
		}
		sift_seg_page_live(seg, &dc, page, cache->live);
		if (cache->live[off / 64] >> (off % 64) & 1)
		{
			for (int k = 0; k < ss->nkeys; k++)
			{
				SiftAttrBlock *ab = &cache->attrs[k];
				int			col = ss->keyinclude[k];

				ab->row[pg] = NULL;
				if (col < 0 || col >= sift_seg_attr_ncols(seg))
					continue;
				sift_seg_block_attr(seg, &dc, page / SIFT_BLK_PAGES, 1U << pg, col, ab);
				if (ab->row[pg])
				{
					uint8	   *row = cache->rows + (Size) k * KEYED_ATTR_BYTES;
					Size		bytes = ab->width == SIFT_ATTR_RAW ? ab->nslots[pg] * (sizeof(int64) + 1) :
						((Size) ab->nslots[pg] * ab->width + 7) / 8;

					memcpy(row, ab->row[pg], bytes);
					memset(row + bytes, 0, sizeof(uint64));
					ab->row[pg] = row;
				}
			}
			cache->blk = blk;
			cache->hint = s;
		}
		sift_sr_release(&seg->sr);
		if (cache->blk == blk)
			return pg;
	}
	return -1;
}

static Datum
attr_key_datum(Oid type, int64 value)
{
	switch (type)
	{
		case BOOLOID:
			return BoolGetDatum(value != 0);
		case INT2OID:
			return Int16GetDatum(value);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum(value);
		default:
			return Int64GetDatum(value);
	}
}

static bool
keyed_include(const SiftAttrBlock *ab, int pg, SiftKey key, Oid type, Datum *value, bool *isnull)
{
	int64		v = 0;
	int			state = pg < 0 ? SIFT_AV_UNKNOWN : sift_attr_get(ab, pg, (key & 0xFFFF) - 1, &v);

	if (state == SIFT_AV_UNKNOWN)
		return false;
	*isnull = state == SIFT_AV_NULL;
	*value = *isnull ? 0 : attr_key_datum(type, v);
	return true;
}

/* Passes over the matches in heap order that pass the quals */
static void
keyed_collect(SiftScanState *ss, KeyTop *t)
{
	ExprContext *econtext = ss->css.ss.ps.ps_ExprContext;
	Datum	   *key = palloc(ss->nkeys * sizeof(Datum));
	bool	   *isnull = palloc(ss->nkeys * sizeof(bool));
	ItemPointerData entry;
	MemoryContext old;
	bool		included = false;
	KeyedPage cache = {.blk = InvalidBlockNumber};

	for (int i = 0; i < ss->nkeys; i++)
		included |= ss->keyinclude[i] >= 0;
	if (included)
	{
		cache.attrs = palloc0(ss->nkeys * sizeof(SiftAttrBlock));
		cache.rows = palloc((Size) ss->nkeys * KEYED_ATTR_BYTES);
	}
	ss->it = sift_iter_begin(ss->plan);
	for (;;)
	{
		SiftKey		tid;
		int			pg;

		CHECK_FOR_INTERRUPTS();
		ResetExprContext(econtext);
		if (next_row(ss, &entry) == NULL)
			break;
		old = MemoryContextSwitchTo(econtext->ecxt_per_tuple_memory);
		tid = sift_key_from_tid(&entry);
		pg = included ? keyed_page_load(ss, &cache, tid) : -1;
		for (int i = 0; i < ss->nkeys; i++)
			if (pg < 0 || !keyed_include(&cache.attrs[i], pg, tid, ss->keytype[i], &key[i], &isnull[i]))
				key[i] = ExecEvalExpr(ss->keyexpr[i], econtext, &isnull[i]);
		keytop_add(t, &entry, key, isnull);
		MemoryContextSwitchTo(old);
	}
	reset_iter(ss);
	if (included)
	{
		pfree(cache.attrs);
		pfree(cache.rows);
	}
	pfree(key);
	pfree(isnull);
}

static int
entry_order(const void *a, const void *b)
{
	return ItemPointerCompare((ItemPointer) &(*(KeyRow *const *) a)->tid, (ItemPointer) &(*(KeyRow *const *) b)->tid);
}

static KeyRow **
keytop_rows(KeyTop *t, int64 *nrows)
{
	int64		n = binaryheap_size(t->heap);
	KeyRow	  **rows = MemoryContextAllocHuge(CurrentMemoryContext, n * sizeof(KeyRow *));

	for (int64 i = 0; i < n; i++)
		rows[i] = (KeyRow *) DatumGetPointer(binaryheap_get_node(t->heap, i));
	qsort(rows, n, sizeof(KeyRow *), entry_order);
	*nrows = n;
	return rows;
}

static int
entry_find(const void *entry, const void *row)
{
	return ItemPointerCompare((ItemPointer) entry, (ItemPointer) &(*(KeyRow *const *) row)->tid);
}

static SiftFilter *
keyed_filter(KeyRow **rows, int64 nrows, SiftHitSpill *ties)
{
	SiftFilter *filter = sift_filter_create(CurrentMemoryContext);
	uint64		mask[SIFT_OFFMASK_WORDS] = {0};
	BlockNumber blk = InvalidBlockNumber;
	SiftKey		tie = PG_UINT64_MAX;
	float4		score;
	int64		i = 0;

	if (ties)
	{
		sift_hitspill_finish(ties);
		if (!sift_hitspill_next(ties, &tie, &score))
			tie = PG_UINT64_MAX;
	}
	while (i < nrows || tie != PG_UINT64_MAX)
	{
		SiftKey		key = i < nrows ? sift_key_from_tid(&rows[i]->tid) : PG_UINT64_MAX;
		BlockNumber page;
		int			off;

		CHECK_FOR_INTERRUPTS();
		if (tie < key)
		{
			key = tie;
			if (!sift_hitspill_next(ties, &tie, &score))
				tie = PG_UINT64_MAX;
		}
		else
			i++;
		page = sift_key_block(key);
		off = (key & 0xFFFF) - 1;
		if (page != blk)
		{
			if (BlockNumberIsValid(blk))
				sift_filter_add_page(filter, blk, mask);
			memset(mask, 0, sizeof(mask));
			blk = page;
		}
		mask[off / 64] |= UINT64CONST(1) << (off % 64);
	}
	if (BlockNumberIsValid(blk))
		sift_filter_add_page(filter, blk, mask);
	return filter;
}

static void
keyed_score(SiftScanState *ss, KeyTop *t)
{
	KeyRow	  **rows = ss->krows;
	int64		nrows = ss->nkrows;
	SiftFilter *filter = keyed_filter(rows, nrows, t->tie);
	ItemPointerData tid;
	float4		score;
	int64		nscored = 0;

	if (t->tie)
	{
		sift_hitspill_end(t->tie);
		ss->kties = sift_hitspill_begin(ss->kcx, work_mem / 2, false);
	}
	sift_plan_set_filter(ss->plan, filter);
	ss->rank = sift_rank_begin(ss->plan, 0, scan_verify_kept, ss);
	while (sift_rank_next(ss->rank, &tid, &score))
	{
		KeyRow	  **row = bsearch(&tid, rows, nrows, sizeof(KeyRow *), entry_find);

		CHECK_FOR_INTERRUPTS();
		if (row)
			(*row)->score = score;
		else if (ss->kties)
		{
			const SiftKey key = sift_key_from_tid(&tid);

			sift_hitspill_put(ss->kties, key, key, score);
		}
		nscored++;
	}
	sift_rank_end(ss->rank);
	ss->rank = NULL;
	sift_plan_set_filter(ss->plan, NULL);
	if (ss->kties)
		sift_hitspill_finish(ss->kties);
	SIFT_INVARIANT(nscored == nrows + t->ntie, "sift: the ranker scored " INT64_FORMAT " of " INT64_FORMAT " kept matches",
				   nscored, nrows + t->ntie);
}

static int
keyrow_order(const void *a, const void *b, void *arg)
{
	const KeyRow *x = *(KeyRow *const *) a,
			   *y = *(KeyRow *const *) b;
	int			c = key_compare(arg, x->key, x->isnull, y->key, y->isnull);

	if (c != 0)
		return c;
	if (x->score != y->score)
		return x->score > y->score ? -1 : 1;
	return ItemPointerCompare((ItemPointer) &x->tid, (ItemPointer) &y->tid);
}

void
keyed_close(SiftScanState *ss)
{
	if (ss->kties)
		sift_hitspill_end(ss->kties);
	ss->kties = NULL;
	ss->ktie_ready = false;
	ss->knties = 0;
}

void
keyed_search(SiftScanState *ss)
{
	KeyTop		t = {.ss = ss};
	MemoryContext old;

	keyed_close(ss);
	if (ss->kcx)
		MemoryContextDelete(ss->kcx);
	ss->kcx = sift_mem_allocset_create(ss->cxt, "sift keyed");
	old = MemoryContextSwitchTo(ss->kcx);
	keytop_budget(&t, ss->kheld);
	t.heap = binaryheap_allocate(ss->kheld, keyrow_worse, ss);
	keyed_collect(ss, &t);
	ss->krows = keytop_rows(&t, &ss->nkrows);
	ss->knties = t.ntie;
	ss->kcomplete = t.seen == ss->nkrows + ss->knties;
	ss->kpasses++;
	if (ss->nkrows > 0)
		keyed_score(ss, &t);
	qsort_arg(ss->krows, ss->nkrows, sizeof(KeyRow *), keyrow_order, ss);
	MemoryContextSwitchTo(old);
}

static bool
keyed_hit(SiftScanState *ss, ItemPointer tid, float4 *score)
{
	KeyRow	   *r = ss->kpos < ss->nkrows ? ss->krows[ss->kpos] : NULL;

	if (ss->kties && !ss->ktie_ready)
	{
		ss->ktie_ready = sift_hitspill_next(ss->kties, &ss->ktie.key, &ss->ktie.score);
		if (!ss->ktie_ready)
		{
			sift_hitspill_end(ss->kties);
			ss->kties = NULL;
		}
	}
	if (ss->ktie_ready)
	{
		KeyRow	   *last = ss->krows[ss->nkrows - 1];
		KeyRow		tie = {.key = last->key,.isnull = last->isnull,.score = ss->ktie.score};
		KeyRow	   *tp = &tie;

		sift_key_to_tid(ss->ktie.key, &tie.tid);
		if (!r || keyrow_order(&tp, &r, ss) < 0)
		{
			*tid = tie.tid;
			*score = tie.score;
			ss->ktie_ready = false;
			return true;
		}
	}
	if (r == NULL)
		return false;
	*tid = r->tid;
	*score = r->score;
	ss->kpos++;
	return true;
}

TupleTableSlot *
keyed_next(SiftScanState *ss)
{
	for (;;)
	{
		ItemPointerData tid;
		float4		score;

		while (keyed_hit(ss, &tid, &score))
			if (ranked_tuple_visible(ss, &tid))
				return fill_scan_slot(ss, score);
		if (ss->kcomplete)
			return NULL;
		/* All the ties already emitted occupy the first ranks of the next heap. */
		ss->kheld = Min(Max(sift_rank_next_k(ss->kheld), ss->nkrows + ss->knties + 1), PG_INT32_MAX);
		{
			int64		skip = ss->nkrows + ss->knties;

			ss->kpos = 0;
			keyed_search(ss);
			while (skip-- > 0 && keyed_hit(ss, &tid, &score))
				CHECK_FOR_INTERRUPTS();
		}
	}
}
