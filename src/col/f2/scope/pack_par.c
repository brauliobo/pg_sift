/*
 * col/f2/scope/pack_par.c - the cold stream of a summary packed on the compute threads of the backend (core/par/pool.h): a window of raw sub-chunks is read by the backend's thread, each
 * thread claims sub-chunks of it, transposes them by the plane spans and compresses them with zstd into a slot of its own, and the backend appends the slots in order. The blob is the one
 * a single thread writes, byte for byte: what a thread does to a sub-chunk depends on its bytes only.
 */
#include "postgres.h"

#include "core/worker.h"

#include "postmaster/autovacuum.h"

#include <stdatomic.h>

#include "miscadmin.h"

#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/par/pool.h"

#define SIFT_SCOPE_PACK_WINDOW_MAX	((Size) 64 << 20)

static void
par_raw_read(const SiftScopeSection *s, uint64 off, uint64 len, void *dst)
{
	if (s->p != NULL)
		memcpy(dst, s->p + off, len);
	else if (len > 0)
		s->read(s->arg, s->off + off, len, dst);
}

/* A sub-chunk as a thread left it: its compressed bytes are in its slot when clen is not 0 (or reused from old_idx when reused is true) */
typedef struct PackedSub
{
	uint32		len;
	uint32		clen;
	uint32		crc;
	bool		planes;
	bool		reused;
} PackedSub;

typedef struct PackWindow
{
	const char *raw;			/* the raw bytes of the window */
	uint64		start;			/* the offset of raw[0] in the object, which the plane spans are of */
	uint32		len;
	uint32		nsub;
	const ScopePlaneSpan *spans;
	uint32		nspans;
	const ScopeSubChunk *old_idx;
	uint32		old_nsub;
	uint32		base_sub;
	uint64		old_raw_len;
	uint64		old_blob_len;
	char	   *slots;			/* nsub slots of cap bytes */
	Size		cap;
	char	   *planes;			/* a sub-chunk of scratch for each thread (NULL when nspans == 0) */
	int			level;
	PackedSub  *subs;
	atomic_uint next;
	atomic_bool stop;
} PackWindow;

/* Takes the next of n items for thread into *i; false once they are all taken or the window stopped, which a cancel does */
static bool
queue_next(atomic_uint *next, atomic_bool *stop, uint32 n, int thread, uint32 *i)
{
	if (atomic_load_explicit(stop, memory_order_relaxed))
		return false;
	if (thread == 0 && (QueryCancelPending || ProcDiePending))
	{
		atomic_store_explicit(stop, true, memory_order_relaxed);
		return false;
	}
	*i = atomic_fetch_add_explicit(next, 1, memory_order_relaxed);
	return *i < n;
}

static void
pack_one(PackWindow *w, int thread, uint32 i)
{
	const uint32 off = i * SIFT_SCOPE_CHUNK_BYTES,
				len = Min(SIFT_SCOPE_CHUNK_BYTES, w->len - off);
	const char *raw = w->raw + off;
	const uint32 crc = sift_crc32c(raw, len);

	if (w->old_idx != NULL)
	{
		const uint32 g = w->base_sub + i;

		if (g < w->old_nsub)
		{
			const uint64 old_sub_off = (uint64) g * SIFT_SCOPE_CHUNK_BYTES;
			const uint32 old_sub_raw = old_sub_off < w->old_raw_len ? (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, w->old_raw_len - old_sub_off) : 0;
			const uint32 old_packed = w->old_idx[g].len & ~SIFT_SCOPE_SUB_PLANES;

			if ((w->old_idx[g].len & SIFT_SCOPE_SUB_PLANES) == 0 && old_sub_raw == len &&
				w->old_idx[g].crc == crc && old_packed > 0 && old_packed <= len &&
				w->old_idx[g].off <= w->old_blob_len && old_packed <= w->old_blob_len - w->old_idx[g].off)
			{
				w->subs[i] = (PackedSub) {.len = len, .clen = old_packed, .crc = crc, .reused = true};
				return;
			}
		}
	}
	{
		char	   *planes = w->planes != NULL ? w->planes + (Size) thread * SIFT_SCOPE_CHUNK_BYTES : NULL;
		const bool	transposed = w->nspans > 0 && sift_scope_chunk_planes(planes, raw, w->start + off, len, w->spans, w->nspans, true);
		const Size	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, w->level, transposed ? planes : raw, len, w->slots + (Size) i * w->cap, w->cap);

		w->subs[i] = (PackedSub) {.len = len, .clen = clen > 0 && clen < len ? (uint32) clen : 0, .crc = crc, .planes = transposed};
	}
}

