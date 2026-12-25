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

#define SIFT_TBL_PAR_SEGS_AT(dir_len) MAXALIGN(offsetof(SiftTblParallel, data) + (dir_len))

static inline const SiftDirSnapshot *sift_tbl_par_dir(const SiftTblParallel *par) {
	return (const SiftDirSnapshot *) par->data;
}

static inline const SiftTblScanSeg *sift_tbl_par_seg(const SiftTblParallel *par) {
	return (const SiftTblScanSeg *) ((const char *) par + SIFT_TBL_PAR_SEGS_AT(par->dir_len));
}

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

typedef struct CF1ScanIo {
	uint64 a, b, c;
	uint32 u0, u1, u2;
	int32 i0, i1;
	bool b0, b1;
	uint8 _pad[2];
	double f0;
	void *p0, *p1, *p2;
	SiftTblRowVer rv;
	uint64 mask[SIFT_OFFMASK_WORDS];
} CF1ScanIo;

typedef struct CF1IndexDelItem {
	uint64 key;
	int id;
	int freespace;
	bool knowndeletable;
	uint8 _pad[7];
} CF1IndexDelItem;

typedef struct F1FetchCtx {
	Relation rel;
	SiftTblRel *st;
	Snapshot snap;
	TupleTableSlot *slot;
	bool sync;
} F1FetchCtx;

typedef struct F1BuildCtx {
	Relation rel;
	SiftTblRel *st;
	const SiftTblRowVer *rv;
	TransactionId oldest;
	bool anyvisible, mvcc;
	Snapshot snap;
} F1BuildCtx;

extern bool scan_load_ordinal(SiftTblScan *s, uint32 ordinal);
extern bool scan_load_vblock(SiftTblScan *s, BlockNumber vblock, uint64 *gen);
extern bool scan_next_version(Relation rel, SiftTblScan *s, SiftTblRowVer *rv);
extern void scan_store(Relation rel, SiftTblScan *s, SiftTblRowVer *rv, TupleTableSlot *slot);
extern bool sift_f1_scan_fetch_version(Relation rel, SiftTblRel *st, ItemPointer tid, Snapshot snap, TupleTableSlot *slot, bool *all_dead);
extern bool sift_f1_scan_io_ext(void *ctx, int op, CF1ScanIo *io);

static inline SiftTblGroupScan *scan_gscan(SiftTblScan *s, Snapshot snapshot) {
	MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(s));
	SiftTblGroupScan *g = sift_tbl_gscan_begin(s->base.rs_rd, s->desc, s->st, s->dir, snapshot, PG_UINT32_MAX);
	MemoryContextSwitchTo(old);
	sift_tbl_gscan_want(g, s->want);
	return g;
}

#endif
