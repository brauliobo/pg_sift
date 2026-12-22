/*
 * col/col_meta.h - the metapage of a sift_col index and of a sift_table (format major 2): the anchors of the partition directory and of the allocator, the counters the
 * manifest commits keep, the anchors of the scope summary parts and the notes of the maintenance worker. Nothing of the BM25 metapage is in it.
 */
#ifndef SIFT_COL_META_H
#define SIFT_COL_META_H

#include "core/host.h"

#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include "core/f2/meta_prefix.h"
#include "core/meta_peek.h"
#include "core/shm/manifest.h"
#include "core/worker.h"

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
	uint64		key_order_change_gen;	/* sift_table: every part of this generation or above is in the key of active_key_order_hash (col/f2/key_sig.h) */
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

#define SIFT_OWNER_HEIGHT 4
#define SIFT_OWNER_LAYOUT 1
#define SIFT_OWNER_ROOT(m) ((SiftOwnerRoot *) ((char *) (m) + sizeof(SiftColMetaPageData)))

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

/*
 * The summary of a small index kept in block 0 after the struct (SIFT_ROCOMPAT_META_INLINE; struct_size and the checksum of the metapage cover it): the partition entries of an index of at most
 * SIFT_META_INLINE_MAX_PARTS partitions, written by the record of the commit that changed them, so a reader that has block 0 has the whole directory and reads no page of it. An index with more
 * partitions has none (inline_len 0), and so does one whose last commit did not see the whole directory.
 */
#define SIFT_META_INLINE_MAGIC		0x4D494E4CU		/* "MINL" */
#define SIFT_META_INLINE_VERSION	1
#define SIFT_META_INLINE_MAX_PARTS	16
#define SIFT_META_INLINE_PARTDIR	(UINT16_C(1) << 0)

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

/* What the registry of the manifests in shared memory (core/shm/manifest.h) keeps of a metapage */
extern SiftShmIndexMeta sift_col_meta_shm(const Relation rel, const SiftColMetaPageData *m);

/* The checks of the open (core/meta.h) plus those of the anchors: ERROR for a format of another major, SIFT_CORRUPT for a damaged page */

/* Block 0 read and checked, locked in the mode (BUFFER_LOCK_SHARE or _EXCLUSIVE) */
extern Buffer sift_col_meta_lock(Relation rel, int lockmode);
extern uint64 sift_col_meta_recheck_version(Relation rel);

/* A copy of the metapage as of now, for a reader */
extern SiftColMetaPageData sift_col_meta_read(Relation rel);
extern bool sift_col_meta_read_now(Relation rel, SiftColMetaPageData *meta);
/* Per-planner Block 0 cache: avoids re-reading Block 0 across hooks within one planner() call */
extern void sift_col_meta_plan_cache_invalidate(const RelFileLocator *locator);
extern bool sift_col_meta_plan_cache_peek(const RelFileLocator *locator, SiftMetaPeek *out);
extern void sift_col_meta_plan_cache_put_peek(const RelFileLocator *locator, SiftMetaPeek peek);
extern void sift_col_meta_plan_put_page(const RelFileLocator *locator, Page page);
extern bool sift_col_meta_plan_get_meta(const RelFileLocator *locator, SiftColMetaPageData *out);
extern bool sift_col_meta_plan_get_inline(const RelFileLocator *locator, SiftColMetaPageData *meta_out,
										  SiftPartitionEntry **inline_entries, int *n);

/* The parts of the relation may count the rows at the extremes of their pre-aggregate measures (SIFT_ROCOMPAT_PREAGG_EXTREMA) */
extern bool sift_col_meta_preagg_extrema(Relation rel);

/* Records (heard) or ends (!heard) the word of the build that every delete is told to the index: the identity of its trigger and its transaction; one generic WAL record */
extern void sift_col_meta_set_heard(Relation rel, bool heard, uint32 witness, TransactionId xid);
extern bool sift_col_meta_copies_trigger(Relation rel, Oid trigger);
extern void sift_col_meta_set_copy_trigger(Relation rel, Oid trigger);
extern void sift_f2_track_defer_seal(Relation index, uint32 witness, bool reindex);
/* Records that every pre-trigger dead row of the index has been probed against the heap for the given trigger witness */
extern void sift_col_meta_set_probed(Relation rel, uint32 witness, TransactionId xid);
extern bool sift_col_meta_try_heard(Relation rel, uint32 witness, TransactionId xid);
/* Current whole track_changes trigger witness on heap for index; false when trigger is missing or disabled */
typedef struct SiftTrackWitness
{
	uint32		id;
	TransactionId xmin;
} SiftTrackWitness;

