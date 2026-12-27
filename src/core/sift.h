#ifndef SIFT_H
#define SIFT_H
#include "core/host.h"
#define SIFT_MAINT_ERRMSG_LEN	192
#define SIFT_META_QUARANTINED	0x00040000
extern PGDLLIMPORT bool sift_test_no_roots;	/* testing: write as before the flag (a string document is a missing key, no entry has it) */
#define SIFT_MAGIC				0x53494654	/* "SIFT" */
#define SIFT_FORMAT_MAJOR		1
#define SIFT_FORMAT2_MAJOR		2
#define SIFT_F2_FMT_2_1			1
#define SIFT_F2_FMT_2_3			3
#define SIFT_F2_FMT_2_4			4
#define SIFT_F2_FMT_2_5			5
#define SIFT_FORMAT2_MINOR		SIFT_F2_FMT_2_5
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
#define SIFT_WBUF_FORMAT_FIELDS	8
#define SIFT_SEGFMT_RANKBITS	1
#define SIFT_SEGFMT_POSBLK		4
#define SIFT_SEGFMT_F21			10
#define SIFT_SEGFMT_FMT11		11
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
#define sift_palloc0_aligned(T, n) ((T *) palloc_aligned(sizeof(T) * (n), _Alignof(T), MCXT_ALLOC_ZERO))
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
#define SIFT_TSCONFIG_BYTES	128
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
#define SIFT_ANALYZER_TEXT		0
#define SIFT_ANALYZER_KEYWORD	1
#define SIFT_MAX_PREFIX_INDEX	15
#define SIFT_FIELD_SEP		'\x1D'
#define SIFT_FIELD_BASE		0x10
#define SIFT_MAX_FIELDS		14
#define SIFT_FIELD_BYTE(k)	((char) (SIFT_FIELD_BASE + (k) - 1))
#define SIFT_FIELDS_BYTES	128
#define SIFT_DEFAULT_K1				1.2
#define SIFT_DEFAULT_B				0.75
#define SIFT_DEFAULT_WRITE_BUFFER_LIMIT	4096
extern const SiftOptions *sift_index_options(Relation index);
extern const char *sift_options_stemmer(const SiftOptions *opts);
extern const char *sift_options_fields(const SiftOptions *opts);
extern PGDLLIMPORT int sift_max_expansions;
extern PGDLLIMPORT bool sift_enable_scan;
extern PGDLLIMPORT bool sift_parallel_scan;
extern PGDLLIMPORT bool sift_rls_scores;
extern PGDLLIMPORT bool sift_async_maintenance;
extern PGDLLIMPORT int sift_maintenance_naptime;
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
#endif
#include "core/limits.h"
#define SIFT_GRANULE_ROWS	8192
#define sift_f2_granule_rows() ((int) sift_limit(f2_granule_rows, SIFT_GRANULE_ROWS))
typedef struct SiftExtent
{
	BlockNumber start;
	uint32		nblocks;
} SiftExtent;
typedef struct SiftExtVec
{
	SiftExtent *ext;
	int			n;
	int			cap;
} SiftExtVec;
/*
 * core/varint.h - LEB128 varints and zigzag, the one codec of the byte formats (posting positions, term blocks, bitmap lists,
 * write buffer row records). Portable (C library only).
 */
