/*
 * core/f1/page.h - on-disk payloads for the legacy directory store.
 * Changing the layout requires a SIFT_FORMAT_MAJOR or _MINOR bump.
 */
#ifndef SIFT_F1_PAGE_H
#define SIFT_F1_PAGE_H

#include "core/host.h"

#include "core/extent.h"
#include "core/page.h"
#include "core/range.h"
#include "core/sift.h"

#define SIFT_DIRECTORY_BLKNO	1
#define SIFT_MAINT_LOCK_BLKNO	0	/* LockPage() target for maintenance */
#define SIFT_ACTIVE_LOCK_BLKNO	2	/* LockPage() target serializing active segment changes */
#define SIFT_WORKER_LOCK_BLKNO	3	/* LockPage() target held by the maintenance worker of the index */
#define SIFT_LOAD_LOCK_BLKNO	5	/* LockPage() target: a load whose segments are written and not yet in the directory shares it, the orphan sweep tries for it exclusive */
#define SIFT_KEYSTORE_MERGE_LOCK_BLKNO	6	/* LockPage() target of a shared value store: the one session that merges its runs, tried and skipped when held (the members of a lock group share it: page locks do not conflict inside a group) */
#define SIFT_MERGE_WORKER_LOCK_BLKNO	7	/* LockPage() target held by the merge worker of a BM25 index, apart from SIFT_WORKER_LOCK_BLKNO of its promotion worker, so that a promotion never waits for a merge */

/*
 * Metapage (block 0). The failure note and the analyzer configuration at its end need no format minor: a build that does not know it keeps the page as it is (pd_lower
 * stops short of it, so the note reads as zeros), one that knows it extends pd_lower when it first writes the note.
 */
/* The stamps of the metapage (col/scope/scope.h, the floor of a scope index): 4 scopes of at most 3 journals; the layout is that of SiftConnStamp (col/api/meta.h) */
#define SIFT_META_STAMPS		12
#define SIFT_META_SCOPES		4

typedef struct SiftMetaStamp
{
	uint64		lineage;
	uint32		xmin;
	uint32		reserved;
} SiftMetaStamp;

/*
 * The reads of the server that maintenance weighs against a step of its own: one sum for the write buffer open now, one for the tombstone log, each for the generation of the segment it was paid to,
 * and the scans of a key-cut index, for the weighing of the merge of its overlays (generation 1: the count lasts as long as the index)
 */
#define SIFT_META_READS			3
#define SIFT_READ_WBUF			0
#define SIFT_READ_MARKS			1
#define SIFT_READ_SCANS			2

typedef struct SiftMetaReads
{
	uint64		gen;			/* the segment generation the sum is for; 0: none. A generation is never reused, and a newer one starts the sum again */
	uint64		paid;
} SiftMetaReads;

