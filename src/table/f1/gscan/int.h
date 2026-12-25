/*
 * gscan_int.h - shared types for Format 1 group scans (`gscan_reader_pg.c`),
 * backed by `sift-table-f1::promote_gscan_engine`.
 */
#ifndef SIFT_TABLE_GSCAN_INT_H
#define SIFT_TABLE_GSCAN_INT_H

#include "postgres.h"

#include "utils/datum.h"

#include "col/f1/seg/seg.h"
#include "table/f1/table.h"
#include "table/f1/seg_int.h"
#include "core/cmp.h"
#include "core/memtrack.h"

#define WIN_MIN_ROWS 256
#define WIN_SHARE 2
#define WIN_ROW_BYTES 24
#define SB_KEYS (((uint64) SIFT_SB_PAGES) << 16)

typedef struct GroupSrc {
	SiftColSource *src;
	const SiftColSchema *schema;
	int *leaf;
	int exc;
} GroupSrc;

typedef struct UnitTids {
	int src;
	uint32 ordinal;
	uint32 n;
	ItemPointerData *tid;
	uint32 *ord;
	SiftColUnitIndex *ix;
	uint64 *live;
	uint32 *xmin;
	uint32 *cmin;
} UnitTids;

typedef struct VisArg {
	Relation rel;
	SiftTblScanState ss;
} VisArg;

struct SiftTblGroupScan {
	Relation rel;
	SiftTblRel *st;
	TupleDesc desc;
	MemoryContext cxt, rowcxt, unitcxt, wincxt;
	MemoryContextCallback nav_cb;
	void *nav;
	int nsrc, cur;
	GroupSrc *s;
	Datum *values;
	bool *isnull;
	SiftColVec *vec;
	bool *vwin;
	uint32 win_rows, win_lo, win_n, win_token;
	Snapshot snapshot;
	SiftTblVers *vers;
	SiftColSegment *useg;
	uint32 uu;
	SiftColVerSum usum;
	uint32 *xm, *cm;
	bool hidden, plain;
	SiftColUnit unit;
	SiftColSel sel;
	ItemPointerData *tids;
	uint32 *ord;
	uint32 n;
	uint32 cache_sb;
	UnitTids *cu;
	int ncu, rd_unit, refs;
	uint64 serial, rd_serial;
	bool ended, point, cached;
	Bitmapset *want;
	uint32 token;
};

extern void gscan_park(SiftTblGroupScan *g);
extern HeapTuple row_tuple(SiftTblGroupScan *g, uint32 i, ItemPointer tid);

#endif
