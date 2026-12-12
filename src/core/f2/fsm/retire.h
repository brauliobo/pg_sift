#ifndef SIFT_FSM_RETIRE_H
#define SIFT_FSM_RETIRE_H

#include "core/f2/fsm/fsm.h"

typedef struct SiftReleaseBatch
{
	SiftExtent *ext;
	int			used;
	int			count;
	uint64		blocks;
	BlockNumber head;
	BlockNumber tail;
	uint16		cls;
} SiftReleaseBatch;

typedef struct SiftRetire
{
	SiftExtent	ext[2 * SIFT_FSM_PAGE_CAP];
	SiftReleaseBatch structural;
	SiftReleaseBatch payload;
	uint64		packed;
} SiftRetire;

extern void sift_fsm_stage_batch(Relation rel, SiftReleaseBatch *batch, BlockNumber blk);
extern void sift_fsm_attach_batches(Relation rel, SiftXlog *x, const SiftRetire *release, FullTransactionId safexid);

#endif
