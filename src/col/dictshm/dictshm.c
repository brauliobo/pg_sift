/*
 * col/dictshm/dictshm.c - sharded parsed dictionary cache shared by all backends (col/dictshm/int.h).
 *
 * Eliminates the global ring_lock, O(N) memmove, 128 KB minimum size floor, and 16 MB /dev/shm Docker cap:
 * up to 16 cache-line-aligned ring shards each manage an independent ring slice with an O(1) intrusive
 * doubly-linked ring list ordered by (wrap_gen, off), and all dictionaries are eligible for sharing.
 */
#include "postgres.h"
#include "core/limits.h"

#include "common/hashfn.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "storage/dsm_impl.h"
#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "utils/memutils.h"

#include "agg/stats.h"
#include "core/cachebudget.h"
#include "core/cmp.h"
#include "core/shm/budget.h"
#include "core/shm/manifest.h"
#include "col/dictshm/dictshm.h"
#include "col/dictshm/int.h"
#include "core/shm/dsmreg.h"

#ifdef SIFT_TESTING
int			sift_test_col_dict_shared = 0;
#define TEST_MODE(m)	(sift_test_col_dict_shared == (m))
#else
#define TEST_MODE(m)	false
#endif

static Dshm *dshm;
static Size pending_ring_bytes;
static char *ring;
static bool dshm_failed,
			ring_failed;

/*
 * Size of the shared dictionary ring: uses the full col_dict pool share without the legacy 16 MB
 * /dev/shm quarter-cap. Only test builds honor dict_shm_cap_kb < 4096 for bounded eviction tests.
 */
static Size
ring_bytes(bool *capped)
{
	Size		bytes = sift_shm_pool_bytes(SIFT_SHM_COL_DICT) & ~(Size) (DSHM_ALIGN - 1);

	*capped = false;
#ifdef SIFT_TESTING
	{
		const int64 cap = sift_limit(dict_shm_cap_kb, 4096);

		if (cap > 0 && cap < 4096)
		{
			Size		room = ((Size) cap * 1024) & ~(Size) (DSHM_ALIGN - 1);

			if (bytes > room)
			{
				bytes = room;
				*capped = true;
			}
		}
	}
#endif
	return bytes;
}

static void
ring_cap_report(void)
{
	bool		capped;
	Size		bytes = ring_bytes(&capped);
	char		note[160];

	if (!capped)
		return;
	snprintf(note, sizeof(note), "capped at %zu kB (the share of sift.shared_cache_kb is %zu kB)",
			 bytes / 1024, sift_shm_pool_bytes(SIFT_SHM_COL_DICT) / 1024);
	if (sift_shm_first(DSHM_RING_NAME, note))
		ereport(LOG,
				(errmsg("sift: the shared dictionaries take %zu kB, not the %zu kB of its share of sift.shared_cache_kb",
						bytes / 1024, sift_shm_pool_bytes(SIFT_SHM_COL_DICT) / 1024)));
}

static int
shard_count(Size bytes)
{
	int			n = 1;

	/* Keep >= 8 MB per ring shard so large dictionaries (>= 2 MB) fit under sh->size / 2 without false skips */
	while (n < DSHM_RING_SHARDS && bytes >= (Size) (n * 2) * (8U << 20))
		n <<= 1;
	return n;
}

static int
bucket_count(Size bytes)
{
	int			n = (int) Min(Max(bytes / (64 * 1024), DSHM_MIN_BUCKETS), DSHM_MAX_BUCKETS);

	return (n / DSHM_RING_SHARDS) * DSHM_RING_SHARDS;
}

static Size
dir_bytes(int nbuckets)
{
	Size		entries = (Size) nbuckets * DSHM_WAYS;
	Size		after_buckets = TYPEALIGN(PG_CACHE_LINE_SIZE, offsetof(Dshm, dir) + entries * sizeof(DshmEnt)) +
		(Size) nbuckets * sizeof(DshmBucket);

	return TYPEALIGN(8, after_buckets) + entries * sizeof(DshmRingLink);
}

