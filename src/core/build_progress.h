#ifndef SIFT_BUILD_PROGRESS_H
#define SIFT_BUILD_PROGRESS_H

#include "postgres.h"
#include "commands/progress.h"
#include "utils/backend_progress.h"
#include "utils/rel.h"

static inline bool
sift_build_heap_total(Relation heap)
{
	if (heap->rd_rel->reltuples <= 0)
		return false;
	pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_TOTAL, (int64) heap->rd_rel->reltuples);
	return true;
}

#endif
