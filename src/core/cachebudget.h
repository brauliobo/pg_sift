#ifndef SIFT_CACHEBUDGET_H
#define SIFT_CACHEBUDGET_H
#include "core/host.h"
#define SIFT_CACHE_MAX_KINDS 128
typedef struct SiftCacheCounts
{
	uint64		hits;
	uint64		misses;
} SiftCacheCounts;
typedef struct SiftCacheKind
{
	const char *name;
	uint64		(*oldest) (void *ctx);	/* the sift_cache_tick() of its least recently used entry nobody pins; UINT64_MAX when it has none */
	bool		(*evict_one) (void *ctx);	/* drops that entry; false when none could be dropped */
	void		(*evict_all) (void *ctx);	/* drops every entry nobody pins; NULL: calls evict_one(ctx) until false */
	SiftCacheCounts *counts;	/* NULL: the cache does not count its lookups */
	Size		(*bytes) (void *ctx);	/* the bytes its entries hold; NULL: it does not tell */
	void	   *ctx;
} SiftCacheKind;
static inline void
sift_cache_kind_evict_all(const SiftCacheKind *k)
{
	if (k->evict_all != NULL)
		k->evict_all(k->ctx);
	else
		while (k->evict_one(k->ctx))
			;
}
typedef enum SiftCacheClass
{
	SIFT_CACHE_CLS_PLAN = 0,	/* manifest / plan snapshot cache */
	SIFT_CACHE_CLS_PIN,			/* part pin cache */
	SIFT_CACHE_CLS_ZONE,		/* zone map cache */
	SIFT_CACHE_CLS_DICT,		/* dictionary cache */
	SIFT_CACHE_CLS_COUNT
} SiftCacheClass;
typedef struct SiftScanCacheStats
{
	uint64		hits[SIFT_CACHE_CLS_COUNT];
	uint64		misses[SIFT_CACHE_CLS_COUNT];
} SiftScanCacheStats;
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
static inline void
sift_cache_stats_note(SiftCacheClass cls, bool hit)
{
	(void) cls;
	(void) hit;
}
#else
extern PGDLLIMPORT SiftScanCacheStats *sift_active_cache_stats;
static inline void
sift_cache_stats_note(SiftCacheClass cls, bool hit)
{
	if (sift_active_cache_stats != NULL && (unsigned) cls < SIFT_CACHE_CLS_COUNT)
	{
		if (hit)
			sift_active_cache_stats->hits[cls]++;
		else
			sift_active_cache_stats->misses[cls]++;
	}
}
static inline SiftScanCacheStats *
sift_cache_stats_push(SiftScanCacheStats *st)
{
	SiftScanCacheStats *prev = sift_active_cache_stats;
	sift_active_cache_stats = st;
	return prev;
}
static inline void
sift_cache_stats_pop(SiftScanCacheStats *prev)
{
	sift_active_cache_stats = prev;
}
#endif
static inline bool
sift_cache_counted(SiftCacheCounts *c, bool hit)
{
	if (hit)
		c->hits++;
	else
		c->misses++;
	return hit;
}
extern PGDLLIMPORT int sift_backend_cache_kb;
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_cache_stress;
#endif
extern MemoryContext sift_cache_create_context(const char *name);
extern MemoryContext sift_cache_create_context_in(MemoryContext parent, const char *name);
extern void sift_cache_adopt_in(MemoryContext cx, MemoryContext parent);
extern void sift_cache_resync_context(MemoryContext cx);
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
#define sift_cache_delete_context(cx) MemoryContextDelete(cx)
#define sift_cache_free(ptr) pfree(ptr)
#else
extern void sift_cache_delete_context(MemoryContext cx);
extern void sift_cache_retire_context(MemoryContext cx);
extern void sift_cache_free(void *ptr);
#endif
struct HTAB;
extern uint64 sift_cache_tick(void);
extern void sift_cache_register(const SiftCacheKind *kind);
extern bool sift_cache_room(Size need);
/* after an entry is in (stamped with sift_cache_tick() last): drops the oldest others, never that entry, until the tree is under the limit again (the allocator rounds up to blocks); false when it still is not, and the entry is the statement's alone */
extern bool sift_cache_commit(void);
extern void sift_cache_discard_all(void);
extern Size sift_cache_total_bytes(void);
extern Size sift_cache_limit_bytes(void);
extern Size sift_cache_scan_bytes(void);
/*
 * core/memtrack.h - the memory a path holds, measured by the allocator and held to the budget its setting gives.
 *
 * Every byte a path allocates belongs to one of three budgets: work_mem (hash_mem for hash tables), maintenance_work_mem, or the caches of core/cachebudget.h.
 * A tracker names the memory context tree of a path and the slice of a budget it may hold; the path asks it for its pressure at a batch boundary (a row group, a
 * unit, a run, a pass) and cuts, spills or flushes when the tree has reached the soft limit. It reads MemoryContextMemAllocated, never a formula of its own.
 *
 * A budget is divided by the processes that share it and the operators that hold it at once, and never raised: a slice is under one unit of I/O only when the setting is.
 * The contexts a tracker owns have blocks of at most 256 kB, so that what they free goes back to the allocator, and a statement that held a lot trims the heap once.
 */