typedef struct SiftMetaPageData
{
	uint32		magic;
	uint16		format_major;
	uint16		format_minor;
	float4		k1;				/* options snapshot at build time */
	float4		b;
	uint32		analyzer_hash;
	uint32		flags;			/* bits 0-7: failed maintenance steps in a row (backoff); older indexes: 0 */
	uint64		next_gen;		/* next segment generation */
	uint64		ndocs;			/* totals over immutable segments */
	uint64		sum_dl;
	BlockNumber freelist_head;	/* SIFT_PT_FREELIST chain or InvalidBlockNumber */
	BlockNumber high_water;		/* blocks allocated: the file ends here, truncation lowers it (P7) */
	TimestampTz maint_requested_at; /* async maintenance dedup */
	/* The note on the last failed background step (sift.workers). Pages written before it end at maint_failed_at: store.c reads them with the note zero */
	TimestampTz maint_failed_at;	/* 0: no note */
	uint32		maint_errcode;		/* the SQLSTATE, packed by MAKE_SQLSTATE */
	char		maint_errmsg[SIFT_MAINT_ERRMSG_LEN];	/* NUL-terminated, cut to fit */
	/* The text search configuration of the stemmer option, as given at build time, "" for the built-in analyzers; pd_lower covers it like the note */
	char		analyzer_config[SIFT_TSCONFIG_BYTES];
	/* The floor of the stamps of a scope index: for each scope its journals' stamps (lineage 0: none), the oldest journal position its scope entries and its rows with no entry are exact as of; pd_lower covers it once one is set */
	SiftMetaStamp scope_floor[SIFT_META_STAMPS];
	/* What the reads of the server paid, for each scope, on top of the filled read, for the pairs changed since its floor, in instructions (col/f1/scope/paid.c); zero again in the switch that moves the floor */
	uint64		scope_paid[SIFT_META_SCOPES];
	/* What the reads of the server paid for what maintenance would spare them, for the segment generation each was paid under (core/reads.c): the open write buffer's rows decoded, the instructions of the tombstone log's marks, and the scans of the index */
	SiftMetaReads reads[SIFT_META_READS];
	/* What the workers did last (sift.workers, sift.col_space): when and how long the last background step that ended well ran and which job it was (core/worker.h), the failures counted for good (the backoff counts the ones in a row), and the last shrink of the file with why the next one is blocked */
	TimestampTz maint_ok_at;	/* 0: none */
	TimestampTz last_shrink;	/* 0: none */
	uint32		failures_total;
	uint32		maint_ok_ms;
	uint16		maint_ok_job;	/* SiftJob */
	uint16		shrink_blocked;	/* SiftShrinkBlock: why the last VACUUM left the file longer than the shrink target */
	uint32		inserted;		/* sift_col: the records of the write buffers promoted so far, modulo 2^32 (the word was reserved, 0 before: a library that does not know it leaves it as it is) */
} SiftMetaPageData;

#define SIFT_META_FAILURES_MASK	0xFF
/* flags bit 8, set by sift_store_init_meta (the build of a sift index, BM25) from 5.0 on: a word over 255 bytes is stored as a prefix and a hash (3.3's rule). An earlier build leaves it clear, which does not say it cut a word */
#define SIFT_META_LONG_WORDS	0x00000100
/* flags bit 11 (matches SIFT_F21_BM25_64BIT = 1 << 11): Format 2.1 64-bit BM25 segments, 128-doc BMW, FST dict, inline wbuf positions; persisted on block 0 so legacy 1.9/2.0 indexes stay strictly 1.9 regardless of session GUC */
#define SIFT_META_BM25_64BIT	0x00000800
StaticAssertDecl(SIFT_META_BM25_64BIT == (UINT32_C(1) << 11), "SIFT_META_BM25_64BIT must match SIFT_F21_BM25_64BIT bit 11");
/* The bytes of a metapage of a build without the note and the configuration */
#define SIFT_META_BASE_SIZE		offsetof(SiftMetaPageData, maint_failed_at)
/* The bytes of a metapage that name its format, which every format major starts with */
#define SIFT_META_FORMAT_SIZE	(offsetof(SiftMetaPageData, format_minor) + sizeof(uint16))
/* Does the metapage hold a byte past its base, so that pd_lower must cover all of the struct: whatever the tail holds, a field of a later build included, the log carries only what pd_lower covers */
static inline bool
sift_meta_extended(const SiftMetaPageData *meta)
{
	const char *tail = (const char *) meta + SIFT_META_BASE_SIZE;

	for (size_t i = 0; i < sizeof(SiftMetaPageData) - SIFT_META_BASE_SIZE; i++)
		if (tail[i] != 0)
			return true;
	return false;
}

/* Segment directory (block 1) */
typedef enum SiftSegKind
{
	SIFT_SEG_IMMUTABLE = 1,
	SIFT_SEG_WBUF_OPEN,
	SIFT_SEG_WBUF_SEALED,
	SIFT_SEG_TOMB,				/* the tombstone log of a heap sift_col index (core/f1/tomb/tomb.h): a lane chain that is no write buffer */
	SIFT_SEG_VALRUN				/* a run of values of a scope key store (col/keystore/run.c): reserved = epoch, sum_dl = first code, ndocs = values */
} SiftSegKind;

