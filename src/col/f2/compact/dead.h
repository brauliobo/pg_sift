#ifndef SIFT_F2_COMPACT_DEAD_H
#define SIFT_F2_COMPACT_DEAD_H

#include "col/f2/part/format.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/xid_cache.h"

/* The dead rows of a deletion vector as a bit for each row of the granules that have any (none for the others): what a compaction asks of a vector, in a twelfth of its bytes */
typedef uint64 **DeadBits;

static inline bool
sift_compact_bits_dead(const DeadBits bits, uint32 g, uint16 row)
{
	return bits != NULL && bits[g] != NULL && ((bits[g][row >> 6] >> (row & 63)) & 1) != 0;
}

/*
 * all: every row the vector names; settled: the rows whose deleter committed before the horizon, which the outputs drop; committed: those and the rows whose deleter committed after
 * it, which a join carries and a delete made meanwhile never names again
 */
typedef struct SiftCompactDead
{
	DeadBits all;
	DeadBits settled;
	DeadBits committed;
	FullTransactionId stripped;
	uint32 stream_len;
	bool unsettled;
} SiftCompactDead;

extern uint64 *sift_compact_settled_gran(SiftCompactDead *dead, uint32 ngranules, uint32 g, uint16 rows);
extern SiftCompactDead sift_compact_bits_of(Relation rel, const SiftPartDesc *d, uint32 ngranules, const uint16 *grows, SiftXidHorizonCache *hc);

/* One input of a compaction (inputs.c) */
typedef struct SiftCompactIn
{
	SiftPartDesc d;
	SiftPart   *part;
	MemoryContext cx;
	const SiftGranuleDesc *dir;
	uint32		ngranules;
	uint32		g_lo;			/* the granules [g_lo, g_hi) are the ones this compaction reads of the part: all, but for a slice of a compaction of several participants */
	uint32		g_hi;
	uint16	   *grows;
	SiftCompactDead dead;
	const SiftColRemap *remap;
	bool		share;			/* a share of a parallel compaction: the leader releases the blocks of the part */
} SiftCompactIn;

/* The parts of the generations gens (or ngens descriptors read from source) as inputs of a compaction of the partition */
extern SiftCompactIn *sift_compact_read_inputs(Relation rel, uint64 part_id, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, SiftXidHorizonCache *hc,
											   SiftSpool *source);
extern bool sift_compact_any_packed_slot(const SiftCompactIn *in, int ngens);

#endif
