#ifndef SIFT_F2_SCOPE_CHUNK_COW_H
#define SIFT_F2_SCOPE_CHUNK_COW_H

#include "col/f2/scope/chunk_tree.h"

struct SiftDerivedBuild;

typedef struct ScopeCowSpan
{
	uint64		off;
	uint64		len;
	uint64		part_gen;
	uint64		part_bytes;
	BlockNumber header_blk;
	uint32		crc;
	uint16		tag;
	uint16		pad;
	uint32		part_off;
	uint32		part_slot;
	uint32		part_len;
} ScopeCowSpan;

typedef struct ScopeCowDir
{
	uint64		len;
	uint32		n;
	uint32		version;
	ScopeCowSpan spans[FLEXIBLE_ARRAY_MEMBER];
} ScopeCowDir;

/*
 * COW backing-part dead-span bounds:
 * - Per backing part: repack any part with less than half its bytes live.
 * - Index-wide: when total dead bytes reach SIFT_SCOPE_COW_DEAD_PCT (25%,
 *   matching SIFT_MERGE_DEAD_PCT) of backing bytes, coalesce every part with
 *   dead bytes so steady churn converges to a bounded space amplification.
 */
#define SIFT_SCOPE_COW_PART_LIVE_DENOM	2
#define SIFT_SCOPE_COW_DEAD_PCT			25

extern void sift_scope_cow_dead_bytes(Relation rel, const SiftPartDesc *root, uint64 *dead_bytes, uint64 *total_bytes);
extern uint64 sift_scope_cow_size(uint32 n);

#endif
