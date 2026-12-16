/*
 * table/f2/sample.c - TABLESAMPLE over occupied virtual blocks of a Format 2.0 sift_table.
 */
#include "postgres.h"

#include "access/tsmapi.h"
#include "miscadmin.h"
#include "nodes/execnodes.h"
#include "utils/memutils.h"

#include "col/f2/cache.h"
#include "col/f2/gbuf/gbuf.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "table/f2/scan_int.h"

#define SAMPLE_SPARSE_MIN_BLOCKS	1024
#define SAMPLE_SPANS_MAX			65536

typedef struct SiftSampleSpan
{
	BlockNumber lo;
	BlockNumber hi;
	uint64		prefix;
} SiftSampleSpan;

typedef struct SampleSpanBuf
{
	SiftSampleSpan *items;
	int			n;
	int			cap;
	int			limit;
} SampleSpanBuf;

struct SiftTblF2Sample
{
	BlockNumber blk;
	OffsetNumber max;
	BlockNumber nblocks;
	BlockNumber pos;
	SiftSampleSpan *spans;
	int			nspans;
};

static int
span_cmp(const void *a, const void *b)
{
	const SiftSampleSpan *x = a,
			   *y = b;
	int			c = SIFT_CMP3(x->lo, y->lo);

	return c != 0 ? c : SIFT_CMP3(x->hi, y->hi);
}

static void
span_push(SampleSpanBuf *buf, BlockNumber lo, BlockNumber hi)
{
	if (buf->n > 0 && lo >= buf->items[buf->n - 1].lo && lo <= (uint64) buf->items[buf->n - 1].hi + 1)
	{
		if (hi > buf->items[buf->n - 1].hi)
			buf->items[buf->n - 1].hi = hi;
		return;
	}
	if (buf->n == buf->cap)
	{
		int			cap = Min(Max(buf->cap * 2, 16), buf->limit);

		/* check-memory: allow occupied vblock spans collected for TABLESAMPLE, bounded by total + SAMPLE_SPANS_MAX */
		buf->items = repalloc(buf->items, sizeof(SiftSampleSpan) * cap);
		buf->cap = cap;
	}
	buf->items[buf->n++] = (SiftSampleSpan) {.lo = lo,.hi = hi};
}

/* Refine a part whose [tid_min, tid_max] vblock range is vastly wider than its row count into occupied spans */
static void
sample_sparse_part(Relation rel, SiftF2Store *store, uint32 part_id, const SiftPartDesc *d, BlockNumber fallback_lo, BlockNumber fallback_hi, SampleSpanBuf *buf)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open_uncached(rel, store, d, part_id));
	const SiftTidIndexEntry *tidx = sift_f2_pin_tidx(rel, pin);
	MemoryContext scratch = NULL;
	uint64	   *tids = NULL;

	if (tidx == NULL)
	{
		sift_f2_pin_unhold(pin);
		span_push(buf, fallback_lo, fallback_hi);
		return;
	}
	for (uint32 g = 0; g < pin->part->hdr.ngranules; g++)
	{
		uint32		nrows = pin->gdir[g].nrows;
		uint64		glo,
					ghi;

		CHECK_FOR_INTERRUPTS();
		if (nrows == 0)
			continue;
		glo = tidx[g].tid_min >> 16;
		ghi = Min(tidx[g].tid_max >> 16, (uint64) MaxBlockNumber - 1);
		if (glo >= MaxBlockNumber)
			continue;
		if (buf->n >= SAMPLE_SPANS_MAX)
		{
			span_push(buf, fallback_lo, fallback_hi);
			break;
		}
		if (ghi - glo + 1 <= Max((uint64) nrows * 4, (uint64) SAMPLE_SPARSE_MIN_BLOCKS))
		{
			span_push(buf, (BlockNumber) glo, (BlockNumber) ghi);
			continue;
		}
		if (scratch == NULL)
		{
			scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift tbl sample tids");
			/* check-memory: allow fixed one-granule TID buffer freed before sample_sparse_part returns */
			tids = palloc(sizeof(uint64) * SIFT_GRANULE_ROWS);
		}
		{
			MemoryContext old = MemoryContextSwitchTo(scratch);

			sift_f2_pin_granule_tids(rel, pin, g, tids);
			MemoryContextSwitchTo(old);
			MemoryContextReset(scratch);
		}
		for (uint32 r = 0; r < nrows; r++)
		{
			uint64		blk = tids[r] >> 16;

			if (blk >= MaxBlockNumber)
				continue;
			if (buf->n >= SAMPLE_SPANS_MAX)
			{
				span_push(buf, (BlockNumber) glo, (BlockNumber) ghi);
				break;
			}
			span_push(buf, (BlockNumber) blk, (BlockNumber) blk);
		}
	}
	if (tids != NULL)
		pfree(tids);
	if (scratch != NULL)
		MemoryContextDelete(scratch);
	sift_f2_pin_unhold(pin);
}

