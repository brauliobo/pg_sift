#include "core/host.h"

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "miscadmin.h"
#include "storage/fd.h"

#include "col/f2/tier/cache_int.h"
#include "core/hash.h"
#ifndef SIFT_S49_STANDALONE
#include "col/f2/tier/filecache.h"
#endif

#define COALESCE_GAP_CHUNKS 1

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
	sift_tier_cache_close_chunk_fd(oldest);
	sift_tier_cache_chunk_path(c, e, path, sizeof(path));
	if (!AcquireExternalFD())
		return NULL;
	fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
	{
		ReleaseExternalFD();
		return NULL;
	}
	if (fstat(fd, &st) != 0 || st.st_size != (off_t) (e->bytes + sizeof(t)))
		goto fail_close;
	/* the file is checked whole each time it is opened but the first after this backend wrote it: a file damaged in place since is not served */
	if (!e->fresh)
	{
		if (*scratch == NULL && (*scratch = MemoryContextAllocExtended(CurrentMemoryContext, c->chunk_bytes, MCXT_ALLOC_NO_OOM)) == NULL)
		{
			close(fd);
			ReleaseExternalFD();
			ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory")));
		}
		if (sift_tier_pread_all(fd, *scratch, e->bytes, 0) != (ssize_t) e->bytes ||
			sift_tier_pread_all(fd, &t, sizeof(t), e->bytes) != sizeof(t) || t.magic != CHUNK_MAGIC ||
			t.crc32c != sift_tier_crc32c_extend(0, *scratch, e->bytes))
			goto fail_close;
	}
	e->fresh = false;
	e->mtime = sift_stat_mtime(&st);
	*oldest = (ChunkFd) {e, fd, ++c->fd_clock};
	return oldest;

fail_close:
	close(fd);
	ReleaseExternalFD();
	return NULL;
}

static bool
serve_hit(SiftTierCache *c, Chunk *e, uint32 from, uint32 n, char *dst, char **scratch)
{
	ChunkFd    *volatile slot = NULL;
	time_t		now;
	volatile bool ok = false;
#ifndef SIFT_S49_STANDALONE
	if (c->use_shm && sift_fc_shm_pin(c->dir_hash, e->hash_hi, e->hash_lo, e->idx, NULL))
	{
		PG_TRY();
		{
			CHECK_FOR_INTERRUPTS();
			slot = chunk_fd(c, e, scratch);
			ok = slot != NULL && sift_tier_pread_all(slot->fd, dst, n, from) == n;
		}
		PG_FINALLY();
		{
			sift_tier_cache_fc_shm_unpin_unlink(c->dir_hash, e->hash_hi, e->hash_lo, e->idx);
		}
		PG_END_TRY();
	}
	else
#endif
	{
		slot = chunk_fd(c, e, scratch);
		ok = slot != NULL && sift_tier_pread_all(slot->fd, dst, n, from) == n;
	}
	if (!ok)
		return false;
	slot->used = ++c->fd_clock;
	sift_tier_cache_touch(c, e);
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
	int			fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600), saved;
	bool		ok;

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
	char		dir[sizeof(c->dir) + 4], path[600], tmp[700];
	Chunk	   *e;
	ChunkTrailer t = {sift_tier_crc32c_extend(0, payload, bytes), CHUNK_MAGIC};
	static uint32 serial;
	struct stat st_existing;
	bool		existed;
	bool		ok;

	sift_tier_cache_evict_for_quota(c, bytes + sizeof(ChunkTrailer), true);
	snprintf(dir, sizeof(dir), "%s/%02x", c->dir, sift_tier_cache_chunk_shard(&probe));
	if (mkdir(dir, 0700) != 0 && errno != EEXIST)
	{
		c->store_errors++;
		return;
	}
	sift_tier_cache_chunk_path(c, &probe, path, sizeof(path));
	existed = stat(path, &st_existing) == 0;
	snprintf(tmp, sizeof(tmp), "%s.tmp.%d.%u", path, (int) getpid(), serial++);
	ok = write_chunk_file(tmp, path, payload, bytes, &t);
	if (!ok && (errno == ENOSPC || errno == EDQUOT))
	{
		sift_tier_cache_evict_down_to(c, c->st.resident_bytes / 2);
		ok = write_chunk_file(tmp, path, payload, bytes, &t);
	}
	if (!ok)
	{
		c->store_errors++;
		return;
	}
	if (!existed && sift_tier_cache_find(c, hi, lo, idx) == NULL)
		sift_tier_cache_quota_add(c, (int64) (bytes + sizeof(ChunkTrailer)));
	e = sift_tier_cache_add(c, hi, lo, idx, bytes);
	e->fresh = true;
#ifndef SIFT_S49_STANDALONE
	if (c->use_shm)
	{
		SiftFcEvicted victims[16];
		int			nv = sift_fc_shm_insert(c->dir_hash, hi, lo, idx, bytes, c->budget, victims, lengthof(victims));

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
#endif
}