static void
pack_stop(void *arg)
{
	atomic_store_explicit(&((PackWindow *) arg)->stop, true, memory_order_relaxed);
}

static void
pack_loop(int thread, void *arg)
{
	PackWindow *w = arg;
	uint32		i;

	while (queue_next(&w->next, &w->stop, w->nsub, thread, &i))
		pack_one(w, thread, i);
}

/* The threads a window is packed on: the backend's and the maintenance workers it may have, as many as the window has sub-chunks */
static int
pack_threads(uint32 nsub)
{
	if (!sift_par_pool_usable() || sift_par_pool_busy() || nsub < 2 || sift_worker_paced() || AmAutoVacuumWorkerProcess())
		return 1;
	return Max(1, Min(Min(max_parallel_maintenance_workers + 1, SIFT_PAR_MAX_THREADS), (int) nsub));
}

static uint32
pack_slots(uint32 count, Size raw, Size cap, Size metadata, bool planes)
{
	const Size	budget = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 8, SIFT_SCOPE_PACK_WINDOW_MAX);
	const Size	slot = raw + cap + metadata + (planes ? SIFT_SCOPE_CHUNK_BYTES : 0);

	return Min(count, Max((Size) 1, budget / slot));
}

static void
pack_window(PackWindow *w, int nthreads)
{
	atomic_init(&w->next, 0);
	atomic_init(&w->stop, false);
	if (nthreads == 1)
	{
		pack_loop(0, w);
		return;
	}
	PG_TRY();
	{
		sift_par_pool_start(nthreads, pack_loop, pack_stop, w);
		pack_loop(0, w);
	}
	PG_FINALLY();
	{
		pack_stop(w);
		sift_par_pool_drain();
	}
	PG_END_TRY();
}

