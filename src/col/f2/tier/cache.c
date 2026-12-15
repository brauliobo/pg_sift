/* Cold chunks are immutable files. A backend verifies peer files before holding them open. */
#include "core/host.h"

#include <dirent.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/fd.h"

#include "core/bounds.h"
#include "col/f2/tier/cache_int.h"
#include "core/hash.h"
#ifndef SIFT_S49_STANDALONE
#include "core/shm/dsmreg.h"
#include "storage/spin.h"
#endif
#ifndef SIFT_S49_STANDALONE
#include "col/f2/tier/filecache.h"
#include "col/f2/tier/nvmeseg.h"
#endif

#define MIN_BUCKETS		64
#define MAX_FIRST_BUCKETS	(UINT32_C(1) << 20)
#define MAX_BUCKETS		(UINT32_C(1) << 26)
#define TIER_QUOTA_SLOTS	32

StaticAssertDecl((Size) MAX_BUCKETS * sizeof(void *) <= MaxAllocSize, "the chains of the most buckets are one allocation");

typedef struct TierQuotaSlot
{
	uint64		hash;
	uint64		bytes;
	bool		inited;
} TierQuotaSlot;

typedef struct TierQuotaTable
{
#ifndef SIFT_S49_STANDALONE
	slock_t		lock;
#endif
	TierQuotaSlot slots[TIER_QUOTA_SLOTS];
} TierQuotaTable;


#ifndef SIFT_S49_STANDALONE
static void
quota_table_init(SIFT_DSM_INIT_ARGS)
{
	TierQuotaTable *qt = ptr;

	memset(qt, 0, sizeof(*qt));
	SpinLockInit(&qt->lock);
}
#endif

static TierQuotaTable *
quota_table(void)
{
#ifndef SIFT_S49_STANDALONE
	static TierQuotaTable *qt = NULL;

	if (qt == NULL)
		qt = sift_dsm_try("sift_tier_quota_1", sizeof(TierQuotaTable), quota_table_init);
	return qt;
#else
	static TierQuotaTable qt;

	return &qt;
#endif
}

static uint64
hash_dir_path(const char *dir)
{
	uint64		h = UINT64CONST(0xCBF29CE484222325);

	for (const unsigned char *p = (const unsigned char *) dir; *p; p++)
	{
		h ^= *p;
		h *= UINT64CONST(0x100000001B3);
	}
	h = sift_fmix64(h);
	return h != 0 ? h : 1;
}

static TierQuotaSlot *
quota_slot_find(TierQuotaTable *qt, uint64 hash, bool create)
{
	uint32		start = (uint32) hash % TIER_QUOTA_SLOTS;

	for (uint32 k = 0; k < TIER_QUOTA_SLOTS; k++)
	{
		TierQuotaSlot *s = &qt->slots[(start + k) % TIER_QUOTA_SLOTS];

		if (s->hash == hash)
			return s;
		if (s->hash == 0)
		{
			if (!create)
				return NULL;
			s->hash = hash;
			s->bytes = 0;
			s->inited = false;
			return s;
		}
	}
	return NULL;
}

static uint64
quota_total(const SiftTierCache *c)
{
	TierQuotaTable *qt = quota_table();
	uint64		bytes = c->st.resident_bytes;

	if (qt == NULL)
		return bytes;
#ifndef SIFT_S49_STANDALONE
	SpinLockAcquire(&qt->lock);
#endif
	{
		const TierQuotaSlot *s = quota_slot_find(qt, c->dir_hash, false);

		if (s != NULL && s->inited)
			bytes = Max(s->bytes, c->st.resident_bytes);
	}
#ifndef SIFT_S49_STANDALONE
	SpinLockRelease(&qt->lock);
#endif
	return bytes;
}

