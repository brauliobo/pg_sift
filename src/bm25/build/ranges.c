/*
 * bm25/build/ranges.c - the segment of a parallel build, written by all its participants. The leader's merge of the runs is half
 * of a build with workers (the docs, then every term's postings through the posting writer), and it is one process. The terms of
 * the runs are cut into ranges (sift_runs_cuts), which the workers, once they handed their runs over, and the leader, once it has
 * merged the docs, take one at a time: each writes the blobs of its terms to a file and one record per term to another. The leader
 * appends the files in term order (sift_segw_adopt_range) and the segment is the one a single process writes, byte for byte.
 * The ranges of a merge of segments (merge_ranges.c) are written and stitched the same way, from the input segments instead of runs.
 */
#include "bm25/build/int.h"
#include "core/spill_gate.h"
#include "bm25/dict/fst.h"
#include "core/meta_peek.h"

#include "utils/wait_event.h"
#include "core/memtrack.h"

#ifdef SIFT_TESTING
int			sift_test_range_pieces = 0;
#endif

static const char *
range_file(int gen, int range, char kind)
{
	static char name[48];

	snprintf(name, sizeof(name), "sift-range-%d-%d-%c", gen, range, kind);
	return name;
}

SiftSpoolArena *
sift_build_spool_arena(SiftBuildShared *shared)
{
	return shared->spool_offset ? (SiftSpoolArena *) ((char *) shared + shared->spool_offset) : NULL;
}

SiftSpoolRef
sift_build_spool_export(SiftSpool *sp)
{
	SiftSpoolRef ref = sift_spool_ref(sp);
	BufFile    *file = sift_spool_file(sp);

	if (file)
		BufFileExportFileSet(file);
	sift_spool_close(sp);
	return ref;
}

void
sift_build_spool_delete(SiftBuildShared *shared, const char *name, SiftSpoolRef ref)
{
	if (ref.mem < ref.len)
		BufFileDeleteFileSet(&shared->fileset.fs, name, false);
	if (ref.first != 0)
		sift_spool_arena_release(sift_build_spool_arena(shared), ref);
}

static void
wait_for(SiftBuildShared *shared, bool (*done) (SiftBuildShared *, int), int arg)
{
	ConditionVariablePrepareToSleep(&shared->ranges.cv);
	while (!done(shared, arg))
		ConditionVariableSleep(&shared->ranges.cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	ConditionVariableCancelSleep();
}

static bool
all_scanned(SiftBuildShared *shared, int nworkers)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.nscanned >= nworkers;
	SpinLockRelease(&shared->mutex);
	return ok;
}

/* The leader: waits until the workers handed their runs over */
void
sift_ranges_wait_scanned(SiftBuildShared *shared, int nworkers)
{
	wait_for(shared, all_scanned, nworkers);
}

/* The runs of the plan, as this process opens them */
static SiftRun **
plan_runs(SiftBuildShared *shared)
{
	SiftBuildRanges *rg = &shared->ranges;
	SiftRun   **runs = palloc(rg->nruns * sizeof(SiftRun *));

	for (int i = 0; i < rg->nruns; i++)
	{
		runs[i] = palloc0(sizeof(SiftRun));
		runs[i]->fileset = &shared->fileset;
		runs[i]->worker = rg->run[i].worker;
		runs[i]->id = rg->run[i].id;
		runs[i]->trailer = rg->run[i].trailer;
		runs[i]->bytes = rg->run[i].bytes;
		if (runs[i]->bytes)
			runs[i]->data = sift_build_run_memory(shared, runs[i]->worker) + rg->run[i].offset;
	}
	return runs;
}

/* The terms from the cut before range i up to the cut after it, from the runs or the segments of the plan */
static void
write_terms(SiftBuildShared *shared, Relation index, int i, SiftSegmentWriter *rw, Size budget)
{
	SiftBuildRanges *rg = &shared->ranges;
	const SiftTermCut *lo = i > 0 ? &rg->cut[i - 1] : NULL,
			   *hi = i < rg->nranges - 1 ? &rg->cut[i] : NULL;

	if (rg->nsegs == 0)
	{
		sift_runs_write_range(plan_runs(shared), rg->nruns, budget, lo, hi, rw);
		return;
	}
	{
		SiftSegment *segs[MAX_MERGE_FANIN];

		for (int s = 0; s < rg->nsegs; s++)
			segs[s] = sift_seg_open(index, &rg->seg[s], CurrentMemoryContext);
		sift_segs_write_range(segs, rg->nsegs, budget, lo, hi, rw);
		for (int s = 0; s < rg->nsegs; s++)
			sift_seg_close(segs[s]);
	}
}

