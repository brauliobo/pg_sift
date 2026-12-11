/*
 * col/leafshm.c - sharded leaf statistics cache shared by all backends (col/leafshm.h).
 *
 * Uses up to LSHM_RING_SHARDS (16) independent lock-striped ring shards and an O(1)
 * intrusive doubly-linked ring list ordered by (wrap_gen, off) — eliminating the global
 * write_lock bottleneck and O(N) memmove on every write/eviction.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "port/atomics.h"
#include "port/pg_crc32c.h"
#include "storage/lwlock.h"

#include "core/cmp.h"
#include "core/shm/arena.h"
#include "core/shm/budget.h"
#include "core/shm/manifest.h"
#include "core/shm/dsmreg.h"
#include "col/leafshm.h"

#define LSHM_DIR			4096
#define LSHM_WAYS			8
#define LSHM_NBUCKETS		(LSHM_DIR / LSHM_WAYS)
#define LSHM_RING_SHARDS	16
#define LSHM_STRIPES		64
#define LSHM_COUNTS			32
#define LSHM_FLIGHTS		16
#define LSHM_TICK_LAG		64
#define LSHM_MAGIC			0x4C534832
#define LSHM_NAME			"sift_col_leaf_stats_8"
#define LSHM_TRANCHE		"SiftLeafShm"

typedef struct LshmEnt
{
	/* MEM[MEM-SHM-15]: DSM leaf stats dir entry (48 B) */
	uint64		stamp;
	Size		off,
				len;
	pg_atomic_uint64 tick;
	RelFileNumber rel;
	Oid			db;
	LshmKind	kind;
	bool		used;
	bool		scope;
}			LshmEnt;
StaticAssertDecl(sizeof(LshmEnt) == 48, "LshmEnt is 48 bytes");

typedef struct LshmFlight
{
	Size		off,
				len;
}			LshmFlight;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) LshmStripe
{
	pg_atomic_uint32 seq;
} LshmStripe;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) LshmCount
{
	pg_atomic_uint64 hits,
				misses;
} LshmCount;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) LshmShard
{
	LWLockPadded write_lock;
	Size		base;
	Size		size;
	Size		cap;			/* the bytes from base its pool holds: the records lie below base + cap */
	Size		head;
	Size		used_bytes;
	uint64		wrap_gen;
	int16		list_head;		/* oldest entry in shard ring (-1: empty) */
	int16		list_tail;		/* newest entry in shard ring (-1: empty) */
	LshmFlight	flight[LSHM_FLIGHTS];
} LshmShard;

typedef struct LshmRingLink
{
	int16		prev;
	int16		next;
	bool		linked;
	bool		inflight;
	uint64		gen;
} LshmRingLink;

typedef struct Lshm
{
	SiftShmArena arena;
	int			tranche;
	int			nshards;		/* 1..LSHM_RING_SHARDS (power of two) */
	Size		size;
	pg_atomic_uint64 tick;
	LshmShard	shard[LSHM_RING_SHARDS];
	LshmStripe	stripe[LSHM_STRIPES] pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	LshmCount	count[LSHM_COUNTS];
	LshmRingLink link[LSHM_DIR];
	LshmEnt		dir[LSHM_DIR] pg_attribute_aligned(PG_CACHE_LINE_SIZE);
}			Lshm;

/* the records start on a page of their own: their pages are charged as the shards grow into them */
#define LSHM_DATA_AT		TYPEALIGN(SIFT_SHM_ARENA_STEP, sizeof(Lshm))

typedef struct LshmHdr
{
	uint32		magic;
	pg_crc32c	crc;
	uint32		ncols;
	uint32		nsamples;
	uint32		zn;
	uint32		kind;
	uint64		zunits;
	uint64		zstride;
}			LshmHdr;

static Lshm *lshm;
static bool lshm_failed;

static char *
lshm_data(Lshm *s)
{
	return (char *) s + LSHM_DATA_AT;
}

static int
lshm_bucket_idx(RelFileNumber rel)
{
	return (int) ((rel * UINT32_C(2654435761)) % LSHM_NBUCKETS);
}

static int
lshm_bucket(RelFileNumber rel)
{
	return lshm_bucket_idx(rel) * LSHM_WAYS;
}

static inline int
lshm_shard_idx(const Lshm *s, RelFileNumber rel)
{
	return lshm_bucket_idx(rel) & (s->nshards - 1);
}

