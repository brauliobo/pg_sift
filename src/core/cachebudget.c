/*
 * core/cachebudget.c - the budget the per-backend caches share (core/cachebudget.h).
 */
#include "postgres.h"

#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include "access/xact.h"
#include "miscadmin.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/compress.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/host.h"
#include "core/memtrack.h"
#include "core/shm/budget.h"

#define CACHE_BLOCK_MAX				(64 * 1024)
#define CACHE_TRIM_BYTES			((Size) 256 * 1024)
#define CACHE_IDLE_TRIM_FREE_BYTES	((Size) 2 * 1024 * 1024)
#define CACHE_MAX_CONTAINERS		(SIFT_CACHE_MAX_KINDS + 16)
#define CACHE_AUTO_MIN_KB			256
#define CACHE_UNSEEN_SYNC_COMMITS	256
#define CACHE_SHM_REPORT_STEP		((Size) 64 * 1024)

/* Shrunk to 4 MB per-backend L1 handle table; hot columnar data/dicts/manifests live in unified SHM cache. */
int			sift_backend_cache_kb = 4 * 1024;

#ifdef SIFT_TESTING
bool		sift_cache_stress;
#endif

typedef struct CacheContainer
{
	MemoryContext cx;
	Size		last_self;
	MemoryContext last_head;
	MemoryContextCallback cb;
} CacheContainer;

typedef struct TrackedEntry
{
	MemoryContextCallback cb;
	MemoryContext cx;
	CacheContainer *owner;
	Size		accounted;
	struct TrackedEntry *next_free;
} TrackedEntry;

static MemoryContext cache_root;
static MemoryContext track_cx;
static CacheContainer containers[CACHE_MAX_CONTAINERS];
static int	container_hi;
static TrackedEntry *free_entries;
static const SiftCacheKind *kinds[SIFT_CACHE_MAX_KINDS];
static int	nkinds;
static uint64 clock_now;
static Size reclaimed;
static Size tracked_bytes;
static Size total_bytes;
static Size unseen_room;
static uint32 unseen_commits;
static Size reported_shm_bytes;
static bool evicting;
static uint64 xact_floor;
static MemoryContext charged;
static MemoryContextCallback charged_cb;
static bool backend_cache_explicit;

static Size
charged_bytes(void)
{
	return charged != NULL ? MemoryContextMemAllocated(charged, true) : 0;
}

static void
apply_delta(Size before, Size after)
{
	if (after >= before)
	{
		Size		gain = after - before;

		tracked_bytes += gain;
		unseen_room = unseen_room > gain ? unseen_room - gain : 0;
	}
	else
	{
		Size		loss = before - after;

		tracked_bytes = tracked_bytes > loss ? tracked_bytes - loss : 0;
	}
}

static CacheContainer *
find_container(MemoryContext cx)
{
	for (int i = 0; i < container_hi; i++)
		if (containers[i].cx == cx)
			return &containers[i];
	return NULL;
}

static void entry_reset_cb(void *arg);

static TrackedEntry *
find_tracked_entry(MemoryContext cx)
{
	for (MemoryContextCallback *cb = cx->reset_cbs; cb != NULL; cb = cb->next)
		if (cb->func == entry_reset_cb)
			return (TrackedEntry *) cb->arg;
	return NULL;
}

static void
entry_reset_cb(void *arg)
{
	TrackedEntry *te = arg;

	if (te->owner != NULL && te->owner->cx != NULL && te->owner->last_head == te->cx)
		te->owner->last_head = te->cx->nextchild;
	tracked_bytes = tracked_bytes > te->accounted ? tracked_bytes - te->accounted : 0;
	total_bytes = tracked_bytes + charged_bytes();
	te->cx = NULL;
	te->owner = NULL;
	te->accounted = 0;
	te->next_free = free_entries;
	free_entries = te;
}

static void
container_reset_cb(void *arg)
{
	CacheContainer *c = arg;

	tracked_bytes = tracked_bytes > c->last_self ? tracked_bytes - c->last_self : 0;
	total_bytes = tracked_bytes + charged_bytes();
	if (c->cx == cache_root)
		cache_root = NULL;
	else if (containers[0].cx != NULL && containers[0].last_head == c->cx)
		containers[0].last_head = c->cx->nextchild;
	c->cx = NULL;
	c->last_self = 0;
	c->last_head = NULL;
}