/* Range i of the plan of group gen, which this process has taken: its blobs and entries go to files of the fileset, which the leader adopts */
static void
write_one(SiftBuildShared *shared, Relation index, int gen, int i, Size budget)
{
	SiftBuildRanges *rg = &shared->ranges;
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift range");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftSpoolArena *arena = sift_build_spool_arena(shared);
	SiftSpool  *post = sift_spool_shared(arena, &shared->fileset.fs, range_file(gen, i, 'p'));
	SiftSpool  *ent = sift_spool_shared(arena, &shared->fileset.fs, range_file(gen, i, 'e'));
	SiftStreamWriter *sw = sift_sw_begin_spool(post);
	SiftSegmentWriter *rw = sift_segw_begin_range(sw, ent, &rg->ref, cxt, shared->f21);

	sift_segw_spool(rw, sift_merge_term_postings(budget));
	/* the plan stays as it is until the ranges taken are done */
	write_terms(shared, index, i, rw, budget);
	rg->range[i].post = sift_build_spool_export(post);
	rg->range[i].ent = sift_build_spool_export(ent);
	SpinLockAcquire(&shared->mutex);
	rg->range[i].nterms = sift_segw_range_terms(rw);
	rg->range[i].fin = true;
	SpinLockRelease(&shared->mutex);
	MEM_SAMPLE();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	MEM_SAMPLE();
	ConditionVariableBroadcast(&rg->cv);
}

/* Takes the next range of the plan of group gen; -1 when there is none */
static int
take_range(SiftBuildShared *shared, int gen)
{
	SiftBuildRanges *rg = &shared->ranges;
	int			i = -1;

#ifdef SIFT_TESTING
	/* sift.test_fail_who = 1 aims at the leader: it alone writes ranges, so that it has one to fail in however the workers are scheduled */
	if (sift_test_fail_who == 1 && ParallelWorkerNumber >= 0)
		return -1;
#endif
	SpinLockAcquire(&shared->mutex);
	if (rg->gen == gen && rg->next < rg->nranges)
		i = rg->next++;
	SpinLockRelease(&shared->mutex);
	return i;
}

static bool range_fin(SiftBuildShared *shared, int i);

static bool
claim_fst(SiftBuildShared *shared, int gen)
{
	SiftBuildRanges *rg = &shared->ranges;
	bool		claimed = false;

	SpinLockAcquire(&shared->mutex);
	if (rg->gen == gen && rg->external_fst && !rg->fst_claimed)
	{
		rg->fst_claimed = true;
		claimed = true;
	}
	SpinLockRelease(&shared->mutex);
	return claimed;
}

static void
write_fst(SiftBuildShared *shared, int gen)
{
	SiftBuildRanges *rg = &shared->ranges;
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift range fst");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftSpoolArena *arena = sift_build_spool_arena(shared);
	SiftSpool  *out = sift_spool_shared(arena, &shared->fileset.fs, range_file(gen, 0, 'f'));
	SiftStreamWriter *sw = sift_sw_begin_spool(out);
	SiftFstBuilder *fst = sift_fst_builder_stream(sw);
	uint64		ordinal = 0;
	int			nranges;

	SpinLockAcquire(&shared->mutex);
	nranges = rg->gen == gen ? rg->nranges : 0;
	SpinLockRelease(&shared->mutex);
	for (int i = 0; i < nranges; i++)
	{
		SiftSpool  *ent;

		wait_for(shared, range_fin, i);
		ent = sift_spool_open(arena, &shared->fileset.fs, range_file(gen, i, 'e'), rg->range[i].ent);
		for (uint64 j = 0; j < rg->range[i].nterms; j++)
		{
			SiftTermInfo info;
			char		term[SIFT_MAX_TERM_BYTES];
			int			len = sift_segw_range_entry(ent, term, &info);

			sift_fst_builder_add(fst, term, len, ordinal++ / SIFT_DICT_BLOCK);
#ifdef SIFT_TESTING
			if (ordinal == 1)
				TEST_PHASE_GATE(PHASE_FST_PROGRESS);
#endif
			if ((info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS))
				sift_spool_skip(ent, info.pos_len);
			if ((j & 1023) == 0)
				CHECK_FOR_INTERRUPTS();
		}
		sift_spool_close(ent);
	}
	rg->fst_estimate = sift_fst_builder_bytes(fst);
	sift_fst_builder_finish_stream(fst);
	rg->fst = sift_build_spool_export(out);
	MEM_SAMPLE();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	MEM_SAMPLE();
	SpinLockAcquire(&shared->mutex);
	rg->fst_finished = true;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&rg->cv);
}