static inline int
lshm_shard_of_slot(const Lshm *s, int slot)
{
	return (slot / LSHM_WAYS) & (s->nshards - 1);
}

static pg_atomic_uint32 *
lshm_seq(Lshm *s, int slot)
{
	return &s->stripe[(slot / LSHM_WAYS) % LSHM_STRIPES].seq;
}

static LshmCount *
lshm_count(Lshm *s)
{
	return &s->count[MyProcNumber & (LSHM_COUNTS - 1)];
}

static int
lshm_shard_count(Size bytes)
{
	int			n = 1;

	/* Keep >= 64 KB per ring shard so large multi-column zone records fit cleanly */
	while (n < LSHM_RING_SHARDS && bytes >= (Size) (n * 2) * (64 * 1024))
		n <<= 1;
	return n;
}

static void
lshm_init(SIFT_DSM_INIT_ARGS)
{
	Lshm	   *s = ptr;
	Size		total = sift_shm_pool_bytes(SIFT_SHM_COL_LEAF) - LSHM_DATA_AT;
	int			ns = lshm_shard_count(total);
	Size		per_shard = ns > 1 ? TYPEALIGN_DOWN(SIFT_SHM_ARENA_STEP, total / (Size) ns) : total;

	memset(s, 0, sizeof(Lshm));
	sift_shm_arena_init(&s->arena, ptr, LSHM_DATA_AT, LSHM_DATA_AT + total);
	s->tranche = sift_tranche_new(LSHM_TRANCHE);
	s->nshards = ns;
	s->size = total;
	pg_atomic_init_u64(&s->tick, 0);
	for (int i = 0; i < LSHM_RING_SHARDS; i++)
	{
		LshmShard  *sh = &s->shard[i];

		LWLockInitialize(&sh->write_lock.lock, s->tranche);
		sh->base = i < ns ? (Size) i * per_shard : 0;
		sh->size = i < ns ? per_shard : 0;
		sh->cap = s->arena.paged ? 0 : sh->size;
		sh->head = sh->base;
		sh->wrap_gen = 1;
		sh->list_head = -1;
		sh->list_tail = -1;
	}
	for (int i = 0; i < LSHM_STRIPES; i++)
		pg_atomic_init_u32(&s->stripe[i].seq, 0);
	for (int i = 0; i < LSHM_COUNTS; i++)
	{
		pg_atomic_init_u64(&s->count[i].hits, 0);
		pg_atomic_init_u64(&s->count[i].misses, 0);
	}
	for (int i = 0; i < LSHM_DIR; i++)
	{
		pg_atomic_init_u64(&s->dir[i].tick, 0);
		s->link[i].prev = -1;
		s->link[i].next = -1;
		s->link[i].linked = false;
		s->link[i].inflight = false;
	}
}

static Lshm *
lshm_get(void)
{
	Size		bytes = sift_shm_pool_bytes(SIFT_SHM_COL_LEAF);

	if (bytes <= LSHM_DATA_AT || lshm_failed)
		return NULL;
	if (lshm == NULL)
	{
		lshm = sift_dsm_attach_arena(LSHM_NAME, bytes, LSHM_DATA_AT, lshm_init, &lshm_failed,
									 "the statistics of the column indexes", "sift.shared_cache_kb", false);
		if (lshm != NULL)
			sift_tranche_register(lshm->tranche, LSHM_TRANCHE);
	}
	return lshm;
}

static Size
record_size(LshmKind kind, int ncols, uint32 zn, int nsamples)
{
	if (kind == LSHM_PRE)
		return sizeof(LshmHdr) + sizeof(SiftColPreStats);
	return sizeof(LshmHdr) + ncols * sizeof(SiftColLeafStats) + nsamples * (sizeof(uint64) + 2 * (Size) zn * sizeof(int64));
}

static pg_crc32c
record_crc(const char *rec, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, rec + sizeof(LshmHdr), len - sizeof(LshmHdr));
	FIN_CRC32C(crc);
	return crc;
}

typedef struct LshmHit
{
	int			slot;
	uint64		stamp;
	Size		off,
				len;
} LshmHit;

