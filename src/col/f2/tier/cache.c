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

#include "col/f2/tier/int.h"
#include "core/hash.h"
#ifndef SIFT_S49_STANDALONE
#include "core/shm/dsmreg.h"
#include "storage/spin.h"
#endif

#define CHUNK_MAGIC		0x4B434653U		/* "SFCK" */
#define MIN_BUCKETS		64
#define MAX_FIRST_BUCKETS	(UINT32_C(1) << 20)
#define MAX_BUCKETS		(UINT32_C(1) << 26)
#define CACHE_FDS 8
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

typedef struct Chunk
{
	uint64		hash_hi;
	uint64		hash_lo;
	uint32		idx;
	uint32		bytes;			/* payload bytes: the file is bytes + 8 */
	struct Chunk *prev;			/* towards the most recently used */
	struct Chunk *next;			/* towards the least recently used */
	struct Chunk *hnext;
	struct timespec mtime;
	bool		fresh;			/* written by this backend and not opened since: its bytes are the ones it checksummed */
} Chunk;

typedef struct ChunkTrailer
{
	uint32		crc32c;
	uint32		magic;
} ChunkTrailer;

typedef struct ChunkFd
{
	Chunk	   *chunk;
	int			fd;
	uint64		used;
} ChunkFd;

typedef struct TierCacheCleanup
{
	MemoryContextCallback cb;
	SiftTierCache *cache;
} TierCacheCleanup;

struct SiftTierCache
{
	MemoryContext cx;			/* where the cache was opened: the index of chunks lives there, whatever statement reads */
	TierCacheCleanup *cleanup;
	char		dir[480];
	uint64		dir_hash;
	uint64		budget;
	uint32		chunk_bytes;
	Chunk	   *mru;
	Chunk	   *lru;
	Chunk	  **buckets;		/* a power of two of chains, doubled when a chain would average more than three quarters of a chunk */
	uint32		nbuckets;
	SiftTierCacheStats st;
	uint64		store_errors;
	uint64		unsynced_bytes;
	uint64		fd_clock;
	ChunkFd		fds[CACHE_FDS];
	uint8		shard;
};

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

static void
quota_add(const SiftTierCache *c, int64 delta)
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

static uint32
bucket_of(const SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx)
{
	return hash_of(hi, lo, idx) & (c->nbuckets - 1);
}

static Chunk *
find(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx)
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

static uint8
chunk_shard(const Chunk *e)
{
	return hash_of(e->hash_hi, e->hash_lo, e->idx) >> 24;
}

static void
chunk_path(const SiftTierCache *c, const Chunk *e, char *out, size_t cap)
{
	snprintf(out, cap, "%s/%02x/%016llx%016llx-%08x.chk", c->dir, chunk_shard(e), (unsigned long long) e->hash_hi, (unsigned long long) e->hash_lo, e->idx);
}

static void
close_chunk_fd(ChunkFd *slot)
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
			close_chunk_fd(&c->fds[i]);
}

/* Takes e out of the index and the directory */
static void
drop(SiftTierCache *c, Chunk *e)
{
	char		path[600];
	Chunk	  **pp = &c->buckets[bucket_of(c, e->hash_hi, e->hash_lo, e->idx)];

	while (*pp != e)
		pp = &(*pp)->hnext;
	*pp = e->hnext;
	lru_unlink(c, e);
	close_chunk(c, e);
	chunk_path(c, e, path, sizeof(path));
	if (unlink(path) == 0)
		quota_add(c, -(int64) (e->bytes + sizeof(ChunkTrailer)));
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

static Chunk *
add(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx, uint32 bytes)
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
	c->st.resident_bytes += bytes + sizeof(ChunkTrailer);
	c->st.resident_chunks++;
	return e;
}

/* A chunk of the directory that this backend has not seen: a peer wrote it, and its file is there with the size that chunk of the object has */
static Chunk *
adopt_peer(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx, uint32 bytes)
{
	Chunk		probe = {.hash_hi = hi, .hash_lo = lo, .idx = idx, .bytes = bytes};
	char		path[600];
	struct stat st;

	chunk_path(c, &probe, path, sizeof(path));
	return stat(path, &st) == 0 && st.st_size == (off_t) (bytes + sizeof(ChunkTrailer)) ? add(c, hi, lo, idx, bytes) : NULL;
}

