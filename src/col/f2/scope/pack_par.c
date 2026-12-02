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
	PackedSub  *subs;
	atomic_uint next;
	atomic_bool stop;
} PackWindow;

static void
pack_one(PackWindow *w, int thread, uint32 i)
{
	const uint32 off = i * SIFT_SCOPE_COLD_CHUNK_BYTES,
				len = Min(SIFT_SCOPE_COLD_CHUNK_BYTES, w->len - off);
	const char *raw = w->raw + off;
	char	   *planes = w->planes + (Size) thread * SIFT_SCOPE_COLD_CHUNK_BYTES;
	const bool	transposed = w->nspans > 0 && sift_scope_chunk_planes(planes, raw, (uint32) (w->start + off), len, w->spans, w->nspans, true);
	const Size	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_PACK_LEVEL, transposed ? planes : raw, len, w->slots + (Size) i * w->cap, w->cap);

	w->subs[i] = (PackedSub) {.len = len,.clen = clen > 0 && clen < len ? (uint32) clen : 0,.crc = sift_crc32c(raw, len),.planes = transposed};
}

static void
pack_loop(int thread, void *arg)
{
	PackWindow *w = arg;

	while (!atomic_load_explicit(&w->stop, memory_order_relaxed))
	{
		const uint32 i = atomic_fetch_add_explicit(&w->next, 1, memory_order_relaxed);

		if (i >= w->nsub)
			return;
		pack_one(w, thread, i);
	}
}

static void
pack_stop(void *arg)
{
	atomic_store_explicit(&((PackWindow *) arg)->stop, true, memory_order_relaxed);
}

/* The threads a window is packed on: the backend's and the maintenance workers it may have, as many as the window has sub-chunks */
static int
pack_threads(uint32 nsub)
{
	if (!sift_par_pool_usable() || nsub < 2)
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

void
sift_scope_pack_subs(const SiftScopeSection *raw_obj, uint64 start, uint32 raw_len, const ScopePlaneSpan *spans, uint32 nspans, StringInfo out, uint32 *raw_crc_out)
{
	const uint32 nsub = raw_len == 0 ? 0 : (raw_len + SIFT_SCOPE_COLD_CHUNK_BYTES - 1) / SIFT_SCOPE_COLD_CHUNK_BYTES;
	const Size	cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_COLD_CHUNK_BYTES), SIFT_SCOPE_COLD_CHUNK_BYTES);
	const int	nthreads = pack_threads(nsub);
	const uint32 per_window = (uint32) Max((Size) nthreads, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 8) / (2 * SIFT_SCOPE_COLD_CHUNK_BYTES + cap));
	const uint32 wsubs = Min(Max(nsub, 1), per_window);
	ColdSubChunk *index = palloc0(Max(nsub, 1) * sizeof(ColdSubChunk));
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	char	   *raw = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * SIFT_SCOPE_COLD_CHUNK_BYTES);
	/* check-memory: allow one window of sub-chunks, bounded by an eighth of the maintenance memory */
	char	   *slots = MemoryContextAllocHuge(CurrentMemoryContext, (Size) wsubs * cap);
	/* check-memory: allow a sub-chunk of scratch for each thread */
	char	   *planes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nthreads * SIFT_SCOPE_COLD_CHUNK_BYTES);
	PackedSub  *subs = palloc(wsubs * sizeof(PackedSub));
	uint32		idx_off;
	pg_crc32c	full_crc;

	INIT_CRC32C(full_crc);
	initStringInfo(out);
	appendBinaryStringInfo(out, (char *) &nsub, sizeof(nsub));
	idx_off = out->len;
	appendBinaryStringInfo(out, (char *) index, nsub * sizeof(ColdSubChunk));
	for (uint32 first = 0; first < nsub; first += wsubs)
	{
		const uint32 off = first * SIFT_SCOPE_COLD_CHUNK_BYTES,
					len = Min((uint64) wsubs * SIFT_SCOPE_COLD_CHUNK_BYTES, (uint64) raw_len - off);
		PackWindow	w = {.raw = raw,.start = start + off,.len = len,.nsub = Min(wsubs, nsub - first),.spans = spans,.nspans = nspans,.slots = slots,.cap = cap,.planes = planes,.subs = subs};

		CHECK_FOR_INTERRUPTS();
		if (raw_obj->p != NULL)
			memcpy(raw, raw_obj->p + start + off, len);
		else
			raw_obj->read(raw_obj->arg, raw_obj->off + start + off, len, raw);
		COMP_CRC32C(full_crc, raw, len);
		pack_window(&w, Min(nthreads, (int) w.nsub));
		for (uint32 i = 0; i < w.nsub; i++)
		{
			const bool	compressed = subs[i].clen != 0;

			index[first + i] = (ColdSubChunk) {.off = out->len,.len = (compressed ? subs[i].clen : subs[i].len) | (compressed && subs[i].planes ? SIFT_COLD_SUB_PLANES : 0),.crc = subs[i].crc};
			appendBinaryStringInfo(out, compressed ? slots + (Size) i * cap : raw + (Size) i * SIFT_SCOPE_COLD_CHUNK_BYTES, (int) (compressed ? subs[i].clen : subs[i].len));
		}
	}
	FIN_CRC32C(full_crc);
	if (raw_crc_out != NULL)
		*raw_crc_out = full_crc;
	if (nsub > 0)
		memcpy(out->data + idx_off, index, nsub * sizeof(ColdSubChunk));
	pfree(subs);
	pfree(planes);
	pfree(slots);
	pfree(raw);
	pfree(index);
}