static bool
lshm_find(Lshm *s, RelFileNumber rel, bool scope, LshmKind kind, const uint64 *stamp, LshmHit *hit)
{
	const int	first = lshm_bucket(rel);
	const int	sh_idx = lshm_shard_idx(s, rel);
	pg_atomic_uint32 *seq = lshm_seq(s, first);

	for (;;)
	{
		uint32		before = pg_atomic_read_u32(seq);
		bool		found = false;

		if (before & 1)
		{
			LWLockAcquire(&s->shard[sh_idx].write_lock.lock, LW_SHARED);
			LWLockRelease(&s->shard[sh_idx].write_lock.lock);
			continue;
		}
		pg_read_barrier();
		for (int i = first; i < first + LSHM_WAYS && !found; i++)
		{
			const LshmEnt *e = &s->dir[i];

			if (e->used && e->rel == rel && e->db == MyDatabaseId && e->scope == scope && e->kind == kind && (stamp == NULL || e->stamp == *stamp))
			{
				*hit = (LshmHit) {.slot = i,.stamp = e->stamp,.off = e->off,.len = e->len};
				found = true;
			}
		}
		pg_read_barrier();
		if (pg_atomic_read_u32(seq) == before)
			return found;
	}
}

static void
lshm_touch(Lshm *s, int slot)
{
	uint64		now = pg_atomic_read_u64(&s->tick);

	if (now - pg_atomic_read_u64(&s->dir[slot].tick) >= LSHM_TICK_LAG)
		pg_atomic_write_u64(&s->dir[slot].tick, now);
}

bool
sift_col_leafshm_peek(RelFileNumber rel, bool scope, LshmKind kind, uint64 *stamp)
{
	Lshm	   *s = lshm_get();
	LshmHit		hit;

	if (s == NULL || !lshm_find(s, rel, scope, kind, NULL, &hit))
		return false;
	*stamp = hit.stamp;
	return true;
}

/* the entry names a record within the ring */
static bool
lshm_hit_fits(const Lshm *s, const LshmHit *hit)
{
	return hit->len >= sizeof(LshmHdr) && hit->off <= s->size && hit->len <= s->size - hit->off;
}

/*
 * a copy of the record the ring holds for the index under the stamp, into buf when it fits cap, NULL: none. The copy runs under the shared write lock: a writer takes the
 * place of a record in the directory under the exclusive lock and copies only into places no entry names, so no writer copies over the record meanwhile
 */
static char *
lshm_copy(RelFileNumber rel, bool scope, LshmKind kind, uint64 stamp, char *buf, Size cap, Size *len)
{
	Lshm	   *s = lshm_get();
	LshmHit		hit;
	char	   *rec = NULL;
	LshmShard  *sh;

	if (s == NULL)
		return NULL;
	*len = 0;
	sh = &s->shard[lshm_shard_idx(s, rel)];
	LWLockAcquire(&sh->write_lock.lock, LW_SHARED);
	if (lshm_find(s, rel, scope, kind, &stamp, &hit) && lshm_hit_fits(s, &hit))
	{
		rec = hit.len <= cap ? buf : palloc(hit.len);
		memcpy(rec, lshm_data(s) + hit.off, hit.len);
	}
	LWLockRelease(&sh->write_lock.lock);
	if (rec == NULL)
	{
		pg_atomic_fetch_add_u64(&lshm_count(s)->misses, 1);
		return NULL;
	}
	pg_atomic_fetch_add_u64(&lshm_count(s)->hits, 1);
	lshm_touch(s, hit.slot);
	*len = hit.len;
	return rec;
}

static bool
record_whole(const char *rec, Size len, LshmKind kind, const LshmHdr *h)
{
	return h->magic == LSHM_MAGIC && h->kind == kind && h->zn <= SIFT_COL_ZONE_SAMPLE &&
		len == record_size(kind, h->ncols, h->zn, h->nsamples) && h->crc == record_crc(rec, len);
}

