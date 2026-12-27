/*
 * core/f2/manifest/tail.h - mutable per-partition tail page (SIFT_PT_PART_TAIL = 49) and hydrated partition tail view.
 *
 * On tail-backed partitions (SIFT_COMPAT_PART_TAIL + SIFT_PARTENTRY_TAIL_BACKED), the 4-byte pend_del_blk slot at offset 108
 * of SiftPartitionEntry stores the block number of SIFT_PT_PART_TAIL (InvalidBlockNumber when empty), and l0_slab_blk is
 * InvalidBlockNumber. Normal rollovers of L0 slabs, pending deletes, and column deltas update PartTail in place under the
 * partition lock without CoW-rewriting PartList/PartDir; fold/flush/split/merge swap PartTail + parts atomically in the
 * manifest publish record and route retired PartTail/CDDIR pages to structural reclaim (struct_q).
 */
#ifndef SIFT_CORE_F2_MANIFEST_TAIL_H
#define SIFT_CORE_F2_MANIFEST_TAIL_H

#include "core/host.h"

#include "core/f2/col_delta_anchor.h"
#include "core/f2/meta.h"
#include "core/range.h"
#include "core/xlog.h"

#define SIFT_PARTENTRY_TAIL_BACKED	(UINT32_C(1) << 8)

typedef struct SiftL0Bounds
{
	int64		time_min[2];
	int64		time_max[2];
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint8		key_hi[SIFT_BOUND_BYTES];
	uint32		flags;
	uint32		key_sig;
} SiftL0Bounds;

StaticAssertDecl(sizeof(SiftL0Bounds) == 120, "SiftL0Bounds must be 120 bytes");

typedef struct SiftPartTailPageData
{
	uint32				magic;
	uint16				version;
	uint16				flags;
	uint32				crc32c;
	uint32				reserved;
	uint64				tail_seq;
	BlockNumber			l0_head;
	uint32				l0_pages;
	uint64				l0_rows;
	BlockNumber			pd_head;
	uint32				pd_pages;
	uint64				pd_recs;
	SiftColDeltaAnchor	col_delta;
	SiftL0Bounds		l0_bounds;
} SiftPartTailPageData;

#define SIFT_PART_TAIL_LEGACY_SIZE		offsetof(SiftPartTailPageData, l0_bounds)
StaticAssertDecl(SIFT_PART_TAIL_LEGACY_SIZE == 88, "SiftPartTailPageData legacy prefix must be 88 bytes");
StaticAssertDecl(sizeof(SiftPartTailPageData) == 208, "SiftPartTailPageData must be 208 bytes");
StaticAssertDecl(offsetof(SiftPartTailPageData, magic) == 0, "SiftPartTailPageData.magic at 0");
StaticAssertDecl(offsetof(SiftPartTailPageData, version) == 4, "SiftPartTailPageData.version at 4");
StaticAssertDecl(offsetof(SiftPartTailPageData, flags) == 6, "SiftPartTailPageData.flags at 6");
StaticAssertDecl(offsetof(SiftPartTailPageData, crc32c) == SIFT_PAGE_CRC_OFF, "SiftPartTailPageData.crc32c at SIFT_PAGE_CRC_OFF");
StaticAssertDecl(offsetof(SiftPartTailPageData, reserved) == 12, "SiftPartTailPageData.reserved at 12");
StaticAssertDecl(offsetof(SiftPartTailPageData, tail_seq) == 16, "SiftPartTailPageData.tail_seq at 16");
StaticAssertDecl(offsetof(SiftPartTailPageData, l0_head) == 24, "SiftPartTailPageData.l0_head at 24");
StaticAssertDecl(offsetof(SiftPartTailPageData, l0_pages) == 28, "SiftPartTailPageData.l0_pages at 28");
StaticAssertDecl(offsetof(SiftPartTailPageData, l0_rows) == 32, "SiftPartTailPageData.l0_rows at 32");
StaticAssertDecl(offsetof(SiftPartTailPageData, pd_head) == 40, "SiftPartTailPageData.pd_head at 40");
StaticAssertDecl(offsetof(SiftPartTailPageData, pd_pages) == 44, "SiftPartTailPageData.pd_pages at 44");
StaticAssertDecl(offsetof(SiftPartTailPageData, pd_recs) == 48, "SiftPartTailPageData.pd_recs at 48");
StaticAssertDecl(offsetof(SiftPartTailPageData, col_delta) == 56, "SiftPartTailPageData.col_delta at 56");
StaticAssertDecl(offsetof(SiftPartTailPageData, l0_bounds) == 88, "SiftPartTailPageData.l0_bounds at 88");
StaticAssertDecl(sizeof(SiftPartTailPageData) <= SIFT_PAGE_PAYLOAD, "SiftPartTailPageData must fit one page");

