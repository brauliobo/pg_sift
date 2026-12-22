/*
 * core/sift.h - shared constants, keys, options, GUCs and catalog lookups.
 *
 * Every sift .c file includes "core/host.h" (PostgreSQL files: "postgres.h" first) and then this header.
 * See the design notes for the data model and invariants.
 */
#ifndef SIFT_H
#define SIFT_H

#include "core/host.h"

#define SIFT_MAINT_ERRMSG_LEN	192
/* The index found its own damage and is out of service until it is rebuilt (core/quarantine/quarantine.h); the other flag bits are col/api/format.h and table/table.h */
#define SIFT_META_QUARANTINED	0x00040000
extern PGDLLIMPORT bool sift_test_no_roots;	/* testing: write as before the flag (a string document is a missing key, no entry has it) */

#define SIFT_MAGIC				0x53494654	/* "SIFT" */
#define SIFT_FORMAT_MAJOR		1
#define SIFT_FORMAT2_MAJOR		2
#define SIFT_F2_FMT_2_0			0
#define SIFT_F2_FMT_2_1			1
#define SIFT_F2_FMT_2_2			2
#define SIFT_F2_FMT_2_3			3
#define SIFT_F2_FMT_2_4			4
#define SIFT_F2_FMT_2_5			5
#define SIFT_FORMAT2_MINOR		SIFT_F2_FMT_2_5
#define SIFT_F24_COMPAT_BASE		0
#define SIFT_F24_COMPAT_LATEST		1
/*
 * 1.1: term blobs may end with a position stream; indexes of 1.0 are read as before
 * 1.2: segments of segment format 2 (below); segments of 1.0 and 1.1 are read as before
 * 1.3: segments of segment format 3 (below) in a BM25 index, or a column group with unfrozen rows (SIFT_SEG_VERS) in a sift_table: the first
 *      one raises the minor, nothing lowers it; all older ones are read as before
 * 1.4: segments of segment format 4 (below) in a BM25 index
 * 1.5: segments of segment format 5 (below) in a BM25 index, or a metapage that names the text search configuration of the stemmer: an
 *      index with either is refused by a 3.7 library with this format, not read as damaged
 * 1.6: write buffers of buffer format 6 (SIFT_WBUF_FORMAT_WIDE, below) in a BM25 index: an older library refuses the index instead of reading a buffer page
 *      with a header longer than it knows
 * 1.7: a chained directory (SIFT_DIR_CHAINED in block 1, core/f1/page.h), in an index of any access method: an older library refuses the index instead of reading
 *      the empty block 1 as an index without segments; or a write buffer of a sift_col index with the range of a key in the head of its pages (column format 55,
 *      SIFT_COL_FORMAT_WBUFKEY): an older library refuses the index instead of reading a page head longer than it knows as damage
 * 1.8: write-buffer pages of a fielded BM25 index hold field-length totals after the wide bloom.
 * 1.9: fielded BM25 segments store vacuumed field-length totals beside the liveness header.
 * 1.10: Format 2.1 64-bit BM25 segments (SIFT_SEGFMT_F21: 64-bit offsets/poff/ckpt, 128-doc BMW, FST dict) and position-carrying write buffers (SIFT_WBUF_FORMAT_POS).
 * 1.11: Format 2.4 pair-journal directory pages (PJD2) with an 8-byte CRC32C header extension, and Format 11 BM25 segments (SIFT_SEGFMT_FMT11: GROUPED sidecar window directory, occupied-block mask, dense TF checkpoints, LIST restart records).
 * SIFT_FORMAT_MINOR is what this build reads; a metapage starts at SIFT_FORMAT_MINOR_BASE, so that an index or table with neither is still
 * read by the 3.0 library (a sift_col index is never raised: its segment formats are the column engine's own, col/col.h; only a chained directory or a write buffer with key ranges raises it)
 */
#define SIFT_FORMAT_MINOR		11
#define SIFT_FORMAT_MINOR_PJDIR_CRC 11	/* pair-journal directory pages with PJD2 CRC32C header */
#define SIFT_FORMAT_MINOR_BM25_F21	10	/* minimum metapage minor for SIFT_META_BM25_64BIT / Format 2.1 BM25 */
#define SIFT_FORMAT_MINOR_DIRCHAIN	7	/* what a metapage with a chained directory needs */
#define SIFT_FORMAT_MINOR_WBUFKEY	7	/* what a metapage of a sift_col index whose write buffer has the range of a key in its pages needs */
#define SIFT_FORMAT_MINOR_CONFIG	5	/* what a metapage that names the text search configuration of the stemmer needs */
#define SIFT_FORMAT_MINOR_VERS	3	/* what a sift_table with unfrozen rows needs: unchanged by 1.4 */
#define SIFT_FORMAT_MINOR_BASE	2

