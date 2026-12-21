/*
 * col/f2/scope/pack_par.c - the cold stream of a summary packed on the compute threads of the backend (core/par/pool.h): a window of raw sub-chunks is read by the backend's thread, each
 * thread claims sub-chunks of it, transposes them by the plane spans and compresses them with zstd into a slot of its own, and the backend appends the slots in order. The blob is the one
 * a single thread writes, byte for byte: what a thread does to a sub-chunk depends on its bytes only.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "core/worker.h"

#include "postmaster/autovacuum.h"

#include <stdatomic.h>

#include "miscadmin.h"

#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/opt_stream.h"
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

static Size
pack_budget(void)
{
	return Min(sift_mem_pool_cap(sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 1), 8), SIFT_SCOPE_PACK_WINDOW_MAX);
}

static uint32
pack_slots(uint32 count, Size cap, bool planes)
{
	const Size	budget = pack_budget();
	const Size	slot = cap + sizeof(PackedSub) + SIFT_SCOPE_CHUNK_BYTES * (planes ? 2 : 1);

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

static ScopeSubChunk
emit_sub(SiftScopeWrite *out, uint64 base_off, ScopeChunkReader *old_ctree, uint64 old_off,
		 const char *src, char *fallback_buf, uint32 take, uint32 flags, uint32 crc)
{
	const uint64 sub_abs_off = out->len;

	if (old_ctree != NULL && out->mark_reused != NULL && take > 0 &&
		out->mark_reused(out->arg, old_off, take, SEC_SCOPE_COW_CHUNK))
	{
		out->len += take;
		return (ScopeSubChunk) {.off = sub_abs_off - base_off, .len = take | flags, .crc = crc};
	}
	if (src == NULL && old_ctree != NULL && take > 0)
	{
		sift_scope_ctree_packed_read(old_ctree, old_off, take, fallback_buf);
		src = fallback_buf;
	}
	if (take > 0)
	{
		sift_scope_write(out, src, take);
		if (out->mark != NULL)
			out->mark(out->arg, sub_abs_off, take, SEC_SCOPE_COW_CHUNK);
	}
	return (ScopeSubChunk) {.off = sub_abs_off - base_off, .len = take | flags, .crc = crc};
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
	wsubs = pack_slots(Max(nsub, 1), cap, nspans > 0);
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
	if (planes != NULL) pfree(planes);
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
	if (out->mark_reused != NULL && old != NULL && old->cow != NULL &&
		out->mark_reused(out->arg, old_off, old_len, SEC_SCOPE_COW_CHUNK))
	{
		off = out->len; out->len += old_len;
		return off;
	}
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.reused_bytes_written += old_len;
	sift_f2_scope_chunk_stats.clean_payload_bytes_reencoded += old_len;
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
	if (out->mark != NULL && old_len > 0)
		out->mark(out->arg, off, old_len, SEC_SCOPE_COW_CHUNK);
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
	const char *raw;
	char	   *slot;
	char	   *scratch;
	char	   *l1_buf;
	uint32		crc;
	uint32		clen;
	bool		have_crc;
	bool		cold;
	bool		planes;
} SmallPackJob;

typedef struct SmallPackWindow
{
	SmallPackJob *jobs;
	uint32		njobs;
	Size		cap;
	const ScopePlaneSpan *spans;
	uint32		nspans;
	int			level;
	atomic_uint next;
	atomic_bool stop;
} SmallPackWindow;

static void
small_pack_one(SmallPackWindow *w, uint32 i)
{
	SmallPackJob *jb = &w->jobs[i];
	const char *raw = jb->raw;
	const char *zsrc = jb->l1_buf != NULL ? jb->l1_buf : raw;
	const bool	transposed = w->nspans > 0 && sift_scope_chunk_planes(jb->scratch, zsrc, jb->start, jb->rlen, w->spans, w->nspans, true);
	const int	level = jb->cold && transposed ? SIFT_SCOPE_PACK_LEVEL : w->level;
	const Size	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, level, transposed ? jb->scratch : zsrc, jb->rlen, jb->slot, w->cap);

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
		small_pack_one(w, i);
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
pack_small_batch(SmallPackJob *jobs, uint32 njobs, Size cap, const ScopePlaneSpan *spans, uint32 nspans, int level)
{
	const int	nthreads = pack_threads(njobs);
	SmallPackWindow w = {.jobs = jobs, .njobs = njobs, .cap = cap, .spans = spans, .nspans = nspans, .level = level};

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
	CHECK_FOR_INTERRUPTS();
}

static bool
small_has_l1(const ScopeStreamChunkPlan *p, const ScopePlaneSpan *l1)
{
	return l1 != NULL && p->off <= l1->off &&
		(uint64) l1->off + (uint64) l1->nrec * sizeof(SiftScopeL1Node) + 16 <= p->off + p->rlen;
}

void
sift_scope_pack_small_run(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
						  ScopeStreamChunkPlan *plan, uint16 nplan, uint64 cold_end,
						  const ScopePlaneSpan *spans, uint32 nspans, int level,
						  bool is_hot, ScopeChunkReader *old_ctree, ScopeKeyRangeChunk *chunks)
{
	const Size	budget = MAXALIGN_DOWN(pack_budget());
	const bool	staged = raw_obj->p == NULL;
	const int	copies = staged + (nspans > 0);
	const ScopePlaneSpan *l1 = find_l1_span(spans, nspans, cold_end);
	uint32		max_raw = 0,
				nsmall = 0;
	Size		cap;
	Size		window = 0;
	Size		largest = 0;
	SmallPackJob *jobs;
	uint16		c0 = 0;

	sift_phase_visit(sift_resource_id(scope_build_pack, scope_pack_small_run_visits, count));
	for (uint16 c = 0; c < nplan; c++)
		if (plan[c].rlen > 0 && !plan[c].borrowed)
		{
			const Size	scratch = MAXALIGN(plan[c].rlen) * (copies + small_has_l1(&plan[c], l1));

			nsmall++;
			max_raw = Max(max_raw, plan[c].rlen);
			largest = Max(largest, scratch);
			window = Min(budget, window + scratch + sizeof(*jobs));
		}
	cap = MAXALIGN(Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, max_raw), (Size) max_raw));
	window = Max(sizeof(*jobs) + cap + largest, Min(budget, window + cap * nsmall));
	/* Jobs grow from the front, their variable-length buffers from the end. */
	jobs = palloc(window);
	while (c0 < nplan)
	{
		uint16		c1 = c0;
		uint32		njobs = 0;
		Size		remaining = window;

		while (c1 < nplan)
		{
			const uint32 rlen = plan[c1].rlen;
			const Size	stride = MAXALIGN(rlen);
			const bool	delta = small_has_l1(&plan[c1], l1);
			SmallPackJob job = {.cold = !is_hot, .start = plan[c1].off, .rlen = rlen};
			Size		bytes;
			char	   *buf;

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
			bytes = cap + stride * (copies + delta);
			if ((njobs + 1) * sizeof(job) + bytes > remaining)
				break;
			CHECK_FOR_INTERRUPTS();
			job.slot = (char *) jobs + (remaining - bytes);
			buf = job.slot + cap;
			if (staged)
			{
				par_raw_read(raw_obj, job.start, rlen, buf);
				job.raw = buf;
				buf += stride;
			}
			else
				job.raw = raw_obj->p + job.start;
			if (plan[c1].can_reuse && old_ctree != NULL && plan[c1].old_len > 0)
			{
				job.crc = sift_crc32c(job.raw, rlen);
				if (job.crc == plan[c1].old_crc)
				{
					plan[c1].action = 1;
					plan[c1].crc = job.crc;
					c1++;
					continue;
				}
				job.have_crc = true;
			}
			if (nspans > 0)
			{
				job.scratch = buf;
				buf += stride;
			}
			if (delta && sift_scope_l1_exact_delta(buf, job.raw, job.start, rlen, cold_end, spans, nspans, true))
				job.l1_buf = buf;
			plan[c1].action = 2;
			plan[c1].job_idx = njobs;
			jobs[njobs++] = job;
			remaining -= bytes;
			c1++;
		}
		if (njobs > 0)
			pack_small_batch(jobs, njobs, cap, spans, nspans, level);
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
						(compressed && jb->l1_buf != NULL ? SIFT_SCOPE_SUB_L1_DELTA : 0),
					.crc = jb->crc
				};
				const uint32 blen = (uint32) sizeof(nsub) + (uint32) sizeof(sub) + take;