/* Writes ranges of group gen until none is left */
static void
write_ranges(SiftBuildShared *shared, Relation index, int gen)
{
	for (int i; (i = take_range(shared, gen)) >= 0;)
		write_one(shared, index, gen, i, shared->budget);
}

static bool
news(SiftBuildShared *shared, int seen)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.gen > seen || shared->ranges.closed;
	SpinLockRelease(&shared->mutex);
	return ok;
}

static bool
unique_ready(SiftBuildShared *shared, int unused)
{
	bool		ready;

	SpinLockAcquire(&shared->mutex);
	ready = shared->unique_sources > 0;
	SpinLockRelease(&shared->mutex);
	return ready;
}

static bool
unique_finished(SiftBuildShared *shared, int unused)
{
	bool		done;

	SpinLockAcquire(&shared->mutex);
	done = shared->unique_done == shared->unique_partitions;
	SpinLockRelease(&shared->mutex);
	return done;
}

static void
check_unique(SiftBuildShared *shared, Relation heap, Relation index)
{
	for (;;)
	{
		int			partition;

		SpinLockAcquire(&shared->mutex);
		partition = shared->unique_next++;
		SpinLockRelease(&shared->mutex);
		if (partition >= shared->unique_partitions)
			return;
		sift_build_unique_partition(shared, heap, index, partition);
		SpinLockAcquire(&shared->mutex);
		shared->unique_done++;
		SpinLockRelease(&shared->mutex);
		ConditionVariableBroadcast(&shared->ranges.cv);
	}
}

void
sift_ranges_check_unique(SiftBuildShared *shared, Relation heap, Relation index, int sources)
{
	SpinLockAcquire(&shared->mutex);
	shared->unique_sources = sources;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&shared->ranges.cv);
	check_unique(shared, heap, index);
	wait_for(shared, unique_finished, 0);
}

/* A worker, its runs handed over (a worker of a merge has none): writes ranges of the groups the leader publishes, until it closes them */
void
sift_ranges_worker(SiftBuildShared *shared, Relation heap, Relation index)
{
	SiftBuildRanges *rg = &shared->ranges;
	int			seen = 0;

	SpinLockAcquire(&shared->mutex);
	rg->nscanned++;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&rg->cv);
	if (shared->unique_partitions)
	{
		wait_for(shared, unique_ready, 0);
		check_unique(shared, heap, index);
	}
	for (;;)
	{
		int			gen;

		wait_for(shared, news, seen);
		SpinLockAcquire(&shared->mutex);
		gen = rg->gen;
		SpinLockRelease(&shared->mutex);
		if (gen == seen)
			return;
		write_ranges(shared, index, gen);
		if (claim_fst(shared, gen))
			write_fst(shared, gen);
		seen = gen;
	}
}

void
sift_ranges_close(SiftBuildShared *shared)
{
	SpinLockAcquire(&shared->mutex);
	shared->ranges.closed = true;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&shared->ranges.cv);
}

static bool
range_fin(SiftBuildShared *shared, int i)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.range[i].fin;
	SpinLockRelease(&shared->mutex);
	return ok;
}