static uint64
pack_subs_core(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level,
			   StringInfo si_out, SiftScopeWrite *wr_out, uint32 *raw_crc_out, ScopeSubIndexPatch *patch)
{
	const uint64 nsub64 = raw_len == 0 ? 0 : (raw_len + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;
	uint32		nsub;
	const Size	cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES), SIFT_SCOPE_CHUNK_BYTES);
	int			nthreads;
	uint32		wsubs;
	ScopeSubChunk *index;
	char	   *raw,
			   *slots,
			   *planes;
	PackedSub  *subs;
	uint64		base_off = 0,
				idx_off = 0;
	pg_crc32c	full_crc;

	if (nsub64 > MaxAllocSize / sizeof(ScopeSubChunk))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary packed section exceeds sub-chunk limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	nsub = (uint32) nsub64;
	wsubs = pack_slots(Max(nsub, 1), SIFT_SCOPE_CHUNK_BYTES, cap, sizeof(PackedSub), nspans > 0);
	nthreads = pack_threads(wsubs);
	index = palloc0((Size) Max(nsub, 1) * sizeof(ScopeSubChunk));
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	raw = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * SIFT_SCOPE_CHUNK_BYTES);
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	slots = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * cap);
	planes = NULL;
	if (nspans > 0)
	{
		/* check-memory: allow a sub-chunk of scratch for each thread */
		planes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nthreads * SIFT_SCOPE_CHUNK_BYTES);
	}
	subs = palloc(wsubs * sizeof(PackedSub));
	if (raw_crc_out != NULL)
		INIT_CRC32C(full_crc);
	if (wr_out != NULL)
	{
		base_off = wr_out->len;
		sift_scope_write(wr_out, &nsub, sizeof(nsub));
		idx_off = wr_out->len;
		if (nsub > 0)
			sift_scope_write(wr_out, index, (uint64) nsub * sizeof(ScopeSubChunk));
	}
	else
	{
		initStringInfo(si_out);
		if ((uint64) sizeof(nsub) + (uint64) nsub * sizeof(ScopeSubChunk) >= (uint64) MaxAllocSize)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary packed blob exceeds 1 GiB limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		appendBinaryStringInfo(si_out, (char *) &nsub, sizeof(nsub));
		idx_off = (uint64) si_out->len;
		appendBinaryStringInfo(si_out, (char *) index, (int) (nsub * sizeof(ScopeSubChunk)));
	}
	for (uint32 first = 0; first < nsub; first += wsubs)
	{
		const uint64 off = (uint64) first * SIFT_SCOPE_CHUNK_BYTES;
		const uint32 len = (uint32) Min((uint64) wsubs * SIFT_SCOPE_CHUNK_BYTES, raw_len - off);
		PackWindow	w = {.raw = raw,.start = start + off,.len = len,.nsub = Min(wsubs, nsub - first),.spans = spans,.nspans = nspans,.slots = slots,.cap = cap,.planes = planes,.level = level,.subs = subs};

		CHECK_FOR_INTERRUPTS();
		if (raw_obj->p != NULL)
			memcpy(raw, raw_obj->p + start + off, len);
		else
			raw_obj->read(raw_obj->arg, raw_obj->off + start + off, len, raw);
		if (raw_crc_out != NULL && nsub > 1)
			COMP_CRC32C(full_crc, raw, len);
		pack_window(&w, Min(nthreads, (int) w.nsub));
		CHECK_FOR_INTERRUPTS();
		for (uint32 i = 0; i < w.nsub; i++)
		{
			const bool	compressed = subs[i].clen != 0;
			const uint32 take = compressed ? subs[i].clen : subs[i].len;
			const char *src = compressed ? slots + (Size) i * cap : raw + (Size) i * SIFT_SCOPE_CHUNK_BYTES;
			const uint64 sub_off = wr_out != NULL ? (wr_out->len - base_off) : (uint64) si_out->len;

			index[first + i] = (ScopeSubChunk) {.off = sub_off,.len = take | (compressed && subs[i].planes ? SIFT_SCOPE_SUB_PLANES : 0),.crc = subs[i].crc};
			if (wr_out != NULL)
				sift_scope_write(wr_out, src, take);
			else
			{
				if ((uint64) si_out->len + take >= (uint64) MaxAllocSize)
					ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
									errmsg("scope summary packed blob exceeds 1 GiB limit"),
									errhint("Use fewer keys per member or cluster the scope.")));
				appendBinaryStringInfo(si_out, src, (int) take);
			}
		}
	}
	if (raw_crc_out != NULL)
	{
		if (nsub == 1)
			*raw_crc_out = index[0].crc;
		else
		{
			FIN_CRC32C(full_crc);
			*raw_crc_out = full_crc;
		}
	}
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope publication live=%zu", MemoryContextMemAllocated(CurrentMemoryContext, true));
#endif
	pfree(subs);
	if (planes != NULL)
		pfree(planes);
	pfree(slots);
	pfree(raw);
	if (wr_out != NULL)
	{
		if (nsub > 0)
			*patch = (ScopeSubIndexPatch) {.idx_off = idx_off,.nsub = nsub,.index = index};
		else
		{
			*patch = (ScopeSubIndexPatch) {0};
			pfree(index);
		}
		return wr_out->len - base_off;
	}
	if (nsub > 0)
		memcpy(si_out->data + idx_off, index, (Size) nsub * sizeof(ScopeSubChunk));
	pfree(index);
	return (uint64) si_out->len;
}

