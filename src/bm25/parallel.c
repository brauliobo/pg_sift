/*
 * bm25/parallel.c - work distribution and threshold sharing of a parallel
 * Sift BM25 Search (bm25/parallel.h).
 */
#include "core/host.h"

#include <math.h>

#include "bm25/parallel.h"

/* Superblocks or units per claim: small enough that every participant gets several, at most this */
#define MORSEL_MAX		16
#define MORSELS_PER_PARTICIPANT	4

static uint32
morsel_size(int64 n, int nparticipants)
{
	return Max(1, Min(MORSEL_MAX, n / ((int64) MORSELS_PER_PARTICIPANT * nparticipants)));
}

Size
sift_par_estimate(int nworkers)
{
	return add_size(offsetof(SiftParShared, slot), mul_size(nworkers + 1, sizeof(SiftParSlot)));
}

void
sift_par_init(SiftParShared *sh, int nworkers, uint32 nsb)
{
	sh->nplanned = nworkers + 1;
	sh->nslots = nworkers + 1;
	sh->nsb = nsb;
	sh->morsel = morsel_size(nsb, sh->nplanned);
	pg_atomic_init_u64(&sh->next, 0);
	sift_bound_init(&sh->theta, sift_bound_key_f32(-INFINITY));
	pg_atomic_init_u32(&sh->filter_state, SIFT_PAR_FILTER_NONE);
	ConditionVariableInit(&sh->filter_cv);
	sh->filter_bm = InvalidDsaPointer;
	SpinLockInit(&sh->mutex);
	sh->nattached = sh->nfinished = 0;
	sh->emitter_taken = sh->wbuf_taken = sh->stream_done = false;
	ConditionVariableInit(&sh->stream_cv);
	pg_atomic_init_u32(&sh->units_state, SIFT_PAR_FILTER_NONE);
	ConditionVariableInit(&sh->units_cv);
	sh->units = InvalidDsaPointer;
	sh->units_n = 0;
	sh->bind = InvalidDsaPointer;
	sh->bind_len = 0;
	memset(sh->slot, 0, sh->nslots * sizeof(SiftParSlot));
}

/* A rescan: what the previous run left in the area goes, the counters start again */
void
sift_par_reinit(SiftParShared *sh, dsa_area *area, int nworkers, uint32 nsb)
{
	for (int i = 0; i < sh->nslots; i++)
		if (DsaPointerIsValid(sh->slot[i].hits))
			dsa_free(area, sh->slot[i].hits);
	if (DsaPointerIsValid(sh->bind))
		dsa_free(area, sh->bind);
	if (DsaPointerIsValid(sh->filter_bm))
		dsa_free(area, sh->filter_bm);
	if (DsaPointerIsValid(sh->units))
		dsa_free(area, sh->units);
	sift_par_init(sh, nworkers, nsb);
}

void
sift_par_set_bind(SiftParShared *sh, dsa_area *area, const void *data, Size len)
{
	sh->bind = dsa_allocate_extended(area, len, DSA_ALLOC_HUGE);
	sh->bind_len = len;
	memcpy(dsa_get_address(area, sh->bind), data, len);
}

const void *
sift_par_get_bind(const SiftPar *par, Size *len)
{
	*len = par->sh->bind_len;
	return DsaPointerIsValid(par->sh->bind) ? dsa_get_address(par->area, par->sh->bind) : NULL;
}

/* A participant that attaches once the emitter took the result is late: it gets no slot, and nattached stays what the emitter collects */
#define LATE	(-1)

void
sift_par_attach(SiftPar *par)
{
	SiftParShared *sh = par->sh;

	SpinLockAcquire(&sh->mutex);
	par->slot = sh->emitter_taken ? LATE : sh->nattached++;
	SpinLockRelease(&sh->mutex);
	SIFT_INVARIANT(par->slot < sh->nslots, "sift: more parallel participants than planned");
}