static void
evict_down_to(SiftTierCache *c, uint64 bytes)
{
	while (c->st.resident_bytes > bytes && c->lru != NULL)
	{
		CHECK_FOR_INTERRUPTS();
		drop(c, c->lru);
		c->st.evictions++;
	}
}

static void sync_directory(SiftTierCache *c, bool initial);

static void
evict_for_quota(SiftTierCache *c, uint64 extra_bytes, bool allow_sync)
{
	uint64		total = quota_total(c);
	uint64		peer;
	uint64		local_cap;

	if (total + extra_bytes <= c->budget)
		return;
	peer = total > c->st.resident_bytes ? total - c->st.resident_bytes : 0;
	local_cap = c->budget > peer + extra_bytes ? c->budget - peer - extra_bytes : 0;
	evict_down_to(c, local_cap);
	if (allow_sync && quota_total(c) + extra_bytes > c->budget)
	{
		sync_directory(c, true);
		evict_down_to(c, c->budget > extra_bytes ? c->budget - extra_bytes : 0);
	}
}

static void
evict_to_budget(SiftTierCache *c)
{
	evict_for_quota(c, 0, false);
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
	uint64		hi;
	uint64		lo;
	uint32		idx;
	uint32		bytes;
	int64		mtime_ns;
} Found;