static void
dshm_init(SIFT_DSM_INIT_ARGS)
{
	Dshm	   *s = ptr;
	int			nb = bucket_count(pending_ring_bytes);
	int			ns = shard_count(pending_ring_bytes);
	Size		per_shard = (pending_ring_bytes / (Size) ns) & ~(Size) (DSHM_ALIGN - 1);
	DshmRingLink *links;

	memset(s, 0, dir_bytes(nb));
	s->size = per_shard * (Size) ns;
	s->nbuckets = nb;
	s->nshards = ns;
	s->tranche = sift_tranche_new(DSHM_TRANCHE);
	for (int i = 0; i < DSHM_RING_SHARDS; i++)
	{
		DshmRingShard *sh = &s->shard[i];

		LWLockInitialize(&sh->lock.lock, s->tranche);
		sh->base = i < ns ? (Size) i * per_shard : 0;
		sh->size = i < ns ? per_shard : 0;
		sh->head = sh->base;
		sh->wrap_gen = 1;
		sh->list_head = -1;
		sh->list_tail = -1;
	}
	for (int i = 0; i < s->nbuckets; i++)
		LWLockInitialize(&dshm_buckets(s)[i].lock.lock, s->tranche);
	pg_atomic_init_u64(&s->tick, 0);
	links = dshm_links(s);
	for (int i = 0; i < dshm_entries(s); i++)
	{
		pg_atomic_init_u64(&s->dir[i].orows, 0);
		pg_atomic_init_u64(&s->dir[i].tick, 0);
		pg_atomic_init_u32(&s->dir[i].asks, 0);
		pg_atomic_init_u32(&s->dir[i].pins, 0);
		pg_atomic_init_u32(&s->dir[i].state, E_FREE);
		links[i].prev = -1;
		links[i].next = -1;
		links[i].linked = false;
	}
	for (int i = 0; i < DSHM_COUNTS; i++)
	{
		pg_atomic_init_u64(&s->count[i].hits, 0);
		pg_atomic_init_u64(&s->count[i].misses, 0);
	}
}

static void
ring_init(SIFT_DSM_INIT_ARGS)
{
	pg_write_barrier();
	dshm->ring_ready = true;
}

Dshm *
dshm_get(void)
{
	if (sift_shm_pool_bytes(SIFT_SHM_COL_DICT) == 0 || dshm_failed)
		return NULL;
	if (dshm == NULL)
	{
		bool		capped;

		pending_ring_bytes = ring_bytes(&capped);
		dshm = sift_dsm_attach_first(DSHM_NAME, dir_bytes(bucket_count(pending_ring_bytes)), dshm_init, &dshm_failed,
									 "the parsed dictionaries of the column indexes", "sift.shared_cache_kb", TEST_MODE(2));
		if (dshm != NULL)
		{
			sift_tranche_register(dshm->tranche, DSHM_TRANCHE);
			ring_cap_report();
		}
	}
	return dshm;
}

bool
ring_get(Dshm *s)
{
	if (ring != NULL)
		return true;
	if (ring_failed || (IsInParallelMode() && !s->ring_ready))
		return false;
	ring = sift_dsm_attach(DSHM_RING_NAME, s->size, ring_init, &ring_failed,
						   "the parsed dictionaries of the column indexes", "sift.shared_cache_kb", false);
	return ring != NULL;
}

bool
sift_dictshm_prepare(void)
{
	Dshm	   *s = dshm_get();

	if (s != NULL && s->ring_ready)
		ring_get(s);
	return s != NULL;
}

void
sift_dictshm_join(void)
{
	Dshm	   *s = dshm_get();

	if (s != NULL && s->ring_ready)
		ring_get(s);
}

Layout
layout(uint32 n, uint32 nbytes, uint32 flags, uint32 nslots)
{
	Layout		l;

	l.bytes_at = sizeof(DshmHdr) + TYPEALIGN(8, ((Size) n + 1) * sizeof(uint32));
	l.slots_at = l.bytes_at + TYPEALIGN(8, nbytes);
	l.order_at = l.slots_at + ((flags & F_SLOTS) ? TYPEALIGN(8, (Size) nslots * sizeof(uint64)) : 0);
	l.total = TYPEALIGN(DSHM_ALIGN, l.order_at + ((flags & F_ORDER) ? TYPEALIGN(8, (Size) n * sizeof(uint32)) : 0));
	return l;
}

static inline int
bucket_idx(const Dshm *s, const DictKey *k)
{
	return (int) (hash_bytes((const unsigned char *) k, sizeof(*k)) % (uint32) s->nbuckets);
}

DshmEnt *
bucket(Dshm *s, const DictKey *k)
{
	return &s->dir[bucket_idx(s, k) * DSHM_WAYS];
}

static LWLock *
bucket_lock_of(Dshm *s, int slot)
{
	return &dshm_buckets(s)[slot / DSHM_WAYS].lock.lock;
}

