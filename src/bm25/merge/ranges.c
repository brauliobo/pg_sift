/*
 * bm25/merge/ranges.c - the merge of segments, written by several processes. The segments are read where they are: the leader merges their docs, and the terms, cut into ranges
 * from the samples of the dictionaries, are written by the leader and max_parallel_maintenance_workers workers, each range from the
 * postings of the input segments (build_ranges.c). The merged segment is the one a single process writes, byte for byte.
 */
#include "bm25/build/int.h"

#include "access/xact.h"
#include "storage/bufmgr.h"
#include "utils/snapmgr.h"

#include "core/f1/store/store.h"
#include "core/restrict.h"
#include "core/memtrack.h"
#include "core/spill_gate.h"

#ifdef SIFT_TESTING
void
sift_test_bm25_spool_wait(void)
{
	if (!IsInParallelMode() && !IsParallelWorker())
		SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL);
}
#endif

PGDLLEXPORT void sift_merge_worker(dsm_segment *seg, shm_toc *toc);

void
sift_merge_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	SiftBuildShared *shared;

	sift_par_worker_begin(&w, toc);
	shared = w.shared;
	SharedFileSetAttach(&shared->fileset, seg);
#ifdef SIFT_TESTING
	mem_watch(AllocSetContextCreate(CurrentMemoryContext, "sift merge worker", ALLOCSET_SMALL_SIZES));
#endif
	sift_ranges_worker(shared, NULL, w.index, seg);
	sift_par_worker_end(&w);
}

/* The segments of the merge that have a live doc, opened, with what the merged segment's docs add up to */
static int
open_live(Relation index, const SiftSegEntry *in, int n, MemoryContext mcxt, BufferAccessStrategy bas, SiftSegment **segs, uint64 *ndocs, uint64 *sum_dl)
{
	int			nlive = 0;

	for (int i = 0; i < n; i++)
	{
		SiftSegment *seg = sift_seg_open_once(index, &in[i], mcxt);
		uint64		d,
					dl;

		sift_sr_set_strategy(&seg->sr, bas);
		sift_seg_live_stats(seg, &d, &dl);
		if (d == 0)
		{
			sift_seg_close(seg);
			continue;
		}
		segs[nlive++] = seg;
		*ndocs += d;
		*sum_dl += dl;
	}
	return nlive;
}

/* Releases the buffers of the segments, which are read again when needed */
static void
close_live(SiftSegment **segs, int nlive)
{
	for (int i = 0; i < nlive; i++)
		sift_seg_close(segs[i]);
}

/* Oversized group fallback: dump each live segment one at a time to a run (depth 1) and merge the runs within budget. */
static int
merge_stream_runs(Relation index, SiftWriteTarget *wt, const SiftSegEntry *in, int n, const SiftScoreRef *ref, SiftSegEntry *neu)
{
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift segment stream merge");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	Size		budget = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 1);
	SiftMemTracker mt_bm25_merge;
	SiftRun   **runs = palloc((Size) n * sizeof(SiftRun *));
	int			nruns = 0;

	sift_mem_init_sub(&mt_bm25_merge, "bm25_merge", cxt, false, budget);
#ifdef SIFT_TESTING
	mem_watch_tracker(&mt_bm25_merge);
#endif
	for (int i = 0; i < n; i++)
	{
		MemoryContext scx = sift_mem_allocset_create(cxt, "sift segment dump");
		SiftSegment *seg = sift_seg_open_once(index, &in[i], scx);
		SiftRun    *run;

		if ((run = sift_run_from_segment(seg, ref, cxt)) != NULL)
			runs[nruns++] = run;
		sift_seg_close(seg);
		MemoryContextDelete(scx);
	}
	if (nruns > 0)
		sift_runs_write(runs, nruns, wt, sift_store_new_gen(index), ref, neu);
	sift_mem_assert_within(&mt_bm25_merge);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	sift_mem_trim_if_free(budget);
	return nruns > 0;
}

