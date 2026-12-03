/* Worker partial aggregates over the routed work the leader publishes after binding the scope. */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/xact.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/snapmgr.h"

#include "agg/datum.h"
#include "agg/par/pg.h"
#include "agg/par/run.h"
#include "agg/qual/qual.h"
#include "agg/settings.h"
#include "agg/scope/scope.h"
#include "core/memtrack.h"
#include "core/sift.h"

#define SCOPE_PAR_RUN		1
#define SCOPE_PAR_SPEC		2
#define SCOPE_PAR_MEMBERS	3
#define SCOPE_PAR_SNAPSHOT	4
#define SCOPE_PAR_USAGE		5

typedef struct ScopeParInput
{
	AttrNumber	member_col;
	char		spec[FLEXIBLE_ARRAY_MEMBER];
} ScopeParInput;

typedef struct ScopeParUsage
{
	BufferUsage buffer;
	WalUsage	wal;
} ScopeParUsage;

PGDLLEXPORT void sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc);

void
sift_agg_scope_member_key(ScanKey key, AttrNumber col, ArrayType *members)
{
	*key = (ScanKeyData) {.sk_flags = SK_SEARCHARRAY,.sk_attno = col,.sk_strategy = BTEqualStrategyNumber,.sk_argument = PointerGetDatum(members)};
}

bool
sift_agg_par_shareable(const SiftAggSpec *spec)
{
	if (spec->vqual != NIL || spec->pgexpr != NIL || spec->filter != NIL || spec->ext != NULL || spec->tid_range || spec->constant_groups)
		return false;
	for (int k = 0; k < spec->nkeys; k++)
		if (sift_agg_key_generic(spec, &spec->key[k]))
			return false;
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->kind != SAGG_COUNT_STAR && a->kind != SAGG_COUNT && a->kind != SAGG_SUM && a->kind != SAGG_AVG && a->kind != SAGG_MIN && a->kind != SAGG_MAX)
			return false;
		if (sift_agg_exact_float && (a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64)
			return false;
	}
	return true;
}

static void
scope_relief(void *arg)
{
	SiftAggParRun *r = arg;

	if (r->eng->local_load(r->local) >= r->export_cap)
		sift_agg_par_export(r);
}

static void
scope_fold(SiftAggParRun *r, int pid)
{
	r->pid = pid;
	r->local = r->eng->scan_new(r->eng->env);
	r->rl = sift_radix_local_new_raw(r->coord);
	sift_agg_par_scan(r, scope_relief);
	sift_agg_par_export(r);
	sift_agg_par_finish_stages(r);
	r->stage = SAGG_S_DONE;
}

void
sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc)
{
	const ScopeParInput *input = shm_toc_lookup(toc, SCOPE_PAR_SPEC, false);
	ScopeParUsage *usage = shm_toc_lookup(toc, SCOPE_PAR_USAGE, false);
	ArrayType  *members = shm_toc_lookup(toc, SCOPE_PAR_MEMBERS, false);
	SiftAggParDsmHdr *hdr = sift_agg_par_dsm_block(shm_toc_lookup(toc, SCOPE_PAR_RUN, false));
	Snapshot	snap = RegisterSnapshot(RestoreSnapshot(shm_toc_lookup(toc, SCOPE_PAR_SNAPSHOT, false)));
	SiftAggSpec *spec = sift_agg_spec_unpack(stringToNode(input->spec), NULL);
	Relation	index = index_open(spec->relid, AccessShareLock);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	SiftAggScanSrc src = {.spec = spec,.heap = heap,.index = index,.ops = sift_store_ops_for_oid(spec->relid, false)};
	SiftAggParEngine eng;

	sift_agg_qual_scankeys(NULL, spec->jsonqual, index, spec->indexqual, 1, &src.keys, &src.nkeys, &src.rtkeys, &src.nrt);
	sift_agg_scope_member_key(&src.keys[src.nkeys++], input->member_col, members);
	sift_par_worker_attach_custom(sift_agg_par_coord(hdr), seg);
	sift_agg_par_engine_make(&eng, spec, CurrentMemoryContext, NULL, NULL, hdr, &src, NULL, snap);
	SiftAggParRun *r = sift_agg_par_run_new(hdr, &eng, NULL);

	InstrStartParallelQuery();
	scope_fold(r, ParallelWorkerNumber + 1);
	sift_agg_par_run_end(r);
	sift_agg_par_engine_end(&eng);
	InstrEndParallelQuery(&usage[ParallelWorkerNumber].buffer, &usage[ParallelWorkerNumber].wal);
	table_close(heap, AccessShareLock);
	index_close(index, AccessShareLock);
	UnregisterSnapshot(snap);
}