static uint32
chunk_bytes_of(const SiftTierCache *c, const SiftTierPartRef *ref, uint32 idx)
{
	return (uint32) Min((uint64) c->chunk_bytes, ref->byte_len - (uint64) idx * c->chunk_bytes);
}

static Chunk *
lookup(SiftTierCache *c, const SiftTierPartRef *ref, uint32 idx)
{
	uint64		hi = ref->obj_hash[0], lo = ref->obj_hash[1];
	Chunk	   *e = sift_tier_cache_find(c, hi, lo, idx);

	if (e != NULL)
		return e;
#ifndef SIFT_S49_STANDALONE
	if (c->use_shm)
	{
		uint32		sbytes = 0;

		if (sift_fc_shm_pin(c->dir_hash, hi, lo, idx, &sbytes))
		{
			Chunk	   *volatile pe = NULL;

			PG_TRY();
			{
				CHECK_FOR_INTERRUPTS();
				pe = sift_tier_cache_adopt_peer(c, hi, lo, idx, sbytes);
			}
			PG_FINALLY();
			{
				sift_tier_cache_fc_shm_unpin_unlink(c->dir_hash, hi, lo, idx);
			}
			PG_END_TRY();
			if (pe != NULL)
			{
				c->st.shared_hits++;
				return pe;
			}
			(void) sift_fc_shm_remove(c->dir_hash, hi, lo, idx);
			return NULL;
		}
	}
#endif
	return sift_tier_cache_adopt_peer(c, hi, lo, idx, chunk_bytes_of(c, ref, idx));
}

/* Copies the part of [off, off + len) that chunk idx holds into dst (which starts at off); chunk holds the bytes of chunk idx */
static void
copy_slice(const SiftTierCache *c, uint64 off, uint64 len, uint32 idx, char *dst, const char *chunk)
{
	uint64		start = (uint64) idx * c->chunk_bytes, lo = Max(off, start), hi = Min(off + len, start + c->chunk_bytes);

	if (hi > lo)
		memcpy(dst + (lo - off), chunk + (lo - start), hi - lo);
}

void
sift_tier_cache_forget(SiftTierCache *c, const SiftTierPartRef *ref, uint64 off, uint64 len)
{
	for (uint64 i = off / c->chunk_bytes; len > 0 && i <= (off + len - 1) / c->chunk_bytes; i++)
	{
		Chunk	   *e = sift_tier_cache_find(c, ref->obj_hash[0], ref->obj_hash[1], i);

		if (e != NULL)
			sift_tier_cache_drop(c, e);
	}
}

SiftTierStatus
sift_tier_cache_read(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	uint64		hi = ref->obj_hash[0], lo = ref->obj_hash[1];
	uint32		first, last;
	char	   *scratch = NULL, *out = dst, *run = NULL;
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
		uint64		run_from, run_bytes;

		CHECK_FOR_INTERRUPTS();
		e = lookup(c, ref, i);
		if (e != NULL)
		{
			uint64		start = (uint64) i * c->chunk_bytes, a = Max(off, start), z = Min(off + len, start + e->bytes);

			if (serve_hit(c, e, a - start, z - a, out + (a - off), &scratch))
			{
				i++;
				continue;
			}
			sift_tier_cache_drop(c, e);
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
		sift_tier_cache_fetched(c, run_bytes);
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
	int			where[SIFT_TIER_FETCH_BATCH], count = 0;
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
		sift_tier_cache_evict_for_quota(c, bytes + (uint64) count * sizeof(ChunkTrailer), true);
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
		sift_tier_cache_fetched(c, bytes);
	}
	return st;
}

static int
u32_idx_cmp(const void *a, const void *b)
{
	uint32		x = *(const uint32 *) a, y = *(const uint32 *) b;

	return x < y ? -1 : x > y;
}

typedef struct CoalescedRun
{
	uint32		first_chunk, last_chunk;
	uint64		off, bytes;
	char	   *buf;
} CoalescedRun;