#ifndef SIFT_MEMTRACK_H
#define SIFT_MEMTRACK_H
typedef enum SiftMemPressure
{
	SIFT_MEM_OK = 0,			/* under the soft limit (80% of the budget) */
	SIFT_MEM_SOFT = 1,			/* the soft limit or over, under the hard limit (95%): cut, spill or flush now */
	SIFT_MEM_HARD = 2			/* the hard limit or over: spill at once or refuse */
} SiftMemPressure;
typedef enum SiftBudgetClass
{
	SIFT_BUDGET_WORK_MEM = 0,	/* work_mem */
	SIFT_BUDGET_HASH_MEM = 1,	/* work_mem * hash_mem_multiplier */
	SIFT_BUDGET_MAINT_MEM = 2	/* maintenance_work_mem */
} SiftBudgetClass;
#define SIFT_MEM_MIN_QUERY_BYTES	((Size) 256 * 1024)
#define SIFT_MEM_INIT_BLOCK			(8 * 1024)
#define SIFT_MEM_EXACT_BLOCK		(2 * 1024)	/* the blocks of sift_mem_allocset_exact_create */
#define SIFT_MEM_GEN_BLOCK			(64 * 1024)
#define SIFT_MEM_MAX_BLOCK			(256 * 1024)
#define SIFT_MEM_SOFT_PCT			80
#define SIFT_MEM_HARD_PCT			95
#define SIFT_MEM_POOL_MAX_INLINE	((Size) (MaxAllocSize / 2) - 1)
typedef struct SiftMemGrant
{
	MemoryContextCallback cleanup;
	Size		held;
} SiftMemGrant;
typedef struct SiftMemTracker
{
	const char *name;			/* what it measures: the row of sift._test_mem_highwater() */
	MemoryContext root_cx;		/* the tree MemoryContextMemAllocated measures */
	SiftBudgetClass cls;
	Size		budget;
	Size		soft_limit;
	Size		hard_limit;
	Size		peak_bytes;
	uint64		checks;			/* exact walks of the tree */
	uint32		sample_mask;	/* a power of two minus one: an inexact check in a row loop walks the tree once in sample_mask + 1 calls */
	uint32		sample_cnt;
	Size		last_used;
	Size		admitted_bytes;	/* bytes currently admitted to cluster-wide sift.max_server_memory_usage */
	bool		admit_denied;	/* true when cluster-wide admission refused growth: spill immediately */
	bool		owns_cx;		/* sift_mem_end() deletes root_cx */
	struct SiftMemTracker *parent;	/* server credit is held at the root */
	Size		base;			/* what the tree held when the tracker began (sift_mem_rebase): not counted */
} SiftMemTracker;
extern int	sift_mem_maint_kb(void);
extern Size sift_mem_raw_bytes(SiftBudgetClass cls);
extern Size sift_mem_par_budget(SiftBudgetClass cls, int nparticipants, int noperators);
extern Size sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators);
static inline Size
sift_mem_pool_cap(Size budget, uint32 nshares)
{
	const Size	share = budget / Max(nshares, 1U);
	return Max((Size) BLCKSZ, Min(share, SIFT_MEM_POOL_MAX_INLINE));
}
extern void sift_mem_init(SiftMemTracker *t, const char *name, MemoryContext parent_cx, bool create_child,
						  SiftBudgetClass cls, int nparticipants, int noperators);
extern void sift_mem_init_slice(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, SiftBudgetClass cls, Size budget);
extern void sift_mem_init_sub(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, Size slice_bytes);
extern void sift_mem_rebase(SiftMemTracker *t);
extern void sift_mem_commit(SiftMemGrant *grant, MemoryContext cx, Size bytes);
extern void sift_mem_end(SiftMemTracker *t);
extern Size sift_mem_used(SiftMemTracker *t);
extern SiftMemPressure sift_mem_shared_pressure(const SiftMemTracker *t);
extern SiftMemPressure sift_mem_pressure(SiftMemTracker *t, bool exact);
extern bool sift_mem_would_exceed(SiftMemTracker *t, Size extra);
extern void *sift_mem_alloc(SiftMemTracker *t, MemoryContext cx, Size bytes);
extern MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name);
extern MemoryContext sift_mem_generation_create(MemoryContext parent, const char *name);
/*
 * An AllocSet of 2 kB blocks: a chunk over 256 bytes is a block of its own size that pfree gives back, so arrays that grow by repalloc leave no
 * chunks of their smaller sizes on its free lists, and what it has allocated stays what its callers hold
 */
extern MemoryContext sift_mem_allocset_exact_create(MemoryContext parent, const char *name);
extern void sift_mem_release_os(Size freed_bytes);
extern void sift_mem_reset_release(MemoryContext cx);
extern void sift_mem_delete_release(MemoryContext cx);
extern void sift_mem_trim_os(void);
extern void sift_mem_note_freed(Size freed);
extern void sift_mem_trim_if_free(Size min_free_bytes);
typedef struct SiftRssReleaseReport
{
	uint64		rss_before_bytes;
	uint64		rss_after_bytes;
	uint64		released_bytes;
	uint64		budget_bytes;
	bool		trimmed;
} SiftRssReleaseReport;
static inline void
sift_budget_check(Size bytes, int budget_kb, const char *what, const char *setting, const char *hint)
{
	if (bytes > (Size) budget_kb * 1024)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s needs %zu kB, more than %s (%d kB)", what, (size_t) ((bytes + 1023) / 1024), setting, budget_kb),
						errhint("Raise %s%s%s.", setting, hint ? ", or " : "", hint ? hint : "")));
}
#ifdef SIFT_TESTING
extern void sift_mem_assert_within(SiftMemTracker *t);
extern void sift_mem_assert_sample(SiftMemTracker *t);
#define sift_mem_assert_sampled(t) \
	do { if (((t)->sample_cnt++ & (t)->sample_mask) == 0) sift_mem_assert_sample(t); } while (0)
#else
#define sift_mem_assert_within(t) ((void) 0)
#define sift_mem_assert_sampled(t) ((void) 0)
#endif
#endif							/* SIFT_MEMTRACK_H */
#endif
