#ifndef SIFT_META_H
#define SIFT_META_H

#include "core/host.h"
#include "core/page.h"
#include "core/pg.h"
#include "core/sift.h"
#include "core/xlog.h"
#include "common/hashfn.h"
#include "storage/relfilelocator.h"
#include "core/extent.h"

#define SIFT_FSM_BLKNO			1

typedef enum SiftAmKind
{
	SIFT_AM_BM25 = 1,
	SIFT_AM_COL = 2,
	SIFT_AM_TABLE = 3,
	/* 4 is retired and never written */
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
/*
 * Format 2.4 required-to-read capability bits MUST be allocated starting at
 * SIFT_F24_CAP_BASE_BIT (bit 37). Bits 28 and 36 remain permanently reserved
 * because rc8 treats them as supported.
 */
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
/*
 * Format 2.5 required-to-read capability bits MUST be allocated starting at
 * SIFT_F25_CAP_BASE_BIT (bit 55). Bit 63 is permanently reserved as
 * SIFT_COMPAT_EXT_WORD for a future extended capability word.
 */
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

/* bit 3 is retired (Format 2.0 secondary projections) */
#define SIFT_ROCOMPAT_TTL			(UINT64CONST(1) << 4)	/* writers and compaction must enforce the time to live (set only while the relation has one) */

/* SiftColMetaPageData.state_flags: states, not format */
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

/* The page as format 2 lays it out: type, generation and partition in the special space, nothing else set */
extern void sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id);

/* ERROR (SIFT_CORRUPT) unless the page is laid out as a page of the index and carries exactly this type, generation and partition */
/* Any partition: a part keeps the number of the partition it was written for when a merge of partitions moves it to the other, and the generation says which part it is */
#define SIFT_PART_ID_ANY	UINT32_MAX

extern void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id);

/* On a standby, whether a block that failed its checks is one replay recycled under the reader (a retry) rather than damage; stamp: its page LSN, or sift_col_delta_anchor_stamp where no page is at hand */
extern void sift_standby_recycled_attach(void);

/*
 * Every other page of format 2 starts with a 32-bit magic, two 16-bit words and then its CRC32C (at SIFT_PAGE_CRC_OFF): the sum is of the payload bytes from after the field
 * to pd_lower. Sealed when the page is built or changed, checked when it is read.
 */
#define SIFT_PAGE_CRC_OFF		8
extern void sift_page_seal(Page page);
extern bool sift_page_sum_ok(const Page page);

/* The block of a relation read or overwritten for a record of generic WAL: an exclusively locked buffer; sift_blk_new extends the relation to the block when it is past its end and zeroes it */
extern bool sift_blk_share_now(Buffer buf);
extern bool sift_blk_locked_by_me(Buffer buf);
extern Buffer sift_blk_pin(Relation rel, BlockNumber blk);
extern Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode);
extern Buffer sift_blk_new(Relation rel, BlockNumber blk);
/* The relation reaches the highest of the blocks (extended with zeroed pages where it ends before): a later sift_blk_new of them, under a lock that excludes extension, only reads */
extern void sift_blk_cover(Relation rel, const BlockNumber *blks, int n);
/* Extend the relation with zeroed pages to nblocks and WAL-log the last page so standbys extend to match */
extern void sift_blk_extend_logged(Relation rel, BlockNumber nblocks);
/* Whether the relation already reaches every one of the blocks */
extern bool sift_blk_covered(Relation rel, const BlockNumber *blks, int n);

/*
 * The one open of an index: checks the page is block 0 of format 2 and returns its metapage (in the page). The order is fixed: magic, then the major
 * version (ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE with a REINDEX or VACUUM FULL hint for any other major), then the sizes, the checksum and the feature bits.
 * for_write also refuses a read-only compatible bit this build does not know.
 */
extern const SiftMetaCommon *sift_store_open_meta(Relation rel, Page page, SiftAmKind am, Size min_size, bool for_write);

/* Logs the record of x and unlocks and releases every buffer it registered */
extern void sift_xlog_done(SiftXlog *x);

/*
 * The PG_CATCH of a record: errfinish() zeroed InterruptHoldoffCount, and the content lock of each shared buffer of x and of extra (InvalidBuffer: none) gives back one when it is released;
 * holdoff is the count before the first of them was taken. x lives where a longjmp keeps it (not a local of the function of the PG_TRY that changes it after the setjmp).
 */
extern void sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra);

/* The new pages of one write (a chain of list pages), each a full image, logged up to MAX_GENERIC_XLOG_PAGES to a record: nothing names them before the change that publishes them */
typedef struct SiftNewPageLog
{
	Relation	index;
	SiftXlog	x;
} SiftNewPageLog;

extern void sift_newlog_end(SiftNewPageLog *l);

/* Sets struct_size, pd_lower and the checksum of a metapage whose struct was changed in the working copy of a record */
extern void sift_meta_seal(Page page, Size struct_size);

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

static inline SiftColDeltaAnchor
sift_col_delta_anchor_none(void)
{
	return (SiftColDeltaAnchor) {
		.magic = SIFT_COL_DELTA_ANCHOR_MAGIC,.version = SIFT_COL_DELTA_ANCHOR_VER,.delta_head_blkno = InvalidBlockNumber,
	};
}

static inline bool
sift_col_delta_anchor_has_chain(const SiftColDeltaAnchor *a)
{
	return a->delta_head_blkno != InvalidBlockNumber;
}

