#ifndef SIFT_COL_META_H
#define SIFT_COL_META_H

#include "core/host.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include "core/ffi.h"
#include "core/shm/ffi.h"
#include "core/runtime.h"
#include "postgres.h"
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

/* The blocks a fresh index starts with: the metapage, the root of the partition directory, the allocator root, the first metadata slab */
#define SIFT_FIRST_SLAB_BLKNO	2
#define SIFT_FIRST_SLAB_BLOCKS	8

/* What the registry of the manifests in shared memory (core/shm/ffi.h) keeps of a metapage */
extern SiftShmIndexMeta sift_col_meta_shm(const Relation rel, const SiftColMetaPageData *m);

/* The checks of the open (core/meta.h) plus those of the anchors: ERROR for a format of another major, SIFT_CORRUPT for a damaged page */

/* Block 0 read and checked, locked in the mode (SIFT_BUF_LOCK_SHARE or _EXCLUSIVE) */
extern Buffer sift_col_meta_lock(Relation rel, int lockmode);
extern uint64 sift_col_meta_recheck_version(Relation rel);

/* A copy of the metapage as of now, for a reader */
extern SiftColMetaPageData sift_col_meta_read(Relation rel);
extern bool sift_col_meta_read_now(Relation rel, SiftColMetaPageData *meta);
/* Per-planner Block 0 cache: avoids re-reading Block 0 across hooks within one planner() call */
extern void sift_col_meta_plan_cache_invalidate(const RelFileLocator *locator);

/* The parts of the relation may count the rows at the extremes of their pre-aggregate measures (SIFT_ROCOMPAT_PREAGG_EXTREMA) */
extern bool sift_col_meta_preagg_extrema(Relation rel);

/* Records that every pre-trigger dead row of the index has been probed against the heap for the given trigger witness */
extern void sift_col_meta_set_probed(Relation rel, uint32 witness, TransactionId xid);

extern void sift_col_meta_note_failure(Relation rel, const ErrorData *err);

extern void sift_col_meta_copy_inline(Page page, SiftPartitionEntry **inline_entries, int *n);
extern SiftColMetaPageData sift_col_meta_read_inline(Relation rel, SiftPartitionEntry **inline_entries, int *n);
extern SiftColMetaPageData sift_col_meta_read_tail(Relation rel, void *tail_buf, Size tail_cap, Size *tail_len_out);
extern SiftColMetaPageData sift_col_meta_read_tail_inline(Relation rel, SiftPartitionEntry **inline_entries, int *n,
														  void *tail_buf, Size tail_cap, Size *tail_len_out);

/*
 * Builds an index of format major 2 in the relation: block 0, the empty partition directory (one leaf), the allocator root and the first metadata slab in one record.
 * Whatever the relation held in those blocks is overwritten: the caller owns a new, empty relfilenode.
 */
extern void sift_col_meta_init(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);

/* The init fork of an unlogged index, with the same pages */
extern void sift_col_meta_init_fork(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);
/* The same pages written to a fork of a file the bulk writer reaches without a relation: a temporary table, which has no buffers of its own yet when its file is made */
extern void sift_col_meta_init_smgr(SMgrRelation srel, ForkNumber fork, bool use_wal, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);

/* Raises format_minor monotonically (e.g. 2.0 -> 2.1) and optionally sets Format 2.1 compat_flags in one WAL record without rewriting existing 2.0 parts */
extern void sift_col_meta_upgrade_minor(Relation rel, uint16 target_minor, uint64 add_compat_flags);
/* Progressively upgrades eligible Format 2.1-2.3 relations to 2.4 during routine maintenance when permitted by sift.format_write_ceiling */
extern void sift_col_meta_maybe_upgrade_24(Relation rel);

extern void sift_col_meta_tail_apply(Page page, uint64 set_flag, uint64 clear_mask,
									 void *wire, Size syn_bytes, Size crc_off, Size crc_from);

/* Strings copied into 256 KiB chunks: one allocation per chunk, not per string; a string over a quarter of a chunk gets a chunk of its own */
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

typedef struct SiftDefaultVal
{
	int16		attnum;
	uint8		kind;
	bool		isnull;
	int64		i;
	double		f;
	const uint8 *s;				/* STR: a copy the set of defaults owns */
	uint32		slen;
} SiftDefaultVal;

typedef struct SiftSchemaDefaults
{
	int			n;
	int			cap;
	SiftDefaultVal *e;			/* ascending attnum */
	int			ndropped;
	int			dropcap;
	int16	   *dropped;		/* ascending */
	uint64		values_bytes;
	uint32		stamp;			/* set by sift_defaults_encode and sift_defaults_decode */
} SiftSchemaDefaults;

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

/* A part a card view sampled: a part that moves keeps its generation, so its header block is part of what the view may open again */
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

static inline void
sift_plan_part_anchor(const SiftPlanPartList *pl, uint64 *first_gen, BlockNumber *first_blk, uint32 *total_parts)
{
	if (pl->nparts > 0 && *first_blk == InvalidBlockNumber)
	{
		*first_gen = pl->parts[0].part_gen;
		*first_blk = pl->parts[0].header_blk;
	}
	*total_parts += (uint32) pl->nparts;
}

extern const SiftPlanSnapshot *sift_plan_cache_get_meta(Relation rel, const SiftShmIndexMeta *meta, MemoryContext mcxt);
extern const SiftPlanSnapshot *sift_plan_cache_get(Relation rel, MemoryContext mcxt);
extern const SiftPlanSnapshot *sift_plan_cache_get_plan(Relation rel);
extern const SiftPlanSnapshot *sift_plan_hydrated_get(Relation rel, MemoryContext mcxt);
extern bool sift_plan_has_l0(Relation rel, const SiftPlanSnapshot **plan, MemoryContext mcxt);
extern SiftPlanTailStats sift_plan_tail_stats(Relation rel, const SiftPlanSnapshot **plan, MemoryContext mcxt);

/* The statistics of the snapshot's version of the manifest, kept with it: card_cx, made under the caller's context so an error frees it, is adopted by snap->cx; NULL stands for an index that has none to give */
extern bool sift_plan_card_built(const SiftPlanSnapshot *snap, uint32 schema_hash);
extern const struct SiftCardStatsView *sift_plan_card_get(const SiftPlanSnapshot *snap);
extern void sift_plan_card_put(const SiftPlanSnapshot *snap, struct SiftCardStatsView *view, MemoryContext card_cx,
							   uint32 schema_hash, const SiftPlanCardPart *sampled, int nsampled);

/* Decoded map_meas + dim layout cached per (scope_ord, meta_gen) in the plan snapshot */
struct SiftF2ScopeLayout;
struct SiftScopeBaseBins;
extern bool sift_plan_scope_map_get(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 *schema_hash,
									struct SiftScopeMapMeasures *out, struct SiftF2ScopeLayout *dims_out,
									bool *has_base_bins_out, struct SiftScopeBaseBins *base_bins_out);

/* Drops every snapshot nobody pins */
extern void sift_plan_cache_evict_all(void);

/* What a TRUNCATE of a table made in the transaction leaves: the file stays and its manifest versions start again, so a snapshot of it must not be taken for one of the new rows */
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

#endif	/* SIFT_COL_META_H */