void
sift_scope_pack_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, StringInfo out, uint32 *raw_crc_out)
{
	(void) pack_subs_core(raw_obj, start, raw_len, spans, nspans, level, out, NULL, raw_crc_out, NULL);
}

uint64
sift_scope_pack_subs_to(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out, uint32 *raw_crc_out, ScopeSubIndexPatch *patch)
{
	return pack_subs_core(raw_obj, start, raw_len, spans, nspans, level, NULL, out, raw_crc_out, patch);
}

/* Pads out->len to the next page when a single-page chunk would otherwise straddle two pages */
void
sift_scope_align_chunk_out(SiftScopeWrite *out, uint32 len)
{
	static const char zeros[SIFT_PAGE_PAYLOAD] = {0};
	uint64		next = SIFT_PAYLOAD_BYTES(SIFT_PAYLOAD_PAGE(out->len) + 1);

	if (out->mark == NULL && SIFT_PAYLOAD_PAGES(len) == 1 && SIFT_PAYLOAD_PAGE(out->len + len - 1) != SIFT_PAYLOAD_PAGE(out->len))
		sift_scope_write(out, zeros, next - out->len);
}

uint64
sift_scope_copy_reused_chunk(SiftScopeWrite *out, ScopeChunkReader *old, uint64 old_off, uint32 old_len, bool align_page)
{
	uint64		off;

	if (out->reference_reused && (old_off & SIFT_SCOPE_EXTENT_BIT))
		return old_off;
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.reused_bytes_written += old_len;
#endif
	if (align_page && old_len <= SIFT_PAGE_PAYLOAD)
	{
		char	   *buf = palloc(old_len);

		sift_scope_ctree_packed_read(old, old_off, old_len, buf);
		sift_scope_align_chunk_out(out, old_len);
		sift_scope_write(out, buf, old_len);
		off = out->len - old_len;
		pfree(buf);
	}
	else
	{
		char	   *buf = palloc(SIFT_SCOPE_CHUNK_BYTES);
		uint32		at = 0;

		off = out->len;
		while (at < old_len)
		{
			uint32		n = Min(SIFT_SCOPE_CHUNK_BYTES, old_len - at);

			sift_scope_ctree_packed_read(old, old_off + at, n, buf);
			sift_scope_write(out, buf, n);
			at += n;
		}
		pfree(buf);
	}
	return off;
}

bool
sift_scope_pack_par_ready(uint32 nitems)
{
	return pack_threads(nitems) >= 2;
}

typedef struct SmallPackJob
{
	uint64		start;
	uint32		rlen;
	uint32		raw_off;
	char	   *l1_buf;
	uint32		crc;
	uint32		clen;
	bool		have_crc;
	bool		l1_delta;
	bool		planes;
} SmallPackJob;

typedef struct SmallPackWindow
{
	const char *raw;
	SmallPackJob *jobs;
	uint32		njobs;
	const ScopePlaneSpan *spans;
	uint32		nspans;
	char	   *slots;
	Size		cap;
	char	   *planes;
	int			level;
	atomic_uint next;
	atomic_bool stop;
} SmallPackWindow;

static void
small_pack_one(SmallPackWindow *w, int thread, uint32 i)
{
	SmallPackJob *jb = &w->jobs[i];
	const char *raw = w->raw + jb->raw_off;
	const char *zsrc = jb->l1_buf != NULL ? jb->l1_buf : raw;
	char	   *planes = w->planes != NULL ? w->planes + (Size) thread * SIFT_SCOPE_CHUNK_BYTES : NULL;
	const bool	transposed = w->nspans > 0 && sift_scope_chunk_planes(planes, zsrc, jb->start, jb->rlen, w->spans, w->nspans, true);
	const Size	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, w->level, transposed ? planes : zsrc, jb->rlen, w->slots + (Size) i * w->cap, w->cap);

	if (!jb->have_crc)
		jb->crc = sift_crc32c(raw, jb->rlen);
	jb->clen = clen > 0 && clen < (Size) jb->rlen ? (uint32) clen : 0;
	jb->planes = transposed;
}

