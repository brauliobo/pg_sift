/*
 * bm25/build/build.c - the PostgreSQL side of the build: heap scan, parallel workers and leader, ambuild and ambuildempty
 * The inverted buffer, the runs and their merge are shared with the other hosts (bm25/inv.c, bm25/runs/runs.c); the spill,
 * merge and segment writing of the build, and the page documents, are in build_runs.c.
 */
#include "core/build_progress.h"
#include "bm25/build/int.h"

#include "access/detoast.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"
#include "utils/wait_event.h"

#include "bm25/deadkeys.h"
#include "bm25/estimate.h"
#include "bm25/prefix.h"
#include "bm25/wmemo.h"
#include "core/progress.h"
#include "core/format_ux.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"

#ifdef SIFT_TESTING
/* The gate of a progress phase: the progress values are what pg_stat_progress_create_index shows, the gates are IDs of the registry */
static void
progress_gate(int phase)
{
	switch (phase)
	{
		case PHASE_SCAN:
			TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SCAN);
			break;
		case PHASE_SPILL:
			TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SPILL);
			break;
		case PHASE_MERGE:
			TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_MERGE);
			break;
		case PHASE_WRITE:
			TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_WRITE);
			break;
	}
}
#endif

char *
sift_ambuildphasename(int64 phase)
{
	switch (phase)
	{
		case PROGRESS_CREATEIDX_SUBPHASE_INITIALIZE:
			return "initializing";
		case PHASE_SCAN:
			return "scanning table";
		case PHASE_SPILL:
			return "spilling runs";
		case PHASE_MERGE:
			return "merging runs";
		case PHASE_WRITE:
			return "writing segments";
		default:
			return NULL;
	}
}

/* Only the leader (or a serial build) has a progress to report; a worker's docs go to it with progress_docs */
void
progress_phase(BuildState *bs, int phase)
{
	if (bs->phase == phase)
		return;
	bs->phase = phase;
	if (IsParallelWorker())
		return;
	pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, phase);
#ifdef SIFT_TESTING
	progress_gate(phase);
#endif
}

/*
 * The docs analyzed since the last report, at least PROGRESS_DOCS of them unless all is set. A worker's
 * reach the leader as progress messages, which it handles even while its own scan waits on a row; it
 * drains the last ones before the merge takes tuples_done over (wait_for_scans).
 */
void
progress_docs(BuildState *bs, bool all)
{
	if (bs->indexed - bs->reported < (all ? 1 : PROGRESS_DOCS))
		return;
	sift_progress_build_rows(bs->indexed - bs->reported);
	pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, (int64) (bs->indexed - bs->reported));
	bs->reported = bs->indexed;
}
typedef struct BuildKey
{
	uint64		key;
	ItemPointerData tid;
} BuildKey;

static SiftSpoolRef *
partition_keys(SiftBuildShared *shared, int source, int partition)
{
	SiftSpoolRef *keys = (SiftSpoolRef *) ((char *) shared + shared->unique_offset);

	return &keys[source * shared->unique_partitions + partition];
}

static const char *
unique_file(int source, int partition)
{
	static char name[40];

	snprintf(name, sizeof(name), "sift-unique-%d-%d", source, partition);
	return name;
}

static void
build_key(BuildState *bs, ItemPointer tid, uint64 key)
{
	SiftBuildShared *shared = bs->shared;

	if (shared)
	{
		int			p = key % shared->unique_partitions;
		BuildKey	row = {.key = key,.tid = *tid};

		if (bs->unique_keys[p] == NULL)
		{
			MemoryContext old = MemoryContextSwitchTo(bs->cxt);

			bs->unique_keys[p] = sift_spool_shared(sift_build_spool_arena(shared), &shared->fileset.fs,
												 unique_file(bs->home.worker, p));
			MemoryContextSwitchTo(old);
		}
		sift_spool_write(bs->unique_keys[p], &row, sizeof(row));
	}
	else
		sift_unique_build_add(bs->uniq, tid, key);
}

static void
export_keys(BuildState *bs)
{
	for (int p = 0; p < bs->shared->unique_partitions; p++)
		if (bs->unique_keys[p])
			*partition_keys(bs->shared, bs->home.worker, p) = sift_spool_export(bs->unique_keys[p]);
}