#include <stdint.h>
static inline uint8_t *
sift_put_varint(uint8_t *p, uint64_t x)
{
	for (; x >= 0x80; x >>= 7)
		*p++ = (uint8_t) (x | 0x80);
	*p++ = (uint8_t) x;
	return p;
}
static inline uint64_t
sift_zigzag(int64_t v)
{
	return ((uint64_t) v << 1) ^ (uint64_t) (v >> 63);
}
static inline int64_t
sift_unzigzag(uint64_t z)
{
	return (int64_t) (z >> 1) ^ -(int64_t) (z & 1);
}
#ifdef SIFT_TESTING
#include <stdlib.h>
enum
{
	SIFT_STEP_DICT_VICTIM_INSPECT,
	SIFT_STEP_GCACHE_VICTIM_INSPECT,
	SIFT_STEP_TRACKED_CONTEXT_LOOKUP,
	SIFT_STEP_TRACKED_CALLBACK_VISIT,
	SIFT_STEP_SCOPE_MAP_COMPARE,
	SIFT_STEP_LOCATE_RETRY,
	SIFT_STEP_UNIQUE_WARM_FP_PART,
	SIFT_STEP_UNIQUE_BUCKET_UNLINK,
	SIFT_STEP_COUNT
};
extern uint64_t sift_steps[SIFT_STEP_COUNT];
#define SIFT_STEP(counter) ((void) ++sift_steps[SIFT_STEP_##counter])
#define SIFT_ASSERT_STEPS_LE(counter, bound) \
	((void) (sift_steps[SIFT_STEP_##counter] <= (uint64_t) (bound) ? 0 : (abort(), 0)))
#define SIFT_LINEAR_WALK(iter, max_expected) uint64_t iter = (max_expected)
#define SIFT_WALK_STEP(iter) ((void) ((iter)-- ? 0 : (abort(), 0)))
#else
#define SIFT_STEP(counter) ((void) 0)
#define SIFT_ASSERT_STEPS_LE(counter, bound) ((void) 0)
#define SIFT_LINEAR_WALK(iter, max_expected) ((void) 0)
#define SIFT_WALK_STEP(iter) ((void) 0)
#endif
#define SIFT_FIXED_WALK(iter, bound) SIFT_LINEAR_WALK(iter, bound)
#define SIFT_DISJOINT_WALK(iter, total) SIFT_LINEAR_WALK(iter, total)
/*
 * core/ring.h - the slot a cache of a few entries takes next, round robin (a ring of memos, of kept blocks, of tests). The count is unsigned and the number of slots a power of two
 * (checked when it is compiled), so the slot is the low bits of a count that wraps at 2^32 without a jump; a signed count passes INT_MAX into undefined behavior and then gives a negative
 * remainder, which is an index before the array. Every ring of the extension counts through this header (scripts/lint.sh, ring-counter).
 */
typedef struct SiftRing
{
	uint32_t	count;			/* the slots handed out so far, modulo 2^32 */
} SiftRing;
#ifdef SIFT_TESTING
extern uint32_t sift_ring_test_start;
extern void sift_ring_test_note(const char *site, uint32_t at);
#endif
static inline uint32_t
sift_ring_take(SiftRing *ring, uint32_t mask, const char *site)
{
	uint32_t	at = ring->count++;
#ifdef SIFT_TESTING
	at += sift_ring_test_start;
	sift_ring_test_note(site, at);
#else
	(void) site;
#endif
	return at & mask;
}
#define SIFT_RING_SLOT_NAMED(ring, n, site) \
	((void) sizeof(char[((n) > 0 && ((n) & ((n) - 1)) == 0) ? 1 : -1]), sift_ring_take(&(ring), (uint32_t) (n) - 1, (site)))
#define SIFT_RING_SLOT(ring, n) SIFT_RING_SLOT_NAMED(ring, n, #ring)
/*
 * core/filter.h - a TIDBitmap of the heap tuples a filter keeps, as page and
 * offset masks per superblock.
 *
 * A ranked scan ANDs these masks into its candidate masks before scoring, so
 * documents the filter drops are never scored or verified. The mask is a
 * superset of the tuples that pass the filter (the bitmap's lossy pages keep
 * every offset), so the caller still evaluates the filter on the heap tuple.
 */
/* The pages of one superblock; the offset masks of its exact pages are rows [row, row + popcount(pages & ~lossy)) */
typedef struct SiftFilterSB
{
	uint32		sb;
	uint32		row;
	uint64		pages[SIFT_PAGEMASK_WORDS];
	uint64		lossy[SIFT_PAGEMASK_WORDS];		/* pages of which every offset is kept */
} SiftFilterSB;
typedef struct SiftFilter
{
	SiftFilterSB *sb;				/* ascending sb */
	int64		nsb;
	uint64	  (*row)[SIFT_OFFMASK_WORDS];
	int64		nrow;
	int64		exact_pages;
	int64		lossy_pages;
	int64		tuples;				/* offsets kept in the exact pages */
	MemoryContext mcxt;
	int64		capsb;
	int64		caprow;
} SiftFilter;
/*
 * Converts the bitmap into masks allocated in mcxt, using at most maxbytes for them (the superblock
 * headers aside): pages that do not fit are kept as lossy pages. The bitmap is not modified.
 */
extern SiftFilter *sift_filter_build(TIDBitmap *tbm, Size maxbytes, MemoryContext mcxt);
/*
 * A filter built page by page, in ascending block order, from exact masks (a BM25 match set: agg/search.c): create once, then reset
 * and add the pages of the next range. Lossy pages and the byte budget of sift_filter_build do not apply.
 */
extern SiftFilter *sift_filter_create(MemoryContext mcxt);
extern void sift_filter_add_page(SiftFilter *f, BlockNumber blk, const uint64 *offmask);
/* The masks of superblock sb, NULL when the filter keeps none of its pages */
extern const SiftFilterSB *sift_filter_sb(const SiftFilter *f, uint32 sb);
/* The offset masks of the SIFT_BLK_PAGES pages of block b, zero for the pages not kept */
extern void sift_filter_block(const SiftFilter *f, const SiftFilterSB *fs, int b, uint64 (*out)[SIFT_OFFMASK_WORDS]);
typedef struct SiftSpool SiftSpool;
typedef struct SiftSpoolPool
{
	Size		budget;
	Size		used;
} SiftSpoolPool;
typedef struct SiftSpoolArena
{
	slock_t		lock;
	Size		next;
	Size		free;
	pg_atomic_uint64 live;		/* bytes of blocks a spool still holds */
	Size		nblocks;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} SiftSpoolArena;
typedef struct SiftSpoolRef
{
	uint64		len;
	uint64		mem;
	Size		first;
} SiftSpoolRef;
extern Size sift_spool_arena_size(Size budget);
extern void sift_spool_arena_init(SiftSpoolArena *arena, Size budget);
extern Size sift_spool_arena_used(SiftSpoolArena *arena);
extern SiftSpool *sift_spool_budget(Size budget);
extern SiftSpool *sift_spool_pool(SiftSpoolPool *pool);
extern SiftSpool *sift_spool_shared(SiftSpoolArena *arena, FileSet *fs, const char *name);
extern SiftSpool *sift_spool_open(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref);
extern void sift_spool_delete(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref);
extern SiftSpool *sift_spool_begin(void);
extern void sift_spool_write(SiftSpool *sp, const void *data, Size len);
extern uint64 sift_spool_len(const SiftSpool *sp);
extern uint64 sift_spool_temp_bytes(const SiftSpool *sp);
extern bool sift_spool_spilled(const SiftSpool *sp);
extern void sift_spool_rewind(SiftSpool *sp);
extern void sift_spool_read(SiftSpool *sp, void *dst, Size len);
extern void sift_spool_close(SiftSpool *sp);
static inline Size
sift_alloc_bytes(Size n, Size width)
{
	if (width != 0 && n > SIZE_MAX / width)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a buffer of %zu items of %zu bytes is too large", n, width),
						errhint("Process fewer rows or narrower values at once.")));
	return n * width;
}
static inline void *
sift_vec_alloc(MemoryContext cx, Size len, Size pad, Size align)
{
	char	   *p;
	if (pad > SIZE_MAX - len)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a buffer of %zu bytes and %zu of padding is too large", len, pad),
						errhint("Process fewer rows or narrower values at once.")));
	p = MemoryContextAllocAligned(cx, len + pad, align, MCXT_ALLOC_HUGE);
	memset(p + len, 0, pad);
	return p;
}
static inline void *
sift_window_replace(MemoryContext cx, void *old, Size cap, Size pad, Size align)
{
	void	   *p = sift_vec_alloc(cx, cap, pad, align);
	if (old != NULL)
		pfree(old);
	return p;
}
static inline void *
sift_regrow_to(MemoryContext cx, void *p, Size bytes)
{
	return p != NULL ? repalloc_huge(p, bytes) : MemoryContextAllocHuge(cx, bytes);
}
#define sift_window_grow_safe(cx, buf, cap, newcap, width, pad, align) \
	((buf) = sift_window_replace((cx), (buf), sift_alloc_bytes((Size) (newcap), (width)), (pad), (align)), (cap) = (newcap))