/*
 * Segment formats (SiftSegEntry.format). 1: one liveness bit per doc in rank order, a segment's df, N and avgdl count
 * its vacuumed docs. 2: the liveness bits are rows of live offsets per superblock, and the header and a table of dead
 * postings per term keep the statistics of the live docs. The SQLite and MariaDB hosts delete one doc
 * at a time, which cannot keep that table, so they keep writing format 1 (and read both). 3: format 2 with the narrower parts of
 * (dictionary blocks, dl rows, packed containers), each announced where it
 * starts, so that a segment of format 3 is read by the code that reads 1 and 2 and the other way round. 4: the position stream of a term
 * is coded in blocks of SIFT_POS_EVERY postings (bm25/posblk.c). 5: the values of the INCLUDE columns of the index, a record per SB after the
 * docmap records (bm25/attr.c); a segment of an index without INCLUDE columns is written as 4.
 */
/*
 * The format of the write buffer of a BM25 index (the format of its directory entry; the lane of the buffer is not a segment). 0: pages with the 256-bit bloom of term hashes in
 * their header (SiftWbufPageHeaderData), which a page of 900 terms and more fills, so that a term in no document of the buffer still reads every page. 6: the header is followed
 * by a bloom of 8,192 bits (SiftWbufWideHeaderData), 4% false positives at 900 terms. A buffer keeps the format it was opened with; the pages of a buffer of format 0 are read as before.
 */
#define SIFT_WBUF_FORMAT_WIDE	6
#define SIFT_WBUF_FORMAT_FIELDS	8
#define SIFT_WBUF_FORMAT_POS	10
#define SIFT_WBUF_POS			0x0008	/* SiftWbufDocData.flags: delta-varint positions follow term bytes */

#define SIFT_SEGFMT_RANKBITS	1
#define SIFT_SEGFMT_LIVEROWS	2
#define SIFT_SEGFMT_PACKED		3
#define SIFT_SEGFMT_POSBLK		4
#define SIFT_SEGFMT_ATTR		5
#define SIFT_SEGFMT_FIELDDL		6
#define SIFT_SEGFMT_FIELDLIVE	9
#define SIFT_SEGFMT_F21			10
#define SIFT_SEGFMT_FMT11		11
#define SIFT_BM25_SEGFMT_MAX	SIFT_SEGFMT_FMT11	/* BM25 segment format ceiling, decoupled from SIFT_FORMAT_MINOR */
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
#define SIFT_WRITE_SEGFMT		SIFT_SEGFMT_RANKBITS
#else
#define SIFT_WRITE_SEGFMT		SIFT_SEGFMT_POSBLK
#endif

/* Heap geometry: superblock (SB) = 256 pages, scoring block = 16 pages. make SIFT_TESTING=1 SIFT_SB_SHIFT=3 builds a test flavour with 8-page superblocks (and
 * column units): thousands of units on a few MB of heap for the scaling gate (scripts/run/scaling-gate.sh). Its on-disk geometry differs: never install it. */
#ifndef SIFT_SB_SHIFT
#define SIFT_SB_SHIFT			8
#endif
#define SIFT_SB_PAGES			(1 << SIFT_SB_SHIFT)
#define SIFT_BLK_SHIFT			(SIFT_SB_SHIFT < 4 ? SIFT_SB_SHIFT : 4)
#define SIFT_BLK_PAGES			(1 << SIFT_BLK_SHIFT)
#define SIFT_BLKS_PER_SB		(SIFT_SB_PAGES / SIFT_BLK_PAGES)
#define SIFT_MAX_OFFSET			MaxHeapTuplesPerPage
#define SIFT_PAGEMASK_WORDS		((SIFT_SB_PAGES + 63) / 64)
#define SIFT_OFFMASK_WORDS		8
#define SIFT_SIMD_ALIGN			64

/* Zeroed storage for n of a type with a member aligned beyond MAXALIGN: palloc0 does not give that alignment */
#define sift_palloc0_aligned(T, n) ((T *) palloc_aligned(sizeof(T) * (n), _Alignof(T), MCXT_ALLOC_ZERO))

/* Limits */
#define SIFT_MAX_TERM_BYTES		255
#define SIFT_MAX_TF				255
#define SIFT_MAX_DL				PG_UINT16_MAX
#define SIFT_MAX_LEAVES			65535
#define SIFT_MAX_DEPTH			1024
#define SIFT_MAX_PHRASE			4096
#define SIFT_MAX_DOC_TERMS		(1 << 20)
#define SIFT_LANES				8

StaticAssertDecl(BLCKSZ == 8192, "sift requires BLCKSZ 8192");
StaticAssertDecl(MaxHeapTuplesPerPage <= SIFT_OFFMASK_WORDS * 64,
				 "heap offsets must fit the 512-bit offset mask");