static void
sample_init(TableScanDesc scan, SiftTblF2Sample *sm)
{
	MemoryContext owner;
	const SiftPlanSnapshot *v = sift_tbl_f2_scan_page_view(scan, &owner);
	SiftF2Store *store = sift_tbl_f2_scan_page_store(scan);
	int			total = 0,
				merged;
	SampleSpanBuf buf;
	bool		loose = false;
	uint64		acc = 0;

	sm->blk = InvalidBlockNumber;
	for (int i = 0; i < v->npartitions; i++)
		total += v->partlists[i].nparts;
	buf.cap = Max(total, 1);
	buf.limit = buf.cap + SAMPLE_SPANS_MAX;
	buf.n = 0;
	/* check-memory: allow one entry per part in the manifest */
	buf.items = palloc(sizeof(SiftSampleSpan) * buf.cap);
	for (int i = 0; i < v->npartitions && !loose; i++)
		for (int j = 0; j < v->partlists[i].nparts; j++)
		{
			const SiftPartDesc *d = &v->partlists[i].parts[j];
			uint64		lo,
						hi;

			if (d->nrows == 0)
				continue;
			if (d->tid_max == 0)
			{
				loose = true;
				break;
			}
			lo = d->tid_min >> 16;
			hi = Min(d->tid_max >> 16, (uint64) MaxBlockNumber - 1);
			if (lo >= MaxBlockNumber)
				continue;
			if (hi - lo + 1 > Max(d->nrows * 4, (uint64) SAMPLE_SPARSE_MIN_BLOCKS) && buf.n < SAMPLE_SPANS_MAX)
				sample_sparse_part(scan->rs_rd, store, (uint32) v->partitions[i].part_id, d, (BlockNumber) lo, (BlockNumber) hi, &buf);
			else
				span_push(&buf, (BlockNumber) lo, (BlockNumber) hi);
		}
	if (loose)
	{
		BlockNumber nb = sift_tbl_f2_nvblocks_clamped(scan->rs_rd);

		buf.n = 0;
		if (nb > 0)
			span_push(&buf, 0, nb - 1);
	}
	if (buf.n == 0)
	{
		pfree(buf.items);
		return;
	}
	qsort(buf.items, buf.n, sizeof(SiftSampleSpan), span_cmp);
	merged = 1;
	for (int i = 1; i < buf.n; i++)
		if (buf.items[i].lo <= (uint64) buf.items[merged - 1].hi + 1)
			buf.items[merged - 1].hi = Max(buf.items[merged - 1].hi, buf.items[i].hi);
		else
			buf.items[merged++] = buf.items[i];
	for (int i = 0; i < merged; i++)
	{
		buf.items[i].prefix = acc;
		acc += (uint64) buf.items[i].hi - buf.items[i].lo + 1;
	}
	sm->nblocks = (BlockNumber) Min(acc, (uint64) MaxBlockNumber);
	sm->nspans = merged;
	/* check-memory: allow one entry per merged part span */
	sm->spans = MemoryContextAlloc(owner, sizeof(SiftSampleSpan) * merged);
	memcpy(sm->spans, buf.items, sizeof(SiftSampleSpan) * merged);
	pfree(buf.items);
}