#define SIFT_SEG_DIRTY	0x0001	/* some liveness bit cleared */
#define SIFT_SEG_POSITIONS 0x0002	/* written with word positions (SIFT_TERM_POS terms) */
#define SIFT_SEG_ROOTS	0x0004	/* a column segment whose documents were shredded with a string root stored as the overflow of every column below it, as an array root always was (shred.c): a column that tests doc ? 'k' is told a string document from an object without the key. No format minor: the bytes are the same, a reader that does not know the flag reads a string root as a missing key, and a merge by it drops the flag */
#define SIFT_SEG_SCOPE	0x0008	/* a scope segment of a sift_col index with the reloption scope (col/scope/scope.h): a key-cut segment whose rows are the fact rows replicated once per scope key; the entity readers skip it. Column format minor 45, so that an older library refuses the index */
extern PGDLLIMPORT bool sift_test_wbuf_narrow;	/* testing: BM25 write buffers are opened in format 0 */
#define SIFT_SEG_ROOTS_NOW (sift_test_no_roots ? 0 : SIFT_SEG_ROOTS)
#define SIFT_SEG_KEYED	0x0800	/* a column segment whose units are cut by the range of the declared key; a segment written as column format minor 17 has no flag and is keyed too (sift_cseg_keyed) */
#define SIFT_SEG_BYTID	0x0010	/* a keyed column segment cut by TID range (the floor's units, sift.col_unit_floor): its units follow each other in the order of the TIDs. No format minor: a reader that does not know the flag reads it as keyed */
#define SIFT_SEG_BYKEY	0x0020	/* a keyed column segment cut by the range of a key: its units follow each other in the order of that key and each spans the heap. Neither flag: a keyed segment written before them, whose cut is the index's as far as anyone knows. Without SIFT_SEG_CUTREC the leaves are not recorded */
#define SIFT_SEG_CUTREC	0x0080	/* with SIFT_SEG_BYKEY: the segment records the leaves it is cut by after its schema, before its stamps (col/f1/seg/int.h SEG_CUT_MAGIC). No format minor: a reader that does not know the flag parses the schema from its start and the stamps from the end of the section, and never looks at the record */
#define SIFT_SEG_LSTATS	0x1000	/* a column segment with the leaf statistics block after its last section; no format minor: a reader that does not know the flag does not look there */
#define SIFT_SEG_NET	0x2000	/* a column segment with the pre-aggregates of its dirty units net of their dead rows after the leaf statistics, in whole pages at the end of the stream, the last 16 bytes of which say where they start (col/f1/seg/net.c); no format minor: a reader that does not know the flag does not look there */
#define SIFT_SEG_XSTAMP	0x4000	/* a segment of a heap sift_col index with track_changes whose entries were all inserted by transactions that committed before the xid in reserved (sift_seg_xstamp): a snapshot whose xmin is not below it sees every inserter as committed and finished; not with SIFT_SEG_VERS */
#define SIFT_SEG_XPENDING	0x0040	/* like SIFT_SEG_XSTAMP, but some of the transactions that inserted an entry had not finished when the segment was written: reserved = the xid before which all the others committed, pad = the latest of those that had not, sum_dl = a bit for each of them (col/f1/xstamp.h). Reads treat the segment as unstamped; maintenance turns it into a SIFT_SEG_XSTAMP segment once they have all committed. Never with SIFT_SEG_SCOPE (pad is its ordinal) */
#define SIFT_SEG_UNIT	0x8000	/* a one-unit generation written by the unit_rewrite method of 4.1 and earlier, which is gone: merge, rewrite and the overlay still keep its allocation boundary */
#define SIFT_SEG_VERS	0x0400	/* a column segment with unfrozen rows: reserved = the smallest xid (docs/COL-TAM.md section 7); cleared when the rows are frozen */

typedef struct SiftSegEntry
{
	uint64		gen;
	uint8		kind;			/* SiftSegKind */
	uint8		format;			/* segment format minor */
	uint16		flags;
	BlockNumber header_blk;		/* SEGHEADER or WBUFHEADER */
	uint32		sb_lo;			/* SB range covered (inclusive) */
	uint32		sb_hi;
	uint32		reserved;		/* immutable: the owner's tag; write buffer of sift_col: the leaves that hold an overflow value (col/f1/wbuf.h); sum_dl of such a buffer: those that hold a JSON null */
	uint32		pad;			/* 0: the alignment hole of ndocs, named so that an initializer zeroes it and a copy carries it into the page; a scope segment (SIFT_SEG_SCOPE) holds the ordinal of its scope, one with SIFT_SEG_XPENDING its latest unfinished inserter */
	uint64		ndocs;
	uint64		sum_dl;
	uint64		bytes;
} SiftSegEntry;