/* Document key: heap block << 16 | offset (48 bits used); sorts in ctid order */
typedef uint64 SiftKey;

static inline SiftKey
sift_key_from_tid(ItemPointer tid)
{
	return ((uint64) ItemPointerGetBlockNumberNoCheck(tid) << 16) |
		ItemPointerGetOffsetNumberNoCheck(tid);
}

static inline void
sift_key_to_tid(SiftKey key, ItemPointer tid)
{
	ItemPointerSet(tid, (BlockNumber) (key >> 16), (OffsetNumber) (key & 0xFFFF));
}

static inline BlockNumber
sift_key_block(SiftKey key)
{
	return (BlockNumber) (key >> 16);
}

static inline uint32
sift_block_sb(BlockNumber blk)
{
	return blk >> SIFT_SB_SHIFT;
}

/* Longest name of a text search configuration as the stemmer option (the metapage keeps it) */
#define SIFT_TSCONFIG_BYTES	128

/* Index reloptions (amoptions); strings are offsets from the struct start */
/* A relation for a message: "name", or OID n when it was dropped */
extern const char *sift_rel_label(Oid relid);

typedef struct SiftMaintOptions
{
	int32		vl_len_;
	bool		enabled;
	int			delay;
	int			wal_rate;
} SiftMaintOptions;

typedef struct SiftOptions
{
	SiftMaintOptions maintenance;
	double		k1;
	double		b;
	int			stemmer;		/* text search dictionary name, "" = none */
	bool		case_folding;
	bool		accent_folding;
	bool		accent_folding_set;	/* given in the options: with a text search configuration as stemmer the default is off */
	int			write_buffer_limit;	/* kB; seal the open write buffer above it */
	int			mutable_limit;	/* DEPRECATED ALIAS of write_buffer_limit: the 2.0.0 spelling, read by sift_amoptions only */
	int			vacuum_segments; /* directory entries VACUUM merges towards (maintenance only, not part of the format) */
	int			merge_fanin;	/* segments of a tier that trigger a merge (read at merge time, not part of the format) */
	int			build_segments; /* 0 = one per build participant */
	int			prefix_index;	/* longest word prefix (characters) indexed as a term, 0 = none */
	int			fields;			/* comma separated field names, "" = none */
	int			analyzer;		/* SIFT_ANALYZER_* */
	bool		positions;		/* CREATE INDEX stores word positions, so phrases are verified from the index */
	int			dead_rewrite_pct; /* percent of dead documents above which maintenance rewrites a lone segment (maintenance only, not part of the format) */
	bool		vacuum_truncate; /* VACUUM gives the free blocks at the end of the file back (maintenance only, not part of the format) */
} SiftOptions;

/* analyzer: keyword indexes the whole value as one term */
#define SIFT_ANALYZER_TEXT		0
#define SIFT_ANALYZER_KEYWORD	1

/*
 * prefix_index = n also indexes the first 1..n characters of every word as the term SEP prefix, so
 * a prefix query of up to n characters is one term lookup instead of an expansion.
 * Synthetic terms (prefixes, field words) start with a control byte, which no word does: they sort
 * before every word and no expansion reaches them.
 */
#define SIFT_PREFIX_SEP		'\x1E'
#define SIFT_MAX_PREFIX_INDEX	15
#define SIFT_SYNTHETIC_TERM(t)	((unsigned char) *(t) < ' ')

/*
 * fields = 'a,b' names the first sections of the indexed text, which is split at SIFT_FIELD_SEP
 * (a text without one is a single section).
 * Every section is searched by unqualified queries (they see the plain concatenation); the words of
 * a named section are also terms of their own, the byte SIFT_FIELD_BASE + k - 1 then the word
 * (k = 1.., prefix terms: that byte, SIFT_PREFIX_SEP, the prefix), which a query reaches as a:word.
 */
#define SIFT_FIELD_SEP		'\x1D'
#define SIFT_FIELD_BASE		0x10
#define SIFT_MAX_FIELDS		14
#define SIFT_FIELD_BYTE(k)	((char) (SIFT_FIELD_BASE + (k) - 1))
#define SIFT_FIELDS_BYTES	128
/* is the byte c the first of a term of one of the first n fields */
#define SIFT_FIELD_TERM(c, n)	((unsigned char) (c) >= SIFT_FIELD_BASE && (unsigned char) (c) < SIFT_FIELD_BASE + (n))

#define SIFT_DEFAULT_K1				1.2
#define SIFT_DEFAULT_B				0.75
#define SIFT_DEFAULT_WRITE_BUFFER_LIMIT	4096
#define SIFT_DEFAULT_VACUUM_SEGMENTS	2
/* segments of a size tier that merge (merge_fanin): fewer than the 8 of the column and table hosts, which are not measured at it */
#define SIFT_DEFAULT_MERGE_FANIN		4

