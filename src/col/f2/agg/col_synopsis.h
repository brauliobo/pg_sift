/*
 * col/f2/agg/col_synopsis.h - Format 2.5 optional Block 0 planner cardinality
 * synopsis for sift_col / sift_table (SIFT_F25_COL_SYNOPSIS, bit 60).
 *
 * Strictly cost-only: never used for candidate exclusion, correctness proofs,
 * or skipping MVCC/visibility checks. Any invalid, stale, or absent synopsis
 * falls back cleanly to part-header / section sampling in col/f2/agg/card.c.
 */
#ifndef SIFT_COL_PLAN_SYNOPSIS_H
#define SIFT_COL_PLAN_SYNOPSIS_H

#include "agg/cost/card_est.h"
#include "col/f2/cache.h"
#include "col/f2/meta.h"
#include "core/f2/meta.h"
#include "core/sift.h"

#define SIFT_COL_SYNOPSIS_MAGIC		UINT32_C(0x43505359)	/* "CPSY" */
#define SIFT_COL_SYNOPSIS_VERSION	1
#define SIFT_COL_SYNOPSIS_MAX_COLS	64

#define SIFT_CSYN_ALL_PARTS			(UINT16_C(1) << 0)
#define SIFT_CSYN_HAS_PREAGG		(UINT16_C(1) << 1)

typedef struct SiftColPlanSynopsisHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;
	uint16		njoints;
	uint16		flags;					/* SIFT_CSYN_* */
	uint32		crc32c;					/* CRC32C from manifest_version through end */
	uint64		manifest_version;		/* must match meta->manifest_version */
	uint32		schema_hash;			/* must match relation schema hash */
	uint32		nfiles;
	uint64		total_live_rows;
	uint64		total_granules;
	uint64		column_bytes;
	uint64		reserved;
} SiftColPlanSynopsisHdr;

StaticAssertDecl(sizeof(SiftColPlanSynopsisHdr) == 64, "SiftColPlanSynopsisHdr must be 64 bytes");
StaticAssertDecl(offsetof(SiftColPlanSynopsisHdr, manifest_version) == 16, "col synopsis CRC starts at manifest_version");

typedef struct SiftColPlanSynopsisCol
{
	uint16		flags;					/* SIFT_CSTAT_* */
	uint16		pad0;
	float4		ndv_est;
	float4		avg_comp_bytes_row;
	float4		zone_overlap_ratio;
	float4		zone_monotonicity;
	float4		null_frac;
	float4		key_present_frac;
	float4		unheld_frac;
	float4		skip_cover;
	float4		skip_keys;
	float4		mean;
	uint32		pad1;
	int64		min_i64;
	int64		max_i64;
} SiftColPlanSynopsisCol;

StaticAssertDecl(sizeof(SiftColPlanSynopsisCol) == 64, "SiftColPlanSynopsisCol must be 64 bytes");

typedef struct SiftColPlanSynopsis
{
	SiftColPlanSynopsisHdr hdr;
	SiftColPlanSynopsisCol cols[SIFT_COL_SYNOPSIS_MAX_COLS];
	SiftCardJoint joints[SIFT_CARD_JOINT_MAX];
} SiftColPlanSynopsis;

static inline Size
sift_col_plan_synopsis_bytes(uint16 ncols, uint16 njoints)
{
	return sizeof(SiftColPlanSynopsisHdr) +
		(Size) ncols * sizeof(SiftColPlanSynopsisCol) +
		(Size) njoints * sizeof(SiftCardJoint);
}

extern bool sift_col_plan_synopsis_decode(const SiftColMetaPageData *meta, const void *tail, Size tail_len,
										  uint32 schema_hash, uint32 ncols, SiftColPlanSynopsis *out);
extern SiftCardStatsView *sift_col_plan_synopsis_load_meta_view(Relation rel, uint32 schema_hash, uint32 ncols,
																bool timed, bool is_table, MemoryContext card_cx);
extern SiftCardStatsView *sift_col_plan_synopsis_load_view(Relation rel, const SiftPlanSnapshot *plan,
														   uint32 schema_hash, uint32 ncols, bool timed,
														   bool has_l0, bool is_table, MemoryContext card_cx);
extern bool sift_col_plan_synopsis_stats(Relation rel, uint64 *live_rows_out);
extern bool sift_col_plan_synopsis_has_preagg(Relation rel, const SiftPlanSnapshot *plan, bool *known_out);
extern bool sift_col_plan_synopsis_has_preagg_meta(Relation rel, bool *known_out);
extern void sift_col_plan_synopsis_refresh(Relation rel, bool is_table, bool local_only);

#endif							/* SIFT_COL_PLAN_SYNOPSIS_H */
