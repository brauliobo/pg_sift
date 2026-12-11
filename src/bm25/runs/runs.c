/*
 * bm25/runs/runs.c - sorted runs of a build or a merge: their files, the shrink of a set of runs
 * the write of the segment from runs, the close
 * the readers, the merge and the cuts are in the files next to it
 */
#include "bm25/runs/int.h"
#include "core/memtrack.h"

#ifdef SIFT_TESTING
int			sift_test_run_docs = 0;

int			sift_test_fanin = 0;

int			sift_test_segment_postings = 0;

int			sift_test_pool_blocks = 0;

int			sift_test_range_bytes = 0;

void		(*sift_test_merge_term) (uint32 nterms, uint64 df) = NULL;
#endif

/* The term of a run: len bytes, df postings and posbytes bytes of position records */
void
runs_run_note_term(SiftRun *run, int len, uint64 df, uint64 posbytes)
{
	run->maxdf = Max(run->maxdf, df);
	run->maxblob = Max(run->maxblob, df * BLOB_POSTING_BYTES + posbytes);
	run->dict += len + DICT_ENTRY_BYTES;
}

/* Postings of the largest term of a segment that fit its memory: the posting writer takes about 10 bytes of each */
uint64
sift_seg_postings(Size budget)
{
	return TEST_KNOB(sift_test_segment_postings, budget / 10);
}

/* The memory of the term a merge writes, an eighth of its budget (sift_merge_reader_bytes); with sift.test_segment_postings, a quarter of those postings */
Size
sift_merge_term_bytes(Size budget)
{
	return Min(TEST_KNOB((Size) sift_test_segment_postings / 4 * SIFT_POSTW_BYTES, budget / 8), budget / 8);
}

const char *
sift_run_file(int worker, int run)
{
	static char name[32];

	snprintf(name, sizeof(name), "sift-run-%d-%d", worker, run);
	return name;
}

SiftRun *
run_new(MemoryContext mcxt, FileSet *fileset, SiftSpoolArena *arena, int worker, int id, int nfields)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftRun    *run = palloc0(offsetof(SiftRun, sum_fdl) + (Size) nfields * sizeof(uint64));

	run->nfields = nfields;

	run->resident_limit = SIZE_MAX;
	run->fileset = fileset;
	run->arena = arena;
	run->worker = worker;
	run->id = id;
	MemoryContextSwitchTo(old);
	return run;
}

SiftRun *
run_new_home(MemoryContext mcxt, RunHome *home, int fields)
{
	SiftRun *run = run_new(mcxt, home->fileset, home->arena, home->worker, home->nfiles++, fields);

	if (home->resident_budget)
	{
		Size reserved = home->resident_budget - Min(home->resident_used, home->resident_budget);

		run->resident_limit = Max(reserved, sift_spool_arena_free(home->arena));
	}
	return run;
}

SiftSpool *
run_open_write(SiftRun *run)
{
	if (run->fileset)
	{
		run->spool = sift_spool_shared(run->arena, run->fileset, sift_run_file(run->worker, run->id));
		sift_spool_limit_resident(run->spool, run->resident_limit);
	}
	else
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(run));

		run->spool = sift_spool_budget(0);
		MemoryContextSwitchTo(old);
	}
	return run->spool;
}

/* The file of a run another process wrote: opened when the run is merged, not while it waits */
SiftSpool *
runs_run_open(SiftRun *run)
{
	if (run->spool == NULL)
		run->spool = sift_spool_open(run->arena, run->fileset, sift_run_file(run->worker, run->id), run->storage);
	return run->spool;
}

/* Closes a merged run; a fileset's file goes too, as the leader or the worker has no more use for it */
static void
run_close(SiftRun *run)
{
	if (run->spool)
		sift_spool_close(run->spool);
	if (run->fileset)
		sift_spool_delete(run->arena, run->fileset, sift_run_file(run->worker, run->id), run->storage);
}

/* Closes the handle of a run another process wrote; the file stays for the next process to read */
void
runs_run_release(SiftRun *run)
{
	sift_spool_close(run->spool);
	run->spool = NULL;
}

/* Merges the runs into a new one of the home's files and closes them */
SiftRun *
sift_merge_to_run(SiftRun **runs, int nruns, Size budget, RunHome *home)
{
	SiftRun    *out = run_new_home(CurrentMemoryContext, home, runs[0]->nfields);
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift run merge", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cxt);
	MergeOut	mo = {.run = out,.home = home};
	bool		positions;
	RunReader  *rd;

	io_init_write(&mo.io, out, budget);
	rd = runs_open_readers(runs, nruns, budget, &positions, &out->ndocs);

	io_varint(&mo.io, out->ndocs);
	io_varint(&mo.io, positions);
	io_varint(&mo.io, rd[0].nf);
	io_varint(&mo.io, rd[0].attr_layout);
	runs_merge_readers(rd, nruns, positions, &mo);
	home->merge_done += out->ndocs;
	if (home->progress && home->merge_total > 0)
		home->progress(Min(home->merge_done, home->merge_total), home->merge_total);
	run_finish(out, &mo.io);
	for (int i = 0; i < nruns; i++)
	{
		out->sum_dl += runs[i]->sum_dl;
		for (int f = 0; f < rd[0].nf; f++)
			out->sum_fdl[f] += runs[i]->sum_fdl[f];
		if (home->resident_budget && runs[i]->worker == home->worker)
			home->resident_used -= sift_spool_resident(runs[i]->storage);
		run_close(runs[i]);
		pfree(runs[i]);
	}
	if (home->resident_budget)
		home->resident_used += sift_spool_resident(out->storage);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	return out;
}

