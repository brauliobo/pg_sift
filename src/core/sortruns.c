/*
 * core/sortruns.c - sorted runs of fixed-size records on temp files (core/sortruns.h)
 */
#include "postgres.h"

#include "core/cmp.h"
#include "core/sortruns.h"
#include "core/tempfile.h"
#include "core/test_phase.h"
#include "storage/ipc.h"

typedef struct RunWriter
{
	SiftSortRunSet *set;
	BufFile    *file;
	char	   *blk;
	uint32		used;
	uint32		capfence;
	SiftSortRun run;
} RunWriter;

static inline uint64
rec_key(const void *rec)
{
	uint64		k;

	memcpy(&k, rec, sizeof(k));
	return k;
}

static ResourceOwner
srun_resowner(SiftSortRunSet *s)
{
	if (s->resowner == NULL)
		s->resowner = ResourceOwnerCreate(NULL, "sift_sortruns");
	return s->resowner;
}

static void
writer_begin(RunWriter *w, SiftSortRunSet *s)
{
	MemoryContext old = MemoryContextSwitchTo(s->cxt);

	*w = (RunWriter) {.set = s,.file = BufFileCreateTemp(false),.blk = palloc(BLCKSZ),.capfence = 16};
	w->run.fence = palloc(w->capfence * sizeof(uint64));
	MemoryContextSwitchTo(old);
}

static void
writer_flush(RunWriter *w)
{
	memset(w->blk + w->used, 0, BLCKSZ - w->used);
	BufFileWrite(w->file, w->blk, BLCKSZ);
	w->used = 0;
}

static void
writer_put(RunWriter *w, const void *rec)
{
	if (w->used == 0)
	{
		if (w->run.nblocks == w->capfence)
		{
			w->capfence *= 2;
			w->run.fence = repalloc_huge(w->run.fence, w->capfence * sizeof(uint64));
		}
		w->run.fence[w->run.nblocks++] = rec_key(rec);
	}
	memcpy(w->blk + w->used, rec, w->set->recsz);
	w->used += w->set->recsz;
	w->run.n++;
	if (w->used == BLCKSZ)
		writer_flush(w);
}

static SiftSortRun
writer_end(RunWriter *w)
{
	SiftSortRun r;

	if (w->used > 0)
		writer_flush(w);
	/* Flush the dirty BufFile tail now so a later BufFileClose during abort cannot raise temp_file_limit */
	BufFileSeekBlock(w->file, 0);
	pfree(w->blk);
	w->blk = NULL;
	r = w->run;
	r.file = w->file;
	w->file = NULL;
	w->run.fence = NULL;
	return r;
}

