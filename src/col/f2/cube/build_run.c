/*
 * col/f2/cube/build_run.c - the runs of a summary build (build_int.h): when the tree of the build reaches its budget, between two granules or two keys of one,
 * the keys it holds go out as an object of their own to a temporary pool, the build starts again empty, and the end merges the objects (merge.c) as it merges
 * those of the participants of a parallel build.
 */
/* check-memory: allow-allocs the objects of the runs of one build, at most RUN_FAN_IN_MAX of each level, which the budget bounds */
#include "core/host.h"
#include "storage/fd.h"

#include "core/memtrack.h"
#include "core/tempfile.h"
#include "col/f2/cube/build_int.h"

#define RUN_FAN_IN_MAX	8
#define RUN_POOL_BLK	(8 * 1024)
#define RUN_POOL_SLOTS	32

/* The state of a run in run_cx: the keys its granules touch, their pools of nodes and slices, the routes and the entity months; the pools and the entity months take an eighth of the budget each */
void
sift_sbld_run_begin(SiftScopeBuild *b)
{
	MemoryContext old = MemoryContextSwitchTo(b->run_cx);
	const uint64 pool_limit = Max(b->budget / 8, (uint64) BLCKSZ);

	b->key_index = key_index_create(b->run_cx, KEYS_INIT, NULL);
	b->nactive = 0;
	b->capkeys = KEYS_INIT;
	b->keys = palloc(sizeof(KeyAcc *) * b->capkeys);
	b->open_size = palloc0(sizeof(Size) * b->capkeys);
	b->l2m_size = palloc0(sizeof(Size) * b->capkeys);
	sift_mheap_init(&b->open, b->capkeys, b->open_size);
	sift_mheap_init(&b->open_small, b->capkeys, b->open_size);
	sift_mheap_init(&b->l2m_heap, b->capkeys, b->l2m_size);
	b->live = b->open_live = b->l2m_live = 0;
	b->nodes = NULL;
	b->nnodes = b->capnodes = 0;
	b->slices = NULL;
	b->nslices = b->capslices = 0;
	b->run_granules = 0;
	b->run_evictions = 0;
	sift_scpool_init(&b->l0pool, b->run_cx, pool_limit);
	sift_scpool_init(&b->l1pool, b->run_cx, pool_limit);
	memset(&b->homes, 0, sizeof(b->homes));
	if (b->spec.flags & SIFT_SMETA_CLUSTERED)
		sift_homes_init(&b->homes, b->run_cx);
	if (b->spec.flags & SIFT_SMETA_ENTITY_MONTH)
	{
		b->em = sift_em_begin(b->run_cx, b->spec.shape, b->spec.bin_cut, b->budget / 8, b->spec.nrows);
		if (b->spec.em_dropped != NULL)
			sift_em_set_abort(b->em, b->spec.em_dropped);
	}
	b->run_cb.func = sift_scope_build_run_reset_cb;
	b->run_cb.arg = b;
	MemoryContextRegisterResetCallback(b->run_cx, &b->run_cb);
	MemoryContextSwitchTo(old);
}

void
sift_sbld_cut_if_full(SiftScopeBuild *b)
{
	if (b->nactive > 0 && sift_sbld_runs_allowed(b) && sift_mem_pressure(&b->mem, true) != SIFT_MEM_OK)
		sift_sbld_run_cut(b);
}

bool
sift_sbld_runs_allowed(const SiftScopeBuild *b)
{
	return b->mask == NULL && b->spec.slice_base == 0 && temp_file_limit != 0;
}

/* The runs one merge reads: each keeps RUN_POOL_SLOTS blocks of its pool (about one for each place a merge reads at once), together at most a quarter of the budget, and at least two */
static uint32
merge_fan_in(const SiftScopeBuild *b)
{
	return (uint32) Max(2, Min(RUN_FAN_IN_MAX, b->budget / (4 * (Size) RUN_POOL_SLOTS * RUN_POOL_BLK)));
}

static BuildRunObj *
run_obj_new(SiftScopeBuild *b, uint32 level)
{
	MemoryContext cx = AllocSetContextCreate(b->mcxt, "scope summary build run object", ALLOCSET_SMALL_SIZES);
	BuildRunObj *r = MemoryContextAllocZero(cx, sizeof(BuildRunObj));

	r->cx = cx;
	sift_scpool_init_blk(&r->pool, cx, 0, RUN_POOL_BLK, RUN_POOL_SLOTS);
	r->level = level;
	return r;
}

