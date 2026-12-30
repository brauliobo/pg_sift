#ifndef SIFT_META_H
#define SIFT_META_H
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_manifest[])(void);
#include "core/host.h"
#include "core/sift.h"
#include "core/pg.h"
#include "core/span.h"
#include "common/hashfn.h"
#include "storage/relfilelocator.h"
#define SIFT_FSM_BLKNO			1
typedef enum SiftAmKind
{
	SIFT_AM_BM25 = 1,
	SIFT_AM_COL = 2,
	SIFT_AM_TABLE = 3,
	SIFT_AM_PROJ = 5,
	SIFT_AM_PREAGG = 6,
	SIFT_AM_SCOPE = 7
} SiftAmKind;
static inline bool
sift_am_is_derived(SiftAmKind am)
{
	return am >= SIFT_AM_PROJ && am <= SIFT_AM_SCOPE;
}
#define SIFT_DERIVED_LINK_MAGIC 0x444C4E4BU
typedef enum SiftDerivedState
{
	SIFT_DERIVED_BUILDING = 1,
	SIFT_DERIVED_READY,
	SIFT_DERIVED_DETACHED,
	SIFT_DERIVED_STALE
} SiftDerivedState;
typedef enum SiftDerivedLinkMode
{
	SIFT_DERIVED_PART_1TO1 = 1,
	SIFT_DERIVED_MULTI_GEN,
	SIFT_DERIVED_GRANULE_LINKS
} SiftDerivedLinkMode;
typedef struct SiftDerivedLinkHeader
{
	RelFileNumber base_relnumber;
	Oid         base_spc_oid;
	uint32      base_schema_hash;
	uint32      spec_hash;
	uint8       derived_state;
	uint8       link_mode;
	uint8       global_derived_bytes[6];
	uint64      synced_base_manifest_version;
	uint64      total_linked_rows;
	uint64      total_derived_bytes;
} SiftDerivedLinkHeader;
#define SIFT_DERIVED_GRANULE_PAYLOAD (UINT32_C(1) << 4)
#define SIFT_DERIVED_UNSETTLED_DV (UINT32_C(1) << 6)
#define SIFT_DERIVED_PAYLOAD_SLICE (UINT32_C(1) << 13)	/* logical granule sub-range of a shared immutable physical payload */
typedef struct SiftDerivedLinkEntry
{
	uint64      src_gen;
	uint64      derived_gen;
	uint64      src_dv_gen;
	uint32      src_ndead;
	uint32      flags;
} SiftDerivedLinkEntry;
StaticAssertDecl(sizeof(SiftDerivedLinkHeader) == 48, "derived link header is 48 bytes");
StaticAssertDecl(offsetof(SiftDerivedLinkHeader, base_relnumber) == 0, "SiftDerivedLinkHeader.base_relnumber at offset 0");
StaticAssertDecl(offsetof(SiftDerivedLinkHeader, synced_base_manifest_version) == 24, "SiftDerivedLinkHeader.synced_base_manifest_version at offset 24");
StaticAssertDecl(sizeof(SiftDerivedLinkEntry) == 32, "derived link entry is 32 bytes");
StaticAssertDecl(offsetof(SiftDerivedLinkEntry, src_gen) == 0, "SiftDerivedLinkEntry.src_gen at offset 0");
StaticAssertDecl(offsetof(SiftDerivedLinkEntry, derived_gen) == 8, "SiftDerivedLinkEntry.derived_gen at offset 8");
StaticAssertDecl(offsetof(SiftDerivedLinkEntry, flags) == 28, "SiftDerivedLinkEntry.flags at offset 28");
#ifdef SIFT_TESTING
extern bool sift_test_legacy_part_tail;
#endif
#define SIFT_F21_PREAGG_GRANULE_DIR	(UINT64CONST(1) << 17)
#define SIFT_COMPAT_PACK_OWNERS		(UINT64CONST(1) << 23)
#define SIFT_F23_DV_V2				(UINT64CONST(1) << 27)
#define SIFT_F23_EXC_CLASS			(UINT64CONST(1) << 28)	/* RESERVED: rc8 treats bit 28 as supported; never reuse */
#define SIFT_F23_DERIVED_DIR_V3		(UINT64CONST(1) << 30)
#define SIFT_F23_BLOCK_SECTIONS		(UINT64CONST(1) << 36)	/* RESERVED: rc8 treats bit 36 as supported; never reuse */
#define SIFT_F24_CAP_BASE_BIT		37
#define SIFT_F24_DERIVED_PAYLOAD_SLICES	(UINT64CONST(1) << 37)
#define SIFT_F24_BLOCKED_SECTIONS	(UINT64CONST(1) << 38)
#define SIFT_F24_COMPACT_VERS		(UINT64CONST(1) << 39)
#define SIFT_F24_LDEP_V2			(UINT64CONST(1) << 40)
#define SIFT_F24_SMP2				(UINT64CONST(1) << 41)
#define SIFT_F24_REVERSE_DEP_POSTINGS	(UINT64CONST(1) << 42)
#define SIFT_F24_CUBE_FAMILY_META	(UINT64CONST(1) << 43)
#define SIFT_F24_LOGICAL_LINEAGE	(UINT64CONST(1) << 44)
#define SIFT_F24_CONTRIB_TREE		(UINT64CONST(1) << 45)
#define SIFT_F24_SOA_PAG2			(UINT64CONST(1) << 46)
#define SIFT_F24_PAG2_COMPACT		(UINT64CONST(1) << 47)
#define SIFT_F24_DERIVED_DIAGNOSTICS (UINT64CONST(1) << 48)
#define SIFT_F24_REMOTE_OBJECT_V2	(UINT64CONST(1) << 49)
#define SIFT_F24_MERGEABLE_STATS	(UINT64CONST(1) << 50)
#define SIFT_F24_FSM_STRUCT_HEAD	(UINT64CONST(1) << 51)
#define SIFT_F24_PREAGG_CELL_COUNTS	(UINT64CONST(1) << 52)
#define SIFT_F24_PLANNER_COST_SYNOPSIS (UINT64CONST(1) << 53)
#define SIFT_F24_SCOPE_ABSORBED		(UINT64CONST(1) << 54)	/* the summary of a scope leaves out deleted rows it records and counts the column delta cells its optional trailer records, which a reader must not subtract or patch in again (col/f2/cube/absorbed.h) */
#define SIFT_F24_COMPAT_MASK		(SIFT_F24_DERIVED_PAYLOAD_SLICES | SIFT_F24_BLOCKED_SECTIONS | SIFT_F24_COMPACT_VERS | SIFT_F24_LDEP_V2 | SIFT_F24_SMP2 | SIFT_F24_REVERSE_DEP_POSTINGS | SIFT_F24_CUBE_FAMILY_META | SIFT_F24_LOGICAL_LINEAGE | SIFT_F24_CONTRIB_TREE | SIFT_F24_SOA_PAG2 | SIFT_F24_PAG2_COMPACT | SIFT_F24_DERIVED_DIAGNOSTICS | SIFT_F24_REMOTE_OBJECT_V2 | SIFT_F24_MERGEABLE_STATS | SIFT_F24_FSM_STRUCT_HEAD | SIFT_F24_PREAGG_CELL_COUNTS | SIFT_F24_PLANNER_COST_SYNOPSIS | SIFT_F24_SCOPE_ABSORBED)
#define SIFT_F25_CAP_BASE_BIT		55
#define SIFT_F25_PAG2_SEEK			(UINT64CONST(1) << 55)	/* PAG2 v9 sparse-entity seek directory, 64-cell micro-blocks, and 64-bit lead-key Bloom */
#define SIFT_F25_SCOPE_OPT_SPLIT	(UINT64CONST(1) << 56)	/* SCT2 opt-split + OptStream v2 separated directory (SEC_SCOPE_OPT_DIR) and <= 64 KiB opt sub-chunks */
#define SIFT_F25_SUBGRAN_MARKS		(UINT64CONST(1) << 57)	/* SEC_KEY_MARKS v2 sub-granule marks + framed sift_col chunks + SEC_TIME_DAYMASK */
#define SIFT_F25_COL_LINEAGE_DIGEST	(UINT64CONST(1) << 58)	/* SEC_TRANSFORM_EVENT v2 per-granule attnum_bloom + per-column content digests */
#define SIFT_F25_DERIVED_EPOCH_TREE	(UINT64CONST(1) << 59)	/* DerivedRootV4 CoW B-tree EpochTree + 48 B normalized physical-part slice records */
#define SIFT_F25_COL_SYNOPSIS		(UINT64CONST(1) << 60)	/* optional Block 0 planner cardinality synopsis for sift_col / sift_table (col/f2/agg/ffi.h) */
#define SIFT_F25_SCOPE_SYNOPSIS		(UINT64CONST(1) << 61)	/* optional Block 0 planner summary synopsis for sift_scope (col/f2/scope/chunk_tree.h) */
#define SIFT_META_TAIL_SYNOPSIS_MASK (SIFT_F24_PLANNER_COST_SYNOPSIS | SIFT_F25_COL_SYNOPSIS | SIFT_F25_SCOPE_SYNOPSIS)
#define SIFT_COMPAT_EXT_WORD		(UINT64CONST(1) << 63)	/* RESERVED: extended capability word */
#define SIFT_F25_COMPAT_MASK		(SIFT_F25_PAG2_SEEK | SIFT_F25_SCOPE_OPT_SPLIT | SIFT_F25_SUBGRAN_MARKS | SIFT_F25_COL_LINEAGE_DIGEST | SIFT_F25_DERIVED_EPOCH_TREE | SIFT_F25_COL_SYNOPSIS | SIFT_F25_SCOPE_SYNOPSIS)
StaticAssertDecl(SIFT_F23_EXC_CLASS == (UINT64CONST(1) << 28), "bit 28 is permanently reserved");
StaticAssertDecl(SIFT_F23_BLOCK_SECTIONS == (UINT64CONST(1) << 36), "bit 36 is permanently reserved");
StaticAssertDecl(SIFT_F24_CAP_BASE_BIT == 37, "Format 2.4 capability bits must start at bit 37");
StaticAssertDecl((SIFT_F24_COMPAT_MASK & ((UINT64CONST(1) << SIFT_F24_CAP_BASE_BIT) - 1)) == 0,
				 "Format 2.4 capability bits must be >= SIFT_F24_CAP_BASE_BIT");
