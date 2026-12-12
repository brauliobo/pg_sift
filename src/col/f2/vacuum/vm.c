/*
 * col/f2/vacuum/vm.c - the dirty set of a heap's visibility map (col/f2/vacuum/vm.h).
 */
#include "postgres.h"

#include "col/f2/vacuum/vm.h"

#define VM_WORDS(n) (((uint64) (n) + 63) / 64)

void
sift_vm_dirty_init(SiftVmDirtySet *ds, BlockNumber nheap_blocks)
{
	Size		nwords = VM_WORDS(nheap_blocks);

	*ds = (SiftVmDirtySet) {.nheap_blocks = nheap_blocks,
		.blocks = palloc0(nwords * sizeof(uint64)),
		.nonempty = palloc0(VM_WORDS(nwords) * sizeof(uint64))};
}

static void
add_bits(SiftVmDirtySet *ds, uint32 w, uint64 bits)
{
	if (bits == 0)
		return;
	ds->blocks[w] |= bits;
	ds->nonempty[w / 64] |= UINT64CONST(1) << (w % 64);
}

static uint64
range_mask(uint32 lo, uint32 hi)
{
	return (UINT64_MAX << (lo % 64)) & (UINT64_MAX >> (63 - hi % 64));
}

void
sift_vm_dirty_scan_words(SiftVmDirtySet *ds, BlockNumber base, const uint64 *words, int nwords)
{
	for (int w = 0; w < nwords; w++)
	{
		uint64		b = (uint64) base + (uint64) w * SIFT_VM_BLOCKS_PER_WORD;
		uint64		clear = ~words[w] & SIFT_VM_ALL_VISIBLE_BITS;

		if (b >= ds->nheap_blocks)
			break;
		clear = (clear | (clear >> 1)) & UINT64CONST(0x3333333333333333);
		clear = (clear | (clear >> 2)) & UINT64CONST(0x0F0F0F0F0F0F0F0F);
		clear = (clear | (clear >> 4)) & UINT64CONST(0x00FF00FF00FF00FF);
		clear = (clear | (clear >> 8)) & UINT64CONST(0x0000FFFF0000FFFF);
		clear = (clear | (clear >> 16)) & UINT64CONST(0xFFFFFFFF);
		add_bits(ds, b / 64, clear << (b % 64));
	}
}

void
sift_vm_dirty_free(SiftVmDirtySet *ds)
{
	if (!ds->all_dirty)
	{
		pfree(ds->nonempty);
		pfree(ds->blocks);
	}
	*ds = (SiftVmDirtySet) {0};
}

static uint32
next_nonempty(const SiftVmDirtySet *ds, uint32 first, uint32 last)
{
	if (first > last)
		return last + 1;
	for (uint32 w = first / 64; w <= last / 64; w++)
	{
		uint64		bits = ds->nonempty[w] & range_mask(Max(first, w * 64), Min(last, w * 64 + 63));

		if (bits != 0)
			return w * 64 + __builtin_ctzll(bits);
	}
	return last + 1;
}

static uint64
dirty_in_word(const SiftVmDirtySet *ds, uint32 w, BlockNumber lo, BlockNumber hi)
{
	return ds->blocks[w] & range_mask(Max(lo, w * 64), Min(hi, w * 64 + 63));
}

static bool
overlaps(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi, uint64 bloom)
{
	uint32		last = hi / 64;

	if (ds->all_dirty || hi >= ds->nheap_blocks)
		return true;
	if (bloom == 0)
		return false;
	for (uint32 w = next_nonempty(ds, lo / 64, last); w <= last; w = next_nonempty(ds, w + 1, last))
	{
		uint64		bits = dirty_in_word(ds, w, lo, hi);

		if (bloom == UINT64_MAX && bits != 0)
			return true;
		for (; bits != 0; bits &= bits - 1)
			if ((bloom & sift_vm_blk_bit(w * 64 + __builtin_ctzll(bits))) != 0)
				return true;
	}
	return false;
}

