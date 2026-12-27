/*
 * col/f2/vacuum/vm.h - the heap blocks VACUUM may still find dead tuples in, from the visibility map of the heap: ambulkdelete skips the parts and granules whose rows lie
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

extern void sift_vm_dirty_free(SiftVmDirtySet *ds);

/* Whether any block of [lo, hi] may hold a dead item: false is the proof that none does */
extern bool sift_vm_dirty_overlaps(const SiftVmDirtySet *ds, BlockNumber lo, BlockNumber hi);

#ifndef SIFT_S49_STANDALONE
#include "access/visibilitymapdefs.h"
#include "storage/bufpage.h"
#include "utils/rel.h"

#define SIFT_VM_MAPSIZE (BLCKSZ - MAXALIGN(SizeOfPageHeaderData))

/* The set of the heap the vacuum is of; the set that skips nothing for a relation of another access method */
extern void sift_vm_dirty_build(SiftVmDirtySet *ds, Relation heap);
#ifdef SIFT_TESTING
extern uint64 sift_vm_page_reads;
#endif
#endif

#endif							/* SIFT_COL_F2_VAC_VM_H */