static DshmCount *
my_count(Dshm *s)
{
	return &s->count[MyProcNumber & (DSHM_COUNTS - 1)];
}

static uint64
dshm_hits(Dshm *s)
{
	uint64		n = 0;

	for (int i = 0; i < DSHM_COUNTS; i++)
		n += pg_atomic_read_u64(&s->count[i].hits);
	return n;
}

void
ent_set(DshmEnt *e, const DictKey *k, Size off, Size len, uint32 hdr_flags, uint32 asks, uint64 orows, uint64 tick)
{
	e->key = *k;
	e->off = off;
	e->len = len;
	e->hdr_flags = hdr_flags;
	pg_atomic_write_u32(&e->asks, asks);
	pg_atomic_write_u32(&e->pins, 0);
	pg_atomic_write_u64(&e->orows, orows);
	pg_atomic_write_u64(&e->tick, tick);
	ent_mark(e, E_LIVE);
}

static void
ent_touch(Dshm *s, DshmEnt *e)
{
	uint64		now = pg_atomic_read_u64(&s->tick);

	if (now - pg_atomic_read_u64(&e->tick) >= DSHM_TICK_LAG)
		pg_atomic_write_u64(&e->tick, now);
}

typedef struct ShmPin
{
	MemoryContextCallback cb;
	dlist_node	node;
	int			slot;			/* -1: given back */
	SiftCDict  *d;
	uint64		orows;
}			ShmPin;

static dlist_head pins = DLIST_STATIC_INIT(pins);
static bool exit_hooked;
static int	inflight_slot = -1;
static int	inflight_shard = -1;
static int	inflight_flight = -1;

static void
stale_free(Dshm *s, int slot)
{
	DshmEnt    *e = &s->dir[slot];

	LWLockAcquire(bucket_lock_of(s, slot), LW_EXCLUSIVE);
	if (ent_state(e) == E_STALE && pg_atomic_read_u32(&e->pins) == 0)
		ent_mark(e, E_FREE);
	LWLockRelease(bucket_lock_of(s, slot));
}

static void
slot_unpin(Dshm *s, int slot)
{
	if (pg_atomic_sub_fetch_u32(&s->dir[slot].pins, 1) == 0 && ent_state(&s->dir[slot]) == E_STALE)
		stale_free(s, slot);
}

static void
unpin(void *arg)
{
	ShmPin	   *p = arg;
	DshmEnt    *e;

	if (p->slot < 0)
		return;
	e = &dshm->dir[p->slot];
	dlist_delete(&p->node);
	if (p->d != NULL && p->d->orows > p->orows)
		pg_atomic_fetch_add_u64(&e->orows, p->d->orows - p->orows);
	slot_unpin(dshm, p->slot);
	p->slot = -1;
}

static void
abort_inflight(Dshm *s, int sh_idx, int gslot, int flight)
{
	DshmRingShard *sh = &s->shard[sh_idx];
	LWLock	   *block = bucket_lock_of(s, gslot);

	LWLockAcquire(&sh->lock.lock, LW_EXCLUSIVE);
	LWLockAcquire(block, LW_EXCLUSIVE);
	if (flight >= 0 && flight < DSHM_FLIGHT)
		sh->flight[flight].len = 0;
	if (gslot >= 0 && ent_state(&s->dir[gslot]) == E_INFLIGHT)
	{
		ent_mark(&s->dir[gslot], E_FREE);
		ord_drop(s, gslot);
	}
	LWLockRelease(block);
	LWLockRelease(&sh->lock.lock);
}

static void
unpin_all(int code, Datum arg)
{
	if (dshm != NULL && inflight_slot >= 0 && inflight_shard >= 0)
	{
		int			sh_idx = inflight_shard;
		int			gslot = inflight_slot;
		int			flight = inflight_flight;

		inflight_slot = inflight_shard = inflight_flight = -1;
		abort_inflight(dshm, sh_idx, gslot, flight);
	}
	while (!dlist_is_empty(&pins))
		unpin(dlist_container(ShmPin, node, dlist_head_node(&pins)));
}