#ifdef SIFT_TESTING
				sift_f2_scope_chunk_stats.last_total_chunks++;
				sift_f2_scope_chunk_stats.scope_chunks_rewritten++;
#endif
				if (is_hot)
					sift_scope_align_chunk_out(out, blen);
				chunk_off = out->len;
				sift_scope_write(out, &nsub, sizeof(nsub));
				sift_scope_write(out, &sub, sizeof(sub));
				sift_scope_write(out, compressed ? jb->slot : jb->raw, take);
				chunk_len = blen;
				chunk_crc = jb->crc;
				if (out->mark != NULL)
					out->mark(out->arg, chunk_off, chunk_len, SEC_SCOPE_COW_CHUNK);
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
}

/* Packs an independent sub-chunked section (dict / entity_month / route), reusing unchanged 64 KiB sub-chunks verbatim from old_ctree */
static bool
spans_match_range(const ScopePlaneSpan *a, uint32 na, uint64 a_base, uint64 a_len,
				  const ScopePlaneSpan *b, uint32 nb, uint64 b_base, uint64 b_len)
{
	uint32		ia = 0,
				ib = 0;
	const uint64 a_end = a_base + a_len;
	const uint64 b_end = b_base + b_len;

	while (ia < na || ib < nb)
	{
		while (ia < na && ((uint64) a[ia].off + (uint64) a[ia].nrec * a[ia].width <= a_base || a[ia].off >= a_end))
			ia++;
		while (ib < nb && ((uint64) b[ib].off + (uint64) b[ib].nrec * b[ib].width <= b_base || b[ib].off >= b_end))
			ib++;
		if (ia == na || ib == nb)
			return ia == na && ib == nb;
		if ((int64) ((uint64) a[ia].off - a_base) != (int64) ((uint64) b[ib].off - b_base) ||
			a[ia].nrec != b[ib].nrec || a[ia].width != b[ib].width)
			return false;
		ia++;
		ib++;
	}
	return true;
}

