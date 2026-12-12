/*
 * bm25/runs/cuts.c - the cuts of the terms of a set of runs
 * the samples of the runs and the choice of the cuts
 * the write of one range of them
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/cmp.h"
#include "bm25/runs/int.h"
#include "core/memtrack.h"

bool
sift_runs_splittable(SiftRun **runs, int nruns)
{
	for (int i = 0; i < nruns; i++)
		if (runs[i]->trailer == 0 || runs[i]->fileset == NULL)
			return false;
	return true;
}

static int
sample_cmp(const void *a, const void *b)
{
	const RunSample *x = a,
			   *y = b;

	return sift_term_cmp(x->term, x->len, y->term, y->len);
}

/* The cuts, in term order, that split the volume of the samples into about target parts, none under min_bytes; the samples are sorted here */
int
runs_choose_cuts(RunSample *all, int nall, uint64 min_bytes, int target, SiftTermCut *cuts)
{
	uint64		total = 0,
				acc = 0;
	int			ncuts = 0,
				nranges;

	for (int i = 0; i < nall; i++)
		total += all[i].vol;
	nranges = (int) Min((uint64) target, Min(total / Max(min_bytes, 1), (uint64) nall));
	if (nranges < 2)
		return 0;
	qsort(all, nall, sizeof(RunSample), sample_cmp);
	for (int i = 0; i < nall && ncuts < nranges - 1; acc += all[i++].vol)
	{
		if (acc * nranges < total * (uint64) (ncuts + 1) || (ncuts > 0 && sift_term_cmp(all[i].term, all[i].len, cuts[ncuts - 1].term, cuts[ncuts - 1].len) <= 0))
			continue;
		cuts[ncuts].len = all[i].len;
		memcpy(cuts[ncuts].term, all[i].term, all[i].len);
		ncuts++;
	}
	return ncuts;
}

typedef struct SampleCursor
{
	RunIO		io;
	SiftTermCut head;
	uint64		left;
	uint64		end;
	uint64		physical;
	uint64		logical;
	uint8		window[2048];
} SampleCursor;

/* Resident runs already have independent cursors. Pool file trailers so only one file buffer survives the copy. */
static void
open_samples(SampleCursor *cur, SiftRun *run, SiftSpool *pool, SiftRunPlan *plan)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, open_samples_visits, count));
	RunIO	   *io = &cur->io;
	SiftSpool  *sp = runs_run_open(run);

	io->buf = cur->window;
	io->cap = sizeof(cur->window);
	sift_spool_seek(sp, run->trailer);
	if (!sift_spool_spilled(sp))
	{
		io->spool = sp;
		io->phys_off = run->trailer;
		return;
	}
	io->spool = pool;
	io->phys_off = sift_spool_len(pool);
	for (uint64 left = run->storage.len - run->trailer; left > 0;)
	{
		Size		n = Min(left, sizeof(cur->window));

		sift_spool_read(sp, cur->window, n);
		sift_spool_write(pool, cur->window, n);
		left -= n;
		CHECK_FOR_INTERRUPTS();
	}
	io->slice_end = sift_spool_len(pool);
#ifdef SIFT_TESTING
	Size		live = MemoryContextMemAllocated(CurrentMemoryContext, true);

	plan->peak = Max(plan->peak, live);
	MEM_SAMPLE();
#endif
	runs_run_release(run);
}

static bool
next_sample(SampleCursor *cur)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, next_sample_visits, count));
	if (!cur->left)
		return false;
	cur->left--;
#ifdef SIFT_TESTING
	cur->io.nsmp++;
#endif
	cur->head.len = io_get_varint(&cur->io);
	SIFT_INVARIANT(cur->head.len > 0 && cur->head.len <= SIFT_MAX_TERM_BYTES, "sift: invalid build run sample length");
	for (int i = 0; i < cur->head.len; i++)
		cur->head.term[i] = io_byte(&cur->io);
	cur->physical = io_get_varint(&cur->io);
	cur->logical = io_get_varint(&cur->io);
	return true;
}

static int
head_cmp(Datum a, Datum b, void *arg)
{
	const SampleCursor *x = (const SampleCursor *) DatumGetPointer(a);
	const SampleCursor *y = (const SampleCursor *) DatumGetPointer(b);

#ifdef SIFT_TESTING
	((SiftRunPlan *) arg)->comparisons++;
#endif
	return sift_term_cmp(y->head.term, y->head.len, x->head.term, x->head.len);
}

static SampleCursor *
first_sample(binaryheap *heap)
{
	return (SampleCursor *) DatumGetPointer(binaryheap_first(heap));
}

/* Consume equal samples together, so each run's predecessor includes a sample exactly on a cut. */
static int
merge_samples(SampleCursor *cursor, int nruns, binaryheap *heap, uint64 total, int target,
			  uint64 *starts, SiftSpool *offsets, SiftRunPlan *plan)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, merge_samples_visits, count));
	uint64		acc = 0;
	int			ncuts = 0;

#ifdef SIFT_TESTING
	plan->live++;			/* the term held across equal heads */