static SiftCDict *
dict_in_place(MemoryContext parent, const char *rec, const DshmHdr *h, const Layout *l, uint32 asks, uint64 orows, bool cached)
{
	MemoryContext cx = cached ? sift_cache_create_context_in(parent, "sift cache shared dictionary") :
		AllocSetContextCreate(parent, "sift shared dictionary", ALLOCSET_SMALL_SIZES);
	SiftCDict  *d = sift_cdict_create(cx);

	pfree(d->off);
	pfree(d->bytes);
	d->n = h->n;
	d->cap = h->n;
	d->off = (uint32 *) (rec + sizeof(*h));
	d->nbytes = h->nbytes;
	d->bytescap = h->nbytes;
	d->bytes = (char *) rec + l->bytes_at;
	d->finds = d->tests = asks;
	d->orows = orows;
	d->blocked = (h->flags & F_BLOCKED) != 0;
	if (h->flags & F_SLOTS)
	{
		d->slots = (uint64 *) (rec + l->slots_at);
		d->nslots = h->nslots;
	}
	if (h->flags & F_ORDER)
	{
		d->sorted = (uint32 *) (rec + l->order_at);
		d->stored_order = (h->flags & F_SORTED) != 0;
	}
	return d;
}

static SiftCDict *
read_dict(const DictKey *k, MemoryContext parent, bool cached)
{
	Dshm	   *s = dshm_get();
	DshmEnt    *b;
	int			at = -1;
	Size		off = 0,
				len = 0;
	uint32		asks = 0;
	uint64		orows = 0;
	bool		bad = true;
	DshmHdr		h;
	Layout		l;
	const char *rec;
	SiftCDict  *d;
	ShmPin	   *p;

	if (s == NULL)
		return NULL;
	if (!exit_hooked)
	{
		sift_shm_register_before_exit(unpin_all, 0);
		exit_hooked = true;
	}
	if (s->ring_ready)
		(void) ring_get(s);
	b = bucket(s, k);
	LWLockAcquire(bucket_lock_of(s, (int) (b - s->dir)), LW_SHARED);
	for (int i = 0; i < DSHM_WAYS && ring != NULL; i++)
		if (ent_state(&b[i]) == E_LIVE && memcmp(&b[i].key, k, sizeof(*k)) == 0)
		{
			pg_atomic_fetch_add_u32(&b[i].pins, 1);
			asks = pg_atomic_add_fetch_u32(&b[i].asks, 1);
			orows = pg_atomic_read_u64(&b[i].orows);
			ent_touch(s, &b[i]);
			at = (int) (b - s->dir) + i;
			off = b[i].off;
			len = b[i].len;
			break;
		}
	LWLockRelease(bucket_lock_of(s, (int) (b - s->dir)));
	pg_atomic_fetch_add_u64(at < 0 ? &my_count(s)->misses : &my_count(s)->hits, 1);
	if (at < 0)
		return NULL;
	if (off + len <= s->size && len >= sizeof(h))
	{
		rec = ring + off;
		memcpy(&h, rec, sizeof(h));
		l = layout(h.n, h.nbytes, h.flags, h.nslots);
		bad = h.magic != DSHM_MAGIC || memcmp(&h.key, k, sizeof(*k)) != 0 || h.n == 0 || l.total != len ||
			((h.flags & F_SLOTS) && ((h.nslots & (h.nslots - 1)) != 0 || ((Size) h.n + 1) * 2 > h.nslots));
	}
	if (bad)
	{
		slot_unpin(s, at);
		return NULL;
	}
	PG_TRY();
	{
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "dictshm_read") != NULL)
			ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("sift test: the shared dictionary cannot be read in place (dictshm_read)")));	/* check-errors: allow */
#endif
		d = dict_in_place(parent, rec, &h, &l, asks, orows, cached);
		p = MemoryContextAlloc(d->mcxt, sizeof(ShmPin));
	}
	PG_CATCH();
	{
		slot_unpin(s, at);
		PG_RE_THROW();
	}
	PG_END_TRY();
	p->slot = at;
	p->d = d;
	p->orows = orows;
	p->cb = (MemoryContextCallback) {unpin, p, NULL};
	dlist_push_head(&pins, &p->node);
	MemoryContextRegisterResetCallback(d->mcxt, &p->cb);
	return d;
}

SiftCDict *
sift_dictshm_read(const DictKey *k, MemoryContext parent)
{
	return read_dict(k, parent, false);
}

SiftCDict *
sift_dictshm_read_cached(const DictKey *k, MemoryContext parent)
{
	return read_dict(k, parent, true);
}

/* ---------- O(1) intrusive per-shard ring list (zero memmove) ---------- */

