#ifndef SIFT_F1_PAGE_H
#define SIFT_F1_PAGE_H
extern void (*const sift_vtbl_bm25_host[])(void);
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_f1_host_pg_testing[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
extern void (*const sift_vtbl_runtime_runtime[])(void);
#include "core/host.h"
#include "core/sift.h"
#define SIFT_DIRECTORY_BLKNO	1
#define SIFT_MAINT_LOCK_BLKNO	0	/* LockPage() target for maintenance */
#define SIFT_ACTIVE_LOCK_BLKNO	2	/* LockPage() target serializing active segment changes */
#define SIFT_WORKER_LOCK_BLKNO	3	/* LockPage() target held by the maintenance worker of the index */
#define SIFT_KEYSTORE_MERGE_LOCK_BLKNO	6	/* LockPage() target of a shared value store: the one session that merges its runs, tried and skipped when held (the members of a lock group share it: page locks do not conflict inside a group) */
#define SIFT_META_STAMPS		12
#define SIFT_META_SCOPES		4
typedef struct SiftMetaStamp
{
	uint64		lineage;
	uint32		xmin;
	uint32		reserved;
} SiftMetaStamp;
#define SIFT_META_READS			3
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
	TimestampTz maint_failed_at;	/* 0: no note */
	uint32		maint_errcode;		/* the SQLSTATE, packed by MAKE_SQLSTATE */
	char		maint_errmsg[SIFT_MAINT_ERRMSG_LEN];	/* NUL-terminated, cut to fit */
	char		analyzer_config[SIFT_TSCONFIG_BYTES];
	SiftMetaStamp scope_floor[SIFT_META_STAMPS];
	uint64		scope_paid[SIFT_META_SCOPES];
	SiftMetaReads reads[SIFT_META_READS];
	TimestampTz maint_ok_at;	/* 0: none */
	TimestampTz last_shrink;	/* 0: none */
	uint32		failures_total;
	uint32		maint_ok_ms;
	uint16		maint_ok_job;	/* SiftJob */
	uint16		shrink_blocked;	/* SiftShrinkBlock: why the last VACUUM left the file longer than the shrink target */
	uint32		inserted;		/* sift_col: the records of the write buffers promoted so far, modulo 2^32 (the word was reserved, 0 before: a library that does not know it leaves it as it is) */
} SiftMetaPageData;
#define SIFT_META_FAILURES_MASK	0xFF
#define SIFT_META_BM25_64BIT	0x00000800
StaticAssertDecl(SIFT_META_BM25_64BIT == (UINT32_C(1) << 11), "SIFT_META_BM25_64BIT must match SIFT_F21_BM25_64BIT bit 11");
#define SIFT_META_BASE_SIZE		offsetof(SiftMetaPageData, maint_failed_at)
typedef enum SiftSegKind
{
	SIFT_SEG_IMMUTABLE = 1,
	SIFT_SEG_WBUF_OPEN,
	SIFT_SEG_WBUF_SEALED,
	SIFT_SEG_TOMB,				/* the tombstone log of a heap sift_col index (core/f1/tomb/tomb.h): a lane chain that is no write buffer */
	SIFT_SEG_VALRUN				/* a run of values of a scope key store (col/keystore/run.c): reserved = epoch, sum_dl = first code, ndocs = values */
} SiftSegKind;
#define SIFT_SEG_DIRTY	0x0001	/* some liveness bit cleared */
#define SIFT_SEG_ROOTS	0x0004	/* a column segment whose documents were shredded with a string root stored as the overflow of every column below it, as an array root always was (shred.c): a column that tests doc ? 'k' is told a string document from an object without the key. No format minor: the bytes are the same, a reader that does not know the flag reads a string root as a missing key, and a merge by it drops the flag */
#define SIFT_SEG_SCOPE	0x0008	/* a scope segment of a sift_col index with the reloption scope (col/scope/ffi.h): a key-cut segment whose rows are the fact rows replicated once per scope key; the entity readers skip it. Column format minor 45, so that an older library refuses the index */
extern PGDLLIMPORT bool sift_test_wbuf_narrow;	/* testing: BM25 write buffers are opened in format 0 */
#define SIFT_SEG_ROOTS_NOW (sift_test_no_roots ? 0 : SIFT_SEG_ROOTS)
#define SIFT_SEG_KEYED	0x0800	/* a column segment whose units are cut by the range of the declared key; a segment written as column format minor 17 has no flag and is keyed too (sift_cseg_keyed) */
#define SIFT_SEG_XSTAMP	0x4000	/* a segment of a heap sift_col index with track_changes whose entries were all inserted by transactions that committed before the xid in reserved (sift_seg_xstamp): a snapshot whose xmin is not below it sees every inserter as committed and finished; not with SIFT_SEG_VERS */
#define SIFT_SEG_XPENDING	0x0040	/* like SIFT_SEG_XSTAMP, but some of the transactions that inserted an entry had not finished when the segment was written: reserved = the xid before which all the others committed, pad = the latest of those that had not, sum_dl = a bit for each of them (col/f1/ffi.h). Reads treat the segment as unstamped; maintenance turns it into a SIFT_SEG_XSTAMP segment once they have all committed. Never with SIFT_SEG_SCOPE (pad is its ordinal) */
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
	uint32		reserved;		/* immutable: the owner's tag; write buffer of sift_col: the leaves that hold an overflow value (col/f1/ffi.h); sum_dl of such a buffer: those that hold a JSON null */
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
static inline bool
sift_seg_is_wbuf(const SiftSegEntry *e)
{
	return e->kind == SIFT_SEG_WBUF_OPEN || e->kind == SIFT_SEG_WBUF_SEALED;
}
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
#define SIFT_DIR_FLAT_MAX	128
#define SIFT_DIR_POLICY_MAX	1024
StaticAssertDecl(offsetof(SiftDirectoryData, segs) + SIFT_DIR_FLAT_MAX * sizeof(SiftSegEntry)
				 <= SIFT_PAGE_PAYLOAD, "directory must fit one page");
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
typedef struct SiftChainRootData
{
	uint32		nrefs;
	uint32		nsegs;
	uint32		level;
	uint32		reserved;
	SiftChainRef ref[FLEXIBLE_ARRAY_MEMBER];
} SiftChainRootData;
typedef struct SiftChainLeafData
{
	uint32		n;
	uint32		reserved;
	SiftSegEntry segs[FLEXIBLE_ARRAY_MEMBER];
} SiftChainLeafData;
#define SIFT_CHAIN_ROOT_CAP	((SIFT_PAGE_PAYLOAD - offsetof(SiftChainRootData, ref)) / sizeof(SiftChainRef))
#define SIFT_CHAIN_LEAF_CAP	((SIFT_PAGE_PAYLOAD - offsetof(SiftChainLeafData, segs)) / sizeof(SiftSegEntry))
#define SIFT_DIR_WIDE_MAX	32768
StaticAssertDecl(SIFT_DIR_WIDE_MAX <= SIFT_CHAIN_ROOT_CAP * SIFT_CHAIN_ROOT_CAP * (SIFT_CHAIN_LEAF_CAP / 2) && SIFT_DIR_WIDE_MAX <= PG_UINT16_MAX,
				 "two levels of half-full pages hold the most entries");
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
typedef struct SiftLiveHeaderData
{
	uint32		nsb;			/* bits in the dirty-SB bitmap */
	uint32		ndead;			/* cleared liveness bits */
} SiftLiveHeaderData;
StaticAssertDecl(sizeof(SiftLiveHeaderData) == 8, "SiftLiveHeaderData must be 8 bytes");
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
#define SIFT_LIVE2_BOUNDS_MAGIC	UINT32_C(0x424E4432)	/* "BND2" */
#define SIFT_LIVE2_BOUNDS_MAX	2048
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
#define SIFT_WBUF_SUMMARY_OFF		MAXALIGN(sizeof(SiftWbufHeaderData))
typedef struct SiftWbufSummaryData
{
	uint32		magic;
	uint32		flags;
	uint64		ndocs;
	uint64		sum_dl;
} SiftWbufSummaryData;
StaticAssertDecl(SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData) <= SIFT_PAGE_PAYLOAD,
				 "SiftWbufSummaryData must fit on WBUFHEADER page");