static void
share_input(ParallelContext *pcxt, const char *spec, const ArrayType *members, AttrNumber member_col, Snapshot snap)
{
	const Size	spec_len = strlen(spec) + 1;
	ScopeParInput *input = shm_toc_allocate(pcxt->toc, offsetof(ScopeParInput, spec) + spec_len);

	input->member_col = member_col;
	memcpy(input->spec, spec, spec_len);
	shm_toc_insert(pcxt->toc, SCOPE_PAR_SPEC, input);
	shm_toc_insert(pcxt->toc, SCOPE_PAR_MEMBERS, memcpy(shm_toc_allocate(pcxt->toc, VARSIZE(members)), members, VARSIZE(members)));
	char *snapshot = shm_toc_allocate(pcxt->toc, EstimateSnapshotSpace(snap));

	SerializeSnapshot(snap, snapshot);
	shm_toc_insert(pcxt->toc, SCOPE_PAR_SNAPSHOT, snapshot);
}

static int
launch(SiftAggParNode *pn, ParallelContext *pcxt, SiftAggGroup *group, const ArrayType *members, AttrNumber member_col, SiftAggScanStats *stats)
{
	const char *spec = nodeToString(sift_agg_spec_pack(pn->spec));
	const Size	run_size = sift_agg_par_node_estimate_planned(pn, pcxt);
	const Size	usage_bytes = pcxt->nworkers * sizeof(ScopeParUsage);
	int			workers;

	shm_toc_estimate_chunk(&pcxt->estimator, run_size);
	shm_toc_estimate_chunk(&pcxt->estimator, offsetof(ScopeParInput, spec) + strlen(spec) + 1);
	shm_toc_estimate_chunk(&pcxt->estimator, VARSIZE(members));
	shm_toc_estimate_chunk(&pcxt->estimator, EstimateSnapshotSpace(pn->snap));
	shm_toc_estimate_chunk(&pcxt->estimator, usage_bytes);
	shm_toc_estimate_keys(&pcxt->estimator, 5);
	InitializeParallelDSM(pcxt);
	if (pcxt->seg == NULL)
		return 0;
	share_input(pcxt, spec, members, member_col, pn->snap);
	void *chunk = shm_toc_allocate(pcxt->toc, run_size);
	ScopeParUsage *usage = shm_toc_allocate(pcxt->toc, usage_bytes);

	shm_toc_insert(pcxt->toc, SCOPE_PAR_RUN, chunk);
	shm_toc_insert(pcxt->toc, SCOPE_PAR_USAGE, usage);
	sift_agg_par_node_initialize(pn, pcxt, chunk);
	LaunchParallelWorkers(pcxt);
	workers = pcxt->nworkers_launched;
	if (workers == 0)
		return 0;
	WaitForParallelWorkersToAttach(pcxt);
	sift_agg_par_engine_make(&pn->eng, pn->spec, pn->mcx, NULL, NULL, pn->hdr, pn->sources, NULL, pn->snap);
	pn->run = sift_agg_par_run_new(pn->hdr, &pn->eng, NULL);
	if (parallel_leader_participation)
		scope_fold(pn->run, 0);
	WaitForParallelWorkersToFinish(pcxt);
	sift_agg_par_merge_group(pn->run, group);
	sift_agg_par_node_end(pn);

	for (int i = 0; i <= workers; i++)
	{
		const SiftAggParWorkerStats *s = sift_agg_par_stats(pn->hdr, i);

		stats->heap_vet_rows += s->heap_vet_rows;
		stats->heap_rows_dead += s->heap_rows_dead;
		if (i > 0)
			InstrAccumParallelQuery(&usage[i - 1].buffer, &usage[i - 1].wal);
	}
	return workers;
}

int
sift_agg_par_run(const SiftAggScanSrc *src, SiftAggGroup *group, ArrayType *members, AttrNumber member_col, Snapshot snap, SiftAggScanStats *stats)
{
	int max_workers = Min(max_parallel_workers_per_gather, max_parallel_workers);
	int launched = 0;

	if (max_workers <= 0 || !sift_parallel_scan || src->nrt != 0 || src->ops->par == NULL || IsInParallelMode() || !IsMVCCSnapshot(snap) || !sift_agg_par_shareable(src->spec))
		return 0;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift parallel scope scan");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftAggSpec *spec = palloc(sizeof(SiftAggSpec));
	SiftAggScanSrc source = *src;

	*spec = *src->spec;
	spec->par_strategy = SAGG_P_TWO_STAGE;
	source.spec = spec;
	SiftAggParNode *pn = sift_agg_par_node_begin(spec, NULL, &source, 1, NULL, snap, cx, NULL);

	/* The plan applies the router to its spans. Workers only need those spans in DSM. */
	const uint64 granules = sift_agg_par_node_list_units(pn);
	if (granules >= SIFT_PAR_ITEMS_MIN)
	{
		ParallelContext *pcxt;

		EnterParallelMode();
		pcxt = CreateParallelContext("pg_sift", "sift_agg_scope_worker", Min((uint64) max_workers, granules / SIFT_PAR_MIN_GRANULES_PER_W));
		PG_TRY();
		{
			launched = launch(pn, pcxt, group, members, member_col, stats);
		}
		PG_FINALLY();
		{
			DestroyParallelContext(pcxt);
			ExitParallelMode();
		}
		PG_END_TRY();
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return launched;
}
