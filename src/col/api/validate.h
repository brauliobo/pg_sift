#ifndef SIFT_COL_VALIDATE_H
#define SIFT_COL_VALIDATE_H

#include "access/tableam.h"
#include "catalog/index.h"

typedef struct SiftF2BuildSnapshot SiftF2BuildSnapshot;

extern TableScanDesc sift_f2_concurrent_build_scan(Relation heap, Relation index, TableScanDesc scan);
extern uint64 sift_f2_validate_concurrent(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot,
										ValidateIndexState *state, SiftF2BuildSnapshot *build);

#endif