/* The leader gives the runs of the group to the participants: a file of a fileset is read by name, once its writer is done with it */
static bool
publish_runs(SiftRun **runs, int nruns)
{
	for (int i = 0; i < nruns; i++)
		if (runs[i]->fileset == NULL)
			return false;
	for (int i = 0; i < nruns; i++)
		if (runs[i]->file)
		{
			BufFileExportFileSet(runs[i]->file);
			BufFileClose(runs[i]->file);
			runs[i]->file = NULL;
		}
	return true;
}

/* Appends the files of range i to the segment, and deletes them */
static void
stitch(SiftBuildShared *shared, SiftSegmentWriter *sw, int gen, int i)
{
	SiftBuildRanges *rg = &shared->ranges;
	SiftSpoolArena *arena = sift_build_spool_arena(shared);
	SiftSpool  *post = sift_spool_open(arena, &shared->fileset.fs, range_file(gen, i, 'p'), rg->range[i].post);
	SiftSpool  *ent = sift_spool_open(arena, &shared->fileset.fs, range_file(gen, i, 'e'), rg->range[i].ent);

	sift_segw_adopt_range(sw, post, ent, rg->range[i].nterms, &rg->ref);
	MEM_SAMPLE();
	sift_spool_close(ent);
	sift_build_spool_delete(shared, range_file(gen, i, 'p'), rg->range[i].post);
	if (!rg->external_fst)
		sift_build_spool_delete(shared, range_file(gen, i, 'e'), rg->range[i].ent);
}

/* Gives the plan, cut at ncuts terms, to the participants; the average length of the docs of the group is in rg->ref */
void
sift_ranges_publish(SiftBuildShared *shared, int ncuts)
{
	SiftBuildRanges *rg = &shared->ranges;

	SiftSpoolArena *arena = sift_build_spool_arena(shared);
	bool		fst = shared->f21;

#ifdef SIFT_TESTING
	if (sift_test_create_format1)
		fst = false;
	else if (sift_test_segfmt > 0)
		fst = Min(sift_test_segfmt, SIFT_WRITE_SEGFMT) >= SIFT_SEGFMT_F21;
#endif
	SpinLockAcquire(&shared->mutex);
	rg->gen++;
	rg->next = 0;
	rg->nranges = ncuts + 1;
	rg->fst_claimed = rg->fst_finished = false;
	rg->external_fst = fst;
	MemSet(rg->range, 0, sizeof(rg->range));
	if (arena)
	{
		pg_atomic_write_u64(&arena->next, 0);
		pg_atomic_write_u64(&arena->live, 0);
	}
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&rg->cv);
#ifdef SIFT_TESTING
	sift_test_range_pieces += rg->nranges;
#endif
}

static bool
fst_finished(SiftBuildShared *shared, int unused)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.fst_finished;
	SpinLockRelease(&shared->mutex);
	return ok;
}

static bool
range_taken(SiftBuildShared *shared, int i)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.next > i;
	SpinLockRelease(&shared->mutex);
	return ok;
}

/*
 * The ranges of the plan are appended to sw in order as they are done. The leader writes a range of its own only when nobody has taken the
 * one it appends next: while another participant has it, appending what is done overlaps with the encoding of the rest.
 */