SiftTierStatus
sift_tier_cache_read_batch(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref,
						   const SiftTierReadReq *reqs, int nreqs, SiftTierErr *err)
{
	uint64		hi = ref->obj_hash[0], lo = ref->obj_hash[1];
	uint32	   *miss = NULL;
	int			nmiss = 0, miss_cap = 0;
	char	   *scratch = NULL;
	SiftTierStatus st = SIFT_TIER_OK;

	if (nreqs <= 0)
		return SIFT_TIER_OK;
	if (nreqs == 1)
		return sift_tier_cache_read(c, be, key, ref, reqs[0].off, reqs[0].len, reqs[0].dst, err);

	/* 1. Validate ranges & identify all unique missing chunks across the batch */
	for (int r = 0; r < nreqs; r++)
	{
		uint32		first, last;

		if (reqs[r].len == 0)
			continue;
		if (reqs[r].off + reqs[r].len > ref->byte_len || reqs[r].off + reqs[r].len < reqs[r].off)
		{
			if (miss)
				pfree(miss);
			return sift_tier_fail(err, SIFT_TIER_E_ARG, "the range [%llu, +%llu) is outside the object of %llu bytes",
								  (unsigned long long) reqs[r].off, (unsigned long long) reqs[r].len, (unsigned long long) ref->byte_len);
		}
		first = (uint32) (reqs[r].off / c->chunk_bytes);
		last = (uint32) ((reqs[r].off + reqs[r].len - 1) / c->chunk_bytes);
		for (uint32 ci = first; ci <= last; ci++)
		{
			if (lookup(c, ref, ci) != NULL)
				continue;
			if (nmiss == miss_cap)
			{
				miss_cap = miss_cap ? miss_cap * 2 : 32;
				miss = miss ? repalloc(miss, (Size) miss_cap * sizeof(uint32)) : palloc((Size) miss_cap * sizeof(uint32));
			}
			miss[nmiss++] = ci;
		}
	}

	/* 2. Coalesce adjacent/nearby missing chunks and dispatch async batched GETs */
	if (nmiss > 0)
	{
		int			uniq = 0, nruns = 0;
		CoalescedRun *runs;

		qsort(miss, nmiss, sizeof(uint32), u32_idx_cmp);
		for (int i = 0; i < nmiss; i++)
			if (i == 0 || miss[i] != miss[i - 1])
				miss[uniq++] = miss[i];

		runs = palloc((Size) uniq * sizeof(CoalescedRun));
		for (int i = 0; i < uniq;)
		{
			uint32		first = miss[i], last = miss[i];

			i++;
			while (i < uniq && miss[i] <= last + 1 + COALESCE_GAP_CHUNKS &&
				   (uint64) (miss[i] - first + 1) * c->chunk_bytes <= SIFT_TIER_MAX_RUN_BYTES)
				last = miss[i++];
			runs[nruns++] = (CoalescedRun) {first, last, (uint64) first * c->chunk_bytes,
											(uint64) (last - first) * c->chunk_bytes + chunk_bytes_of(c, ref, last), NULL};
		}

		for (int at = 0; at < nruns && st == SIFT_TIER_OK; at += SIFT_TIER_FETCH_BATCH)
		{
			int			cnt = Min(SIFT_TIER_FETCH_BATCH, nruns - at);
			SiftTierRangeGet gets[SIFT_TIER_FETCH_BATCH];
			uint64		batch_bytes = 0;

			CHECK_FOR_INTERRUPTS();
			for (int j = 0; j < cnt; j++)
			{
				runs[at + j].buf = palloc(runs[at + j].bytes);
				gets[j] = (SiftTierRangeGet) {.key = key, .off = runs[at + j].off, .len = runs[at + j].bytes, .dst = runs[at + j].buf};
				batch_bytes += runs[at + j].bytes;
			}
			if (cnt > 1 && be->ops->get_batch != NULL)
			{
				st = be->ops->get_batch(be, gets, cnt, err);
				if (st == SIFT_TIER_OK)
					c->st.coalesced_batches++;
			}
			else
				for (int j = 0; j < cnt && st == SIFT_TIER_OK; j++)
					st = be->ops->get(be, gets[j].key, gets[j].off, gets[j].len, gets[j].dst, err);
			if (st == SIFT_TIER_OK)
			{
				c->st.fetches += (uint64) cnt;
				c->st.fetched_bytes += batch_bytes;
				for (int j = 0; j < cnt; j++)
				{
					const CoalescedRun *rn = &runs[at + j];

					for (uint32 ci = rn->first_chunk; ci <= rn->last_chunk; ci++)
					{
						c->st.misses++;
						if (sift_tier_cache_find(c, hi, lo, ci) == NULL)
							store_chunk(c, hi, lo, ci, rn->buf + (uint64) (ci - rn->first_chunk) * c->chunk_bytes, chunk_bytes_of(c, ref, ci));
					}
				}
				sift_tier_cache_fetched(c, batch_bytes);
			}
			for (int j = 0; j < cnt; j++)
				pfree(runs[at + j].buf);
		}
		pfree(runs);
		pfree(miss);
	}

	/* 3. Serve every range request from the now-warm FileCache (falling back to single read on eviction) */
	for (int r = 0; r < nreqs && st == SIFT_TIER_OK; r++)
	{
		uint64		off = reqs[r].off, len = reqs[r].len;
		char	   *out = reqs[r].dst;
		uint32		first, last;

		if (len == 0)
			continue;
		first = (uint32) (off / c->chunk_bytes);
		last = (uint32) ((off + len - 1) / c->chunk_bytes);
		for (uint32 ci = first; ci <= last && st == SIFT_TIER_OK; ci++)
		{
			Chunk	   *e = lookup(c, ref, ci);
			uint64		start = (uint64) ci * c->chunk_bytes, a = Max(off, start), z = Min(off + len, start + chunk_bytes_of(c, ref, ci));

			if (e != NULL && serve_hit(c, e, (uint32) (a - start), (uint32) (z - a), out + (a - off), &scratch))
				continue;
			if (e != NULL)
				sift_tier_cache_drop(c, e);
			st = sift_tier_cache_read(c, be, key, ref, a, z - a, out + (a - off), err);
		}
	}
	if (scratch != NULL)
		pfree(scratch);
	return st;
}
