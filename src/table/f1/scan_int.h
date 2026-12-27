/*
 * table/f1/scan_int.h - shared types for Format 1 `sift_table` scans, backed by
 * `sift-table-f1::scan_engine`.
 */
#ifndef SIFT_SCAN_INT_H
#define SIFT_SCAN_INT_H

#include "table/f1/table.h"

typedef struct SiftTblScanSeg {
	uint64 gen;
	uint64 vbase;
	BlockNumber hdr;
	uint16 vcap;
	uint16 npages;
} SiftTblScanSeg;

StaticAssertDecl(SIFT_TBL_MAX_WBUF_PAGES <= PG_UINT16_MAX, "snapshot page counts fit");
StaticAssertDecl(SIFT_DIR_POLICY_MAX * sizeof(SiftTblScanSeg) + sizeof(SiftTblSeg) <= 32 * 1024,
				 "write buffer snapshot and current page map fit the scan window");

typedef struct SiftTblCursor {
	int index;
	uint32 first;
	bool forward;
	uint64 requests;
	uint64 comparisons;
	uint64 transitions;
	uint64 reversals;
} SiftTblCursor;

StaticAssertDecl(sizeof(SiftTblCursor) <= 128, "write buffer cursor fits");

typedef struct SiftTblParallel {
	ParallelTableScanDescData base;
	pg_atomic_uint64 next;
	uint64 nunits;
	uint64 nwbuf;
	int nsegs;
	Size dir_len;
	char data[FLEXIBLE_ARRAY_MEMBER];
} SiftTblParallel;

typedef struct F1ScanRsBox {
	MemoryContextCallback cb;
	void *rs;
} F1ScanRsBox;

typedef struct SiftTblScan {
	TableScanDescData base;
	const SiftTableFormatOps *ops;
	SiftTblRel *st;
	void *rs;
	F1ScanRsBox *rs_box;
	MemoryContext rowcxt;
	TupleDesc desc;
	bool snap_registered;
	int nseg;
	const SiftTblScanSeg *seg;
	SiftTblCursor cursor;
	SiftTblSeg map;
	uint32 ndpages;
	const SiftTblScanSeg *cur;
	BlockNumber curv;
	Page copy;
	uint32 nrows;
	const SiftTblRec *rec;
	const SiftDirSnapshot *dir;
	SiftTblGroupScan *g;
	Bitmapset *want;
	SiftTblParallel *par;
	/* analyze plan range cache */
	uint64 an_p, an_m, an_v;
	uint64 *an_ranges;
	int an_nranges;
	uint32 an_keep;
	uint64 an_mask[(SIFT_TBL_MAX_OFF + 63) / 64];
} SiftTblScan;

#endif