StaticAssertDecl(SIFT_F25_CAP_BASE_BIT == 55, "Format 2.5 capability bits must start at bit 55");
StaticAssertDecl(SIFT_F25_COL_LINEAGE_DIGEST == (UINT64CONST(1) << 58), "SIFT_F25_COL_LINEAGE_DIGEST must be bit 58");
StaticAssertDecl(SIFT_F25_DERIVED_EPOCH_TREE == (UINT64CONST(1) << 59), "SIFT_F25_DERIVED_EPOCH_TREE is bit 59");
StaticAssertDecl((SIFT_F25_COMPAT_MASK & ((UINT64CONST(1) << SIFT_F25_CAP_BASE_BIT) - 1)) == 0,
				 "Format 2.5 capability bits must be >= SIFT_F25_CAP_BASE_BIT");
StaticAssertDecl((SIFT_F25_COMPAT_MASK & SIFT_COMPAT_EXT_WORD) == 0,
				 "bit 63 is permanently reserved as SIFT_COMPAT_EXT_WORD");
#define SIFT_ROCOMPAT_TTL			(UINT64CONST(1) << 4)	/* writers and compaction must enforce the time to live (set only while the relation has one) */
#define SIFT_META_FLAG_QUARANTINED	(UINT32_C(1) << 0)
typedef struct SiftMetaCommon
{
	uint32		magic;
	uint16		format_major;
	uint16		format_minor;
	uint16		am_kind;		/* SiftAmKind */
	uint16		struct_size;	/* the bytes of the metapage struct that follows the page header */
	uint32		crc32c;			/* over [offsetof(compat_flags), struct_size) */
	uint64		compat_flags;
	uint64		ro_compat_flags;
} SiftMetaCommon;
StaticAssertDecl(sizeof(SiftMetaCommon) == 32, "SiftMetaCommon must be 32 bytes");
StaticAssertDecl(offsetof(SiftMetaCommon, format_major) == 4, "format_major stays where the metapage of major 1 has it");
extern uint32 sift_crc32c(const void *data, Size len);
extern void sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id);
#define SIFT_PART_ID_ANY	UINT32_MAX
extern void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id);
#define sift_standby_recycled_attach ((void (*)(void)) sift_vtbl_f2_storage_host_pg[368])
#define SIFT_PAGE_CRC_OFF		8
extern void sift_page_seal(Page page);
extern bool sift_page_sum_ok(const Page page);
extern bool sift_blk_share_now(Buffer buf);
extern bool sift_blk_locked_by_me(Buffer buf);
#define sift_blk_pin ((Buffer (*)(Relation rel, BlockNumber blk)) sift_vtbl_f2_storage_host_pg[2])
extern Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode);
extern Buffer sift_blk_new(Relation rel, BlockNumber blk);
extern void sift_blk_cover(Relation rel, const BlockNumber *blks, int n);
extern void sift_blk_extend_logged(Relation rel, BlockNumber nblocks);
extern bool sift_blk_covered(Relation rel, const BlockNumber *blks, int n);
#define sift_store_open_meta ((const SiftMetaCommon *(*)(Relation rel, Page page, SiftAmKind am, Size min_size, bool for_write)) sift_vtbl_f2_storage_host_pg[371])
extern void sift_xlog_done(SiftXlog *x);
#define sift_xlog_catch_release ((void (*)(SiftXlog *x, uint32 holdoff, Buffer extra)) sift_vtbl_f2_storage_host_pg[105])
typedef struct SiftNewPageLog SiftNewPageLog;
extern void sift_newlog_end(SiftNewPageLog *l);
#define sift_meta_seal ((void (*)(Page page, Size struct_size)) sift_vtbl_f2_storage_host_pg[253])
#define SIFT_F2_META_STATE_FLAGS_OFFSET 36
#define SIFT_F2_META_PREFIX_QUARANTINED (UINT32_C(1) << 0)
#define SIFT_PARTENTRY_HAS_COL_DELTA	(UINT32_C(1) << 5)
#define SIFT_COL_DELTA_ANCHOR_MAGIC		0x43444C41U		/* "CDLA" */
#define SIFT_COL_DELTA_ANCHOR_VER		1
#define SIFT_CDLA_DIRTY_TIME0			(UINT16_C(1) << 0)	/* the chain patches time_cols[0]: the time bounds of the partition's parts do not hold for it */
#define SIFT_CDLA_DIRTY_TIME1			(UINT16_C(1) << 1)
#define SIFT_CDLA_TID_ONLY				(UINT16_C(1) << 2)	/* the chain holds address changes only (SIFT_CD_ATT_TID_REMAP): no value of the index is patched, its summaries stay valid */
#define SIFT_CDLA_DIRTY_SCOPE			(UINT16_C(1) << 3)	/* the chain patches a leaf a scope summary of the index reads */
#define SIFT_CDLA_INDEXED_DIR			(UINT16_C(1) << 4)	/* delta_head_blkno points to SIFT_PT_COL_DELTA_DIR */
#define SIFT_CDLA_KNOWN					(SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1 | SIFT_CDLA_TID_ONLY | SIFT_CDLA_DIRTY_SCOPE | SIFT_CDLA_INDEXED_DIR)
typedef struct SiftColDeltaAnchor
{
	uint32		magic;
	uint16		version;
	uint16		npages;			/* pages of the chain; 0 with no chain */
	BlockNumber delta_head_blkno;	/* the newest page of the chain, InvalidBlockNumber with no chain */
	uint16		flags;			/* SIFT_CDLA_* */
	uint16		pad;
	FullTransactionId min_xid;	/* the oldest writer of the chain when its first page was made (the pages' own min_xid is exact) */
	FullTransactionId max_xid;	/* the newest writer as of the last commit of the manifest that changed the chain */
} SiftColDeltaAnchor;
StaticAssertDecl(sizeof(SiftColDeltaAnchor) == 32, "SiftColDeltaAnchor must be 32 bytes");
StaticAssertDecl(offsetof(SiftColDeltaAnchor, min_xid) == 16, "SiftColDeltaAnchor.min_xid must sit at byte 16");
typedef struct SiftTierRefV2
{
	uint64		root_off;		/* byte offset of the bounded metadata root in the object */
	uint32		root_len;		/* byte length of the metadata root (target <= 64 KiB) */
	uint32		root_crc32c;	/* CRC32C of the metadata root bytes */
	uint64		root_digest;	/* 64-bit digest prefix (first 8 bytes of SHA-256 of the metadata root) */
} SiftTierRefV2;
StaticAssertDecl(sizeof(SiftTierRefV2) == 24, "SiftTierRefV2 must be 24 bytes");
typedef struct SiftTierPartRef
{
	uint64		part_gen;
	uint32		part_id;		/* the partition the part is listed in */
	uint32		flags;			/* SIFT_TIER_* */
	uint64		byte_len;		/* bytes of the whole object */
	uint32		header_len;		/* the image of the part header page that follows the object header */
	uint32		stream_crc32c;	/* CRC32C of the whole object */
	uint64		obj_hash[2];	/* the first 128 bits of the SHA-256 of the whole object */
	uint32		policy_id;		/* sift.tier_policies */
	uint32		rel_number;		/* the relfilenumber the relation had when the object was put: the key of the object names it, so a rewrite that restarts the generations never overwrites it */
	TimestampTz tiered_at;
	TimestampTz expires_at;		/* 0: the part has no TTL deadline; with SIFT_TIER_DELETE_PENDING: when the object may be deleted */
	union
	{
		uint8		etag[24];	/* v1: the ETag the store returned, cut to 24 bytes, NUL padded */
		SiftTierRefV2 v2;		/* v2 (SIFT_TIER_OBJ_V2): bounded metadata root offset/length/digest for 1-GET cold open */
	};
} SiftTierPartRef;
StaticAssertDecl(sizeof(SiftTierPartRef) == 96, "SiftTierPartRef must be 96 bytes");
typedef struct SiftTierDirPageData
{
	uint32		magic;
	uint16		nentries;
	uint16		version;		/* SIFT_TIERDIR_VERSION */
	uint32		crc32c;
	BlockNumber next_blk;		/* the next SIFT_PT_TIERDIR page, or InvalidBlockNumber */
	uint64		manifest_version;
	uint64		tier_dir_gen;
	SiftTierPartRef refs[FLEXIBLE_ARRAY_MEMBER];
} SiftTierDirPageData;
StaticAssertDecl(offsetof(SiftTierDirPageData, refs) == 32, "SiftTierDirPageData header is 32 bytes");
StaticAssertDecl(offsetof(SiftTierDirPageData, crc32c) == SIFT_PAGE_CRC_OFF, "the checksum of the page sits where the metadata pages have it");
#define SIFT_TIERDIR_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftTierDirPageData, refs)) / sizeof(SiftTierPartRef))
StaticAssertDecl(SIFT_TIERDIR_CAP == 84, "a directory page holds 84 refs");
#define sift_tier_grace_us ((int64 (*)(void)) sift_vtbl_f2_storage_host_pg[397])
typedef enum SiftIoMode
{
	SIFT_IOS_FULL_SEQ,			/* the whole byte range of a part or section: sequential, a ring of its own when it is long */
	SIFT_IOS_MAINT_SEQ,			/* a compaction or a vacuum reads it: the same, maintenance look-ahead and the vacuum ring */
	SIFT_IOS_SELECTIVE			/* the chunks of some columns: blocks that jump, so the stream prefetches each one */
} SiftIoMode;
typedef struct SiftBlockReq
{
	BlockNumber blkno;
	uint32		logical_page;	/* the page of the stream it is, for the checks of the caller */
	uint32		slice_first;
	uint16		slice_count;
	uint16		tag;			/* the caller's: a granule slot, a term */
} SiftBlockReq;
StaticAssertDecl(sizeof(SiftBlockReq) == 16, "SiftBlockReq must be 16 bytes");
typedef struct SiftCopySlice
{
	uint16		page_off;		/* from SiftPageGetData(page) */
	uint16		len;
	uint32		dst_off;
} SiftCopySlice;
StaticAssertDecl(sizeof(SiftCopySlice) == 8, "SiftCopySlice must be 8 bytes");
typedef struct SiftIoBufMeta
{
	uint32		req_idx;		/* the request, or the logical page of a linear stream */
	BlockNumber blkno;
} SiftIoBufMeta;
typedef struct SiftExtentReadStream SiftExtentReadStream;
extern void sift_ios_begin_range(SiftExtentReadStream *ios, Relation rel, const SiftExtent *extents, const uint64 *pagestart, uint32 nextents, uint64 first_lpage, uint64 end_lpage,
								 SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode);
