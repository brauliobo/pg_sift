/*
 * col/f2/preagg/cost_synopsis.h - Format 2.4 optional compact per-index planner
 * family cost synopsis stored on Block 0 (SIFT_F24_PLANNER_COST_SYNOPSIS, bit 53).
 *
 * Strictly cost-only: never used for candidate exclusion, correctness proofs,
 * or skipping MVCC/visibility checks. Any invalid, stale, or absent synopsis
 * falls back cleanly to ledger/part-header sampling.
 */
#ifndef SIFT_PREAGG_COST_SYNOPSIS_H
#define SIFT_PREAGG_COST_SYNOPSIS_H

#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/family_meta.h"
#include "col/f2/preagg/v2.h"
#include "core/f2/meta.h"
#include "core/sift.h"

#define SIFT_PREAGG_SYNOPSIS_MAGIC		UINT32_C(0x50435359)	/* "PCSY" */
#define SIFT_PREAGG_SYNOPSIS_VERSION_1	1
#define SIFT_PREAGG_SYNOPSIS_VERSION_2	2
#define SIFT_PREAGG_SYNOPSIS_VERSION	3

#define SIFT_PSYN_HAS_CUBE_STATS		(UINT32_C(1) << 0)
#define SIFT_PSYN_HAS_FAMILY_META		(UINT32_C(1) << 1)
#define SIFT_PSYN_IS_GLOBAL				(UINT32_C(1) << 2)

typedef struct SiftPreaggCostSynopsisHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint32		flags;					/* SIFT_PSYN_* */
	uint32		crc32c;					/* CRC32C from derived_link_gen through end of cube[ncubes] */
	uint64		derived_link_gen;		/* must match meta->derived_link_gen */
	BlockNumber derived_link_blk;		/* must match meta->derived_link_blk */
	uint32		nderived_links;			/* must match meta->nderived_links */
	SiftDerivedLinkHeader link_hdr;		/* 48 bytes: ledger header snapshot at derived_link_gen */
	uint64		sample_part_bytes;		/* sample derived part byte size */
	uint64		fm_total_stream_bytes;	/* total family-meta wire bytes across cubes */
	uint8		fm_grain;				/* SiftPreaggGranularity */
	uint8		pad0;
	uint16		fm_ncond_preds;			/* sparse conditional predicates count */
	uint32		fm_flags;				/* SiftPreaggFamilyMetaHdr.flags */
} SiftPreaggCostSynopsisHdr;

StaticAssertDecl(sizeof(SiftPreaggCostSynopsisHdr) == 104, "SiftPreaggCostSynopsisHdr must be 104 bytes");
StaticAssertDecl(offsetof(SiftPreaggCostSynopsisHdr, derived_link_gen) == 16, "synopsis CRC starts at derived_link_gen");

typedef struct SiftPreaggCostSynopsisCube
{
	uint64		cube_bytes;				/* sampled cube bytes */
	uint64		cube_cells;				/* sampled cube cells */
	uint64		fm_cell_count;			/* accumulated/scaled family-meta cell count */
	uint64		fm_stream_bytes;		/* accumulated/scaled family-meta stream bytes */
	uint32		fm_block_count;			/* accumulated/scaled family-meta block count */
	uint8		fm_ndims;				/* cube dimension count */
	uint8		fm_nmeasures;			/* cube measure count */
	uint16		fm_ncond_streams;		/* sparse conditional streams on this cube */
	uint32		soa_blocks;				/* decode blocks of the sampled granules, 0: unknown */
	uint32		lead_keys;				/* distinct leading-dimension keys per sampled block, summed */
	uint64		fm_elem_count;			/* accumulated/scaled family-meta element count */
	uint64		fm_member_row_count;	/* accumulated/scaled family-meta member row count */
} SiftPreaggCostSynopsisCube;

#define SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE	offsetof(SiftPreaggCostSynopsisCube, soa_blocks)
#define SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE	offsetof(SiftPreaggCostSynopsisCube, fm_elem_count)
StaticAssertDecl(SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE == 40, "SiftPreaggCostSynopsisCube version 1 prefix must be 40 bytes");
StaticAssertDecl(SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE == 48, "SiftPreaggCostSynopsisCube version 2 prefix must be 48 bytes");
StaticAssertDecl(sizeof(SiftPreaggCostSynopsisCube) == 64, "SiftPreaggCostSynopsisCube must be 64 bytes");

typedef struct SiftPreaggSoaSample
{
	double		cells;					/* estimated cells of the cube in the part */
	uint32		blocks;					/* decode blocks of the sampled granules, 0: unknown */
	uint32		lead_keys;				/* distinct leading-dimension keys per sampled block, summed */
} SiftPreaggSoaSample;

typedef struct SiftPreaggCostSynopsis
{
	SiftPreaggCostSynopsisHdr hdr;
	SiftPreaggCostSynopsisCube cube[SIFT_PREAGG_MAX_CUBES];
} SiftPreaggCostSynopsis;

StaticAssertDecl(sizeof(SiftColMetaPageData) + sizeof(SiftOwnerRoot) + sizeof(SiftMetaInlineHeader) +
				 SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry) +
				 sizeof(SiftPreaggCostSynopsisHdr) +
				 SIFT_PREAGG_MAX_CUBES * sizeof(SiftPreaggCostSynopsisCube) <= SIFT_PAGE_PAYLOAD,
				 "planner cost synopsis must fit on block 0");

static inline Size
sift_preagg_cost_synopsis_bytes(uint16 ncubes)
{
	return sizeof(SiftPreaggCostSynopsisHdr) + (Size) ncubes * sizeof(SiftPreaggCostSynopsisCube);
}

static inline bool
sift_f24_cost_synopsis_write_allowed(void)
{
	return sift_f24_ext_write_allowed();
}

static inline bool
sift_preagg_cost_synopsis_may_carry(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous)
{
	if (previous == NULL || ledger->n <= 64 || previous->header.total_derived_bytes == 0 ||
		previous->header.base_relnumber != ledger->header.base_relnumber ||
		previous->header.spec_hash != ledger->header.spec_hash)
		return false;
	const uint64 prev_b = previous->header.total_derived_bytes;
	const uint64 cur_b = ledger->header.total_derived_bytes;
	const uint64 diff_b = cur_b >= prev_b ? cur_b - prev_b : prev_b - cur_b;

	return diff_b * 10 <= prev_b;
}

extern const SiftPreaggPart *sift_preagg_summary_open(Relation rel, const SiftPart *part);
extern SiftPreaggSoaSample sift_preagg_sample_soa_cube(Relation index, const SiftPreaggPart *pp, int k, double fallback);
extern bool sift_preagg_cost_synopsis_build(Relation index, const SiftDerivedLedger *ledger,
											BlockNumber root_blk, uint64 root_gen, uint64 dir_flags,
											SiftPreaggCostSynopsis *out);
extern void sift_preagg_cost_synopsis_apply(Page page, const SiftPreaggCostSynopsis *syn, bool has_syn);
extern bool sift_preagg_cost_synopsis_decode(const SiftColMetaPageData *meta, const void *tail, Size tail_len,
											 SiftPreaggCostSynopsis *out);
extern SiftColMetaPageData sift_preagg_cost_synopsis_read_meta(Relation index, SiftPreaggCostSynopsis *syn_out,
															   bool *has_syn_out);
extern void sift_preagg_cost_synopsis_to_family_meta(const SiftPreaggCostSynopsis *syn, SiftPreaggFamilyMeta *out);

#endif							/* SIFT_PREAGG_COST_SYNOPSIS_H */
