/*
 * table/f2/col_delta/cddir_xlog.h - custom-RMGR WAL (SIFT_XLOG_CDDIR_APPEND = 0xA0) and GenericXLog fallback
 * for in-place / overflow append to SIFT_PT_COL_DELTA_DIR + atomic PartTail anchor update.
 */
#ifndef SIFT_TABLE_F2_COL_DELTA_CDDIR_XLOG_H
#define SIFT_TABLE_F2_COL_DELTA_CDDIR_XLOG_H

#include "postgres.h"

#include "access/xlogreader.h"
#include "lib/stringinfo.h"
#include "storage/buf.h"
#include "utils/rel.h"

#include "core/f2/col_delta_anchor.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"

#define SIFT_XL_CDDIR_NEW_PAGE	(UINT16_C(1) << 0)	/* buf 0 is newly initialized with SiftXlCddirNewHdr */
#define SIFT_XL_CDDIR_HAS_TAIL	(UINT16_C(1) << 1)	/* buf 1 is SIFT_PT_PART_TAIL updated atomically */
#define SIFT_XL_CDDIR_V2_COV	(UINT16_C(1) << 8)	/* CDDIR v2 coverage records follow entries (uint32 ncov + SiftCdCoverage[ncov]) */

typedef struct SiftXlCddirAppend
{
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	uint32		prev_total_delta_pages;
	uint16		nentries;
	uint16		flags;
} SiftXlCddirAppend;

StaticAssertDecl(sizeof(SiftXlCddirAppend) == 24, "SiftXlCddirAppend must be 24 bytes");

typedef struct SiftXlCddirNewHdr
{
	uint64		gen;
	uint32		part_id;
	BlockNumber next_dir_blk;
	uint64		prefix;
} SiftXlCddirNewHdr;

StaticAssertDecl(offsetof(SiftXlCddirNewHdr, prefix) == 16, "legacy directory WAL header must be 16 bytes");

#endif							/* SIFT_TABLE_F2_COL_DELTA_CDDIR_XLOG_H */
