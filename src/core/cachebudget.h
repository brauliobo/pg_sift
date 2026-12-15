/*
 * core/cachebudget.h - the one memory budget of everything a backend keeps for its next statement.
 *
 * Every persistent per-backend cache (parsed dictionaries, bm25 segments, joined-table rows, write-buffer leaves, tombstone logs, ...) allocates in a context of its own that is
 * a child of SiftBackendCacheContext (sift_cache_create_context), and the entries of a cache that are large are a context of their own under it, so that dropping an
 * entry gives its bytes back to the context. sift.backend_cache_kb is the most that tree may allocate, as MemoryContextMemAllocated measures it, whatever the statements the
 * backend has run: a cache that needs room asks sift_cache_room() before it allocates, and the entry used the longest ago in any of the caches, that nobody pins, goes first.
 */
#ifndef SIFT_CACHEBUDGET_H
#define SIFT_CACHEBUDGET_H

#include "core/host.h"

#define SIFT_CACHE_MAX_KINDS 128

/* lookups of a cache that found an entry and that did not, since the backend started (sift.cache_stats) */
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
static inline void sift_cache_stats_note(SiftCacheClass cls, bool hit) { (void) cls; (void) hit; }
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
/* sift._test_cache_stress: every ask for room first drops all that nobody pins, the worst order of evictions a budget can make */
extern PGDLLIMPORT bool sift_cache_stress;
#endif

extern void sift_cache_budget_define_gucs(void);
extern MemoryContext sift_cache_root_context(void);
extern MemoryContext sift_cache_create_context(const char *name);

/*
 * An entry is built where an error frees it and where no eviction reaches it: its context is made under parent (sift_cache_create_context_in), filled, and only then adopted by
 * the budget, whole, together with the table slot that names it. An entry that is in the table is complete.
 */
extern MemoryContext sift_cache_create_context_in(MemoryContext parent, const char *name);
extern void sift_cache_adopt(MemoryContext cx);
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
extern void sift_cache_destroy_hash(struct HTAB *hash);
extern uint64 sift_cache_tick(void);

/* whether an entry last used at tick was used since the last transaction ended: a statement of this transaction may hold it, so a cache that keeps no count of its users does not evict it before the transaction does */
extern bool sift_cache_used_in_xact(uint64 tick);
extern void sift_cache_register(const SiftCacheKind *kind);

/* the registered cache i of the backend and the entries the budget evicted from it; NULL past the last */
extern const SiftCacheKind *sift_cache_kind_at(int i, uint64 *evictions);

/* MemoryContextMemAllocated of an entry's context, 0 for none */
extern Size sift_cache_cx_bytes(MemoryContext cx);

/* drops the oldest unpinned entries of any cache until need more bytes fit the limit; false when need alone passes it or what is left is pinned */
extern bool sift_cache_room(Size need);

/* after an entry is in (stamped with sift_cache_tick() last): drops the oldest others, never that entry, until the tree is under the limit again (the allocator rounds up to blocks); false when it still is not, and the entry is the statement's alone */
extern bool sift_cache_commit(void);

/* drops every entry nobody pins, from every cache, and gives the freed memory back to the system: what DISCARD ALL asks of a backend that goes to another client */
extern void sift_cache_discard_all(void);

/*
 * A context of the transaction whose bytes the backend keeps beside its statements and no eviction can drop (the rows a transaction locks one by one, table/f2/lock/touched.c):
 * they count in the budget until the context is reset or deleted, and the caches give up the room they take
 */
extern void sift_cache_charge(MemoryContext cx);

/* the bytes of the caches and of the charged context */
extern Size sift_cache_total_bytes(void);
extern bool sift_cache_budget_explicit(void);

/* Effective per-backend cache limit in bytes (auto-capped on tight RAM / high max_connections when at default). */
extern Size sift_cache_limit_bytes(void);
extern uint64 sift_cache_host_ram_bytes(void);
extern int	sift_cache_auto_cap_kb(int default_kb, uint64 ram_bytes, int max_conns);

/* The most a backend keeps of the state of a scan for the next statement: what a statement of the session may hold (work_mem), and never more than the caches together */
extern Size sift_cache_scan_bytes(void);

#endif
