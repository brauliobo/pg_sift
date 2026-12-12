/*
 * col/f2/vacuum/vm.h - the heap blocks VACUUM may still find dead tuples in, from the visibility map of the heap (spec 49 5): ambulkdelete skips the parts and granules whose rows lie
 * in blocks the map says all-visible.
 *
 * Soundness: VACUUM never sets all-visible on a block that holds a dead item before ambulkdelete returns, and a concurrent change only clears the bit, so a block all-visible when the
 * set is built is a block the callback names no TID of. Only the public state of the map is read (the pages of its fork, under a share lock); the callback state is never touched.
 */
#ifndef SIFT_COL_F2_VAC_VM_H
#define SIFT_COL_F2_VAC_VM_H

#include "postgres.h"

#include "storage/block.h"

typedef struct SiftVmDirtySet
{
	BlockNumber nheap_blocks;
	uint64	   *blocks;
	uint64	   *nonempty;
	bool		all_dirty;
} SiftVmDirtySet;

static inline bool
sift_vm_dirty_contains(const SiftVmDirtySet *ds, BlockNumber blk)
{
	return ds->all_dirty || blk >= ds->nheap_blocks || (ds->blocks[blk / 64] & (UINT64CONST(1) << (blk % 64))) != 0;
}

/* 2 bits for each heap block in the map: bit 0 all-visible, bit 1 all-frozen; one 64-bit word is 32 blocks */
#define SIFT_VM_BLOCKS_PER_WORD		32
#define SIFT_VM_ALL_VISIBLE_BITS	UINT64CONST(0x5555555555555555)

/* The bloom bit of a heap block, as SEC_TID_INDEX keeps it (sift_tid_block_bit of an address in the block) */
static inline uint64
sift_vm_blk_bit(BlockNumber blk)
{
	return UINT64CONST(1) << ((blk * UINT64CONST(0x9E3779B97F4A7C15)) >> 58);
}

/* An empty set for a heap of nheap_blocks blocks: no block is dirty yet, and a block past them always is */
extern void sift_vm_dirty_init(SiftVmDirtySet *ds, BlockNumber nheap_blocks);

/* The words of the map for the blocks [base, base + 32 * nwords): the blocks whose all-visible bit is clear are added; base is a multiple of 32 */
extern void sift_vm_dirty_scan_words(SiftVmDirtySet *ds, BlockNumber base, const uint64 *words, int nwords);

extern void sift_vm_dirty_free(SiftVmDirtySet *ds);
extern int sift_vm_dirty_collect(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi, BlockNumber *out, int max);

/* Whether any block of [lo, hi] may hold a dead item: false is the proof that none does */
extern bool sift_vm_dirty_overlaps(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi);

/* The same for a granule whose rows lie in the blocks of bloom (a bit for each, sift_vm_blk_bit): a dirty block of the range that the granule has no bit for is not a reason to read it */
extern bool sift_vm_dirty_overlaps_bloom(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi, uint64 bloom);

#ifndef SIFT_S49_STANDALONE
#include "access/visibilitymapdefs.h"
#include "storage/bufpage.h"
#include "utils/rel.h"

#define SIFT_VM_MAPSIZE (BLCKSZ - MAXALIGN(SizeOfPageHeaderData))
#define SIFT_VM_BLOCKS_PER_PAGE ((BlockNumber) (SIFT_VM_MAPSIZE * 8 / BITS_PER_HEAPBLOCK))

/* The set of the heap the vacuum is of; the set that skips nothing for a relation of another access method */
extern void sift_vm_dirty_build(SiftVmDirtySet *ds, Relation heap);
#ifdef SIFT_TESTING
extern uint64 sift_vm_page_reads;
#endif
#endif

#endif							/* SIFT_COL_F2_VAC_VM_H */
