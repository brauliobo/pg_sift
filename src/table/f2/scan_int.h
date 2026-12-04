/*
 * table/f2/scan_int.h - internal helpers shared between table/f2/scan.c and table/f2/sample.c.
 */
#ifndef SIFT_TBL_F2_SCAN_INT_H
#define SIFT_TBL_F2_SCAN_INT_H

#include "table/f2/tbl.h"

struct SiftPlanSnapshot;
typedef struct SiftTblF2Sample SiftTblF2Sample;

extern BlockNumber sift_tbl_f2_nvblocks_clamped(Relation rel);
extern const struct SiftPlanSnapshot *sift_tbl_f2_scan_page_view(TableScanDesc scan, MemoryContext *owner);
extern void sift_tbl_f2_scan_page_load(TableScanDesc scan, BlockNumber vblock, const OffsetNumber *offsets, int noffsets);
extern bool sift_tbl_f2_scan_page_emit(TableScanDesc scan, TupleTableSlot *slot);
/* The greatest offset of the rows of the page loaded last (InvalidOffsetNumber when none) */
extern OffsetNumber sift_tbl_f2_scan_page_max_off(TableScanDesc scan);
/* The rows of the page before offset off are passed over: true when the next one is at off */
extern bool sift_tbl_f2_scan_page_seek(TableScanDesc scan, OffsetNumber off);
extern SiftTblF2Sample **sift_tbl_f2_scan_sample_slot(TableScanDesc scan);

#endif