StaticAssertDecl(sizeof(SiftSegEntry) == 56, "SiftSegEntry must be 56 bytes");
StaticAssertDecl(offsetof(SiftSegEntry, gen) == 0, "SiftSegEntry.gen at offset 0");
StaticAssertDecl(offsetof(SiftSegEntry, kind) == 8, "SiftSegEntry.kind at offset 8");
StaticAssertDecl(offsetof(SiftSegEntry, header_blk) == 12, "SiftSegEntry.header_blk at offset 12");
StaticAssertDecl(offsetof(SiftSegEntry, ndocs) == 32, "SiftSegEntry.ndocs at offset 32");
StaticAssertDecl(sizeof(SiftSegEntry) == offsetof(SiftSegEntry, bytes) + sizeof(uint64), "a directory entry has no padding: its bytes are stored in the page");

/* A write buffer (open or sealed): the segments that are neither this nor immutable are lane chains of another use (the tombstone log) */
static inline bool
sift_seg_is_wbuf(const SiftSegEntry *e)
{
	return e->kind == SIFT_SEG_WBUF_OPEN || e->kind == SIFT_SEG_WBUF_SEALED;
}

/* Do the entries hold a segment whose bytes depend on the options of the index (its analyzer, its leaf list)? The tombstone log and the runs of a value store do not */
static inline bool
sift_segs_have_layout(const SiftSegEntry *segs, int nsegs)
{
	for (int i = 0; i < nsegs; i++)
		if (segs[i].kind == SIFT_SEG_IMMUTABLE || sift_seg_is_wbuf(&segs[i]))
			return true;
	return false;
}

typedef struct SiftDirectoryData
{
	uint32		version;		/* bumped by every directory update */
	uint16		nsegs;
	uint16		reserved;
	SiftSegEntry segs[FLEXIBLE_ARRAY_MEMBER];
} SiftDirectoryData;

/* The entries block 1 holds: a directory of more is chained */
#define SIFT_DIR_FLAT_MAX	128
/* The entries the policy of the writers keeps a directory within (they merge from 16 below it, the build cuts its segments to fit it): a count of the policy, not a capacity; the chain holds SIFT_DIR_WIDE_MAX */
#define SIFT_DIR_POLICY_MAX	1024
StaticAssertDecl(offsetof(SiftDirectoryData, segs) + SIFT_DIR_FLAT_MAX * sizeof(SiftSegEntry)
				 <= SIFT_PAGE_PAYLOAD, "directory must fit one page");

/*
 * A chained directory (SIFT_DIR_CHAINED in block 1): block 1 keeps the version and the lock of the directory, no entry, and the block of the
 * SIFT_PT_DIRROOT page where its entries start; the entries are in SIFT_PT_DIRLEAF pages in directory order, listed by that root, directly or through interior SIFT_PT_DIRROOT pages (SiftChainRootData.level). Pages of a chain are
 * never changed once written: an update writes the leaves it changes and a new root, then one record flips the root and the version in block 1, and
 * the old root and the replaced leaves go through the free list like the extents of a segment. A leaf is reused as it is while its entries stay
 * together. The metapage is not changed by the shape of the directory (its struct is the one of 5.0, which an older library reads as before) but for
 * the format minor SIFT_FORMAT_MINOR_DIRCHAIN that makes an older library refuse the index.
 */
#define SIFT_DIR_CHAINED	0x0001	/* SiftDirectoryData.reserved of block 1: the directory is never written back to block 1 once chained */
#define SIFT_DIR_ROOT(dir)	(*(BlockNumber *) (dir)->segs)	/* of a chained block 1, in the place of its first entry */

