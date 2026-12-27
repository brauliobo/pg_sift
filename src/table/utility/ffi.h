#ifndef SIFT_TABLE_UTILITY_FFI_H
#define SIFT_TABLE_UTILITY_FFI_H

#include "access/tableam.h"

extern void sift_tbl_track_reindex_build(Oid oid, bool concurrent);
extern bool sift_tbl_defer_derived_build(Oid oid);

extern void sift_concurrent_validation_remember(Relation heap, Relation index, TableScanDesc scan);
extern bool sift_concurrent_validation_start(Relation heap, Relation index);
extern void sift_concurrent_validation_arm(Relation heap);

#endif