uint64
sift_scope_pack_or_reuse_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len,
							  const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out,
							  ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len, uint64 old_raw_off, uint64 old_raw_len,
							  uint64 *new_blob_off, ScopeSubIndexPatch *patch)
{
	uint32		old_nsub = 0;
	ScopeSubChunk *old_idx = NULL;
	uint64		nsub64;
	uint32		nsub;
	ScopeSubChunk *new_idx;
	uint64		base_off,
				idx_off;
	Size		cap;
	int			nthreads;
	uint32		wsubs;
	char	   *raw,
			   *slots,
			   *planes = NULL;
	PackedSub  *subs;

	*patch = (ScopeSubIndexPatch) {0};
	*new_blob_off = out->len;
	if (raw_len == 0)
		return 0;
	if (old_ctree != NULL && old_blob_len >= sizeof(uint32) && old_raw_len > 0 &&
		(nspans == 0 || spans_match_range(old_ctree->spans, old_ctree->nspans, old_raw_off, old_raw_len,
										  spans, nspans, start, raw_len)))
	{
		if (out->reference_reused && (old_blob_off & SIFT_SCOPE_EXTENT_BIT) && raw_len == old_raw_len &&
			sift_scpool_same_source(raw_obj, start, raw_len, old_ctree, old_raw_off))
		{
			*new_blob_off = old_blob_off;
			return old_blob_len;
		}
		sift_scope_ctree_packed_read(old_ctree, old_blob_off, sizeof(old_nsub), &old_nsub);
		if (old_nsub == 0 || (uint64) sizeof(uint32) + (uint64) old_nsub * sizeof(ScopeSubChunk) > old_blob_len)
			old_nsub = 0;
	}

	nsub64 = (raw_len + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;
	if (nsub64 > MaxAllocSize / sizeof(ScopeSubChunk))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary packed section exceeds sub-chunk limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	nsub = (uint32) nsub64;
	if (old_nsub > 0)
	{
		old_idx = palloc((Size) old_nsub * sizeof(ScopeSubChunk));
		sift_scope_ctree_packed_read(old_ctree,
									 old_blob_off + sizeof(uint32), (uint64) old_nsub * sizeof(ScopeSubChunk), old_idx);
	}
	if (old_idx != NULL && out->reference_reused && (old_blob_off & SIFT_SCOPE_EXTENT_BIT) && raw_len == old_raw_len && nsub == old_nsub)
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
	base_off = out->len;
	sift_scope_write(out, &nsub, sizeof(nsub));
	idx_off = out->len;
	sift_scope_write(out, new_idx, (uint64) nsub * sizeof(ScopeSubChunk));
	cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES), SIFT_SCOPE_CHUNK_BYTES);
	wsubs = pack_slots(nsub, cap, false);
	nthreads = pack_threads(wsubs);
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	raw = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * SIFT_SCOPE_CHUNK_BYTES);
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	slots = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * cap);
	if (nspans > 0)
		planes = palloc((Size) nthreads * SIFT_SCOPE_CHUNK_BYTES);
	subs = palloc((Size) wsubs * sizeof(PackedSub));

	for (uint32 first = 0; first < nsub; first += wsubs)
	{
		const uint64 off = (uint64) first * SIFT_SCOPE_CHUNK_BYTES;
		const uint32 len = (uint32) Min((uint64) wsubs * SIFT_SCOPE_CHUNK_BYTES, raw_len - off);
		PackWindow	w = {
			.raw = raw, .start = start + off, .len = len, .nsub = Min(wsubs, nsub - first),
			.spans = spans, .nspans = nspans,
			.old_idx = old_idx, .old_nsub = old_nsub, .base_sub = first,
			.old_raw_len = old_raw_len, .old_blob_len = old_blob_len,
			.slots = slots, .cap = cap, .planes = planes, .level = level, .subs = subs
		};

		CHECK_FOR_INTERRUPTS();
		par_raw_read(raw_obj, start + off, len, raw);
		pack_window(&w, Min(nthreads, (int) w.nsub));
		CHECK_FOR_INTERRUPTS();
		for (uint32 i = 0; i < w.nsub; i++)
		{
			if (subs[i].reused)
			{
				const uint32 old_packed = subs[i].clen;
				const uint32 old_flags = old_idx[first + i].len & SIFT_SCOPE_SUB_PLANES;

				new_idx[first + i] = emit_sub(out, base_off, old_ctree, old_blob_off + old_idx[first + i].off,
											  NULL, slots + (Size) i * cap, old_packed, old_flags, subs[i].crc);
			}
			else
			{
				const bool	comp = subs[i].clen != 0;
				const uint32 take = comp ? subs[i].clen : subs[i].len;
				const char *src = comp ? slots + (Size) i * cap : raw + (Size) i * SIFT_SCOPE_CHUNK_BYTES;

				new_idx[first + i] = emit_sub(out, base_off, NULL, 0, src, NULL, take,
											  comp && subs[i].planes ? SIFT_SCOPE_SUB_PLANES : 0, subs[i].crc);
			}
		}
	}
	pfree(subs);
	if (planes != NULL) pfree(planes);
	pfree(slots);
	pfree(raw);
	if (old_idx != NULL)
		pfree(old_idx);
	*patch = (ScopeSubIndexPatch) {.idx_off = idx_off, .nsub = nsub, .index = new_idx};
	return out->len - base_off;
}

