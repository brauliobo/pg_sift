#ifndef SIFT_H
#define SIFT_H
extern void (*const sift_vtbl_core_host[])(void);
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
typedef struct SiftFilterSB SiftFilterSB;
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
extern SiftFilter *sift_filter_build(TIDBitmap *tbm, Size maxbytes, MemoryContext mcxt);
#define sift_filter_create ((SiftFilter *(*)(MemoryContext mcxt)) sift_vtbl_core_host[36])
#define sift_filter_add_page ((void (*)(SiftFilter *f, BlockNumber blk, const uint64 *offmask)) sift_vtbl_core_host[34])
#define sift_filter_sb ((const SiftFilterSB *(*)(const SiftFilter *f, uint32 sb)) sift_vtbl_core_host[37])
#define sift_filter_block ((void (*)(const SiftFilter *f, const SiftFilterSB *fs, int b, uint64 (*out)[SIFT_OFFMASK_WORDS])) sift_vtbl_core_host[35])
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
#define sift_spool_budget ((SiftSpool *(*)(Size budget)) sift_vtbl_core_host[107])
#define sift_spool_pool ((SiftSpool *(*)(SiftSpoolPool *pool)) sift_vtbl_core_host[112])
extern SiftSpool *sift_spool_shared(SiftSpoolArena *arena, FileSet *fs, const char *name);
extern SiftSpool *sift_spool_open(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref);
extern void sift_spool_delete(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref);
#define sift_spool_begin ((SiftSpool * (*)(void)) sift_vtbl_core_host[106])
#define sift_spool_write ((void (*)(SiftSpool *sp, const void *data, Size len)) sift_vtbl_core_host[116])
#define sift_spool_len ((uint64 (*)(const SiftSpool *sp)) sift_vtbl_core_host[110])
extern uint64 sift_spool_temp_bytes(const SiftSpool *sp);
extern bool sift_spool_spilled(const SiftSpool *sp);
#define sift_spool_rewind ((void (*)(SiftSpool *sp)) sift_vtbl_core_host[114])
#define sift_spool_read ((void (*)(SiftSpool *sp, void *dst, Size len)) sift_vtbl_core_host[113])
#define sift_spool_close ((void (*)(SiftSpool *sp)) sift_vtbl_core_host[108])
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
#define sift_fmt_duration ((const char *(*)(char *buf, size_t len, int64_t usecs)) sift_vtbl_core_host[40])
#define sift_fmt_bytes ((const char *(*)(char *buf, size_t len, uint64_t bytes)) sift_vtbl_core_host[38])
#define sift_fmt_count ((const char *(*)(char *buf, size_t len, uint64_t n)) sift_vtbl_core_host[39])
#define sift_fmt_ratio ((const char *(*)(char *buf, size_t len, uint64_t heap_bytes, uint64_t bytes)) sift_vtbl_core_host[41])
#define sift_fmt_size_summary ((const char *(*)(char *buf, size_t len, uint64_t bytes, uint64_t rows, uint64_t heap_bytes)) sift_vtbl_core_host[42])
#ifdef SIFT_TESTING
extern bool sift_test_quiet_build_notice;
#endif
#define sift_ux_should_emit_build ((bool (*)(int64_t elapsed_us, uint64_t rows, bool chose_by_itself, bool changed_format)) sift_vtbl_core_host[134])
#define sift_ux_should_emit_timing ((bool (*)(int64_t elapsed_us)) sift_vtbl_core_host[135])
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
#define sift_ux_build_line ((const char *(*)(char *buf, size_t len, const SiftUxOp *op)) sift_vtbl_core_host[131])
#define sift_ux_vacuum_line ((const char *(*)(char *buf, size_t len, const SiftUxOp *op)) sift_vtbl_core_host[137])
#define sift_ux_maintain_line ((const char *(*)(char *buf, size_t len, const SiftUxOp *op)) sift_vtbl_core_host[133])
#define sift_ux_upgrade_line ((const char *(*)(char *buf, size_t len, const SiftUxOp *op)) sift_vtbl_core_host[136])
#define sift_ux_check_line ((const char *(*)(char *buf, size_t len, const SiftUxOp *op)) sift_vtbl_core_host[132])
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
#include "core/cpu.h"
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
#define sift_bound_clear ((void (*)(SiftBound *b)) sift_vtbl_core_host[5])
#define sift_bound_push_key_i64 ((bool (*)(SiftBound *b, int64_t v, unsigned flags)) sift_vtbl_core_host[15])
#define sift_bound_push_key_null ((bool (*)(SiftBound *b, unsigned flags)) sift_vtbl_core_host[16])
#define sift_bound_push_tid ((bool (*)(SiftBound *b, uint64_t tid)) sift_vtbl_core_host[17])
#define sift_bound_pack ((void (*)(const SiftBound *b, uint8_t *out)) sift_vtbl_core_host[13])
#define sift_bound_unpack ((bool (*)(const uint8_t *in, SiftBound *b)) sift_vtbl_core_host[19])
#define sift_bound_cmp ((int (*)(const SiftBound *a, const SiftBound *b)) sift_vtbl_core_host[6])
#define sift_bound_depth ((uint32_t (*)(const SiftBound *a, const SiftBound *b)) sift_vtbl_core_host[7])
#define sift_bound_prefix_next ((bool (*)(const SiftBound *p, SiftBound *out)) sift_vtbl_core_host[14])
#define sift_range_overlap ((bool (*)(const SiftRange *a, const SiftRange *b)) sift_vtbl_core_host[89])
#define sift_range_contains ((bool (*)(const SiftRange *r, const SiftBound *key)) sift_vtbl_core_host[88])
#define sift_range_apart ((uint32_t (*)(const SiftRange *r, const uint64_t *weight, uint32_t n, uint32_t *out)) sift_vtbl_core_host[87])
typedef struct SiftKeyRange
{
	SiftRange	keys;
	bool		shared;
} SiftKeyRange;
typedef const SiftBound *(*SiftBoundAt) (const void *refs, uint32_t i);
#define sift_range_span ((void (*)(const void *refs, SiftBoundAt at, uint32_t n, const SiftRange *keys, bool shared, uint32_t *first, uint32_t *last)) sift_vtbl_core_host[90])
#define sift_prefix_range ((void (*)(const SiftBound *prefix, uint32_t ncomp, SiftRange *out)) sift_vtbl_core_host[81])
#define SIFT_METAPAGE_BLKNO		0
typedef enum SiftPageType
{
	SIFT_PT_META = 1,
	SIFT_PT_DIRECTORY,
	SIFT_PT_SEGHEADER,			/* immutable segment header */
	SIFT_PT_DATA,				/* immutable segment byte stream */
	SIFT_PT_LIVE,				/* liveness bits / dirty-SB bitmap */
	SIFT_PT_WBUFHEADER,			/* write buffer lane headers */
	SIFT_PT_WBUFDATA,			/* write buffer doc records */
	SIFT_PT_FREELIST,			/* free extent records */
	SIFT_PT_FREE,				/* unused, reclaimable */
	SIFT_PT_DIRROOT,			/* root of a chained directory (SiftChainRootData): gen = the directory version that wrote it */
	SIFT_PT_DIRLEAF,			/* run of directory entries of a chained directory (SiftChainLeafData): gen = the directory version that wrote it */
	SIFT_PT_PARTDIR = 32,		/* level-1 partition directory node (core/manifest.h) */
	SIFT_PT_PARTLIST,			/* level-2 part list of one partition (core/manifest.h) */
	SIFT_PT_PARTHDR,			/* part header with its section directory (col/part_format.h) */
	SIFT_PT_EXTLIST,			/* indirect extent list of a part (core/extent.h) */
	SIFT_PT_DELVEC,				/* deletion vector (col/delvec.h) */
	SIFT_PT_L0_SLAB,			/* OLTP micro-batches of one partition (col/l0_slab.h) */
	SIFT_PT_PEND_DEL,			/* pending deletes of one partition (col/pend_del.h) */
	SIFT_PT_FSM_META,			/* allocator root (core/fsm.h) */
	SIFT_PT_FSM_PAGE,			/* allocator extent list (core/fsm.h) */
	SIFT_PT_SCOPEDIR,			/* copy on write directory of the scope summary parts (core/manifest.h) */
	SIFT_PT_COL_DELTA,			/* reserved */
	SIFT_PT_PACKED_PART,		/* sealed container of up to 16 tiny inline parts (col/part_format.h) */
	SIFT_PT_TIERDIR = 45,		/* chained copy on write directory of the remote parts of a relation and their time to live ("TRDR", core/f2/meta.h) */
	SIFT_PT_KEYJRNL,			/* the key journal of a parent index: its header and the pages of its records ("KJRN", col/f2/journal.h) */
	SIFT_PT_COL_DELTA_DIR,		/* radix-indexed directory of SIFT_PT_COL_DELTA data pages ("CDDR", table/f2/col_delta/ffi.h) */
	SIFT_PT_FSM_SLABS,			/* a page of the chain of the metadata slabs that the allocator root has no room for ("FSLB", core/f2/fsm/fsm.h) */
	SIFT_PT_PART_TAIL			/* mutable per-partition tail page ("PTAL", core/f2/manifest/manifest.h) */,
	SIFT_PT_DERIVED_LINK = 50,	/* "DLNK" */
	SIFT_PT_PACK_OWNERS = 51
} SiftPageType;
StaticAssertDecl(SIFT_PT_SCOPEDIR == 41, "SIFT_PT_SCOPEDIR is page type 41");
StaticAssertDecl(SIFT_PT_PACKED_PART == 43, "SIFT_PT_PACKED_PART is page type 43");
StaticAssertDecl(SIFT_PT_TIERDIR == 45, "SIFT_PT_TIERDIR is page type 45");
StaticAssertDecl(SIFT_PT_KEYJRNL == 46, "SIFT_PT_KEYJRNL is page type 46");
StaticAssertDecl(SIFT_PT_COL_DELTA_DIR == 47, "SIFT_PT_COL_DELTA_DIR is page type 47");
StaticAssertDecl(SIFT_PT_FSM_SLABS == 48, "SIFT_PT_FSM_SLABS is page type 48");
StaticAssertDecl(SIFT_PT_PART_TAIL == 49, "SIFT_PT_PART_TAIL is page type 49");
StaticAssertDecl(SIFT_PT_DERIVED_LINK == 50, "SIFT_PT_DERIVED_LINK is page type 50");
typedef struct SiftPageOpaqueData
{
	uint16		type;			/* SiftPageType */
	uint16		flags;
	uint32		part_id;		/* owning partition of a format major 2 page, 0 for the pages that belong to none (meta, allocator) and for all of format major 1 */
	uint64		gen;			/* owning segment generation; 0 for meta/dir */
} SiftPageOpaqueData;
typedef SiftPageOpaqueData *SiftPageOpaque;
#define SiftPageGetOpaque(page) ((SiftPageOpaque) PageGetSpecialPointer((Page) (page)))
#define SIFT_PAGE_DATA_OFFSET	MAXALIGN(SizeOfPageHeaderData)
#define SIFT_PAGE_PAYLOAD \
	(BLCKSZ - SIFT_PAGE_DATA_OFFSET - MAXALIGN(sizeof(SiftPageOpaqueData)))