static void
small_pack_stop(void *arg)
{
	atomic_store_explicit(&((SmallPackWindow *) arg)->stop, true, memory_order_relaxed);
}

static void
small_pack_loop(int thread, void *arg)
{
	SmallPackWindow *w = arg;
	uint32		i;

	while (queue_next(&w->next, &w->stop, w->njobs, thread, &i))
		small_pack_one(w, thread, i);
}

static const ScopePlaneSpan *
find_l1_span(const ScopePlaneSpan *spans, uint32 nspans, uint64 cold_end)
{
	for (uint32 i = 0; i < nspans; i++)
		if (spans[i].width == sizeof(SiftScopeL1Node) && (uint64) spans[i].off < cold_end)
			return spans[i].nrec > 0 ? &spans[i] : NULL;
	return NULL;
}

static void
pack_small_batch(const char *raw_buf, SmallPackJob *jobs, uint32 njobs,
				 uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans,
				 int level, char *slots, Size slot_cap)
{
	const int	nthreads = pack_threads(njobs);
	const uint32 eff_nspans = spans != NULL ? nspans : 0;
	const ScopePlaneSpan *l1_span = eff_nspans > 0 ? find_l1_span(spans, eff_nspans, cold_end) : NULL;
	char	   *planes = NULL;
	SmallPackWindow w = {
		.raw = raw_buf, .jobs = jobs, .njobs = njobs,
		.spans = spans, .nspans = eff_nspans, .slots = slots,
		.cap = slot_cap, .level = level
	};

	if (njobs == 0)
		return;
	/* Pre-compute L1 exact-member delta on the backend thread (at most one cold chunk holds all of SEC_SCOPE_L1) */
	if (l1_span != NULL)
	{
		const uint64 l1_end = (uint64) l1_span->off + (uint64) l1_span->nrec * sizeof(SiftScopeL1Node) + 16;

		for (uint32 i = 0; i < njobs; i++)
		{
			if (jobs[i].start <= (uint64) l1_span->off && l1_end <= jobs[i].start + jobs[i].rlen)
			{
				char	   *work = palloc(jobs[i].rlen);

				if (sift_scope_l1_exact_delta(work, raw_buf + jobs[i].raw_off, jobs[i].start, jobs[i].rlen,
											  cold_end, spans, eff_nspans, true))
				{
					jobs[i].l1_buf = work;
					jobs[i].l1_delta = true;
				}
				else
					pfree(work);
			}
		}
	}
	if (eff_nspans > 0)
	{
		/* check-memory: allow a sub-chunk of scratch for each thread */
		planes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nthreads * SIFT_SCOPE_CHUNK_BYTES);
		w.planes = planes;
	}
	atomic_init(&w.next, 0);
	atomic_init(&w.stop, false);
	if (nthreads == 1)
		small_pack_loop(0, &w);
	else
	{
		PG_TRY();
		{
			sift_par_pool_start(nthreads, small_pack_loop, small_pack_stop, &w);
			small_pack_loop(0, &w);
		}
		PG_FINALLY();
		{
			small_pack_stop(&w);
			sift_par_pool_drain();
		}
		PG_END_TRY();
	}
	if (planes != NULL)
		pfree(planes);
	for (uint32 i = 0; i < njobs; i++)
		if (jobs[i].l1_buf != NULL)
		{
			pfree(jobs[i].l1_buf);
			jobs[i].l1_buf = NULL;
		}
	CHECK_FOR_INTERRUPTS();
}

