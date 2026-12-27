#ifndef SIFT_COL_META_H
#define SIFT_COL_META_H
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_manifest[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_rel[])(void);
#include "postgres.h"
#include "agg/engine.h"
#include "agg/par/ffi.h"
#include "agg/ext.h"
#include "agg/two/ffi.h"
#include "core/store/ops.h"
struct SiftAggStarRun;
struct SiftScopeRouter;
extern void sift_agg_unnest_run(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const struct SiftScopeRouter *router,
							   SiftAggScanStats *stats, struct SiftAggStarRun *star);
struct SiftAggFuseCohort;
extern void sift_agg_unnest_run_arms(struct SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone);
extern const SiftStoreParOps sift_f2_unnest_par_ops;
extern bool sift_two_stream_specs(const SiftAggSpec *const *specs, int n);
#include "core/host.h"
#include "core/f2/meta.h"
#include "core/f2/meta.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "core/runtime.h"
#include "storage/relfilelocator.h"
#include "utils/rel.h"
#define SIFT_COL_MAINT_ERR_LEN	152
typedef struct SiftColMetaPageData
{
	SiftMetaCommon common;
	uint32		schema_hash;
	uint32		state_flags;	/* SIFT_META_FLAG_* */
	uint64		next_gen;		/* the next generation of a part, a deletion vector or a manifest page */
	uint64		next_part_id;	/* the next partition id; starts at 1 */
	uint64		manifest_version;	/* bumped by every commit of the manifest */
	BlockNumber partdir_root_blk;
	uint32		partdir_level;	/* 0: the root is a leaf, 1: root and leaves, 2..3: interior levels */
	BlockNumber fsm_meta_blk;
	BlockNumber high_water;		/* the reserved extent: blocks may lie past EOF until written */
	BlockNumber meta_slab_end;	/* the first metadata slab is [3, meta_slab_end) */
	uint32		npartitions;
	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	union
	{
		uint64	next_vblock;
		uint64	track_copy_trigger;	/* the trigger a concurrent reindex copy shares until the swap */
	};
	FullTransactionId oldest_active_xid;	/* the lowest min_xid of a part or deletion vector not yet frozen, or invalid */
	BlockNumber scope_dir_blk;	/* the head SIFT_PT_SCOPEDIR page, or InvalidBlockNumber while the index has no scope */
	uint32		nscopes;		/* the scope refs of the whole chain */
	uint64		scope_dir_gen;	/* the generation of the chain: the pages carry it */
	BlockNumber derived_link_blk;
	uint32      nderived_links;
	uint64      derived_link_gen;
	BlockNumber tier_dir_blk;	/* the head SIFT_PT_TIERDIR page, or InvalidBlockNumber while no part is remote */
	uint32		ntier_parts;	/* the remote parts of the whole chain */
	uint64		tier_dir_gen;	/* the generation of the chain: the pages carry it */
	BlockNumber jrnl_blk;		/* the header SIFT_PT_KEYJRNL page of the key journal, or InvalidBlockNumber while no child index is connected to the index */
	uint32		track_witness;	/* SIFT_META_FLAG_DELETES_HEARD: the xmin of the catalog row of the track_changes trigger the build left in place */
	TimestampTz maint_requested_at;
	TimestampTz maint_ok_at;
	TimestampTz maint_failed_at;
	TimestampTz last_shrink_at;
	uint32		maint_errcode;
	uint32		maint_ok_ms;
	uint32		failures_consec;
	uint32		failures_total;
	uint16		maint_ok_job;
	uint16		shrink_blocked;
	uint16		inline_off;		/* the inline summary after the struct (SiftMetaInlineHeader), 0 and 0 without one */
	uint16		inline_len;
	uint32		vm_all_visible_vblocks;	/* sift_table VM: cached ALL_VISIBLE vblocks */
	uint32		vm_all_frozen_vblocks;	/* sift_table VM: cached ALL_FROZEN vblocks */
	uint64		vm_total_vblocks;		/* sift_table VM: high-water vblock watermark */
	uint64		key_order_change_gen;	/* sift_table: every part of this generation or above is in the key of active_key_order_hash (col/f2/ffi.h) */
	uint32		active_key_order_hash;	/* sift_table: the key of the last commit that added parts; 0 (and the generation 0): no commit has said, every part is in the key of the table */
	TransactionId track_xid;			/* SIFT_META_FLAG_DELETES_HEARD: the transaction of the build; a snapshot that began after it ended sees every row the build read as the heap shows it */
	char		maint_errmsg[SIFT_COL_MAINT_ERR_LEN];
	uint64		total_l0;		/* SIFT_META_FLAG_L0_COUNT: sum of l0_count across all partitions */
} SiftColMetaPageData;
StaticAssertDecl(offsetof(SiftColMetaPageData, state_flags) == SIFT_F2_META_STATE_FLAGS_OFFSET, "metapage peek state_flags offset");
StaticAssertDecl(SIFT_META_FLAG_QUARANTINED == SIFT_F2_META_PREFIX_QUARANTINED, "metapage peek quarantine flag");
StaticAssertDecl(sizeof(SiftColMetaPageData) == 432, "SiftColMetaPageData must be 432 bytes with no padding");
StaticAssertDecl(sizeof(SiftColMetaPageData) <= SIFT_PAGE_PAYLOAD, "SiftColMetaPageData must fit block 0");
typedef struct SiftOwnerRoot
{
	BlockNumber blk;
	uint16		layout;
	uint8		height;
	uint8		reserved;
	uint64		gen;
} SiftOwnerRoot;
static inline Size
sift_col_meta_size(const SiftColMetaPageData *m)
{
	return sizeof(*m) + ((m->common.compat_flags & SIFT_COMPAT_PACK_OWNERS) ? sizeof(SiftOwnerRoot) : 0);
}
static inline Size
sift_col_meta_base_size(const SiftColMetaPageData *m)
{
	return sift_col_meta_size(m) + m->inline_len;
}
StaticAssertDecl(sizeof(SiftOwnerRoot) == 16 && offsetof(SiftOwnerRoot, gen) == 8, "packed owner root layout");
#define SIFT_COL_META(page)		((SiftColMetaPageData *) SiftPageGetData(page))
#define SIFT_META_INLINE_MAX_PARTS	16
typedef struct SiftMetaInlineHeader
{
	uint32		magic;
	uint16		version;
	uint16		flags;			/* SIFT_META_INLINE_PARTDIR */
	int16		time_leaf[SIFT_MANIFEST_TIME_COLS];	/* the leaves of the time columns, -1: not recorded */
	uint16		n_inline_scopes;	/* the scopes and column statistics the layout keeps room for */
	uint16		n_inline_cols;
	uint16		n_inline_parts;
	uint16		pad;
	uint32		scopes_off;		/* relative to the header; 0: none */
	uint32		colstats_off;
	uint32		parts_off;
} SiftMetaInlineHeader;
StaticAssertDecl(sizeof(SiftMetaInlineHeader) == 32, "SiftMetaInlineHeader must be 32 bytes");
StaticAssertDecl(sizeof(SiftColMetaPageData) + sizeof(SiftOwnerRoot) + sizeof(SiftMetaInlineHeader) + SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry) <= SIFT_PAGE_PAYLOAD, "the inline summary fits block 0");
#define SIFT_FIRST_SLAB_BLKNO	2
#define SIFT_FIRST_SLAB_BLOCKS	8
extern SiftShmIndexMeta sift_col_meta_shm(const Relation rel, const SiftColMetaPageData *m);
extern Buffer sift_col_meta_lock(Relation rel, int lockmode);
extern uint64 sift_col_meta_recheck_version(Relation rel);
#define sift_col_meta_read ((SiftColMetaPageData (*)(Relation rel)) sift_vtbl_f2_storage_storage_root_rel[10])
extern bool sift_col_meta_read_now(Relation rel, SiftColMetaPageData *meta);
extern void sift_col_meta_plan_cache_invalidate(const RelFileLocator *locator);
extern bool sift_col_meta_preagg_extrema(Relation rel);
#define sift_col_meta_set_probed ((void (*)(Relation rel, uint32 witness, TransactionId xid)) sift_vtbl_f2_storage_storage_root_rel[8])
extern void sift_col_meta_note_failure(Relation rel, const ErrorData *err);
extern void sift_col_meta_copy_inline(Page page, SiftPartitionEntry **inline_entries, int *n);
#define sift_col_meta_read_inline ((SiftColMetaPageData (*)(Relation rel, SiftPartitionEntry **inline_entries, int *n)) sift_vtbl_f2_storage_storage_root_rel[11])
#define sift_col_meta_read_tail ((SiftColMetaPageData (*)(Relation rel, void *tail_buf, Size tail_cap, Size *tail_len_out)) sift_vtbl_f2_storage_host_pg[36])
#define sift_col_meta_read_tail_inline ((SiftColMetaPageData (*)(Relation rel, SiftPartitionEntry **inline_entries, int *n, void *tail_buf, Size tail_cap, Size *tail_len_out)) sift_vtbl_f2_storage_host_pg[37])
#define sift_col_meta_init ((void (*)(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags)) sift_vtbl_f2_storage_storage_root_rel[3])
extern void sift_col_meta_init_fork(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);
extern void sift_col_meta_init_smgr(SMgrRelation srel, ForkNumber fork, bool use_wal, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);
#define sift_col_meta_upgrade_minor ((void (*)(Relation rel, uint16 target_minor, uint64 add_compat_flags)) sift_vtbl_f2_storage_storage_root_rel[1])
extern void sift_col_meta_maybe_upgrade_24(Relation rel);
#define sift_col_meta_tail_apply ((void (*)(Page page, uint64 set_flag, uint64 clear_mask, void *wire, Size syn_bytes, Size crc_off, Size crc_from)) sift_vtbl_f2_storage_host_pg[38])
typedef struct SiftStrChunk SiftStrChunk;
typedef struct SiftStrArena
{
	MemoryContext cx;
	SiftStrChunk *chunks;
	char	   *at;
	Size		left;
	uint64		nchunks;
	uint64		bytes;
} SiftStrArena;
#define SIFT_DEFAULTS_MAX_ATTNUM	1664
#define SIFT_DEFAULTS_MAX_VALUE		(16U << 20)
#define SIFT_DEFAULTS_MAX_BYTES		(64U << 20)
typedef struct SiftDefaultsHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;			/* 0 */
	uint32		stamp;			/* CRC32C of everything after the header: what SEC_SCHEMA names with SIFT_SCHEMA_EXT_DEFAULTS */
	uint32		nentries;
	uint32		ndropped;
	uint32		values_len;
	uint64		reserved;		/* 0 */
} SiftDefaultsHdr;
typedef struct SiftDefaultsEnt
{
	int16		attnum;
	uint8		kind;			/* SiftDefaultKind */
	uint8		flags;			/* SIFT_DEFAULT_FLAG_NULL: the column was added with no default (len 0) */
	uint32		off;			/* in the values, ascending and contiguous */
	uint32		len;			/* INT and F8: 8; STR: the image of the datum as a cell holds it */
	uint32		reserved;
} SiftDefaultsEnt;
StaticAssertDecl(sizeof(SiftDefaultsHdr) == 32, "SiftDefaultsHdr must be 32 bytes");
StaticAssertDecl(sizeof(SiftDefaultsEnt) == 16, "SiftDefaultsEnt must be 16 bytes");
typedef struct SiftSchemaDefaults SiftSchemaDefaults;
extern uint32 sift_crc32c(const void *data, Size len);
extern SiftShmIndexMeta sift_f2_manifest_meta(Relation rel);
typedef struct SiftPlanPartList
{
	uint64		part_id;
	uint64		manifest_gen;	/* the manifest_gen of the partition entry the parts were read at */
	int			nparts;
	SiftPartDesc *parts;
} SiftPlanPartList;
struct SiftScopeMapMeasures;
struct SiftPlanScopeMap;
struct SiftPlanPreagg;
typedef struct SiftPlanCardPart
{
	uint64		part_gen;
	BlockNumber header_blk;
} SiftPlanCardPart;
typedef struct SiftPlanTailStats
{
	double		addr_frac;
	bool		has_l0;
} SiftPlanTailStats;
typedef struct SiftPlanSnapshot
{
	RelFileLocator locator;
	uint64		manifest_version;
	uint64		scope_dir_gen;
	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	uint64		tail_appends;
	SiftPlanTailStats tail_stats;
	bool		tail_stats_cached;
	int			npartitions;
	SiftPartitionEntry *partitions;	/* in key order */
	SiftPlanPartList *partlists;	/* [npartitions], the list of partitions[i] */
	SiftPartTailView *tails;	/* optional per-statement hydrated PartTail views [npartitions]; NULL on cached snapshots */
	uint32	   *part_id_ht;		/* the place of a partition in partitions, plus one, by part_id (open addressing, a power of two long); NULL for a directory of at most 16 partitions */
	uint32		part_id_mask;
	int			nscopes;
	SiftManifestScopeRef *scopes;	/* ascending by scope_ord */
	struct SiftPlanScopeMap *scope_maps;	/* [nscope_maps], cached decoded map_meas per (scope_ord, meta_gen) */
	int			nscope_maps;
	struct SiftPlanPreagg *preagg;			/* cached best preagg part descriptors & granule coverage, in cx; NULL until loaded */
	struct SiftCardStatsView *card_view;	/* the statistics folded for the planner (col/f2/agg/card.c), in card_cx; NULL until built */
	MemoryContext card_cx;			/* current card_view context (mirrored from Rust PlanCardLifecycle) */
	uint64		lifecycle_id;		/* opaque SnapId owned by Rust PlanCardLifecycle (0 = untracked) */
	MemoryContextCallback card_cb;	/* notifies Rust PlanCardLifecycle when cx is deleted on any teardown path */
	MemoryContext card_old;			/* first pending retired card_cx while pinned (mirrored from Rust PlanCardLifecycle) */
	bool		card_built;			/* a build was tried for this snapshot (it may have left no view) */
	uint32		card_schema_hash;	/* schema hash card_view was built for */
	uint64		card_version;		/* manifest_version at which card_view was built (advanced on scope-only ticks) */
	uint64		card_live_rows;		/* live rows when card_view was built */
	uint32		card_nparts;		/* total parts across partitions when card_view was built */
	int			card_nsampled;		/* number of sampled parts in card_sampled */
	SiftPlanCardPart card_sampled[16];	/* the parts sampled in card_view, which opens them again for a leaf it has not folded yet */
	uint64		checked_plan;		/* am_leaf_plan sequence that last validated this snapshot */
	bool		slabs_in_memory;	/* a copy made for a statement of a standby: its partitions list their micro-slabs as parts (col/f2/ffi.h), so nothing is kept of it */
	MemoryContext cx;
	Size		size;
	int			pins;				/* mirrored from Rust PlanCardLifecycle */
	bool		retired;			/* mirrored from Rust PlanCardLifecycle: no more in the cache */
	uint64		used;
	dlist_node	node, queue;
	bool		fingerprinted;
	uint64		parts_fp, visibility_fp;
} SiftPlanSnapshot;
extern bool sift_plan_cache_open_cached(Relation rel);
extern bool sift_plan_cache_matches(Relation rel, const SiftShmIndexMeta *meta);
extern bool sift_plan_cache_peek_route(Relation rel, const uint8 *key, SiftManifestRoute *route);
extern const SiftPlanSnapshot *sift_plan_cache_get_meta(Relation rel, const SiftShmIndexMeta *meta, MemoryContext mcxt);
#define sift_plan_cache_get ((const SiftPlanSnapshot * (*)(Relation rel, MemoryContext mcxt)) sift_vtbl_f2_storage_host_pg[285])
extern const SiftPlanSnapshot *sift_plan_cache_get_plan(Relation rel);
extern const SiftPlanSnapshot *sift_plan_hydrated_get(Relation rel, MemoryContext mcxt);
#define sift_plan_has_l0 ((bool (*)(Relation rel, const SiftPlanSnapshot **plan, MemoryContext mcxt)) sift_vtbl_f2_storage_manifest[71])
extern SiftPlanTailStats sift_plan_tail_stats(Relation rel, const SiftPlanSnapshot **plan, MemoryContext mcxt);
extern bool sift_plan_card_built(const SiftPlanSnapshot *snap, uint32 schema_hash);
extern const struct SiftCardStatsView *sift_plan_card_get(const SiftPlanSnapshot *snap);
extern void sift_plan_card_put(const SiftPlanSnapshot *snap, struct SiftCardStatsView *view, MemoryContext card_cx, uint32 schema_hash, const SiftPlanCardPart *sampled, int nsampled);
struct SiftF2ScopeLayout;
struct SiftScopeBaseBins;
#define sift_plan_scope_map_get ((bool (*)(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 *schema_hash, struct SiftScopeMapMeasures *out, struct SiftF2ScopeLayout *dims_out, bool *has_base_bins_out, struct SiftScopeBaseBins *base_bins_out)) sift_vtbl_f2_storage_host_pg[294])
#define sift_plan_cache_evict_all ((void (*)(void)) sift_vtbl_f2_storage_host_pg[283])
extern void sift_plan_cache_forget(const RelFileLocator *locator);
#ifdef SIFT_TESTING
typedef struct SiftPlanCacheStats
{
	int64		hits;
	int64		refreshes;
	int64		builds;
	int64		private_builds;
	int64		partlists_read;
	int64		shm_loads;		/* directories and lists copied out of the snapshot the registry in shared memory holds */
	int64		shm_publishes;	/* snapshots this backend read from the pages and gave the registry */
} SiftPlanCacheStats;
extern SiftPlanCacheStats sift_plan_cache_stats;
#endif
#include "core/cachebudget.h"
#include "core/span.h"
#define SIFT_SEC_FLAG_REQUIRED		(UINT16_C(1) << 0)	/* a reader that does not know the tag refuses the part */
#define SIFT_SEC_FLAG_INLINE		(UINT16_C(1) << 1)
#define SIFT_SEC_FLAG_COMPRESSED	(UINT16_C(1) << 2)
#define SIFT_SEC_FLAG_NO_CRC		(UINT16_C(1) << 3)	/* self-checksummed payload (SEC_GRANULES only) */
#define SIFT_SEC_FLAG_BLOCKED		(UINT16_C(1) << 4)	/* Format 2.4 64 KiB independently compressed per-block-CRC32C section */
#define SIFT_SEC_FLAG_KNOWN_MASK	(SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE | SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_BLOCKED)
#define SIFT_SEC_FLAGS_BASE			(SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE)
#define SIFT_SEC_FLAGS_COMP			(SIFT_SEC_FLAGS_BASE | SIFT_SEC_FLAG_COMPRESSED)
#define SIFT_SEC_FLAGS_BLOCKED		(SIFT_SEC_FLAGS_COMP | SIFT_SEC_FLAG_BLOCKED)
#define SIFT_SEC_FLAGS_SELF_CRC		(SIFT_SEC_FLAGS_BASE | SIFT_SEC_FLAG_NO_CRC)
#define SIFT_SEC_CODEC_NONE			UINT8_C(0)
#define SIFT_SEC_CODEC_LZ4			(UINT8_C(1) << 1)
#define SIFT_SEC_CODEC_ZSTD			(UINT8_C(1) << 2)
#define SIFT_SEC_CODEC_ALL			(SIFT_SEC_CODEC_LZ4 | SIFT_SEC_CODEC_ZSTD)
typedef struct SiftSectionWireSpec
{
	uint16		tag;
	uint16		allowed_flags;
	uint16		min_ver;		/* 0 = unversioned / struct array */
	uint16		max_ver;
	uint8		allowed_codecs;
} SiftSectionWireSpec;
#define SIFT_SECTION_REGISTRY(X) \
	X(SEC_SCHEMA, 0x0001, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULE_DIR, 0x0002, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULES, 0x0003, SIFT_SEC_FLAGS_SELF_CRC, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_DICTS, 0x0004, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_VERS, 0x0100, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_TID_INDEX, 0x0101, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_DELVEC, 0x0102, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_TID_HASH, 0x0103, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_ROW_PACK, 0x0104, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_TID_OFFSETS, 0x0105, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULE_TSTRIDE, 0x0110, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_VARIANT_EXC, 0x0111, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_WIDE_STREAMS, 0x0112, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_DYN_JSONB, 0x0113, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_ZONES, 0x0200, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG, 0x0201, SIFT_SEC_FLAGS_BLOCKED, 2, 8, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_SUPER, 0x0202, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_ROLLUP, 0x0203, SIFT_SEC_FLAGS_BLOCKED, 2, 8, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_EXCEPT, 0x0204, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SETS, 0x0205, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_HLL, 0x0206, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_KTAB, 0x0207, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_RUNS, 0x0208, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_POINT, 0x0209, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_SKIP_INDEX, 0x020B, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_KLL, 0x020C, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_KEY_MARKS, 0x020D, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_COL_STATS, 0x020E, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_RANGE_ZONES, 0x020F, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_DERIVED_LIST, 0x0210, SIFT_SEC_FLAGS_BLOCKED, 1, 2, SIFT_SEC_CODEC_ALL) \
	X(SEC_JOIN_SOURCE_GENS, 0x0211, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_COMPACT_SOURCE_GENS, 0x0212, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULE_SOURCE_GENS, 0x0213, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_COMPACT_LINEAGE, 0x0214, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_CD_STAMPS, 0x0215, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_AGG_TOTALS, 0x0216, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_UNIQUE_FILTER, 0x0217, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_TRANSFORM_EVENT, 0x0218, SIFT_SEC_FLAGS_COMP, 1, 1, SIFT_SEC_CODEC_ALL) \
	X(SEC_TRANSFORM_CORRECTIONS, 0x0219, SIFT_SEC_FLAGS_COMP, 1, 1, SIFT_SEC_CODEC_ALL) \
	X(SEC_GRANULE_STATE, 0x021A, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_LOOKUP_DEPS, 0x021B, SIFT_SEC_FLAGS_BLOCKED, 1, 2, SIFT_SEC_CODEC_ALL) \
	X(SEC_LOOKUP_RAW_CUBE, 0x021C, SIFT_SEC_FLAGS_BLOCKED, 0, 0, SIFT_SEC_CODEC_ALL) \
	X(SEC_MERGEABLE_STATS, 0x021D, SIFT_SEC_FLAGS_COMP, 0, 0, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_FAMILY_META, 0x021E, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_COND_STREAMS, 0x021F, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_CONTRIB, 0x0220, SIFT_SEC_FLAGS_COMP, 0, 0, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_CELL_COUNTS, 0x0221, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_LOOKUP_ROUTE, 0x0222, SIFT_SEC_FLAGS_COMP, 1, 2, SIFT_SEC_CODEC_ALL) \
	X(SEC_TIME_DAYMASK, 0x0223, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_LEAF_STATS, 0x0300, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCHEMA_DEFAULTS, 0x0305, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_HDR, 0x0401, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_DICT, 0x0402, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_L0_SLICE, 0x0403, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_L1, 0x0404, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_TOPK, 0x0405, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MONTHMAP, 0x0406, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_L2, 0x0407, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_KEYDIR, 0x0408, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_ENT_ROUTE, 0x0409, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MAP_MEAS, 0x040A, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MEMBER_KEYS, 0x040B, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_ROOT, 0x0413, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_CHUNK, 0x0414, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_DIR, 0x0415, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_CHUNK, 0x0416, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_EM, 0x0417, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_MM, 0x0418, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_LINEAGE, 0x0419, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_OWNER, 0x041A, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_CONTRIB, 0x041B, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_DIR, 0x041C, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_CUBES, 0x041D, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_DSET_STREAMS, 0x041E, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PAIR_CKPT_V2, 0x041F, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MEMBER_POSTINGS, 0x0420, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_LAZY_GROUPS, 0x0421, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_KEY_PART_ROUTE, 0x0422, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_ABSORBED, 0x0423, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_OPT_DIR, 0x0424, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_LIST_CUBE, 0x0425, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_DELTA_JOURNAL, 0x0426, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE)