void
sift_tier_cache_quota_add(const SiftTierCache *c, int64 delta)
{
	TierQuotaTable *qt = quota_table();

	if (qt == NULL || delta == 0)
		return;
#ifndef SIFT_S49_STANDALONE
	SpinLockAcquire(&qt->lock);
#endif
	{
		TierQuotaSlot *s = quota_slot_find(qt, c->dir_hash, true);

		if (s != NULL)
		{
			s->inited = true;
			if (delta > 0)
				s->bytes += (uint64) delta;
			else
				s->bytes = s->bytes > (uint64) (-delta) ? s->bytes - (uint64) (-delta) : 0;
		}
	}
#ifndef SIFT_S49_STANDALONE
	SpinLockRelease(&qt->lock);
#endif
}

static void
quota_recalibrate(const SiftTierCache *c, uint64 bytes)
{
	TierQuotaTable *qt = quota_table();

	if (qt == NULL)
		return;
#ifndef SIFT_S49_STANDALONE
	SpinLockAcquire(&qt->lock);
#endif
	{
		TierQuotaSlot *s = quota_slot_find(qt, c->dir_hash, true);

		if (s != NULL)
		{
			s->inited = true;
			s->bytes = bytes;
		}
	}
#ifndef SIFT_S49_STANDALONE
	SpinLockRelease(&qt->lock);
#endif
}

static uint32
hash_of(uint64 hi, uint64 lo, uint32 idx)
{
	return (uint32) (((hi * 31 + lo + idx) * UINT64CONST(0x9E3779B97F4A7C15)) >> 24);
}

static inline uint32 bucket_of(const SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx) { return hash_of(hi, lo, idx) & (c->nbuckets - 1); }

Chunk *
sift_tier_cache_find(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx)
{
	for (Chunk *e = c->buckets[bucket_of(c, hi, lo, idx)]; e != NULL; e = e->hnext)
		if (e->hash_hi == hi && e->hash_lo == lo && e->idx == idx)
			return e;
	return NULL;
}

static void
lru_unlink(SiftTierCache *c, Chunk *e)
{
	if (e->prev)
		e->prev->next = e->next;
	else
		c->mru = e->next;
	if (e->next)
		e->next->prev = e->prev;
	else
		c->lru = e->prev;
	e->prev = e->next = NULL;
}

static void
lru_push_front(SiftTierCache *c, Chunk *e)
{
	e->prev = NULL;
	e->next = c->mru;
	if (c->mru)
		c->mru->prev = e;
	c->mru = e;
	if (c->lru == NULL)
		c->lru = e;
}
void
sift_tier_cache_touch(SiftTierCache *c, Chunk *e)
{
	lru_unlink(c, e);
	lru_push_front(c, e);
}


uint8 sift_tier_cache_chunk_shard(const Chunk *e) { return hash_of(e->hash_hi, e->hash_lo, e->idx) >> 24; }

void
sift_tier_cache_chunk_path(const SiftTierCache *c, const Chunk *e, char *out, size_t cap)
{
	snprintf(out, cap, "%s/%02x/%016llx%016llx-%08x.chk", c->dir, sift_tier_cache_chunk_shard(e), (unsigned long long) e->hash_hi, (unsigned long long) e->hash_lo, e->idx);
}

void
sift_tier_cache_close_chunk_fd(ChunkFd *slot)
{
	if (slot->chunk != NULL)
	{
		close(slot->fd);
		ReleaseExternalFD();
		*slot = (ChunkFd) {0};
	}
}

static void
close_chunk(SiftTierCache *c, const Chunk *e)
{
	for (int i = 0; i < CACHE_FDS; i++)
		if (c->fds[i].chunk == e)
			sift_tier_cache_close_chunk_fd(&c->fds[i]);
}

#ifndef SIFT_S49_STANDALONE
static void
sift_tier_cache_unlink_evicted_victim(const SiftFcEvicted *v)
{
	char		path[600];
	uint8		sh = (uint8) (hash_of(v->hash_hi, v->hash_lo, v->idx) >> 24);

	if (v->dir[0] == '\0' || v->seg_id > 0)
		return;
	snprintf(path, sizeof(path), "%s/%02x/%016llx%016llx-%08x.chk", v->dir, sh,
			 (unsigned long long) v->hash_hi, (unsigned long long) v->hash_lo, v->idx);
	unlink(path);
}