void
sift_scope_pack_small_run(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
						  ScopeStreamChunkPlan *plan, uint16 nplan, uint64 cold_end,
						  const ScopePlaneSpan *spans, uint32 nspans, int level,
						  bool is_hot, ScopeChunkReader *old_ctree, ScopeKeyRangeChunk *chunks)
{
	uint32		nsmall = 0,
				max_small = 0,
				win_cap;
	Size		sum_small = 0,
				slot_cap,
				raw_cap;
	char	   *raw_buf,
			   *slots;
	SmallPackJob *jobs;
	uint16		c0 = 0;

	for (uint16 c = 0; c < nplan; c++)
		if (plan[c].rlen > 0)
		{
			nsmall++;
			sum_small += (Size) plan[c].rlen;
			if (plan[c].rlen > max_small)
				max_small = plan[c].rlen;
		}
	if (nsmall == 0)
	{
		for (uint16 c = 0; c < nplan; c++)
		{
			if (is_hot)
			{
				chunks[c].hot_off = out->len;
				chunks[c].hot_len = 0;
				chunks[c].hot_crc = 0;
			}
			else
			{
				chunks[c].cold_off = out->len;
				chunks[c].cold_len = 0;
				chunks[c].cold_crc = 0;
			}
		}
		return;
	}
	slot_cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, max_small), (Size) max_small);
	win_cap = pack_slots(nsmall, max_small, slot_cap, sizeof(SmallPackJob), nspans > 0);
	raw_cap = Max((Size) max_small, Min(sum_small, (Size) win_cap * (Size) max_small));
	/* check-memory: allow bounded small-chunk pack window <= Min(maint_eighth, 64 MiB) */
	raw_buf = MemoryContextAllocHuge(CurrentMemoryContext, raw_cap);
	/* check-memory: allow bounded small-chunk pack window <= Min(maint_eighth, 64 MiB) */
	slots = MemoryContextAllocHuge(CurrentMemoryContext, (Size) win_cap * slot_cap);
	jobs = palloc((Size) win_cap * sizeof(SmallPackJob));

	while (c0 < nplan)
	{
		uint16		c1 = c0;
		uint32		njobs = 0,
					raw_used = 0;

		while (c1 < nplan)
		{
			const uint32 rlen = plan[c1].rlen;

			if (rlen == 0)
			{
				plan[c1].action = 0;
				c1++;
				continue;
			}
			if (plan[c1].borrowed)
			{
				plan[c1].action = 1;
				plan[c1].crc = plan[c1].old_crc;
				c1++;
				continue;
			}
			if (njobs >= win_cap || (Size) raw_used + rlen > raw_cap)
				break;
			CHECK_FOR_INTERRUPTS();
			par_raw_read(raw_obj, plan[c1].off, rlen, raw_buf + raw_used);
			if (plan[c1].can_reuse && old_ctree != NULL && plan[c1].old_len > 0)
			{
				const uint32 crc = sift_crc32c(raw_buf + raw_used, rlen);

				if (crc == plan[c1].old_crc)
				{
					plan[c1].action = 1;
					plan[c1].crc = crc;
					c1++;
					continue;
				}
				jobs[njobs] = (SmallPackJob) {
					.start = plan[c1].off, .rlen = rlen, .raw_off = raw_used,
					.crc = crc, .have_crc = true
				};
			}
			else
				jobs[njobs] = (SmallPackJob) {.start = plan[c1].off, .rlen = rlen, .raw_off = raw_used};
			plan[c1].action = 2;
			plan[c1].job_idx = njobs;
			raw_used += rlen;
			njobs++;
			c1++;
		}
		if (njobs > 0)
			pack_small_batch(raw_buf, jobs, njobs, cold_end, spans, nspans, level, slots, slot_cap);
		for (uint16 c = c0; c < c1; c++)
		{
			uint64		chunk_off = out->len;
			uint32		chunk_len = 0,
						chunk_crc = 0;

			if (plan[c].action == 1)
			{
#ifdef SIFT_TESTING
				sift_f2_scope_chunk_stats.last_total_chunks++;
				sift_f2_scope_chunk_stats.last_reused_chunks++;
#endif
				chunk_off = sift_scope_copy_reused_chunk(out, old_ctree, plan[c].old_off, plan[c].old_len, is_hot);
				chunk_len = plan[c].old_len;
				chunk_crc = plan[c].crc;
			}
			else if (plan[c].action == 2)
			{
				const SmallPackJob *jb = &jobs[plan[c].job_idx];
				const bool	compressed = jb->clen != 0;
				const uint32 take = compressed ? jb->clen : jb->rlen;
				const uint32 nsub = 1;
				const ScopeSubChunk sub = {
					.off = sizeof(nsub) + sizeof(sub),
					.len = take | (compressed && jb->planes ? SIFT_SCOPE_SUB_PLANES : 0) |
						(compressed && jb->l1_delta ? SIFT_SCOPE_SUB_L1_DELTA : 0),
					.crc = jb->crc
				};
				const uint32 blen = (uint32) sizeof(nsub) + (uint32) sizeof(sub) + take;

#ifdef SIFT_TESTING
				sift_f2_scope_chunk_stats.last_total_chunks++;
#endif
				if (is_hot)
					sift_scope_align_chunk_out(out, blen);
				chunk_off = out->len;
				sift_scope_write(out, &nsub, sizeof(nsub));
				sift_scope_write(out, &sub, sizeof(sub));
				sift_scope_write(out, compressed ? slots + (Size) plan[c].job_idx * slot_cap : raw_buf + jb->raw_off, take);
				chunk_len = blen;
				chunk_crc = jb->crc;
			}
			if (is_hot)
			{
				chunks[c].hot_off = chunk_off;
				chunks[c].hot_len = chunk_len;
				chunks[c].hot_crc = chunk_crc;
			}
			else
			{
				chunks[c].cold_off = chunk_off;
				chunks[c].cold_len = chunk_len;
				chunks[c].cold_crc = chunk_crc;
			}
		}
		c0 = c1;
	}
	pfree(jobs);
	pfree(slots);
	pfree(raw_buf);
}

