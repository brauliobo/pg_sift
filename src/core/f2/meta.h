/*
 * core/meta.h - format major 2: the prefix every metapage starts with, its checksum and the one check that opens an index.
 *
 * Block 0 begins with SiftMetaCommon, then the payload of the access method (col/col_meta.h). The major version sits at the byte
 * offset of the metapage of major 1, so that the opener tells an index of the older format apart before it looks at anything that
 * moved: such an index is a version mismatch with a REINDEX (or VACUUM FULL) hint, never damage and never quarantined.
 * Every metadata page of format 2 carries a CRC32C of its payload; the pages are immutable once published (core/manifest.h).
 */
#ifndef SIFT_META_H
#define SIFT_META_H

#include "core/host.h"

#include "core/page.h"
#include "core/part_lock.h"
#include "core/sift.h"
#include "core/xlog.h"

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
#define SIFT_F25_COL_SYNOPSIS		(UINT64CONST(1) << 60)	/* optional Block 0 planner cardinality synopsis for sift_col / sift_table (col/f2/agg/synopsis.h) */
#define SIFT_F25_SCOPE_SYNOPSIS		(UINT64CONST(1) << 61)	/* optional Block 0 planner summary synopsis for sift_scope (col/f2/scope/plan_synopsis.h) */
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

#endif							/* SIFT_META_H */