void
sift_tier_cache_publish(SiftTierCache *c, const Chunk *e)
{
	SiftFcEvicted victims[16];
	SiftFcLoc	loc = {.bytes = e->bytes,.seg_id = e->seg_id,.seg_off = e->seg_off,.payload_crc = e->payload_crc};
	int			nv = sift_fc_shm_insert_loc(c->dir_hash, e->hash_hi, e->hash_lo, e->idx, &loc, c->budget, victims, lengthof(victims));

	sift_phase_visit(sift_resource_id(col_tier_cache, cache_publish_visits, count));
	for (int v = 0; v < nv; v++)
	{
		Chunk	   *ve = strcmp(victims[v].dir, c->dir) == 0 ? sift_tier_cache_find(c, victims[v].hash_hi, victims[v].hash_lo, victims[v].idx) : NULL;

		if (ve != NULL)
			sift_tier_cache_drop(c, ve);
		else
			sift_tier_cache_unlink_evicted_victim(&victims[v]);
		c->st.evictions++;
	}
}

void
sift_tier_cache_fc_shm_unpin_unlink(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx)
{
	SiftFcEvicted vic;

	if (sift_fc_shm_unpin(dir_hash, hi, lo, idx, &vic))
		sift_tier_cache_unlink_evicted_victim(&vic);
}
#endif

/* Takes e out of the index and the directory */
void
sift_tier_cache_drop(SiftTierCache *c, Chunk *e)
{
	char		path[600];
	Chunk	  **pp = &c->buckets[bucket_of(c, e->hash_hi, e->hash_lo, e->idx)];
	bool		can_unlink = true;

	while (*pp != e)
		pp = &(*pp)->hnext;
	*pp = e->hnext;
	lru_unlink(c, e);
	close_chunk(c, e);
#ifndef SIFT_S49_STANDALONE
	if (c->use_shm)
		can_unlink = sift_fc_shm_remove(c->dir_hash, e->hash_hi, e->hash_lo, e->idx);
#endif
	if (can_unlink && e->seg_id == 0)
	{
		sift_tier_cache_chunk_path(c, e, path, sizeof(path));
		if (unlink(path) == 0)
			sift_tier_cache_quota_add(c, -(int64) (e->bytes + sizeof(ChunkTrailer)));
	}
	c->local_gen++;
	c->st.resident_bytes -= e->bytes + sizeof(ChunkTrailer);
	c->st.resident_chunks--;
	pfree(e);
}

/* The chains again, twice as many: a cache of many chunks keeps a chain of about one however much it holds */
static void
grow_buckets(SiftTierCache *c)
{
	uint32		n = c->nbuckets * 2;
	Chunk	  **buckets = MemoryContextAllocZero(c->cx, n * sizeof(Chunk *));

	for (uint32 i = 0; i < c->nbuckets; i++)
		for (Chunk *e = c->buckets[i], *next; e != NULL; e = next)
		{
			uint32		b = hash_of(e->hash_hi, e->hash_lo, e->idx) & (n - 1);

			next = e->hnext;
			e->hnext = buckets[b];
			buckets[b] = e;
		}
	pfree(c->buckets);
	c->buckets = buckets;
	c->nbuckets = n;
}

Chunk *
sift_tier_cache_add(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx, uint32 bytes)
{
	Chunk	   *e;
	uint32		b;

	if (c->nbuckets < MAX_BUCKETS && c->st.resident_chunks * 4 > (uint64) c->nbuckets * 3)
		grow_buckets(c);
	e = MemoryContextAllocZero(c->cx, sizeof(Chunk));
	b = bucket_of(c, hi, lo, idx);
	e->hash_hi = hi;
	e->hash_lo = lo;
	e->idx = idx;
	e->bytes = bytes;
	e->hnext = c->buckets[b];
	c->buckets[b] = e;
	lru_push_front(c, e);
	c->local_gen++;
	c->st.resident_bytes += bytes + sizeof(ChunkTrailer);
	c->st.resident_chunks++;
	return e;
}