static CacheContainer *
register_container(MemoryContext cx)
{
	CacheContainer *slot = NULL;
	Size		self = MemoryContextMemAllocated(cx, false);

	for (int i = 0; i < CACHE_MAX_CONTAINERS; i++)
		if (containers[i].cx == NULL)
		{
			slot = &containers[i];
			if (i + 1 > container_hi)
				container_hi = i + 1;
			break;
		}
	if (slot == NULL)
		return NULL;
	slot->cx = cx;
	slot->last_self = self;
	slot->last_head = cx->firstchild;
	slot->cb = (MemoryContextCallback) {container_reset_cb, slot, NULL};
	MemoryContextRegisterResetCallback(cx, &slot->cb);
	tracked_bytes += self;
	return slot;
}

static Size
track_entry(MemoryContext cx, CacheContainer *owner)
{
	TrackedEntry *te;
	Size		sz;

	if (find_container(cx) != NULL || find_tracked_entry(cx) != NULL)
		return 0;
	if (track_cx == NULL)
		track_cx = AllocSetContextCreate(TopMemoryContext, "SiftCacheBudgetTrack", ALLOCSET_SMALL_SIZES);
	if (free_entries != NULL)
	{
		te = free_entries;
		free_entries = te->next_free;
	}
	else
		te = MemoryContextAllocZero(track_cx, sizeof(TrackedEntry));
	sz = MemoryContextMemAllocated(cx, true);
	te->cb = (MemoryContextCallback) {entry_reset_cb, te, NULL};
	te->cx = cx;
	te->owner = owner;
	te->accounted = sz;
	te->next_free = NULL;
	MemoryContextRegisterResetCallback(cx, &te->cb);
	tracked_bytes += sz;
	unseen_room = unseen_room > sz ? unseen_room - sz : 0;
	return sz;
}

static Size
cache_sync_container(CacheContainer *c)
{
	Size		self;
	Size		gained = 0;

	if (c->cx == NULL)
		return 0;
	self = MemoryContextMemAllocated(c->cx, false);
	if (self != c->last_self)
	{
		if (self > c->last_self)
			gained += self - c->last_self;
		apply_delta(c->last_self, self);
		c->last_self = self;
	}
	if (c->cx->firstchild != c->last_head)
	{
		for (MemoryContext ch = c->cx->firstchild; ch != NULL && ch != c->last_head; ch = ch->nextchild)
			gained += track_entry(ch, c);
		c->last_head = c->cx->firstchild;
	}
	return gained;
}

static Size
cache_sync_fast(void)
{
	Size		gained = 0;

	if (cache_root == NULL)
	{
		total_bytes = charged_bytes();
		return 0;
	}
	for (int i = 0; i < container_hi; i++)
		if (containers[i].cx != NULL)
			gained += cache_sync_container(&containers[i]);
	total_bytes = tracked_bytes + charged_bytes();
	return gained;
}

/* Reconciles any in-place growth of already-tracked entries (only called on suspected unseen drift). */
static void
cache_reconcile(void)
{
	Size		sum = 0;

	if (cache_root == NULL)
	{
		tracked_bytes = 0;
		total_bytes = charged_bytes();
		unseen_room = 0;
		unseen_commits = 0;
		return;
	}
	for (int i = 0; i < container_hi; i++)
	{
		CacheContainer *c = &containers[i];

		if (c->cx == NULL)
			continue;
		c->last_self = MemoryContextMemAllocated(c->cx, false);
		sum += c->last_self;
		for (MemoryContext ch = c->cx->firstchild; ch != NULL; ch = ch->nextchild)
		{
			TrackedEntry *te;

			if (find_container(ch) != NULL)
				continue;
			te = find_tracked_entry(ch);
			if (te != NULL)
			{
				te->accounted = MemoryContextMemAllocated(ch, true);
				sum += te->accounted;
			}
			else
				sum += track_entry(ch, c);
		}
		c->last_head = c->cx->firstchild;
	}
	tracked_bytes = sum;
	total_bytes = tracked_bytes + charged_bytes();
	unseen_room = 0;
	unseen_commits = 0;
}

#ifdef __linux__
static uint64
read_cgroup_mem_limit(const char *path)
{
	FILE	   *f = fopen(path, "r");
	char		buf[64];
	char	   *end = NULL;
	unsigned long long v;

	if (f == NULL)
		return 0;
	if (fgets(buf, sizeof(buf), f) == NULL)
	{
		fclose(f);
		return 0;
	}
	fclose(f);
	if (strncmp(buf, "max", 3) == 0)
		return 0;
	v = strtoull(buf, &end, 10);
	if (end == buf || v < (16ULL << 20))
		return 0;
	return (uint64) v;
}
#endif