static Size
ranges_budget_for(int nparticipants)
{
	return sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, nparticipants, 1);
}

/* One process merges the segments, each read where it is as in the merge by ranges: the docs, then the terms, with no run of any segment written first */
static int
merge_alone(Relation index, SiftWriteTarget *wt, const SiftSegEntry *in, int n, const SiftScoreRef *ref, SiftSegEntry *neu)
{
	SiftSegment *segs[MAX_MERGE_FANIN];
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift segment merge", ALLOCSET_SMALL_SIZES);
	MemoryContext old;
	BufferAccessStrategy bas;
	uint64		ndocs = 0,
				sum_dl = 0;
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	SiftMemTracker mt_bm25_merge;
	int			nlive;

	sift_mem_init_sub(&mt_bm25_merge, "bm25_merge", cxt, false, budget);
#ifdef SIFT_TESTING
	mem_watch_tracker(&mt_bm25_merge);
#endif
	old = MemoryContextSwitchTo(cxt);
	bas = GetAccessStrategy(BAS_BULKREAD);
	nlive = open_live(index, in, n, cxt, bas, segs, &ndocs, &sum_dl);
	if (nlive > 0)
		sift_segs_write(segs, nlive, budget, wt, sift_store_new_gen(index), ref, neu);
	close_live(segs, nlive);
	sift_mem_assert_within(&mt_bm25_merge);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	sift_mem_trim_if_free(budget);
	return nlive > 0;
}

#define RANGE_BYTES_MAX		((uint64) 4 << 20)

/* Participants pay once a merge holds two ranges of an eighth of the maintenance memory of one process (4 MB at most): a merge below that is written by one, with no file of ranges */
static uint64
range_bytes(void)
{
	uint64		eighth = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 8;

	return TEST_KNOB(sift_test_range_bytes, Max(RANGE_BYTES, Min(eighth, RANGE_BYTES_MAX)));
}

int
sift_merge_range_workers(void)
{
	if (sift_in_vacuum() || sift_xid_unassignable())
		return 0;
	return Min(max_parallel_maintenance_workers, MAX_RANGES - 1);
}

