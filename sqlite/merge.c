/*
 * merge.c - the merge of segments for the SQLite table: the engine's own (src/bm25/runs/runs.c, the merge of the PostgreSQL host
 * too) turns the live part of every input into a sorted run and merges the runs into one segment, in bounded memory. The output
 * is published and the inputs retired in the same SQLite transaction by two manifest updates, so a rollback or a crash at any
 * point leaves the old segments in place: there is nothing to resume, a repeated merge starts over from the manifest. Which
 * segments to merge is the shared policy (src/bm25/merge/merge.c).
 */
#include "api.h"

#include "bm25/segment/segment.h"
#include "bm25/runs.h"

#define TIER_BASE	(1024 * 1024)		/* segments below this size are one tier */

/* ---------- merge ---------- */

void
sq_merge(SqStore *st, const uint64 *gens, int n)
{
	const SqOptions *opt = sq_store_options(st);
	SiftScoreRef ref = {(float4) opt->base.k1, (float4) opt->base.b, 0};
	const SiftDirSnapshot *dir = sq_store_dir(st);
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift merge", ALLOCSET_DEFAULT_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftRun   **runs = palloc(n * sizeof(SiftRun *));
	int			nruns = 0;

	/* a retired segment leaves no edited page behind */
	sq_store_flush_pages(st);
	for (int g = 0; g < n; g++)
	{
		SiftSegment *seg;
		SiftRun    *run;
		int			i = 0;

		while (i < dir->nsegs && dir->segs[i].gen != gens[g])
			i++;
		if (i == dir->nsegs)
			elog(ERROR, "sift: segment %llu is not in the directory", (unsigned long long) gens[g]);
		seg = sift_seg_open(sq_store_rel(st), &dir->segs[i], cx);
		run = sift_run_from_segment(seg, &ref, cx);
		sift_seg_close(seg);
		if (run)
			runs[nruns++] = run;
	}
	if (nruns > 0)
	{
		SiftWriteTarget *wt = sift_wt_begin(sq_store_rel(st), SIFT_WRITE_SHARED);
		SiftSegEntry entry;

		sift_runs_write(runs, nruns, wt, sq_store_new_gen(st), &ref, &entry);
		entry.reserved = sq_wt_first(wt);
		sift_wt_finish(wt);
		sq_store_publish(st, &entry);
	}
	for (int g = 0; g < n; g++)
		sq_store_retire(st, gens[g]);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* ---------- policy: bm25/merge/merge.c, with the tiers starting at 1 MiB ---------- */

/* STOR[STOR-PORT-03]: SQLite 24KiB min seg per autocommit txn + 25% dead-doc merge trigger (vs 50%) */
int
sq_merge_pick(SqStore *st, bool force, int fanin, uint64 *sel)
{
	SiftMergePolicy pol = {TIER_BASE, fanin};
	SiftSegEntry in[SIFT_DIR_POLICY_MAX];
	int			n = sift_merge_pick(sq_store_rel(st), &pol, sq_store_dir(st), force, in);

	for (int i = 0; i < n; i++)
		sel[i] = in[i].gen;
	return n;
}
