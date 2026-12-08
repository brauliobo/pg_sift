#ifndef SIFT_TBL_F2_VACUUM_INDEX_H
#define SIFT_TBL_F2_VACUUM_INDEX_H

#include "postgres.h"

#include "storage/itemptr.h"

#include "core/u64set.h"

typedef struct SiftVacOrphanBatch
{
	uint64		limit;
	SiftU64Set admitted;
	bool		deferred;
} SiftVacOrphanBatch;

static inline uint64
sift_tbl_vacuum_tid_cost(int nindexes)
{
	return 2 * BLCKSZ * (uint64) nindexes;
}

extern uint64 sift_tbl_vacuum_tid_limit(uint64 cap, int nindexes);
extern void sift_tbl_vacuum_orphan_batch_init(SiftVacOrphanBatch *batch, uint64 limit);
extern bool sift_tbl_vacuum_orphan_batch_take(SiftVacOrphanBatch *batch, ItemPointer itemptr);
extern void sift_tbl_vacuum_orphan_batch_free(SiftVacOrphanBatch *batch);

#endif
