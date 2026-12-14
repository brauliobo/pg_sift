/*
 * bm25/build/runs.c - the build: the directory entry of a segment, its limits, the runs of a group, the spill, the merge and the end of a segment,
 * and the documents of a page (sort, order check, analysis, flush).
 */
#include "bm25/build/int.h"
#include "core/progress.h"
#include "core/limits.h"
#include "core/memtrack.h"

/* Reserves the next directory entry; its generation is the entry's 1-based position */
static SiftSegEntry *
next_entry(BuildState *bs, uint64 *gen)
{
	SIFT_INVARIANT(bs->nsegs < SIFT_DIR_WIDE_MAX, "sift: build of \"%s\" ran out of directory entries", RelationGetRelationName(bs->index));
	if (bs->nsegs == bs->segcap)
	{
		int cap = Max(2 * bs->segcap, SIFT_DIR_FLAT_MAX);
		Size bytes = cap * sizeof(SiftSegEntry);

		bs->segs = bs->segs ? repalloc(bs->segs, bytes) : MemoryContextAlloc(bs->cxt, bytes);
		bs->segcap = cap;
	}
	*gen = bs->nsegs + 1;
	return &bs->segs[bs->nsegs++];
}

/*
 * Limits of a segment written from runs: what its largest term takes of the memory (see seg_postings), of
 * the postings of a term and of the dictionary (the writers fail beyond SIFT_BLOB_MAX and SIFT_DICT_MAX).
 */
typedef struct SegLimits
{
	uint64		docs;
	uint64		df;
	uint64		blob;
	uint64		dict;
} SegLimits;

static SegLimits
seg_limits(Size budget, bool f21)
{
	return (SegLimits) {PG_UINT64_MAX, sift_seg_postings(budget), sift_blob_max(f21), sift_dict_max(f21)};
}

/* What the runs of a segment add up to, an upper bound of what the merged run takes */
typedef struct RunSum
{
	uint64		docs;
	uint64		df;
	uint64		blob;
	uint64		dict;
} RunSum;

static RunSum
sum_with(RunSum sum, const SiftRun *run)
{
	sum.docs += run->ndocs;
	sum.df += run->maxdf;
	sum.blob += run->maxblob;
	sum.dict += run->dict;
	return sum;
}

static bool
sum_fits(RunSum sum, const SegLimits *lim)
{
	return sum.docs <= lim->docs && sum.df <= lim->df && sum.blob <= lim->blob && sum.dict <= lim->dict;
}

/*
 * The newest runs of one level are a block, which waits until it has fan-in runs: if no more come they are read by
 * the merge that writes the segment, with no pass of their own. Then its runs merge in groups of as many in a row as
 * fit a segment's limits (at most fan-in), each group into a run of the next level; a run that is alone in its
 * group, as large as it gets, is sealed: it stays as it is. Only runs of one level merge, so a posting is
 * merged a number of times logarithmic in the runs.
 */
#define SEALED_LEVEL	INT_MAX

static int
block_runs(SiftRun **runs, int nruns)
{
	int			m = 1;

	if (runs[nruns - 1]->level == SEALED_LEVEL)
		return 0;
	while (m < nruns && runs[nruns - 1 - m]->level == runs[nruns - 1]->level)
		m++;
	return m;
}

static int
group_runs(SiftRun **runs, int first, int nruns, int fanin, const SegLimits *lim)
{
	RunSum		sum = {0};
	int			last = first;

	for (; last < nruns && last - first < fanin && sum_fits(sum_with(sum, runs[last]), lim); last++)
		sum = sum_with(sum, runs[last]);
	return Max(last, first + 1);
}