typedef struct SiftWbufPageHeaderData
{
	BlockNumber next;
	uint16		ndocs;			/* docs started on this page (deleted included) */
	uint16		flags;
	uint32		sum_dl;
	uint64		bloom[4];		/* 256-bit bloom of term hashes, 2 probes */
} SiftWbufPageHeaderData;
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
#define SIFT_WBUFPAGE_SPANS	0x0002
#define SIFT_WBUFPAGE_PJDIR	0x0040	/* sealed pair-journal directory page in lanes[SIFT_TOMB_DIR_LANE] */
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
StaticAssertDecl(sizeof(SiftWbufWideHeaderData) == 1072, "SiftWbufWideHeaderData must be 1072 bytes");
StaticAssertDecl(offsetof(SiftWbufWideHeaderData, wide) == 48, "SiftWbufWideHeaderData.wide at offset 48");
StaticAssertDecl(sizeof(SiftWbufFieldHeaderData) == 1136, "SiftWbufFieldHeaderData must be 1136 bytes");
StaticAssertDecl(offsetof(SiftWbufFieldHeaderData, sum_fdl) == 1072, "SiftWbufFieldHeaderData.sum_fdl at offset 1072");
StaticAssertDecl(offsetof(SiftWbufFieldHeaderData, nfdocs) == 1128, "SiftWbufFieldHeaderData.nfdocs at offset 1128");
StaticAssertDecl(sizeof(SiftWbufDocData) == 16, "SiftWbufDocData must be 16 bytes");
StaticAssertDecl(offsetof(SiftWbufDocData, flags) == 6, "SiftWbufDocData.flags at offset 6");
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
#include "core/span.h"
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_fail_pages;
extern PGDLLIMPORT int sift_test_max_extents;
extern PGDLLIMPORT bool sift_test_run_gap;
#endif
extern void sift_store_check_page(Relation index, Buffer buf, SiftPageType type, uint64 gen);
typedef struct SiftDirSnapshot
{
	SiftMetaPageData meta;
	uint32		version;
	int			nsegs;
	bool		partial;		/* sift_dir_read_range left out entries of the directory */
	BlockNumber *chain;
	int			nchain;
	SiftSegEntry segs[FLEXIBLE_ARRAY_MEMBER];
} SiftDirSnapshot;
#define sift_dir_cap ((int (*)(const SiftMetaPageData *meta)) sift_vtbl_f1_host_pg[33])
#define sift_dir_part_inherit ((void (*)(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu)) sift_vtbl_f1_host[21])
#define sift_dir_part_replace ((void (*)(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, const uint8 (*lo)[SIFT_BOUND_BYTES])) sift_vtbl_f1_host[22])
static inline bool
sift_dir_layout_differs(const SiftDirSnapshot *snap, uint32 hash)
{
	return snap->meta.analyzer_hash != hash && sift_segs_have_layout(snap->segs, snap->nsegs);
}
static inline void
sift_lane_layout_error(Relation index, const char *what)
{
	ereport(ERROR,
			(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
			 errmsg("index \"%s\" was built with other %s", RelationGetRelationName(index), what),
			 errhint("Use REINDEX to apply the new options.")));
}
static inline Size
sift_dir_bytes(const SiftDirSnapshot *dir)
{
	return offsetof(SiftDirSnapshot, segs) + dir->nsegs * sizeof(SiftSegEntry);
}
extern uint32 sift_store_meta_flags(Relation index);
extern bool sift_store_meta_has_flag(Relation index, uint32 flag);
extern SiftDirSnapshot *sift_dir_read(Relation index);
extern SiftDirSnapshot *sift_dir_read_range(Relation index, const SiftKeyRange *keys);
extern SiftDirSnapshot *sift_dir_read_segs(Relation index);
extern SiftDirSnapshot *sift_dir_alloc(int n);
extern SiftDirSnapshot *sift_dir_copy(const SiftDirSnapshot *snap);
extern void sift_dir_free(SiftDirSnapshot *snap);
typedef struct SiftIndexStats SiftIndexStats;
extern void sift_bm25_stats_snap(Relation index, const SiftDirSnapshot *snap, SiftIndexStats *st);
extern bool sift_store_meta_peek(Relation index, uint32 *hash, uint32 *flags);
extern void sift_store_rekey_layout(Relation index, uint32 hash);
extern Buffer sift_dir_pin(Relation index);
extern uint32 sift_dir_version_peek(Buffer dirbuf);
extern SiftDirSnapshot *sift_dir_read_memo(Relation index);
extern uint32 sift_dir_version(Relation index);
typedef void (*SiftDirMutator) (SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra,
								void *arg);
