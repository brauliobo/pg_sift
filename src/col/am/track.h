#ifndef SIFT_COL_AM_TRACK_H
#define SIFT_COL_AM_TRACK_H

#include "postgres.h"
#include "access/htup_details.h"
#include "utils/rel.h"

typedef struct SiftChainRoots
{
	Oid			rel;
	RelFileNumber relnumber;
	BlockNumber blk;
	CommandId	cid;
	bool		roots_read;
	OffsetNumber roots[MaxHeapTuplesPerPage];
} SiftChainRoots;

extern OffsetNumber sift_chain_root(SiftChainRoots *memo, Relation heap, ItemPointer tid);

#endif
