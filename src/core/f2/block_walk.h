/*
 * core/f2/block_walk.h - unified reachable-block walker for format major 2: walks the metapage, allocator root/lists/slabs, partition directory, part lists, parts (inline/packed/extlist),
 * multi-extent deletion vectors, per-part and partition column delta chains, tier directory, L0 slabs/shard directories, pending deletes, scope directory/summaries, projection directories/parts,
 * key journal, and wide blobs (core/f2/block_walk.c). Shared by orphan sweep (core/f2/fsm/sweep.c), block ownership check (col/f2/check_blocks.c), and sift.col_extents (col/f2/maint.c).
 */
#ifndef SIFT_CORE_F2_BLOCK_WALK_H
#define SIFT_CORE_F2_BLOCK_WALK_H

#include "core/host.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/manifest.h"

typedef enum SiftF2BlockKind
{
	SIFT_BLK_META,
	SIFT_BLK_DIR,
	SIFT_BLK_LIST,
	SIFT_BLK_PART_TAIL,
	SIFT_BLK_PART,
	SIFT_BLK_PACKED,
	SIFT_BLK_DV,
	SIFT_BLK_SLAB,
	SIFT_BLK_PEND,
	SIFT_BLK_DELTA,
	SIFT_BLK_SCOPE_DIR,
	SIFT_BLK_SCOPE,
	SIFT_BLK_PROJ_DIR,
	SIFT_BLK_PROJ,
	SIFT_BLK_JRNL,
	SIFT_BLK_WIDE,
	SIFT_BLK_TIER,
	SIFT_BLK_FSM_LIST,
	SIFT_BLK_SLAB_FREE,
	SIFT_BLK_FREE,
	SIFT_BLK_POOL,
	SIFT_BLK_STRUCT_PENDING,
	SIFT_NBLK_KINDS
} SiftF2BlockKind;

typedef void (*SiftF2BlockEmit) (void *ctx, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks);

typedef struct SiftF2BlockWalk
{
	Relation	rel;
	SiftColMetaPageData meta;
	SiftF2BlockEmit emit;
	void	   *ctx;
	bool		strict;			/* true: SIFT_CORRUPT on invalid page/link; false: set why and return false */
	bool		walk_free;		/* true: emit SIFT_BLK_FREE for free-list and quarantine extents */
	bool		emit_pool;		/* true: emit SIFT_BLK_POOL for unclaimed pool_mask blocks */
	bool		keep_slabs;		/* true: caller owns slabs and frees via sift_fsm_dir_free */
	const char *why;			/* reason when !strict and walk returns false */
	PGAlignedBlock root;		/* copy of SIFT_FSM_BLKNO */
	SiftFsmSlabDir slabs;
	BlockNumber pool_lo;
	uint32		pool_mask;
	uint32		pool_seen;
	BlockNumber *packed;
	Size		npacked;
	Size		max_packed;
	MemoryContext cx;
	MemoryContext open_cx;
} SiftF2BlockWalk;

extern const char *sift_f2_block_label(SiftF2BlockKind kind);
extern const char *sift_f2_block_extent_name(SiftF2BlockKind kind);
extern bool sift_f2_walk_blocks(SiftF2BlockWalk *w);

#endif							/* SIFT_CORE_F2_BLOCK_WALK_H */