/* Returns the index options with defaults filled in; never NULL */
extern const SiftOptions *sift_index_options(Relation index);
extern const char *sift_options_stemmer(const SiftOptions *opts);
extern const char *sift_options_fields(const SiftOptions *opts);

/* GUCs (defined in core/handler.c, except sift.simd in core/cpu.c) */
extern PGDLLIMPORT int sift_max_expansions;
extern PGDLLIMPORT bool sift_enable_scan;
extern PGDLLIMPORT bool sift_parallel_scan;
extern PGDLLIMPORT bool sift_rls_scores;
extern PGDLLIMPORT bool sift_async_maintenance;
extern PGDLLIMPORT int sift_maintenance_naptime;
/* Sleeps ms milliseconds on the process latch, interruptibly */
extern void sift_nap(long ms);
extern PGDLLIMPORT int sift_maintenance_cost_delay;
extern PGDLLIMPORT int sift_maintenance_wal_rate;
extern PGDLLIMPORT int sift_vacuum_rewrite_limit;
extern PGDLLIMPORT bool sift_prefetch;
extern PGDLLIMPORT bool sift_vis_page_cache;
extern PGDLLIMPORT int sift_format_version;	/* SIFT_F2_FMT_2_0..SIFT_F2_FMT_2_5 (sift.format_version) */
extern PGDLLIMPORT int sift_format_write_ceiling;	/* cluster ceiling on Format Major 2 writes (sift.format_write_ceiling) */
extern PGDLLIMPORT int sift_format_24_compat;	/* intra-Format 2.4 feature cap: base vs latest (sift.format_24_compat) */

static inline bool
sift_f24_ext_write_allowed(void)
{
	return sift_format_write_ceiling >= SIFT_F2_FMT_2_4 &&
		sift_format_24_compat >= SIFT_F24_COMPAT_LATEST;
}

static inline bool
sift_f25_write_allowed(void)
{
	return sift_format_write_ceiling >= SIFT_F2_FMT_2_5 &&
		sift_format_version >= SIFT_F2_FMT_2_5;
}

/*
 * Catalog OIDs of extension objects, cached per backend and reset by syscache
 * invalidation (the access methods, the schema, the functions and the operators:
 * DROP EXTENSION and CREATE EXTENSION give them new OIDs under a backend that
 * keeps the library). Fields are InvalidOid when the extension is not installed in
 * the current database. Any other OID of an extension object that a backend
 * remembers is read here, or looked up at each use.
 */
typedef struct SiftCatalog
{
	Oid			am;
	Oid			col_am;			/* sift_col */
	Oid			proj_am;
	Oid			preagg_am;
	Oid			scope_am;
	Oid			tbl_am;			/* sift_table */
	Oid			match_op;		/* text @@> text */
	Oid			match_func;		/* sift.match(text, text) */
	Oid			match_idx_func; /* sift.match_idx(text, text, oid) */
	Oid			score_func;		/* sift.score(tid) */
	Oid			max_score_func; /* sift.max_score(tid) */
	Oid			json_build_object_func; /* sift.json_build_object(VARIADIC "any") */
} SiftCatalog;

extern const SiftCatalog *sift_catalog(void);
/* The cache of the catalog is valid and says the database has no access method of the library; no catalog read, so a transaction that failed may ask */
extern bool sift_catalog_absent(void);

/*
 * A PG_TRY whose PG_CATCH swallows the error and goes on: errfinish() zeroed InterruptHoldoffCount and left the memory context where the error was raised, and the catch gives back
 * both as they were at the try, so the caller's RESUME_INTERRUPTS() and allocations find their own. The catch block still flushes (or copies) the error itself:
 *   SIFT_PG_TRY_QUIET(); { ... } SIFT_PG_CATCH_QUIET(); { FlushErrorState(); ... } SIFT_PG_END_TRY_QUIET();
 */
#define SIFT_PG_TRY_QUIET() \
	do { \
		volatile uint32 sift_quiet_holdoff = InterruptHoldoffCount; \
		MemoryContext volatile sift_quiet_cx = CurrentMemoryContext; \
		PG_TRY()
#define SIFT_PG_CATCH_QUIET() \
		PG_CATCH(); \
		InterruptHoldoffCount = sift_quiet_holdoff; \
		MemoryContextSwitchTo(sift_quiet_cx)
#define SIFT_PG_END_TRY_QUIET() \
		PG_END_TRY(); \
	} while (0)

extern void _PG_init(void);
extern void sift_relopt_alias_notice(const char *old, const char *new);
extern void sift_relopt_removed_notice(const char *name);

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_segfmt;
extern void sift_leak_test_init(void);
extern void sift_memcensus_init(void);
extern void sift_handler_test_gucs(void);
#endif

#endif							/* SIFT_H */
