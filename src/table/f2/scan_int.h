/*
 * table/f2/scan_int.h - internal helpers shared between table/f2/scan.c and table/f2/sample.c.
 */
#ifndef SIFT_TBL_F2_SCAN_INT_H
#define SIFT_TBL_F2_SCAN_INT_H

#include "table/f2/tbl.h"

typedef struct SiftScanWork
{
	uint64		windows, claims, skipped, reads, rewinds, rescans;
	uint32		parts, units;
	uint64		directory_pages, source_pages;
	Size		peak;
} SiftScanWork;

typedef struct SiftTblF2Page SiftTblF2Page;

#endif