static void
close_buffile_quiet(BufFile *f)
{
	if (f == NULL || proc_exit_inprogress)
		return;
	SIFT_PG_TRY_QUIET();
	{
		BufFileClose(f);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}

static void
writer_abort(RunWriter *w)
{
	BufFile    *f = w->file;

	w->file = NULL;
	close_buffile_quiet(f);
	if (w->blk != NULL)
	{
		pfree(w->blk);
		w->blk = NULL;
	}
	if (w->run.fence != NULL)
	{
		pfree(w->run.fence);
		w->run.fence = NULL;
	}
}

static void
run_close(SiftSortRun *r)
{
	BufFile    *f = r->file;
	uint64	   *fence = r->fence;

	r->file = NULL;
	r->fence = NULL;
	close_buffile_quiet(f);
	if (fence != NULL)
		pfree(fence);
}

void
sift_srun_init(SiftSortRunSet *s, MemoryContext cxt, uint32 recsz)
{
	Assert(BLCKSZ % recsz == 0 && recsz >= sizeof(uint64));
	*s = (SiftSortRunSet) {.cxt = cxt,.recsz = recsz};
}

void
sift_srun_cur_init(SiftSortRunCur *c, const SiftSortRun *run, uint32 recsz, MemoryContext cxt)
{
	*c = (SiftSortRunCur) {.run = run,.recsz = recsz,.blkno = -1,.blk = MemoryContextAlloc(cxt, BLCKSZ)};
}

const void *
sift_srun_cur_peek(SiftSortRunCur *c)
{
	uint64		per = BLCKSZ / c->recsz;
	int64		b = (int64) (c->pos / per);

	if (c->pos >= c->run->n)
		return NULL;
	if (b != c->blkno)
	{
		BufFileSeekBlock(c->run->file, b);
		BufFileReadExact(c->run->file, c->blk, BLCKSZ);
		c->blkno = b;
	}
	return c->blk + (c->pos % per) * c->recsz;
}

void
sift_srun_cur_next(SiftSortRunCur *c)
{
	c->pos++;
}

const void *
sift_srun_cur_chunk(SiftSortRunCur *c, uint32 *n)
{
	const void *rec = sift_srun_cur_peek(c);
	uint64		per = BLCKSZ / c->recsz;

	if (rec == NULL)
		return NULL;
	*n = Min(per - c->pos % per, c->run->n - c->pos);
	c->pos += *n;
	return rec;
}

/* The two newest runs as one: a stable merge, the older one first for equal keys */
static void
merge_last(SiftSortRunSet *s)
{
	SiftSortRun *a = &s->runs[s->nruns - 2],
			   *b = &s->runs[s->nruns - 1];
	SiftSortRunCur ca,
				cb;
	RunWriter	w = {0};
	SiftSortRun	out = {0};
	const void *ra,
			   *rb;
	MemoryContext caller_cx = CurrentMemoryContext;
	ResourceOwner old_owner = CurrentResourceOwner;

	sift_srun_cur_init(&ca, a, s->recsz, s->cxt);
	sift_srun_cur_init(&cb, b, s->recsz, s->cxt);
	PG_TRY();
	{
		CurrentResourceOwner = srun_resowner(s);
		writer_begin(&w, s);
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_SRUN_MERGE);
#endif
		for (ra = sift_srun_cur_peek(&ca), rb = sift_srun_cur_peek(&cb); ra != NULL || rb != NULL;)
		{
			if (rb == NULL || (ra != NULL && rec_key(ra) <= rec_key(rb)))
			{
				writer_put(&w, ra);
				sift_srun_cur_next(&ca);
				ra = sift_srun_cur_peek(&ca);
			}
			else
			{
				writer_put(&w, rb);
				sift_srun_cur_next(&cb);
				rb = sift_srun_cur_peek(&cb);
			}
			CHECK_FOR_INTERRUPTS();
		}
		out = writer_end(&w);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(caller_cx);

		CurrentResourceOwner = old_owner;
		writer_abort(&w);
		pfree(ca.blk);
		pfree(cb.blk);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	CurrentResourceOwner = old_owner;
	pfree(ca.blk);
	pfree(cb.blk);
	run_close(a);
	run_close(b);
	*a = out;
	s->nruns--;
}

void
sift_srun_add(SiftSortRunSet *s, const void *recs, uint64 n)
{
	RunWriter	w = {0};
	SiftSortRun	out = {0};
	MemoryContext caller_cx = CurrentMemoryContext;
	ResourceOwner old_owner = CurrentResourceOwner;

	if (n == 0)
		return;
	if (s->nruns == s->capruns)
	{
		s->capruns = Max(8, s->capruns * 2);
		SIFT_REGROW_HUGE_IN(s->cxt, s->runs, s->capruns * sizeof(SiftSortRun));
	}
	PG_TRY();
	{
		CurrentResourceOwner = srun_resowner(s);
		writer_begin(&w, s);
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_SRUN_WRITE);
#endif
		for (uint64 i = 0; i < n; i++)
			writer_put(&w, (const char *) recs + i * s->recsz);
		out = writer_end(&w);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(caller_cx);

		CurrentResourceOwner = old_owner;
		writer_abort(&w);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	CurrentResourceOwner = old_owner;
	s->runs[s->nruns++] = out;
	while (s->nruns >= 2 && s->runs[s->nruns - 2].n <= 2 * s->runs[s->nruns - 1].n)
		merge_last(s);
}

void
sift_srun_reset(SiftSortRunSet *s)
{
	uint32		n = s->nruns;
	ResourceOwner owner = s->resowner;

	s->nruns = 0;
	s->resowner = NULL;
	for (uint32 i = 0; i < n; i++)
		run_close(&s->runs[i]);
	if (owner != NULL && !proc_exit_inprogress)
	{
		ResourceOwnerRelease(owner, RESOURCE_RELEASE_BEFORE_LOCKS, false, true);
		ResourceOwnerRelease(owner, RESOURCE_RELEASE_LOCKS, false, true);
		ResourceOwnerRelease(owner, RESOURCE_RELEASE_AFTER_LOCKS, false, true);
		ResourceOwnerDelete(owner);
	}
}

/* The first block that can hold a key >= lo: the last whose first key is below it */
static uint32
run_start_block(const SiftSortRun *r, uint64 lo)
{
	uint32		l = 0,
				h = r->nblocks;

	SIFT_BISECT(uint32, mid, l, h, r->fence[mid] < lo);
	return l > 0 ? l - 1 : 0;
}

void
sift_srun_cur_seek(SiftSortRunCur *c, const SiftSortRun *run, uint64 lo)
{
	c->run = run;
	c->pos = (uint64) run_start_block(run, lo) * (BLCKSZ / c->recsz);
	c->blkno = -1;
}

void
sift_srun_range(const SiftSortRunSet *s, uint64 lo, uint64 hi, void **out, uint32 *n, uint32 *cap)
{
	for (uint32 i = 0; i < s->nruns; i++)
	{
		const SiftSortRun *r = &s->runs[i];
		SiftSortRunCur	c;
		const void *rec;

		if (r->n == 0 || r->fence[0] > hi)
			continue;
		sift_srun_cur_init(&c, r, s->recsz, s->cxt);
		sift_srun_cur_seek(&c, r, lo);
		for (rec = sift_srun_cur_peek(&c); rec != NULL && rec_key(rec) <= hi; rec = sift_srun_cur_peek(&c))
		{
			if (rec_key(rec) >= lo)
			{
				if (*n == *cap)
				{
					*cap = Max(16, *cap * 2);
					*out = *out ? repalloc_huge(*out, (Size) *cap * s->recsz) : MemoryContextAlloc(s->cxt, (Size) *cap * s->recsz);
				}
				memcpy((char *) *out + (Size) *n * s->recsz, rec, s->recsz);
				(*n)++;
			}
			sift_srun_cur_next(&c);
		}
		pfree(c.blk);
	}
}