bool
sift_col_leafshm_read(RelFileNumber rel, bool scope, uint64 stamp, int ncols, SiftColLeafStats *st, SiftColZones *zs)
{
	Size		len;
	char	   *rec = lshm_copy(rel, scope, LSHM_LEAF, stamp, NULL, 0, &len);
	const char *p;
	LshmHdr		h;
	int			nsamples = 0;
	bool		whole = false;

	if (rec == NULL)
		return false;
	memcpy(&h, rec, sizeof(h));
	for (int c = 0; c < zs->ncols; c++)
		nsamples += zs->lo[c] != NULL;
	if (h.ncols == (uint32) ncols && h.nsamples == (uint32) nsamples && record_whole(rec, len, LSHM_LEAF, &h))
	{
		p = rec + sizeof(LshmHdr);
		memcpy(st, p, ncols * sizeof(SiftColLeafStats));
		p += ncols * sizeof(SiftColLeafStats);
		zs->n = h.zn;
		zs->units = h.zunits;
		zs->stride = h.zstride;
		whole = true;
		for (int k = 0; k < nsamples && whole; k++)
		{
			uint64		c;

			memcpy(&c, p, sizeof(c));
			p += sizeof(c);
			if (c >= (uint64) zs->ncols || zs->lo[c] == NULL)
			{
				whole = false;
				break;
			}
			memcpy(zs->lo[c], p, h.zn * sizeof(int64));
			p += h.zn * sizeof(int64);
			memcpy(zs->hi[c], p, h.zn * sizeof(int64));
			p += h.zn * sizeof(int64);
		}
	}
	pfree(rec);
	return whole;
}

bool
sift_col_leafshm_pre_read(RelFileNumber rel, bool scope, uint64 stamp, SiftColPreStats *pre)
{
	Size		len;
	char		buf[sizeof(LshmHdr) + sizeof(SiftColPreStats)];
	char	   *rec = lshm_copy(rel, scope, LSHM_PRE, stamp, buf, sizeof(buf), &len);
	LshmHdr		h;
	bool		whole;

	if (rec == NULL)
		return false;
	memcpy(&h, rec, sizeof(h));
	whole = record_whole(rec, len, LSHM_PRE, &h);
	if (whole)
		memcpy(pre, rec + sizeof(LshmHdr), sizeof(*pre));
	if (rec != buf)
		pfree(rec);
	return whole;
}

static void
lshm_change_begin(Lshm *s, int slot)
{
	pg_atomic_uint32 *seq = lshm_seq(s, slot);

	pg_atomic_write_u32(seq, pg_atomic_read_u32(seq) + 1);
	pg_write_barrier();
}

static void
lshm_change_end(Lshm *s, int slot)
{
	pg_atomic_uint32 *seq = lshm_seq(s, slot);

	pg_write_barrier();
	pg_atomic_write_u32(seq, pg_atomic_read_u32(seq) + 1);
}

static void
lshm_unlink(Lshm *s, LshmShard *sh, int slot)
{
	LshmRingLink *lk = &s->link[slot];

	if (!lk->linked)
		return;
	if (lk->prev >= 0)
		s->link[lk->prev].next = lk->next;
	else
		sh->list_head = lk->next;
	if (lk->next >= 0)
		s->link[lk->next].prev = lk->prev;
	else
		sh->list_tail = lk->prev;
	lk->prev = lk->next = -1;
	lk->linked = false;
}

static void
lshm_link_tail(Lshm *s, LshmShard *sh, int slot, uint64 gen)
{
	LshmRingLink *lk = &s->link[slot];

	Assert(!lk->linked);
	lk->gen = gen;
	lk->prev = sh->list_tail;
	lk->next = -1;
	lk->linked = true;
	if (sh->list_tail >= 0)
		s->link[sh->list_tail].next = (int16) slot;
	else
		sh->list_head = (int16) slot;
	sh->list_tail = (int16) slot;
}

static void
lshm_free(Lshm *s, LshmShard *sh, int slot)
{
	LshmEnt    *e = &s->dir[slot];

	lshm_change_begin(s, slot);
	e->used = false;
	lshm_change_end(s, slot);
	sh->used_bytes -= e->len;
	lshm_unlink(s, sh, slot);
}

static int
lshm_evict_range(Lshm *s, LshmShard *sh, Size off, Size len, uint64 gen)
{
	int			evicted = 0;

	for (int cur = sh->list_head; cur >= 0;)
	{
		int			nxt = s->link[cur].next;
		LshmEnt    *e = &s->dir[cur];

		if (s->link[cur].gen == gen)
			break;
		if (s->link[cur].gen + 1 == gen && e->off >= off + len)
			break;
		if (!s->link[cur].inflight && e->off < off + len && off < e->off + e->len)
		{
			lshm_free(s, sh, cur);
			evicted++;
		}
		cur = nxt;
	}
	return evicted;
}

static void
lshm_publish_reserved(Lshm *s, LshmShard *sh, int slot, const LshmEnt *e)
{
	LshmEnt    *d = &s->dir[slot];

	lshm_change_begin(s, slot);
	d->stamp = e->stamp;
	d->off = e->off;
	d->len = e->len;
	d->rel = e->rel;
	d->db = e->db;
	d->kind = e->kind;
	d->scope = e->scope;
	d->used = true;
	pg_atomic_write_u64(&d->tick, pg_atomic_read_u64(&s->tick));
	lshm_change_end(s, slot);
	sh->used_bytes += e->len;
}