/*
 * A reference to a page of the chain, 64 bytes. blk: the page; n: the entries below it; at: where they start in a leaf (a leaf holds the entries of several consecutive
 * partitions, each named by its own reference, so that a directory of a hundred partitions is a root and one leaf; 0 in a reference to an interior page); gen: the version
 * the page was written under, which the page must say too.
 * lo: the exact lower bound of the range the reference covers, 40 bytes, compared with memcmp: 3 key components of 9 bytes and the 6-byte TID of a point of a partition
 * (core/range.h of the nested directory fills and reads it; a bound shorter than 40 bytes is padded with zeros, a shorter key sorts first like any memcmp). lineage: the
 * identity of a partition, which survives a fold, a split and a merge; 0 is the set of the entries that are not partitions (an index of 5.0, promotions that no tail
 * names): its references are the first ones of the root, all with lineage 0 and lo all zero, and a partition is a reference of lineage != 0 whose bounds ascend from there.
 * A reference to an interior page has lineage 0 and the lo of its first reference. Nothing but the bound and the lineage is kept for a partition here: the stamps of its
 * scopes are in the sidecar of its segment, the ones of its connections in its segment entries.
 */
typedef struct SiftChainRef
{
	BlockNumber blk;
	uint16		n;
	uint16		at;
	uint64		gen;
	uint64		lineage;
	uint8		lo[SIFT_BOUND_BYTES];
} SiftChainRef;
StaticAssertDecl(sizeof(SiftChainRef) == 64, "a reference of the chain is 64 bytes");

/*
 * A page of the references of the chain. level: how many pages of references lie below this one before the leaves, so that level 1 names leaves and level 2 names pages of
 * level 1 (interior pages); a chain is at most 3 pages deep (root, interior, leaf), SIFT_CHAIN_LEVELS_MAX, and a reader refuses a level it does not know. nsegs: the
 * entries below the page.
 */
typedef struct SiftChainRootData
{
	uint32		nrefs;
	uint32		nsegs;
	uint32		level;
	uint32		reserved;
	SiftChainRef ref[FLEXIBLE_ARRAY_MEMBER];
} SiftChainRootData;
#define SIFT_CHAIN_LEVELS_MAX	2

typedef struct SiftChainLeafData
{
	uint32		n;
	uint32		reserved;
	SiftSegEntry segs[FLEXIBLE_ARRAY_MEMBER];
} SiftChainLeafData;

#define SIFT_CHAIN_ROOT_CAP	((SIFT_PAGE_PAYLOAD - offsetof(SiftChainRootData, ref)) / sizeof(SiftChainRef))
#define SIFT_CHAIN_LEAF_CAP	((SIFT_PAGE_PAYLOAD - offsetof(SiftChainLeafData, segs)) / sizeof(SiftSegEntry))
#define SIFT_CHAIN_ROOT_USED(nrefs)	(offsetof(SiftChainRootData, ref) + (nrefs) * sizeof(SiftChainRef))
#define SIFT_CHAIN_LEAF_USED(n)			(offsetof(SiftChainLeafData, segs) + (n) * sizeof(SiftSegEntry))
/* The most entries a directory holds: below the 16 bits of SiftDirectoryData.nsegs, and what two levels of half-full pages hold */
#define SIFT_DIR_WIDE_MAX	32768
StaticAssertDecl(SIFT_DIR_WIDE_MAX <= SIFT_CHAIN_ROOT_CAP * SIFT_CHAIN_ROOT_CAP * (SIFT_CHAIN_LEAF_CAP / 2) && SIFT_DIR_WIDE_MAX <= PG_UINT16_MAX,
				 "two levels of half-full pages hold the most entries");

/* Immutable segment header page */
typedef enum SiftSection
{
	SIFT_SEC_DOCMAP = 0,
	SIFT_SEC_POSTINGS,
	SIFT_SEC_DICT,
	SIFT_SEC_DICTIDX,
	SIFT_NSECTIONS
} SiftSection;

typedef struct SiftSectionRef
{
	uint64		off;			/* logical byte offset in the segment stream */
	uint64		len;
} SiftSectionRef;

#define SIFT_TBL_SEG_WBUF		0x0100		/* SiftSegEntry.flags of a write buffer */
#define SIFT_TBL_SEG_TOMB		0x0200		/* ... of the tombstone segment */