void
ord_drop(Dshm *s, int slot)
{
	DshmRingLink *links = dshm_links(s);
	DshmRingLink *lk = &links[slot];
	DshmRingShard *sh;

	if (!lk->linked)
		return;
	sh = &s->shard[dshm_shard_of_slot(s, slot)];
	if (lk->prev >= 0)
		links[lk->prev].next = lk->next;
	else
		sh->list_head = lk->next;
	if (lk->next >= 0)
		links[lk->next].prev = lk->prev;
	else
		sh->list_tail = lk->prev;
	lk->prev = lk->next = -1;
	lk->linked = false;
}

static void
ord_add(Dshm *s, DshmRingShard *sh, int slot, uint64 gen)
{
	DshmRingLink *links = dshm_links(s);
	DshmRingLink *lk = &links[slot];

	Assert(!lk->linked);
	lk->gen = gen;
	lk->prev = sh->list_tail;
	lk->next = -1;
	lk->linked = true;
	if (sh->list_tail >= 0)
		links[sh->list_tail].next = slot;
	else
		sh->list_head = slot;
	sh->list_tail = slot;
}

static inline bool
dshm_range_overlaps(Size a_off, Size a_len, Size b_off, Size b_len)
{
	return a_off < b_off + b_len && b_off < a_off + a_len;
}

/*
 * Check pinned records and active flights overlapping [at, at + len) inside shard `sh`.
 * Walks from sh->list_head and stops early once entries are past at + len in the current/previous wrap.
 */
static Size
ring_busy_until(Dshm *s, DshmRingShard *sh, Size at, Size len, uint64 alloc_gen)
{
	DshmRingLink *links = dshm_links(s);
	Size		next = 0;

	for (int cur = sh->list_head; cur >= 0; cur = links[cur].next)
	{
		DshmEnt    *e = &s->dir[cur];

		if (links[cur].gen == alloc_gen)
			break;
		if (links[cur].gen + 1 == alloc_gen && e->off >= at + len)
			break;
		if (ent_state(e) != E_FREE && dshm_range_overlaps(e->off, e->len, at, len) &&
			(ent_state(e) == E_INFLIGHT || pg_atomic_read_u32(&e->pins) > 0))
			next = Max(next, e->off + e->len);
	}
	for (int i = 0; i < DSHM_FLIGHT; i++)
		if (sh->flight[i].len > 0 && dshm_range_overlaps(sh->flight[i].off, sh->flight[i].len, at, len))
			next = Max(next, sh->flight[i].off + sh->flight[i].len);
	return next;
}

static Size
ring_evict(Dshm *s, DshmRingShard *sh, Size at, Size len, uint64 alloc_gen, int *evicted)
{
	DshmRingLink *links = dshm_links(s);

	for (int cur = sh->list_head; cur >= 0;)
	{
		int			nxt = links[cur].next;
		DshmEnt    *e = &s->dir[cur];
		LWLock	   *lock = bucket_lock_of(s, cur);
		Size		pinned_until = 0;

		if (links[cur].gen == alloc_gen)
			break;
		if (links[cur].gen + 1 == alloc_gen && e->off >= at + len)
			break;
		if (ent_state(e) == E_FREE)
		{
			ord_drop(s, cur);
			cur = nxt;
			continue;
		}
		if (!dshm_range_overlaps(e->off, e->len, at, len))
		{
			cur = nxt;
			continue;
		}
		LWLockAcquire(lock, LW_EXCLUSIVE);
		if (ent_state(e) == E_INFLIGHT || pg_atomic_read_u32(&e->pins) > 0)
			pinned_until = e->off + e->len;
		else
		{
			*evicted += ent_state(e) == E_LIVE;
			ent_mark(e, E_FREE);
		}
		LWLockRelease(lock);
		if (pinned_until > 0)
			return pinned_until;
		ord_drop(s, cur);
		cur = nxt;
	}
	return 0;
}

