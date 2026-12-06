/*
 * agg/vet.c - the rows of a batch against the heap (agg/vet.h).
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "storage/bufmgr.h"
#include "utils/snapmgr.h"

#include "agg/vet.h"
#include "col/am.h"
#include "core/popcount.h"

void
sift_agg_vet_begin(SiftAggVet *v, Relation heap, Snapshot snap, SiftAggScanStats *stats)
{
	*v = (SiftAggVet) {.heap = heap,.snap = snap,.stats = stats,.vm_blk = InvalidBlockNumber};
	v->fetch = sift_table_index_fetch_begin(heap);
	v->slot = table_slot_create(heap, NULL);
}

void
sift_agg_vet_fence(SiftAggVet *v, bool (*trusted) (void *arg), void *arg)
{
	v->vm_trusted = trusted;
	v->vm_arg = arg;
}

void
sift_agg_vet_end(SiftAggVet *v)
{
	if (BufferIsValid(v->vmbuf))
		ReleaseBuffer(v->vmbuf);
	ExecDropSingleTupleTableSlot(v->slot);
	table_index_fetch_end(v->fetch);
}

static bool
fetch_tid(SiftAggVet *v, ItemPointer tid)
{
	bool		again = false,
				dead = false;

	return table_index_fetch_tuple(v->fetch, tid, v->snap, v->slot, &again, &dead);
}

bool
sift_agg_vet_fetch_tid(IndexFetchTableData *fetch, Snapshot snap, TupleTableSlot *slot, uint64 addr)
{
	ItemPointerData tid;
	bool		again = false,
				dead = false;

	sift_f2_tid_set(&tid, addr);
	return table_index_fetch_tuple(fetch, &tid, snap, slot, &again, &dead);
}

bool
sift_agg_vet_fetch(SiftAggVet *v, uint64 addr)
{
	return sift_agg_vet_fetch_tid(v->fetch, v->snap, v->slot, addr);
}

typedef struct VetRow
{
	BlockNumber blk;
	OffsetNumber off;
	uint16		row;
} VetRow;

static int
by_block(const void *a, const void *b)
{
	const VetRow *x = a,
			   *y = b;

	return (x->blk > y->blk) - (x->blk < y->blk);
}

/* Distinct heap pages read ahead of the fetches, at most: a fetch of a cold page waits on its read */
#define VET_PREFETCH_DIST	16

/* Reads ahead the pages of the next nblocks distinct blocks of dirty (sorted by block) from row pf; returns the first row whose page is not read ahead */
static uint16
prefetch_to(SiftAggVet *v, const VetRow *dirty, uint16 ndirty, uint16 pf, int nblocks)
{
	for (; pf < ndirty && nblocks > 0; pf++)
		if (pf == 0 || dirty[pf].blk != dirty[pf - 1].blk)
		{
			PrefetchBuffer(v->heap, MAIN_FORKNUM, dirty[pf].blk);
			nblocks--;
		}
	return pf;
}

/* How far ahead the fetches of rows sorted from block first to last read: none for one page, or a table that is not a heap */
static int
prefetch_dist(const SiftAggVet *v, BlockNumber first, BlockNumber last)
{
	return first == last || v->heap->rd_rel->relam != HEAP_TABLE_AM_OID ? 0 : Min(VET_PREFETCH_DIST, effective_io_concurrency);
}

static bool
row_visible(SiftAggVet *v, uint64 addr)
{
	const BlockNumber blk = (BlockNumber) (addr >> 16);

	if (blk != v->vm_blk)
	{
		v->vm_blk = blk;
		v->vm_visible = VM_ALL_VISIBLE(v->heap, blk, &v->vmbuf);
	}
	return v->vm_visible;
}

/* The rows of bs to fetch into dirty: every one, or (vm) those on pages the map does not have all-visible; *vm_used: the map kept one out */
static uint16
dirty_rows(SiftAggVet *v, const uint64 *tid, int off, int words, const SiftBatchSel *bs, bool vm, VetRow *dirty, bool *vm_used)
{
	uint16		ndirty = 0;

	for (int w = 0; w < words; w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + __builtin_ctzll(bits);
			const uint64 addr = tid[off + r];

			if (vm && row_visible(v, addr))
				*vm_used = true;
			else
			{
				Assert(ndirty < SIFT_VEC_LEN);
				dirty[ndirty++] = (VetRow) {(BlockNumber) (addr >> 16), (OffsetNumber) addr, r};
			}
		}
	return ndirty;
}