#define SIFT_PAYLOAD_PAGE(b)	((b) / SIFT_PAGE_PAYLOAD)
#define SIFT_PAYLOAD_OFF(b)		((b) % SIFT_PAGE_PAYLOAD)
#define SIFT_PAYLOAD_PAGES(n)	(((n) + SIFT_PAGE_PAYLOAD - 1) / SIFT_PAGE_PAYLOAD)
#define SIFT_PAYLOAD_BYTES(np)	((uint64) (np) * SIFT_PAGE_PAYLOAD)
#define SiftPageGetData(page)	((char *) (page) + SIFT_PAGE_DATA_OFFSET)
#define SiftPageGetUsed(page)	((uint32) (((PageHeader) (page))->pd_lower - SIFT_PAGE_DATA_OFFSET))
#define SiftPageSetUsed(page, n) (((PageHeader) (page))->pd_lower = SIFT_PAGE_DATA_OFFSET + (n))
static inline bool
sift_page_layout_ok(const char *page)
{
	const PageHeaderData *ph = (const PageHeaderData *) page;
	uint16		lower = __atomic_load_n(&ph->pd_lower, __ATOMIC_RELAXED);
	return ph->pd_special == BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData)) &&
		lower >= SIFT_PAGE_DATA_OFFSET && lower <= ph->pd_upper && ph->pd_upper <= ph->pd_special &&
		(ph->pd_upper == ph->pd_special || SiftPageGetOpaque(page)->type == SIFT_PT_FSM_META);
}
extern const char *sift_index_ident(Relation index);
#define SIFT_CORRUPT(index, ...) \
	SIFT_DAMAGE_INDEX(index, \
					  errmsg("sift index \"%s\" is corrupted", RelationGetRelationName(index)), \
					  errdetail(__VA_ARGS__), \
					  errhint("REINDEX INDEX %s rebuilds it from the table.", sift_index_ident(index)))
