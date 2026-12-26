#ifndef SIFT_TABLE_F2_SCAN_WINDOW_H
#define SIFT_TABLE_F2_SCAN_WINDOW_H

#include "col/f2/cache.h"
#include "core/f2/manifest/source.h"
#include "table/f2/scan_int.h"

typedef struct ScanPartRef
{
	SiftPartitionEntry entry;
	SiftPartDesc desc;
	SiftPartTailView tail;
	uint64		manifest_ver;
	Size		cd_off;
} ScanPartRef;

typedef struct ScanUnit
{
	uint32		part_idx, first, n;
} ScanUnit;

#define SIFT_TBL_PAR_MAX_UNITS 32

typedef struct ScanWindow
{
	ScanPartRef parts[16];
	ScanUnit	units[SIFT_TBL_PAR_MAX_UNITS];
	int64		prefix[SIFT_TBL_PAR_MAX_UNITS + 1];
	int			nparts, n;
} ScanWindow;

typedef struct ScanRoot
{
	BlockNumber block;
	uint16		level;
	uint64		version;
} ScanRoot;

typedef struct UnitCursor
{
	BlockNumber children[SIFT_PARTDIR_MAX_LEVEL][SIFT_PARTDIR_INT_CAP];
	uint16		next[SIFT_PARTDIR_MAX_LEVEL + 1], count[SIFT_PARTDIR_MAX_LEVEL + 1];
	SiftPartitionEntry entries[SIFT_PARTDIR_LEAF_CAP];
	SiftPartTailView tail;
	SiftSourceCursor source;
	SiftSourcePage page;
	uint32		index;
	uint64		frozen;
	int			span;
	uint32		granule;
	bool		open, started, done;
} UnitCursor;

typedef struct SiftTblF2Parallel
{
	ParallelTableScanDescData base;
#if PG_VERSION_NUM < 180000
	/* ParallelTableScanDescData is 16 bytes on PG 17 vs 24 on PG 18+; pad so lock/tail match CSiftTblF2Parallel. */
	uint64		_pg17_base_pad;
#endif
	LWLock		lock;
	ScanRoot	root;
	SiftScanWork work;
	UnitCursor	cursor;
	PGAlignedBlock image;
	bool		has_image;
	ScanWindow	window;
	int			next;
	uint32		taken;
	uint64		nfrozen;
	ScanPartRef frozen[FLEXIBLE_ARRAY_MEMBER];
} SiftTblF2Parallel;

StaticAssertDecl(offsetof(SiftTblF2Parallel, lock) == 24, "parallel scan lock offset must match Rust");

StaticAssertDecl(sizeof(SiftTblF2Parallel) <= 256 * 1024, "parallel scan scheduling exceeds 256 KiB");
StaticAssertDecl(sizeof(UnitCursor) + sizeof(ScanWindow) + 2 * BLCKSZ <= 64 * 1024, "scan scheduling exceeds 64 KiB");

extern bool sift_scan_freeze_required(Relation rel, SiftF2Store *store);
extern void sift_scan_freeze_parts(SiftTblF2Parallel *par, const SiftPlanSnapshot *view, Size end);
extern bool sift_scan_next_partition(Relation rel, ScanRoot root, UnitCursor *c, SiftScanWork *work);
extern ScanRoot sift_tbl_f2_read_root(Relation rel);

#endif
