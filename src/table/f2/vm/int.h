/*
 * table/f2/vm/int.h - private helpers shared across table/f2/vm/.
 */
#ifndef SIFT_TBL_F2_VM_INT_H
#define SIFT_TBL_F2_VM_INT_H

#include "core/f2/manifest/manifest.h"
#include "core/f2/vm_xlog.h"
#include "table/f2/vm/vm.h"

#define SIFT_VM_EVEN_BITS UINT64CONST(0x5555555555555555)

typedef struct Span
{
	uint64		lo;
	uint64		hi;
	TransactionId xid;			/* the newest transaction whose rows the span makes visible to everyone */
	uint32		part_id;
	const SiftPartDesc *part;	/* of a clean span: the part, to count its rows */
} Span;

typedef struct Spans
{
	Span	   *v;
	int			n;
	int			cap;
} Spans;

typedef struct VmPartial
{
	BlockNumber vblock;
	TransactionId horizon;
	bool		frozen;
	bool		publish;
} VmPartial;

typedef struct VmOrphanSweep
{
	const VmPartial *entries;
	uint32		n;
	uint64	   *live;			/* n * SIFT_TBL_OFFMASK_WORDS */
	SiftVmClearRange *gaps;
	int			ngaps;
} VmOrphanSweep;

extern void sift_vm_orphan_gaps(VmOrphanSweep *sw, const Spans *clean, const Spans *unfit, uint64 limit);
extern bool sift_vm_orphan_gap(const VmOrphanSweep *sw, BlockNumber blk);
extern int32 sift_vm_swept_find(const VmPartial *entries, uint32 n, BlockNumber blk);
extern bool sift_vm_orphan_reaped(ItemPointer itemptr, const VmOrphanSweep *sw);

static inline uint32
sift_vm_stripe(BlockNumber vblock)
{
	return (vblock / SIFT_VM_BLOCKS_PER_WORD) % SIFT_VM_LOCK_SLOTS;
}

extern void sift_vm_words_mark(uint64 *words, uint64 base, uint64 lo, uint64 hi);
extern bool sift_vm_col_delta_newest(Relation rel, const SiftPartitionEntry *e, FullTransactionId *newest);
extern void sift_vm_store_counts(Relation rel, bool counts, BlockNumber all_visible, BlockNumber all_frozen, uint64 total, uint32 set_flags, uint32 clear_flags);
/* Marks that the relation may have orphans; it never turns the map on, which a server without the resource manager could not log */
extern void sift_vm_mark_orphans(Relation rel);

#endif