void
sift_build_unique_partition(SiftBuildShared *shared, Relation heap, Relation index, int partition)
{
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift unique build partition");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftUniqueBuild *ub = sift_unique_build_begin(heap, index, cxt, shared->budget);

	for (int source = 0; source < shared->unique_sources; source++)
	{
		SiftSpoolRef ref = *partition_keys(shared, source, partition);
		const char *name = unique_file(source, partition);
		SiftSpool  *keys = sift_spool_open(sift_build_spool_arena(shared), &shared->fileset.fs, name, ref);

		for (uint64 pos = 0; pos < ref.len; pos += sizeof(BuildKey))
		{
			BuildKey	row;

			sift_spool_read(keys, &row, sizeof(row));
			sift_unique_build_add(ub, &row.tid, row.key);
		}
		MEM_SAMPLE();
		sift_spool_close(keys);
		sift_spool_delete(sift_build_spool_arena(shared), &shared->fileset.fs, name, ref);
	}
	sift_unique_build_end(ub);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	MEM_SAMPLE();
}

static Size
document_allocations(BuildState *bs, const Datum *values, const bool *isnull, bool *convert)
{
	int n = IndexRelationGetNumberOfKeyAttributes(bs->index);
	Size bytes = 0;
	Size text = n - 1;

	for (int k = 0; k < n; k++)
	{
		if (isnull[k])
			continue;
		if (OidIsValid(bs->keys.out[k].fn_oid))
		{
			*convert = true;
			return 0;
		}
		struct varlena *datum = sift_build_datum(values[k]);
		Datum d = PointerGetDatum(datum);
		Size raw = toast_raw_datum_size(d);

		text += raw - VARHDRSZ;
		if (VARATT_IS_EXTERNAL(datum) || VARATT_IS_COMPRESSED(datum))
			bytes += raw + toast_datum_size(d) + ALLOCSET_SMALL_MAXSIZE;
	}

	return bytes + (n > 1 ? text + ALLOCSET_SMALL_MAXSIZE : 0);
}

static void
build_buffer_doc(BuildState *bs, PageDoc *doc, const char *data)
{
	if (bs->ndocs == bs->maxdocs || bs->text_len + doc->len > bs->page_text)
		flush_page(bs);
	if (doc->len > bs->page_text)
		analyze_doc(bs, doc, data);
	else
	{
		doc->off = bs->text_len;
		memcpy(bs->text + doc->off, data, doc->len);
		bs->text_len += doc->len;
		bs->docs[bs->ndocs++] = *doc;
	}
}