#endif
	binaryheap_build(heap);
	while (!binaryheap_empty(heap))
	{
		SampleCursor *cur = first_sample(heap);
		SiftTermCut term = cur->head;
		bool		cut = ncuts + 1 < target && acc * target >= total * (ncuts + 1);

		do
		{
			uint64		at = cur->logical;

			starts[cur - cursor] = cur->physical;
			if (next_sample(cur))
			{
				acc += cur->logical - at;
				binaryheap_replace_first(heap, PointerGetDatum(cur));
			}
			else
			{
				acc += cur->end - at;
				binaryheap_remove_first(heap);
			}
			if (binaryheap_empty(heap))
				break;
			cur = first_sample(heap);
#ifdef SIFT_TESTING
			plan->comparisons++;
#endif
		} while (sift_term_cmp(term.term, term.len, cur->head.term, cur->head.len) == 0);
		if (cut)
		{
			plan->cuts[ncuts++] = term;
			sift_spool_write(offsets, starts, nruns * sizeof(*starts));
		}
		CHECK_FOR_INTERRUPTS();
	}
	return ncuts;
}

int
sift_runs_cuts(SiftRun **runs, int nruns, uint64 min_bytes, int target, SiftRunPlan *plan, const char *name)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, runs_cuts_visits, count));
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift run cuts");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SampleCursor *cursor = palloc0(nruns * sizeof(*cursor));
	uint64	   *starts = palloc0(nruns * sizeof(*starts));
	binaryheap *heap = binaryheap_allocate(nruns, head_cmp, plan);
	SiftSpool  *pool = sift_spool_budget(2 * BLCKSZ);
	SiftSpool  *offsets = sift_spool_shared(runs[0]->arena, runs[0]->fileset, name);
	uint64		total = 0,
				samples = 0;
	int			ncuts = 0;

	for (int i = 0; i < nruns; i++)
		open_samples(&cursor[i], runs[i], pool, plan);
	sift_spool_rewind(pool);
	for (int i = 0; i < nruns; i++)
	{
		SampleCursor *cur = &cursor[i];

		cur->left = io_get_varint(&cur->io);
		cur->end = io_get_varint(&cur->io);
		samples += cur->left;
		if (next_sample(cur))
		{
			total += cur->end - cur->logical;
			starts[i] = cur->physical;
			binaryheap_add_unordered(heap, PointerGetDatum(cur));
#ifdef SIFT_TESTING
			plan->disk += runs[i]->storage.mem <= runs[i]->trailer && runs[i]->trailer < runs[i]->storage.len;
			plan->live++;
#endif
		}
	}
	target = Min((uint64) target, Min(total / Max(min_bytes, 1), samples));
	if (target > 1)
	{
		sift_spool_write(offsets, starts, nruns * sizeof(*starts));
		ncuts = merge_samples(cursor, nruns, heap, total, target, starts, offsets, plan);
	}
#ifdef SIFT_TESTING
	plan->samples = samples;
	plan->copied = sift_spool_len(pool);
	Size		merge_peak = MemoryContextMemAllocated(cxt, true) + sizeof(SiftTermCut);
	MEM_SAMPLE();
#endif
	for (int i = 0; i < nruns; i++)
	{
#ifdef SIFT_TESTING
		RunIO	   *io = &cursor[i].io;
		uint64		bytes = runs[i]->storage.len - runs[i]->trailer;

		plan->decodes += io->nsmp;
		plan->reads += io->slice_end ? bytes - (io->slice_end - io->phys_off) : io->phys_off - runs[i]->trailer;
		plan->trailer += bytes;
#endif
		if (runs[i]->spool)
			runs_run_release(runs[i]);
	}
	sift_spool_close(pool);
	plan->starts = sift_spool_export(offsets);
	if (!ncuts)
		sift_spool_delete(runs[0]->arena, runs[0]->fileset, name, plan->starts);
#ifdef SIFT_TESTING
	merge_peak += sift_spool_resident(plan->starts);
	plan->peak = Max(plan->peak, merge_peak) + sizeof(*plan);
#endif
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	return ncuts;
}

static void
reader_to_term(RunReader *rd, uint64 at, const SiftTermCut *lo)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, reader_to_term_visits, count));
	if (!at)
		return;
	io_seek_phys(&rd->io, at);
	runs_reader_next_term(rd);
	while (lo && rd->len && sift_term_cmp(rd->term, rd->len, lo->term, lo->len) < 0)
	{
		rd->pleft = rd->df;
		rd->pkey = 0;
		while (runs_post_next(rd))
			;
		runs_reader_next_term(rd);
	}
}

SiftSegmentWriter *
sift_runs_write_docs(SiftRun **runs, int nruns, Size budget, SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref,
					 MemoryContext mcxt, SiftWriteProgress progress, void *arg)
{
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift run docs");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	MergeOut	mo = {0};
	bool		positions;
	uint64		ndocs;
	RunReader  *rd = runs_open_readers(runs, nruns, budget, &positions, &ndocs);

	mo.sw = runs_segw_begin(wt, gen, ref, mcxt, positions, rd[0].nf, rd[0].attr_layout, budget, runs[0]->arena);
	sift_segw_track(mo.sw, progress, arg);
	runs_merge_docs(&mo, rd, nruns);
	for (int i = 0; i < nruns; i++)
		runs_run_release(runs[i]);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	return mo.sw;
}

void
sift_runs_write_range(SiftRun **runs, int nruns, Size budget, const uint64 *starts,
					  const SiftTermCut *lo, const SiftTermCut *hi, SiftSegmentWriter *rw)
{
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift run range");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	MergeOut	mo = {.sw = rw,.budget = budget};
	bool		positions;
	uint64		ndocs;
	RunReader  *rd = runs_open_readers(runs, nruns, budget, &positions, &ndocs);

	for (int i = 0; i < nruns; i++)
		reader_to_term(&rd[i], starts[i], lo);
	runs_merge_terms(rd, nruns, positions, &mo, hi);
	for (int i = 0; i < nruns; i++)
		runs_run_release(runs[i]);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
}
