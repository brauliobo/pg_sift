#ifndef SIFT_FSM_MERGE_H
#define SIFT_FSM_MERGE_H

#include "core/f2/fsm/sort.h"
#include "core/bounds.h"

typedef struct FsmMerge
{
	Tuplesortstate *listed;
	Tuplesortstate *added;
	SiftSpool  *runs;
	Size		nruns;
	SiftExtent	last;
	SiftExtent	before;
	BlockNumber first[SIFT_FSM_META_SLAB + 1];
	uint32		largest;
} FsmMerge;

static void
finish_run(FsmMerge *merge, SiftExtent run)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, finish_run_visits, count));
	while (merge->largest < Min(run.nblocks, SIFT_FSM_META_SLAB))
		merge->first[++merge->largest] = run.start;
	merge->before = merge->last;
	merge->last = run;
	if (merge->runs)
		sift_spool_write(merge->runs, &run, sizeof(run));
	merge->nruns++;
}

static void
merge_runs(Relation rel, FsmMerge *merge)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, merge_runs_visits, count));
	SiftExtent	a = {0}, b = {0}, run = {0};
	bool		has_a, has_b;

	tuplesort_performsort(merge->listed);
	tuplesort_performsort(merge->added);
	has_a = fsm_sort_next(merge->listed, &a);
	has_b = fsm_sort_next(merge->added, &b);
	while (has_a || has_b)
	{
		bool		listed = has_a && (!has_b || a.start < b.start);
		SiftExtent	next = listed ? a : b;
		uint64		end = (uint64) run.start + run.nblocks;

		if (next.start < end)
			SIFT_CORRUPT(rel, "Free extents overlap at block %u.", next.start);
		if (next.start == end)
			run.nblocks += next.nblocks;
		else
		{
			if (run.nblocks)
				finish_run(merge, run);
			run = next;
		}
		if (listed)
			has_a = fsm_sort_next(merge->listed, &a);
		else
			has_b = fsm_sort_next(merge->added, &b);
	}
	if (run.nblocks)
		finish_run(merge, run);
	tuplesort_end(merge->added);
}

static BlockNumber
tail_start(const FsmMerge *merge, BlockNumber end, SiftFsmExtent home)
{
	const SiftExtent *run = merge->last.start < end ? &merge->last : &merge->before;

	if ((uint64) run->start + run->nblocks != end)
		return end;
	return run->start + (home.start == run->start ? home.nblocks : 0);
}

static void
split_runs(FsmMerge *merge, SiftFsmExtent home, BlockNumber cut, FsmOutput *out)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, split_runs_visits, count));
	SiftExtent	old;
	bool		more;

	tuplesort_rescan(merge->listed);
	more = fsm_sort_next(merge->listed, &old);
	sift_spool_rewind(merge->runs);
	for (Size i = 0; i < merge->nruns; i++)
	{
		SiftExtent	run;

		sift_spool_read(merge->runs, &run, sizeof(run));
		if (run.start == home.start)
		{
			run.start += home.nblocks;
			run.nblocks -= home.nblocks;
		}
		if (run.start == cut)
			continue;
		while (run.nblocks > 0)
		{
			int			k = sift_fsm_class_floor(run.nblocks);
			uint32		n = SIFT_FSM_CLASS_BLOCKS(k);

			while (more && old.start < run.start)
				more = fsm_sort_next(merge->listed, &old);
			if (more && old.start == run.start && old.nblocks == n)
				out[k].matched++;
			sift_spool_write(out[k].stream, &run.start, sizeof(BlockNumber));
			out[k].n++;
			run.start += n;
			run.nblocks -= n;
		}
	}
}

#endif