typedef enum SiftChainBelowMode
{
	SIFT_CHAIN_BELOW_STRICT = 0,	/* ERROR 55000 when free blocks below chain_below do not hold the new chain */
	SIFT_CHAIN_BELOW_FALLBACK,		/* prefer below chain_below, fall back to normal allocation so segment publication never aborts */
	SIFT_CHAIN_BELOW_DEFER,			/* skip the update cleanly (*chain_deferred = true) when free blocks below chain_below run out */
} SiftChainBelowMode;
typedef struct SiftDirChange
{
	SiftDirMutator fn;			/* NULL: only release */
	void	   *arg;
	const SiftExtent *release;
	int			nrelease;
	Buffer		extra;			/* InvalidBuffer if none */
	bool		immediate;		/* no snapshot can hold the released extents (a relation still being written by its creator): reusable at once */
	int			nadd;			/* the entries fn adds to the directory at most (a mutator that only edits or removes: 0); the working copy has room for the entries it has and these */
	BlockNumber chain_below;	/* a chained directory: its pages at or above this block are written again below it (the shrink of the file); 0: they stay */
	SiftChainBelowMode chain_below_mode;	/* behavior when reusable free blocks below chain_below cannot hold the new chain */
	bool	   *chain_deferred;	/* optional out-flag: set true when SIFT_CHAIN_BELOW_DEFER skips the update */
} SiftDirChange;
typedef struct SiftWriteTarget SiftWriteTarget;
extern void sift_dir_update(Relation index, const SiftDirChange *chg);
extern void sift_dir_publish(Relation index, const SiftDirChange *chg, SiftWriteTarget *wt);
extern void sift_wt_publish(SiftWriteTarget *wt, const SiftDirChange *chg);
typedef bool (*SiftMetaMutator) (SiftMetaPageData *meta, void *arg);
#define sift_meta_update ((void (*)(Relation index, SiftMetaMutator fn, void *arg)) sift_vtbl_f1_host_pg[43])
extern uint64 sift_store_new_gen(Relation index);
extern bool sift_store_removable(Relation index, FullTransactionId xid);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_space_crash;
extern PGDLLIMPORT bool sift_test_space_error;
extern void sift_store_space_test_point(int phase);
#define SIFT_SPACE_TEST_POINT(phase) sift_store_space_test_point(phase)
extern PGDLLIMPORT int sift_test_crash_dir;
extern PGDLLIMPORT int sift_test_crash_kind;
extern PGDLLIMPORT bool sift_test_crash_worker;
extern PGDLLIMPORT bool sift_test_crash_chain;
extern PGDLLIMPORT int sift_test_dir_updates;
#define sift_store_dir_test_point ((void (*)(bool after)) sift_vtbl_f1_host_pg_testing[3])
#define sift_store_dir_test_chain_point ((void (*)(void)) sift_vtbl_f1_host_pg_testing[1])
#define SIFT_DIR_TEST_POINT(after) sift_store_dir_test_point(after)
#define SIFT_DIR_TEST_CHAIN_POINT() sift_store_dir_test_chain_point()
extern void sift_store_dir_test_enter(void);
#define sift_store_dir_test_leave ((void (*)(bool publish)) sift_vtbl_f1_host_pg_testing[2])
extern void sift_store_dir_test_unlocked(void);
#define SIFT_DIR_TEST_UNLOCKED() sift_store_dir_test_unlocked()
#define SIFT_DIR_TEST_ENTER() sift_store_dir_test_enter()
#define SIFT_DIR_TEST_LEAVE(publish) sift_store_dir_test_leave(publish)
extern PGDLLIMPORT int sift_test_crash_clear;
extern PGDLLIMPORT int sift_test_clears;
extern void sift_store_clear_test_point(void);
#define SIFT_CLEAR_TEST_POINT() sift_store_clear_test_point()
#else
#define SIFT_SPACE_TEST_POINT(phase) ((void) 0)
#define SIFT_DIR_TEST_POINT(after) ((void) 0)
#define SIFT_DIR_TEST_CHAIN_POINT() ((void) 0)
#define SIFT_DIR_TEST_ENTER() ((void) 0)
#define SIFT_DIR_TEST_LEAVE(publish) ((void) 0)
#define SIFT_DIR_TEST_UNLOCKED() ((void) 0)
#define SIFT_CLEAR_TEST_POINT() ((void) 0)
#endif
typedef struct SiftRelocMap SiftRelocMap;
typedef struct SiftCheck SiftCheck;
typedef struct SiftErrCtx SiftErrCtx;
typedef struct SiftF1VerifyOps
{
	const char *tracker_name, *cxt_name;
	void		(*step_store) (void *ctx);
	void		(*after_store) (void *ctx);
	void		(*step_segment) (void *ctx);
	void		(*step_totals) (void *ctx);
	bool		(*step_extra) (SiftCheck *ck, void *ctx);
	void		(*step_heap) (void *ctx);
	void		(*cleanup) (void *ctx);
	int			seg_test_gate;
} SiftF1VerifyOps;
extern void sift_f1_verify_run(SiftCheck *ck, Relation index, bool heapallindexed,
							   const SiftF1VerifyOps *ops, void *ctx,
							   SiftDirSnapshot **snap_p, const SiftSegEntry **seg_p,
							   MemoryContext *cxt_out, Snapshot *snap_out, SiftErrCtx *errctx);
