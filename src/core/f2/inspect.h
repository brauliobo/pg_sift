#ifndef SIFT_F2_INSPECT_H
#define SIFT_F2_INSPECT_H

#include "core/f2/manifest/manifest.h"

typedef struct SiftF2Counts
{
	int64		parts;
	int64		slabs;
	int			partitions;
} SiftF2Counts;

typedef struct SiftF2Free
{
	uint64		reusable_blocks;
	uint64		reusable_extents;
	uint64		quarantine_blocks;
	uint64		struct_pending_blocks;
	uint64		quarantine_extents;
	uint64		meta_free_blocks;
	uint64		tail_blocks;
	uint64		largest_extent;
} SiftF2Free;

typedef bool (*SiftF2PartitionFn) (Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *parts, int nparts, void *arg);

extern SiftF2Counts sift_f2_inspect_partitions(Relation rel, bool read_lists, SiftF2PartitionFn visit, void *arg);
extern SiftF2Free sift_f2_inspect_free(Relation rel);
extern bool sift_f2_maintenance_busy(Relation rel);
extern bool sift_f2_l0_backlog_due(Relation rel);
extern bool sift_f2_quarantine_info(Relation index, int *sqlerrcode, char *reason, Size reason_len);

/* Blocks reserved by the allocator that are not currently free. */
static inline int64
sift_f2_used_blocks(BlockNumber high_water, BlockNumber relation_blocks, uint64 free_blocks)
{
	(void) relation_blocks;
	return Max((int64) high_water - (int64) free_blocks, 0);
}

#endif
