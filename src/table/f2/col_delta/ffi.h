#ifndef SIFT_TABLE_F2_COL_DELTA_FFI_H
#define SIFT_TABLE_F2_COL_DELTA_FFI_H

#include "postgres.h"
#include "core/f2/col_delta/col_delta.h"
#include "core/store/ops.h"
#include "table/f2/access.h"
#include "access/xlogreader.h"
#include "lib/stringinfo.h"
#include "utils/rel.h"
#include "storage/bufpage.h"
#include "core/bounds.h"
#include "storage/buf.h"
#include "core/f2/meta.h"

/* The ops of a reader that is not a table scan: the visibility of a record is its own to say */
extern void sift_col_delta_ops_make(SiftColDeltaOps *ops, void *ctx, bool (*visible) (void *ctx, TransactionId xmin, CommandId cid));

/* The overlay of one part of the entry for the snapshot of vis; NULL when the entry has no chain or the snapshot sees no patch of the part */
extern uint64 sift_col_delta_part_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftPartDesc *part, SiftTblVis *vis, uint64 manifest_ver, uint64 inputs);
extern SiftColDeltaPartMap *sift_col_delta_load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const struct SiftPartTailView *tv, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver);

/*
 * What a scan or a point fetch keeps of the column deltas: the map of the part it reads now, for its snapshot. attach lays the patches of a granule the scan loaded over the cells
 * the granule decodes (a part of a partition without a chain costs one branch, a clean granule one bit test). Everything is allocated in cx, which the scan deletes with itself.
 */
typedef struct SiftColDeltaScan SiftColDeltaScan;
extern const struct SiftPlanSnapshot *sift_col_delta_scan_set_view(SiftColDeltaScan *ds, const struct SiftPlanSnapshot *view);

extern void sift_col_delta_check(Relation rel, const SiftPartitionEntry *entry);

extern bool sift_col_delta_read_captured_chain(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
												 uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain);

extern SiftColDeltaPartMap *sift_col_delta_load_map_pruned(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
														const SiftColDeltaPrune *prune, uint32 ngranules, SiftTblVis *vis, uint64 manifest_ver, bool *settled);

extern void sift_col_delta_append_redo(XLogReaderState *r);
extern void sift_col_delta_append_desc(StringInfo buf, XLogReaderState *r);

typedef struct SiftCdCoverage
{
	uint64		part_gen;
	uint32		word_no;
	uint16		page_ordinal;
	uint16		flags;
	uint64		granules;
} SiftCdCoverage;

StaticAssertDecl(sizeof(SiftCdCoverage) == 24, "SiftCdCoverage must be 24 bytes");

typedef struct SiftCdCovHdr
{
	uint32		magic;
	uint32		ncov;
	uint32		cov_crc;
	uint32		flags;
} SiftCdCovHdr;

StaticAssertDecl(sizeof(SiftCdCovHdr) == 16, "SiftCdCovHdr must be 16 bytes");

typedef struct SiftParCdViewHdr
{
	uint32		magic;
	uint32		nentries;
	uint32		ncov;
	uint32		flags;
} SiftParCdViewHdr;

StaticAssertDecl(sizeof(SiftParCdViewHdr) == 16, "SiftParCdViewHdr must be 16 bytes");

struct SiftColDeltaDirEntry;
struct SiftPartTailView;

extern uint32 sift_par_cdview_append(StringInfo shared, const struct SiftPartTailView *tv);

extern const char *sift_cddir_chain_entries_cov(const SiftColDeltaAnchor *anchor,
												const SiftColDeltaPageReader *reader,
												struct SiftColDeltaDirEntry **entries,
												SiftCdCoverage **cov_out, uint32 *ncov_out,
												bool *cov_complete_out,
												BlockNumber **dir_blks, int *ndir);

#ifdef SIFT_TESTING
extern uint64 sift_test_cddir_v2_neg_hits;
extern uint64 sift_test_cddir_dsm_hits;
#endif

#define SIFT_CDDIR_CHAIN_MASK           UINT16_C(1)
#define SIFT_CDDIR_MAX_ENTRIES			250

typedef struct SiftColDeltaDirHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;			/* SIFT_CDDIR_CHAIN_MASK */
	uint32		crc32c;			/* at SIFT_PAGE_CRC_OFF */
	uint32		part_id;
	uint32		nentries;		/* 1..SIFT_CDDIR_MAX_ENTRIES */
	uint32		total_delta_pages;	/* the data pages of the chain up to and with this directory page's entries */
	BlockNumber next_dir_blk;	/* the next older directory page, or InvalidBlockNumber */
	uint32		chain_mask;		/* InvalidBlockNumber in legacy headers */
	FullTransactionId min_xid;	/* the writers of the entries' pages */
	FullTransactionId max_xid;
} SiftColDeltaDirHdr;