#define sift_regrow_safe(cx, p, cap, newcap, width) \
	((p) = sift_regrow_to((cx), (p), sift_alloc_bytes((Size) (newcap), (width))), (cap) = (newcap))
#include <stdbool.h>
#include <stddef.h>
#define SIFT_UX_LINE		256		/* room for a summary line */
extern const char *sift_fmt_duration(char *buf, size_t len, int64_t usecs);
extern const char *sift_fmt_bytes(char *buf, size_t len, uint64_t bytes);
extern const char *sift_fmt_count(char *buf, size_t len, uint64_t n);
extern const char *sift_fmt_ratio(char *buf, size_t len, uint64_t heap_bytes, uint64_t bytes);
extern const char *sift_fmt_size_summary(char *buf, size_t len, uint64_t bytes, uint64_t rows, uint64_t heap_bytes);
#ifdef SIFT_TESTING
extern bool sift_test_quiet_build_notice;
#endif
extern bool sift_ux_should_emit_build(int64_t elapsed_us, uint64_t rows, bool chose_by_itself, bool changed_format);
extern bool sift_ux_should_emit_timing(int64_t elapsed_us);
typedef struct SiftUxOp
{
	const char *am;				/* "sift_col", "sift_table" or "sift" */
	const char *name;			/* the relation or index, quoted by the caller where it needs quotes */
	const char *noun;			/* what rows are: "rows" (default) or "docs" */
	const char *extra;			/* appended inside the parentheses of the line ("2 segments, Format 1.7"), or NULL */
	const char *format_before;	/* "1.x": the format an upgrade or a REINDEX left, or NULL */
	const char *format_after;	/* "2.0" */
	int64_t		elapsed_us;
	uint64_t	rows;
	uint64_t	dead_rows;		/* VACUUM: the dead rows it removed */
	uint64_t	parts_before;
	uint64_t	parts_after;
	uint64_t	granules;
	uint64_t	bytes_before;
	uint64_t	bytes;			/* what the relation takes now */
	uint64_t	heap_bytes;
	uint64_t	pages_before;
	uint64_t	pages_after;
	const char *shrink_deferred;	/* VACUUM: why the free end of the file stayed ("streaming standby"), or NULL */
	uint64_t	free_blocks;	/* the free blocks that stay with shrink_deferred */
} SiftUxOp;
extern const char *sift_ux_build_line(char *buf, size_t len, const SiftUxOp *op);
extern const char *sift_ux_vacuum_line(char *buf, size_t len, const SiftUxOp *op);
extern const char *sift_ux_maintain_line(char *buf, size_t len, const SiftUxOp *op);
extern const char *sift_ux_upgrade_line(char *buf, size_t len, const SiftUxOp *op);
extern const char *sift_ux_check_line(char *buf, size_t len, const SiftUxOp *op);
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
#define sift_damage_prepare()		((void) 0)
static inline int
sift_damage_report(const void *index)
{
	return 0;
}
#else
extern void sift_damage_prepare(void);
extern int	sift_damage_report(Relation index);
#endif
#define SIFT_DAMAGE_RAISE(code, ...)	ereport(ERROR, (errcode(code), __VA_ARGS__))
#define SIFT_DAMAGE_RECORD(index, code, ...) \
	do { \
		sift_damage_prepare(); \
		SIFT_DAMAGE_RAISE(code, __VA_ARGS__, sift_damage_report(index)); \
	} while (0)
