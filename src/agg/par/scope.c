/* Worker partial aggregates over the routed work the leader publishes after binding the scope. */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/xact.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/typcache.h"

#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/par/pg.h"
#include "agg/par/run.h"
#include "agg/qual/qual.h"
#include "agg/settings.h"
#include "agg/scope/scope.h"
#include "core/build_guard.h"
#include "core/memtrack.h"
#include "core/sift.h"

#define SCOPE_PAR_RUN		1
#define SCOPE_PAR_SPEC		2
#define SCOPE_PAR_MEMBERS	3
#define SCOPE_PAR_SNAPSHOT	4
#define SCOPE_PAR_USAGE		5
#define SCOPE_PAR_WEIGHTS	6
#define SCOPE_PAR_RTKEYS	7

typedef struct ScopeParInput
{
	AttrNumber	member_col;
	char		spec[FLEXIBLE_ARRAY_MEMBER];
} ScopeParInput;

/* The hash table of SiftScopeWeights, read only by every participant: a by-reference member is the offset of its MAXALIGNed bytes from bytes, which follow the entries */
typedef struct ScopeParWeights
{
	SiftAggCol	col;
	uint32		mask;
	int16		typlen;
	bool		byval;
	SiftScopeMemberWeight entries[FLEXIBLE_ARRAY_MEMBER];
} ScopeParWeights;

typedef struct ScopeParUsage
{
	BufferUsage buffer;
	WalUsage	wal;
} ScopeParUsage;

PGDLLEXPORT void sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc);

static Size
member_size(const SiftScopeWeights *w, Size i)
{
	return datumGetSize(w->entries[i].member, false, w->typlen);
}

static Size
weights_size(const SiftScopeWeights *w)
{
	const Size	nentries = (Size) w->mask + 1;
	Size		bytes = add_size(offsetof(ScopeParWeights, entries), mul_size(nentries, sizeof(SiftScopeMemberWeight)));

	for (Size i = 0; !w->byval && i < nentries; i++)
		if (w->entries[i].count != 0)
			bytes = add_size(bytes, MAXALIGN(member_size(w, i)));
	return bytes;
}

static void
weights_share(ScopeParWeights *out, const SiftScopeWeights *w)
{
	const Size	nentries = (Size) w->mask + 1;
	char	   *bytes = (char *) &out->entries[nentries];
	Size		off = 0;

	*out = (ScopeParWeights) {.col = w->col,.mask = w->mask,.byval = w->byval,.typlen = w->typlen};
	memcpy(out->entries, w->entries, mul_size(nentries, sizeof(SiftScopeMemberWeight)));
	for (Size i = 0; !w->byval && i < nentries; i++)
		if (w->entries[i].count != 0)
		{
			memcpy(bytes + off, DatumGetPointer(w->entries[i].member), member_size(w, i));
			out->entries[i].member = (Datum) off;
			off += MAXALIGN(member_size(w, i));
		}
}

/* The weights of the leader in a worker: by value, the entries in DSM; a by-reference member is found at its offset, in a copy of the entries the hash places where the leader did */
static SiftScopeWeights *
weights_attach(const ScopeParWeights *in)
{
	const Size	nentries = (Size) in->mask + 1;
	SiftScopeWeights *w = palloc(sizeof(SiftScopeWeights));

	*w = (SiftScopeWeights) {.col = in->col,.mask = in->mask,.typlen = in->typlen,.byval = in->byval,.entries = (SiftScopeMemberWeight *) in->entries};
	if (in->byval)
		return w;
	TypeCacheEntry *type = lookup_type_cache(in->col.typid, TYPECACHE_CMP_PROC_FINFO | TYPECACHE_HASH_PROC_FINFO);
	const char *bytes = (const char *) &in->entries[nentries];

	w->cmp = &type->cmp_proc_finfo;
	w->hash = &type->hash_proc_finfo;
	w->entries = MemoryContextAllocExtended(CurrentMemoryContext, mul_size(nentries, sizeof(SiftScopeMemberWeight)), MCXT_ALLOC_HUGE);
	for (Size i = 0; i < nentries; i++)
		w->entries[i] = (SiftScopeMemberWeight) {in->entries[i].count != 0 ? PointerGetDatum(bytes + in->entries[i].member) : 0, in->entries[i].count};
	return w;
}