bool
sift_par_next_range(void *arg, uint32 *lo, uint32 *hi)
{
	SiftParShared *sh = ((SiftPar *) arg)->sh;
	uint64		m = pg_atomic_fetch_add_u64(&sh->next, 1);

	if (m * sh->morsel >= sh->nsb)
		return false;
	*lo = m * sh->morsel;
	*hi = Min(*lo + sh->morsel, sh->nsb);
	return true;
}

bool
sift_par_units_claim(SiftPar *par)
{
	uint32		none = SIFT_PAR_FILTER_NONE;

	return pg_atomic_compare_exchange_u32(&par->sh->units_state, &none, SIFT_PAR_FILTER_BUILDING);
}

void *
sift_par_units_grow(SiftPar *par, int64 ncur, int64 ncap, Size width)
{
	SiftParShared *sh = par->sh;
	dsa_pointer dp = dsa_allocate_extended(par->area, (Size) ncap * width, DSA_ALLOC_HUGE);
	void	   *dst = dsa_get_address(par->area, dp);

	if (DsaPointerIsValid(sh->units))
	{
		if (ncur > 0)
			memcpy(dst, dsa_get_address(par->area, sh->units), (Size) ncur * width);
		dsa_free(par->area, sh->units);
	}
	sh->units = dp;
	return dst;
}

void
sift_par_units_publish(SiftPar *par, int64 nunit)
{
	SiftParShared *sh = par->sh;

	sh->units_n = nunit;
	pg_atomic_write_membarrier_u32(&sh->units_state, SIFT_PAR_FILTER_READY);
	ConditionVariableBroadcast(&sh->units_cv);
}

void *
sift_par_units_attach(SiftPar *par, int64 *nunit)
{
	SiftParShared *sh = par->sh;

	ConditionVariablePrepareToSleep(&sh->units_cv);
	while (pg_atomic_read_membarrier_u32(&sh->units_state) != SIFT_PAR_FILTER_READY)
		ConditionVariableSleep(&sh->units_cv, WAIT_EVENT_PARALLEL_FINISH);
	ConditionVariableCancelSleep();
	*nunit = sh->units_n;
	return sh->units_n > 0 ? dsa_get_address(par->area, sh->units) : NULL;
}

bool
sift_par_next_units(SiftPar *par, int64 nunit, int64 *lo, int64 *hi)
{
	SiftParShared *sh = par->sh;
	uint32		size = morsel_size(nunit, sh->nplanned);
	uint64		m;

	if (par->slot == LATE)
		return false;
	m = pg_atomic_fetch_add_u64(&sh->next, 1);
	if (m * size >= nunit)
		return false;
	*lo = m * size;
	*hi = Min(*lo + size, nunit);
	return true;
}

bool
sift_par_next_task(SiftPar *par, int64 ntasks, int64 *task)
{
	uint64		m;

	if (par->slot == LATE)
		return false;
	m = pg_atomic_fetch_add_u64(&par->sh->next, 1);
	if ((int64) m >= ntasks)
		return false;
	*task = (int64) m;
	return true;
}

int64
sift_par_units_claimed(const SiftPar *par, int64 nunit)
{
	return Min(pg_atomic_read_u64(&par->sh->next) * morsel_size(nunit, par->sh->nplanned), nunit);
}

bool
sift_par_claim_wbuf(SiftPar *par)
{
	SiftParShared *sh = par->sh;
	bool		mine;

	SpinLockAcquire(&sh->mutex);
	mine = !sh->wbuf_taken;
	sh->wbuf_taken = true;
	SpinLockRelease(&sh->mutex);
	return mine;
}

/* The filter in the area: this header, the SiftFilterSB of each superblock, then the offset mask rows */
typedef struct SiftParFilterHdr
{
	int64		nsb;
	int64		nrow;
	int64		exact_pages;
	int64		lossy_pages;
	int64		tuples;
} SiftParFilterHdr;

