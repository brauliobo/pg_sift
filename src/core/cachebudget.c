/*
 * core/cachebudget.c - the budget the per-backend caches share (core/cachebudget.h).
 */
#include "postgres.h"

#include <limits.h>

#include "access/xact.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/compress.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/host.h"
#include "core/memtrack.h"
#include "core/shm/budget.h"

#define CACHE_BLOCK_MAX		(64 * 1024)
#define CACHE_TRIM_BYTES	((Size) 256 * 1024)
#define CACHE_IDLE_TRIM_FREE_BYTES	((Size) 2 * 1024 * 1024)
#define CACHE_SHM_REPORT_STEP	((Size) 64 * 1024)

/* Shrunk to 4 MB per-backend L1 handle table; hot columnar data/dicts/manifests live in unified SHM cache. */
int			sift_backend_cache_kb = 4 * 1024;

#ifdef SIFT_TESTING
bool		sift_cache_stress;
#endif

static MemoryContext cache_root;
static const SiftCacheKind *kinds[SIFT_CACHE_MAX_KINDS];
static int	nkinds;
static uint64 clock_now;
static Size reclaimed;
static Size total_bytes;
static Size reported_shm_bytes;
static bool evicting;
static uint64 xact_floor;
static MemoryContext charged;
static MemoryContextCallback charged_cb;

static void
sync_cluster_memory(Size now)
{
	if (sift_max_server_memory_usage == 0)
		return;
	if (now >= reported_shm_bytes + CACHE_SHM_REPORT_STEP)
	{
		sift_shm_backend_cache_note((int64) (now - reported_shm_bytes));
		reported_shm_bytes = now;
	}
	else if (reported_shm_bytes >= now + CACHE_SHM_REPORT_STEP)
	{
		sift_shm_backend_cache_note(-((int64) (reported_shm_bytes - now)));
		reported_shm_bytes = now;
	}
}

MemoryContext
sift_cache_root_context(void)
{
	if (cache_root == NULL)
		/* MEM[MEM-IDLE-08]: TopMemoryContext SiftBackendCacheContext root (1 KB min; capped by backend_cache_kb) */
		cache_root = AllocSetContextCreate(TopMemoryContext, "SiftBackendCacheContext", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX);
	return cache_root;
}

/* MEM[MEM-CORE-12]: cachebudget child ctx factory (1 KB init / 256 KB max; small sizes) */
MemoryContext
sift_cache_create_context_in(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX);
}

MemoryContext
sift_cache_create_context(const char *name)
{
	return sift_cache_create_context_in(sift_cache_root_context(), name);
}

void
sift_cache_adopt(MemoryContext cx)
{
	MemoryContextSetParent(cx, sift_cache_root_context());
}

static void
uncharge(void *arg)
{
	charged = NULL;
}

void
sift_cache_charge(MemoryContext cx)
{
	SIFT_INVARIANT(charged == NULL, "sift: a second context charged to the cache budget");
	charged = cx;
	charged_cb.func = uncharge;
	MemoryContextRegisterResetCallback(cx, &charged_cb);
}

static Size
cache_bytes(void)
{
	return (cache_root ? MemoryContextMemAllocated(cache_root, true) : 0) + (charged ? MemoryContextMemAllocated(charged, true) : 0);
}

Size
sift_cache_total_bytes(void)
{
	return cache_bytes();
}

static bool
in_budget(MemoryContext cx)
{
	for (; cx != NULL; cx = cx->parent)
		if (cx == cache_root || cx == charged)
			return true;
	return false;
}

void
sift_cache_delete_context(MemoryContext cx)
{
	if (evicting && in_budget(cx))
	{
		total_bytes -= MemoryContextMemAllocated(cx, true);
		evicting = false;
		MemoryContextDelete(cx);
		evicting = true;
		return;
	}
	MemoryContextDelete(cx);
}

void
sift_cache_free(void *ptr)
{
	MemoryContext cx = evicting ? GetMemoryChunkContext(ptr) : NULL;
	bool tracked = cx != NULL && in_budget(cx);
	Size before = tracked ? MemoryContextMemAllocated(cx, false) : 0;

	pfree(ptr);
	if (tracked)
		total_bytes -= before - MemoryContextMemAllocated(cx, false);
}

void
sift_cache_destroy_hash(HTAB *hash)
{
	MemoryContext cx = evicting ? GetMemoryChunkContext(hash) : NULL;

	if (cx != NULL && in_budget(cx))
		total_bytes -= MemoryContextMemAllocated(cx, true);
	hash_destroy(hash);
}

Size
sift_cache_scan_bytes(void)
{
	Size		cap = Min(sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1), (Size) sift_backend_cache_kb * 1024);
	SiftMemAdmitState pressure = sift_shm_mem_pressure(0);

	if (pressure == SIFT_ADMIT_DENY)
		return Min(cap, SIFT_MEM_MIN_QUERY_BYTES);
	if (pressure == SIFT_ADMIT_SPILL)
		return Min(cap, Max(cap / 2, SIFT_MEM_MIN_QUERY_BYTES));
	return cap;
}

uint64
sift_cache_tick(void)
{
	sift_xact_touch();
	return ++clock_now;
}

bool
sift_cache_used_in_xact(uint64 tick)
{
	return tick > xact_floor;
}

void
sift_cache_register(const SiftCacheKind *kind)
{
	SIFT_INVARIANT(nkinds < SIFT_CACHE_MAX_KINDS, "sift: more caches than the %d of core/cachebudget.h", SIFT_CACHE_MAX_KINDS);
	kinds[nkinds++] = kind;
}