bool
ring_take(Dshm *s, int sh_idx, Size len, Size *off, int *flight, int *evicted)
{
	DshmRingShard *sh = &s->shard[sh_idx];
	Size		end_lim = sh->base + sh->size;
	bool		wrapped = sh->head + len > end_lim;
	Size		at = wrapped ? sh->base : sh->head;
	uint64		gen = sh->wrap_gen + (wrapped ? 1 : 0);
	int			slot = -1;

	if (len > sh->size)
		return false;
	for (int tries = 0; tries < DSHM_TRIES; tries++)
	{
		Size		next = ring_busy_until(s, sh, at, len, gen);

		if (next == 0)
			next = ring_evict(s, sh, at, len, gen, evicted);
		if (next == 0)
			break;
		at = TYPEALIGN(DSHM_ALIGN, next);
		if (at + len > end_lim)
		{
			at = sh->base;
			gen++;
		}
		if (tries == DSHM_TRIES - 1)
			return false;
	}
	for (int i = 0; i < DSHM_FLIGHT && slot < 0; i++)
		if (sh->flight[i].len == 0)
			slot = i;
	if (slot < 0)
		return false;
	sh->flight[slot] = (DshmFlight) {.off = at,.len = len};
	sh->head = at + len;
	sh->wrap_gen = gen;
	*off = at;
	*flight = slot;
	return true;
}

static DshmEnt *
ent_with(Dshm *s, const DictKey *k, uint32 flags)
{
	DshmEnt    *b = bucket(s, k);

	for (int i = 0; i < DSHM_WAYS; i++)
		if (ent_state(&b[i]) == E_LIVE && memcmp(&b[i].key, k, sizeof(*k)) == 0 && (b[i].hdr_flags & flags) == flags)
			return &b[i];
	return NULL;
}

static bool
in_flight(const DshmRingShard *sh, const DictKey *k, uint32 flags)
{
	for (int i = 0; i < DSHM_FLIGHT; i++)
		if (sh->flight[i].len > 0 && memcmp(&sh->flight[i].key, k, sizeof(*k)) == 0 && (sh->flight[i].flags & flags) == flags)
			return true;
	return false;
}

static void
ent_retire(DshmEnt *e)
{
	ent_mark(e, E_STALE);
	pg_memory_barrier();
	if (pg_atomic_read_u32(&e->pins) == 0)
		ent_mark(e, E_FREE);
}

static bool
admit(Dshm *s, DshmRingShard *sh, const DictKey *k, Size len)
{
	uint32		hash = hash_bytes((const unsigned char *) k, sizeof(*k));
	DshmBucket *policy = &dshm_buckets(s)[hash % (uint32) s->nbuckets];
	DshmEnt    *b = bucket(s, k);
	Size		end_lim = sh->base + sh->size;
	bool		wrapped = sh->head + len > end_lim;
	Size		at = wrapped ? sh->base : sh->head;
	uint64		gen = sh->wrap_gen + (wrapped ? 1 : 0);
	bool		room = false;

	for (int i = 0; i < DSHM_WAYS; i++)
	{
		if (ent_state(&b[i]) == E_LIVE && memcmp(&b[i].key, k, sizeof(*k)) == 0)
			return true;
		room |= ent_state(&b[i]) == E_FREE;
	}
	if (room)
	{
		DshmRingLink *links = dshm_links(s);
		bool		overlaps_live = false;

		for (int cur = sh->list_head; cur >= 0; cur = links[cur].next)
		{
			if (links[cur].gen == gen)
				break;
			if (links[cur].gen + 1 == gen && s->dir[cur].off >= at + len)
				break;
			if (ent_state(&s->dir[cur]) != E_FREE && dshm_range_overlaps(s->dir[cur].off, s->dir[cur].len, at, len))
			{
				overlaps_live = true;
				break;
			}
		}
		if (!overlaps_live)
			return true;
	}
	hash = Max(hash, 1);
	for (int i = 0; i < DSHM_WAYS; i++)
		if (policy->ghost[i] == hash)
		{
			policy->ghost[i] = 0;
			return true;
		}
	policy->ghost[SIFT_RING_SLOT(policy->next, DSHM_WAYS)] = hash;
	return false;
}

/* Reserve a bucket slot and link an E_INFLIGHT placeholder into the ring at reservation time so ring order is strictly monotonic in (gen, off). */
static int
ent_reserve(Dshm *s, DshmRingShard *sh, const DictKey *k, uint32 flags, Size off, Size total, uint64 gen, int *evicted)
{
	DshmEnt    *b = bucket(s, k);
	int			slot = -1;
	int			gslot;

	for (int i = 0; i < DSHM_WAYS && slot < 0; i++)
		if (ent_state(&b[i]) == E_FREE)
			slot = i;
	if (slot < 0)
	{
		for (int i = 0; i < DSHM_WAYS; i++)
			if (ent_state(&b[i]) != E_INFLIGHT && pg_atomic_read_u32(&b[i].pins) == 0 &&
				(slot < 0 || pg_atomic_read_u64(&b[i].tick) < pg_atomic_read_u64(&b[slot].tick)))
				slot = i;
		if (slot < 0)
			return -1;
		*evicted += ent_state(&b[slot]) == E_LIVE;
	}
	gslot = (int) (b - s->dir) + slot;
	ord_drop(s, gslot);
	b[slot].key = *k;
	b[slot].off = off;
	b[slot].len = total;
	b[slot].hdr_flags = flags;
	pg_atomic_write_u32(&b[slot].asks, 0);
	pg_atomic_write_u32(&b[slot].pins, 0);
	pg_atomic_write_u64(&b[slot].orows, 0);
	pg_atomic_write_u64(&b[slot].tick, pg_atomic_read_u64(&s->tick));
	ent_mark(&b[slot], E_INFLIGHT);
	ord_add(s, sh, gslot, gen);
	return gslot;
}