static void
runs_push(SiftScopeBuild *b, BuildRunObj *r)
{
	if (b->nruns == b->capruns)
	{
		b->capruns = Max(b->capruns * 2, 8);
		b->runs = b->runs == NULL ? MemoryContextAlloc(b->mcxt, sizeof(BuildRunObj *) * b->capruns) : repalloc(b->runs, sizeof(BuildRunObj *) * b->capruns);
	}
	b->runs[b->nruns++] = r;
}

/* The runs [first, first + n) merged into out, or output when it is not NULL; a run (output our own pool) keeps their level-1 nodes for the last merge to coalesce */
static void
runs_merge(SiftScopeBuild *b, uint32 first, uint32 n, StringInfo out, SiftScopeWrite *output, bool run)
{
	MemoryContext cx = sift_mem_allocset_create(b->mcxt, "scope summary build merge");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftScopeMeta *metas = palloc0(sizeof(SiftScopeMeta) * n);
	SiftScopeMergeSrc *src = palloc0(sizeof(SiftScopeMergeSrc) * n);
	SiftScopeBuildSpec spec = b->spec;
	SiftScopeMergeJob job;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftScopeSection sec = sift_scpool_section(&b->runs[first + i]->pool);

		SIFT_INVARIANT(sift_scope_meta_open_range(&metas[i], &sec, 0), "scope build: run %u does not open", first + i);
		src[i] = (SiftScopeMergeSrc) {&metas[i], 0};
	}
	spec.output = output;
	spec.pool_limit = sift_sbld_stream_room(b);
	job = (SiftScopeMergeJob) {.spec = &spec, .pm = b->pm, .parts = b->parts, .nparts = b->nparts, .src = src, .nsrc = n, .dict = &b->dict, .mem = &b->mem,
	.out_cx = b->out_cx, .runs = true, .run = run, .ring_order = b->ring_order};
	sift_scope_merge(&job, output == NULL ? out : NULL);
	for (uint32 i = 0; i < n; i++)
		sift_scope_meta_close(&metas[i]);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* The last n runs merged into one run */
static void
runs_merge_tail(SiftScopeBuild *b, uint32 n)
{
	BuildRunObj *r = run_obj_new(b, b->runs[b->nruns - n]->level + 1);
	SiftScopeWrite w = {.append = sift_scpool_write_cb, .arg = &r->pool};

	runs_merge(b, b->nruns - n, n, NULL, &w, true);
	sift_scpool_seal(&r->pool);
	for (uint32 i = b->nruns - n; i < b->nruns; i++)
	{
		sift_scpool_close(&b->runs[i]->pool);
		MemoryContextDelete(b->runs[i]->cx);
	}
	b->nruns -= n;
	runs_push(b, r);
}

/* The object of the run in hand as the last run */
static void
run_write(SiftScopeBuild *b)
{
	BuildRunObj *r = run_obj_new(b, 0);
	SiftScopeWrite w = {.append = sift_scpool_write_cb, .arg = &r->pool};

	sift_sbld_emit(b, NULL, &w, false);
	sift_scpool_seal(&r->pool);
	runs_push(b, r);
}

/* Runs of a level merge into one of the next as soon as there are as many as a merge reads: the levels fall from the first run to the last, and a merge takes runs that follow each other */
void
sift_sbld_run_cut(SiftScopeBuild *b)
{
	const uint32 fan = merge_fan_in(b);

	b->stats.runs++;
	b->stats.split_granules += b->in_granule;
	run_write(b);
	MemoryContextReset(b->run_cx);
	sift_sbld_run_begin(b);
	while (b->nruns >= fan && b->runs[b->nruns - fan]->level == b->runs[b->nruns - 1]->level)
		runs_merge_tail(b, fan);
}

void
sift_sbld_runs_end(SiftScopeBuild *b, StringInfo out)
{
	const uint32 fan = merge_fan_in(b);

	if (b->run_granules > 0)
		run_write(b);
	else
		b->em = NULL;			/* a run that took no granule has no entity month to drop for the other participants */
	MemoryContextReset(b->run_cx);
	while (b->nruns > fan)
		runs_merge_tail(b, fan);
	runs_merge(b, 0, b->nruns, out, b->spec.output, false);
	for (uint32 i = 0; i < b->nruns; i++)
		sift_scpool_close(&b->runs[i]->pool);
	b->nruns = 0;
}
