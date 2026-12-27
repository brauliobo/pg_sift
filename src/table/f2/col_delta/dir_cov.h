/*
 * table/f2/col_delta/dir_cov.h - CDDIR v2 sparse granule coverage (SiftCdCoverage) and DSM sharing across parallel workers.
 */
#ifndef SIFT_TBL_F2_COL_DELTA_DIR_COV_H
#define SIFT_TBL_F2_COL_DELTA_DIR_COV_H

#include "postgres.h"
#include "lib/stringinfo.h"
#include "storage/bufpage.h"

#include "core/f2/col_delta/col_delta.h"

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

#endif							/* SIFT_TBL_F2_COL_DELTA_DIR_COV_H */