static void
build_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state)
{
	BuildState *bs = state;
	PageDoc doc = {.tid = *tid};
	BlockNumber blk = ItemPointerGetBlockNumber(tid);
	int n = IndexRelationGetNumberOfKeyAttributes(index);
	bool has_text = false;

	for (int i = 0; i < n; i++)
		has_text |= !isnull[i];
	if (!has_text && !(index->rd_index->indisunique && index->rd_index->indnullsnotdistinct))
		return;
	if (blk != bs->page)
	{
		flush_page(bs);
		bs->page = blk;
		for (; bs->nextbound < bs->nbounds && blk >= bs->bounds[bs->nextbound]; bs->nextbound++)
			end_segment(bs);
	}
	if (bs->attr_layout)
		sift_build_attr_capture(bs, &doc, values, isnull);

	bool convert = false;
	Size bytes = document_allocations(bs, values, isnull, &convert);
	Size left = build_scan_left(bs);
	Size spill = sift_inv_spill_space(bs->inv);
	MemoryContext old = MemoryContextSwitchTo(bs->tmpcxt);

	doc.keyed = sift_bm25_keys_unique(&bs->keys, values, isnull, &doc.key);
	if (doc.keyed && alive)
		build_key(bs, tid, doc.key);
	if (convert)
	{
		char buf[BLCKSZ];
		BuildText source = {.buf = buf, .cap = sizeof(buf)};

		sift_build_key_text(bs, &source, values, isnull);
		doc.len = source.len;
		if (source.file)
		{
			flush_page(bs);
			build_stream_doc(bs, &doc, &source, NULL, NULL);
			BufFileClose(source.file);
			bs->indexed++;
		}
		else
			build_buffer_doc(bs, &doc, buf);
	}
	else if (bytes > left - Min(left, spill))
	{
		flush_page(bs);
		build_stream_doc(bs, &doc, NULL, values, isnull);
		bs->indexed++;
	}
	else
	{
		text *t = sift_bm25_keys_doc(&bs->keys, values, isnull, bs->tmpcxt);
		doc.len = VARSIZE_ANY_EXHDR(t);
		build_buffer_doc(bs, &doc, VARDATA_ANY(t));
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(bs->tmpcxt);
	progress_docs(bs, false);
#ifdef SIFT_TESTING
	if (sift_test_page_text)
		mem_sample();
#endif
}

static void
publish(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	BuildState *bs = arg;

	meta->next_gen = bs->nsegs + 1;
	memcpy(dir->segs, bs->segs, bs->nsegs * sizeof(SiftSegEntry));
	dir->nsegs = bs->nsegs;
	for (int i = 0; i < bs->nsegs; i++)
	{
		meta->ndocs += bs->segs[i].ndocs;
		meta->sum_dl += bs->segs[i].sum_dl;
	}
}

static void
init_bounds(BuildState *bs, Relation heap, int nsegments)
{
	BlockNumber nblocks = sift_vis_nblocks(heap);

	bs->bounds = palloc(Max(nsegments, 1) * sizeof(BlockNumber));
	for (int i = 1; i < nsegments; i++)
	{
		BlockNumber b = (BlockNumber) ((uint64) nblocks * i / nsegments);

		if (b > 0 && (bs->nbounds == 0 || b > bs->bounds[bs->nbounds - 1]))
			bs->bounds[bs->nbounds++] = b;
	}
}

void
build_analyzer_reset(BuildState *bs)
{
	MemoryContextReset(bs->anctx);
	bs->an = sift_analyzer_create(&bs->cfg, bs->anctx);
	sift_analyzer_set_positions(bs->an, bs->positions);
	sift_analyzer_set_build_budget(bs->an, bs->scan_budget);
}

/* Allocates the build state; the caller switches to bs->cxt for the scan */
static BuildState *
build_begin(Relation index, const SiftOptions *opts, Size budget, Size fill, Size scan_budget, bool f21)
{
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift build", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cxt);
	BuildState *bs = palloc0(sizeof(BuildState));

	bs->cxt = cxt;
	sift_analyzer_config_from_index(index, &bs->cfg);
	bs->index = index;
	bs->f21 = f21;
	bs->analyzer_hash = bs->cfg.hash;
	strlcpy(bs->analyzer_config, bs->cfg.tsconfig, sizeof(bs->analyzer_config));
	bs->scancxt = AllocSetContextCreate(bs->cxt, "sift build scan", ALLOCSET_SMALL_SIZES);
	bs->tmpcxt = AllocSetContextCreate(bs->scancxt, "sift build tuple", ALLOCSET_SMALL_SIZES);
	bs->anctx = AllocSetContextCreate(bs->scancxt, "sift build analyzer", ALLOCSET_SMALL_SIZES);
	bs->streamcxt = AllocSetContextCreate(bs->scancxt, "sift build document run", ALLOCSET_SMALL_SIZES);
	bs->positions = opts->positions && !bs->cfg.keyword;
	bs->budget = budget;
	bs->scan_budget = scan_budget;
	bs->key_space = sift_build_key_space(index);
	build_analyzer_reset(bs);
	sift_bm25_doc_keys(index, &bs->keys, bs->scancxt);
	bs->inv = sift_inv_create(bs->budget, bs->cxt, bs->positions);
	sift_inv_set_build_limit(bs->inv, scan_budget, fill);
	sift_inv_f21(bs->inv, f21);
	bs->attr_layout = sift_build_attr_layout(index, bs->attr_types);
	sift_inv_attrs(bs->inv, bs->attr_layout);
	if (bs->cfg.nfields)
		sift_inv_fields(bs->inv, bs->cfg.nfields);
	bs->page_text = Min(TEST_KNOB(sift_test_page_text, BLCKSZ), BLCKSZ);
	bs->ref = (SiftScoreRef) {(float4) opts->k1, (float4) opts->b, 0};
	bs->page = InvalidBlockNumber;
	bs->maxdocs = BLCKSZ / sizeof(PageDoc);
	MemoryContextSwitchTo(bs->scancxt);
	bs->docs = palloc(bs->maxdocs * sizeof(PageDoc));
	bs->text = palloc(bs->page_text);
	MemoryContextSwitchTo(bs->cxt);
	bs->maxruns = 16;
	bs->runs = palloc(bs->maxruns * sizeof(SiftRun *));
	MemoryContextSwitchTo(old);
#ifdef SIFT_TESTING
	mem_watch(bs->cxt);
#endif
	return bs;
}

/* Scans the heap, or this participant's share of a parallel scan, into the inverted buffer and its runs */
static double
build_scan(BuildState *bs, Relation heap, IndexInfo *info, TableScanDesc scan, bool progress)
{
	double		reltuples = table_index_build_scan(heap, bs->index, info, scan != NULL, progress, build_cb, bs, scan);

	flush_page(bs);
	MEM_SAMPLE();
	MemoryContextDelete(bs->scancxt);
	progress_docs(bs, true);
	return reltuples;
}

/*
 * A synchronized scan starts mid-heap and wraps around, but every participant needs ascending keys.
 * The scan decides at initialization, so the setting only matters here.
 */
static void
init_scan(Relation heap, SiftBuildShared *shared, Snapshot snapshot)
{
	int			nest = NewGUCNestLevel();

	set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	table_parallelscan_initialize(heap, SCAN_OF(shared), snapshot);
	AtEOXact_GUC(false, nest);
}

static Size
build_participant_minimum(Relation index, bool unique)
{
	Oid types[SIFT_ATTR_MAXCOLS];
	SiftAnalyzerConfig cfg;
	uint16 attrs = sift_build_attr_layout(index, types);
	Size page = 2 * BLCKSZ;
	Size contexts = 6 * ALLOCSET_SMALL_MAXSIZE;
	Size writes = (unique ? UNIQUE_PARTITIONS : 0) * BLCKSZ;

	sift_analyzer_config_from_index(index, &cfg);
	Size workspace = Max(sift_inv_build_space(cfg.nfields, attrs), sift_build_document_space());

	return page + contexts + writes + Max(workspace, sift_build_key_space(index));
}

#define BUILD_LARGE_BUDGET	((Size) 16 << 20)

static int
budget_split(Size total, int requested, Size minimum, Size *scan, Size *spool)
{
	Size available = total - Min(total / 8, (Size) 32 * BLCKSZ);
	Size spool_floor = total / 16;
	int participants = Min((Size) requested + 1, (available - spool_floor) / minimum);

	if (participants < 2)
		return 0;
	Size workspace = Max(total / 8, participants * minimum);
	Size preferred = Max(workspace, Min(available - spool_floor, total * 5 / 6));

	/* Small jobs trade spare arena blocks for larger local merge buffers. */
	*scan = MAXALIGN_DOWN((total >= BUILD_LARGE_BUDGET ? workspace : preferred) / participants);
	*spool = available - *scan * participants;
	return participants - 1;
}

/* NULL when no worker could be started: the leader then builds alone */
static SiftParLeader *
begin_parallel(Relation heap, Relation index, IndexInfo *info, bool f21, Size total, bool unique, Size minimum)
{
	Size		scan_budget,
				spool_budget;
	int			nworkers = budget_split(total, info->ii_ParallelWorkers, minimum, &scan_budget, &spool_budget);

	if (nworkers < 1)
		return NULL;
	SiftParLeader *ldr = sift_par_enter(info->ii_Concurrent);
	Size		scan_end = MAXALIGN(add_size(BUFFERALIGN(sizeof(SiftBuildShared)), table_parallelscan_estimate(heap, ldr->snapshot)));
	int			participants = nworkers + 1;
	Size		parts_offset;
	int			partitions = unique ? Min(participants * 2, UNIQUE_PARTITIONS) : 0;
	Size		unique_offset;
	Size		spool_offset;
	Size		spool_size;
	Size		shared_size;
	SiftBuildShared *shared;

	unique_offset = scan_end;
	parts_offset = add_size(unique_offset, mul_size(sizeof(SiftSpoolRef), (Size) participants * partitions));
	spool_offset = parts_offset;
#ifdef SIFT_TESTING
	spool_offset = add_size(parts_offset, mul_size(sizeof(Size), participants));
#endif
	spool_budget -= mul_size(nworkers, RANGE_QUEUE_BYTES);
	spool_size = sift_spool_arena_size(spool_budget);
	shared_size = add_size(MAXALIGN(add_size(spool_offset, spool_size)), mul_size(nworkers, RANGE_QUEUE_BYTES));
	if (!sift_par_setup(ldr, "sift_build_worker", nworkers, shared_size, mul_size(sizeof(SiftBuildPart), nworkers), NULL))
		return NULL;
	shared = ldr->shared;
	MemSet(shared, 0, sizeof(SiftBuildShared));
	shared->common = (SiftParCommon) {RelationGetRelid(heap), RelationGetRelid(index), info->ii_Concurrent};
	shared->nparticipants = participants;
	shared->scan_budget = scan_budget;
	shared->budget = total >= BUILD_LARGE_BUDGET ? scan_budget : Min(scan_budget / 2, (Size) 256 << 10);
	shared->unique_offset = unique_offset;
	shared->spool_offset = spool_offset;
	shared->queue_offset = MAXALIGN(add_size(spool_offset, spool_size));
	shared->resident_budget = spool_budget / participants;
#ifdef SIFT_TESTING
	shared->part_live_offset = parts_offset;
#endif
	shared->unique_partitions = partitions;
	MemSet((char *) shared + unique_offset, 0, spool_offset - unique_offset);
	sift_spool_arena_init(sift_build_spool_arena(shared), spool_budget);
	shared->f21 = f21;
	ConditionVariableInit(&shared->ranges.cv);
	ConditionVariableInit(&shared->scan_cv);
	SharedFileSetInit(&shared->fileset, ldr->pcxt->seg);
	SpinLockInit(&shared->mutex);
	init_scan(heap, shared, ldr->snapshot);
	return sift_par_launch(ldr, "sift", index, nworkers, NULL) ? ldr : NULL;
}

static void
wait_for_scans(SiftBuildShared *shared, int nworkers)
{
	ConditionVariablePrepareToSleep(&shared->scan_cv);
	for (;;)
	{
		bool		done;

		SpinLockAcquire(&shared->mutex);
		done = shared->nscanned == nworkers;
		SpinLockRelease(&shared->mutex);
		if (done)
			break;
		ConditionVariableSleep(&shared->scan_cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	}
	ConditionVariableCancelSleep();
	sift_read_parallel_messages();
	TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SCAN_DONE);
}

/* Waits for the workers to hand their runs over and adds them to the leader's; returns the tuple counts through res */
static void
adopt_runs(SiftParLeader *ldr, BuildState *bs, IndexBuildResult *res)
{
	SiftBuildShared *shared = ldr->shared;
	SiftBuildPart *parts = ldr->parts;

	wait_for_scans(shared, ldr->pcxt->nworkers_launched);
	for (int w = 0; w < ldr->pcxt->nworkers_launched; w++)
	{
		const SiftBuildPart *part = &parts[w];
		SiftSpoolArena *arena = sift_build_spool_arena(shared);
		SiftSpool  *manifest = sift_spool_open(arena, &shared->fileset.fs, sift_run_file(w, -1), part->runs);

		for (int i = 0; i < part->nruns; i++)
		{
			SiftBuildRun meta;
			SiftRun    *run;

			sift_spool_read(manifest, &meta, sizeof(meta));
			run = palloc(offsetof(SiftRun, sum_fdl) + (Size) meta.nfields * sizeof(uint64));
			if (bs->nruns == bs->maxruns)
			{
				bs->maxruns *= 2;
				bs->runs = repalloc(bs->runs, (Size) bs->maxruns * sizeof(SiftRun *));
			}
			*run = (SiftRun) {.ndocs = meta.ndocs,.sum_dl = meta.sum_dl,.trailer = meta.trailer,
				.maxdf = meta.maxdf,.maxblob = meta.maxblob,.dict = meta.dict,
				.fileset = &shared->fileset.fs,.worker = w,.id = meta.id,
				.arena = arena,.storage = meta.storage,.nfields = meta.nfields};
			memcpy(run->sum_fdl, meta.sum_fdl, (Size) meta.nfields * sizeof(uint64));
			bs->runs[bs->nruns++] = run;
		}
		sift_spool_close(manifest);
		sift_spool_delete(arena, &shared->fileset.fs, sift_run_file(w, -1), part->runs);
	}
	res->heap_tuples = shared->reltuples;
	res->index_tuples = shared->indexed;
#ifdef SIFT_TESTING
	sift_test_build_peak = Max(sift_test_build_peak, shared->peak_kb);
#endif
}

static void
add_counts(SiftBuildShared *shared, double reltuples, double indexed)
{
	SpinLockAcquire(&shared->mutex);
	shared->reltuples += reltuples;
	shared->indexed += indexed;
	SpinLockRelease(&shared->mutex);
}

/* End of the runs from first on that one segment holds together, as end_segment groups them: what their largest terms and dictionaries add up to fits its limits */
static int
segment_group_end(SiftRun **runs, int first, int nruns, Size budget, bool f21, uint64 maxdocs)
{
	uint64		docs = runs[first]->ndocs,
				df = runs[first]->maxdf,
				blob = runs[first]->maxblob,
				dict = runs[first]->dict;
	int			last = first + 1;

	for (; last < nruns; last++)
	{
		docs += runs[last]->ndocs;
		df += runs[last]->maxdf;
		blob += runs[last]->maxblob;
		dict += runs[last]->dict;
		if (docs > maxdocs || df > sift_seg_postings(budget) || blob > sift_blob_max(f21) || dict > sift_dict_max(f21))
			break;
	}
	return last;
}

/*
 * Merges the runs of each segment group down to its share of target. The leader retains
 * at least one run per group so that runs never cross segment boundaries here.
 */
static int
shrink_by_group(BuildState *bs, int target)
{
	int			ngroups = 0,
				kept = 0,
				nruns = bs->nruns;
	SiftRun **runs = bs->runs;
	Size budget = bs->budget;
	uint64 maxdocs = build_group_docs(bs);

	for (int first = 0; first < nruns; first = segment_group_end(runs, first, nruns, budget, bs->f21, maxdocs))
		ngroups++;
	for (int first = 0, last; first < nruns; first = last)
	{
		int			n;

		last = segment_group_end(runs, first, nruns, budget, bs->f21, maxdocs);
		n = sift_shrink_runs(runs + first, last - first, Max(1, target / ngroups), budget, &bs->home);
		memmove(runs + kept, runs + first, n * sizeof(SiftRun *));
		kept += n;
	}
	return kept;
}

/*
 * Spills what is left, merges the runs down to a share of what the leader merges at once (the participants together have its budget) and
 * makes them readable by the leader: the participants shrink their runs side by side, the leader would one after the other
 */
static void
hand_over_runs(BuildState *bs, SiftBuildPart *part)
{
	MemoryContext old = MemoryContextSwitchTo(bs->cxt);
	SiftBuildShared *shared = bs->shared;
	int			worker = bs->home.worker;
	int			target = Max(1, sift_merge_fanin(shared->budget) / shared->nparticipants);
	SiftSpool  *manifest;
	bool		files = false;

	if (!sift_inv_empty(bs->inv))
		spill(bs);
	sift_inv_free(bs->inv);
	bs->inv = NULL;
	for (int i = 0; i < bs->nruns; i++)
		files |= bs->runs[i]->storage.mem < bs->runs[i]->storage.len;
	if (files)
		bs->nruns = shrink_by_group(bs, target);
	manifest = sift_spool_shared(bs->home.arena, &shared->fileset.fs, sift_run_file(worker, -1));
	for (int i = 0; i < bs->nruns; i++)
	{
		SiftRun    *r = bs->runs[i];
		SiftBuildRun meta = {.storage = r->storage,.id = r->id,.ndocs = r->ndocs,
			.sum_dl = r->sum_dl,.trailer = r->trailer,.maxdf = r->maxdf,.maxblob = r->maxblob,.dict = r->dict,.nfields = r->nfields};

		memcpy(meta.sum_fdl, r->sum_fdl, (Size) r->nfields * sizeof(uint64));
		sift_spool_write(manifest, &meta, sizeof(meta));
	}
	*part = (SiftBuildPart) {.nruns = bs->nruns,.runs = sift_spool_export(manifest)};
	MemoryContextSwitchTo(old);
}

PGDLLEXPORT void sift_build_worker(dsm_segment *seg, shm_toc *toc);

void
sift_build_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	SiftBuildShared *shared;
	SiftBuildPart *parts;
	BuildState *bs;
	double		reltuples;
	SiftMemTracker mt_bm25_build_worker;

	sift_par_worker_begin(&w, toc);
	shared = w.shared;
	parts = w.parts;
	SharedFileSetAttach(&shared->fileset, seg);
	SiftOptions opts = *sift_index_options(w.index);
	MemoryContext root = sift_mem_allocset_create(CurrentMemoryContext, "sift build participant");
	MemoryContext old = MemoryContextSwitchTo(root);

	bs = build_begin(w.index, &opts, shared->budget, shared->budget, shared->scan_budget, shared->f21);
	bs->shared = shared;
	bs->home = (RunHome) {.fileset = &shared->fileset.fs,.arena = sift_build_spool_arena(shared),
		.worker = ParallelWorkerNumber, .resident_budget = shared->resident_budget};
#ifdef SIFT_TESTING
	mem_track(shared, ParallelWorkerNumber);
#endif
	sift_mem_init_sub(&mt_bm25_build_worker, "bm25_build_worker", bs->cxt, false, shared->scan_budget);
	reltuples = build_scan(bs, w.heap, w.info, sift_table_beginscan_parallel(w.heap, SCAN_OF(shared)), false);
	sift_mem_assert_within(&mt_bm25_build_worker);
	hand_over_runs(bs, &parts[ParallelWorkerNumber]);
	export_keys(bs);
	add_counts(shared, reltuples, bs->indexed);
	MEM_SAMPLE();
	MemoryContextSwitchTo(root);
	MemoryContextDelete(bs->cxt);
#ifdef SIFT_TESTING
	mem_watch(root);
	mem_sample();
#endif
	sift_progress_checkpoint();
	SpinLockAcquire(&shared->mutex);
	shared->nscanned++;
	SpinLockRelease(&shared->mutex);
	ConditionVariableSignal(&shared->scan_cv);
	sift_ranges_worker(shared, w.heap, w.index, seg);
	MEM_SAMPLE();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(root);
	sift_par_worker_end(&w);
}