#define SIFT_DAMAGE_INDEX(index, ...)	SIFT_DAMAGE_RECORD(index, ERRCODE_INDEX_CORRUPTED, __VA_ARGS__)
#define SIFT_DAMAGE_DATA(index, ...)	SIFT_DAMAGE_RECORD(index, ERRCODE_DATA_CORRUPTED, __VA_ARGS__)
#define SIFT_DAMAGE_OTHER_DATA(...)		SIFT_DAMAGE_RAISE(ERRCODE_DATA_CORRUPTED, __VA_ARGS__)
#define SIFT_DAMAGE_OTHER_INDEX(...)	SIFT_DAMAGE_RAISE(ERRCODE_INDEX_CORRUPTED, __VA_ARGS__)
typedef struct SiftRelocMap SiftRelocMap;
typedef void (*SiftRelocatePage) (Page page, const SiftRelocMap *map);
#include "core/popcount.h"
#define SIFT_SCOPE_MEAS_CAP		128
#define SIFT_SCOPE_MEAS_WORDS	(SIFT_SCOPE_MEAS_CAP / 64)
typedef struct SiftMeasMask
{
	uint64_t	w[SIFT_SCOPE_MEAS_WORDS];
} SiftMeasMask;
static inline bool
sift_mm_any(SiftMeasMask m)
{
	return (m.w[0] | m.w[1]) != 0;
}
#define SIFT_BOUND_COMPS	3		/* key components of a bound: three integers and the address are the most 38 bytes hold */
#define SIFT_BOUND_PAYLOAD	38
#define SIFT_BOUND_BYTES	40		/* a bound as stored (core/f1/page.h SiftChainRef.lo): the payload, zero padded */
#define SIFT_BOUND_TID_MAX	((UINT64_C(1) << 48) - 1)
#define SIFT_KEY_ORDER_MAX	8
#define SIFT_KEY_DESC			1
#define SIFT_KEY_NULLS_FIRST	2
typedef struct SiftBound
{
	uint8_t		len;			/* bytes of the encoding in use */
	uint8_t		ncomp;			/* its key components, the address not counted */
	uint8_t		bytes[SIFT_BOUND_PAYLOAD];
} SiftBound;
_Static_assert(sizeof(SiftBound) == SIFT_BOUND_BYTES, "a bound is the 40 bytes of a directory reference");
typedef struct SiftRange
{
	SiftBound	lo;
	SiftBound	hi;
} SiftRange;
extern void sift_bound_clear(SiftBound *b);
extern bool sift_bound_push_key_i64(SiftBound *b, int64_t v, unsigned flags);
extern bool sift_bound_push_key_null(SiftBound *b, unsigned flags);
extern bool sift_bound_push_tid(SiftBound *b, uint64_t tid);
extern void sift_bound_pack(const SiftBound *b, uint8_t *out);
extern bool sift_bound_unpack(const uint8_t *in, SiftBound *b);
extern int	sift_bound_cmp(const SiftBound *a, const SiftBound *b);
extern uint32_t sift_bound_depth(const SiftBound *a, const SiftBound *b);
extern bool sift_bound_prefix_next(const SiftBound *p, SiftBound *out);
extern bool sift_range_overlap(const SiftRange *a, const SiftRange *b);
extern bool sift_range_contains(const SiftRange *r, const SiftBound *key);
extern uint32_t sift_range_apart(const SiftRange *r, const uint64_t *weight, uint32_t n, uint32_t *out);
typedef struct SiftKeyRange
{
	SiftRange	keys;
	bool		shared;
} SiftKeyRange;
typedef const SiftBound *(*SiftBoundAt) (const void *refs, uint32_t i);
extern void sift_range_span(const void *refs, SiftBoundAt at, uint32_t n, const SiftRange *keys, bool shared, uint32_t *first, uint32_t *last);
extern void sift_prefix_range(const SiftBound *prefix, uint32_t ncomp, SiftRange *out);
#endif							/* SIFT_H */
