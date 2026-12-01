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
extern void sift_tbl_f2_scan_page_offsets(TableScanDesc scan, const OffsetNumber **off, uint16 *n, uint16 **pos);
extern SiftTblF2Sample **sift_tbl_f2_scan_sample_slot(TableScanDesc scan);
extern void sift_tbl_f2_sample_reset(SiftTblF2Sample *sample);

#endif