typedef struct SiftXlPartTailSet
{
	uint64				gen;
	uint64				tail_seq;
	uint32				part_id;
	uint8				is_new;
	uint8				pad[3];
	BlockNumber			l0_head;
	uint32				l0_pages;
	uint64				l0_rows;
	BlockNumber			pd_head;
	uint32				pd_pages;
	uint64				pd_recs;
	SiftColDeltaAnchor	col_delta;
	SiftL0Bounds		l0_bounds;
} SiftXlPartTailSet;

#define SIFT_XL_PART_TAIL_LEGACY_SIZE	offsetof(SiftXlPartTailSet, l0_bounds)
StaticAssertDecl(SIFT_XL_PART_TAIL_LEGACY_SIZE == 88, "SiftXlPartTailSet legacy prefix must be 88 bytes");
StaticAssertDecl(sizeof(SiftXlPartTailSet) == 208, "SiftXlPartTailSet must be 208 bytes");

struct SiftCdCoverage;
struct SiftColDeltaDirEntry;
struct SiftManifestEdit;
struct SiftPartitionEntry;
struct SiftPlanSnapshot;

typedef struct SiftPartTailView
{
	BlockNumber			tail_blk;
	uint64				tail_gen;
	uint64				tail_seq;
	uint16				tail_ver;
	BlockNumber			l0_head;
	uint32				l0_pages;
	uint64				l0_rows;
	BlockNumber			pd_head;
	uint32				pd_pages;
	uint64				pd_recs;
	SiftColDeltaAnchor	col_delta;
	SiftL0Bounds		l0_bounds;
	bool				tail_backed;
	bool				has_col_delta;
	struct SiftColDeltaDirEntry *cd_entries;
	int					ncd_entries;
	struct SiftCdCoverage *cd_cov;
	uint32				ncd_cov;
	bool				cd_cov_complete;
	uint32				cd_mask;
} SiftPartTailView;

extern void sift_part_tail_read(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *out);
extern bool sift_part_tail_read_ver(Relation rel, const struct SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftPartTailView *out);
struct SiftStructRead;

/* Hydrates PartTail views paired with *plan_p, refreshing *plan_p if any partition's manifest_gen or tail_blk moved. */
typedef bool (*SiftPlanPartMatch) (const struct SiftPartitionEntry *entry, void *arg);
extern SiftPartTailView *sift_plan_hydrate_tails(Relation rel, const struct SiftPlanSnapshot **plan_p, MemoryContext mcxt);
extern const struct SiftPlanSnapshot *sift_plan_hydrated_get_matching(Relation rel, MemoryContext mcxt, SiftPlanPartMatch match, void *arg);
extern void sift_plan_ensure_hydrated(Relation rel, const struct SiftPlanSnapshot **plan_p, MemoryContext mcxt);
#ifdef SIFT_TESTING
extern void sift_f2_note_plan_tail_hydration(const SiftPartTailView *tv);
#endif

/* Updates PartTail in place under the partition lock when safe (tail exists, no parts/extents change, tail stays non-empty); else calls sift_manifest_commit. */
extern void sift_part_tail_widen_l0_bounds(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *tv, const SiftL0Bounds *add);

#endif							/* SIFT_CORE_F2_MANIFEST_TAIL_H */
