#ifndef SIFT_BM25_MATCH_H
#define SIFT_BM25_MATCH_H

#include "core/sift.h"

/*
 * Unordered matches in heap order, one page per call: offmask holds matched
 * live offsets (bit off-1); recheck when some of them need the text (a phrase
 * the stored positions do not decide: segments without them, write buffer matches,
 * a negated phrase), all but those in sure, which the index decides alone. Pages of different segments sharing a block are
 * merged (disjoint by invariant I1). Holds no buffer between calls.
 */
typedef struct SiftPageMatch
{
	BlockNumber blk;
	uint64		offmask[SIFT_OFFMASK_WORDS];
	uint64		sure[SIFT_OFFMASK_WORDS];	/* subset of offmask, only with recheck */
	uint64		attr_sure[SIFT_OFFMASK_WORDS];
	bool		recheck;
} SiftPageMatch;

static inline bool
sift_page_sure(const SiftPageMatch *pm, int off)
{
	return pm->sure[(off - 1) / 64] >> ((off - 1) % 64) & 1;
}

typedef struct SiftMatchIter SiftMatchIter;

#endif