uint16
sift_agg_vet_mask(SiftAggVet *v, const uint64 *tid, int off, SiftVetWhy why, int n, SiftBatchSel *bs)
{
	const int	words = (n + 63) / 64;
	VetRow		dirty[SIFT_VEC_LEN];
	uint16		ndirty = 0,
				dead = 0,
				active = 0,
				blocks = 0;
	bool		vm_used = false,
				fenced = false;
	int			dist = 0;
	uint16		pf = 0;

	for (int w = 0; w < words; w++)
		active += sift_pc64(bs->mask[w]);
	v->vm_blk = InvalidBlockNumber;
	if (why != SIFT_VET_NONE)
		ndirty = dirty_rows(v, tid, off, words, bs, IsMVCCSnapshot(v->snap), dirty, &vm_used);
	if ((fenced = vm_used && v->vm_trusted != NULL && !v->vm_trusted(v->vm_arg)))
		ndirty = dirty_rows(v, tid, off, words, bs, false, dirty, &vm_used);
	if (ndirty > 1)
	{
		qsort(dirty, ndirty, sizeof(VetRow), by_block);
		dist = prefetch_dist(v, dirty[0].blk, dirty[ndirty - 1].blk);
		pf = prefetch_to(v, dirty, ndirty, 0, dist);
	}
	for (uint16 i = 0; i < ndirty; i++)
	{
		const VetRow *r = &dirty[i];
		ItemPointerData ptr;

		blocks += i == 0 || r->blk != dirty[i - 1].blk;
		if (dist > 0 && i > 0 && r->blk != dirty[i - 1].blk)
			pf = prefetch_to(v, dirty, ndirty, pf, 1);
		ItemPointerSet(&ptr, r->blk, r->off);
		if (!fetch_tid(v, &ptr))
		{
			bs->mask[r->row >> 6] &= ~(UINT64CONST(1) << (r->row & 63));
			dead++;
		}
	}
	if (ndirty > 0)
	{
		v->stats->heap_vet_rows += ndirty;
		v->stats->heap_vet_blocks += blocks;
		v->stats->heap_vet_why[fenced ? SIFT_VET_FENCE : why] += ndirty;
		v->stats->heap_rows_dead += dead;
	}
	active -= dead;
	bs->n_raw = n;
	bs->n_active = active;
	bs->all_active = active == n;
	bs->has_sel = false;
	return active;
}

static bool
ctid_in(SiftAggVet *v, uint64 lo, uint64 hi, uint64 addr)
{
	ItemPointerData tid;
	BlockNumber blk;

	if (v->heap == NULL)
		return addr >= lo && addr < hi;
	sift_f2_tid_set(&tid, addr);
	blk = ItemPointerGetBlockNumberNoCheck(&tid);
	if (blk < (BlockNumber) (lo >> 16) || blk > (BlockNumber) ((hi - 1) >> 16))
		return false;
	if (blk > (BlockNumber) (lo >> 16) && blk < (BlockNumber) ((hi - 1) >> 16))
		return true;
	if (!sift_agg_vet_fetch(v, addr))
		return false;
	tid = v->slot->tts_tid;
	addr = (uint64) ItemPointerGetBlockNumberNoCheck(&tid) << 16 | ItemPointerGetOffsetNumberNoCheck(&tid);
	return addr >= lo && addr < hi;
}

uint16
sift_agg_tid_mask(SiftAggVet *v, uint64 lo, uint64 hi, const uint64 *tid, int off, int n, SiftBatchSel *bs)
{
	const int	words = (n + 63) / 64;
	uint16		active = 0;

	for (int w = 0; w < words; w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + __builtin_ctzll(bits);

			if (lo < hi && ctid_in(v, lo, hi, tid[off + r]))
				active++;
			else
				bs->mask[w] &= ~(UINT64CONST(1) << (r & 63));
		}
	bs->n_raw = n;
	bs->n_active = active;
	bs->all_active = active == n;
	bs->has_sel = false;
	return active;
}
