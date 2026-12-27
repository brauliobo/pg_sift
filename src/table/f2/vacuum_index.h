#ifndef SIFT_TBL_F2_VACUUM_INDEX_H
#define SIFT_TBL_F2_VACUUM_INDEX_H

#include "postgres.h"

#include "storage/itemptr.h"

#include "core/u64set.h"

typedef struct SiftVacOrphanBatch
{
	uint64		limit;
	void	   *rs;
	bool		deferred;
} SiftVacOrphanBatch;

extern bool sift_tbl_vacuum_orphan_batch_take(SiftVacOrphanBatch *batch, ItemPointer itemptr);

#endif
