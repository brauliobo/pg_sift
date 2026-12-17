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

extern const ScopeCowDir *sift_scope_cow_open(Relation rel, const SiftPart *root, const SiftSecDirEntry *sec);
extern ScopeCowDir *sift_scope_cow_plan(Relation rel, const SiftScopeWrite *packed, ScopeChunkReader *old,
										const ScopeCowSpan *spans, int nspans, SiftScopeWrite *local, uint64 *cost);
extern void sift_scope_cow_write(Relation rel, struct SiftDerivedBuild *build, const SiftScopeWrite *packed, ScopeCowDir *dir);
extern void sift_scope_cow_link(Relation rel, const SiftPartDesc *root, const SiftPartDesc *staging, struct SiftDerivedBuild *build);
extern uint64 sift_scope_cow_size(uint32 n);
extern void *sift_scope_cow_encode(const ScopeCowDir *dir, uint64 *len);

#endif