static int
found_cmp(const void *a, const void *b)
{
	int64		x = ((const Found *) a)->mtime_ns,
				y = ((const Found *) b)->mtime_ns;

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
		unsigned long long hi,
					lo;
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

			if (find(c, hi, lo, idx) != NULL)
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
	int			nf = 0,
				cap = 0;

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
		Chunk	   *e = add(c, entry->hi, entry->lo, entry->idx, entry->bytes);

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

static void
fetched(SiftTierCache *c, uint64 bytes)
{
	c->unsynced_bytes += bytes;
	evict_for_quota(c, 0, true);
	if (c->unsynced_bytes >= Max((uint64) c->chunk_bytes, c->budget / 4))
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
		close_chunk_fd(&c->fds[i]);
}

SiftTierCache *
sift_tier_cache_open(const char *dir, uint64 budget_bytes, uint32 chunk_bytes, SiftTierErr *err)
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
	sync_directory(c, true);
	return c;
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

const SiftTierCacheStats *
sift_tier_cache_stats(const SiftTierCache *c)
{
	return &c->st;
}

static ChunkFd *
chunk_fd(SiftTierCache *c, Chunk *e, char **scratch)
{
	ChunkFd    *oldest = &c->fds[0];
	char		path[600];
	struct stat st;
	ChunkTrailer t;
	int			fd;

	for (int i = 0; i < CACHE_FDS; i++)
	{
		ChunkFd    *slot = &c->fds[i];

		if (slot->chunk == e)
			return slot;
		if (slot->used < oldest->used)
			oldest = slot;
	}
	close_chunk_fd(oldest);
	chunk_path(c, e, path, sizeof(path));
	if (!AcquireExternalFD())
		return NULL;
	fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
	{
		ReleaseExternalFD();
		return NULL;
	}
	if (fstat(fd, &st) != 0 || st.st_size != (off_t) (e->bytes + sizeof(t)))
	{
		close(fd);
		ReleaseExternalFD();
		return NULL;
	}
	/* the file is checked whole each time it is opened but the first after this backend wrote it: a file damaged in place since is not served */
	if (!e->fresh)
	{
		if (*scratch == NULL)
		{
			*scratch = MemoryContextAllocExtended(CurrentMemoryContext, c->chunk_bytes, MCXT_ALLOC_NO_OOM);
			if (*scratch == NULL)
			{
				close(fd);
				ReleaseExternalFD();
				ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory")));
			}
		}
		if (sift_tier_pread_all(fd, *scratch, e->bytes, 0) != (ssize_t) e->bytes ||
			sift_tier_pread_all(fd, &t, sizeof(t), e->bytes) != sizeof(t) || t.magic != CHUNK_MAGIC ||
			t.crc32c != sift_tier_crc32c_extend(0, *scratch, e->bytes))
		{
			close(fd);
			ReleaseExternalFD();
			return NULL;
		}
	}
	e->fresh = false;
	e->mtime = sift_stat_mtime(&st);
	*oldest = (ChunkFd) {e, fd, ++c->fd_clock};
	return oldest;
}

static bool
serve_hit(SiftTierCache *c, Chunk *e, uint32 from, uint32 n, char *dst, char **scratch)
{
	ChunkFd    *slot = chunk_fd(c, e, scratch);
	time_t		now;

	if (slot == NULL || sift_tier_pread_all(slot->fd, dst, n, from) != n)
		return false;
	slot->used = ++c->fd_clock;
	lru_unlink(c, e);
	lru_push_front(c, e);
	now = time(NULL);
	if (now - e->mtime.tv_sec > 60 && futimens(slot->fd, NULL) == 0)
		e->mtime.tv_sec = now;
	c->st.hits++;
	return true;
}

/* The chunk written to tmp and renamed to path; false with errno set when the file system refused */
static bool
write_chunk_file(const char *tmp, const char *path, const char *payload, uint32 bytes, const ChunkTrailer *t)
{
	int			fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
	bool		ok;
	int			saved;

	if (fd < 0)
		return false;
	ok = sift_tier_write_all(fd, payload, bytes) && sift_tier_write_all(fd, (const char *) t, sizeof(*t));
	saved = errno;
	close(fd);
	if (ok && rename(tmp, path) != 0)
	{
		saved = errno;
		ok = false;
	}
	if (!ok)
		unlink(tmp);
	errno = saved;
	return ok;
}

static void
store_chunk(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx, const char *payload, uint32 bytes)
{
	Chunk		probe = {.hash_hi = hi, .hash_lo = lo, .idx = idx, .bytes = bytes};
	char		dir[sizeof(c->dir) + 4],
				path[600],
				tmp[700];
	ChunkTrailer t = {sift_tier_crc32c_extend(0, payload, bytes), CHUNK_MAGIC};
	static uint32 serial;
	struct stat st_existing;
	bool		existed;
	bool		ok;

	evict_for_quota(c, bytes + sizeof(ChunkTrailer), true);
	snprintf(dir, sizeof(dir), "%s/%02x", c->dir, chunk_shard(&probe));
	if (mkdir(dir, 0700) != 0 && errno != EEXIST)
	{
		c->store_errors++;
		return;
	}
	chunk_path(c, &probe, path, sizeof(path));
	existed = stat(path, &st_existing) == 0;
	snprintf(tmp, sizeof(tmp), "%s.tmp.%d.%u", path, (int) getpid(), serial++);
	ok = write_chunk_file(tmp, path, payload, bytes, &t);
	if (!ok && (errno == ENOSPC || errno == EDQUOT))
	{
		evict_down_to(c, c->st.resident_bytes / 2);
		ok = write_chunk_file(tmp, path, payload, bytes, &t);
	}
	if (!ok)
	{
		c->store_errors++;
		return;
	}
	if (!existed && find(c, hi, lo, idx) == NULL)
		quota_add(c, (int64) (bytes + sizeof(ChunkTrailer)));
	add(c, hi, lo, idx, bytes)->fresh = true;
}

static uint32
chunk_bytes_of(const SiftTierCache *c, const SiftTierPartRef *ref, uint32 idx)
{
	return (uint32) Min((uint64) c->chunk_bytes, ref->byte_len - (uint64) idx * c->chunk_bytes);
}

static Chunk *
lookup(SiftTierCache *c, const SiftTierPartRef *ref, uint32 idx)
{
	Chunk	   *e = find(c, ref->obj_hash[0], ref->obj_hash[1], idx);

	return e != NULL ? e : adopt_peer(c, ref->obj_hash[0], ref->obj_hash[1], idx, chunk_bytes_of(c, ref, idx));
}

/* Copies the part of [off, off + len) that chunk idx holds into dst (which starts at off); chunk holds the bytes of chunk idx */
static void
copy_slice(const SiftTierCache *c, uint64 off, uint64 len, uint32 idx, char *dst, const char *chunk)
{
	uint64		start = (uint64) idx * c->chunk_bytes,
				lo = Max(off, start),
				hi = Min(off + len, start + c->chunk_bytes);

	if (hi > lo)
		memcpy(dst + (lo - off), chunk + (lo - start), hi - lo);
}

void
sift_tier_cache_forget(SiftTierCache *c, const SiftTierPartRef *ref, uint64 off, uint64 len)
{
	for (uint64 i = off / c->chunk_bytes; len > 0 && i <= (off + len - 1) / c->chunk_bytes; i++)
	{
		Chunk	   *e = find(c, ref->obj_hash[0], ref->obj_hash[1], i);

		if (e != NULL)
			drop(c, e);
	}
}

SiftTierStatus
sift_tier_cache_read(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	uint64		hi = ref->obj_hash[0],
				lo = ref->obj_hash[1];
	uint32		first,
				last;
	char	   *scratch = NULL,
			   *out = dst;
	char	   *run = NULL;
	SiftTierStatus st = SIFT_TIER_OK;

	if (len == 0)
		return SIFT_TIER_OK;
	if (off + len > ref->byte_len || off + len < off)
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "the range [%llu, +%llu) is outside the object of %llu bytes", (unsigned long long) off, (unsigned long long) len, (unsigned long long) ref->byte_len);
	first = off / c->chunk_bytes;
	last = (off + len - 1) / c->chunk_bytes;
	for (uint32 i = first; i <= last && st == SIFT_TIER_OK;)
	{
		Chunk	   *e;
		uint32		end;
		uint64		run_from,
					run_bytes;

		CHECK_FOR_INTERRUPTS();
		e = lookup(c, ref, i);
		if (e != NULL)
		{
			uint64		start = (uint64) i * c->chunk_bytes,
						a = Max(off, start),
						z = Min(off + len, start + e->bytes);

			if (serve_hit(c, e, a - start, z - a, out + (a - off), &scratch))
			{
				i++;
				continue;
			}
			drop(c, e);
		}
		end = i;
		while (end < last && lookup(c, ref, end + 1) == NULL && (uint64) (end + 1 - i + 1) * c->chunk_bytes <= SIFT_TIER_MAX_RUN_BYTES)
			end++;
		run_from = (uint64) i * c->chunk_bytes;
		run_bytes = (uint64) (end - i) * c->chunk_bytes + chunk_bytes_of(c, ref, end);
		run = run ? repalloc(run, run_bytes) : palloc(run_bytes);
		st = be->ops->get(be, key, run_from, run_bytes, run, err);
		if (st != SIFT_TIER_OK)
			break;
		c->st.fetches++;
		c->st.fetched_bytes += run_bytes;
		for (uint32 j = i; j <= end; j++)
		{
			const char *piece = run + (uint64) (j - i) * c->chunk_bytes;

			c->st.misses++;
			copy_slice(c, off, len, j, out, piece);
			store_chunk(c, hi, lo, j, piece, chunk_bytes_of(c, ref, j));
		}
		fetched(c, run_bytes);
		i = end + 1;
	}
	if (scratch != NULL)
		pfree(scratch);
	if (run)
		pfree(run);
	return st;
}