typedef struct SiftSegHeaderData
{
	uint64		gen;
	uint64		ndocs;
	uint64		sum_dl;
	uint64		nterms;
	float4		avgdl_ref;		/* avgdl used for stored bounds */
	uint32		sb_lo;
	uint32		sb_hi;
	BlockNumber live_first;		/* first LIVE page (contiguous run) */
	uint32		live_npages;
	uint32		dictroot_n;		/* entries in the DICTIDX root array */
	uint64		dictroot_off;	/* logical offset of the root array */
	SiftSectionRef sections[SIFT_NSECTIONS];
	uint32		nextents;
	SiftExtent	extents[FLEXIBLE_ARRAY_MEMBER];	/* logical stream order */
} SiftSegHeaderData;

#define SIFT_MAX_EXTENTS \
	((SIFT_PAGE_PAYLOAD - offsetof(SiftSegHeaderData, extents)) / sizeof(SiftExtent))

/*
 * Liveness: the first LIVE page starts with SiftLiveHeaderData followed by
 * the dirty-SB bitmap (bit sb - sb_lo); liveness bits (doc rank order, 1 =
 * live) follow and continue over the next live_npages - 1 pages.
 */
typedef struct SiftLiveHeaderData
{
	uint32		nsb;			/* bits in the dirty-SB bitmap */
	uint32		ndead;			/* cleared liveness bits */
} SiftLiveHeaderData;

StaticAssertDecl(sizeof(SiftLiveHeaderData) == 8, "SiftLiveHeaderData must be 8 bytes");

/*
 * Liveness of a segment of format 2 (SIFT_SEGFMT_LIVEROWS), the LIVE run: SiftLive2HeaderData, the dirty-SB bitmap (bit sb - sb_lo,
 * padded to 8 bytes), u64 reg[nsb + 1] at reg_off (the byte, from rows_off, where the region of SB sb_lo + i starts; reg[nsb] is
 * the end), the regions at rows_off, and at tbl_off u32 dead[nslots] (the postings of vacuumed docs of each term that has a
 * slot: the terms that are not inline, in dictionary order). nsb and ndead lead the header as in SiftLiveHeaderData.
 * A region (empty for an SB without docs) is a SiftLive2RegionData and np rows of w bytes: the live offsets of the SB's
 * present pages in page order, bit off - 1 of a row, the layout of a term's group of bitmaps (sift_grp).
 */
typedef struct SiftLive2HeaderData
{
	uint32		nsb;			/* bits in the dirty-SB bitmap */
	uint32		ndead;			/* docs vacuumed */
	uint64		dead_dl;		/* their dl */
	uint32		nslots;
	uint32		tbl_ndead;		/* docs the table of dead postings counts: ndead, unless VACUUM left it short (under 5% cleared since) or a crash cut it short */
	uint64		reg_off;
	uint64		rows_off;
	uint64		tbl_off;
} SiftLive2HeaderData;

StaticAssertDecl(sizeof(SiftLive2HeaderData) == 48, "SiftLive2HeaderData must be 48 bytes");
StaticAssertDecl(offsetof(SiftLive2HeaderData, reg_off) == 24, "SiftLive2HeaderData.reg_off at offset 24");

typedef struct SiftLive2RegionData
{
	uint32		w;				/* bytes of a row, a multiple of 8 */
	uint32		np;				/* present pages */
	uint64		pages[SIFT_PAGEMASK_WORDS];
} SiftLive2RegionData;

#define SIFT_LIVE2_BOUNDS_MAGIC	UINT32_C(0x424E4432)	/* "BND2" */
#define SIFT_LIVE2_BOUNDS_MAX	2048

/*
 * Persisted dirty-block bound override sidecar appended after the dead-posting table of a live2 run
 * (at TYPEALIGN(8, tbl_off + nslots * sizeof(uint32))). Older segments without this trailer have
 * magic != SIFT_LIVE2_BOUNDS_MAGIC or end before it, and fall back to on-disk posting bounds.
 */