typedef struct ShrinkInput
{
	SiftRun    *run;
	uint64		docs;
} ShrinkInput;

static int
shrink_cmp(Datum a, Datum b, void *unused)
{
	const ShrinkInput *x = (const ShrinkInput *) DatumGetPointer(a),
			   *y = (const ShrinkInput *) DatumGetPointer(b);

	return pg_cmp_u64(y->docs, x->docs);
}

static uint64
shrink(SiftRun **runs, int nruns, int target, Size budget, RunHome *home)
{
	int			fanin = sift_merge_fanin(budget);
	uint64		total = 0;
	binaryheap *heap = binaryheap_allocate(nruns, shrink_cmp, NULL);
	ShrinkInput *inputs = palloc((Size) nruns * sizeof(*inputs));

	for (int i = 0; i < nruns; i++)
	{
		inputs[i] = (ShrinkInput) {runs[i], runs[i]->ndocs};
		binaryheap_add_unordered(heap, PointerGetDatum(&inputs[i]));
	}
	binaryheap_build(heap);
	while (nruns > target)
	{
		SiftRun    *selected[MAX_MERGE_FANIN];
		int			n = Min(fanin, nruns - target + 1);
		ShrinkInput *slot = NULL;
		uint64		docs = 0;

		for (int i = 0; i < n; i++)
		{
			slot = (ShrinkInput *) DatumGetPointer(binaryheap_remove_first(heap));
			selected[i] = slot->run;
			docs += slot->docs;
		}
		*slot = (ShrinkInput) {home ? sift_merge_to_run(selected, n, budget, home) : NULL, docs};
		binaryheap_add(heap, PointerGetDatum(slot));
		total += docs;
		nruns -= n - 1;
	}
	if (home)
		for (int i = 0; i < nruns; i++)
			runs[i] = ((ShrinkInput *) DatumGetPointer(binaryheap_remove_first(heap)))->run;
	pfree(inputs);
	binaryheap_free(heap);
	return total;
}

uint64
sift_shrink_work(SiftRun **runs, int nruns, int target, Size budget)
{
	return nruns > target ? shrink(runs, nruns, target, budget, NULL) : 0;
}

int
sift_shrink_runs(SiftRun **runs, int nruns, int target, Size budget, RunHome *home)
{
	if (nruns <= target)
		return nruns;
	shrink(runs, nruns, target, budget, home);
	return target;
}

SiftSegmentWriter *
runs_segw_begin(SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, MemoryContext mcxt, bool positions, int nfields, uint16 attr_layout, Size budget, SiftSpoolArena *arena)
{
	SiftSegmentWriter *sw = sift_segw_begin(wt, gen, ref, mcxt, positions, budget);
	SiftAttrSrc *as = attr_layout ? NULL : sift_attr_src(wt, mcxt);

	sift_segw_use_arena(sw, arena);
	if (as != NULL)
		sift_segw_attrs(sw, as);
	else if (attr_layout)
		sift_segw_captured_attrs(sw, attr_layout);
	if (nfields > 0)
		sift_segw_fields(sw, nfields);
	return sw;
}

void
sift_runs_write_tracked(SiftRun **runs, int nruns, Size budget, SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref,
						SiftSegEntry *entry, SiftWriteProgress progress, void *arg)
{
	MemoryContext cxt;
	MemoryContext old;
	MergeOut	mo = {.budget = budget};
	bool		positions;
	uint64		ndocs;
	RunReader  *rd;

	cxt = AllocSetContextCreate(CurrentMemoryContext, "sift run merge", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cxt);
	rd = runs_open_readers(runs, nruns, budget, &positions, &ndocs);
	/* the segment has positions when every run does */
	mo.sw = runs_segw_begin(wt, gen, ref, cxt, positions, rd[0].nf, rd[0].attr_layout, budget, runs[0]->arena);
	sift_segw_track(mo.sw, progress, arg);
	sift_segw_spool(mo.sw, sift_merge_term_bytes(budget));
	runs_merge_readers(rd, nruns, positions, &mo);
	sift_segw_finish(mo.sw, entry);
	for (int i = 0; i < nruns; i++)
		run_close(runs[i]);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
}

void
sift_runs_write(SiftRun **runs, int nruns, SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, SiftSegEntry *entry)
{
	RunHome		tmp = {0};
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);

	nruns = sift_shrink_runs(runs, nruns, sift_merge_fanin(budget), budget, &tmp);
	sift_runs_write_tracked(runs, nruns, budget, wt, gen, ref, entry, NULL, NULL);
}

void
sift_runs_close(SiftRun **runs, int nruns)
{
	for (int i = 0; i < nruns; i++)
		run_close(runs[i]);
}
