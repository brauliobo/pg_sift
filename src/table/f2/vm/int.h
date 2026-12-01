/*
 * table/f2/vm/int.h - private helpers shared across table/f2/vm/.
 */
#ifndef SIFT_TBL_F2_VM_INT_H
#define SIFT_TBL_F2_VM_INT_H

#include "core/f2/vm_xlog.h"
#include "table/f2/vm/vm.h"

static inline uint32
sift_vm_stripe(BlockNumber vblock)
{
	return (vblock / SIFT_VM_BLOCKS_PER_WORD) % SIFT_VM_LOCK_SLOTS;
}

extern void sift_vm_words_mark(uint64 *words, uint64 base, uint64 lo, uint64 hi);

#endif