/* Merges the block of the m newest runs in groups, as above; returns the number of runs left */
static int
merge_block(BuildState *bs, int m, int fanin, const SegLimits *lim, Size budget)
{
	int			first = bs->nruns - m;
	int			level = bs->runs[first]->level + 1;
	int			w = first;

	for (int i = first, last; i < bs->nruns; i = last)
	{
		SiftRun    *run = bs->runs[i];
		MemoryContext old = MemoryContextSwitchTo(bs->cxt);

		last = group_runs(bs->runs, i, bs->nruns, fanin, lim);
		if (last - i > 1)
			run = sift_merge_to_run(bs->runs + i, last - i, budget, &bs->home);
		MemoryContextSwitchTo(old);
		run->level = last - i > 1 ? level : SEALED_LEVEL;
		bs->runs[w++] = run;
	}
	return w;
}

Size
build_scan_left(const BuildState *bs)
{
	Size live = MemoryContextMemAllocated(bs->cxt, true);

	return bs->scan_budget - Min(live, bs->scan_budget);
}

/* Compaction can use the participant's inverted buffer space after the run closes. */
void
build_add_run(BuildState *bs, SiftRun *run)
{
	int fanin = sift_merge_fanin(bs->budget);
	SegLimits lim = seg_limits(bs->budget, bs->f21);
	int m;

	lim.docs = build_group_docs(bs);
	if (bs->nruns == bs->maxruns)
	{
		int cap = 2 * bs->maxruns;

		bs->runs = repalloc(bs->runs, cap * sizeof(SiftRun *));
		bs->maxruns = cap;
	}
	if (run->storage.mem < run->storage.len)
		bs->spills++;
	sift_progress_build_mem(MemoryContextMemAllocated(bs->cxt, true), bs->budget, bs->spills);
	bs->runs[bs->nruns++] = run;
	if (bs->home.resident_budget)
		bs->home.resident_used += sift_spool_resident(run->storage);
	if ((m = block_runs(bs->runs, bs->nruns)) >= fanin)
	{
		sift_inv_park(bs->inv);
		Size budget = Min(bs->budget, build_scan_left(bs));

		fanin = sift_merge_fanin(budget);
		do
			bs->nruns = merge_block(bs, m, fanin, &lim, budget);
		while ((m = block_runs(bs->runs, bs->nruns)) >= fanin);
		sift_inv_unpark(bs->inv);
	}
}

void
spill(BuildState *bs)
{
	int phase = bs->phase;

	MEM_SAMPLE();
	progress_phase(bs, PHASE_SPILL);
	SiftRun *run = sift_inv_spill_fileset(bs->inv, &bs->home);

	build_add_run(bs, run);
	progress_phase(bs, phase);
}

/* End of the runs from first on that go to one segment: their largest terms fit the limits together */
static int
group_end(SiftRun **runs, int first, int nruns, const SegLimits *lim)
{
	RunSum		sum = sum_with((RunSum) {0}, runs[first]);
	int			last = first + 1;

	for (; last < nruns && sum_fits(sum_with(sum, runs[last]), lim); last++)
		sum = sum_with(sum, runs[last]);
	return last;
}

static int
count_groups(SiftRun **runs, int nruns, const SegLimits *lim)
{
	int			n = 0;

	for (int first = 0; first < nruns; first = group_end(runs, first, nruns, lim))
		n++;
	return n;
}

/* The most postings the runs add up to: a limit of that size no longer divides them into groups */
static uint64
runs_df(SiftRun **runs, int nruns)
{
	uint64		df = 0;

	for (int i = 0; i < nruns; i++)
		df += runs[i]->maxdf;
	return df;
}

static void
progress_merge(uint64 done, uint64 total)
{
	int			params[] = {PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE};
	int64		values[] = {PHASE_MERGE, total, Min(done, total)};

	if (total == 0 || IsParallelWorker())
		return;
	sift_progress_build_phase("spill_merge", total);
	sift_progress_build_count(Min(done, total), total);
	pgstat_progress_update_multi_param(lengthof(params), params, values);
#ifdef SIFT_TESTING
	if (done == PROGRESS_DOCS && done < total)
		TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_MERGE_PROGRESS);
	if (done == total)
		TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_MERGE_DONE);
