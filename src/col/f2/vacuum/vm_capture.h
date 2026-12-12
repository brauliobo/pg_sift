#ifndef SIFT_COL_F2_VAC_VM_CAPTURE_H
#define SIFT_COL_F2_VAC_VM_CAPTURE_H

#include "col/f2/vacuum/vm.h"

/*
 * Core holds a heap ShareUpdateExclusiveLock from before the build snapshot to
 * the end of validation. Only VACUUM and COPY FREEZE into a new relfilenode set
 * this flag, so the map can only lose it in that window: a page certified at
 * validation was certified before the build snapshot, and its live tuples are
 * visible to it. PostgreSQL 19 also sets all-visible during pruning on access,
 * never all-frozen.
 */
#if PG_VERSION_NUM >= 190000
#define SIFT_VALIDATION_VM_FLAG VISIBILITYMAP_ALL_FROZEN
#else
#define SIFT_VALIDATION_VM_FLAG VISIBILITYMAP_ALL_VISIBLE
#endif

extern BlockNumber sift_vm_dirty_capture(SiftVmDirtySet *ds, Relation heap, uint8 vm_flag, BlockNumber limit);

#endif