int
sift_vm_dirty_collect(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi, BlockNumber *out, int max)
{
	uint32		last = hi / 64;
	int			n = 0;

	if (ds->all_dirty || hi >= ds->nheap_blocks)
		return -1;
	for (uint32 w = next_nonempty(ds, lo / 64, last); w <= last; w = next_nonempty(ds, w + 1, last))
		for (uint64 bits = dirty_in_word(ds, w, lo, hi); bits != 0; bits &= bits - 1)
		{
			if (n == max)
				return -1;
			out[n++] = w * 64 + __builtin_ctzll(bits);
		}
	return n;
}

bool
sift_vm_dirty_overlaps(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi)
{
	return overlaps(ds, lo, hi, UINT64_MAX);
}

bool
sift_vm_dirty_overlaps_bloom(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi, uint64 bloom)
{
	return overlaps(ds, lo, hi, bloom);
}

#ifndef SIFT_S49_STANDALONE
#include "col/f2/vacuum/vm_capture.h"

#include "access/heapam.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "storage/bufmgr.h"
#include "storage/smgr.h"
#include "port/pg_bswap.h"

#ifdef SIFT_TESTING
uint64 sift_vm_page_reads;
#endif

static void
give_up(SiftVmDirtySet *ds)
{
	*ds = (SiftVmDirtySet) {.all_dirty = true};
}

BlockNumber
sift_vm_dirty_capture(SiftVmDirtySet *ds, Relation heap, uint8 vm_flag, BlockNumber limit)
{
	BlockNumber nblocks;
	BlockNumber nvm;
	uint64		words[BLCKSZ / sizeof(uint64)];

	if (heap == NULL || heap->rd_rel->relam != HEAP_TABLE_AM_OID)
	{
		give_up(ds);
		return 0;
	}
	nblocks = RelationGetNumberOfBlocks(heap);
	nvm = smgrexists(RelationGetSmgr(heap), VISIBILITYMAP_FORKNUM) ? smgrnblocks(RelationGetSmgr(heap), VISIBILITYMAP_FORKNUM) : 0;
	if (nvm == 0)
	{
		give_up(ds);
		return 0;
	}
	limit = Min(limit, nblocks);
	sift_vm_dirty_init(ds, limit);
	for (BlockNumber m = 0; (uint64) m * SIFT_VM_BLOCKS_PER_PAGE < limit; m++)
	{
		BlockNumber base = m * SIFT_VM_BLOCKS_PER_PAGE;
		int			nwords = SIFT_VM_MAPSIZE / sizeof(uint64);

		if (m >= nvm)
		{
			for (uint32 w = base / 64; w < VM_WORDS(limit); w++)
				add_bits(ds, w, UINT64_MAX << (w == base / 64 ? base % 64 : 0));
			break;
		}
		{
			Buffer		buf = ReadBufferExtended(heap, VISIBILITYMAP_FORKNUM, m, RBM_ZERO_ON_ERROR, NULL);

			LockBuffer(buf, BUFFER_LOCK_SHARE);
			memset(words, 0, sizeof(words));
			memcpy(words, PageGetContents(BufferGetPage(buf)), SIFT_VM_MAPSIZE);
			UnlockReleaseBuffer(buf);
#ifdef SIFT_TESTING
			sift_vm_page_reads++;
#endif
		}
#ifdef WORDS_BIGENDIAN
		for (int w = 0; w < nwords; w++)
			words[w] = pg_bswap64(words[w]);
#endif
		if (vm_flag == VISIBILITYMAP_ALL_FROZEN)
			for (int w = 0; w < nwords; w++)
				words[w] >>= 1;
		sift_vm_dirty_scan_words(ds, base, words, nwords);
	}
	return (BlockNumber) Min(nblocks, (uint64) nvm * SIFT_VM_BLOCKS_PER_PAGE);
}

void
sift_vm_dirty_build(SiftVmDirtySet *ds, Relation heap)
{
	(void) sift_vm_dirty_capture(ds, heap, VISIBILITYMAP_ALL_VISIBLE, MaxBlockNumber);
}
#endif