void
sift_ranges_stitch(SiftBuildShared *shared, Relation index, SiftSegmentWriter *sw, SiftSegEntry *entry)
{
	SiftBuildRanges *rg = &shared->ranges;
	int			g = rg->gen;
	Size		budget = shared->budget;

	/* A segment merge keeps its destination writer live while making a range. Give each its own maintenance slice. */
	if (rg->nsegs > 0)
		{
		budget = budget >= 2 * SIFT_MEM_MIN_MAINT_BYTES ? budget - SIFT_MEM_MIN_MAINT_BYTES : 0;
		if (rg->nsegs > sift_seg_merge_fanin(budget))
			budget = 0;
	}
	else
		budget /= 2;
#ifdef SIFT_TESTING
	if (sift_test_fail_who == 1)
		budget = shared->budget;
#endif

	if (rg->external_fst)
		sift_segw_external_fst(sw);
	for (int next = 0; next < rg->nranges;)
	{
		int			i;

		if (range_fin(shared, next))
		{
#ifdef SIFT_TESTING
			if (rg->nsegs > 0 && next == 0)
				SIFT_SPILL_GATE(SIFT_GATE_BM25_MERGE_SPILL);
#endif
			stitch(shared, sw, g, next++);
		}
		else if (budget > 0 && !range_taken(shared, next) && (i = take_range(shared, g)) >= 0)
			write_one(shared, index, g, i, budget);
		else
			wait_for(shared, range_fin, next);
	}
	if (rg->external_fst)
	{
		SiftSpool  *fst;

		wait_for(shared, fst_finished, 0);
		fst = sift_spool_open(sift_build_spool_arena(shared), &shared->fileset.fs, range_file(g, 0, 'f'), rg->fst);
		sift_segw_adopt_fst(sw, fst, rg->fst_estimate);
		for (int i = 0; i < rg->nranges; i++)
			sift_build_spool_delete(shared, range_file(g, i, 'e'), rg->range[i].ent);
	}
	sift_segw_finish(sw, entry);
	if (rg->external_fst)
		sift_build_spool_delete(shared, range_file(g, 0, 'f'), rg->fst);
}

static SiftScoreRef
runs_score_ref(SiftScoreRef ref, SiftRun **runs, int nruns)
{
	uint64		docs = 0,
				dl = 0,
				fdl[SIFT_MAX_FIELDS] = {0};

	for (int i = 0; i < nruns; i++)
	{
		docs += runs[i]->ndocs;
		dl += runs[i]->sum_dl;
		for (int f = 0; f < SIFT_MAX_FIELDS; f++)
			fdl[f] += runs[i]->sum_fdl[f];
	}
	ref.avgdl = (float4) ((double) dl / docs);
#ifdef SIFT_TESTING
	if (sift_test_segfmt > 0 && sift_test_segfmt < SIFT_SEGFMT_FIELDLIVE)
		return ref;
#endif
	for (int f = 0; f < SIFT_MAX_FIELDS; f++)
		ref.avgdl_ref[f] = (float4) ((double) fdl[f] / docs);
	return ref;
}

/*
 * The segment of the runs, written in ranges by all the participants; false, with nothing written, when the runs are too small to cut or
 * lack the samples of their terms (the leader then merges them alone).
 */
bool
sift_ranges_write(BuildState *bs, SiftRun **runs, int nruns, uint64 gen, SiftSegEntry *entry)
{
	SiftBuildShared *shared = bs->shared;
	SiftBuildRanges *rg = &shared->ranges;
	SiftTermCut *cuts = rg->cut;
	SiftSegmentWriter *sw;
	int			ncuts;
	MemoryContext cxt;

	if (nruns > MAX_MERGE_FANIN || !publish_runs(runs, nruns) || !sift_runs_splittable(runs, nruns))
		return false;
	/* the plan is read by the workers once it has a gen: nothing of the last group is still in use */
	ncuts = sift_runs_cuts(runs, nruns, shared->budget, TEST_KNOB(sift_test_range_bytes, RANGE_BYTES),
						   Min(MAX_RANGES, RANGES_PER_PARTICIPANT * shared->nparticipants), cuts);
	if (ncuts == 0)
		return false;
	for (int i = 0; i < nruns; i++)
	{
		rg->run[i].worker = runs[i]->worker;
		rg->run[i].id = runs[i]->id;
		rg->run[i].trailer = runs[i]->trailer;
		rg->run[i].bytes = runs[i]->bytes;
		if (runs[i]->data)
			rg->run[i].offset = runs[i]->data - sift_build_run_memory(shared, runs[i]->worker);
	}
	rg->nruns = nruns;
	rg->nsegs = 0;
	rg->ref = runs_score_ref(bs->ref, runs, nruns);
	sift_ranges_publish(shared, ncuts);
	cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift segment write");
	sw = sift_runs_write_docs(runs, nruns, shared->budget * (Size) shared->nparticipants,
							  bs->wt, gen, &bs->ref, cxt, progress_segment, bs);
	sift_ranges_stitch(shared, bs->index, sw, entry);
	sift_runs_close(runs, nruns);
	MemoryContextDelete(cxt);
	return true;
}