/* A chunk of the directory that this backend has not seen: a peer wrote it, and its file is there with the size that chunk of the object has */
Chunk *
sift_tier_cache_adopt_peer(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx, uint32 bytes)
{
	Chunk		probe = {.hash_hi = hi, .hash_lo = lo, .idx = idx, .bytes = bytes};
	char		path[600];
	struct stat st;

	sift_tier_cache_chunk_path(c, &probe, path, sizeof(path));
	return stat(path, &st) == 0 && st.st_size == (off_t) (bytes + sizeof(ChunkTrailer)) ? sift_tier_cache_add(c, hi, lo, idx, bytes) : NULL;
}

void
sift_tier_cache_evict_down_to(SiftTierCache *c, uint64 bytes)
{
	while (c->st.resident_bytes > bytes && c->lru != NULL)
	{
		CHECK_FOR_INTERRUPTS();
		sift_tier_cache_drop(c, c->lru);
		c->st.evictions++;
	}
}

static void sync_directory(SiftTierCache *c, bool initial);

void
sift_tier_cache_evict_for_quota(SiftTierCache *c, uint64 extra_bytes, bool allow_sync)
{
	uint64		total = quota_total(c);
	uint64		peer;
	uint64		local_cap;

	if (total + extra_bytes <= c->budget)
		return;
	peer = total > c->st.resident_bytes ? total - c->st.resident_bytes : 0;
	local_cap = c->budget > peer + extra_bytes ? c->budget - peer - extra_bytes : 0;
	sift_tier_cache_evict_down_to(c, local_cap);
	if (allow_sync && quota_total(c) + extra_bytes > c->budget)
	{
		sync_directory(c, true);
		sift_tier_cache_evict_down_to(c, c->budget > extra_bytes ? c->budget - extra_bytes : 0);
	}
}

static void
evict_to_budget(SiftTierCache *c)
{
	sift_tier_cache_evict_for_quota(c, 0, false);
}

/* A temporary file of the cache that no live backend writes: the process whose id it names is gone (a name that does not carry one is nobody's) */
static bool
tmp_file_is_dead(const char *name)
{
	const char *at = strstr(name, ".tmp.");
	long		pid = at != NULL ? strtol(at + 5, NULL, 10) : 0;

	return pid <= 0 || (kill((pid_t) pid, 0) != 0 && errno == ESRCH);
}

typedef struct Found
{
	uint64		hi, lo;
	uint32		idx, bytes;
	int64		mtime_ns;
} Found;

static int
found_cmp(const void *a, const void *b)
{
	int64		x = ((const Found *) a)->mtime_ns, y = ((const Found *) b)->mtime_ns;

	return x < y ? -1 : x > y;
}

/* The chunk files of the directory d, oldest first; the temporary files of backends that are gone are removed */
static void
adopt_shard(SiftTierCache *c, uint8 shard, Found **f, int *nf, int *cap)
{
	struct dirent *de;
	char		dir[sizeof(c->dir) + 4];
	DIR		   *d;

	snprintf(dir, sizeof(dir), "%s/%02x", c->dir, shard);
	if ((d = AllocateDir(dir)) == NULL)
		return;
	while ((de = ReadDir(d, dir)) != NULL)
	{
		char		path[600];
		struct stat st;
		unsigned long long hi, lo;
		unsigned	idx;
		int			len = 0;

		CHECK_FOR_INTERRUPTS();
		if (!sift_tier_join_path(path, sizeof(path), dir, de->d_name))
			continue;
		if (strstr(de->d_name, ".tmp.") != NULL)
		{
			if (tmp_file_is_dead(de->d_name))
				unlink(path);
		}
		else if (sscanf(de->d_name, "%16llx%16llx-%8x.chk%n", &hi, &lo, &idx, &len) == 3 && de->d_name[len] == '\0' && stat(path, &st) == 0 && st.st_size > (off_t) sizeof(ChunkTrailer) &&
				 st.st_size - sizeof(ChunkTrailer) <= c->chunk_bytes)
		{
			struct timespec mtime = sift_stat_mtime(&st);

			if (sift_tier_cache_find(c, hi, lo, idx) != NULL)
				continue;
			if (*nf == *cap)
			{
				*cap = *cap ? *cap * 2 : 256;
				*f = *f ? repalloc(*f, *cap * sizeof(Found)) : palloc(*cap * sizeof(Found));
			}
			(*f)[(*nf)++] = (Found) {hi, lo, idx, st.st_size - sizeof(ChunkTrailer), (int64) mtime.tv_sec * 1000000000 + mtime.tv_nsec};
		}
	}
	FreeDir(d);
}

