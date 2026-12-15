#include "core/host.h"

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "miscadmin.h"
#include "storage/fd.h"

#include "core/bounds.h"
#include "col/f2/tier/cache_int.h"
#include "core/hash.h"
#ifndef SIFT_S49_STANDALONE
#include "col/f2/tier/filecache.h"
#include "col/f2/tier/nvmeseg.h"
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
	if (c->persistent && e->seg_id > 0)
	{
		SiftFcLoc	loc = {.bytes = e->bytes,.seg_id = e->seg_id,.seg_off = e->seg_off,.payload_crc = e->payload_crc};

		if (c->use_shm && sift_fc_shm_pin_loc(c->dir_hash, e->hash_hi, e->hash_lo, e->idx, &loc))
		{
			PG_TRY();
			{
				CHECK_FOR_INTERRUPTS();
				ok = sift_nvme_read_chunk(c, &loc, from, n, dst, scratch);
			}
			PG_FINALLY();
			{
				sift_tier_cache_fc_shm_unpin_unlink(c->dir_hash, e->hash_hi, e->hash_lo, e->idx);
			}
			PG_END_TRY();
		}
		else
			ok = sift_nvme_read_chunk(c, &loc, from, n, dst, scratch);
		if (!ok)
			return false;
		sift_tier_cache_touch(c, e);
		c->st.hits++;
		return true;
	}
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

static Chunk *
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

#ifndef SIFT_S49_STANDALONE
	if (c->persistent)
	{
		SiftFcLoc	loc = {0};

		if (!sift_nvme_store_chunk(c, hi, lo, idx, payload, bytes, &loc))
		{
			c->store_errors++;
			return NULL;
		}
		e = sift_tier_cache_find(c, hi, lo, idx);
		if (e == NULL)
			e = sift_tier_cache_add(c, hi, lo, idx, bytes);
		e->seg_id = loc.seg_id;
		e->seg_off = loc.seg_off;
		e->payload_crc = loc.payload_crc;
		e->fresh = true;
		if (c->use_shm)
			sift_tier_cache_publish(c, e);
		return e;
	}
#endif
	sift_tier_cache_evict_for_quota(c, bytes + sizeof(ChunkTrailer), true);
	snprintf(dir, sizeof(dir), "%s/%02x", c->dir, sift_tier_cache_chunk_shard(&probe));
	if (mkdir(dir, 0700) != 0 && errno != EEXIST)
	{
		c->store_errors++;
		return NULL;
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
		return NULL;
	}
	if (!existed && sift_tier_cache_find(c, hi, lo, idx) == NULL)
		sift_tier_cache_quota_add(c, (int64) (bytes + sizeof(ChunkTrailer)));
	e = sift_tier_cache_add(c, hi, lo, idx, bytes);
	e->fresh = true;
#ifndef SIFT_S49_STANDALONE
	if (c->use_shm)
		sift_tier_cache_publish(c, e);