#endif
}

static void
progress_write(BuildState *bs)
{
	if (bs->scanned && !IsParallelWorker())
	{
		int			params[] = {PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE,
			PROGRESS_SCAN_BLOCKS_TOTAL, PROGRESS_SCAN_BLOCKS_DONE};
		int64		values[] = {PHASE_WRITE, bs->write_docs, bs->written, bs->write_blocks,
			(int64) ((double) bs->written * bs->write_blocks / Max(bs->write_docs, 1))};

		sift_progress_build_phase("write", bs->write_docs);
		pgstat_progress_update_multi_param(lengthof(params), params, values);
	}
	progress_phase(bs, PHASE_WRITE);
}

static bool
spool_ranges(BuildState *bs, SiftRun **runs, int nruns)
{
	if (!bs->shared)
		return false;
	if (TEST_KNOB(sift_test_range_bytes, 0) > 0)
		return true;
	for (int i = 0; i < nruns; i++)
		if (runs[i]->storage.mem < runs[i]->storage.len)
			return true;
	return false;
}

void
progress_segment(void *arg, uint64 docs)
{
	BuildState *bs = arg;
	uint64		done = bs->written + docs;
	int			params[] = {PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_SCAN_BLOCKS_DONE};
	int64		values[] = {PHASE_WRITE, done, (int64) ((double) done * bs->write_blocks / Max(bs->write_docs, 1))};

	if (!bs->scanned || IsParallelWorker())
		return;
	MEM_SAMPLE();
	sift_progress_build_count(done, bs->write_docs);
	pgstat_progress_update_multi_param(lengthof(params), params, values);
#ifdef SIFT_TESTING
	if (docs == PROGRESS_DOCS)
		TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_WRITE_PROGRESS);
#endif
}

static void
progress_written(BuildState *bs, const SiftSegEntry *entry)
{
	progress_segment(bs, entry->ndocs);
	bs->written += entry->ndocs;
}

static int
group_fanin(BuildState *bs, bool spool)
{
	return sift_merge_fanin(spool ? bs->shared->budget : bs->budget);
}