/* Promote a reserved E_INFLIGHT slot to E_LIVE in place (keeping its monotonic ring position), retiring any prior live entry of the same key. */
static void
ent_publish(Dshm *s, int gslot, const DictKey *k)
{
	DshmEnt    *b = bucket(s, k);
	int			base = (int) (b - s->dir);
	uint32		asks = 0;
	uint64		orows = 0;
	DshmEnt    *e = &s->dir[gslot];

	for (int i = 0; i < DSHM_WAYS; i++)
		if (base + i != gslot && ent_state(&b[i]) == E_LIVE && memcmp(&b[i].key, k, sizeof(*k)) == 0)
		{
			asks = pg_atomic_read_u32(&b[i].asks);
			orows = pg_atomic_read_u64(&b[i].orows);
			ent_retire(&b[i]);
			if (ent_state(&b[i]) == E_FREE)
				ord_drop(s, base + i);
		}
	pg_atomic_write_u32(&e->asks, asks);
	pg_atomic_write_u64(&e->orows, orows);
	pg_atomic_write_u64(&e->tick, pg_atomic_read_u64(&s->tick));
	pg_write_barrier();
	ent_mark(e, E_LIVE);
}

SiftDictShmWrite
sift_dictshm_write(const DictKey *k, const SiftCDict *d)
{
	Dshm	   *s;
	int			bidx,
				sh_idx;
	DshmRingShard *sh;
	uint32		flags = (d->blocked ? F_BLOCKED : 0) | (d->sorted != NULL ? F_ORDER : 0) | (d->stored_order && d->sorted != NULL ? F_SORTED : 0) |
		(d->slots != NULL && ((Size) d->n + 1) * 2 <= d->nslots ? F_SLOTS : 0);
	Layout		l = layout(d->n, d->nbytes, flags, d->nslots);
	Size		off;
	uint64		gen;
	DshmHdr		h = {.magic = DSHM_MAGIC,.key = *k,.n = d->n,.nbytes = d->nbytes,.flags = flags,.nslots = (flags & F_SLOTS) ? d->nslots : 0};
	char	   *rec;
	int			gslot,
				flight,
				evicted = 0;

	if (l.total < (Size) DSHM_MIN_BYTES || d->n == 0 || (s = dshm_get()) == NULL)
		return SIFT_DICTSHM_SKIPPED;
	if (!exit_hooked)
	{
		sift_shm_register_before_exit(unpin_all, 0);
		exit_hooked = true;
	}
	bidx = bucket_idx(s, k);
	sh_idx = dshm_shard_of_bucket(s, bidx);
	sh = &s->shard[sh_idx];
	if (l.total > sh->size / 2 || !ring_get(s))
		return SIFT_DICTSHM_SKIPPED;
	sift_stat_add(SIFT_STAT_DICT_SHARED_MISSES, 1);

	LWLockAcquire(&sh->lock.lock, LW_EXCLUSIVE);
	if (ent_with(s, k, flags) != NULL)
	{
		LWLockRelease(&sh->lock.lock);
		return SIFT_DICTSHM_KEPT;
	}
	if (in_flight(sh, k, flags))
	{
		LWLockRelease(&sh->lock.lock);
		return SIFT_DICTSHM_DEFERRED;
	}
	if (!admit(s, sh, k, l.total) || !ring_take(s, sh_idx, l.total, &off, &flight, &evicted))
	{
		LWLockRelease(&sh->lock.lock);
		sift_stat_add(SIFT_STAT_DICT_SHARED_HELD, 1);
		return SIFT_DICTSHM_DEFERRED;
	}
	gen = sh->wrap_gen;
	LWLockAcquire(&dshm_buckets(s)[bidx].lock.lock, LW_EXCLUSIVE);
	gslot = ent_reserve(s, sh, k, flags, off, l.total, gen, &evicted);
	if (gslot < 0)
	{
		sh->flight[flight].len = 0;
		LWLockRelease(&dshm_buckets(s)[bidx].lock.lock);
		LWLockRelease(&sh->lock.lock);
		sift_stat_add(SIFT_STAT_DICT_SHARED_HELD, 1);
		return SIFT_DICTSHM_DEFERRED;
	}
	sh->flight[flight].key = *k;
	sh->flight[flight].flags = flags;
	inflight_shard = sh_idx;
	inflight_slot = gslot;
	inflight_flight = flight;
	LWLockRelease(&dshm_buckets(s)[bidx].lock.lock);
	LWLockRelease(&sh->lock.lock);

	rec = ring + off;
	memcpy(rec, &h, sizeof(h));
	memcpy(rec + sizeof(h), d->off, ((Size) d->n + 1) * sizeof(uint32));
	memcpy(rec + l.bytes_at, d->bytes, d->nbytes);
	if (flags & F_SLOTS)
		memcpy(rec + l.slots_at, d->slots, (Size) d->nslots * sizeof(uint64));
	if (flags & F_ORDER)
		memcpy(rec + l.order_at, d->sorted, (Size) d->n * sizeof(uint32));

	LWLockAcquire(&sh->lock.lock, LW_EXCLUSIVE);
	LWLockAcquire(&dshm_buckets(s)[bidx].lock.lock, LW_EXCLUSIVE);
	sh->flight[flight].len = 0;
	inflight_slot = inflight_shard = inflight_flight = -1;
	pg_atomic_fetch_add_u64(&s->tick, 1);
	ent_publish(s, gslot, k);
	LWLockRelease(&dshm_buckets(s)[bidx].lock.lock);
	LWLockRelease(&sh->lock.lock);
	sift_shm_note_eviction(SIFT_SHM_COL_DICT, evicted);
	return SIFT_DICTSHM_KEPT;
}