static bool
lshm_clear_older(Lshm *s, LshmShard *sh, RelFileNumber rel, bool scope, LshmKind kind, uint64 stamp)
{
	bool		newer = false;
	int			first = lshm_bucket(rel);

	for (int i = first; i < first + LSHM_WAYS; i++)
		if (s->dir[i].used && s->dir[i].rel == rel && s->dir[i].db == MyDatabaseId && s->dir[i].scope == scope && s->dir[i].kind == kind)
		{
			if (s->dir[i].stamp > stamp)
				newer = true;
			else
				lshm_free(s, sh, i);
		}
	return newer;
}

static int
lshm_place(Lshm *s, RelFileNumber rel)
{
	int			first = lshm_bucket(rel);
	int			slot = -1;

	for (int i = first; i < first + LSHM_WAYS; i++)
	{
		if (s->link[i].inflight)
			continue;
		if (!s->dir[i].used)
			return i;
		if (slot < 0 || pg_atomic_read_u64(&s->dir[i].tick) < pg_atomic_read_u64(&s->dir[slot].tick))
			slot = i;
	}
	return slot;
}

static int
lshm_fly(LshmShard *sh, Size off, Size len)
{
	int			free_idx = -1;

	for (int i = 0; i < LSHM_FLIGHTS; i++)
	{
		const LshmFlight *f = &sh->flight[i];

		if (f->len == 0)
			free_idx = free_idx < 0 ? i : free_idx;
		else if (f->off < off + len && off < f->off + f->len)
			return -1;
	}
	if (free_idx >= 0)
		sh->flight[free_idx] = (LshmFlight) {.off = off,.len = len};
	return free_idx;
}

/* The charged room of the shard grows a step at a time to the end of a record of len after the head; the ring wraps where the pool has no more room. Under the write lock */
static void
lshm_grow(Lshm *s, LshmShard *sh, Size len)
{
	Size		want = Min(TYPEALIGN(SIFT_SHM_ARENA_STEP, sh->head + len - sh->base), sh->size);

	if (sh->head + len <= sh->base + sh->size && sh->cap < want &&
		sift_shm_arena_grow(&s->arena, SIFT_SHM_COL_LEAF, lshm_data(s) + sh->base + sh->cap, want - sh->cap))
		sh->cap = want;
}

/*
 * The records of the shard that end past base + keep go, but those being copied in, and the pages past the last record kept go back to the pool; the head wraps where it was
 * past them. Under the write lock. The bytes given back
 */
static Size
lshm_cut(Lshm *s, LshmShard *sh, Size keep)
{
	Size		end = sh->base + keep;
	Size		new_cap,
				old_cap = sh->cap;
	int			evicted = 0;

	for (int i = 0; i < LSHM_FLIGHTS; i++)
		if (sh->flight[i].len > 0)
			end = Max(end, sh->flight[i].off + sh->flight[i].len);
	for (int cur = sh->list_head; cur >= 0;)
	{
		int			nxt = s->link[cur].next;
		LshmEnt    *e = &s->dir[cur];

		if (e->off + e->len > end)
		{
			if (s->link[cur].inflight)
				end = e->off + e->len;
			else
			{
				lshm_free(s, sh, cur);
				evicted++;
			}
		}
		cur = nxt;
	}
	new_cap = Min(TYPEALIGN(SIFT_SHM_ARENA_STEP, end - sh->base), old_cap);
	if (sh->head > sh->base + new_cap)
	{
		sh->head = sh->base;
		sh->wrap_gen++;
	}
	sift_shm_note_eviction(SIFT_SHM_COL_LEAF, evicted);
	sh->cap = new_cap;
	return sift_shm_arena_cut(&s->arena, SIFT_SHM_COL_LEAF, lshm_data(s) + sh->base + new_cap, old_cap - new_cap);
}

/* A pool over its share (the limit was lowered under it) is given back from the tail of the ring that writes. Under the write lock */
static void
lshm_fit(Lshm *s, LshmShard *sh)
{
	Size		over = s->arena.paged ? sift_shm_pool_over(SIFT_SHM_COL_LEAF) : 0;

	if (over > 0)
		lshm_cut(s, sh, sh->cap > over ? TYPEALIGN_DOWN(SIFT_SHM_ARENA_STEP, sh->cap - over) : 0);
}