typedef enum SiftSectionTag
{
#define SIFT_SEC_TAG_ENUM(name, val, fl, minv, maxv, codecs) name = (val),
	SIFT_SECTION_REGISTRY(SIFT_SEC_TAG_ENUM)
#undef SIFT_SEC_TAG_ENUM
} SiftSectionTag;
static inline bool
sift_section_wire_spec(uint16 tag, SiftSectionWireSpec *out)
{
	switch (tag)
	{
#define SIFT_SEC_SPEC_CASE(name, val, fl, minv, maxv, codecs) \
		case name: \
			if (out != NULL) \
				*out = (SiftSectionWireSpec) {(val), (fl), (minv), (maxv), (codecs)}; \
			return true;
		SIFT_SECTION_REGISTRY(SIFT_SEC_SPEC_CASE)
#undef SIFT_SEC_SPEC_CASE
		default:
			return false;
	}
}
static inline bool
sift_section_allows_no_crc(uint16 tag)
{
	SiftSectionWireSpec spec;
	return sift_section_wire_spec(tag, &spec) && (spec.allowed_flags & SIFT_SEC_FLAG_NO_CRC) != 0;
}
static inline bool
sift_section_flags_allowed(uint16 tag, uint16 flags)
{
	SiftSectionWireSpec spec;
	if ((flags & ~SIFT_SEC_FLAG_KNOWN_MASK) != 0)
		return false;
	if (!sift_section_wire_spec(tag, &spec))
		return (flags & ~(SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE)) == 0;
	if ((flags & ~spec.allowed_flags) != 0)
		return false;
	if ((flags & SIFT_SEC_FLAG_COMPRESSED) && (flags & (SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_BLOCKED)))
		return false;
	return true;
}
typedef struct SiftSecDirEntry
{
	uint16		tag;			/* SiftSectionTag */
	uint16		flags;
	uint32		crc32c;			/* of the payload; 0 with SIFT_SEC_FLAG_NO_CRC */
	uint64		off;			/* in the stream (in the payload of the header page with SIFT_SEC_FLAG_INLINE) */
	uint64		len;
} SiftSecDirEntry;
StaticAssertDecl(sizeof(SiftSecDirEntry) == 24, "SiftSecDirEntry must be 24 bytes");
StaticAssertDecl(offsetof(SiftSecDirEntry, tag) == 0, "SiftSecDirEntry.tag at offset 0");
StaticAssertDecl(offsetof(SiftSecDirEntry, flags) == 2, "SiftSecDirEntry.flags at offset 2");
StaticAssertDecl(offsetof(SiftSecDirEntry, crc32c) == 4, "SiftSecDirEntry.crc32c at offset 4");
StaticAssertDecl(offsetof(SiftSecDirEntry, off) == 8, "SiftSecDirEntry.off at offset 8");
StaticAssertDecl(offsetof(SiftSecDirEntry, len) == 16, "SiftSecDirEntry.len at offset 16");
typedef struct SiftSecBlockHdr
{
	uint32		magic;
	uint16		version;
	uint16		alg;
	uint32		block_size;
	uint32		nblocks;
	uint64		raw_len;
	uint32		dir_crc32c;
	uint32		reserved;
} SiftSecBlockHdr;
StaticAssertDecl(sizeof(SiftSecBlockHdr) == 32, "SiftSecBlockHdr must be 32 bytes");
typedef struct SiftSecBlockDesc
{
	uint64		off;			/* byte offset from start of section payload */
	uint32		comp_len;
	uint32		raw_len;
	uint32		crc32c;			/* CRC32C of stored block bytes */
	uint16		alg;			/* SIFT_CC_ALG_NONE, SIFT_CC_ALG_LZ4, or SIFT_CC_ALG_ZSTD */
	uint16		flags;
} SiftSecBlockDesc;
StaticAssertDecl(sizeof(SiftSecBlockDesc) == 24, "SiftSecBlockDesc must be 24 bytes");
#define SIFT_PART_FLAG_UNFROZEN	(UINT32_C(1) << 0)	/* some inserter is not frozen: SEC_VERS holds the transactions of the granules that are not of one transaction and command */
#define SIFT_PART_FLAG_SCOPE	(UINT32_C(1) << 1)
#define SIFT_PART_FLAG_L0_MICRO	(UINT32_C(1) << 4)	/* level 0 only */
#define SIFT_PART_FLAG_BUILT	SIFT_PART_FLAG_L0_MICRO	/* level 1 and up: written whole by CREATE INDEX, a compaction does not merge it with its neighbours by count */
#define SIFT_PART_FLAG_TIME_HOT	(UINT32_C(1) << 5)	/* output of the hot side of a compaction: every row of it is newer than the hot watermark */
#define SIFT_PART_FLAG_TIME_COLD (UINT32_C(1) << 6)	/* output of the cold side: the rows older than the watermark (late arrivals, history) */
#define SIFT_PART_FLAG_HAS_TIME0 (UINT32_C(1) << 7)	/* SiftPartDesc.time_min[0] and time_max[0] are valid */
#define SIFT_PART_FLAG_HAS_TIME1 (UINT32_C(1) << 8)	/* SiftPartDesc.time_min[1] and time_max[1] are valid */
#define SIFT_PART_FLAG_HAS_TIME(slot) ((slot) == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1)
#define SIFT_PART_FLAG_ALL_VISIBLE (UINT32_C(1) << 9)	/* every inserter of the part is frozen or known committed: that it is older than a snapshot says it is there for it */
#define SIFT_PART_FLAG_DV_SETTLED (UINT32_C(1) << 10)	/* every deleter of the deletion vector is committed (SIFT_DV_FLAG_ALL_SETTLED): its rows are dead for the snapshots past dv_max_xid */
#define SIFT_PART_FLAG_PACKED_SLOT (UINT32_C(1) << 11)	/* of the descriptor only: the part is a slot of a SIFT_PT_PACKED_PART page, the slot index in bits 12..15 */
#define SIFT_PART_PACK_SLOT_SHIFT 12
#define SIFT_PART_PACK_SLOT_MASK (UINT32_C(0xF) << SIFT_PART_PACK_SLOT_SHIFT)
StaticAssertDecl((SIFT_PART_FLAG_PACKED_SLOT | SIFT_PART_PACK_SLOT_MASK) <= PG_UINT16_MAX, "SiftPartDesc.flags bits must fit uint16");
typedef struct SiftPartHeaderData
{
	uint32		magic;
	uint16		version;
	uint16		nsec;
	uint32		crc32c;
	uint32		flags;
	uint64		part_gen;
	uint32		part_id;
	uint16		level;
	uint16		ncols;
	uint64		nrows;
	uint64		stream_bytes;
	uint32		ngranules;
	uint32		granule_rows;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	uint32		total_extents;
	uint32		ninline_extents;
	BlockNumber extlist_blk;
	uint32		inline_meta_off;
	uint32		inline_meta_len;
	uint32		secdir_off;
	uint32		extents_off;
	uint32		fmt21_flags;	/* Format 2.1 per-part capability bits (SIFT_PART_F21_*); 0 in Format 2.0 parts */
} SiftPartHeaderData;
StaticAssertDecl(sizeof(SiftPartHeaderData) == 104, "SiftPartHeaderData must be 104 bytes");
StaticAssertDecl(offsetof(SiftPartHeaderData, magic) == 0, "SiftPartHeaderData.magic at offset 0");
StaticAssertDecl(offsetof(SiftPartHeaderData, version) == 4, "SiftPartHeaderData.version at offset 4");
StaticAssertDecl(offsetof(SiftPartHeaderData, crc32c) == 8, "SiftPartHeaderData.crc32c at offset 8");
StaticAssertDecl(offsetof(SiftPartHeaderData, part_gen) == 16, "SiftPartHeaderData.part_gen at offset 16");
StaticAssertDecl(offsetof(SiftPartHeaderData, fmt21_flags) == 100, "SiftPartHeaderData.fmt21_flags at offset 100");
typedef void (*SiftSecFill) (void *arg, uint64 off, uint64 n, char *out);
typedef struct SiftSecInput
{
	uint16		tag;
	uint16		flags;			/* REQUIRED, COMPRESSED, NO_CRC */
	const void *data;
	uint64		len;
	bool		inline_in_header;
	SiftSecFill fill;
	void	   *fill_arg;
} SiftSecInput;
typedef struct SiftPartAdmission
{
	uint64		started;
	bool		(*before_write) (Relation rel, uint64 bytes, void *arg);
	void	   *arg;
} SiftPartAdmission;
typedef struct SiftPartWriteOut SiftPartWriteOut;
typedef struct SiftPartIn
{
	uint32		part_id;
	uint64		part_gen;
	uint16		level;
	uint16		ncols;
	uint32		flags;
	uint64		nrows;
	uint32		ngranules;
	uint32		granule_rows;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	const SiftSecInput *sections;
	int			nsections;
	int			inline_extent_cap;	/* the extents kept in the header page; < 0: as many as fit */
	uint32		max_extent_blocks;	/* the most blocks one extent of the stream takes; 0: the largest class */
	bool		bulk_tail;		/* the pages of the stream past the end of the file are written with smgr_bulk_write (core/ffi.h): a part that is written once, whole, by one backend */
	uint32		fmt21_flags;	/* Format 2.1 per-part capability bits (SIFT_PART_F21_*); 0 for default */
	const SiftPartAdmission *admission;
	bool		compress_sections;
	SiftPartWriteOut *write_out;
} SiftPartIn;
static inline void
sift_part_desc_set_exact_mask(SiftPartDesc *d, const void *exc_data, uint64 exc_len, bool has_exc)
{
	uint64		mask = UINT64_MAX;
	sift_phase_visit(sift_resource_id(col_wire_build, exact_mask_visits, count));
	if (!has_exc)
	{
		d->variant_exact_mask = mask;
		d->section_flags |= SIFT_PART_DESC_EXACT_MASK;
		return;
	}
	d->section_flags |= SIFT_PART_DESC_VARIANT_EXC;
	if (exc_data == NULL || exc_len % 16 != 0)
	{
		d->section_flags &= ~SIFT_PART_DESC_EXACT_MASK;
		d->variant_exact_mask = 0;
		return;
	}
	for (uint64 off = 0; off < exc_len; off += 16)
	{
		uint16		col;
		memcpy(&col, (const char *) exc_data + off + 4, sizeof(col));
		if (col < 64)
			mask &= ~(UINT64_C(1) << col);
	}
	d->variant_exact_mask = mask;
	d->section_flags |= SIFT_PART_DESC_EXACT_MASK;
}
extern void sift_part_prefer_extents(Relation rel, const SiftExtent *ext, int n);
extern void sift_part_release_preferred(Relation rel);
#define sift_part_take_preferred_page ((bool (*)(Relation rel, BlockNumber *blk)) sift_vtbl_f2_storage_host_pg[270])
extern SiftPartDesc sift_part_write(Relation rel, const SiftPartIn *in);
#define SIFT_PACKED_MAX_SLOTS		16
#define SIFT_COMPACT_FLOOR_BYTES	(256 * 1024)
#define SIFT_COMPACT_SMALL_MIN		2
StaticAssertDecl(SIFT_COMPACT_SMALL_MIN <= SIFT_PARTENTRY_SMALL_L1_MAX, "the manifest summary counts enough small L1 parts");
typedef struct SiftPackedSlot
{
	uint64		part_gen;
	uint32		part_id;
	uint16		off;			/* from SiftPageGetData(page), MAXALIGNed */
	uint16		len;
} SiftPackedSlot;
typedef struct SiftPackedPageData
{
	uint32		magic;
	uint16		version;
	uint16		nslots;
	uint32		crc32c;			/* at SIFT_PAGE_CRC_OFF */
	uint16		used_end;
	uint16		reserved;
	SiftPackedSlot slots[SIFT_PACKED_MAX_SLOTS];
} SiftPackedPageData;
StaticAssertDecl(sizeof(SiftPackedSlot) == 16, "SiftPackedSlot must be 16 bytes");
StaticAssertDecl(offsetof(SiftPackedPageData, crc32c) == SIFT_PAGE_CRC_OFF, "SiftPackedPageData.crc32c must sit at SIFT_PAGE_CRC_OFF");
StaticAssertDecl(sizeof(SiftPackedPageData) == 272, "SiftPackedPageData must be 272 bytes");
typedef struct SiftPartReadPage
{
	const struct SiftPart *part;
	BlockNumber block;
	char		data[BLCKSZ];
} SiftPartReadPage;
typedef struct SiftPart
{
	SiftPartHeaderData hdr;
	struct SiftF2PartPin *pin;
	SiftSecDirEntry *secdir;
	SiftExtent *extents;
	uint64	   *pagestart;		/* the first page of the stream in each extent */
	BlockNumber header_blk;
	BlockNumber *extlist_pages;
	int			nextlist_pages;
	char	   *inline_payload;	/* the payload area of the header page (the bytes of the slot of a packed part), for the sections kept in it */
	uint32		inline_len;		/* the bytes of inline_payload in use */
	bool		is_packed;
	uint8		pack_slot;
	struct SiftTierRemote *remote;	/* a part in object storage (SIFT_PART_EXT_REMOTE): the stream is read from the object; there are no extents */
	struct SiftWidePart *wide;		/* Format 2.1 wide column-stream direct part (SIFT_PART_F21_WIDE): per-column files, zero data extents */
	struct SiftPartDicts *dicts;	/* SEC_DICTS directory and loaded entries */
	void	   *key_marks;		/* SEC_KEY_MARKS opened (col/f2/marks.c), once key_marks_read; NULL: the part has none */
	bool		key_marks_read;
	bool		read_uncached;
	struct PartAux *aux;
	SiftPartReadPage *read_page;
	uint8		read_page_mask;
	struct SiftSecDecoded *decoded;
	void	  **zone_cache;			/* cached SEC_ZONES slices per physical column, in part's MemoryContext */
	SiftIoMode	io_mode;		/* how the reads that span pages are streamed: SIFT_IOS_FULL_SEQ unless the opener (a compaction) says otherwise */
} SiftPart;
static inline void
sift_part_set_read_page(SiftPart *part, SiftPartReadPage *rp, uint8 mask)
{
	part->read_page = rp;
	part->read_page_mask = rp != NULL ? mask : 0;
}
#define sift_part_open ((SiftPart *(*)(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id)) sift_vtbl_f2_storage_host_pg[262])
#define sift_part_in_memory ((SiftPart *(*)(Relation rel, const SiftPartIn *in, SiftPartDesc *d)) sift_vtbl_f2_storage_host_pg[260])
#define sift_part_open_desc ((SiftPart *(*)(Relation rel, const SiftPartDesc *d, uint32 part_id)) sift_vtbl_f2_storage_host_pg[263])
struct SiftByteRange;
extern void sift_tier_host_open(Relation rel, const SiftPartDesc *d, char **image, uint32 *image_len, struct SiftTierRemote **remote);
extern void sift_tier_host_read(Relation rel, struct SiftTierRemote *remote, uint64 off, uint64 len, void *dst);
extern char *sift_pack_read(Relation rel, const SiftPackedSlot *slot, const char *bytes, uint32 *len);
#define sift_part_page_block ((BlockNumber (*)(const SiftPart *part, uint64 page)) sift_vtbl_f2_storage_host_pg[264])
extern const SiftSecDirEntry *sift_part_section(const SiftPart *part, uint16 tag);
extern void *sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len);
extern void sift_part_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst);
extern uint64 sift_part_section_length(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec);
extern void sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst);
typedef struct SiftByteRange
{
	uint64		off;
	uint32		len;
	uint32		dst_off;
} SiftByteRange;
extern void sift_part_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, SiftIoMode mode);
extern SiftExtent *sift_part_blocks(const SiftPart *part, int *n);
typedef struct SiftPartBuf
{
	char	   *data;
	uint64		len;
	uint64		cap;
} SiftPartBuf;
static inline void
sift_part_buf_reserve(SiftPartBuf *b, uint64 extra)
{
	if (b->len + extra > b->cap)
	{
		uint64		grown = b->cap <= (UINT64CONST(1) << 20) ? Max(b->cap * 2, UINT64CONST(1024)) :
			(b->cap > UINT64_MAX - b->cap / 2 ? UINT64_MAX : b->cap + b->cap / 2);
		b->cap = Max(grown, b->len + extra);
		/* check-memory: allow a part section or wide granule built across 1 GiB */
		b->data = b->data != NULL ? repalloc_huge(b->data, b->cap) : MemoryContextAllocHuge(CurrentMemoryContext, b->cap);
	}
}
static inline void
sift_part_buf_append(SiftPartBuf *b, const void *src, uint64 n)
{
	if (n == 0)
		return;
	sift_part_buf_reserve(b, n);
	memcpy(b->data + b->len, src, n);
	b->len += n;
}
static inline void
sift_part_buf_zero(SiftPartBuf *b, uint64 n)
{
	if (n == 0)
		return;
	sift_part_buf_reserve(b, n);
	memset(b->data + b->len, 0, n);
	b->len += n;
}
static inline void
sift_part_buf_pad8(SiftPartBuf *b)
{
	uint32		pad = (8 - (uint32) (b->len & 7)) & 7;
	if (pad != 0)
		sift_part_buf_zero(b, pad);
}
static inline void
sift_part_buf_free(SiftPartBuf *b)
{
	if (b->data != NULL)
		pfree(b->data);
	*b = (SiftPartBuf) {0};
}
#endif /* SIFT_COL_META_H */