/* The kinds' oldest ticks, read once for a run of evictions: dropping an entry of one kind changes that kind's oldest alone */
typedef struct EvictRun
{
	uint64		oldest[SIFT_CACHE_MAX_KINDS];
} EvictRun;

static void
evict_begin(EvictRun *run)
{
	for (int i = 0; i < nkinds; i++)
		run->oldest[i] = kinds[i]->oldest();
}

static void
note_reclaimed(Size before, Size after)
{
	Size freed = before - Min(before, after);

	reclaimed += freed;
	sift_mem_note_freed(freed);
}

static bool
evict_oldest(EvictRun *run, uint64 keep_from)
{
	int			victim = -1;
	uint64		best = UINT64_MAX;
	Size		before = total_bytes;

	for (int i = 0; i < nkinds; i++)
		if (run->oldest[i] < best)
		{
			best = run->oldest[i];
			victim = i;
		}
	if (victim < 0 || best >= keep_from || !kinds[victim]->evict_one())
		return false;
	run->oldest[victim] = kinds[victim]->oldest();
	note_reclaimed(before, total_bytes);
	return true;
}

static void
trim_reclaimed(void)
{
	if (reclaimed < CACHE_TRIM_BYTES)
		return;
	sift_mem_release_os(reclaimed);
	reclaimed = 0;
}

static bool
evict_to(Size limit, uint64 keep_from)
{
	EvictRun run;
	bool fits = true;

	evict_begin(&run);
	evicting = true;
	PG_TRY();
	{
#ifdef SIFT_TESTING
		if (sift_cache_stress)
			while (evict_oldest(&run, keep_from))
				;
#endif
		while (fits && total_bytes > limit)
			fits = evict_oldest(&run, keep_from);
	}
	PG_FINALLY();
	{
		evicting = false;
	}
	PG_END_TRY();
	return fits;
}

/* Drops the oldest unpinned entries used before keep_from until need more bytes fit the limit */
static bool
make_room(Size need, uint64 keep_from)
{
	Size		limit = (Size) sift_backend_cache_kb * 1024;
	SiftMemAdmitState pressure = sift_shm_mem_pressure(need);
	bool		fits;

	if (pressure == SIFT_ADMIT_DENY)
		limit = 0;
	else if (pressure == SIFT_ADMIT_SPILL)
		limit /= 2;
	fits = need <= limit;
	total_bytes = cache_bytes();
#ifdef SIFT_TESTING
	if (sift_cache_stress)
		(void) evict_to(fits ? limit - need : 0, keep_from);
#endif
	if (fits && total_bytes > limit - need)
		fits = evict_to(limit - need, keep_from);
	else if (pressure == SIFT_ADMIT_DENY && total_bytes > 0)
		(void) evict_to(0, keep_from);
	sync_cluster_memory(total_bytes);
	trim_reclaimed();
	return fits;
}

bool
sift_cache_room(Size need)
{
	return make_room(need, UINT64_MAX);
}

bool
sift_cache_commit(void)
{
	return make_room(0, clock_now);
}

/* MEM[MEM-IDLE-15]: xact-end eviction for an over-budget cache and idle trim after a measured release */
static void
cache_xact_event(XactEvent event, void *arg)
{
	bool used;
	Size limit = (Size) sift_backend_cache_kb * 1024;

	if (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE &&
		event != XACT_EVENT_PARALLEL_COMMIT && event != XACT_EVENT_PARALLEL_ABORT)
		return;
	used = clock_now != xact_floor;
	xact_floor = clock_now;
	if (used && cache_root != NULL)
	{
		total_bytes = cache_bytes();
		if (total_bytes > limit)
			(void) evict_to(limit, UINT64_MAX);
	}
	reclaimed = 0;
	if (sift_mem_idle_trim_due())
	{
		sift_colz_thread_fini();
		sift_mem_trim_if_free(CACHE_IDLE_TRIM_FREE_BYTES);
	}
}

static void
evict_all_kinds(void)
{
	Size		before = sift_cache_total_bytes();

	for (int i = 0; i < nkinds; i++)
		kinds[i]->evict_all();
	note_reclaimed(before, sift_cache_total_bytes());
}

void
sift_cache_discard_all(void)
{
	if (cache_root == NULL)
		return;
	evict_all_kinds();
	sync_cluster_memory(cache_bytes());
	sift_mem_trim_os();
	reclaimed = 0;
}

static void
backend_cache_assign(int newval, void *extra)
{
	if (cache_root == NULL)
		return;
	if (newval == 0)
		evict_all_kinds();
	else
	{
		total_bytes = cache_bytes();
		(void) evict_to((Size) newval * 1024, UINT64_MAX);
	}
	trim_reclaimed();
}

void
sift_cache_budget_define_gucs(void)
{
	sift_xact_callback(cache_xact_event, NULL);
	DefineCustomIntVariable("sift.backend_cache_kb",
							"Memory per backend that every cache of the extension keeps together for the next statement (0: no cache is kept).",
							"The least recently used entry that no statement holds is dropped from whichever cache has it when another needs room; an entry that alone is larger than the total is not kept.",
							&sift_backend_cache_kb, 4 * 1024, 0, MAX_KILOBYTES,
							PGC_SUSET, GUC_UNIT_KB, NULL, backend_cache_assign, NULL);
}