/* One line for a build that took a while or indexed many documents, none for the small and quick ones of a script or a test */
static void
say_built(Relation index, double docs, int nsegs, int64 us)
{
	char		count[SIFT_UX_QUANTITY],
				took[SIFT_UX_QUANTITY],
				size[SIFT_UX_QUANTITY];

	if (!sift_ux_should_emit_build(us, (uint64) docs, false, false))
		return;
	ereport(NOTICE,
			(errmsg("sift index \"%s\": built %s docs in %s (%s, %d segments, Format %u.%u)", RelationGetRelationName(index),
					sift_fmt_count(count, sizeof(count), (uint64) docs), sift_fmt_duration(took, sizeof(took), us),
					sift_fmt_bytes(size, sizeof(size), (uint64) RelationGetNumberOfBlocks(index) * BLCKSZ), nsegs, SIFT_FORMAT_MAJOR, SIFT_FORMAT_MINOR)));
}

/*
 * ON COMMIT DELETE ROWS, and a TRUNCATE of a table made in the transaction, build the index again in its truncated file, where the generations of the segments start
 * again: what the backend keeps of the file's segments (their bytes, unions, dead docs, memos and estimates) names the contents before and goes with them
 */
static void
forget_file(Relation index)
{
	sift_segcache_drop_file(&index->rd_locator);
	sift_prefix_drop_file(&index->rd_locator);
	sift_deadkeys_drop_file(&index->rd_locator);
	sift_wide_memo_drop_file(&index->rd_locator);
	sift_estimate_drop_file(&index->rd_locator);
}