void
sift_agg_scope_member_key(ScanKey key, AttrNumber col, ArrayType *members)
{
	*key = (ScanKeyData) {.sk_flags = SK_SEARCHARRAY,.sk_attno = col,.sk_strategy = BTEqualStrategyNumber,.sk_argument = PointerGetDatum(members)};
}

/* A worker has no executor: an expression that reads a parameter the leader sets or runs a sub-plan stays in the leader */
static bool
needs_executor(const SiftAggSpec *spec)
{
	foreach_ptr(List, item, spec->pgexpr)
		if (sift_agg_pgexpr_exec(linitial(item)))
			return true;
	return sift_agg_pgexpr_exec((const Node *) spec->vqual) || sift_agg_pgexpr_exec((const Node *) spec->filter);
}

/* The aggregates a participant folds into records the leader merges into its groups exactly: a distinct count merges its values, not its counts */
static bool
mergeable(const SiftAggCall *a)
{
	switch (a->kind)
	{
		case SAGG_COUNT_STAR:
		case SAGG_COUNT:
		case SAGG_COUNT_DISTINCT:
		case SAGG_MIN:
		case SAGG_MAX:
			return true;
		case SAGG_SUM:
		case SAGG_AVG:
			return !sift_agg_exact_float || sift_agg_class(a->arg.typid) != SAGG_C_F64;
		default:
			return false;
	}
}

bool
sift_agg_par_shareable(const SiftAggSpec *spec)
{
	if (spec->ext != NULL || spec->tid_range || spec->constant_groups || needs_executor(spec))
		return false;
	for (int k = 0; k < spec->nkeys; k++)
		if (sift_agg_key_generic(spec, &spec->key[k]))
			return false;
	for (int j = 0; j < spec->naggs; j++)
		if (!mergeable(&spec->agg[j]))
			return false;
	return true;
}

/* The values the leader gave the keys that read a parameter or a stable expression: its count, then each argument */
static Size
rtkeys_size(const IndexRuntimeKeyInfo *rt, int nrt)
{
	Size		bytes = sizeof(int);

	for (int i = 0; i < nrt; i++)
	{
		int16		typlen;
		bool		byval;

		get_typlenbyval(exprType((Node *) rt[i].key_expr->expr), &typlen, &byval);
		bytes = add_size(bytes, datumEstimateSpace(rt[i].scan_key->sk_argument, (rt[i].scan_key->sk_flags & SK_ISNULL) != 0, byval, typlen));
	}
	return bytes;
}

static void
rtkeys_share(char *out, const IndexRuntimeKeyInfo *rt, int nrt)
{
	memcpy(out, &nrt, sizeof(int));
	out += sizeof(int);
	for (int i = 0; i < nrt; i++)
	{
		int16		typlen;
		bool		byval;

		get_typlenbyval(exprType((Node *) rt[i].key_expr->expr), &typlen, &byval);
		datumSerialize(rt[i].scan_key->sk_argument, (rt[i].scan_key->sk_flags & SK_ISNULL) != 0, byval, typlen, &out);
	}
}

/* A worker builds the keys of the spec as the leader did, in the same order, and takes the leader's values for those it cannot evaluate */
static void
rtkeys_attach(char *in, IndexRuntimeKeyInfo *rt, int nrt)
{
	int			n;

	memcpy(&n, in, sizeof(int));
	in += sizeof(int);
	SIFT_INVARIANT(n == nrt, "a scope worker built %d runtime keys where the leader evaluated %d", nrt, n);
	for (int i = 0; i < nrt; i++)
	{
		bool		isnull;
		ScanKey		k = rt[i].scan_key;

		k->sk_argument = datumRestore(&in, &isnull);
		k->sk_flags = isnull ? k->sk_flags | SK_ISNULL : k->sk_flags & ~SK_ISNULL;
	}
}