bool
sift_dictshm_stat(SiftShmStat *st)
{
	Dshm	   *s = sift_dsm_find(DSHM_NAME, NULL);

	if (s == NULL)
		return false;
	sift_tranche_register(s->tranche, DSHM_TRANCHE);
	for (int b = 0; b < s->nbuckets; b++)
	{
		LWLockAcquire(&dshm_buckets(s)[b].lock.lock, LW_SHARED);
		for (int i = b * DSHM_WAYS; i < (b + 1) * DSHM_WAYS; i++)
			if (ent_state(&s->dir[i]) == E_LIVE)
				st->used += s->dir[i].len;
		LWLockRelease(&dshm_buckets(s)[b].lock.lock);
	}
	st->hits = dshm_hits(s);
	st->misses = 0;
	for (int i = 0; i < DSHM_COUNTS; i++)
		st->misses += pg_atomic_read_u64(&s->count[i].misses);
	st->has_used = st->has_counts = true;
	return true;
}

static void
dictshm_invalidate(const RelFileLocator *loc, Oid db)
{
	Dshm	   *s = sift_dsm_find(DSHM_NAME, NULL);

	if (s == NULL)
		return;
	sift_tranche_register(s->tranche, DSHM_TRANCHE);
	for (int b = 0; b < s->nbuckets; b++)
	{
		LWLock	   *lock = &dshm_buckets(s)[b].lock.lock;

		LWLockAcquire(lock, LW_EXCLUSIVE);
		for (int i = b * DSHM_WAYS; i < (b + 1) * DSHM_WAYS; i++)
		{
			DshmEnt    *e = &s->dir[i];

			if (ent_state(e) != E_LIVE)
				continue;
			if (loc != NULL ? RelFileLocatorEquals(e->key.rel, *loc) : e->key.rel.dbOid == db)
				ent_retire(e);
		}
		LWLockRelease(lock);
	}
}

void
sift_dictshm_invalidate_rel(const RelFileLocator *loc)
{
	dictshm_invalidate(loc, InvalidOid);
}

void
sift_dictshm_invalidate_db(Oid db)
{
	dictshm_invalidate(NULL, db);
}

void
sift_dictshm_init(void)
{
	sift_shm_manifest_register_invalidator(sift_dictshm_invalidate_rel, sift_dictshm_invalidate_db);
}