static uint64
host_ram_bytes(void)
{
	static uint64 cached_ram;
	static bool probed;

	if (!probed)
	{
		long		pages = sysconf(_SC_PHYS_PAGES);
		long		psize = sysconf(_SC_PAGE_SIZE);
		uint64		ram = (pages > 0 && psize > 0) ? (uint64) pages * (uint64) psize : 0;

#ifdef __linux__
		uint64		cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory.max");

		if (cg == 0)
			cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory/memory.limit_in_bytes");
		if (cg > 0 && (ram == 0 || cg < ram))
			ram = cg;
#endif
		cached_ram = ram;
		probed = true;
	}
	return cached_ram;
}

int
sift_cache_auto_cap_kb(int default_kb, uint64 ram_bytes, int max_conns)
{
	uint64		per_conn_kb;

	if (default_kb <= 0 || ram_bytes == 0 || max_conns <= 0)
		return default_kb;
	per_conn_kb = (ram_bytes / 4) / (uint64) max_conns / 1024;
	if (per_conn_kb >= (uint64) default_kb)
		return default_kb;
	return (int) Max(per_conn_kb, (uint64) Min(default_kb, CACHE_AUTO_MIN_KB));
}

static Size
effective_limit_bytes(int configured_kb)
{
	int			kb = configured_kb;

	if (!backend_cache_explicit && kb > 0)
		kb = sift_cache_auto_cap_kb(kb, host_ram_bytes(), MaxConnections);
	return (Size) kb * 1024;
}

Size
sift_cache_limit_bytes(void)
{
	return effective_limit_bytes(sift_backend_cache_kb);
}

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
	{
		/* MEM[MEM-IDLE-08]: TopMemoryContext SiftBackendCacheContext root (1 KB min; capped by backend_cache_kb) */
		cache_root = AllocSetContextCreate(TopMemoryContext, "SiftBackendCacheContext", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX);
		(void) register_container(cache_root);
	}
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
	MemoryContext root = sift_cache_root_context();
	MemoryContext cx;

	if (containers[0].cx == root && root->firstchild != containers[0].last_head)
		(void) cache_sync_container(&containers[0]);
	cx = sift_cache_create_context_in(root, name);
	if (register_container(cx) != NULL && containers[0].cx == root && root->firstchild == cx)
		containers[0].last_head = cx;
	return cx;
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
	CacheContainer *owner;

	if (parent == NULL)
		parent = sift_cache_root_context();
	owner = find_container(parent);
	if (owner != NULL && owner->cx->firstchild != owner->last_head)
		(void) cache_sync_container(owner);
	MemoryContextSetParent(cx, parent);
	if (owner != NULL)
	{
		(void) track_entry(cx, owner);
		if (owner->cx->firstchild == cx)
			owner->last_head = cx;
		total_bytes = tracked_bytes + charged_bytes();
	}
}

void
sift_cache_adopt(MemoryContext cx)
{
	sift_cache_adopt_in(cx, sift_cache_root_context());
}

void
sift_cache_resync_context(MemoryContext cx)
{
	TrackedEntry *te = cx != NULL ? find_tracked_entry(cx) : NULL;
	Size		cur;

	if (te == NULL)
		return;
	cur = MemoryContextMemAllocated(cx, true);
	apply_delta(te->accounted, cur);
	te->accounted = cur;
	total_bytes = tracked_bytes + charged_bytes();
}

static void
uncharge(void *arg)
{
	charged = NULL;
	total_bytes = tracked_bytes;
}

void
sift_cache_charge(MemoryContext cx)
{
	SIFT_INVARIANT(charged == NULL, "sift: a second context charged to the cache budget");
	charged = cx;
	charged_cb.func = uncharge;
	MemoryContextRegisterResetCallback(cx, &charged_cb);
}

Size
sift_cache_total_bytes(void)
{
	(void) cache_sync_fast();
	return total_bytes;
}

static bool
in_budget(MemoryContext cx)
{
	for (; cx != NULL; cx = cx->parent)
		if (cx == cache_root || cx == charged)
			return true;
	return false;
}

static TrackedEntry *
ancestor_tracked_entry(MemoryContext cx)
{
	for (MemoryContext p = cx; p != NULL && p != cache_root; p = p->parent)
	{
		TrackedEntry *te = find_tracked_entry(p);

		if (te != NULL)
			return te;
	}
	return NULL;
}