static void
drop_run_files(void *arg)
{
	FileSetDeleteAll(arg);
}

IndexBuildResult *
sift_ambuild(Relation heap, Relation index, IndexInfo *info)
{
	SiftOptions opts = *sift_index_options(index);
	IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
	SiftParLeader *ldr = NULL;
	BuildState *bs;
	MemoryContext old;
	MemoryContext unique_cxt = NULL;
	TimestampTz began = GetCurrentTimestamp();
	Size		total_budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	bool		unique = index->rd_index->indisunique;
	Size		minimum = build_participant_minimum(index, unique);
	Size		reserve = unique ? MAXALIGN_DOWN(total_budget / 8) : 0;
	Oid			attr_types[SIFT_ATTR_MAXCOLS];
	uint16		attrs = sift_build_attr_layout(index, attr_types);
	bool		f21 = sift_format_version >= SIFT_F2_FMT_2_1;

#ifdef SIFT_TESTING
	mem_clear();
	if (sift_test_create_format1)
		f21 = false;
#endif
	if (heap->rd_tableam != GetHeapamTableAmRoutine() && !sift_tbl_is_table(heap))
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
				 errmsg("sift indexes require a heap or sift_table table"),
				 errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
	if (total_budget < minimum)
		ereport(ERROR,
				(errcode(ERRCODE_INSUFFICIENT_RESOURCES),
				 errmsg("maintenance_work_mem is too low to build sift index \"%s\"", RelationGetRelationName(index)),
				 errhint("Set maintenance_work_mem to at least %zu kB.", minimum / 1024)));
	sift_progress_build(heap, index, "scan");
	if (heap->rd_rel->reltuples > 0)
		sift_progress_build_phase("scan", heap->rd_rel->reltuples);
	forget_file(index);
	if (opts.build_segments == 0 && info->ii_ParallelWorkers > 0)
	{
		SiftAnalyzerConfig cfg;

		/* the options are refused here: a worker that refuses them first reports the error to the leader with the context of the worker */
		sift_analyzer_config_from_index(index, &cfg);
		ldr = begin_parallel(heap, index, info, f21, total_budget, unique, minimum);
	}
	if (ldr)
	{
		SiftBuildShared *shared = ldr->shared;

		bs = build_begin(index, &opts, shared->budget, shared->budget, shared->scan_budget, f21);
	}
	else
	{
		/* the buffer fills the budget; the run merges and the segment writes, which hold their readers and writers besides, a part */
		Size workspace = total_budget - reserve;
		Size spill = sift_inv_build_space(0, attrs) + 4 * BLCKSZ;

		bs = build_begin(index, &opts, Max(spill, workspace / (attrs || unique ? 8 : 4)), workspace, total_budget, f21);
	}
	old = MemoryContextSwitchTo(bs->cxt);
	SiftMemTracker mt_bm25_build;

	if (unique && !ldr)
	{
		unique_cxt = AllocSetContextCreate(bs->cxt, "sift build unique keys", ALLOCSET_SMALL_SIZES);
		bs->uniq = sift_unique_build_begin(heap, index, unique_cxt, reserve);
	}

	sift_mem_init_sub(&mt_bm25_build, "bm25_build", bs->cxt, false,
					  ldr ? ((SiftBuildShared *) ldr->shared)->budget * ((SiftBuildShared *) ldr->shared)->nparticipants : total_budget);
	if (ldr == NULL)
	{
		MemoryContextCallback *cleanup = palloc(sizeof(*cleanup));

		bs->home.fileset = palloc(sizeof(FileSet));
		FileSetInit(bs->home.fileset);
		*cleanup = (MemoryContextCallback) {.func = drop_run_files,.arg = bs->home.fileset};
		MemoryContextRegisterResetCallback(bs->cxt, cleanup);
		init_bounds(bs, heap, opts.build_segments);
	}
	else
	{
		/* the leader's runs are files of the fileset too: the participants read them to write the terms */
		bs->shared = ldr->shared;
		bs->pcxt = ldr->pcxt;
		bs->home = (RunHome) {.fileset = &bs->shared->fileset.fs,.arena = sift_build_spool_arena(bs->shared),
			.worker = ldr->pcxt->nworkers_launched, .resident_budget = bs->shared->resident_budget};
#ifdef SIFT_TESTING
		mem_track(bs->shared, bs->home.worker);
#endif
	}
	if (!ldr)
	{
		bs->wt = sift_wt_begin(index, SIFT_WRITE_BULK);
		sift_wt_bulk_pages(bs->wt, total_budget / 16);
		sift_store_init_meta(bs->wt, &opts, bs->analyzer_hash, bs->analyzer_config);
	}
	sift_build_heap_total(heap);
	MEM_SAMPLE();
	progress_phase(bs, PHASE_SCAN);
	/*
	 * The leader scans only when sift_par_divisor gives it a share: in a shared scan it takes every block no
	 * worker has claimed yet, so late or descheduled workers leave it more of the scan on top of the write.
	 */
	if (!ldr || sift_par_divisor(ldr->pcxt->nworkers_launched) > ldr->pcxt->nworkers_launched)
		res->heap_tuples = build_scan(bs, heap, info, ldr ? sift_table_beginscan_parallel(heap, SCAN_OF(ldr->shared)) : NULL, true);
	res->index_tuples = bs->indexed;
	if (bs->uniq)
	{
		MemoryContext save = MemoryContextSwitchTo(unique_cxt);

		sift_unique_build_end(bs->uniq);
		MemoryContextSwitchTo(save);
		MemoryContextDelete(unique_cxt);
	}
	if (ldr)
	{
		if (!sift_inv_empty(bs->inv))
			spill(bs);
		sift_inv_free(bs->inv);
		bs->inv = NULL;
		add_counts(ldr->shared, res->heap_tuples, bs->indexed);
		export_keys(bs);
		adopt_runs(ldr, bs, res);
		MEM_SAMPLE();
		if (unique)
			sift_ranges_check_unique(bs->shared, heap, index, ldr->pcxt->nworkers_launched + 1);
		bs->wt = sift_wt_begin(index, SIFT_WRITE_BULK);
		sift_wt_bulk_pages(bs->wt, total_budget / 16);
		sift_store_init_meta(bs->wt, &opts, bs->analyzer_hash, bs->analyzer_config);
		bs->budget *= bs->shared->nparticipants;
	}
	bs->scanned = true;
	bs->write_docs = (uint64) res->index_tuples;
	bs->write_blocks = Max(RelationGetNumberOfBlocks(heap), 1);
	end_segment(bs);
	sift_mem_assert_within(&mt_bm25_build);
	if (ldr)
	{
		sift_ranges_close(bs->shared);
		sift_par_wait(ldr);
#ifdef SIFT_TESTING
		sift_test_build_peak = Max(sift_test_build_peak, ((SiftBuildShared *) ldr->shared)->peak_kb);
#endif
		sift_par_end(ldr);
	}
#ifdef SIFT_TESTING
	mem_clear();
#endif
	sift_wt_finish(bs->wt);
	sift_progress_build_phase("publish", 0);
	if (bs->nsegs > 0)
		sift_dir_update(index, &(SiftDirChange) {.fn = publish,.arg = bs,.nadd = bs->nsegs,.extra = InvalidBuffer});
	sift_progress_build_end();
	say_built(index, res->index_tuples, bs->nsegs, GetCurrentTimestamp() - began);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(bs->cxt);
	return res;
}

void
sift_ambuildempty(Relation index)
{
	SiftOptions opts = *sift_index_options(index);
	SiftWriteTarget *wt = sift_wt_begin(index, SIFT_WRITE_INIT);
	SiftAnalyzerConfig cfg;

	sift_analyzer_config_from_index(index, &cfg);
	sift_store_init_meta(wt, &opts, cfg.hash, cfg.tsconfig);
	sift_wt_finish(wt);
}
