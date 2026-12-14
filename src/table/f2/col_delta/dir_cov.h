/*
 * table/f2/col_delta/dir_cov.h - CDDIR v2 sparse granule coverage (SiftCdCoverage) and DSM sharing across parallel workers.
 */
#ifndef SIFT_TBL_F2_COL_DELTA_DIR_COV_H
#define SIFT_TBL_F2_COL_DELTA_DIR_COV_H

#include "postgres.h"
#include "lib/stringinfo.h"
#include "storage/bufpage.h"

#include "core/f2/col_delta/col_delta.h"

#define SIFT_CDDIR_VER_V2			2
#define SIFT_CDDIR_HAS_COV			(UINT16_C(1) << 1)
#define SIFT_CDCOV_MAGIC			0x43444332U		/* "CDC2" */
#define SIFT_CDCOV_PAGE_CAP			256
#define SIFT_PAR_CDVIEW_MAGIC		0x43445632U		/* "CDV2" */
#define SIFT_PAR_CDVIEW_COV_COMPLETE (UINT32_C(1) << 0)
#define SIFT_PAR_VIEW_MAGIC			UINT64CONST(0x5349465450563200)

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

extern bool sift_cddir_page_is_v2(const char *page);
extern const SiftCdCovHdr *sift_cddir_cov_page_hdr(const char *page);
extern const SiftCdCoverage *sift_cddir_cov_page_items(const char *page);
extern const char *sift_cddir_cov_page_check(const char *page);

extern uint32 sift_cddir_cov_sort_merge(SiftCdCoverage *cov, uint32 n);
extern uint32 sift_cddir_cov_extract_records(const uint8 *bytes, uint32 nbytes, uint16 page_ordinal,
											 SiftCdCoverage *out, uint32 cap);
extern uint32 sift_cddir_cov_extract_page(const char *page, uint16 page_ordinal,
										  SiftCdCoverage *out, uint32 cap);

extern void sift_cddir_cov_page_init(Page page, uint64 gen, uint32 part_id,
									 BlockNumber next_dir_blk, uint32 pages_before);
extern bool sift_cddir_cov_page_room(const char *page, int add_entries, uint32 add_cov);
extern void sift_cddir_cov_page_append(Page page, const struct SiftColDeltaDirEntry *ents, int n,
									   const SiftCdCoverage *cov, uint32 ncov,
									   uint32 expect_prev_total,
									   FullTransactionId min_xid, FullTransactionId max_xid);
extern bool sift_cddir_cov_can_widen_last(const char *page, const SiftColDeltaBatch *b);
extern void sift_cddir_cov_page_widen_last(Page page, const SiftColDeltaBatch *b);

extern const SiftCdCoverage *sift_cddir_cov_for_gen(const SiftCdCoverage *cov, uint32 ncov,
													uint64 part_gen, uint32 *count_out);
extern bool sift_cddir_cov_granule_dirty(const SiftCdCoverage *cov, uint32 ncov,
										 uint64 part_gen, uint32 granule_id);
extern int sift_cddir_cov_mark_pages(const SiftCdCoverage *cov, uint32 ncov,
									 uint64 part_gen, bool by_granule,
									 uint32 granule_lo, uint32 granule_hi,
									 uint8 *page_wanted, int npages);

extern uint32 sift_par_cdview_append(StringInfo shared, const struct SiftPartTailView *tv);
extern void sift_par_cdview_attach(const void *base, uint32 off, struct SiftPartTailView *tv);

extern SiftCdCoverage *sift_cddir_cov_batches_extract(Relation rel, const BlockNumber *blks,
													  const SiftColDeltaBatch *parts, int n,
													  uint32 first_ord, uint32 *ncov_out);
extern const char *sift_cddir_cov_promote_entries(BlockNumber head, int n,
												  const SiftColDeltaPageReader *reader,
												  struct SiftColDeltaDirEntry *entries,
												  SiftCdCoverage **cov_out, uint32 *ncov_out,
												  FullTransactionId *min_xid, FullTransactionId *max_xid);
extern void sift_cddir_cov_format_page_gen(Relation rel, BlockNumber blk, uint64 gen, uint32 part_id,
										   BlockNumber next, uint32 pages_before, uint32 prefix,
										   const struct SiftColDeltaDirEntry *first, int nfirst,
										   const SiftCdCoverage *cov, uint32 ncov,
										   FullTransactionId min_xid, FullTransactionId max_xid);
extern int sift_cddir_cov_chunk_take(Relation rel, const BlockNumber *blks,
									 const SiftColDeltaBatch *parts, int n, uint32 first_ord,
									 SiftCdCoverage **cov_out, uint32 *ncov_out);
extern const char *sift_cddir_chain_entries_cov(const SiftColDeltaAnchor *anchor,
												const SiftColDeltaPageReader *reader,
												struct SiftColDeltaDirEntry **entries,
												SiftCdCoverage **cov_out, uint32 *ncov_out,
												bool *cov_complete_out,
												BlockNumber **dir_blks, int *ndir);
extern const char *sift_cddir_read_entries_cov(const struct SiftColDeltaDirEntry *ent, int n,
											   const SiftCdCoverage *cov, uint32 ncov,
											   const SiftColDeltaPageReader *reader,
											   const SiftColDeltaPrune *prune,
											   SiftColDeltaChain *out);

#ifdef SIFT_TESTING
extern uint64 sift_test_cddir_v2_neg_hits;
extern uint64 sift_test_cddir_dsm_hits;
#endif

#endif							/* SIFT_TBL_F2_COL_DELTA_DIR_COV_H */