typedef struct SiftLive2BoundsHdr
{
	uint32		magic;			/* SIFT_LIVE2_BOUNDS_MAGIC */
	uint32		cap;			/* allocated SiftLive2BoundEntry slots */
	uint32		nentries;		/* active sorted entries (0..cap) */
	uint32		ndead;			/* SiftLive2HeaderData.ndead when computed */
	uint32		checksum;		/* FNV-1a 32-bit over entries[0..nentries) */
	uint32		pad;
} SiftLive2BoundsHdr;

StaticAssertDecl(sizeof(SiftLive2BoundsHdr) == 24, "SiftLive2BoundsHdr must be 24 bytes");

typedef struct SiftLive2BoundEntry
{
	uint64		post_off;		/* SiftTermInfo.post_off */
	uint32		sb;				/* superblock gid */
	uint32		pad;
	uint8		blk[SIFT_BLKS_PER_SB];	/* tightened live upper bound per block (0..255) */
} SiftLive2BoundEntry;

StaticAssertDecl(sizeof(SiftLive2BoundEntry) == TYPEALIGN(8, 16 + SIFT_BLKS_PER_SB),
				 "SiftLive2BoundEntry must be 8-byte aligned");

/*
 * Write buffer: one WBUFHEADER page with SIFT_LANES lanes. A lane always has
 * a head page; tail is a hint (the true tail is found by following next) kept
 * with the page count when a page is added. The page after the last one has
 * next = InvalidBlockNumber (the store walks these chains for the orphan
 * sweep and verification).
 */
typedef struct SiftLaneData
{
	BlockNumber head;
	BlockNumber tail;
	uint32		npages;
} SiftLaneData;

typedef struct SiftWbufHeaderData
{
	uint64		gen;
	SiftLaneData lanes[SIFT_LANES];
} SiftWbufHeaderData;

/*
 * Summary trailer appended after SiftWbufHeaderData on a BM25 write-buffer
 * header page, maintained during append and published atomically on seal so
 * sift_wbuf_summary() reads O(1) totals without walking data pages.
 */
#define SIFT_WBUF_SUMMARY_MAGIC		0x53574253U
#define SIFT_WBUF_SUMMARY_OFF		MAXALIGN(sizeof(SiftWbufHeaderData))
#define SIFT_WBUF_SUMMARY_SEALED	1U

typedef struct SiftWbufSummaryData
{
	uint32		magic;
	uint32		flags;
	uint64		ndocs;
	uint64		sum_dl;
} SiftWbufSummaryData;

StaticAssertDecl(SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData) <= SIFT_PAGE_PAYLOAD,
				 "SiftWbufSummaryData must fit on WBUFHEADER page");

/*
 * Write buffer data page: header, then doc records packed back to back. The
 * SEALED flag is set under the page lock on the tail of every lane when the
 * segment is sealed; appenders re-check it under that lock. SPANS marks a
 * page whose last doc continues on the next page of the lane.
 */
typedef struct SiftWbufPageHeaderData
{
	BlockNumber next;
	uint16		ndocs;			/* docs started on this page (deleted included) */
	uint16		flags;
	uint32		sum_dl;
	uint64		bloom[4];		/* 256-bit bloom of term hashes, 2 probes */
} SiftWbufPageHeaderData;

/* A page of a buffer of format SIFT_WBUF_FORMAT_WIDE: the header above (its small bloom is kept) and room for the wide bloom, 2 probes, which is filled once, when the page is full (a log record of the changes of the head of every append would grow with it), then the records */
#define SIFT_WBUF_WIDE_WORDS	128
typedef struct SiftWbufWideHeaderData
{
	SiftWbufPageHeaderData base;
	uint64		wide[SIFT_WBUF_WIDE_WORDS];	/* 8,192-bit bloom of term hashes */
} SiftWbufWideHeaderData;

typedef struct SiftWbufFieldHeaderData
{
	SiftWbufWideHeaderData wide;
	uint32		sum_fdl[SIFT_MAX_FIELDS];
	uint32		nfdocs;
} SiftWbufFieldHeaderData;