extern bool sift_f2_track_trigger_witness(Relation heap, Relation index, SiftTrackWitness *witness);

/*
 * The note of a step of the maintenance or a VACUUM that ended well (when, the job, its time; the failures in a row cleared), and of one that failed (the failures, when, the SQLSTATE and the
 * message): what sift.status, sift.worker_state and sift.worker_history read. A burst step (a slab flush) notes at most every SIFT_META_OK_BURST_US while nothing failed, so a stream of them
 * writes no record of block 0 each
 */
#define SIFT_META_OK_BURST_US	(5 * USECS_PER_SEC)
extern void sift_col_meta_note_ok(Relation rel, SiftJob job, TimestampTz start, bool burst);
extern void sift_col_meta_note_failure(Relation rel, const ErrorData *err);

/* The metapage and the partition entries its inline summary keeps, in one read of block 0; *inline_entries is NULL, *n 0, when it keeps none */
extern const SiftPartitionEntry *sift_col_meta_inline(Page page);
extern void sift_col_meta_copy_inline(Page page, SiftPartitionEntry **inline_entries, int *n);
extern SiftColMetaPageData sift_col_meta_read_inline(Relation rel, SiftPartitionEntry **inline_entries, int *n);
extern SiftColMetaPageData sift_col_meta_read_tail(Relation rel, void *tail_buf, Size tail_cap, Size *tail_len_out);
extern SiftColMetaPageData sift_col_meta_read_tail_inline(Relation rel, SiftPartitionEntry **inline_entries, int *n,
														  void *tail_buf, Size tail_cap, Size *tail_len_out);

/* Puts the entries (at most SIFT_META_INLINE_MAX_PARTS, in key order) in the inline summary of the page being logged, or takes the summary away when n < 0 */
extern void sift_col_meta_set_inline(Page p0, const SiftPartitionEntry *ents, int n);

/*
 * Builds an index of format major 2 in the relation: block 0, the empty partition directory (one leaf), the allocator root and the first metadata slab in one record.
 * Whatever the relation held in those blocks is overwritten: the caller owns a new, empty relfilenode.
 */
extern void sift_col_meta_init(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);

/* The init fork of an unlogged index, with the same pages */
extern void sift_col_meta_init_fork(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);
/* The same pages written to a fork of a file the bulk writer reaches without a relation: a temporary table, which has no buffers of its own yet when its file is made */
extern void sift_col_meta_init_smgr(SMgrRelation srel, ForkNumber fork, bool use_wal, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags);

/* The hash of the leaves the parts were written for, as the leaves are named now (a renamed column): the parts are the same */
extern void sift_col_meta_set_schema_hash(Relation rel, uint32 schema_hash);

/* Raises format_minor monotonically (e.g. 2.0 -> 2.1) and optionally sets Format 2.1 compat_flags in one WAL record without rewriting existing 2.0 parts */
extern void sift_col_meta_upgrade_minor(Relation rel, uint16 target_minor, uint64 add_compat_flags);
/* Progressively upgrades eligible Format 2.1-2.3 relations to 2.4 during routine maintenance when permitted by sift.format_write_ceiling */
extern void sift_col_meta_maybe_upgrade_24(Relation rel);

/*
 * The metapage of an index a scan, an insert or a vacuum is about to use, as a copy in *out: an index of column format major 1 (pg_sift 5.x) is refused with
 * ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE and the hint to REINDEX it, a damaged page is SIFT_CORRUPT.
 */
extern const SiftColMetaPageData *sift_col_open_meta(Relation rel, SiftColMetaPageData *out);
extern void sift_col_meta_tail_apply(Page page, uint64 set_flag, uint64 clear_mask,
									 void *wire, Size syn_bytes, Size crc_off, Size crc_from);
extern bool sift_col_meta_tail_check_hdr(const SiftColMetaPageData *meta, uint64 flag,
										 const void *tail, Size tail_len, Size hdr_len, void *hdr_out);
static inline bool
sift_col_meta_derived_links_match(const SiftColMetaPageData *meta, uint64 link_gen, BlockNumber link_blk, uint32 nlinks)
{
	return link_gen == meta->derived_link_gen && link_blk == meta->derived_link_blk && nlinks == meta->nderived_links;
}
static inline bool
sift_col_meta_tail_crc_ok(const void *tail, Size tail_len, Size crc_from, uint32 expect_crc)
{
	return tail_len >= crc_from && sift_crc32c((const char *) tail + crc_from, tail_len - crc_from) == expect_crc;
}

#endif							/* SIFT_COL_META_H */