/* The anchor as a page holds it is what a build of this format wrote: its magic, its version and a chain that is either whole or absent */
static inline bool
sift_col_delta_anchor_sane(const SiftColDeltaAnchor *a)
{
	return a->magic == SIFT_COL_DELTA_ANCHOR_MAGIC && a->version == SIFT_COL_DELTA_ANCHOR_VER && a->pad == 0 &&
		(a->flags & ~SIFT_CDLA_KNOWN) == 0 &&
		(sift_col_delta_anchor_has_chain(a) ? a->npages >= 1 : a->npages == 0);
}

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

/* One page of the directory: refs in ascending part_gen; the next page of the chain follows them (same header layout as SiftScopeDirPageData) */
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

/* How long the object of a part that left the relation stays in the store, and with it every object a rewrite of the relation left: a standby that replays the change, or a recovery, may read it */
extern int64 sift_tier_grace_us(void);

/* The refs in ascending part_gen without duplicates, every flag known and every byte_len and header_len set: NULL, else the first fault */

typedef enum SiftIoMode
{
	SIFT_IOS_FULL_SEQ,			/* the whole byte range of a part or section: sequential, a ring of its own when it is long */
	SIFT_IOS_MAINT_SEQ,			/* a compaction or a vacuum reads it: the same, maintenance look-ahead and the vacuum ring */
	SIFT_IOS_SELECTIVE			/* the chunks of some columns: blocks that jump, so the stream prefetches each one */
} SiftIoMode;

/* One block to read and what is copied out of it: slices [slice_first, slice_first + slice_count) of the caller's table */
typedef struct SiftBlockReq
{
	BlockNumber blkno;
	uint32		logical_page;	/* the page of the stream it is, for the checks of the caller */
	uint32		slice_first;
	uint16		slice_count;
	uint16		tag;			/* the caller's: a granule slot, a term */
} SiftBlockReq;

StaticAssertDecl(sizeof(SiftBlockReq) == 16, "SiftBlockReq must be 16 bytes");

/* A run of bytes of a delivered page and where it goes in the caller's buffer */
typedef struct SiftCopySlice
{
	uint16		page_off;		/* from SiftPageGetData(page) */
	uint16		len;
	uint32		dst_off;
} SiftCopySlice;

StaticAssertDecl(sizeof(SiftCopySlice) == 8, "SiftCopySlice must be 8 bytes");

/* Carried with each buffer by the stream: which request it answers */
typedef struct SiftIoBufMeta
{
	uint32		req_idx;		/* the request, or the logical page of a linear stream */
	BlockNumber blkno;
} SiftIoBufMeta;

typedef struct SiftExtentReadStream
{
	Relation	rel;
	SiftPageType expect_type;
	uint64		expect_gen;
	uint32		expect_part_id;

	BufferAccessStrategy bas;
	bool		paced;			/* a read of the maintenance (SIFT_IOS_MAINT_SEQ): each page is charged to the pacer of a paced worker (core/maint/maint.h) */
	struct ReadStream *stream;	/* NULL: every block is read at once, in the order the callback would give them */

	const SiftExtent *extents;	/* a linear stream: the logical pages [cur_lpage, end_lpage) of extents laid one after the other, pagestart[i] the first page of extent i */
	const uint64 *pagestart;
	uint32		nextents;
	uint32		ext_cursor;
	uint64		cur_lpage;
	uint64		end_lpage;

	const SiftBlockReq *reqs;	/* a block-list stream: the blocks in the order of reqs */
	uint32		nreqs;
	uint32		req_cursor;
} SiftExtentReadStream;

/* A linear stream over the logical pages [first_lpage, end_lpage) of the extents of a part */
extern void sift_ios_begin_range(SiftExtentReadStream *ios, Relation rel, const SiftExtent *extents, const uint64 *pagestart, uint32 nextents, uint64 first_lpage, uint64 end_lpage,
								 SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode);

/* The next block, share-locked and checked; InvalidBuffer at the end. The caller releases it (UnlockReleaseBuffer) before it asks for the next one */
extern Buffer sift_ios_next(SiftExtentReadStream *ios, SiftIoBufMeta *meta);

extern void sift_ios_end(SiftExtentReadStream *ios);

/* Every request of reqs read once and its slices copied to dst_base + dst_off */
extern void sift_ios_exec_slices(Relation rel, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base, SiftPageType expect_type, uint64 expect_gen,
								 uint32 expect_part_id, SiftIoMode mode);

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

/* Populates out_buf (up to out_cap bytes) with the uncompressed block payload; returns raw bytes loaded */
typedef uint32 (*SiftBlockLoadFn) (void *arg, char *out_buf, uint32 out_cap);

extern void sift_ios_wide_read_block(const SiftBlockCacheKey *key, uint32 slice_off, uint32 slice_len, char *dst,
									 SiftBlockLoadFn loader, void *loader_arg);
extern void sift_ios_wide_note_stream(void);
extern void sift_ios_wide_note_disk(uint64 bytes);

#ifdef SIFT_TESTING
/* sift.test_io_read_stream: off, every block is read with ReadBuffer in the order a stream would ask for it (the answers are the same) */
extern PGDLLIMPORT bool sift_test_io_read_stream;
#endif

#endif	/* SIFT_META_H */