StaticAssertDecl(sizeof(SiftColDeltaDirHdr) == 48, "SiftColDeltaDirHdr must be 48 bytes");
StaticAssertDecl(offsetof(SiftColDeltaDirHdr, crc32c) == SIFT_PAGE_CRC_OFF, "SiftColDeltaDirHdr.crc32c must sit at SIFT_PAGE_CRC_OFF");
StaticAssertDecl(offsetof(SiftColDeltaDirHdr, min_xid) == 32, "SiftColDeltaDirHdr.min_xid must sit at byte 32");

typedef struct SiftColDeltaDirEntry
{
	BlockNumber blkno;			/* the SIFT_PT_COL_DELTA page */
	uint16		nrecs;
	uint16		flags;			/* SIFT_CDD_FLAG_* */
	uint64		part_gen;		/* the part every record of the page is for, 0 for several */
	uint32		granule_lo;		/* the granules the records name */
	uint32		granule_hi;
	uint64		attnum_bloom;	/* sift_cd_att_bit of every attribute a record patches */
} SiftColDeltaDirEntry;

StaticAssertDecl(sizeof(SiftColDeltaDirEntry) == 32, "SiftColDeltaDirEntry must be 32 bytes");
StaticAssertDecl(offsetof(SiftColDeltaDirEntry, part_gen) == 8, "SiftColDeltaDirEntry.part_gen must sit at byte 8");
StaticAssertDecl(offsetof(SiftColDeltaDirEntry, attnum_bloom) == 24, "SiftColDeltaDirEntry.attnum_bloom must sit at byte 24");
StaticAssertDecl(sizeof(SiftColDeltaDirHdr) + SIFT_CDDIR_MAX_ENTRIES * sizeof(SiftColDeltaDirEntry) <= SIFT_PAGE_PAYLOAD, "a full directory page must fit a page");

static inline const SiftColDeltaDirHdr *
sift_cddir_page_hdr(const char *page)
{
	return (const SiftColDeltaDirHdr *) SiftPageGetData(page);
}

static inline uint32
sift_cddir_prefix(const SiftColDeltaDirHdr *h)
{
	return (h->flags & SIFT_CDDIR_CHAIN_MASK) != 0 ? h->chain_mask : PG_UINT32_MAX;
}

static inline void
sift_cddir_set_prefix(Page page, uint32 prefix)
{
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);

	h->flags |= SIFT_CDDIR_CHAIN_MASK;
	h->chain_mask = prefix;
}

extern void sift_cddir_page_widen_last(Page page, const SiftColDeltaBatch *b);
extern void sift_cddir_page_init(Page page, uint64 gen, uint32 part_id, BlockNumber next_dir_blk, uint32 pages_before);
extern void sift_cddir_page_append_batch(Page page, const SiftColDeltaDirEntry *ents, int n, uint32 expect_prev_total, FullTransactionId min_xid, FullTransactionId max_xid);
extern const char *sift_cddir_page_check(const char *page);
extern const char *sift_cddir_page_span(const char *page, int npages, bool newest, int *lo, int *hi);

extern const char *sift_cddir_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, SiftColDeltaChain *out);

/* Every directory entry of the chain, oldest first, with the directory blocks read */
extern const char *sift_cddir_chain_entries(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir);

/* The directory of the flat chain of n pages, the newest at head: its entries, oldest first */

/* The pages of a chain read through the buffers (f2_col_delta_io.c); snap_manifest_ver is the scan's, 0 for a writer or a vacuum */
typedef struct SiftColDeltaDiskReader
{
	Relation	rel;
	uint32		part_id;
	uint64		snap_manifest_ver;
	uint32	   *head_mask;
} SiftColDeltaDiskReader;

extern uint32 sift_col_delta_head_mask(SiftColDeltaDiskReader *d, const SiftPartTailView *tv);
extern SiftColDeltaPageReader sift_col_delta_disk_reader(SiftColDeltaDiskReader *d);

/* The directory pages on disk (generic WAL, the partition lock held) */

extern BlockNumber sift_col_delta_data_head(SiftColDeltaDiskReader *disk, const SiftPartTailView *tv);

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

#endif	/* SIFT_TABLE_F2_COL_DELTA_FFI_H */