static void
scope_relief(void *arg)
{
	SiftAggParRun *r = arg;

	if (r->eng->local_load(r->local) >= sift_agg_par_local_cap(r->eng->env, r->export_cap))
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

static void
scope_worker_run(dsm_segment *seg, shm_toc *toc)
{
	const ScopeParInput *input = shm_toc_lookup(toc, SCOPE_PAR_SPEC, false);
	ScopeParUsage *usage = shm_toc_lookup(toc, SCOPE_PAR_USAGE, false);
	ArrayType  *members = shm_toc_lookup(toc, SCOPE_PAR_MEMBERS, true);
	const ScopeParWeights *weights = shm_toc_lookup(toc, SCOPE_PAR_WEIGHTS, true);
	SiftAggParDsmHdr *hdr = sift_agg_par_dsm_block(shm_toc_lookup(toc, SCOPE_PAR_RUN, false));
	Snapshot	snap = RegisterSnapshot(RestoreSnapshot(shm_toc_lookup(toc, SCOPE_PAR_SNAPSHOT, false)));
	SiftAggSpec *spec = sift_agg_spec_unpack(stringToNode(input->spec), NULL);

	if (weights != NULL)
		spec->scope_weights = weights_attach(weights);
	Relation	index = index_open(spec->relid, AccessShareLock);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	SiftAggScanSrc src = sift_agg_scan_src_make(spec, heap, index, sift_store_ops_require(spec->relid, false));
	SiftAggParEngine eng;

	sift_agg_qual_scankeys(NULL, spec->jsonqual, index, spec->indexqual, 1, &src.keys, &src.nkeys, &src.rtkeys, &src.nrt);
	rtkeys_attach(shm_toc_lookup(toc, SCOPE_PAR_RTKEYS, false), src.rtkeys, src.nrt);
	if (members != NULL)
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

void
sift_agg_scope_worker(dsm_segment *seg, shm_toc *toc)
{
	sift_parallel_check_build();
	scope_worker_run(seg, toc);
}

static void
share_input(ParallelContext *pcxt, const char *spec, const SiftAggScanSrc *src, const ArrayType *members, AttrNumber member_col, const SiftScopeWeights *weights, Snapshot snap)
{
	const Size	spec_len = strlen(spec) + 1;
	ScopeParInput *input = shm_toc_allocate(pcxt->toc, offsetof(ScopeParInput, spec) + spec_len);
	char	   *rtkeys = shm_toc_allocate(pcxt->toc, rtkeys_size(src->rtkeys, src->nrt));

	input->member_col = member_col;
	memcpy(input->spec, spec, spec_len);
	shm_toc_insert(pcxt->toc, SCOPE_PAR_SPEC, input);
	rtkeys_share(rtkeys, src->rtkeys, src->nrt);
	shm_toc_insert(pcxt->toc, SCOPE_PAR_RTKEYS, rtkeys);
	if (members != NULL)
		shm_toc_insert(pcxt->toc, SCOPE_PAR_MEMBERS, memcpy(shm_toc_allocate(pcxt->toc, VARSIZE(members)), members, VARSIZE(members)));
	if (weights != NULL)
	{
		ScopeParWeights *shared = shm_toc_allocate(pcxt->toc, weights_size(weights));

		weights_share(shared, weights);
		shm_toc_insert(pcxt->toc, SCOPE_PAR_WEIGHTS, shared);
	}
	char *snapshot = shm_toc_allocate(pcxt->toc, EstimateSnapshotSpace(snap));

	SerializeSnapshot(snap, snapshot);
	shm_toc_insert(pcxt->toc, SCOPE_PAR_SNAPSHOT, snapshot);
}

static int
launch(SiftAggParNode *pn, ParallelContext *pcxt, SiftAggGroup *group, const ArrayType *members, AttrNumber member_col, const SiftScopeWeights *weights, SiftAggScanStats *stats)
{
	const char *spec = nodeToString(sift_agg_spec_pack(pn->spec));
	const Size	run_size = sift_agg_par_node_estimate_planned(pn, pcxt);
	const Size	usage_bytes = pcxt->nworkers * sizeof(ScopeParUsage);
	int			workers;

	shm_toc_estimate_chunk(&pcxt->estimator, run_size);
	shm_toc_estimate_chunk(&pcxt->estimator, offsetof(ScopeParInput, spec) + strlen(spec) + 1);
	shm_toc_estimate_chunk(&pcxt->estimator, rtkeys_size(pn->sources->rtkeys, pn->sources->nrt));
	if (members != NULL)
		shm_toc_estimate_chunk(&pcxt->estimator, VARSIZE(members));
	if (weights != NULL)
		shm_toc_estimate_chunk(&pcxt->estimator, weights_size(weights));
	shm_toc_estimate_chunk(&pcxt->estimator, EstimateSnapshotSpace(pn->snap));
	shm_toc_estimate_chunk(&pcxt->estimator, usage_bytes);
	shm_toc_estimate_keys(&pcxt->estimator, 5 + (members != NULL) + (weights != NULL));
	InitializeParallelDSM(pcxt);
	if (pcxt->seg == NULL)
		return 0;
	share_input(pcxt, spec, pn->sources, members, member_col, weights, pn->snap);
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

		stats->heap_reread_rows += s->heap_reread_rows;
		stats->heap_vet_rows += s->heap_vet_rows;
		stats->heap_rows_dead += s->heap_rows_dead;
		stats->heap_vet_blocks += s->heap_vet_blocks;
		stats->rows += s->rows_scanned;
		stats->grans += s->grans_scanned;
		stats->grans_pruned_zone += s->grans_pruned_zone;
		stats->grans_pruned_skip += s->grans_pruned_skip;
		stats->grans_pruned_dict += s->grans_pruned_dict;
		for (int w = 0; w < SIFT_VET_NWHY; w++)
			stats->heap_vet_why[w] += s->heap_vet_why[w];
		if (i > 0)
			InstrAccumParallelQuery(&usage[i - 1].buffer, &usage[i - 1].wal);
	}
	return workers;
}

/* Why the scope scan of src stays in this process (NULL: it may share its granules with workers) */
static const char *
serial_why(const SiftAggScanSrc *src, Snapshot snap)
{
	if (!sift_parallel_scan)
		return "sift.parallel_scan is off";
	if (src->ops->par == NULL)
		return "its format has no parallel scan";
	if (IsParallelWorker())
		return "it runs in a parallel worker";
	if (!IsMVCCSnapshot(snap))
		return "its snapshot is no MVCC snapshot";
	if (!sift_agg_par_shareable(src->spec))
		return "an aggregate, a group key or an expression it computes has no merge of the partial states of workers";
	return NULL;
}

int
sift_agg_par_run(const SiftAggScanSrc *src, SiftAggGroup *group, ArrayType *members, AttrNumber member_col, Snapshot snap, SiftAggScanStats *stats, const char **why)
{
	int max_workers = Min(max_parallel_workers_per_gather, max_parallel_workers);
	int launched = 0;

	*why = NULL;
	if (max_workers <= 0 || (*why = serial_why(src, snap)) != NULL)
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
			launched = launch(pn, pcxt, group, members, member_col, src->spec->scope_weights, stats);
			*why = launched == 0 ? "no background worker was free to launch" : NULL;
		}
		PG_FINALLY();
		{
			DestroyParallelContext(pcxt);
			ExitParallelMode();
		}
		PG_END_TRY();
	}
	else
		*why = "it reads too few granules to share with workers";
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return launched;
}
