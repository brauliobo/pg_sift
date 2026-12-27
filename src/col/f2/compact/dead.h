#ifndef SIFT_F2_COMPACT_DEAD_H
#define SIFT_F2_COMPACT_DEAD_H

#include "col/f2/part/format.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/xid_cache.h"

/* The dead rows of a deletion vector as a bit for each row of the granules that have any (none for the others): what a compaction asks of a vector, in a twelfth of its bytes */
typedef uint64 **DeadBits;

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

#endif