static BlockNumber
sample_vblock(const SiftTblF2Sample *sm, BlockNumber pos)
{
	int			lo = 0,
				hi = sm->nspans - 1;

	while (lo < hi)
	{
		int			mid = lo + (hi - lo + 1) / 2;

		if (sm->spans[mid].prefix <= pos)
			lo = mid;
		else
			hi = mid - 1;
	}
	return sm->spans[lo].lo + (BlockNumber) (pos - sm->spans[lo].prefix);
}

bool
sift_tbl_f2_scan_sample_next_block(TableScanDesc scan, struct SampleScanState *scanstate)
{
	SiftTblF2Sample **slot = sift_tbl_f2_scan_sample_slot(scan);
	SiftTblF2Sample *sm = *slot;
	TsmRoutine *tsm = scanstate->tsmroutine;
	BlockNumber pos;

	if (sm == NULL)
	{
		MemoryContext owner;

		(void) sift_tbl_f2_scan_page_view(scan, &owner);
		sm = *slot = MemoryContextAllocZero(owner, sizeof(*sm));
		sample_init(scan, sm);
	}
	if (sm->nblocks == 0)
	{
		sm->blk = InvalidBlockNumber;
		return false;
	}
	if (tsm->NextSampleBlock != NULL)
		pos = tsm->NextSampleBlock(scanstate, sm->nblocks);
	else
		pos = sm->pos < sm->nblocks ? sm->pos++ : InvalidBlockNumber;
	if (pos == InvalidBlockNumber || pos >= sm->nblocks)
	{
		sm->blk = InvalidBlockNumber;
		return false;
	}
	sm->blk = sample_vblock(sm, pos);
	sift_tbl_f2_scan_page_load(scan, sm->blk, NULL, -1);
	sm->max = sift_tbl_f2_scan_page_max_off(scan);
	return true;
}

#if PG_VERSION_NUM >= 180000

bool
sift_tbl_f2_scan_bitmap_next_tuple(TableScanDesc scan, TupleTableSlot *slot, bool *recheck, uint64 *lossy_pages, uint64 *exact_pages)
{
	for (;;)
	{
		TBMIterateResult tbmres;

		if (sift_tbl_f2_scan_page_emit(scan, slot))
			return true;
		if (!tbm_iterate(&scan->st.rs_tbmiterator, &tbmres))
			return false;
		CHECK_FOR_INTERRUPTS();
		if (tbmres.lossy)
		{
			sift_tbl_f2_scan_page_load(scan, tbmres.blockno, NULL, -1);
			(*lossy_pages)++;
		}
		else
		{
			OffsetNumber offsets[MaxHeapTuplesPerPage];
			int			n = tbm_extract_page_tuple(&tbmres, offsets, lengthof(offsets));

			sift_tbl_f2_scan_page_load(scan, tbmres.blockno, offsets, n);
			(*exact_pages)++;
		}
		*recheck = tbmres.recheck;
	}
}

#endif

bool
sift_tbl_f2_scan_sample_next_tuple(TableScanDesc scan, struct SampleScanState *scanstate, TupleTableSlot *slot)
{
	SiftTblF2Sample *sm = *sift_tbl_f2_scan_sample_slot(scan);
	OffsetNumber off;

	while ((off = scanstate->tsmroutine->NextSampleTuple(scanstate, sm->blk, sm->max)) != InvalidOffsetNumber)
	{
		CHECK_FOR_INTERRUPTS();
		if (sift_tbl_f2_scan_page_seek(scan, off))
			return sift_tbl_f2_scan_page_emit(scan, slot);
	}
	return false;
}
