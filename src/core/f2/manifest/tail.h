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
#include "core/xlog.h"

#define SIFT_PART_TAIL_MAGIC		0x5054414CU		/* "PTAL" */
#define SIFT_PART_TAIL_VER			1
#define SIFT_PART_TAIL_FLAGS_KNOWN	0

#define SIFT_PARTENTRY_TAIL_BACKED	(UINT32_C(1) << 8)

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
} SiftPartTailPageData;

StaticAssertDecl(sizeof(SiftPartTailPageData) == 88, "SiftPartTailPageData must be 88 bytes");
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
} SiftXlPartTailSet;

StaticAssertDecl(sizeof(SiftXlPartTailSet) == 88, "SiftXlPartTailSet must be 88 bytes");

struct SiftColDeltaDirEntry;
struct SiftManifestEdit;
struct SiftPartitionEntry;
struct SiftPlanSnapshot;

typedef struct SiftPartTailView
{
	BlockNumber			tail_blk;
	uint64				tail_gen;
	uint64				tail_seq;
	BlockNumber			l0_head;
	uint32				l0_pages;
	uint64				l0_rows;
	BlockNumber			pd_head;
	uint32				pd_pages;
	uint64				pd_recs;
	SiftColDeltaAnchor	col_delta;
	bool				tail_backed;
	bool				has_col_delta;
	struct SiftColDeltaDirEntry *cd_entries;
	int					ncd_entries;
} SiftPartTailView;

extern void sift_part_tail_apply(Page page, const SiftXlPartTailSet *rec);
extern void sift_part_tail_format_image(char *img, uint64 gen, uint32 part_id, const SiftPartTailView *v);
extern void sift_part_tail_write_xlog(Relation rel, Buffer buf, const SiftXlPartTailSet *rec);

extern const char *sift_part_tail_page_check(Relation rel, const char *page, BlockNumber blk, uint32 part_id, uint64 snap_manifest_ver);
extern void sift_part_tail_decode_page(const char *page, BlockNumber blk, SiftPartTailView *out);

extern void sift_part_tail_read(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *out);
extern bool sift_part_tail_read_ver(Relation rel, const struct SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftPartTailView *out);
struct SiftStructRead;
extern bool sift_part_tail_read_chain_at(const struct SiftStructRead *read, struct SiftPartitionEntry *entry, uint64 snap_manifest_ver, uint64 part_gen, SiftPartTailView *out);
extern bool sift_part_tail_read_current(const struct SiftStructRead *read, const struct SiftPartitionEntry *entry, SiftPartTailView *out);
extern bool sift_part_tail_read_chain(Relation rel, const struct SiftPartitionEntry *entry, uint64 snap_manifest_ver, uint64 part_gen, SiftPartTailView *out);

/* Hydrates PartTail views paired with *plan_p, refreshing *plan_p if any partition's manifest_gen or tail_blk moved. */
typedef bool (*SiftPlanPartMatch) (const struct SiftPartitionEntry *entry, void *arg);
extern SiftPartTailView *sift_plan_hydrate_tails_matching(Relation rel, const struct SiftPlanSnapshot **plan_p, MemoryContext mcxt, bool load_cddir, SiftPlanPartMatch match, void *arg);
extern SiftPartTailView *sift_plan_hydrate_tails(Relation rel, const struct SiftPlanSnapshot **plan_p, MemoryContext mcxt, bool load_cddir);
extern const struct SiftPlanSnapshot *sift_plan_hydrated_get_matching(Relation rel, MemoryContext mcxt, bool load_cddir, SiftPlanPartMatch match, void *arg);
extern void sift_plan_ensure_hydrated(Relation rel, const struct SiftPlanSnapshot **plan_p, MemoryContext mcxt);

/* In-place updates under SIFT_PART_LOCK_BLKNO(part_id) on an existing PartTail page (bumps sift_part_append_counter). */
extern void sift_part_tail_update_l0(Relation rel, uint64 part_id, BlockNumber tail_blk, BlockNumber l0_head, uint32 l0_pages, uint64 l0_rows);
extern void sift_part_tail_update_pd(Relation rel, uint64 part_id, BlockNumber tail_blk, BlockNumber pd_head, uint32 pd_pages, uint64 pd_recs);
extern void sift_part_tail_update_l0_pd(Relation rel, uint64 part_id, BlockNumber tail_blk, bool set_l0, BlockNumber l0_head, uint32 l0_pages, uint64 l0_rows,
										bool set_pd, BlockNumber pd_head, uint32 pd_pages, uint64 pd_recs);
extern void sift_part_tail_update_col_delta(Relation rel, uint64 part_id, BlockNumber tail_blk, const SiftColDeltaAnchor *a);
/* Updates PartTail in place under the partition lock when safe (tail exists, no parts/extents change, tail stays non-empty); else calls sift_manifest_commit. */
extern void sift_part_tail_commit_heads(Relation rel, const struct SiftPartitionEntry *entry, const SiftPartTailView *tv, const struct SiftManifestEdit *edit);
extern void sift_part_tail_apply_xlog_l0_pd(Page tail_page, uint32 part_id, bool set_l0, BlockNumber l0_head, uint32 l0_pages, uint64 l0_rows,
											bool set_pd, BlockNumber pd_head, uint32 pd_pages, uint64 pd_recs);

#endif							/* SIFT_CORE_F2_MANIFEST_TAIL_H */