#define SIFT_SEG_CORRUPT(index, gen, ...) \
	SIFT_DAMAGE_INDEX(index, \
					  errmsg("sift index \"%s\" segment %llu is corrupted", RelationGetRelationName(index), (unsigned long long) (gen)), \
					  errdetail(__VA_ARGS__), \
					  errhint("REINDEX INDEX %s rebuilds it from the table.", sift_index_ident(index)))
extern void sift_page_init(Page page, SiftPageType type, uint64 gen);
extern void sift_log_pages(Relation index, Buffer *bufs, Page *srcs, int n);
#include <setjmp.h>
#include <stdatomic.h>
#define SIFT_ARENA_ALIGN	64
typedef struct SiftArena
{
	uint8	   *base;			/* SIFT_ARENA_ALIGN-aligned slab */
	size_t		cap;
	size_t		used;
	size_t		high_water;
} SiftArena;
typedef size_t SiftArenaMark;
static inline void
sift_arena_init(SiftArena *a, void *slab, size_t cap)
{
	Assert(((uintptr_t) slab & (SIFT_ARENA_ALIGN - 1)) == 0);
	a->base = slab;
	a->cap = cap;
	a->used = 0;
	a->high_water = 0;
}
static inline void *
sift_arena_alloc(SiftArena *a, size_t n, size_t align)
{
	const size_t pad = (size_t) (-((uintptr_t) a->base + a->used)) & (align - 1);
	size_t		off;
	if (unlikely(pad > a->cap - a->used || n > a->cap - a->used - pad))
		return NULL;
	off = a->used + pad;
	a->used = off + n;
	if (a->used > a->high_water)
		a->high_water = a->used;
	return a->base + off;
}
static inline void *
sift_arena_alloc0(SiftArena *a, size_t n, size_t align)
{
	void	   *p = sift_arena_alloc(a, n, align);
	if (likely(p != NULL))
		memset(p, 0, n);
	return p;
}
static inline SiftArenaMark
sift_arena_mark(const SiftArena *a)
{
	return a->used;
}
static inline void
sift_arena_rewind(SiftArena *a, SiftArenaMark m)
{
	a->used = m;
}
static inline void
sift_arena_reset(SiftArena *a)
{
	a->used = 0;
}
#define sift_arena_create ((SiftArena *(*)(MemoryContext cx, size_t cap)) sift_vtbl_core_host[3])
typedef enum SiftErrCode
{
	SIFT_OK = 0,
	SIFT_ERR_CORRUPT,			/* XX001 */
	SIFT_ERR_UNSUPPORTED,		/* 0A000 */
	SIFT_ERR_RANGE,				/* 22003 */
	SIFT_ERR_INVALID_PARAM,		/* 22023 */
	SIFT_ERR_LIMIT,				/* 54000 */
	SIFT_ERR_ARENA_FULL,		/* arg0: bytes asked, arg1: bytes left; the leader runs the work on the backend path */
	SIFT_ERR_SERIAL,			/* what the worker holds is not for a worker (a value it does not fold): nothing of it is done, and the leader runs it on the backend path */
	SIFT_ERR_WORK_MEM			/* the leader spills */
} SiftErrCode;
typedef struct SiftErr
{
	SiftErrCode code;
	uint32		arg0;
	uint32		arg1;
	const char *hint;			/* a string literal (SIFT_ERR_UNSUPPORTED) */
	char		msg[96];		/* the message of the error, cut at its length */
} SiftErr;
typedef struct SiftScope
{
	SiftArena  *arena;
	SiftErr    *err;
	struct SiftScope *prev;
	jmp_buf    *jmp;			/* of the frame sift_throw unwinds to; NULL for a caller that never throws (Rust) */
} SiftScope;
extern _Thread_local SiftScope *sift_scope;
static inline bool
sift_arena_scoped(void)
{
	return sift_scope != NULL;
}
static inline void
sift_scope_enter(SiftScope *sc, SiftArena *a, SiftErr *err, jmp_buf *jmp)
{
	memset(err, 0, sizeof(*err));
	sc->arena = a;
	sc->err = err;
	sc->prev = sift_scope;
	sc->jmp = jmp;
	sift_scope = sc;
}
static inline void
sift_scope_leave(SiftScope *sc)
{
	sift_scope = sc->prev;
}
#define SIFT_ARENA_TRY(a, err) \
	SiftScope	sift_sc_; \
	jmp_buf		sift_jmp_; \
	sift_scope_enter(&sift_sc_, (a), (err), &sift_jmp_); \
	if (_setjmp(sift_jmp_) == 0) \
	{
#define SIFT_ARENA_END \
		sift_scope_leave(&sift_sc_); \
		return true; \
	} \
	sift_scope_leave(&sift_sc_); \
	return false;