static void
adopt_shards(SiftTierCache *c, DIR *root, bool initial)
{
	Found	   *f = NULL;
	int			nf = 0, cap = 0;

	if (initial)
	{
		struct dirent *de;

		while ((de = ReadDir(root, c->dir)) != NULL)
		{
			CHECK_FOR_INTERRUPTS();
			if (strlen(de->d_name) == 2 && strspn(de->d_name, "0123456789abcdef") == 2)
				adopt_shard(c, strtoul(de->d_name, NULL, 16), &f, &nf, &cap);
		}
	}
	else
		adopt_shard(c, c->shard++, &f, &nf, &cap);
	if (nf > 0)
		qsort(f, nf, sizeof(Found), found_cmp);
	for (int i = nf; i > 0; i--)
	{
		Found	   *entry = &f[i - 1];
		Chunk	   *e = sift_tier_cache_add(c, entry->hi, entry->lo, entry->idx, entry->bytes);

		if (c->lru != e)
		{
			lru_unlink(c, e);
			e->prev = c->lru;
			if (c->lru != NULL)
				c->lru->next = e;
			else
				c->mru = e;
			c->lru = e;
		}
	}
	if (f != NULL)
		pfree(f);
	if (initial)
		quota_recalibrate(c, c->st.resident_bytes);
	evict_to_budget(c);
}

static void
forget_index(SiftTierCache *c)
{
	while (c->mru != NULL)
	{
		Chunk	   *e = c->mru;

		lru_unlink(c, e);
		close_chunk(c, e);
		pfree(e);
	}
	memset(c->buckets, 0, c->nbuckets * sizeof(Chunk *));
	c->st.resident_bytes = 0;
	c->st.resident_chunks = 0;
}

static void
sync_directory(SiftTierCache *c, bool initial)
{
	DIR		   *root = AllocateDir(c->dir);

	if (root != NULL && flock(dirfd(root), LOCK_EX | LOCK_NB) == 0)
	{
		adopt_shards(c, root, initial);
		c->unsynced_bytes = 0;
	}
	if (root != NULL)
		FreeDir(root);
	evict_to_budget(c);
}

#ifndef SIFT_S49_STANDALONE
static bool
recover_directory(SiftTierCache *c, SiftTierErr *err)
{
	DIR		   *root;

	sift_phase_visit(sift_resource_id(col_tier_cache, recover_directory_visits, count));
	if (c->persistent)
		return sift_nvme_recover_incremental(c, err);
	root = AllocateDir(c->dir);
	if (root == NULL || flock(dirfd(root), LOCK_EX) != 0)
	{
		sift_tier_fail(err, SIFT_TIER_E_IO, "locking the cache directory %s: %m", c->dir);
		if (root)
			FreeDir(root);
		return false;
	}
	if (!sift_fc_directory_ready(c->dir_hash, false))
	{
		adopt_shards(c, root, true);
		for (Chunk *e = c->lru; e; e = e->prev)
			sift_tier_cache_publish(c, e);
		forget_index(c);
		sift_fc_directory_ready(c->dir_hash, true);
	}
	FreeDir(root);
	return true;
}
#endif

void
sift_tier_cache_fetched(SiftTierCache *c, uint64 bytes)
{
	c->unsynced_bytes += bytes;
	sift_tier_cache_evict_for_quota(c, 0, true);
	if (!c->use_shm && c->unsynced_bytes >= Max((uint64) c->chunk_bytes, c->budget / 4))
		sync_directory(c, false);
}