typedef void (*SiftExtentVisit) (void *arg, const char *what, uint64 gen, BlockNumber start, uint64 nblocks, bool pending);
extern void sift_store_extent_map(Relation index, SiftExtentVisit visit, void *arg);
typedef bool (*SiftFreeListVisit) (BlockNumber blk, const SiftFreeListData *fl, void *arg);
extern void sift_freelist_walk(Relation index, Buffer metabuf, SiftFreeListVisit visit, void *arg);
typedef struct SiftFreeStats
{
	int64		pages;			/* pages of the list itself */
	int64		records;
	int64		blocks;
	int64		reusable;		/* blocks whose releasing transactions are older than every snapshot */
	int64		largest;		/* largest free extent in blocks */
} SiftFreeStats;
extern SiftFreeStats sift_store_free_stats(Relation index);
#define sift_store_init_meta ((void (*)(SiftWriteTarget *wt, const SiftOptions *opts, uint32 analyzer_hash, const char *analyzer_config)) sift_vtbl_runtime_crt_host[14])
extern void sift_store_init_meta_ex(SiftWriteTarget *wt, float4 k1, float4 b, uint32 analyzer_hash, uint32 flags);
#define sift_recycle ((int (*)(Relation index)) sift_vtbl_f1_host_pg[44])
typedef enum SiftWriteMode
{
	SIFT_WRITE_BULK,
	SIFT_WRITE_SHARED,
	SIFT_WRITE_INIT,
	SIFT_WRITE_LAYOUT
} SiftWriteMode;
extern SiftWriteTarget *sift_wt_begin(Relation index, SiftWriteMode mode);
extern bool sift_wt_bm25_f21(const SiftWriteTarget *wt);
extern Relation sift_wt_index(const SiftWriteTarget *wt);
extern void sift_wt_finish(SiftWriteTarget *wt);	/* flush + WAL-log all pages */
extern void sift_wt_expect(SiftWriteTarget *wt, uint64 bytes);
extern void sift_wt_abort(SiftWriteTarget *wt);
extern void sift_wt_release(SiftWriteTarget *wt, SiftExtent *ext, int n);
typedef struct SiftExtentList
{
	SiftExtent *ext;
	int			n;
	int			cap;
	int			max;			/* extents a stream may use: what a header page lists, less for tests */
} SiftExtentList;
static inline void
sift_extlist_init(SiftExtentList *l)
{
	l->n = 0;
	l->cap = 8;
	l->max = SIFT_MAX_EXTENTS;
	l->ext = palloc(l->cap * sizeof(SiftExtent));
}
static inline void
sift_extlist_add(SiftExtentList *l, BlockNumber blk)
{
	SiftExtent *last = l->n > 0 ? &l->ext[l->n - 1] : NULL;
	if (last && last->start + last->nblocks == blk)
	{
		last->nblocks++;
		return;
	}
	if (l->n == l->max)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift segment stream needs more than %d extents", l->max),
				 errhint("Run sift.merge() on the index so that the segment is rewritten contiguously, or REINDEX it if this repeats.")));
	if (l->n == l->cap)
	{
		l->cap *= 2;
		l->ext = repalloc(l->ext, l->cap * sizeof(SiftExtent));
	}
	l->ext[l->n++] = (SiftExtent) {blk, 1};
}
static inline uint64
sift_extents_pagestart(const SiftExtent *ext, int n, uint32 *pagestart)
{
	uint64		total = 0;
	for (int i = 0; i < n; i++)
	{
		pagestart[i] = total;
		total += ext[i].nblocks;
	}
	pagestart[n] = total;
	return total;
}
static inline BlockNumber
sift_extents_block(const SiftExtent *ext, const uint32 *pagestart, int n, uint32 lpage, int *hint)
{
	int			lo = *hint;
	if (lpage < pagestart[lo] || lpage >= pagestart[lo + 1])
	{
		int			hi = n - 1;
		lo = 0;
		while (lo < hi)
		{
			int			mid = (lo + hi + 1) / 2;
			if (pagestart[mid] <= lpage)
				lo = mid;
			else
				hi = mid - 1;
		}
		*hint = lo;
	}
	return ext[lo].start + (lpage - pagestart[lo]);
}
typedef struct SiftStreamWriter SiftStreamWriter;
extern SiftStreamWriter *sift_sw_begin(SiftWriteTarget *wt, uint64 gen);
typedef void (*SiftWriteBytes)(void *arg, const void *data, Size len);
extern uint64 sift_sw_tell(const SiftStreamWriter *sw);
extern void sift_sw_write(SiftStreamWriter *sw, const void *data, size_t len);
extern void sift_sw_write_file(SiftStreamWriter *sw, BufFile *file, uint64 len);
extern void sift_sw_write_spool(SiftStreamWriter *sw, SiftSpool *sp);
extern void sift_sw_write_spool32(SiftStreamWriter *sw, SiftSpool *sp);
#define sift_sw_align ((void (*)(SiftStreamWriter *sw, size_t align)) sift_vtbl_runtime_runtime[3])
extern SiftExtent *sift_sw_finish(SiftStreamWriter *sw, int *nextents);
extern BlockNumber sift_wt_write_page(SiftWriteTarget *wt, Page page);
#define sift_wt_write_seghdr ((BlockNumber (*)(SiftWriteTarget *wt, const SiftSegHeaderData *h, const SiftExtent *ext, uint32 n, const void *extra, uint32 extralen)) sift_vtbl_runtime_runtime[4])
extern BlockNumber sift_wt_reserve(SiftWriteTarget *wt, uint32 nblocks);
extern BlockNumber sift_wt_reserve_below(SiftWriteTarget *wt, uint32 want, uint32 min, BlockNumber limit, uint32 *got);
extern void sift_wt_put_page(SiftWriteTarget *wt, BlockNumber blkno, Page page);
typedef bool (*SiftSrAheadFn) (void *arg, uint64 *off, uint64 *len);
#define SIFT_SR_PINS	8
typedef struct SiftStreamReader
{
	Relation	index;
	MemoryContext mcxt;			/* where the read-ahead stream is made */
	const SiftExtent *extents;
	int			nextents;
	uint64		gen;
	Buffer		buf;			/* current page or InvalidBuffer: one of pin[] */
	BlockNumber blkno;
	bool		locked;			/* buf share-locked */
	Buffer		pin[SIFT_SR_PINS];	/* the pages gets went to last, most recent first (InvalidBuffer after them): pinned, never locked, so a get back to one is no buffer lookup */
	BlockNumber pin_blk[SIFT_SR_PINS];
	int			cur;			/* extent of the last lookup */
	uint32		npages;
	uint32	   *pagestart;		/* first logical page of each extent, [nextents + 1] */
	struct ReadStream *stream;	/* read-ahead in progress (sift_sr_ahead, sift_sr_prefetch) */
	SiftSrAheadFn ahead;		/* where the ranges to read ahead come from, until it has no more */
	void	   *ahead_arg;
	bool		cold;			/* reads waited for the device since sift_sr_release: the stream starts with the first range */
	int			slow;			/* ... counted */
	int			pf_cur;			/* extent hint of the stream's callback */
	uint32		pf_limit;		/* gets of this page on do not wait for the stream: they are not of the ranges it reads */
	uint32		pf_page;		/* next page of the range the callback yields from ... */
	uint32		pf_end;			/* ... and the page past it */
	Buffer		pf_buf;			/* the stream's next buffer, taken from it but not used yet, or InvalidBuffer */
	uint32		pf_buf_page;	/* its logical page */
	uint32		ra;				/* the pages of the last sequential read of that kind, doubled while the reads go on in order (0: the last miss was not one) */
	int64		miss_page;		/* the page of the last fetch that waited for the device (-9: none): a miss a page or two after it is a sequential read */
	struct BufferAccessStrategyData *bas;	/* the ring the reads go through (the maintenance ring of the process by default: NULL outside the maintenance worker) */
} SiftStreamReader;
extern void sift_sr_init(SiftStreamReader *sr, Relation index, const SiftExtent *extents, int nextents, uint64 gen);
extern const void *sift_sr_get(SiftStreamReader *sr, uint64 off, size_t len, void *scratch);
extern void sift_sr_prefetch(SiftStreamReader *sr, uint64 off, uint64 len);
typedef struct SiftSrRange SiftSrRange;
extern uint64 sift_sr_read_ranges(const SiftStreamReader *sr, const SiftSrRange *r, int n);
extern void sift_sr_set_strategy(SiftStreamReader *sr, struct BufferAccessStrategyData *bas);
typedef struct SiftMultiRange
{
	const SiftStreamReader *sr;
	uint64		off;
	uint64		len;
} SiftMultiRange;
extern uint64 sift_sr_prefetch_multi(const SiftMultiRange *ranges, int n);
#define sift_sr_ahead ((void (*)(SiftStreamReader *sr, SiftSrAheadFn next, void *arg, uint64 upto)) sift_vtbl_runtime_host_pg[117])
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_ahead_cold;
extern uint64 sift_test_sr_demand;
extern uint64 sift_test_sr_ahead;
#endif
extern void sift_sr_release(SiftStreamReader *sr);
extern void sift_sr_unlock(SiftStreamReader *sr);
extern void sift_sr_point(SiftStreamReader *sr);
extern SiftExtent *sift_store_immutable_extents(Relation index, const SiftSegEntry *s, int *nextents);
#define sift_store_verify ((void (*)(Relation index)) sift_vtbl_runtime_crt_host[13])
#ifdef SIFT_TESTING
#if !defined(SIFT_RS_SHIM_HOST_PG) || defined(POSTGRES_H)
#define sift_test_open_index_am ((Relation (*)(Oid relid, LOCKMODE mode, const char *want)) sift_vtbl_runtime_host_pg_testing[19])
#endif
#endif
#define SIFT_LIVE_START(nsb)	TYPEALIGN(8, sizeof(SiftLiveHeaderData) + ((nsb) + 7) / 8)
typedef struct SiftLive
{
	Relation	index;
	uint64		gen;
	BlockNumber first;			/* first LIVE page */
	uint32		npages;
	uint32		nsb;			/* superblocks of the segment's range: the bits of the dirty bitmap */
	uint64		nbits;			/* rows */
} SiftLive;
extern SiftSegHeaderData *sift_seg_read_header(Relation index, const SiftSegEntry *entry);
extern SiftSegHeaderData *sift_seg_read_header_used(Relation index, const SiftSegEntry *entry, uint32 *used);
extern int sift_dir_clear_order(const SiftDirSnapshot *snap, int *order);
extern void sift_seg_mark_dirty(Relation index, SiftSegEntry *entry);
extern void sift_live_write(SiftWriteTarget *wt, uint64 gen, uint32 nsb, uint64 nbits, BlockNumber *first, uint32 *npages);
extern void sift_live_check(const SiftLive *l);
extern uint8 sift_live_byte(const SiftLive *l, uint64 b, Buffer *buf);
extern uint8 sift_live_byte_kept(const SiftLive *l, uint64 b, Buffer *pin);
extern void sift_live_copy(const SiftLive *l, uint64 b, uint64 len, uint8 *out);
extern void sift_live_dirty(const SiftLive *l, uint8 *out);
extern uint32 sift_live_ndead(const SiftLive *l);
extern void sift_live_bits(const SiftLive *l, uint64 rank, uint32 n, uint64 *out, uint32 nwords);
extern void sift_live_clear(const SiftLive *l, uint32 sbidx, const uint64 *dead, int nd);
typedef struct SiftLive2RegionRef
{
	uint32		after;
	uint64		end;
} SiftLive2RegionRef;
extern void sift_live2_write(SiftWriteTarget *wt, uint64 gen, uint32 nsb, uint32 nslots, SiftSpool *regions, SiftSpool *rows, bool fields, BlockNumber *first, uint32 *npages);
extern void sift_live2_header(const SiftLive *l, SiftLive2HeaderData *h);
extern void sift_live2_dirty(const SiftLive *l, const SiftLive2HeaderData *h, uint8 *out);
extern uint64 sift_live2_region(const SiftLive *l, const SiftLive2HeaderData *h, uint32 sbidx, uint64 *len);
typedef struct SiftLive2Dead
{
	uint64		dl;
	uint64		fdl[SIFT_MAX_FIELDS];
} SiftLive2Dead;
static inline uint64
sift_live2_dirty_start(const SiftLive2HeaderData *h)
{
	return h->reg_off - TYPEALIGN(8, (h->nsb + 7) / 8);
}
extern bool sift_live2_dead_fields(const SiftLive *l, const SiftLive2HeaderData *h, uint64 *out);
extern void sift_live2_clear(const SiftLive *l, const SiftLive2HeaderData *h, uint32 sbidx, const uint64 *bits, int nd, SiftLive2Dead *dead);
extern uint32 sift_live2_dead(const SiftLive *l, const SiftLive2HeaderData *h, uint32 slot);
extern void sift_live2_dead_all(const SiftLive *l, const SiftLive2HeaderData *h, uint32 *out);
extern void sift_live2_set_dead(const SiftLive *l, const SiftLive2HeaderData *h, uint32 slot, uint32 nslots, const uint32 *dead);
#define sift_live2_bounds_checksum ((uint32 (*)(const SiftLive2BoundEntry *entries, uint32 nentries)) sift_vtbl_bm25_host[23])
extern bool sift_live2_bounds_header(const SiftLive *l, const SiftLive2HeaderData *h, SiftLive2BoundsHdr *bh);
extern uint32 sift_live2_bounds_read(const SiftLive *l, const SiftLive2HeaderData *h, SiftLive2BoundEntry **out, MemoryContext mcxt);
extern void sift_live2_set_bounds(const SiftLive *l, const SiftLive2HeaderData *h, const SiftLive2BoundEntry *entries, uint32 nentries, uint32 ndead);
#endif /* SIFT_F1_PAGE_H */
