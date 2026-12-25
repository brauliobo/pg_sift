/*
 * col/f2/tail_plan.h - which part holds the end of the file in place and where the rewrite of it may go, from the extents everything in the file holds. The pass of f2_tail.c asks for
 * for a move, makes it, and asks again until the holders of the first plan are moved. Nothing here reads a page.
 */
#ifndef SIFT_F2_TAIL_PLAN_H
#define SIFT_F2_TAIL_PLAN_H

#include "core/host.h"

#include "core/extent.h"

/* STOR[STOR-F2-04]: the tail is relocated once 10% of the file trails the holder (was 20%: up to 19.9% of trailing bloat survived every VACUUM) */
#define SIFT_TAIL_RELOCATE_PCT	10
#define SIFT_TAIL_PIECES_PCT	(SIFT_TAIL_RELOCATE_PCT / 2)

typedef enum SiftTailKind
{
	TAIL_PART = 0,				/* a base part with its deletion vector */
	TAIL_SCOPE,				/* the summary of a scope */
	TAIL_SCOPE_CHUNK
} SiftTailKind;

/* What one holder of blocks spans: the least block and one past the greatest, and the blocks a rewrite of it takes (for a directory, the pages of both chains it rewrites) */
typedef struct SiftTailSpan
{
	SiftTailKind kind;
	BlockNumber lo;
	BlockNumber hi;
	uint64		blocks;
} SiftTailSpan;

typedef struct SiftTailPick
{
	int			top;			/* the index of the span that holds the high-water mark */
	int			run;			/* the holders that reach farthest and must all move for the cut: top is the first of them */
	BlockNumber below_part;		/* its rewrite goes below this block: below the part itself and the others */
	BlockNumber below_cut;		/* when the free space under the part does not hold it: below the block at which a cut saves the share the move already requires */
} SiftTailPick;

/*
 * The holders at the end of the file are rewritten when the ones that reach farthest, k of them, alone pin the high-water mark: what lies between the highest of the others and the mark is at
 * least SIFT_TAIL_RELOCATE_PCT of the file and min_gap blocks, and the free extents hold the k. A directory or a projection part is a holder like any other, and a handful of them near the end
 * (a projection part and its directory pages for each part of a partition) is the usual way a file is pinned, so the pick looks past the first holder. The pick is the highest holder, to be
 * rewritten below below_part or, failing that, below below_cut; the pass asks again after each move and makes as many as the run it was first told (the small parts that a streaming
 * compaction writes at the end of the file are a run of as many moves as it has parts). (sift_f2_wire::tail_plan)
 */
extern bool sift_tail_pick(const SiftTailSpan *span, int n, BlockNumber hw, uint64 free_blocks, BlockNumber min_gap, SiftTailPick *out);

/* The most extents the free space below a cut may be cut into for a move that copies the blocks above it: a free space in more pieces would give the part more extents than the file gains */
#define SIFT_TAIL_MAX_PIECES	4096

/* The blocks of the extents at or above cut */
static inline uint64
sift_tail_blocks_from(const SiftExtent *ext, int n, BlockNumber cut)
{
	uint64		blocks = 0;

	for (int i = 0; i < n; i++)
		if ((uint64) ext[i].start + ext[i].nblocks > cut)
			blocks += (uint64) ext[i].start + ext[i].nblocks - Max(ext[i].start, cut);
	return blocks;
}

/* What a holder is for the pieces of its stream to be moved: the extents of the stream (none: the holder is not moved piece by piece), the end of its header and extent-list pages and of its deletion vector */
typedef struct SiftTailPart
{
	const SiftExtent *stream;
	int			nstream;
	BlockNumber meta_hi;
	BlockNumber dv_hi;
	uint32		dv_blocks;
} SiftTailPart;

static inline BlockNumber
sift_tail_stream_hi(const SiftTailPart *p)
{
	BlockNumber hi = 0;

	for (int i = 0; i < p->nstream; i++)
		hi = Max(hi, p->stream[i].start + p->stream[i].nblocks);
	return hi;
}

extern bool sift_tail_pick_cut(const SiftTailSpan *span, const SiftTailPart *part, int n, BlockNumber hw, bool require_end, uint64 free_blocks, BlockNumber min_gap,
							   BlockNumber from, BlockNumber *cut);

#endif							/* SIFT_F2_TAIL_PLAN_H */
