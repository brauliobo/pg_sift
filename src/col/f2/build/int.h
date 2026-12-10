/*
 * col/f2/build/int.h - shared state between build.c and commit.c.
 */
#ifndef SIFT_F2_BUILD_INT_H
#define SIFT_F2_BUILD_INT_H

#include "col/f2/build/par.h"
#include "col/f2/build/stage.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/lookup/build.h"
#include "col/f2/uniq/unique.h"
#include "core/f2/progress.h"

#define SIFT_BUILD_LEVEL			SIFT_MAX_PART_LEVEL
#define SIFT_BUILD_TIER				SIFT_TIER_COLD_L2
#define SIFT_BUILD_MAX_PARTS		65536
#define SIFT_BUILD_SAMPLE_ROWS		8192
#define SIFT_BUILD_SAMPLE_RANGES	32
#define SIFT_BUILD_TARGET_PART_BYTES ((double) (128u << 20))
#define SIFT_BUILD_PART_FLOOR_BYTES	((double) (1u << 20))

struct SiftF2Build
{
	Relation	heap;
	Relation	index;
	SiftF2Rel  *f;
	SiftDerivedListBuildView derived;
	SiftRowBuf *rb;
	SiftCell   *cells;
	SiftCell  **elem;
	MemoryContext cx;
	MemoryContext runcx;		/* what writing one run allocates: the part, its sections and the commit; reset after each run */
	MemoryContext rowcxt;
	SiftPendDelRec *ended;		/* the rows of the run the heap has deleted but a snapshot may still see: deleted in the part once it is committed */
	int			nended;
	int			capended;
	SiftPartDesc written[SIFT_PARTLIST_CAP];	/* the parts of the runs not yet in the manifest: one commit takes a page of them */
	int			nwritten;
	uint64		budget;
	uint64		rows;
	SiftF2RowTicker tick;
	int			nparticipants;
	SiftF2UniqueBuild *unique;	/* the rows of a unique index by key, to find two of one key (NULL: the index is not unique) */
	SiftF2BuildHand *hand;		/* a participant of a parallel build: where the parts it ends with wait for the commit of the leader (NULL: it commits them) */
	SiftF2BuildGens *gens;		/* the generations the leader reserved for the runs of the participants */
	LWLock	   *commit_lock;	/* serializes intermediate commits across a parallel build's lock group */
	bool	   *range_gen_taken;	/* a staged parallel build: the ranges whose first part took its reserved generation */
	int			ranges;
	int			range;
	const SiftF2BuildRange *splits;
	double		est_comp_bytes;
	SiftF2BuildRangeOut *range_out;
	SiftPartDesc *ranged_parts;
	SiftPartDesc **ranged_multi;
	int		   *ranged_nparts;
	bool	   *ranged_has_part;
	SiftPendDelRec **ranged_dels;
	int		   *ranged_ndels;
	bool		ranged_committed;
	SiftF2Stage *stage;
	bool		presorted;
	bool		keys_cover_order;
	bool		tiny;			/* a part of the build is small enough for sift_compact_pack_tails */
	struct SiftF2ScopeFuse *fuse;	/* the summaries written with the parts (NULL: built after them) */
	uint32		scopes_fused;	/* the scopes the leader published, a bit each by ordinal */
	int			parts_written;
#ifdef SIFT_TESTING
	SiftF2StageStats stage_stats;
#endif
};
typedef struct SiftF2Build BuildState;

static inline bool
sift_f2_build_needs_stage(const SiftF2Build *bs, const IndexInfo *info)
{
	return bs->ranges > 1 || info->ii_Unique;
}

static inline bool
sift_f2_build_needs_unique_sort(const SiftF2Build *bs)
{
	return bs->index->rd_index->indisunique && !sift_f2_unique_order_matches(bs->index, bs->f);
}

#endif							/* SIFT_F2_BUILD_INT_H */
