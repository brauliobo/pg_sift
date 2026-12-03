/*
 * col/f2/scope/pack_par.c - the cold stream of a summary packed on the compute threads of the backend (core/par/pool.h): a window of raw sub-chunks is read by the backend's thread, each
 * thread claims sub-chunks of it, transposes them by the plane spans and compresses them with zstd into a slot of its own, and the backend appends the slots in order. The blob is the one
 * a single thread writes, byte for byte: what a thread does to a sub-chunk depends on its bytes only.
 */
#include "postgres.h"

#include <stdatomic.h>

#include "miscadmin.h"

#include "col/compress.h"
#include "col/f2/scope/chunk_tree.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/par/pool.h"

#define SIFT_SCOPE_PACK_WINDOW_MAX	((Size) 64 << 20)

/* A sub-chunk as a thread left it: its compressed bytes are in its slot when clen is not 0 */
typedef struct PackedSub
{
	uint32		len;
	uint32		clen;
	uint32		crc;
	bool		planes;
} PackedSub;

typedef struct PackWindow
{
	const char *raw;			/* the raw bytes of the window */
	uint64		start;			/* the offset of raw[0] in the object, which the plane spans are of */
	uint32		len;
	uint32		nsub;
	const ScopePlaneSpan *spans;
	uint32		nspans;
	char	   *slots;			/* nsub slots of cap bytes */
	Size		cap;
	char	   *planes;			/* a sub-chunk of scratch for each thread */
	int			level;
	PackedSub  *subs;
	atomic_uint next;
	atomic_bool stop;
} PackWindow;

static void
pack_one(PackWindow *w, int thread, uint32 i)
{
	const uint32 off = i * SIFT_SCOPE_CHUNK_BYTES,
				len = Min(SIFT_SCOPE_CHUNK_BYTES, w->len - off);
	const char *raw = w->raw + off;
	char	   *planes = w->planes + (Size) thread * SIFT_SCOPE_CHUNK_BYTES;
	const bool	transposed = w->nspans > 0 && sift_scope_chunk_planes(planes, raw, w->start + off, len, w->spans, w->nspans, true);
	const Size	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, w->level, transposed ? planes : raw, len, w->slots + (Size) i * w->cap, w->cap);

	w->subs[i] = (PackedSub) {.len = len,.clen = clen > 0 && clen < len ? (uint32) clen : 0,.crc = sift_crc32c(raw, len),.planes = transposed};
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

	while (!atomic_load_explicit(&w->stop, memory_order_relaxed))
	{
		uint32		i;

		if (thread == 0 && (QueryCancelPending || ProcDiePending))
		{
			pack_stop(w);
			return;
		}
		i = atomic_fetch_add_explicit(&w->next, 1, memory_order_relaxed);
		if (i >= w->nsub)
			return;
		pack_one(w, thread, i);
	}
}

/* The threads a window is packed on: the backend's and the maintenance workers it may have, as many as the window has sub-chunks */
static int
pack_threads(uint32 nsub)
{
	if (!sift_par_pool_usable() || sift_par_pool_busy() || nsub < 2)
		return 1;
	return Max(1, Min(Min(max_parallel_maintenance_workers + 1, SIFT_PAR_MAX_THREADS), (int) nsub));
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
		sift_par_pool_wait();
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
	uint32		per_window,
				wsubs;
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
	nthreads = pack_threads(nsub);
	per_window = (uint32) Max((Size) nthreads,
							  Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 8), SIFT_SCOPE_PACK_WINDOW_MAX) /
							  (2 * SIFT_SCOPE_CHUNK_BYTES + cap));
	wsubs = Min(Max(nsub, 1), per_window);
	index = palloc0((Size) Max(nsub, 1) * sizeof(ScopeSubChunk));
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	raw = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * SIFT_SCOPE_CHUNK_BYTES);
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	slots = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * cap);
	/* check-memory: allow a sub-chunk of scratch for each thread */
	planes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nthreads * SIFT_SCOPE_CHUNK_BYTES);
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
	pfree(subs);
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