/* The evictor of the ledger: the shards whose lock is free give back the tails of their rings */
static Size
lshm_evict(SiftShmPoolId pool, Size want)
{
	static int	next_shard;
	Size		freed = 0;

	if (pool != SIFT_SHM_COL_LEAF && pool != SIFT_SHM_NPOOL)
		return 0;
	if (lshm == NULL && !lshm_failed && (lshm = sift_dsm_find(LSHM_NAME, NULL)) != NULL)
		sift_tranche_register(lshm->tranche, LSHM_TRANCHE);
	if (lshm == NULL || !lshm->arena.paged)
		return 0;
	for (int i = 0; i < lshm->nshards && freed < want; i++)
	{
		LshmShard  *sh = &lshm->shard[next_shard++ & (lshm->nshards - 1)];

		if (!LWLockConditionalAcquire(&sh->write_lock.lock, LW_EXCLUSIVE))
			continue;
		freed += lshm_cut(lshm, sh, sh->cap > want - freed ? TYPEALIGN_DOWN(SIFT_SHM_ARENA_STEP, sh->cap - (want - freed)) : 0);
		LWLockRelease(&sh->write_lock.lock);
	}
	return freed;
}

static void
lshm_put(RelFileNumber rel, bool scope, uint64 stamp, char *rec, Size len, LshmHdr h)
{
	Lshm	   *s = lshm_get();
	LshmShard  *sh;
	Size		off,
				end_lim;
	uint64		gen;
	bool		wrapped;
	int			slot,
				flight,
				evicted;

	if (s == NULL)
		return;
	sh = &s->shard[lshm_shard_idx(s, rel)];
	if (len > sh->size)
		return;
	h.magic = LSHM_MAGIC;
	h.crc = record_crc(rec, len);
	memcpy(rec, &h, sizeof(h));

	LWLockAcquire(&sh->write_lock.lock, LW_EXCLUSIVE);
	lshm_fit(s, sh);
	lshm_grow(s, sh, len);
	end_lim = sh->base + sh->cap;
	wrapped = sh->head + len > end_lim;
	off = wrapped ? sh->base : sh->head;
	if (len > sh->cap || (flight = lshm_fly(sh, off, len)) < 0)
	{
		LWLockRelease(&sh->write_lock.lock);
		return;
	}
	(void) lshm_clear_older(s, sh, rel, scope, h.kind, PG_UINT64_MAX);
	slot = lshm_place(s, rel);
	if (slot < 0)
	{
		sh->flight[flight].len = 0;
		LWLockRelease(&sh->write_lock.lock);
		return;
	}
	if (wrapped)
		sh->wrap_gen++;
	gen = sh->wrap_gen;
	sh->head = off + len;
	pg_atomic_fetch_add_u64(&s->tick, 1);
	evicted = lshm_evict_range(s, sh, off, len, gen);
	if (s->dir[slot].used)
	{
		lshm_free(s, sh, slot);
		evicted++;
	}
	/* Link placeholder into the ring at reservation time so ring order stays strictly monotonic in (gen, off) */
	s->dir[slot].off = off;
	s->dir[slot].len = len;
	lshm_link_tail(s, sh, slot, gen);
	s->link[slot].inflight = true;
	LWLockRelease(&sh->write_lock.lock);

	memcpy(lshm_data(s) + off, rec, len);

	LWLockAcquire(&sh->write_lock.lock, LW_EXCLUSIVE);
	sh->flight[flight].len = 0;
	s->link[slot].inflight = false;
	if (lshm_clear_older(s, sh, rel, scope, h.kind, stamp))
		lshm_unlink(s, sh, slot);
	else
		lshm_publish_reserved(s, sh, slot, &(LshmEnt) {.rel = rel,.db = MyDatabaseId,.scope = scope,.kind = h.kind,.stamp = stamp,.off = off,.len = len});
	LWLockRelease(&sh->write_lock.lock);
	sift_shm_note_eviction(SIFT_SHM_COL_LEAF, evicted);
}

