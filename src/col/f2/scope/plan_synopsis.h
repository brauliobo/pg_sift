/*
 * col/f2/scope/plan_synopsis.h - Format 2.5 optional Block 0 planner summary
 * synopsis for sift_scope (SIFT_F25_SCOPE_SYNOPSIS, bit 61).
 *
 * Strictly planning/cost-only: never used for correctness proofs or skipping
 * MVCC/visibility checks. Any invalid, stale, or absent synopsis falls back
 * cleanly to reading the derived ledger, SEC_SCOPE_HDR, and SiftScopeL2Root.
 */
#ifndef SIFT_SCOPE_PLAN_SYNOPSIS_H
#define SIFT_SCOPE_PLAN_SYNOPSIS_H

#include "col/f2/cube/meta.h"
#include "col/f2/cube/record.h"
#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "core/f2/meta.h"
#include "core/sift.h"
#include "core/store/ops.h"

#define SIFT_SCOPE_SYNOPSIS_MAGIC			UINT32_C(0x53505359)	/* "SPSY" */
#define SIFT_SCOPE_SYNOPSIS_VERSION			1
#define SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS	64
#define SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS	8

#define SIFT_SSYN_HAS_SUMMARY				(UINT32_C(1) << 0)
#define SIFT_SSYN_HAS_LAYOUT				(UINT32_C(1) << 1)
#define SIFT_SSYN_HAS_ENTITY_MONTH			(UINT32_C(1) << 2)
#define SIFT_SSYN_HAS_EM_DAY_MASKS			(UINT32_C(1) << 3)
#define SIFT_SSYN_HAS_DSETS					(UINT32_C(1) << 4)
#define SIFT_SSYN_HAS_MAP_MEAS				(UINT32_C(1) << 5)
#define SIFT_SSYN_HAS_LIST_MEAS				(UINT32_C(1) << 6)
#define SIFT_SSYN_HAS_BASE_BINS				(UINT32_C(1) << 7)
#define SIFT_SSYN_MULTI_TOPK				(UINT32_C(1) << 8)
#define SIFT_SSYN_CLUSTERED					(UINT32_C(1) << 9)
#define SIFT_SSYN_HAS_LIST_CUBE				(UINT32_C(1) << 10)

typedef struct SiftScopePlanSynopsisHdr
{
	uint32		magic;
	uint16		version;
	uint16		ntop_keys;
	uint32		flags;					/* SIFT_SSYN_* */
	uint32		crc32c;					/* CRC32C from derived_link_gen through end */
	uint64		derived_link_gen;		/* must match meta->derived_link_gen */
	BlockNumber derived_link_blk;		/* must match meta->derived_link_blk */
	uint32		nderived_links;			/* must match meta->nderived_links */
	SiftDerivedLinkHeader link_hdr;		/* 48 bytes: ledger header snapshot */
	uint64		summary_gen;			/* active summary part_gen */
	uint64		covered_base_rows;		/* exact stored_share numerator */
	uint64		schema_hash;			/* base schema hash stamped on summary */
	uint64		total_granules;			/* total base granules indexed by summary */
	uint64		total_keys;				/* total published scope keys */
	uint64		median_key_rows;		/* median rows per key */
	uint64		p90_key_rows;			/* p90 rows per key */
	int64		key_min;				/* minimum published scope key */
	int64		key_max;				/* maximum published scope key */
	int64		day_min;				/* minimum time_min across keys */
	int64		day_max;				/* maximum time_max across keys */
	SiftScopeStampImage stamps[3];		/* 72 bytes: pair journal stamps */
	uint64		key_bloom[8];			/* 512-bit bloom filter of published keys */
	uint8		ndims;
	uint8		nrollups;
	uint8		nrings;
	uint8		njournals;
	uint16		topk;
	int16		time_leaf;
	int16		ring_leaf[3];
	uint16		pad0;
	int16		dim_leaf[SIFT_SCOPE_LAYOUT_DIMS];
	uint8		dim_kind[SIFT_SCOPE_LAYOUT_DIMS];
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint32		base_bin_meas;
	uint32		pad1;
	double		base_bin_cut[SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS][2];
} SiftScopePlanSynopsisHdr;

StaticAssertDecl(offsetof(SiftScopePlanSynopsisHdr, derived_link_gen) == 16, "scope synopsis CRC starts at derived_link_gen");

typedef struct SiftScopePlanSynopsisKey
{
	int64		scope_key;
	uint64		row_count;
	uint32		granule_count;
	uint32		member_count;
} SiftScopePlanSynopsisKey;

StaticAssertDecl(sizeof(SiftScopePlanSynopsisKey) == 24, "SiftScopePlanSynopsisKey must be 24 bytes");

typedef struct SiftScopePlanSynopsis
{
	SiftScopePlanSynopsisHdr hdr;
	SiftScopePlanSynopsisKey top_keys[SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS];
} SiftScopePlanSynopsis;

StaticAssertDecl(sizeof(SiftColMetaPageData) + sizeof(SiftOwnerRoot) + sizeof(SiftMetaInlineHeader) +
				 SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry) +
				 sizeof(SiftScopePlanSynopsis) <= SIFT_PAGE_PAYLOAD,
				 "scope plan synopsis must fit on block 0");

static inline Size
sift_scope_plan_synopsis_bytes(uint16 ntop_keys)
{
	return sizeof(SiftScopePlanSynopsisHdr) + (Size) ntop_keys * sizeof(SiftScopePlanSynopsisKey);
}

extern bool sift_scope_plan_synopsis_build(Relation index, const SiftDerivedLedger *ledger,
										   SiftScopePlanSynopsis *out);
extern void sift_scope_plan_synopsis_apply(Page page, const SiftScopePlanSynopsis *syn, bool has_syn);
extern bool sift_scope_plan_synopsis_decode(const SiftColMetaPageData *meta, const void *tail, Size tail_len,
											SiftScopePlanSynopsis *out);
extern SiftColMetaPageData sift_scope_plan_synopsis_read_meta(Relation index, SiftScopePlanSynopsis *syn_out,
															  bool *has_syn_out);
extern const SiftScopePlanSynopsisKey *sift_scope_plan_synopsis_find_key(const SiftScopePlanSynopsis *syn,
																		 int64 scope_key);
extern bool sift_scope_plan_synopsis_may_have_key(const SiftScopePlanSynopsis *syn, int64 scope_key);
extern bool sift_scope_plan_synopsis_fill_layout(Relation rel, Relation owner, const struct SiftF2Store *store,
												 int time_leaf, struct SiftF2ScopeLayout *dims_layout,
												 bool *has_base_bins, struct SiftScopeBaseBins *base_bins,
												 uint64 *summary_gen, int *topk, Bitmapset **rings);

#endif							/* SIFT_SCOPE_PLAN_SYNOPSIS_H */