extern void sift_throw(SiftErrCode code, const char *hint, const char *fmt,...) pg_attribute_printf(3, 4) __attribute__((noreturn));
#define SIFT_FAIL_CORRUPT(...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_CORRUPT, NULL, __VA_ARGS__); \
		SIFT_DAMAGE_DATA(NULL, errmsg(__VA_ARGS__)); \
	} while (0)
#define SIFT_FAIL_UNSUPPORTED(hint, ...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_UNSUPPORTED, hint, __VA_ARGS__); \
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg(__VA_ARGS__), errhint("%s", hint))); \
	} while (0)
#define SIFT_FAIL_RANGE(...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_RANGE, NULL, __VA_ARGS__); \
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg(__VA_ARGS__))); \
	} while (0)
#define SIFT_FAIL_INVALID(...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_INVALID_PARAM, NULL, __VA_ARGS__); \
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg(__VA_ARGS__))); \
	} while (0)
#define sift_alloc ((void *(*)(size_t n)) sift_vtbl_core_host[0])
#define sift_alloc0 ((void *(*)(size_t n)) sift_vtbl_core_host[1])
#define sift_alloc_aligned ((void *(*)(size_t n, size_t align)) sift_vtbl_core_host[2])
#define sift_free ((void (*)(void *p)) sift_vtbl_core_host[43])
typedef struct SiftErrLatch
{
	_Atomic uint32 state;
	SiftErr		first;
} SiftErrLatch;
#define sift_errlatch_init ((void (*)(SiftErrLatch *latch)) sift_vtbl_core_host[31])
#define sift_errlatch_post ((bool (*)(SiftErrLatch *latch, const SiftErr *err)) sift_vtbl_core_host[33])
#define sift_errlatch_peek ((bool (*)(const SiftErrLatch *latch)) sift_vtbl_core_host[32])
#define sift_errlatch_get ((bool (*)(const SiftErrLatch *latch, SiftErr *err)) sift_vtbl_core_host[30])
#define sift_err_fill ((void (*)(SiftErr *err, SiftErrCode code, uint32 arg0, uint32 arg1, const char *msg)) sift_vtbl_core_host[29])
extern void sift_err_rethrow(Relation rel, const SiftErr *err) __attribute__((noreturn));
typedef bool (*SiftTopKBetter) (const void *a, const void *b, const void *ctx);
struct SiftParTopK;
typedef bool (*SiftTopKStore) (void *dst, const void *cand, struct SiftParTopK *tk);
typedef struct SiftParTopK
{
	uint8	   *slot;			/* k elements of elem_size bytes: a binary heap, the worst at slot 0 */
	size_t		elem_size;
	uint32		k;
	uint32		n;
	SiftArena	str;			/* what store copies: the bytes behind the elements */
	SiftTopKBetter better;
	SiftTopKStore store;		/* NULL: the candidate is copied as it is */
	const void *ctx;
} SiftParTopK;
#define sift_par_topk_init ((bool (*)(SiftParTopK *tk, SiftArena *a, uint32 k, size_t elem_size, size_t str_bytes, SiftTopKBetter better, SiftTopKStore store, const void *ctx)) sift_vtbl_core_host[78])
#define sift_par_topk_offer ((bool (*)(SiftParTopK *tk, const void *cand)) sift_vtbl_core_host[80])
static inline const void *
sift_par_topk_worst(const SiftParTopK *tk)
{
	return tk->n == tk->k ? tk->slot : NULL;
}
#define sift_par_topk_merge ((bool (*)(SiftParTopK *const *heap, int nw, SiftArena *out, const void ***sorted, uint32 *n)) sift_vtbl_core_host[79])
typedef struct SiftAtomicBound
{
	_Atomic uint64 key;
} SiftAtomicBound;
#define sift_bound_init ((void (*)(SiftAtomicBound *b, uint64 key)) sift_vtbl_core_host[9])
#define sift_bound_load ((uint64 (*)(const SiftAtomicBound *b)) sift_vtbl_core_host[12])
#define sift_bound_raise ((void (*)(SiftAtomicBound *b, uint64 key)) sift_vtbl_core_host[18])
#define sift_bound_key_i64 ((uint64 (*)(int64 v, bool desc)) sift_vtbl_core_host[11])
#define sift_bound_key_f32 ((uint64 (*)(float v)) sift_vtbl_core_host[10])
#define sift_bound_f32 ((float (*)(uint64 key)) sift_vtbl_core_host[8])
#define SIFT_SB_MIN		256
static inline void
sift_sb_reset(StringInfo s)
{
	s->len = 0;
	s->cursor = 0;
	s->data[0] = '\0';
}
static inline void
sift_sb_init(StringInfo s)
{
	if (likely(!sift_arena_scoped()))
	{
		initStringInfo(s);
		return;
	}
	s->data = sift_alloc(SIFT_SB_MIN);
	s->maxlen = SIFT_SB_MIN;
	sift_sb_reset(s);
}
static inline void
sift_sb_need(StringInfo s, int n)
{
	if (likely(!sift_arena_scoped()))
		enlargeStringInfo(s, n);
	else if (unlikely(s->len + n >= s->maxlen))
	{
		int			cap = Max(2 * s->maxlen, s->len + n + 1);
		char	   *grown = sift_alloc(cap);
		memcpy(grown, s->data, s->len + 1);
		s->data = grown;
		s->maxlen = cap;
	}
}
static inline void
sift_sb_append(StringInfo s, const void *src, int n)
{
	sift_sb_need(s, n);
	memcpy(s->data + s->len, src, n);
	s->len += n;
	s->data[s->len] = '\0';
}
static inline void
sift_sb_char(StringInfo s, char c)
{
	sift_sb_append(s, &c, 1);
}
static inline void
sift_sb_pad8(StringInfo s)
{
	static const char zeros[8] = {0};
	if (s->len & 7)
		sift_sb_append(s, zeros, 8 - (s->len & 7));
}
#define SIFT_RADIX_BITS		6
#define SIFT_RADIX_PARTS	(1 << SIFT_RADIX_BITS)
#define SIFT_RADIX_LINE		64
typedef struct SiftRadixBlock SiftRadixBlock;
typedef struct SiftRadixStream
{
	SiftRadixBlock *head;
	SiftRadixBlock *tail;
	uint64		nrec;
} SiftRadixStream;
typedef struct SiftRadixOut
{
	SiftArena  *arena;
	uint32		block_max;
	SiftRadixStream st[SIFT_RADIX_PARTS];
	uint8		fill[SIFT_RADIX_PARTS];
	_Alignas(64) uint8 line[SIFT_RADIX_PARTS][SIFT_RADIX_LINE];
} SiftRadixOut;
static inline uint32
sift_radix_part(uint64 h)
{
	return (uint32) (h >> (64 - SIFT_RADIX_BITS));
}
#define sift_radix_simd_init ((void (*)(void)) sift_vtbl_core_host[86])
#define sift_radix_init ((void (*)(SiftRadixOut *o, SiftArena *a)) sift_vtbl_core_host[82])
#define sift_radix_publish ((void (*)(void)) sift_vtbl_core_host[83])
#define sift_radix_reserve_flush ((void *(*)(SiftRadixOut *o, uint32 p, uint32 len)) sift_vtbl_core_host[84])
static inline void *
sift_radix_reserve(SiftRadixOut *o, uint32 p, uint32 len)
{
	const uint32 fill = o->fill[p];
	if (len > SIFT_RADIX_LINE - fill)
		return sift_radix_reserve_flush(o, p, len);
	o->fill[p] = fill + len;
	o->st[p].nrec++;
	return o->line[p] + fill;
}
static inline bool
sift_radix_put(SiftRadixOut *o, uint32 p, const void *rec, uint32 len)
{
	void	   *dst = sift_radix_reserve(o, p, len);
	if (dst == NULL)
		return false;
	memcpy(dst, rec, len);
	return true;
}
typedef bool (*SiftRadixChunkFn) (void *arg, const uint8 *data, uint32 len);
#define sift_radix_scan ((bool (*)(const SiftRadixOut *o, uint32 p, SiftRadixChunkFn fn, void *arg)) sift_vtbl_core_host[85])
static inline uint64
sift_radix_nrec(const SiftRadixOut *o, uint32 p)
{
	return o->st[p].nrec;
}
#endif /* SIFT_H */