extern Buffer sift_ios_next(SiftExtentReadStream *ios, SiftIoBufMeta *meta);
extern void sift_ios_end(SiftExtentReadStream *ios);
#define sift_ios_exec_slices ((void (*)(Relation rel, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base, SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode)) sift_vtbl_f2_storage_manifest[103])
#define SIFT_WIDE_BLOCK_SIZE	65536U		/* 64 KB compressed block unit */
typedef struct SiftBlockCacheKey
{
	RelFileLocator locator;
	BlockNumber header_blk;		/* physical part header block: unique per live part */
	uint32		part_id;
	uint64		part_gen;
	uint32		stream_id;		/* 0..nchunks-1 for columns, SIFT_WIDE_STREAM_HDR for headers/meta */
	uint32		block_idx;		/* 64 KB block index inside the stream */
	bool		cacheable;		/* false for temp relations or ungenerated parts */
	bool		cache_put;		/* false for bulk/maintenance scans that should not pollute SHM */
} SiftBlockCacheKey;
typedef uint32 (*SiftBlockLoadFn) (void *arg, char *out_buf, uint32 out_cap);
extern void sift_ios_wide_read_block(const SiftBlockCacheKey *key, uint32 slice_off, uint32 slice_len, char *dst, SiftBlockLoadFn loader, void *loader_arg);
extern void sift_ios_wide_note_stream(void);
extern void sift_ios_wide_note_disk(uint64 bytes);
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_io_read_stream;
#endif
#define SIFT_FSM_NCLASSES		11
#define SIFT_FSM_META_SLAB		256				/* the most blocks of a metadata slab, the first one included */
#define SIFT_FSM_SPARSE_SCAN_MAX 64				/* list pages scanned per bounded sparse-repack invocation */
#define SIFT_FSM_SLAB_FIRST		8				/* the blocks of the first and of the second slab: each next one is twice as big, up to SIFT_FSM_META_SLAB, so that a small index reserves little */
#define SIFT_FSM_SLAB_GROWTH	5				/* the slabs that double: SIFT_FSM_SLAB_FIRST << SIFT_FSM_SLAB_GROWTH == SIFT_FSM_META_SLAB */
StaticAssertDecl((SIFT_FSM_SLAB_FIRST << SIFT_FSM_SLAB_GROWTH) == SIFT_FSM_META_SLAB, "the slabs grow to the largest");
typedef struct SiftFsmMetaPageData
{
	uint32		magic;
	uint16		version;
	uint8		window_first;
	uint8		window_target;
	uint32		crc32c;
	BlockNumber pool_lo;		/* the first block of the window of the last batch of metadata pages leased to a pool (core/shm/ffi.h); 0: none */
	BlockNumber class_head[SIFT_FSM_NCLASSES];			/* the head SIFT_PT_FSM_PAGE of the free extents of each class, or InvalidBlockNumber */
	uint32		class_free_extents[SIFT_FSM_NCLASSES];
	uint32		swept_start;	/* the life of the shared memory of the server that swept the orphans last, which a crash restart renews (core/f2/fsm/sweep.c); 0: never */
	uint32		meta_free_count;	/* free blocks over all slabs */
	BlockNumber quarantine_head;	/* first queue page, accepting new releases */
	BlockNumber quarantine_tail;	/* last page in list order */
	uint32		quarantine_extents;
	uint32		pool_mask;		/* a bit for each block of that window that the batch took: a page of it that nothing names belongs to a pool that a restart or a crash lost, and the orphan sweep frees it */
	uint64		quarantine_blocks;
} SiftFsmMetaPageData;
StaticAssertDecl(sizeof(SiftFsmMetaPageData) == 136, "SiftFsmMetaPageData must be 136 bytes");
typedef struct SiftFsmSlab
{
	BlockNumber start;
	uint32		nblocks;
	uint64		free[SIFT_FSM_META_SLAB / 64];
} SiftFsmSlab;
StaticAssertDecl(sizeof(SiftFsmSlab) == 40, "SiftFsmSlab must be 40 bytes");
typedef struct SiftFsmSlabTable
{
	uint32		nslabs;
	BlockNumber chain;			/* the next SIFT_PT_FSM_SLABS page of the chain (the first one in the root), 0: none (block 0 is the metapage) */
	SiftFsmSlab slab[FLEXIBLE_ARRAY_MEMBER];
} SiftFsmSlabTable;
#define SIFT_FSM_SLABS_OFF		sizeof(SiftFsmMetaPageData)
#define SIFT_FSM_WINDOW_CLASSES	3
typedef struct SiftFsmRootV2
{
	FullTransactionId quarantine_min_safexid;
	uint32		quarantine_min_count;
	BlockNumber window_prev[SIFT_FSM_WINDOW_CLASSES];
} SiftFsmRootV2;
StaticAssertDecl(sizeof(SiftFsmRootV2) == 24, "SiftFsmRootV2 must be 24 bytes");
typedef struct SiftFsmStructQueue
{
	uint64		struct_epoch;
	BlockNumber head;
	BlockNumber tail;
	uint32		extents;
	uint32		reserved;
	uint64		blocks;
} SiftFsmStructQueue;
StaticAssertDecl(sizeof(SiftFsmStructQueue) == 32, "SiftFsmStructQueue must be 32 bytes");
typedef struct SiftFsmStructFence
{
	uint64		epoch;
	XLogRecPtr	lsn;
} SiftFsmStructFence;
#define SIFT_FSM_STRUCT_FENCE_BYTES 16
StaticAssertDecl(sizeof(SiftFsmStructFence) == SIFT_FSM_STRUCT_FENCE_BYTES, "the structural replay fence is 16 bytes");
#define SIFT_FSM_SLAB_ARRAY_OFF (SIFT_FSM_SLABS_OFF + offsetof(SiftFsmSlabTable, slab))
#define SIFT_FSM_STAMP_OFF		(SIFT_PAGE_PAYLOAD - sizeof(uint64))
#define SIFT_FSM_ROOT_V2_OFF	(SIFT_FSM_STAMP_OFF - sizeof(SiftFsmRootV2))
#define SIFT_FSM_STRUCT_OFF		(SIFT_FSM_ROOT_V2_OFF - sizeof(SiftFsmStructQueue))
#define SIFT_FSM_STRUCT_FENCE_OFF (SIFT_FSM_STRUCT_OFF - SIFT_FSM_STRUCT_FENCE_BYTES)
#define SIFT_FSM_ROOT_SLABS		((SIFT_FSM_STRUCT_FENCE_OFF - SIFT_FSM_SLAB_ARRAY_OFF) / sizeof(SiftFsmSlab))
StaticAssertDecl(BLCKSZ != 8192 || SIFT_FSM_STRUCT_OFF == 8088, "the structural queue starts at byte 8088 of the allocator root payload");
StaticAssertDecl(BLCKSZ != 8192 || SIFT_FSM_ROOT_SLABS == 198, "the v3 root holds 198 slab descriptors");
StaticAssertDecl(BLCKSZ != 8192 || SIFT_FSM_ROOT_V2_OFF == 8120, "the v2 summary starts at byte 8120 of the allocator root payload");
typedef struct SiftFsmChainPageData
{
	uint32		magic;
	uint16		flags;
	uint16		pad;
	uint32		crc32c;
	uint32		pad2;
	SiftFsmSlabTable slabs;
} SiftFsmChainPageData;
StaticAssertDecl(offsetof(SiftFsmChainPageData, slabs) == 16, "SiftFsmChainPageData header is 16 bytes");
#define SIFT_FSM_CHAIN_SLABS	((SIFT_PAGE_PAYLOAD - offsetof(SiftFsmChainPageData, slabs.slab)) / sizeof(SiftFsmSlab))
typedef struct SiftFsmExtent
{
	BlockNumber start;
	uint32		nblocks;
	union
	{
		FullTransactionId safexid;
		uint64 retire_epoch;
	};
} SiftFsmExtent;
StaticAssertDecl(sizeof(SiftFsmExtent) == 16, "SiftFsmExtent must be 16 bytes");
typedef struct SiftFsmPageData
{
	uint32		magic;
	uint16		flags;			/* SIFT_FSM_PAGE_DEFERRED: a page of the queue */
	uint16		size_class;
	uint32		crc32c;
	uint32		nentries;
	BlockNumber next_blk;
	uint32		pad;			/* SIFT_FSM_CLASS_STRUCT_Q: logical head offset (nonzero gated on SIFT_F24_FSM_STRUCT_HEAD) */
	SiftFsmExtent ext[FLEXIBLE_ARRAY_MEMBER];
} SiftFsmPageData;
StaticAssertDecl(offsetof(SiftFsmPageData, ext) == 24, "SiftFsmPageData header is 24 bytes");
#define SIFT_FSM_PAGE_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftFsmPageData, ext)) / sizeof(SiftFsmExtent))
#define sift_fsm_alloc ((SiftExtent (*)(Relation rel, uint32 nblocks)) sift_vtbl_f2_storage_host_pg[210])
struct SiftBulkRun;
extern void sift_fsm_alloc_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out, struct SiftBulkRun **run_out);
extern bool sift_fsm_try_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out);
extern BlockNumber sift_fsm_alloc_meta_page(Relation rel);
#define sift_fsm_meta_pool_drain ((void (*)(Relation rel)) sift_vtbl_f2_storage_manifest[35])
extern void sift_fsm_release(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid);
#define sift_fsm_release_unpublished ((void (*)(Relation rel, SiftExtent *ext, int *n)) sift_vtbl_f2_storage_manifest[37])
extern void sift_fsm_release_unpublished_blocks(Relation rel, const BlockNumber *blocks, int *n);
extern void sift_fsm_release_unpublished_blocks_quiet(Relation rel, const BlockNumber *blocks, int *n);
extern void sift_fsm_release_blocks_quiet(Relation rel, const BlockNumber *blks, int n);
#define sift_fsm_reclaim ((uint64 (*)(Relation rel)) sift_vtbl_f2_storage_manifest[36])
#define sift_fsm_sweep_orphans ((uint64 (*)(Relation rel)) sift_vtbl_f2_storage_manifest[42])
extern void sift_fsm_mark_clean_init(Relation rel);
extern void sift_fsm_note_orphans(const RelFileLocator *loc);
extern void sift_fsm_track_alloc(Relation rel);
typedef struct SiftFsmStats
{
	uint64		class_blocks[SIFT_FSM_NCLASSES];
	uint32		class_extents[SIFT_FSM_NCLASSES];
	uint64		meta_free;
	uint64		meta_total;
	uint64		struct_pending_blocks;
	uint64		meta_idle;		/* the blocks of the slabs with no page in use that can be given back */
	uint64		quarantine_blocks;
	uint64		tail_blocks;	/* the free and queued blocks that end at the high-water mark: what a cut of the file can give back */
	uint32		quarantine_extents;
	uint32		pages;			/* blocks held by the lists themselves */
} SiftFsmStats;
extern SiftFsmStats sift_fsm_check(Relation rel);
typedef struct SiftFsmQuarantinePeek
{
	uint64		blocks;
	FullTransactionId min_safexid;	/* invalid: the queue has no valid safexid */
	FullTransactionId horizon;
	FullTransactionId standby_horizon;	/* effective standby lag horizon (matching reclaim.c) */
	FullTransactionId feedback_horizon;	/* invalid: no physical standby feedback xmin */
	uint64		struct_pending_blocks;
	bool		vacuum_reading;
	bool		struct_reader_blocked;
	bool		struct_replay_blocked;
} SiftFsmQuarantinePeek;
#include "core/ffi.h"
extern SiftFsmQuarantinePeek sift_fsm_quarantine_peek(Relation rel);
extern const char *sift_fsm_reclaim_blocker(Relation rel, const SiftFsmQuarantinePeek *p);
extern SiftShrinkBlock sift_fsm_tail_blocker(Relation rel);
extern SiftShrinkBlock sift_fsm_shrink_block(Relation rel, uint16 shrink_blocked);
extern uint64 sift_fsm_tail_blocks_fast(Relation rel, BlockNumber hw, BlockNumber nblocks);
#define SIFT_TAIL_SHRINK_MIN_BLOCKS	4
#define SIFT_TAIL_SHRINK_WAIT_MS	5
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_tail_wait_gate;	/* sift.test_tail_wait_gate */
#define SIFT_TAIL_WAIT_GATE() sift_test_hold(sift_test_tail_wait_gate)
#else
#define SIFT_TAIL_WAIT_GATE() ((void) 0)
#endif
typedef struct SiftTailCoarse
{
	uint64		reusable;
	uint64		quarantine;
	uint64		meta_free;		/* meta_free_count + popcount(pool_mask) */
	uint64		struct_pending;
	uint64		beyond_hw;		/* nblocks > hw ? nblocks - hw : 0 */
	uint64		total;			/* sum of the five above */
} SiftTailCoarse;
#define sift_fsm_tail_policy ((const char *(*)(void)) sift_vtbl_f2_storage_host_pg[212])
extern bool sift_fsm_tail_enough(uint64 blocks, BlockNumber total, bool relocated);
extern SiftTailCoarse sift_fsm_tail_coarse(Relation rel, BlockNumber hw, BlockNumber nblocks);
extern bool sift_fsm_tail_coarse_eligible(const SiftTailCoarse *coarse, BlockNumber hw, bool relocated);
extern uint64 sift_fsm_tail_pending_meta_blocks(Relation rel, BlockNumber end);
extern uint64 sift_fsm_suffix_blocks(Relation rel, BlockNumber nblocks, uint64 *matured);
extern bool sift_fsm_scanned_here(Relation rel);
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
#define sift_part_tail_read ((void (*)(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *out)) sift_vtbl_f2_storage_manifest[67])
#define sift_part_tail_read_ver ((bool (*)(Relation rel, const struct SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftPartTailView *out)) sift_vtbl_f2_storage_manifest[68])
struct SiftStructRead;
typedef bool (*SiftPlanPartMatch) (const struct SiftPartitionEntry *entry, void *arg);
extern SiftPartTailView *sift_plan_hydrate_tails(Relation rel, const struct SiftPlanSnapshot **plan_p, MemoryContext mcxt);
extern const struct SiftPlanSnapshot *sift_plan_hydrated_get_matching(Relation rel, MemoryContext mcxt, SiftPlanPartMatch match, void *arg);
extern void sift_plan_ensure_hydrated(Relation rel, const struct SiftPlanSnapshot **plan_p, MemoryContext mcxt);
#ifdef SIFT_TESTING
extern void sift_f2_note_plan_tail_hydration(const SiftPartTailView *tv);
#endif
extern void sift_part_tail_widen_l0_bounds(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *tv, const SiftL0Bounds *add);
#define SIFT_PARTDIR_MAX_LEVEL	3
#define SIFT_MANIFEST_TIME_COLS		2
#define SIFT_PARTENTRY_L1_SUMMARY	(UINT32_C(1) << 9)
#define SIFT_PARTENTRY_SMALL_L1_MAX	UINT32_C(3)	/* the small L1 parts (sift_part_small) are counted up to this */
#define SIFT_PARTENTRY_L1_HIGH_MASK	UINT32_C(0xffff0000)
typedef struct SiftManifestScopeRef
{
	uint16		scope_ord;		/* 0..SIFT_SCOPE_ORD_MAX */
	uint8		flags;			/* SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT or 0 */
	uint8		pad;
	BlockNumber header_blk;		/* the header page of the SIFT_PART_FLAG_SCOPE part, or InvalidBlockNumber */
	uint64		meta_gen;		/* part_gen of that part */
} SiftManifestScopeRef;
StaticAssertDecl(sizeof(SiftManifestScopeRef) == 16, "SiftManifestScopeRef is 16 bytes");
typedef struct SiftScopeDirPageData
{
	uint32		magic;
	uint16		nentries;
	uint16		flags;			/* reserved, 0 */
	uint32		crc32c;
	BlockNumber next_blk;		/* the next SIFT_PT_SCOPEDIR page, or InvalidBlockNumber */
	uint64		manifest_version;
	uint64		scope_dir_gen;
	SiftManifestScopeRef entries[FLEXIBLE_ARRAY_MEMBER];
} SiftScopeDirPageData;
StaticAssertDecl(offsetof(SiftScopeDirPageData, entries) == 32, "SiftScopeDirPageData header is 32 bytes");
typedef struct SiftChainStamp
{
	uint64		lsn;			/* sum of the page LSNs */
	uint64		count;			/* rows or records of the pages */
	uint32		pages;
	FullTransactionId max_xid;
} SiftChainStamp;
typedef struct SiftPartitionEntry
{
	uint64		part_id;
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint8		key_hi[SIFT_BOUND_BYTES];
	BlockNumber manifest_blk;	/* head of the PartList chain, or InvalidBlockNumber */
	uint32		nparts;
	uint64		manifest_gen;
	BlockNumber l0_slab_blk;
	BlockNumber pend_del_blk;
	uint32		flags;			/* SIFT_PARTENTRY_* */
	uint16		l1_count_low;	/* low bits of L1 count, or legacy hot part count */
	uint16		l0_count;
	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	int64		time_min[SIFT_MANIFEST_TIME_COLS];
	int64		time_max[SIFT_MANIFEST_TIME_COLS];
} SiftPartitionEntry;
StaticAssertDecl(sizeof(SiftPartitionEntry) == 192, "SiftPartitionEntry must be 192 bytes");
StaticAssertDecl(offsetof(SiftPartitionEntry, manifest_blk) == 88, "SiftPartitionEntry.manifest_blk at 88");
StaticAssertDecl(offsetof(SiftPartitionEntry, l0_slab_blk) == 104, "SiftPartitionEntry.l0_slab_blk at 104");
StaticAssertDecl(offsetof(SiftPartitionEntry, pend_del_blk) == 108, "SiftPartitionEntry.pend_del_blk at 108");
StaticAssertDecl(offsetof(SiftPartitionEntry, flags) == 112, "SiftPartitionEntry.flags at 112");
StaticAssertDecl(offsetof(SiftPartitionEntry, l1_count_low) == 116, "SiftPartitionEntry.l1_count_low at 116");
StaticAssertDecl(offsetof(SiftPartitionEntry, l0_count) == 118, "SiftPartitionEntry.l0_count at 118");
static inline bool
sift_partentry_has_l1_count(const SiftPartitionEntry *e)
{
	return (e->flags & SIFT_PARTENTRY_L1_SUMMARY) != 0;
}
static inline uint32
sift_partentry_l1_count(const SiftPartitionEntry *e)
{
	Assert(sift_partentry_has_l1_count(e));
	return (e->flags & SIFT_PARTENTRY_L1_HIGH_MASK) | e->l1_count_low;
}
static inline bool
sift_partentry_is_tail_backed(const SiftPartitionEntry *e)
{
	return (e->flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
}
typedef struct SiftPartDirKey
{
	BlockNumber child_blk;
	uint32		pack_count;	/* encoded candidate count, previously the subtree partition count */
	uint8		key_lo[SIFT_BOUND_BYTES];
	int64		time0_min;
	int64		time0_max;
} SiftPartDirKey;
StaticAssertDecl(sizeof(SiftPartDirKey) == 64, "SiftPartDirKey must be 64 bytes");
typedef struct SiftPartDirPageData
{
	uint32		magic;
	uint16		level;			/* 0: leaf (SiftPartitionEntry), 1..3: interior (SiftPartDirKey) */
	uint16		nentries;
	uint32		crc32c;
	uint32		pack_count;		/* sum of the candidate counts of the entries plus one, zero on old pages */
	uint64		manifest_version;
} SiftPartDirPageData;
StaticAssertDecl(sizeof(SiftPartDirPageData) == 24, "SiftPartDirPageData header is 24 bytes");
#define SIFT_PARTDIR_LEAF_CAP	((SIFT_PAGE_PAYLOAD - sizeof(SiftPartDirPageData)) / sizeof(SiftPartitionEntry))
#define SIFT_PARTDIR_INT_CAP	((SIFT_PAGE_PAYLOAD - sizeof(SiftPartDirPageData)) / sizeof(SiftPartDirKey))
#define SIFT_PART_EXT_REMOTE		(UINT8_C(1) << 0)	/* the payload lives in remote storage (the directory of SIFT_PT_TIERDIR); header_blk is InvalidBlockNumber while it is evicted */
#define SIFT_PART_EXT_SLAB			(UINT8_C(1) << 4)	/* of a descriptor made in memory, never stored: the micro-slab at header_blk of nrows rows, as a part a standby reads (col/f2/ffi.h) */
#define SIFT_PART_EXT_PREAGG		(UINT8_C(1) << 5)	/* the part carries SEC_PREAGG v2 cubes */
typedef struct SiftPartDesc
{
	uint64		part_gen;
	uint8		level;			/* 0: an L0 micro-part, 1 and up: compacted */
	uint8		ext_flags;		/* SIFT_PART_EXT_*: what the part carries or where it lives, beyond the flags of its header */
	uint16		flags;			/* the flags of the part header (col/part_format.h) */
	BlockNumber header_blk;
	BlockNumber dv_blk;			/* the deletion vector, or InvalidBlockNumber */
	uint32		dv_nblocks;
	uint64		dv_gen;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	FullTransactionId dv_max_xid;
	uint64		nrows;
	uint64		ndead;
	uint64		nbytes;
	uint8		key_lo[SIFT_BOUND_BYTES];	/* the least and the greatest sort key of the part */
	uint8		key_hi[SIFT_BOUND_BYTES];
	int64		time_min[SIFT_MANIFEST_TIME_COLS];	/* valid with SIFT_PART_FLAG_HAS_TIME0 / _TIME1 (col/part_format.h) */
	int64		time_max[SIFT_MANIFEST_TIME_COLS];
	uint64		tid_min;		/* the least and the greatest address of the rows of the part (SEC_TID_INDEX); tid_max 0: no envelope is known */
	uint64		tid_max;
	BlockNumber col_delta_blk;	/* the SIFT_PT_COL_DELTA chain of the part, or InvalidBlockNumber */
	uint32		col_delta_nblocks;
	uint64		col_delta_gen;
	uint32		ngranules;		/* 0 in an older manifest */
	uint32		section_flags;
	uint64		dv_nrows;		/* dead rows counted in dv_blk when SIFT_PART_DESC_DV_META */
	int64		dv_time_min;	/* time envelope of dead rows in dv_blk */
	int64		dv_time_max;
	uint64		variant_exact_mask; /* bit c (0..63): leaf c is direct and exact when SIFT_PART_DESC_EXACT_MASK */
	int64		member_min;		/* member range & 256-bit entity Bloom when SIFT_PART_DESC_MEMBER_BLOOM */
	int64		member_max;
	uint64		member_bloom[4];
} SiftPartDesc;
#define SIFT_PART_DESC_VARIANT_EXC (UINT32_C(1) << 1)
#define SIFT_PART_DESC_EXACT_MASK (UINT32_C(1) << 2)
#define SIFT_PARTLIST_DELTA_MAX_DEPTH 64
typedef struct SiftPartListDeltaHdr
{
	uint64		prev_gen;		/* manifest_gen of next_blk (0 when next_blk == InvalidBlockNumber) */
	uint16		delta_depth;	/* 1 for first delta over checkpoint, +1 per prepended delta */
	uint16		ndrop;			/* dropped part_gen count following this header */
	uint16		nadd;			/* added SiftPartDesc count following drops */
	uint16		nupdate;		/* updated SiftPartDesc count following adds */
	uint32		pad[4];
} SiftPartListDeltaHdr;
StaticAssertDecl(sizeof(SiftPartListDeltaHdr) == 32, "SiftPartListDeltaHdr must be 32 bytes");
StaticAssertDecl(sizeof(SiftPartDesc) == 312, "SiftPartDesc must be 312 bytes");
StaticAssertDecl(offsetof(SiftPartDesc, part_gen) == 0, "SiftPartDesc.part_gen at offset 0");
StaticAssertDecl(offsetof(SiftPartDesc, section_flags) == 228, "SiftPartDesc.section_flags at offset 228");
StaticAssertDecl(offsetof(SiftPartDesc, variant_exact_mask) == 256, "SiftPartDesc.variant_exact_mask at offset 256");
StaticAssertDecl(sizeof(((SiftPartDesc *) 0)->section_flags) == 4, "SiftPartDesc.section_flags must be 32 bits");
static inline bool
sift_part_tid_excludes(const SiftPartDesc *d, uint64 lo, uint64 hi)
{
	return d->tid_max != 0 && (d->tid_max < lo || d->tid_min > hi);
}
typedef struct SiftPartListPageData
{
	uint32		magic;
	uint16		nparts;
	uint16		flags;
	uint32		crc32c;
	BlockNumber next_blk;
	uint64		part_id;
	uint64		manifest_gen;
	SiftPartDesc parts[FLEXIBLE_ARRAY_MEMBER];
} SiftPartListPageData;
StaticAssertDecl(offsetof(SiftPartListPageData, parts) == 32, "SiftPartListPageData header is 32 bytes");
#define SIFT_PARTLIST_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftPartListPageData, parts) - sizeof(SiftColDeltaAnchor)) / sizeof(SiftPartDesc))
typedef struct SiftManifestEdit
{
	uint64		part_id;
	const uint8 *key_lo;
	const uint64 *drop_gens;
	int			ndrop;
	const SiftPartDesc *add_parts;
	int			nadd;
	uint32		key_sig;		/* the key the added parts are in (col/f2/ffi.h); 0 only for an index */
	const SiftPartDesc *update_parts;
	int			nupdate;
	const SiftPartDesc *expect_parts;	/* NULL, or nupdate descriptors as the caller read them under the partition lock: the commit fails when the manifest holds others */
	BlockNumber new_l0_slab_blk;
	uint32		new_l0_pages;
	uint64		new_l0_rows;
	bool		set_l0_slab;
	bool		set_l0_bounds;
	SiftL0Bounds new_l0_bounds;
	BlockNumber new_pend_del_blk;
	uint32		new_pend_del_pages;
	uint64		new_pend_del_recs;
	bool		set_pend_del;
	bool		relist;			/* the list of the partition is written again, whatever the edit changes: a page of it has to come down from the end of the file */
	bool		set_col_delta;	/* new_col_delta replaces the anchor of the partition's column delta chain; no chain (delta_head_blkno invalid) clears SIFT_PARTENTRY_HAS_COL_DELTA */
	SiftColDeltaAnchor new_col_delta;
	const SiftExtent *release;	/* the extents of the dropped parts and replaced deletion vectors, queued for reuse */
	int			nrelease;
	const BlockNumber *struct_release;	/* retired PartTail / CDDIR pages routed to structural reclaim (struct_q) */
	int			nstruct_release;
	const SiftManifestScopeRef *update_scopes;	/* swapped into the metapage by scope_ord in the same record */
	int			nupdate_scopes;
	const SiftManifestScopeRef *expect_scopes;	/* NULL, or nupdate_scopes refs that must match current scope dir (for online tail moves) */
	volatile bool *scope_applied;	/* if non-NULL with expect_scopes, set to whether every expected ref matched */
	volatile bool *committed;	/* if non-NULL, set to true as soon as WAL commit succeeds */
	bool		relist_scopes;	/* rewrite the scope directory chain in place even if refs are unchanged (for slab rehoming) */
	const SiftTierPartRef *set_tier;	/* added to the tier directory, or replacing the ref of their part_gen, in the same record */
	int			nset_tier;
	const uint64 *drop_tier_gens;	/* removed from the tier directory in the same record */
	int			ndrop_tier;
} SiftManifestEdit;
typedef struct SiftManifestRead
{
	SiftPartitionEntry *entries;
	int			n;
	int			pages;
	uint64		version;
	BlockNumber path_hi;
} SiftManifestRead;
typedef struct SiftManifestRoute
{
	SiftPartitionEntry entry;
	uint64		version;
} SiftManifestRoute;
typedef struct SiftRouteStats
{
	uint64		entries;
	uint64		descents;
	uint64		pages;
	uint64		misses;
	uint64		checks;
	uint64		moved;
	uint64		stages;
	uint64		deletes;
} SiftRouteStats;
extern SiftRouteStats sift_route_stats;
extern const SiftPartitionEntry *sift_manifest_route(Relation rel, SiftManifestRoute *route, const uint8 *key);
extern bool sift_manifest_route_check(Relation rel, uint64 part_id, const uint8 *lo, const uint8 *hi, SiftPartitionEntry *out);
#define sift_manifest_overlaps ((bool (*)(const uint8 *lo, const uint8 *hi, const uint8 *qlo, const uint8 *qhi)) sift_vtbl_f2_storage_host_pg[247])
typedef struct SiftManifestPublish
{
	LWLock	   *lock;
	uint32		holdoff;
} SiftManifestPublish;
extern SiftManifestPublish sift_manifest_publish_lock(Relation rel, LWLockMode mode);
extern void sift_manifest_publish_unlock(SiftManifestPublish publish);
typedef struct SiftStructRead
{
	Relation rel;
	Buffer meta;
	uint32 holdoff;
	struct SiftStructRead *outer;
} SiftStructRead;
#define sift_struct_read_begin ((void (*)(Relation rel, SiftStructRead *read)) sift_vtbl_f2_storage_host_pg[374])
#define sift_struct_read_lock ((void (*)(Relation rel, SiftStructRead *read)) sift_vtbl_f2_storage_host_pg[376])
#define sift_struct_read_end ((void (*)(SiftStructRead *read)) sift_vtbl_f2_storage_host_pg[375])
#define sift_struct_read_meta ((Buffer (*)(Relation rel)) sift_vtbl_f2_storage_host_pg[377])
struct SiftColMetaPageData;
extern SiftManifestRead sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi);
typedef bool (*SiftManifestMatch)(Relation rel, const SiftPartitionEntry *entry, void *arg);
extern bool sift_manifest_any_partition(Relation rel, SiftManifestMatch match, void *arg);
extern void sift_manifest_lock_part(Relation rel, uint64 *part_id, const uint8 **key_lo, SiftPartitionEntry *entry);
#define sift_manifest_find_key ((void (*)(Relation rel, const uint8 *key, SiftPartitionEntry *out)) sift_vtbl_f2_storage_manifest[58])
#define sift_manifest_find_entry_ver ((bool (*)(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out, uint64 *ver_out)) sift_vtbl_f2_storage_manifest[57])
extern SiftPartDesc *sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts);
#define sift_manifest_read_col_delta ((SiftColDeltaAnchor (*)(Relation rel, const SiftPartitionEntry *entry)) sift_vtbl_f2_storage_manifest[44])
#define sift_manifest_read_scopes ((SiftManifestScopeRef * (*)(Relation rel, const struct SiftColMetaPageData *meta, int *nscopes)) sift_vtbl_f2_storage_manifest[45])
#define sift_manifest_commit ((uint64 (*)(Relation rel, const SiftManifestEdit *edit)) sift_vtbl_f2_storage_host_pg[246])
#define sift_manifest_split ((uint64 (*)(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *split_key)) sift_vtbl_f2_storage_manifest[50])
#define sift_manifest_merge ((void (*)(Relation rel, uint64 keep_id, const uint8 *keep_lo, uint64 drop_id, const uint8 *drop_lo)) sift_vtbl_f2_storage_manifest[49])
#define sift_manifest_lock_pair ((void (*)(Relation rel, uint64 a, uint64 b, bool acquire)) sift_vtbl_f2_storage_manifest[59])
extern uint64 sift_manifest_new_gen(Relation rel, uint32 n);
#define sift_manifest_check ((uint64 (*)(Relation rel)) sift_vtbl_f2_storage_manifest[43])
#endif /* SIFT_META_H */