StaticAssertDecl(sizeof(SiftParFilterHdr) % MAXIMUM_ALIGNOF == 0 && sizeof(SiftFilterSB) % MAXIMUM_ALIGNOF == 0,
				 "the arrays of a published filter must stay aligned");

bool
sift_par_filter_claim(SiftPar *par)
{
	uint32		none = SIFT_PAR_FILTER_NONE;

	return pg_atomic_compare_exchange_u32(&par->sh->filter_state, &none, SIFT_PAR_FILTER_BUILDING);
}

void
sift_par_filter_publish(SiftPar *par, const SiftFilter *f)
{
	SiftParShared *sh = par->sh;
	Size		sbbytes = (Size) f->nsb * sizeof(SiftFilterSB),
				rowbytes = (Size) f->nrow * sizeof(f->row[0]);
	char	   *dst;
	SiftParFilterHdr hdr = {f->nsb, f->nrow, f->exact_pages, f->lossy_pages, f->tuples};

	sh->filter_bm = dsa_allocate_extended(par->area, sizeof(hdr) + sbbytes + rowbytes, DSA_ALLOC_HUGE);
	dst = dsa_get_address(par->area, sh->filter_bm);
	memcpy(dst, &hdr, sizeof(hdr));
	memcpy(dst + sizeof(hdr), f->sb, sbbytes);
	memcpy(dst + sizeof(hdr) + sbbytes, f->row, rowbytes);
	pg_atomic_write_membarrier_u32(&sh->filter_state, SIFT_PAR_FILTER_READY);
	ConditionVariableBroadcast(&sh->filter_cv);
}

SiftFilter *
sift_par_filter_attach(SiftPar *par, MemoryContext mcxt)
{
	SiftParShared *sh = par->sh;
	SiftFilter *f = MemoryContextAllocZero(mcxt, sizeof(SiftFilter));
	const SiftParFilterHdr *hdr;

	ConditionVariablePrepareToSleep(&sh->filter_cv);
	while (pg_atomic_read_membarrier_u32(&sh->filter_state) != SIFT_PAR_FILTER_READY)
		ConditionVariableSleep(&sh->filter_cv, WAIT_EVENT_PARALLEL_FINISH);
	ConditionVariableCancelSleep();
	hdr = dsa_get_address(par->area, sh->filter_bm);
	f->sb = (SiftFilterSB *) (hdr + 1);
	f->nsb = hdr->nsb;
	f->row = (uint64 (*)[SIFT_OFFMASK_WORDS]) (f->sb + hdr->nsb);
	f->nrow = hdr->nrow;
	f->exact_pages = hdr->exact_pages;
	f->lossy_pages = hdr->lossy_pages;
	f->tuples = hdr->tuples;
	f->capsb = hdr->nsb;
	f->caprow = hdr->nrow;
	return f;
}

float4
sift_par_theta(const SiftPar *par)
{
	return sift_bound_f32(sift_bound_load(&par->sh->theta));
}

void
sift_par_raise_theta(SiftPar *par, float4 theta)
{
	if (theta > sift_par_theta(par))
		sift_bound_raise(&par->sh->theta, sift_bound_key_f32(theta));
}

void
sift_par_publish(SiftPar *par, const SiftParHit *hits, int64 n)
{
	SiftParSlot *slot;

	if (par->slot == LATE)
		return;
	slot = &par->sh->slot[par->slot];
	if (n > 0)
	{
		slot->hits = dsa_allocate_extended(par->area, n * sizeof(SiftParHit), DSA_ALLOC_HUGE);
		memcpy(dsa_get_address(par->area, slot->hits), hits, n * sizeof(SiftParHit));
	}
	slot->nhits = n;
}

/* The finishing participant that finds all attached ones finished emits; a late one never does */
bool
sift_par_finish(SiftPar *par)
{
	SiftParShared *sh = par->sh;
	bool		last;

	if (par->slot == LATE)
		return false;
	SpinLockAcquire(&sh->mutex);
	sh->nfinished++;
	last = sh->nfinished == sh->nattached && !sh->emitter_taken;
	sh->emitter_taken |= last;
	SpinLockRelease(&sh->mutex);
	return last;
}