/* Packs an independent sub-chunked section (dict / entity_month / route), reusing unchanged 64 KiB sub-chunks verbatim from old_ctree */
uint64
sift_scope_pack_or_reuse_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, int level, SiftScopeWrite *out,
							  ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len, uint64 old_raw_off, uint64 old_raw_len,
							  uint64 *new_blob_off, ScopeSubIndexPatch *patch)
{
	uint32		old_nsub = 0;
	ScopeSubChunk *old_idx;
	uint64		nsub64;
	uint32		nsub;
	ScopeSubChunk *new_idx;
	uint64		base_off,
				idx_off;
	Size		cap;
	int			nthreads;
	uint32		wsubs;
	char	   *raw,
			   *slots;
	PackedSub  *subs;

	*patch = (ScopeSubIndexPatch) {0};
	*new_blob_off = out->len;
	if (raw_len == 0)
		return 0;
	if (old_ctree == NULL || old_blob_len < sizeof(uint32) || old_raw_len == 0)
		return sift_scope_pack_subs_to(raw_obj, start, raw_len, NULL, 0, level, out, NULL, patch);

	if (out->reference_reused && (old_blob_off & SIFT_SCOPE_EXTENT_BIT) && raw_len == old_raw_len &&
		sift_scpool_same_source(raw_obj, start, raw_len, old_ctree, old_raw_off))
	{
		*new_blob_off = old_blob_off;
		return old_blob_len;
	}

	sift_scope_ctree_packed_read(old_ctree, old_blob_off, sizeof(old_nsub), &old_nsub);
	if (old_nsub == 0 || (uint64) sizeof(uint32) + (uint64) old_nsub * sizeof(ScopeSubChunk) > old_blob_len)
		return sift_scope_pack_subs_to(raw_obj, start, raw_len, NULL, 0, level, out, NULL, patch);

	nsub64 = (raw_len + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;
	if (nsub64 > MaxAllocSize / sizeof(ScopeSubChunk))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary packed section exceeds sub-chunk limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	nsub = (uint32) nsub64;
	old_idx = palloc((Size) old_nsub * sizeof(ScopeSubChunk));
	sift_scope_ctree_packed_read(old_ctree,
								 old_blob_off + sizeof(uint32), (uint64) old_nsub * sizeof(ScopeSubChunk), old_idx);
	if (out->reference_reused && (old_blob_off & SIFT_SCOPE_EXTENT_BIT) && raw_len == old_raw_len && nsub == old_nsub)
	{
		char	   *buf = palloc(SIFT_SCOPE_CHUNK_BYTES);
		bool		same = true;

		for (uint32 i = 0; i < nsub && same; i++)
		{
			const uint64 off = (uint64) i * SIFT_SCOPE_CHUNK_BYTES;
			const uint32 len = Min(SIFT_SCOPE_CHUNK_BYTES, raw_len - off);

			CHECK_FOR_INTERRUPTS();
			par_raw_read(raw_obj, start + off, len, buf);
			same = sift_crc32c(buf, len) == old_idx[i].crc;
		}
		pfree(buf);
		if (same)
		{
			*new_blob_off = old_blob_off;
			pfree(old_idx);
			return old_blob_len;
		}
	}
	new_idx = palloc0((Size) nsub * sizeof(ScopeSubChunk));
	cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES), SIFT_SCOPE_CHUNK_BYTES);
	wsubs = pack_slots(nsub, SIFT_SCOPE_CHUNK_BYTES, cap, sizeof(PackedSub), false);
	nthreads = pack_threads(wsubs);
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	raw = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * SIFT_SCOPE_CHUNK_BYTES);
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	slots = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * cap);
	subs = palloc((Size) wsubs * sizeof(PackedSub));

	base_off = out->len;
	sift_scope_write(out, &nsub, sizeof(nsub));
	idx_off = out->len;
	sift_scope_write(out, new_idx, (uint64) nsub * sizeof(ScopeSubChunk));

	for (uint32 first = 0; first < nsub; first += wsubs)
	{
		const uint64 off = (uint64) first * SIFT_SCOPE_CHUNK_BYTES;
		const uint32 len = (uint32) Min((uint64) wsubs * SIFT_SCOPE_CHUNK_BYTES, raw_len - off);
		PackWindow	w = {
			.raw = raw, .start = start + off, .len = len, .nsub = Min(wsubs, nsub - first),
			.old_idx = old_idx, .old_nsub = old_nsub, .base_sub = first,
			.old_raw_len = old_raw_len, .old_blob_len = old_blob_len,
			.slots = slots, .cap = cap, .level = level, .subs = subs
		};

		CHECK_FOR_INTERRUPTS();
		par_raw_read(raw_obj, start + off, len, raw);
		pack_window(&w, Min(nthreads, (int) w.nsub));
		CHECK_FOR_INTERRUPTS();
		for (uint32 i = 0; i < w.nsub; i++)
		{
			const uint64 sub_out_off = out->len - base_off;

			if (subs[i].reused)
			{
				const uint32 old_packed = subs[i].clen;
				char	   *dst = slots + (Size) i * cap;

				sift_scope_ctree_packed_read(old_ctree,
											 old_blob_off + old_idx[first + i].off, old_packed, dst);
				sift_scope_write(out, dst, old_packed);
				new_idx[first + i] = (ScopeSubChunk) {.off = sub_out_off, .len = old_packed, .crc = subs[i].crc};
			}
			else
			{
				const bool	comp = subs[i].clen != 0;
				const uint32 take = comp ? subs[i].clen : subs[i].len;
				const char *src = comp ? slots + (Size) i * cap : raw + (Size) i * SIFT_SCOPE_CHUNK_BYTES;

				sift_scope_write(out, src, take);
				new_idx[first + i] = (ScopeSubChunk) {.off = sub_out_off, .len = take, .crc = subs[i].crc};
			}
		}
	}
	pfree(subs);
	pfree(slots);
	pfree(raw);
	pfree(old_idx);
	*patch = (ScopeSubIndexPatch) {.idx_off = idx_off, .nsub = nsub, .index = new_idx};
	return out->len - base_off;
}