#endif
	return e;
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
		SiftFcLoc	loc = {0};

		if (sift_fc_shm_pin_loc(c->dir_hash, hi, lo, idx, &loc))
		{
			Chunk	   *volatile pe = NULL;

			PG_TRY();
			{
				CHECK_FOR_INTERRUPTS();
				if (c->persistent && loc.seg_id > 0)
				{
					pe = sift_tier_cache_add(c, hi, lo, idx, loc.bytes);
					pe->seg_id = loc.seg_id;
					pe->seg_off = loc.seg_off;
					pe->payload_crc = loc.payload_crc;
				}
				else if (!c->persistent)
					pe = sift_tier_cache_adopt_peer(c, hi, lo, idx, loc.bytes);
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
	if (c->persistent)
		return NULL;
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

static void
stage_push(SiftTierReadStage *stage, uint32 idx, const char *piece, uint32 bytes)
{
	char	   *copy;

	for (int i = 0; i < stage->nchunks; i++)
		if (stage->chunks[i].idx == idx)
			return;
	if (stage->nchunks == stage->cap)
	{
		int			max_cap = (int) (MaxAllocSize / sizeof(SiftTierStagedChunk));
		int			next_cap = stage->cap == 0 ? 8 : Min(stage->cap * 2, max_cap);

		stage->chunks = stage->chunks ? repalloc(stage->chunks, (Size) next_cap * sizeof(SiftTierStagedChunk)) :
			palloc((Size) next_cap * sizeof(SiftTierStagedChunk));
		stage->cap = next_cap;
	}
	copy = palloc(bytes);
	memcpy(copy, piece, bytes);
	stage->chunks[stage->nchunks++] = (SiftTierStagedChunk) {.idx = idx, .bytes = bytes, .data = copy};
	stage->had_miss = true;
}

static void
stage_free(SiftTierReadStage *stage)
{
	for (int i = 0; i < stage->nchunks; i++)
		pfree(stage->chunks[i].data);
	if (stage->chunks != NULL)
		pfree(stage->chunks);
	memset(stage, 0, sizeof(*stage));
}

void
sift_tier_cache_stage_commit(SiftTierCache *c, const SiftTierPartRef *ref, SiftTierReadStage *stage)
{
	uint64		hi = ref->obj_hash[0],
				lo = ref->obj_hash[1];
	uint64		committed = 0;

	for (int i = 0; i < stage->nchunks; i++)
	{
		const SiftTierStagedChunk *sc = &stage->chunks[i];

		if (sift_tier_cache_find(c, hi, lo, sc->idx) == NULL)
		{
			store_chunk(c, hi, lo, sc->idx, sc->data, sc->bytes);
			committed += sc->bytes;
		}
	}
	if (committed > 0)
		sift_tier_cache_fetched(c, committed);
	stage_free(stage);
}

void
sift_tier_cache_stage_abort(SiftTierCache *c, const SiftTierPartRef *ref, SiftTierReadStage *stage, uint64 off, uint64 len)
{
	stage_free(stage);
	if (len > 0)
		sift_tier_cache_forget(c, ref, off, len);
}

uint64
sift_tier_cache_slot_gen(SiftTierCache *c, const SiftTierPartRef *ref, uint64 off, uint64 len)
{
	uint64		hi = ref->obj_hash[0],
				lo = ref->obj_hash[1];
	uint64		fp = UINT64CONST(0x9E3779B97F4A7C15);

	if (len == 0 || off + len > ref->byte_len || off + len < off)
		return 0;
	{
		uint64		first = off / c->chunk_bytes;
		uint64		count = (off + len - 1) / c->chunk_bytes - first + 1;

		for (uint64 k = 0; k < count; k++)
		{
			uint64		i = first + k;
			Chunk	   *e = sift_tier_cache_find(c, hi, lo, (uint32) i);

			if (e == NULL)
				return 0;
			fp = sift_fmix64(fp ^ (e->gen + (i << 32)));
		}
	}
	return fp != 0 ? fp : 1;
}

bool
sift_tier_cache_has_range(SiftTierCache *c, const SiftTierPartRef *ref, uint64 off, uint64 len)
{
	if (len == 0)
		return true;
	{
		uint64		first = off / c->chunk_bytes;
		uint64		count = (off + len - 1) / c->chunk_bytes - first + 1;

		for (uint64 k = 0; k < count; k++)
			if (lookup(c, ref, (uint32) (first + k)) == NULL)
				return false;
	}
	return true;
}

static SiftTierStatus
cache_read_impl(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref,
				uint64 off, uint64 len, void *dst, SiftTierReadStage *stage, SiftTierErr *err)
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
			uint32		cb = chunk_bytes_of(c, ref, j);

			c->st.misses++;
			copy_slice(c, off, len, j, out, piece);
			if (stage != NULL)
				stage_push(stage, j, piece, cb);
			else
				store_chunk(c, hi, lo, j, piece, cb);
		}
		if (stage == NULL)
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
sift_tier_cache_read(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	return cache_read_impl(c, be, key, ref, off, len, dst, NULL, err);
}

SiftTierStatus
sift_tier_cache_read_staged(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref,
							uint64 off, uint64 len, void *dst, SiftTierReadStage *stage, SiftTierErr *err)
{
	return cache_read_impl(c, be, key, ref, off, len, dst, stage, err);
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
	{
		bool		is_v2 = (refs[i].flags & SIFT_TIER_OBJ_V2) != 0;
		uint32		first = is_v2 ? (uint32) (refs[i].v2.root_off / c->chunk_bytes) : 0;
		uint32		last = is_v2 ? (uint32) ((refs[i].v2.root_off + refs[i].v2.root_len - 1) / c->chunk_bytes) : 0;

		if (first == last && lookup(c, &refs[i], first) == NULL)
		{
			uint32		len = chunk_bytes_of(c, &refs[i], first);

			Assert(count < lengthof(gets));
			where[count] = i;
			gets[count++] = (SiftTierRangeGet) {keys[i], (uint64) first * c->chunk_bytes, len, NULL};
			bytes += len;
		}
	}
	if (!count || bytes > SIFT_TIER_MAX_RUN_BYTES || bytes + count * sizeof(ChunkTrailer) > c->budget)
		return SIFT_TIER_OK;
	sift_tier_cache_evict_for_quota(c, bytes + (uint64) count * sizeof(ChunkTrailer), true);
	for (int i = 0; i < count; i++)
		gets[i].dst = palloc(gets[i].len);
	st = count == 1 ? be->ops->get(be, gets[0].key, gets[0].off, gets[0].len, gets[0].dst, err) : be->ops->get_batch(be, gets, count, err);
	for (int i = 0; i < count; i++)
	{
		const SiftTierPartRef *ref = &refs[where[i]];
		bool		ok = (st == SIFT_TIER_OK);

		if (ok && (ref->flags & SIFT_TIER_OBJ_V2) != 0)
		{
			uint64		rel_off = ref->v2.root_off - gets[i].off;

			if (rel_off + ref->v2.root_len <= gets[i].len)
				ok = (sift_tier_crc32c_extend(0, (const char *) gets[i].dst + rel_off, ref->v2.root_len) == ref->v2.root_crc32c);
		}
		if (ok)
			store_chunk(c, ref->obj_hash[0], ref->obj_hash[1], (uint32) (gets[i].off / c->chunk_bytes), gets[i].dst, gets[i].len);
		pfree(gets[i].dst);
	}
	if (st == SIFT_TIER_OK)
	{
		c->st.misses += count;
		c->st.fetches += count;
		c->st.fetched_bytes += bytes;
		sift_tier_cache_fetched(c, bytes);
	}
	return st;
}

static uint64
next_chunk(const SiftTierReadReq *reqs, int n, uint32 chunk, uint64 at)
{
	uint64		next = UINT64_MAX;

	sift_phase_visit(sift_resource_id(col_tier_read, next_chunk_visits, count));
	for (int i = 0; i < n; i++)
		if (reqs[i].len && (reqs[i].off + reqs[i].len - 1) / chunk >= at)
			next = Min(next, Max(at, reqs[i].off / chunk));
	return next;
}

static void
scatter_chunk(const SiftTierCache *c, const SiftTierReadReq *reqs, int n, uint32 idx, const char *piece)
{
	sift_phase_visit(sift_resource_id(col_tier_read, scatter_chunk_visits, count));
	for (int i = 0; i < n; i++)
		copy_slice(c, reqs[i].off, reqs[i].len, idx, reqs[i].dst, piece);
}

static SiftTierStatus
cache_read_batch_impl(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref,
					  const SiftTierReadReq *reqs, int nreqs, SiftTierReadStage *stage, SiftTierErr *err)
{
	uint64		hi = ref->obj_hash[0], lo = ref->obj_hash[1];
	uint64		at;
	char	   *scratch = NULL, *hit = NULL;
	SiftTierStatus st = SIFT_TIER_OK;

	sift_phase_visit(sift_resource_id(col_tier_read, cache_read_batch_visits, count));
	for (int i = 0; i < nreqs; i++)
		if (reqs[i].len && (reqs[i].off > ref->byte_len || reqs[i].len > ref->byte_len - reqs[i].off))
			return sift_tier_fail(err, SIFT_TIER_E_ARG, "a read is outside object %s", key);
	at = next_chunk(reqs, nreqs, c->chunk_bytes, 0);
	while (at != UINT64_MAX && st == SIFT_TIER_OK)
	{
		SiftTierRangeGet gets[SIFT_TIER_FETCH_BATCH];
		uint64		bytes = 0;
		int			n = 0;

		while (at != UINT64_MAX)
		{
			Chunk	   *e = lookup(c, ref, at);
			uint64		off = at * c->chunk_bytes;
			uint32		len = chunk_bytes_of(c, ref, at);
			SiftTierRangeGet *prev = n ? &gets[n - 1] : NULL;
			uint64		gap = prev ? off - prev->off - prev->len : 0;
			bool		join = prev && gap <= COALESCE_GAP_CHUNKS * c->chunk_bytes;

			CHECK_FOR_INTERRUPTS();
			if (e != NULL)
			{
				if (hit == NULL)
					hit = palloc(c->chunk_bytes);
				if (serve_hit(c, e, 0, len, hit, &scratch))
				{
					scatter_chunk(c, reqs, nreqs, at, hit);
					at = next_chunk(reqs, nreqs, c->chunk_bytes, at + 1);
					continue;
				}
				sift_tier_cache_drop(c, e);
			}
			if ((!join && n == lengthof(gets)) || bytes + len + (join ? gap : 0) > SIFT_TIER_MAX_RUN_BYTES)
				break;
			if (join)
				prev->len += gap + len;
			else
				gets[n++] = (SiftTierRangeGet) {key, off, len, NULL};
			bytes += len + (join ? gap : 0);
			at = next_chunk(reqs, nreqs, c->chunk_bytes, at + 1);
		}
		if (!n)
			break;
		for (int i = 0; i < n; i++)
			gets[i].dst = palloc(gets[i].len);
		if (n > 1 && be->ops->get_batch)
		{
			st = be->ops->get_batch(be, gets, n, err);
			if (st == SIFT_TIER_OK)
				c->st.coalesced_batches++;
		}
		else
			for (int i = 0; i < n && st == SIFT_TIER_OK; i++)
				st = be->ops->get(be, key, gets[i].off, gets[i].len, gets[i].dst, err);
		for (int i = 0; i < n; i++)
		{
			for (uint64 pos = 0; st == SIFT_TIER_OK && pos < gets[i].len; pos += c->chunk_bytes)
			{
				uint32		idx = (gets[i].off + pos) / c->chunk_bytes;
				const char *piece = (const char *) gets[i].dst + pos;
				uint32		cb = chunk_bytes_of(c, ref, idx);

				scatter_chunk(c, reqs, nreqs, idx, piece);
				c->st.misses++;
				if (stage != NULL)
					stage_push(stage, idx, piece, cb);
				else if (sift_tier_cache_find(c, hi, lo, idx) == NULL)
				{
					Chunk	   *e = store_chunk(c, hi, lo, idx, piece, cb);

					if (e && !c->persistent && next_chunk(reqs, nreqs, c->chunk_bytes, idx) == idx)
						(void) chunk_fd(c, e, &scratch);
				}
			}
			pfree(gets[i].dst);
		}
		if (st == SIFT_TIER_OK)
		{
			c->st.fetches += n;
			c->st.fetched_bytes += bytes;
			if (stage == NULL)
				sift_tier_cache_fetched(c, bytes);
		}
	}
	if (scratch)
		pfree(scratch);
	if (hit)
		pfree(hit);
	return st;
}

SiftTierStatus
sift_tier_cache_read_batch(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref,
						   const SiftTierReadReq *reqs, int nreqs, SiftTierErr *err)
{
	return cache_read_batch_impl(c, be, key, ref, reqs, nreqs, NULL, err);
}

SiftTierStatus
sift_tier_cache_read_batch_staged(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref,
								  const SiftTierReadReq *reqs, int nreqs, SiftTierReadStage *stage, SiftTierErr *err)
{
	return cache_read_batch_impl(c, be, key, ref, reqs, nreqs, stage, err);
}