SiftParHit *
sift_par_collect(SiftPar *par, int64 *n)
{
	SiftParShared *sh = par->sh;
	SiftParHit *all;
	int64		total = 0;
	int			natt = sh->nattached;

	for (int i = 0; i < natt; i++)
		total += sh->slot[i].nhits;
	all = palloc_extended(Max(total, 1) * sizeof(SiftParHit), MCXT_ALLOC_HUGE);
	total = 0;
	for (int i = 0; i < natt; i++)
		if (sh->slot[i].nhits > 0)
		{
			memcpy(all + total, dsa_get_address(par->area, sh->slot[i].hits), sh->slot[i].nhits * sizeof(SiftParHit));
			total += sh->slot[i].nhits;
		}
	*n = total;
	return all;
}

bool
sift_par_stream_finish(SiftPar *par, SiftParNextFn next, void *arg)
{
	SiftParShared *sh = par->sh;
	SiftParSlot *slot;
	SiftParHit *buf;
	bool		last;

	if (par->slot == LATE)
		return false;
	slot = &sh->slot[par->slot];
	SpinLockAcquire(&sh->mutex);
	sh->nfinished++;
	last = sh->nfinished == sh->nattached && !sh->emitter_taken;
	sh->emitter_taken |= last;
	slot->streaming = !last;
	slot->ready = false;
	slot->eof = last;
	SpinLockRelease(&sh->mutex);
	if (last)
		return true;
	slot->hits = dsa_allocate_extended(par->area, SIFT_PAR_STREAM_CHUNK * sizeof(SiftParHit), DSA_ALLOC_HUGE);
	buf = dsa_get_address(par->area, slot->hits);
	for (;;)
	{
		bool		done;
		int			n;

		SpinLockAcquire(&sh->mutex);
		done = sh->stream_done;
		SpinLockRelease(&sh->mutex);
		if (done)
		{
			SpinLockAcquire(&sh->mutex);
			slot->eof = true;
			slot->ready = false;
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&sh->stream_cv);
			break;
		}
		n = next(arg, buf, SIFT_PAR_STREAM_CHUNK);
		SpinLockAcquire(&sh->mutex);
		if (sh->stream_done)
		{
			slot->eof = true;
			slot->ready = false;
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&sh->stream_cv);
			break;
		}
		slot->nhits = n;
		slot->ready = n > 0;
		slot->eof = n == 0;
		SpinLockRelease(&sh->mutex);
		ConditionVariableBroadcast(&sh->stream_cv);
		if (n == 0)
			break;
		ConditionVariablePrepareToSleep(&sh->stream_cv);
		for (;;)
		{
			bool		consumed;

			SpinLockAcquire(&sh->mutex);
			consumed = !slot->ready || sh->stream_done;
			SpinLockRelease(&sh->mutex);
			if (consumed)
				break;
			ConditionVariableSleep(&sh->stream_cv, WAIT_EVENT_PARALLEL_FINISH);
		}
		ConditionVariableCancelSleep();
	}
	return false;
}

bool
sift_par_needs_stream(const SiftPar *par, int64 max_hits)
{
	const SiftParShared *sh = par->sh;
	int64		total = 0;

	for (int i = 0; i < sh->nattached; i++)
	{
		if (sh->slot[i].streaming)
			return true;
		total += sh->slot[i].nhits;
	}
	return total > max_hits;
}

typedef struct ParMergeSrc
{
	int			kind;			/* 0: self, 1: streaming slot, 2: static slot */
	int			slot;
	const SiftParHit *buf;
	int64		pos;
	int64		n;
} ParMergeSrc;

