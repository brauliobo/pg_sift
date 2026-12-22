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
 * - Per backing part: repack any part with less than a quarter of its bytes live.
 * - Index-wide (idle repack): when total dead bytes reach SIFT_SCOPE_COW_DEAD_PCT
 *   (25%, matching SIFT_MERGE_DEAD_PCT) of backing bytes, coalesce every part with
 *   dead bytes so steady churn converges to a bounded space amplification.
 */
#define SIFT_SCOPE_COW_PART_LIVE_DENOM	4
#define SIFT_SCOPE_COW_DEAD_PCT			25

extern const ScopeCowDir *sift_scope_cow_open(Relation rel, const SiftPart *root, const SiftSecDirEntry *sec);
extern bool sift_scope_cow_has_range(const ScopeCowDir *dir, uint64 off, uint64 len, uint16 tag);
extern bool sift_scope_cow_copy_spans(const ScopeCowDir *prior, uint64 old_off, uint64 len, uint16 tag, uint64 new_off,
									  ScopeCowSpan **spans, uint64 **span_borrowed, uint32 *nspans, uint32 *cap,
									  uint64 *borrowed_total, MemoryContext mcxt);
extern ScopeCowDir *sift_scope_cow_plan(Relation rel, const SiftScopeWrite *packed, ScopeChunkReader *old,
										const ScopeCowSpan *spans, int nspans, SiftScopeWrite *local, uint64 *cost);
extern void sift_scope_cow_write(Relation rel, struct SiftDerivedBuild *build, const SiftScopeWrite *packed, ScopeCowDir *dir);
extern bool sift_scope_cow_needs_repack(Relation rel, const SiftPartDesc *root);
extern void sift_scope_cow_dead_bytes(Relation rel, const SiftPartDesc *root, uint64 *dead_bytes, uint64 *total_bytes);
extern bool sift_scope_cow_repack(Relation rel, struct SiftDerivedBuild *build, SiftPartDesc *root,
								  uint64 publication_cost, uint64 started);
extern void sift_scope_cow_link(Relation rel, const SiftPartDesc *root, const SiftPartDesc *staging, struct SiftDerivedBuild *build);
extern uint64 sift_scope_cow_size(uint32 n);
extern void *sift_scope_cow_encode(const ScopeCowDir *dir, uint64 *len);

#endif