/* Writes the docs gathered since the last boundary as one or more segments */
void
end_segment(BuildState *bs)
{
	int			first = 0;
	uint64		gen;
	SiftSegEntry *entry;
	SegLimits	lim = seg_limits(bs->budget, bs->f21);
	/* the segment's writer has the scan memory of every participant */
	bool		small = build_scan_total(bs) <= BUILD_SMALL_SCAN;
	Size		write_budget = small ? bs->budget / 2 : bs->budget;
	/* the entries the segments still to come (one per forced boundary, and the last) leave */
	int			policy_max = Max(1, (int) sift_limit(max_segments, SIFT_DIR_POLICY_MAX));
	int			room = policy_max - bs->nsegs - (bs->nbounds - bs->nextbound);
	int			wide_room = SIFT_DIR_WIDE_MAX - bs->nsegs - (bs->nbounds - bs->nextbound);

	int			phase = bs->phase;
	RunHome    *home = &bs->home;

	lim.docs = build_group_docs(bs);
	if (bs->nruns == 0 && bs->inv && !sift_inv_empty(bs->inv) &&
		!sift_inv_write_fits(bs->inv, build_scan_left(bs)))
		spill(bs);
	if (bs->nruns == 0)
	{
		if (bs->inv && !sift_inv_empty(bs->inv))
		{
			entry = next_entry(bs, &gen);
			progress_write(bs);
			sift_inv_write_tracked(bs->inv, bs->wt, gen, &bs->ref, entry, progress_segment, bs);
			progress_written(bs, entry);
		}
		progress_phase(bs, bs->scanned ? PHASE_WRITE : phase);
		return;
	}
	if (bs->inv)
	{
		if (!sift_inv_empty(bs->inv))
			spill(bs);
		if (bs->scanned)
		{
			sift_inv_free(bs->inv);
			bs->inv = NULL;
		}
	}
	ereport(DEBUG2, errmsg("sift index \"%s\": merging %d runs into segments", RelationGetRelationName(bs->index), bs->nruns));
	/*
	 * Each segment merges runs whose largest terms fit the budget together. The directory holds a
	 * number of segments, though: a term is encoded whole, so when the budget would need more, fewer
	 * and larger segments are written, which take more memory than the budget in their largest terms.
	 */
	while (count_groups(bs->runs, bs->nruns, &lim) > room)
	{
		if (lim.df >= runs_df(bs->runs, bs->nruns))
		{
			/* lim.blob or lim.dict requires more segments than policy_max: spill into a wide chained directory */
			if (count_groups(bs->runs, bs->nruns, &lim) <= wide_room)
				break;
			ereport(ERROR,
					(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
					 errmsg("index \"%s\" would need more than %d segments", RelationGetRelationName(bs->index), SIFT_DIR_WIDE_MAX),
					 errhint("Index the table in parts, such as its partitions.")));
		}
		lim.df *= 2;
	}
	if (bs->scanned)
	{
		sift_progress_build_phase("spill_merge", bs->nruns);
		home->merge_done = home->merge_total = 0;
		for (int i = 0, last; i < bs->nruns; i = last)
		{
			int			n;
			bool		spool;

			last = group_end(bs->runs, i, bs->nruns, &lim);
			n = last - i;
			spool = spool_ranges(bs, bs->runs + i, n);
			home->merge_total += sift_shrink_work(bs->runs + i, n, group_fanin(bs, spool), bs->budget);
		}
		home->progress = progress_merge;
		if (home->merge_total)
			sift_progress_build_count(0, home->merge_total);
		else
			sift_progress_build_count(bs->nruns, bs->nruns);
	}
	/* Runs written into a segment report the merge phase, and its done count starts at zero. */
	if (bs->scanned && !IsParallelWorker() && bs->phase != PHASE_MERGE)
		pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, 0);
	progress_phase(bs, PHASE_MERGE);
	while (first < bs->nruns)
	{
		int			last = group_end(bs->runs, first, bs->nruns, &lim);
		int			n = last - first;
		bool		spool = spool_ranges(bs, bs->runs + first, n);
		int			fanin = group_fanin(bs, spool);

		if (n > fanin)
		{
			if (home->progress)
				progress_merge(home->merge_done, home->merge_total);
			progress_phase(bs, PHASE_MERGE);
			n = sift_shrink_runs(bs->runs + first, n, fanin, bs->budget, home);
		}
		entry = next_entry(bs, &gen);
		progress_write(bs);
		if (!bs->shared || !sift_ranges_write(bs, bs->runs + first, n, spool_ranges(bs, bs->runs + first, n), gen, entry))
			sift_runs_write_tracked(bs->runs + first, n, write_budget, bs->wt, gen, &bs->ref, entry, progress_segment, bs);
		for (int i = 0; i < n; i++)
			pfree(bs->runs[first + i]);
		progress_written(bs, entry);
		first = last;
	}
	SIFT_INVARIANT(!bs->scanned || home->merge_done == home->merge_total, "sift: build run merge work did not match its plan");
	bs->nruns = 0;
	progress_phase(bs, bs->scanned ? PHASE_WRITE : phase);
}

static int
pagedoc_cmp(const void *a, const void *b)
{
	return ItemPointerCompare(&((PageDoc *) a)->tid, &((PageDoc *) b)->tid);
}

/* The docs of a page come in tid order but for HOT chains, which report their root's tid: sort only when they do not */
static void
sort_page(PageDoc *docs, int ndocs)
{
	for (int i = 1; i < ndocs; i++)
		if (ItemPointerGetOffsetNumber(&docs[i - 1].tid) > ItemPointerGetOffsetNumber(&docs[i].tid))
		{
			qsort(docs, ndocs, sizeof(PageDoc), pagedoc_cmp);
			return;
		}
}

