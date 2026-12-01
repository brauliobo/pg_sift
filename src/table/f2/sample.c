/*
 * table/f2/sample.c - TABLESAMPLE over occupied virtual blocks of a Format 2.0 sift_table.
 */
#include "postgres.h"

#include "access/tsmapi.h"
#include "miscadmin.h"
#include "nodes/execnodes.h"
#include "utils/memutils.h"

#include "col/f2/cache.h"
#include "core/cmp.h"
#include "table/f2/scan_int.h"

typedef struct SiftSampleSpan
{
	BlockNumber lo;
	BlockNumber hi;
	uint64		prefix;
} SiftSampleSpan;

struct SiftTblF2Sample
{
	BlockNumber blk;
	OffsetNumber max;
	BlockNumber nblocks;
	BlockNumber pos;
	bool		inited;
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
sample_init(TableScanDesc scan, SiftTblF2Sample *sm)
{
	MemoryContext owner;
	const SiftPlanSnapshot *v = sift_tbl_f2_scan_page_view(scan, &owner);
	int			total = 0,
				nraw = 0,
				merged;
	SiftSampleSpan *raw;
	bool		loose = false;
	uint64		acc = 0;

	sm->inited = true;
	sm->pos = 0;
	sm->blk = InvalidBlockNumber;
	sm->max = 0;
	sm->nblocks = 0;
	sm->nspans = 0;
	if (sm->spans != NULL)
	{
		pfree(sm->spans);
		sm->spans = NULL;
	}
	for (int i = 0; i < v->npartitions; i++)
		total += v->partlists[i].nparts;
	/* check-memory: allow one entry per part in the manifest */
	raw = palloc(sizeof(SiftSampleSpan) * Max(total, 1));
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
			hi = d->tid_max >> 16;
			if (lo >= MaxBlockNumber)
				continue;
			raw[nraw++] = (SiftSampleSpan) {.lo = (BlockNumber) lo,.hi = (BlockNumber) Min(hi, (uint64) MaxBlockNumber - 1)};
		}
	if (loose)
	{
		BlockNumber nb = sift_tbl_f2_nvblocks_clamped(scan->rs_rd);

		nraw = 0;
		if (nb > 0)
			raw[nraw++] = (SiftSampleSpan) {.lo = 0,.hi = nb - 1};
	}
	if (nraw == 0)
	{
		pfree(raw);
		return;
	}
	qsort(raw, nraw, sizeof(SiftSampleSpan), span_cmp);
	merged = 1;
	for (int i = 1; i < nraw; i++)
		if (raw[i].lo <= (uint64) raw[merged - 1].hi + 1)
			raw[merged - 1].hi = Max(raw[merged - 1].hi, raw[i].hi);
		else
			raw[merged++] = raw[i];
	for (int i = 0; i < merged; i++)
	{
		raw[i].prefix = acc;
		acc += (uint64) raw[i].hi - raw[i].lo + 1;
	}
	sm->nblocks = (BlockNumber) Min(acc, (uint64) MaxBlockNumber);
	sm->nspans = merged;
	/* check-memory: allow one entry per merged part span */
	sm->spans = MemoryContextAlloc(owner, sizeof(SiftSampleSpan) * merged);
	memcpy(sm->spans, raw, sizeof(SiftSampleSpan) * merged);
	pfree(raw);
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

void
sift_tbl_f2_sample_reset(SiftTblF2Sample *sample)
{
	sample->inited = false;
	sample->blk = InvalidBlockNumber;
	sample->pos = 0;
}

bool
sift_tbl_f2_scan_sample_next_block(TableScanDesc scan, struct SampleScanState *scanstate)
{
	SiftTblF2Sample **slot = sift_tbl_f2_scan_sample_slot(scan);
	SiftTblF2Sample *sm = *slot;
	TsmRoutine *tsm = scanstate->tsmroutine;
	BlockNumber pos;
	const OffsetNumber *off;
	uint16		n,
			   *ppos;

	if (sm == NULL)
	{
		MemoryContext owner;

		(void) sift_tbl_f2_scan_page_view(scan, &owner);
		sm = *slot = MemoryContextAllocZero(owner, sizeof(*sm));
	}
	if (!sm->inited)
		sample_init(scan, sm);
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
	sift_tbl_f2_scan_page_offsets(scan, &off, &n, &ppos);
	sm->max = n > 0 ? off[n - 1] : 0;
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
	const OffsetNumber *off_arr;
	uint16		n,
			   *pos;
	OffsetNumber off;

	sift_tbl_f2_scan_page_offsets(scan, &off_arr, &n, &pos);
	while ((off = scanstate->tsmroutine->NextSampleTuple(scanstate, sm->blk, sm->max)) != InvalidOffsetNumber)
	{
		CHECK_FOR_INTERRUPTS();
		while (*pos < n && off_arr[*pos] < off)
			(*pos)++;
		if (*pos < n && off_arr[*pos] == off)
			return sift_tbl_f2_scan_page_emit(scan, slot);
	}
	return false;
}