static uint32
opt_blocks_add(ScopeOptSubEntry **arr, uint32 *cnt, uint32 *cap, uint64 off, uint64 end)
{
	while (off < end)
	{
		const uint32 step = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES * 16, end - off);

		if (*cnt == *cap)
		{
			*cap = *cap == 0 ? 16 : *cap * 2;
			/* check-memory: allow bounded by opt stream restart blocks + tail */
			*arr = *arr == NULL ? palloc(*cap * sizeof(**arr)) : repalloc(*arr, *cap * sizeof(**arr));
		}
		(*arr)[(*cnt)++] = (ScopeOptSubEntry) {.raw_off = off, .raw_len = step};
		off += step;
	}
	return *cnt;
}

uint64
sift_scope_pack_opt_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len,
						 uint32 expect_magic, int level, SiftScopeWrite *out,
						 ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len,
						 uint64 old_raw_off, uint64 old_raw_len,
						 uint64 *new_blob_off, ScopeSubIndexPatch *patch)
{
	SiftScopeOptStreamFooter ft;
	uint64	   *restarts;
	ScopeOptSubEntry *ents = NULL,
			   *old_ents = NULL;
	uint32		cnt = 0,
				cap = 0,
				old_cnt = 0,
				marker = SIFT_SCOPE_OPT_VAR_BIT;
	uint64		base_off;
	char	   *raw_buf = NULL,
			   *comp_buf = NULL;
	Size		raw_cap = 0,
				comp_cap = 0;

	*patch = (ScopeSubIndexPatch) {0};
	*new_blob_off = out->len;
	if (raw_len == 0)
		return 0;
	if (raw_len < sizeof(ft))
		return sift_scope_pack_or_reuse_subs(raw_obj, start, raw_len, NULL, 0, level, out,
											 old_ctree, old_blob_off, old_blob_len, old_raw_off, old_raw_len,
											 new_blob_off, patch);
	par_raw_read(raw_obj, start + raw_len - sizeof(ft), sizeof(ft), &ft);
	if (ft.magic != expect_magic || ft.version != SIFT_OPT_STREAM_VER || ft.nrestarts == 0 ||
		ft.restarts_off > raw_len - sizeof(ft) || (uint64) ft.nrestarts * sizeof(uint64) > raw_len - sizeof(ft) - ft.restarts_off)
		return sift_scope_pack_or_reuse_subs(raw_obj, start, raw_len, NULL, 0, level, out,
											 old_ctree, old_blob_off, old_blob_len, old_raw_off, old_raw_len,
											 new_blob_off, patch);
	restarts = palloc((Size) ft.nrestarts * sizeof(uint64));
	par_raw_read(raw_obj, start + ft.restarts_off, (uint64) ft.nrestarts * sizeof(uint64), restarts);
	for (uint32 b = 0; b < ft.nrestarts; b++)
	{
		const uint64 lo = restarts[b];
		const uint64 hi = b + 1 < ft.nrestarts ? restarts[b + 1] : ft.restarts_off;

		if (lo > hi || hi > ft.restarts_off || (b == 0 && lo != 0))
		{
			pfree(restarts);
			if (ents != NULL)
				pfree(ents);
			return sift_scope_pack_or_reuse_subs(raw_obj, start, raw_len, NULL, 0, level, out,
												 old_ctree, old_blob_off, old_blob_len, old_raw_off, old_raw_len,
												 new_blob_off, patch);
		}
		opt_blocks_add(&ents, &cnt, &cap, lo, hi);
	}
	pfree(restarts);
	opt_blocks_add(&ents, &cnt, &cap, ft.restarts_off, raw_len);

	if (old_ctree != NULL && old_blob_len >= 2 * sizeof(uint32))
	{
		uint32		om = 0,
					oc = 0;

		sift_scope_ctree_packed_read(old_ctree, old_blob_off, sizeof(om), &om);
		if (om == SIFT_SCOPE_OPT_VAR_BIT)
		{
			sift_scope_ctree_packed_read(old_ctree, old_blob_off + old_blob_len - sizeof(oc), sizeof(oc), &oc);
			if (oc > 0 && (uint64) oc * sizeof(ScopeOptSubEntry) + 2 * sizeof(uint32) <= old_blob_len)
			{
				const uint64 oidx = old_blob_off + old_blob_len - sizeof(uint32) - (uint64) oc * sizeof(ScopeOptSubEntry);

				old_ents = palloc((Size) oc * sizeof(ScopeOptSubEntry));
				sift_scope_ctree_packed_read(old_ctree, oidx, (uint64) oc * sizeof(ScopeOptSubEntry), old_ents);
				old_cnt = oc;
			}
		}
	}

	base_off = out->len;
	sift_scope_write(out, &marker, sizeof(marker));
	for (uint32 i = 0; i < cnt; i++)
	{
		const uint32 rlen = ents[i].raw_len;
		uint32		crc;
		bool		reused = false;

		CHECK_FOR_INTERRUPTS();
		if (out->mark_reused != NULL && i < old_cnt && old_ents[i].raw_len == rlen &&
			sift_scpool_same_source(raw_obj, start + ents[i].raw_off, rlen, old_ctree, old_raw_off + old_ents[i].raw_off))
		{
			const uint32 clen = old_ents[i].comp_len & ~SIFT_SCOPE_OPT_RAW_BIT;

			if (old_ents[i].blob_off + clen <= old_blob_len &&
				out->mark_reused(out->arg, old_blob_off + old_ents[i].blob_off, clen, SEC_SCOPE_COW_CHUNK))
			{
				ents[i].crc = old_ents[i].crc; ents[i].blob_off = out->len - base_off;
				ents[i].comp_len = old_ents[i].comp_len; out->len += clen;
				continue;
			}
		}
		if (rlen > raw_cap)
		{
			raw_cap = rlen;
			raw_buf = raw_buf == NULL ? palloc(raw_cap) : repalloc(raw_buf, raw_cap);
		}
		par_raw_read(raw_obj, start + ents[i].raw_off, rlen, raw_buf);
		crc = sift_crc32c(raw_buf, rlen);
		ents[i].crc = crc;
		ents[i].blob_off = out->len - base_off;
		if (i < old_cnt && old_ents[i].raw_len == rlen && old_ents[i].crc == crc)
		{
			const uint32 clen = old_ents[i].comp_len & ~SIFT_SCOPE_OPT_RAW_BIT;

			if (old_ents[i].blob_off + clen <= old_blob_len)
			{
				if (clen > comp_cap)
				{
					comp_cap = clen;
					comp_buf = comp_buf == NULL ? palloc(comp_cap) : repalloc(comp_buf, comp_cap);
				}
				sift_scope_ctree_packed_read(old_ctree, old_blob_off + old_ents[i].blob_off, clen, comp_buf);
				sift_scope_write(out, comp_buf, clen);
				ents[i].comp_len = old_ents[i].comp_len;
				reused = true;
			}
		}
		if (!reused)
		{
			const Size	bound = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, rlen), (Size) rlen);
			Size		clen;

			if (bound > comp_cap)
			{
				comp_cap = bound;
				comp_buf = comp_buf == NULL ? palloc(comp_cap) : repalloc(comp_buf, comp_cap);
			}
			clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, level, raw_buf, rlen, comp_buf, bound);
			if (clen > 0 && clen < (Size) rlen)
			{
				sift_scope_write(out, comp_buf, clen);
				ents[i].comp_len = (uint32) clen;
			}
			else
			{
				sift_scope_write(out, raw_buf, rlen);
				ents[i].comp_len = rlen | SIFT_SCOPE_OPT_RAW_BIT;
			}
		}
		if (out->mark != NULL && out->len > base_off + ents[i].blob_off)
			out->mark(out->arg, base_off + ents[i].blob_off,
					  out->len - (base_off + ents[i].blob_off), SEC_SCOPE_COW_CHUNK);
	}
	sift_scope_write(out, ents, (uint64) cnt * sizeof(ScopeOptSubEntry));
	sift_scope_write(out, &cnt, sizeof(cnt));
	if (raw_buf != NULL) pfree(raw_buf);
	if (comp_buf != NULL) pfree(comp_buf);
	if (old_ents != NULL) pfree(old_ents);
	pfree(ents);
	return out->len - base_off;
}