#define SIFT_WBUFPAGE_SEALED	0x0001
#define SIFT_WBUFPAGE_SPANS	0x0002
#define SIFT_WBUFPAGE_WIDE	0x0004	/* the wide bloom of the page is filled (set when the page is full: the pages being appended to have the small one) */
#define SIFT_WBUFPAGE_KEYS	0x0008	/* column buffer of format SIFT_COL_FORMAT_WBUFKEY: some row that starts on the page has a key, and kmin..kmax of the page head hold the range of the keys */
#define SIFT_WBUFPAGE_DELETED	0x0020
#define SIFT_WBUFPAGE_PJDIR	0x0040	/* sealed pair-journal directory page in lanes[SIFT_TOMB_DIR_LANE] */
#define SIFT_WBUFPAGE_LEAF_SHIFT 8		/* the bits above hold the leaf the range is of, plus one (0: no row has started on the page) */
#define SIFT_WBUFPAGE_LEAF_MASK	0xff00
#define SIFT_WBUFPAGE_KEYUNK	0x0010	/* column buffer of format SIFT_COL_FORMAT_WBUFKEY: a row that starts on the page has a key the range cannot hold (an overflow value), so a read of a key range reads the page */

#define SIFT_WBUF_DELETED	0x0001
#define SIFT_WBUF_CONT		0x0002	/* more terms of the preceding doc: no dl, not counted */
#define SIFT_WBUF_FIELDDL	0x0004	/* followed by uint16 field_dl[nfields] before hash[] */

/*
 * Doc record, 4-byte aligned:
 *   SiftWbufDocData, [uint16 field_dl[reserved] padded to 4 bytes: with SIFT_WBUF_FIELDDL], uint32 hash[nterms], uint8 tf[nterms], uint8 len[nterms],
 *   term bytes (concatenated, sum(len) = termbytes), zero pad to 4 bytes.
 * A doc that does not fit a page is split into pieces: the first carries
 * dl, the others SIFT_WBUF_CONT. All pieces of a doc are adjacent in one lane.
 */
typedef struct SiftWbufDocData
{
	ItemPointerData tid;
	uint16		flags;
	uint16		nterms;
	uint16		dl;
	uint16		termbytes;
	uint16		reserved;		/* SIFT_WBUF_FIELDDL: the fields of field_dl, else 0 */
} SiftWbufDocData;

StaticAssertDecl(sizeof(SiftLaneData) == 12, "SiftLaneData must be 12 bytes");
StaticAssertDecl(sizeof(SiftWbufHeaderData) == 104, "SiftWbufHeaderData must be 104 bytes");
StaticAssertDecl(sizeof(SiftWbufPageHeaderData) == 48, "SiftWbufPageHeaderData must be 48 bytes");
StaticAssertDecl(offsetof(SiftWbufPageHeaderData, bloom) == 16, "SiftWbufPageHeaderData.bloom at offset 16");
StaticAssertDecl(sizeof(SiftWbufDocData) == 16, "SiftWbufDocData must be 16 bytes");
StaticAssertDecl(offsetof(SiftWbufDocData, flags) == 6, "SiftWbufDocData.flags at offset 6");

/*
 * Free list: a chain of FREELIST pages (gen 0) from meta->freelist_head.
 * Records are reusable once safexid precedes the GlobalVis horizon; an
 * invalid safexid means reusable now. Records never overlap each other or
 * any referenced block, and lie in [SIFT_DIRECTORY_BLKNO + 1, high_water).
 */
typedef struct SiftFreeExtent
{
	BlockNumber start;
	uint32		nblocks;
	FullTransactionId safexid;
} SiftFreeExtent;

StaticAssertDecl(sizeof(SiftFreeExtent) == 16, "SiftFreeExtent must be 16 bytes");
StaticAssertDecl(offsetof(SiftFreeExtent, safexid) == 8, "SiftFreeExtent.safexid at offset 8");

typedef struct SiftFreeListData
{
	BlockNumber next;
	uint32		n;
	SiftFreeExtent ext[FLEXIBLE_ARRAY_MEMBER];
} SiftFreeListData;

#define SIFT_FREELIST_CAP \
	((SIFT_PAGE_PAYLOAD - offsetof(SiftFreeListData, ext)) / sizeof(SiftFreeExtent))

#endif							/* SIFT_F1_PAGE_H */
