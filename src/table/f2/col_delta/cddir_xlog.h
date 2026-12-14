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
#define SIFT_XL_CDDIR_DIRTY_T0	(UINT16_C(1) << 2)
#define SIFT_XL_CDDIR_DIRTY_T1	(UINT16_C(1) << 3)
#define SIFT_XL_CDDIR_DIRTY_SC	(UINT16_C(1) << 4)
#define SIFT_XL_CDDIR_LEAVES	(UINT16_C(1) << 5)
#define SIFT_XL_CDDIR_TID_ONLY	(UINT16_C(1) << 6)
#define SIFT_XL_CDDIR_PREFIX    (UINT16_C(1) << 7)
#define SIFT_XL_CDDIR_V2_COV	(UINT16_C(1) << 8)	/* CDDIR v2 coverage records follow entries (uint32 ncov + SiftCdCoverage[ncov]) */
#define SIFT_XL_CDDIR_KNOWN \
	(SIFT_XL_CDDIR_NEW_PAGE | SIFT_XL_CDDIR_HAS_TAIL | SIFT_XL_CDDIR_DIRTY_T0 | \
	 SIFT_XL_CDDIR_DIRTY_T1 | SIFT_XL_CDDIR_DIRTY_SC | SIFT_XL_CDDIR_LEAVES | SIFT_XL_CDDIR_TID_ONLY | SIFT_XL_CDDIR_PREFIX | SIFT_XL_CDDIR_V2_COV)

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

static inline uint16
sift_cddir_xlog_anchor_bits(const SiftColDeltaAnchor *a)
{
	uint16		f = 0;

	if ((a->flags & SIFT_CDLA_DIRTY_TIME0) != 0)
		f |= SIFT_XL_CDDIR_DIRTY_T0;
	if ((a->flags & SIFT_CDLA_DIRTY_TIME1) != 0)
		f |= SIFT_XL_CDDIR_DIRTY_T1;
	if ((a->flags & SIFT_CDLA_DIRTY_SCOPE) != 0)
		f |= SIFT_XL_CDDIR_DIRTY_SC;
	if ((a->flags & SIFT_CDLA_TID_ONLY) == 0)
		f |= SIFT_XL_CDDIR_LEAVES;
	else
		f |= SIFT_XL_CDDIR_TID_ONLY;
	return f;
}

extern void sift_cddir_xlog_append(Relation rel, Buffer dbuf, Buffer tbuf, const SiftXlCddirAppend *rec,
								   const SiftXlCddirNewHdr *newhdr, const SiftColDeltaDirEntry *ents,
								   const SiftCdCoverage *cov, uint32 ncov);

extern void sift_cddir_xlog_append_redo(XLogReaderState *r);
extern void sift_cddir_xlog_append_desc(StringInfo buf, XLogReaderState *r);

struct SiftPartitionEntry;
struct SiftPlanSnapshot;
struct SiftPartTailView;
extern const char *sift_col_delta_safe_cddir_open(Relation rel, const struct SiftPartitionEntry *entry,
												  SiftColDeltaAnchor *anchor_out, SiftColDeltaDirEntry **entries,
												  BlockNumber **dir_blks, int *ndir, bool *has_out);
extern const struct SiftPartTailView *sift_col_delta_view_tail(const struct SiftPlanSnapshot *view, const struct SiftPartitionEntry *entry);
extern bool sift_col_delta_load_chain_view(Relation rel, const struct SiftPartitionEntry *entry, const struct SiftPartTailView *tv,
										   const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, uint64 snap_manifest_ver, SiftColDeltaChain *chain, const char **why_out, bool *recycled_out);

#endif							/* SIFT_TABLE_F2_COL_DELTA_CDDIR_XLOG_H */