int
sift_merge_ranges(Relation index, SiftWriteTarget *wt, const SiftSegEntry *in, int n, const SiftScoreRef *ref, SiftSegEntry *neu)
{
	SiftSegment *segs[MAX_MERGE_FANIN];
	SiftTermCut *cuts;
	SiftParLeader *ldr;
	SiftBuildShared *shared;
	SiftSegmentWriter *sw;
	MemoryContext cxt,
				old;
	BufferAccessStrategy bas;
	uint64		ndocs = 0,
				sum_dl = 0;
	int			nlive,
				ncuts,
				nworkers = sift_merge_range_workers();
	uint64		gen;
	bool		needs_field_stats;

	SIFT_INVARIANT(n <= MAX_MERGE_FANIN, "sift: a merge of %d segments, at most %d are merged at once", n, MAX_MERGE_FANIN);
	/* Enforce overlap-aware memory admission on every merge including pairs: reduce workers before streaming oversized groups. */
	{
		SiftSegReadPlan plan = {0};

		for (int i = 0; i < n; i++)
			sift_seg_read_plan_add(&plan, &in[i]);
		while (nworkers > 0 && !sift_seg_read_plan_fits(&plan, ranges_budget_for(nworkers + 1)))
			nworkers--;
		if (nworkers == 0 && !sift_seg_read_plan_fits(&plan, ranges_budget_for(1)))
			return merge_stream_runs(index, wt, in, n, ref, neu);
	}
	/* the context of the workers needs a transaction id from before its parallel mode, which a VACUUM must not take: one process merges, streaming the segments with no file of ranges */
	if (nworkers < 1)
		return merge_alone(index, wt, in, n, ref, neu);
	cxt = AllocSetContextCreate(CurrentMemoryContext, "sift segment merge", ALLOCSET_SMALL_SIZES);
#ifdef SIFT_TESTING
	mem_watch(cxt);
#endif
	old = MemoryContextSwitchTo(cxt);
	bas = GetAccessStrategy(BAS_BULKREAD);
	MemoryContextSwitchTo(old);
	nlive = open_live(index, in, n, cxt, bas, segs, &ndocs, &sum_dl);
	if (nlive == 0)
	{
		MemoryContextDelete(cxt);
		return 0;
	}
	old = MemoryContextSwitchTo(cxt);
	cuts = palloc((MAX_RANGES - 1) * sizeof(SiftTermCut));
	ncuts = sift_segs_cuts(segs, nlive, range_bytes(), Min(MAX_RANGES, RANGES_PER_PARTICIPANT * (nworkers + 1)), cuts);
	MemoryContextSwitchTo(old);
	if (ncuts == 0)
	{
		close_live(segs, nlive);
		MemoryContextDelete(cxt);
		return merge_alone(index, wt, in, n, ref, neu);
	}
	needs_field_stats = sift_seg_index_nfields(segs[0]) > 0;
	nworkers = Min(nworkers, ncuts);
	/* the reads so far hold buffer locks (a reader keeps its page locked), and no worker starts while a process holds any */
	close_live(segs, nlive);
	/* the parallel mode takes no new transaction id and no new snapshot, and the workers start with the active one: the maintenance worker has neither */
	GetCurrentTransactionId();
	PushActiveSnapshot(GetTransactionSnapshot());
	ldr = sift_par_enter(false);
	if (!sift_par_setup(ldr, "sift_merge_worker", nworkers, sizeof(SiftBuildShared), sizeof(int), NULL))
	{
		PopActiveSnapshot();
		MemoryContextDelete(cxt);
		return merge_alone(index, wt, in, n, ref, neu);
	}
	shared = ldr->shared;
	MemSet(shared, 0, sizeof(SiftBuildShared));
	shared->common = (SiftParCommon) {InvalidOid, RelationGetRelid(index), false};
	shared->nparticipants = nworkers + 1;
	shared->budget = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
	shared->f21 = sift_wt_bm25_f21(wt);
	ConditionVariableInit(&shared->ranges.cv);
	SharedFileSetInit(&shared->fileset, ldr->pcxt->seg);
	SpinLockInit(&shared->mutex);
	shared->ranges.nsegs = nlive;
	for (int i = 0; i < nlive; i++)
		shared->ranges.seg[i] = segs[i]->entry;
	memcpy(shared->ranges.cut, cuts, ncuts * sizeof(SiftTermCut));
	if (!sift_par_launch(ldr, "sift merge for", index, nworkers, NULL))
	{
		PopActiveSnapshot();
		MemoryContextDelete(cxt);
		return merge_alone(index, wt, in, n, ref, neu);
	}
	gen = sift_store_new_gen(index);
	old = MemoryContextSwitchTo(cxt);
	if (!needs_field_stats)
	{
		shared->ranges.ref = *ref;
		shared->ranges.ref.avgdl = (float4) ((double) sum_dl / ndocs);
		sift_ranges_publish(shared, ncuts, nworkers, false);
	}
	sw = sift_segs_write_docs(segs, nlive, shared->budget, wt, gen, ref, cxt);
	if (needs_field_stats)
	{
		shared->ranges.ref = sift_segw_score_ref(sw);
		sift_ranges_publish(shared, ncuts, nworkers, false);
	}
	/* a process that waits for the others holds no buffer lock: it would not hear of their errors */
	close_live(segs, nlive);
	sift_ranges_stitch(shared, index, sw, neu);
	MEM_SAMPLE();
	MemoryContextSwitchTo(old);
	sift_ranges_close(shared);
	sift_par_wait(ldr);
	sift_par_end(ldr);
	PopActiveSnapshot();
	MemoryContextDelete(cxt);
	return 1;
}