static bool
par_src_refill(SiftPar *par, ParMergeSrc *src, SiftParNextFn self_next, void *self_arg, SiftParHit *self_buf)
{
	SiftParShared *sh = par->sh;

	if (src->pos < src->n)
		return true;
	if (src->kind == 0)
	{
		src->n = self_next(self_arg, self_buf, SIFT_PAR_STREAM_CHUNK);
		src->buf = self_buf;
		src->pos = 0;
		return src->n > 0;
	}
	if (src->kind == 2)
		return false;
	{
		SiftParSlot *slot = &sh->slot[src->slot];

		if (src->n > 0)
		{
			SpinLockAcquire(&sh->mutex);
			slot->ready = false;
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&sh->stream_cv);
			src->n = 0;
		}
		ConditionVariablePrepareToSleep(&sh->stream_cv);
		for (;;)
		{
			bool		ready,
						eof;

			SpinLockAcquire(&sh->mutex);
			ready = slot->ready;
			eof = slot->eof;
			SpinLockRelease(&sh->mutex);
			if (ready || eof)
				break;
			ConditionVariableSleep(&sh->stream_cv, WAIT_EVENT_PARALLEL_FINISH);
		}
		ConditionVariableCancelSleep();
		if (!slot->ready)
			return false;
		src->buf = dsa_get_address(par->area, slot->hits);
		src->n = slot->nhits;
		src->pos = 0;
		return src->n > 0;
	}
}

static void
par_heap_down(int *h, int nh, int i, const ParMergeSrc *src)
{
	int			x = h[i];

	for (int c; (c = 2 * i + 1) < nh; i = c)
	{
		if (c + 1 < nh && sift_par_hit_cmp(&src[h[c + 1]].buf[src[h[c + 1]].pos],
										   &src[h[c]].buf[src[h[c]].pos]) < 0)
			c++;
		if (sift_par_hit_cmp(&src[h[c]].buf[src[h[c]].pos], &src[x].buf[src[x].pos]) >= 0)
			break;
		h[i] = h[c];
	}
	h[i] = x;
}

void
sift_par_merge_stream(SiftPar *par, SiftParNextFn self_next, void *self_arg,
					  SiftParEmitFn emit, void *emit_arg)
{
	SiftParShared *sh = par->sh;
	int			natt = sh->nattached,
				nh = 0;
	ParMergeSrc *src = palloc0(Max(natt, 1) * sizeof(ParMergeSrc));
	int		   *heap = palloc(Max(natt, 1) * sizeof(int));
	SiftParHit *self_buf = self_next ? palloc(SIFT_PAR_STREAM_CHUNK * sizeof(SiftParHit)) : NULL;

	for (int i = 0; i < natt; i++)
	{
		src[i].slot = i;
		if (i == par->slot && self_next)
			src[i].kind = 0;
		else if (sh->slot[i].streaming)
			src[i].kind = 1;
		else
		{
			src[i].kind = 2;
			src[i].n = sh->slot[i].nhits;
			src[i].buf = src[i].n > 0 ? dsa_get_address(par->area, sh->slot[i].hits) : NULL;
		}
		if (par_src_refill(par, &src[i], self_next, self_arg, self_buf))
			heap[nh++] = i;
	}
	for (int i = nh / 2 - 1; i >= 0; i--)
		par_heap_down(heap, nh, i, src);
	while (nh > 0)
	{
		int			top = heap[0];
		SiftParHit	h = src[top].buf[src[top].pos++];

		if (!emit(emit_arg, &h))
			break;
		if (!par_src_refill(par, &src[top], self_next, self_arg, self_buf))
			heap[0] = heap[--nh];
		if (nh > 0)
			par_heap_down(heap, nh, 0, src);
	}
	SpinLockAcquire(&sh->mutex);
	sh->stream_done = true;
	SpinLockRelease(&sh->mutex);
	ConditionVariableBroadcast(&sh->stream_cv);
	if (self_buf)
		pfree(self_buf);
	pfree(heap);
	pfree(src);
}