void
sift_col_leafshm_write(RelFileNumber rel, bool scope, uint64 stamp, int ncols, const SiftColLeafStats *st, const SiftColZones *zs)
{
	int			nsamples = 0;
	Size		len;
	char	   *rec,
			   *p;

	for (int c = 0; c < zs->ncols; c++)
		nsamples += zs->lo[c] != NULL;
	len = record_size(LSHM_LEAF, ncols, zs->n, nsamples);
	rec = palloc(len);
	p = rec + sizeof(LshmHdr);
	memcpy(p, st, ncols * sizeof(SiftColLeafStats));
	p += ncols * sizeof(SiftColLeafStats);
	for (int c = 0; c < zs->ncols; c++)
		if (zs->lo[c] != NULL)
		{
			uint64		cc = c;

			memcpy(p, &cc, sizeof(cc));
			p += sizeof(cc);
			memcpy(p, zs->lo[c], zs->n * sizeof(int64));
			p += zs->n * sizeof(int64);
			memcpy(p, zs->hi[c], zs->n * sizeof(int64));
			p += zs->n * sizeof(int64);
		}
	lshm_put(rel, scope, stamp, rec, len, (LshmHdr) {.kind = LSHM_LEAF,.ncols = ncols,.nsamples = nsamples,.zn = zs->n,.zunits = zs->units,.zstride = zs->stride});
	pfree(rec);
}

void
sift_col_leafshm_pre_write(RelFileNumber rel, bool scope, uint64 stamp, const SiftColPreStats *pre)
{
	Size		len = record_size(LSHM_PRE, 0, 0, 0);
	char	   *rec = palloc(len);

	memcpy(rec + sizeof(LshmHdr), pre, sizeof(*pre));
	lshm_put(rel, scope, stamp, rec, len, (LshmHdr) {.kind = LSHM_PRE});
	pfree(rec);
}

bool
sift_col_leafshm_stat(SiftShmStat *st)
{
	Lshm	   *s = sift_dsm_find(LSHM_NAME, NULL);

	if (s == NULL)
		return false;
	sift_tranche_register(s->tranche, LSHM_TRANCHE);
	for (int i = 0; i < s->nshards; i++)
	{
		LWLockAcquire(&s->shard[i].write_lock.lock, LW_SHARED);
		st->used += s->shard[i].used_bytes;
		LWLockRelease(&s->shard[i].write_lock.lock);
	}
	st->hits = st->misses = 0;
	for (int i = 0; i < LSHM_COUNTS; i++)
	{
		st->hits += pg_atomic_read_u64(&s->count[i].hits);
		st->misses += pg_atomic_read_u64(&s->count[i].misses);
	}
	st->has_used = st->has_counts = true;
	return true;
}

void
sift_col_leafshm_invalidate_rel(const RelFileLocator *loc)
{
	Lshm	   *s = sift_dsm_find(LSHM_NAME, NULL);
	int			first,
				sh_idx;
	LshmShard  *sh;

	if (s == NULL || loc == NULL)
		return;
	sift_tranche_register(s->tranche, LSHM_TRANCHE);
	first = lshm_bucket(loc->relNumber);
	sh_idx = lshm_shard_idx(s, loc->relNumber);
	sh = &s->shard[sh_idx];
	LWLockAcquire(&sh->write_lock.lock, LW_EXCLUSIVE);
	for (int i = first; i < first + LSHM_WAYS; i++)
		if (s->dir[i].used && s->dir[i].rel == loc->relNumber && s->dir[i].db == loc->dbOid)
			lshm_free(s, sh, i);
	LWLockRelease(&sh->write_lock.lock);
}

void
sift_col_leafshm_invalidate_db(Oid db)
{
	Lshm	   *s = sift_dsm_find(LSHM_NAME, NULL);

	if (s == NULL)
		return;
	sift_tranche_register(s->tranche, LSHM_TRANCHE);
	for (int sh_idx = 0; sh_idx < s->nshards; sh_idx++)
	{
		LshmShard  *sh = &s->shard[sh_idx];

		LWLockAcquire(&sh->write_lock.lock, LW_EXCLUSIVE);
		for (int i = 0; i < LSHM_DIR; i++)
			if (lshm_shard_of_slot(s, i) == sh_idx && s->dir[i].used && s->dir[i].db == db)
				lshm_free(s, sh, i);
		LWLockRelease(&sh->write_lock.lock);
	}
}

void
sift_col_leafshm_init(void)
{
	sift_shm_manifest_register_invalidator(sift_col_leafshm_invalidate_rel, sift_col_leafshm_invalidate_db);
	sift_shm_register_evictor(lshm_evict);
}