static void
tier_cache_reset_cb(void *arg)
{
	TierCacheCleanup *cl = arg;
	SiftTierCache *c = cl->cache;

	if (c == NULL)
		return;
	cl->cache = NULL;
	for (int i = 0; i < CACHE_FDS; i++)
		sift_tier_cache_close_chunk_fd(&c->fds[i]);
}

SiftTierCache *
sift_tier_cache_open_ext(const char *dir, uint64 budget_bytes, uint32 chunk_bytes, bool persistent, SiftTierErr *err)
{
	SiftTierCache *c;
	char		probe[sizeof(c->dir) + 2];

	if (chunk_bytes < 4096 || chunk_bytes % 4096 != 0 || chunk_bytes > SIFT_TIER_MAX_RUN_BYTES || budget_bytes < chunk_bytes || strlen(dir) >= sizeof(c->dir) - 1)
	{
		sift_tier_fail(err, SIFT_TIER_E_ARG, "the cache needs a chunk of a multiple of 4096 bytes up to 16 MiB, a budget of at least one chunk and a directory name that fits");
		return NULL;
	}
	c = palloc0(sizeof(SiftTierCache));
	c->cx = CurrentMemoryContext;
	snprintf(c->dir, sizeof(c->dir), "%s", dir);
	c->dir_hash = hash_dir_path(c->dir);
	c->budget = budget_bytes;
	c->chunk_bytes = chunk_bytes;
	c->persistent = persistent;
	c->local_gen = 1;
	c->nbuckets = pg_nextpower2_32(Max(MIN_BUCKETS, (uint32) Min(budget_bytes / chunk_bytes * 2, MAX_FIRST_BUCKETS)));
	c->buckets = MemoryContextAllocZero(c->cx, c->nbuckets * sizeof(Chunk *));
	snprintf(probe, sizeof(probe), "%s/", dir);
	for (char *p = probe + 1; *p; p++)
		if (*p == '/')
		{
			*p = '\0';
			if (mkdir(probe, 0700) != 0 && errno != EEXIST)
			{
				sift_tier_fail(err, SIFT_TIER_E_IO, "the cache directory %s cannot be made: %m", dir);
				pfree(c->buckets);
				pfree(c);
				return NULL;
			}
			*p = '/';
		}
	c->cleanup = MemoryContextAllocZero(c->cx, sizeof(TierCacheCleanup));
	c->cleanup->cb = (MemoryContextCallback) {tier_cache_reset_cb, c->cleanup, NULL};
	c->cleanup->cache = c;
	MemoryContextRegisterResetCallback(c->cx, &c->cleanup->cb);
#ifndef SIFT_S49_STANDALONE
	c->use_shm = sift_fc_shm_register_dir(dir, c->dir_hash);
#endif
	if (!c->use_shm)
	{
		if (!c->persistent)
			sync_directory(c, true);
	}
#ifndef SIFT_S49_STANDALONE
	else if (sift_fc_directory_ready(c->dir_hash, false))
	{
		if (!c->persistent)
			sift_fc_sweep_dead_tmp_files(c->dir);
	}
	else if (!recover_directory(c, err))
	{
		sift_tier_cache_close(c);
		return NULL;
	}
#endif
	return c;
}

SiftTierCache *
sift_tier_cache_open(const char *dir, uint64 budget_bytes, uint32 chunk_bytes, SiftTierErr *err)
{
	return sift_tier_cache_open_ext(dir, budget_bytes, chunk_bytes, false, err);
}

void
sift_tier_cache_close(SiftTierCache *c)
{
	if (c->cleanup != NULL)
		c->cleanup->cache = NULL;
	forget_index(c);
	pfree(c->buckets);
	pfree(c);
}

uint64
sift_tier_cache_generation(const SiftTierCache *c)
{
	uint64		gen = c->local_gen;

#ifndef SIFT_S49_STANDALONE
	if (c->use_shm)
		gen += sift_fc_shm_generation();
#endif
	return gen;
}

const SiftTierCacheStats *sift_tier_cache_stats(const SiftTierCache *c) { return &c->st; }
