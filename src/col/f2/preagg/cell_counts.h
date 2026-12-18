/*
 * col/f2/preagg/cell_counts.h - Format 2.4 optional per-cube per-granule exact cell counts
 * (SEC_PREAGG_CELL_COUNTS, capability bit 52 SIFT_F24_PREAGG_CELL_COUNTS).
 *
 * Stored as an uncompressed, header-inlinable metadata section alongside SEC_PREAGG so
 * readers can price and reject over-budget cubes before touching or decompressing payload pages.
 */
#ifndef SIFT_PREAGG_CELL_COUNTS_H
#define SIFT_PREAGG_CELL_COUNTS_H

#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "core/sift.h"

#define SIFT_PAG_CELL_COUNTS_MAGIC		UINT32_C(0x43434150)	/* "PACC" */
#define SIFT_PAG_CELL_COUNTS_VERSION	1

typedef struct SiftPreaggCellCountsHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint32		ngranules;
	uint32		flags;
} SiftPreaggCellCountsHdr;

StaticAssertDecl(sizeof(SiftPreaggCellCountsHdr) == 16,
				 "SiftPreaggCellCountsHdr must be 16 bytes");

typedef struct SiftPreaggGranCount
{
	uint32		ncells;				/* exact total cells in (cube, granule) */
	uint16		min_block_cells;	/* minimum cells in any SoA block (saturated at UINT16_MAX) */
	uint16		prunable_dim_mask;	/* bit d: SoA block zone maps differ across blocks on dim d */
} SiftPreaggGranCount;

StaticAssertDecl(sizeof(SiftPreaggGranCount) == 8,
				 "SiftPreaggGranCount must be 8 bytes");

typedef struct SiftPreaggCellCounts
{
	SiftPreaggCellCountsHdr hdr;
	SiftPreaggGranCount entries[FLEXIBLE_ARRAY_MEMBER];
} SiftPreaggCellCounts;

/* Centralized Format 2.4 bit-52 write gate. */
static inline bool
f24_cell_counts_write_allowed(void)
{
	return sift_f24_ext_write_allowed();
}

static inline bool
sift_preagg_cell_counts_get(const SiftPreaggCellCounts *cc, int cube, uint32 g,
							SiftPreaggGranCount *out)
{
	if (cc == NULL || cube < 0 || (uint32) cube >= cc->hdr.ncubes || g >= cc->hdr.ngranules)
		return false;
	*out = cc->entries[(uint64) cube * cc->hdr.ngranules + g];
	return true;
}

extern void *sift_preagg_cell_counts_serialize(const void *pag_sec, uint64 pag_len, uint64 *len_out);
/* exact cells of the granule whose directory entries are span[0..1] */
extern bool sift_preagg_gran_cell_count(const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
										const uint8 *raw, uint64 pag_len, const uint32 *span,
										SiftPreaggGranCount *out);
extern void sift_preagg_cell_counts_build_sec(uint16 hdr_ver, SiftSecInput *secs, int *nsec);
extern SiftPreaggCellCounts *sift_preagg_cell_counts_read(Relation rel, const SiftPart *part);
extern bool sift_preagg_cell_counts_validate(const void *data, uint64 len,
											 const void *pag_sec, uint64 pag_len);

#endif							/* SIFT_PREAGG_CELL_COUNTS_H */