SiftTierStatus
sift_tier_cache_prime(SiftTierCache *c, SiftTierBackend *be, const char *const *keys, const SiftTierPartRef *refs, int n, SiftTierErr *err)
{
	SiftTierRangeGet gets[SIFT_TIER_FETCH_BATCH];
	int			where[SIFT_TIER_FETCH_BATCH];
	int			count = 0;
	uint64		bytes = 0;
	SiftTierStatus st = SIFT_TIER_OK;

	Assert(n <= lengthof(gets));
	if (be->ops->get_batch == NULL)
		return st;
	for (int i = 0; i < n; i++)
		if (lookup(c, &refs[i], 0) == NULL)
		{
			uint32		len = chunk_bytes_of(c, &refs[i], 0);

			Assert(count < lengthof(gets));
			where[count] = i;
			gets[count++] = (SiftTierRangeGet) {keys[i], 0, len, palloc(len)};
			bytes += len;
		}
	if (bytes + count * sizeof(ChunkTrailer) > c->budget)
	{
		for (int i = 0; i < count; i++)
			pfree(gets[i].dst);
		return SIFT_TIER_OK;
	}
	if (count > 0)
		evict_for_quota(c, bytes + (uint64) count * sizeof(ChunkTrailer), true);
	if (count > 0)
		st = count == 1 ? be->ops->get(be, gets[0].key, 0, gets[0].len, gets[0].dst, err) : be->ops->get_batch(be, gets, count, err);
	for (int i = 0; i < count; i++)
	{
		const SiftTierPartRef *ref = &refs[where[i]];

		if (st == SIFT_TIER_OK)
			store_chunk(c, ref->obj_hash[0], ref->obj_hash[1], 0, gets[i].dst, gets[i].len);
		pfree(gets[i].dst);
	}
	if (st == SIFT_TIER_OK && count > 0)
	{
		c->st.misses += count;
		c->st.fetches += count;
		c->st.fetched_bytes += bytes;
		fetched(c, bytes);
	}
	return st;
}