/* Docs are added in ascending key order: the buffer is spilled when the next doc is not above the last one (a page cut short by the text limit goes on with lower tids) */
void
check_order(BuildState *bs, ItemPointer tid)
{
	if (!sift_inv_after(bs->inv, tid))
		spill(bs);
}


static int
analyze_terms(BuildState *bs, const PageDoc *doc, const char *text, SiftTermFreq **terms, uint32 *dl)
{
	Size left = build_scan_left(bs);
	Size spill = sift_inv_spill_space(bs->inv);
	Size active = MemoryContextMemAllocated(bs->anctx, false);

	sift_analyzer_set_build_budget(bs->an, active + left - Min(left, spill));
	int n = sift_analyze_doc(bs->an, text, doc->len, terms, dl);

	return n >= 0 && doc->keyed ? sift_bm25_unique_terms(bs->an, *terms, n, doc->key, dl, terms) : n;
}

static bool
admit_terms(BuildState *bs, SiftTermFreq *terms, int n)
{
	Size left = build_scan_left(bs);
	Size reserve = sift_inv_spill_space(bs->inv) + (Size) n * 16;

	return sift_inv_admit(bs->inv, terms, n, left - Min(left, reserve));
}

bool
build_key_room(BuildState *bs, Size needed)
{
	Size left = build_scan_left(bs);

	if (needed <= left - Min(left, sift_inv_spill_space(bs->inv)))
		return false;
	flush_page(bs);
	build_analyzer_reset(bs);
	if (!sift_inv_empty(bs->inv))
		spill(bs);
	sift_inv_park(bs->inv);
	return true;
}

void
build_stream_doc(BuildState *bs, PageDoc *doc, const BuildText *source, const Datum *values, const bool *isnull)
{
	MemoryContext old;
	int phase = bs->phase;

	build_analyzer_reset(bs);
	if (!sift_inv_empty(bs->inv))
		spill(bs);
	sift_inv_park(bs->inv);
	progress_phase(bs, PHASE_SPILL);
	old = MemoryContextSwitchTo(bs->streamcxt);
	SiftRun *run = sift_build_document_run(bs, doc, source, values, isnull);

	MemoryContextSwitchTo(old);
	MemoryContextReset(bs->streamcxt);
	sift_inv_unpark(bs->inv);
	build_add_run(bs, run);
	progress_phase(bs, phase);
}

void
analyze_doc(BuildState *bs, PageDoc *doc, const char *text)
{
	SiftTermFreq *terms;
	uint32 dl;

	check_order(bs, &doc->tid);
	int n = analyze_terms(bs, doc, text, &terms, &dl);
	bool fits = n >= 0 && admit_terms(bs, terms, n);

	if (!fits && !sift_inv_empty(bs->inv))
	{
		spill(bs);
		if (n < 0)
			n = analyze_terms(bs, doc, text, &terms, &dl);
		fits = n >= 0 && admit_terms(bs, terms, n);
	}
	if (!fits)
		build_stream_doc(bs, doc, &(BuildText) {.buf = (char *) text, .len = doc->len}, NULL, NULL);
	else if (sift_inv_add_attrs(bs->inv, &doc->tid, terms, n, dl, doc->attrs, doc->nulls))
		spill(bs);
	bs->indexed++;
}

void
flush_page(BuildState *bs)
{
	sort_page(bs->docs, bs->ndocs);
	for (int i = 0; i < bs->ndocs; i++)
		analyze_doc(bs, &bs->docs[i], bs->text + bs->docs[i].off);
	bs->ndocs = 0;
	bs->text_len = 0;
	progress_docs(bs, false);
	CHECK_FOR_INTERRUPTS();
}