void
sift_cache_delete_context(MemoryContext cx)
{
	bool		was_evicting = evicting;

	if (cx == NULL)
		return;
	if (in_budget(cx) && find_container(cx) == NULL && find_tracked_entry(cx) == NULL)
	{
		TrackedEntry *ate = ancestor_tracked_entry(cx->parent);

		if (ate != NULL)
		{
			Size		sub = MemoryContextMemAllocated(cx, true);
			Size		dec = Min(sub, ate->accounted);

			ate->accounted -= dec;
			tracked_bytes = tracked_bytes > dec ? tracked_bytes - dec : 0;
		}
	}
	evicting = false;
	MemoryContextDelete(cx);
	evicting = was_evicting;
	total_bytes = tracked_bytes + charged_bytes();
}

void
sift_cache_free(void *ptr)
{
	MemoryContext cx = GetMemoryChunkContext(ptr);
	bool		tracked = cx != NULL && in_budget(cx);
	Size		before = tracked ? MemoryContextMemAllocated(cx, false) : 0;

	pfree(ptr);
	if (tracked)
	{
		Size		after = MemoryContextMemAllocated(cx, false);
		CacheContainer *c = find_container(cx);

		if (c != NULL)
		{
			apply_delta(c->last_self, after);
			c->last_self = after;
		}
		else if (before > after)
		{
			TrackedEntry *te = ancestor_tracked_entry(cx);

			if (te != NULL)
			{
				Size		dec = Min(before - after, te->accounted);

				te->accounted -= dec;
				tracked_bytes = tracked_bytes > dec ? tracked_bytes - dec : 0;
			}
		}
		total_bytes = tracked_bytes + charged_bytes();
	}
}

void
sift_cache_destroy_hash(HTAB *hash)
{
	MemoryContext cx = GetMemoryChunkContext(hash);
	CacheContainer *c = cx != NULL && in_budget(cx) ? find_container(cx) : NULL;

	hash_destroy(hash);
	if (c != NULL)
		(void) cache_sync_container(c);
	total_bytes = tracked_bytes + charged_bytes();
}

Size
sift_cache_scan_bytes(void)
{
	Size		cap = Min(sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1), sift_cache_limit_bytes());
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
	Size		freed = before - Min(before, after);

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
	EvictRun	run;
	bool		fits = true;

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
	Size		limit = sift_cache_limit_bytes();
	SiftMemAdmitState pressure = sift_shm_mem_pressure(need);
	bool		fits;
	Size		gained = cache_sync_fast();

	if (pressure == SIFT_ADMIT_DENY)
		limit = 0;
	else if (pressure == SIFT_ADMIT_SPILL)
		limit /= 2;
	fits = need <= limit;
	if (need == 0)
		unseen_commits = gained > 0 ? 0 : unseen_commits + 1;
	if ((unseen_room > 0 && fits && total_bytes + unseen_room > limit - need) ||
		unseen_commits >= CACHE_UNSEEN_SYNC_COMMITS)
		cache_reconcile();
#ifdef SIFT_TESTING
	if (sift_cache_stress)
		(void) evict_to(fits ? limit - need : 0, keep_from);
#endif
	if (fits && total_bytes > limit - need)
		fits = evict_to(limit - need, keep_from);
	else if (pressure == SIFT_ADMIT_DENY && total_bytes > 0)
		(void) evict_to(0, keep_from);
	if (fits && need > 0)
		unseen_room += need;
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
	bool		used;
	Size		limit = sift_cache_limit_bytes();

	if (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE &&
		event != XACT_EVENT_PARALLEL_COMMIT && event != XACT_EVENT_PARALLEL_ABORT)
		return;
	used = clock_now != xact_floor;
	xact_floor = clock_now;
	if (used && cache_root != NULL)
	{
		(void) cache_sync_fast();
		if (unseen_room > 0 || unseen_commits > 0)
			cache_reconcile();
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
	sync_cluster_memory(sift_cache_total_bytes());
	sift_mem_trim_os();
	reclaimed = 0;
}

static bool
backend_cache_check(int *newval, void **extra, GucSource source)
{
	bool	   *is_explicit = guc_malloc(LOG, sizeof(bool));

	if (is_explicit == NULL)
		return false;
	*is_explicit = (source != PGC_S_DEFAULT);
	*extra = is_explicit;
	return true;
}

static void
backend_cache_assign(int newval, void *extra)
{
	backend_cache_explicit = extra != NULL && *(const bool *) extra;
	if (cache_root == NULL)
		return;
	if (newval == 0)
		evict_all_kinds();
	else
	{
		(void) cache_sync_fast();
		(void) evict_to(effective_limit_bytes(newval), UINT64_MAX);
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
							PGC_SUSET, GUC_UNIT_KB, backend_cache_check, backend_cache_assign, NULL);
}
