#ifndef SIFT_COL_VALIDATE_H
#define SIFT_COL_VALIDATE_H

#include "access/tableam.h"
#include "catalog/index.h"

extern TableScanDesc sift_f2_concurrent_build_scan(Relation heap, Relation index, TableScanDesc scan);
#ifdef SIFT_TESTING
extern uint64 sift_f2_validation_heap_blocks(Relation heap);
#endif
extern uint64 sift_f2_validate_concurrent(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot,
										ValidateIndexState *state, char *build, Size build_bytes);

#endif
