/*
 * agg/par/node.c - the parallel Sift Aggregate as the executor runs it: the callbacks of a parallel custom scan (estimate, initialize, reinitialize, worker, shutdown) that lay the shared block of
 * agg/par/dsm.c out in the DSM chunk of the node, and the node's next tuple, which is the next finished group of this participant's run (agg/par/par.h).
 *
 * Every participant (the leader and each worker) returns the groups it owns and no other does, so the Gather above passes the tuples through, and the leader and the workers run the same code. A node
 * that finds no shared block (a Gather with no workers does not make one) runs the serial path of exec.c.
 */
#include "postgres.h"
#include "core/bounds.h"
#include "core/shm/struct_epoch.h"

#include "miscadmin.h"
#include "core/test_phase.h"

#include "access/parallel.h"
#include "optimizer/optimizer.h"
#include "storage/dsm.h"
#include "utils/guc.h"

#include <math.h>

#include "agg/cost/model.h"
#include "agg/explain.h"
#include "agg/ext.h"
#include "agg/group/int.h"
#include "agg/par/dist.h"
#include "agg/par/pg.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "agg/topn/rows.h"

#define SIFT_PAR_POOL_BIG_GROUPS	400000	/* from this many expected groups a run fills its pool, and the estimate is the low one (it leaves out part of the key bytes) */
#define SIFT_PAR_POOL_BIG		1.5		/* of the bytes of the estimate: a short pool sends partitions to temporary files, which costs more than the pages of the segment */
#define SIFT_PAR_POOL_SAFETY		1.25	/* of the bytes of the estimate, for every other run: the pages of the segment are all made when it is created, but a short pool costs more */

const char *
sift_agg_par_strategy_name(int strategy)
{
	switch ((SiftAggParStrategy) strategy)
	{
		case SAGG_P_TWO_STAGE:
			return "two-stage";
		case SAGG_P_RADIX_GROUPED:
			return "radix";
		case SAGG_P_RADIX_UNGROUPED_DIST:
			return "radix distinct";
		case SAGG_P_ROWS:
			return "row Top-N";
		case SAGG_P_SERIAL:
			break;
	}
	return "serial";
}

SiftAggParNode *
sift_agg_par_node_begin(const SiftAggSpec *spec, TupleDesc desc, const SiftAggScanSrc *sources, int nsources, SiftAggStarRun *star, Snapshot snap, MemoryContext mcx, MemoryContext tuple_cx)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, node_begin_visits, count));
	SiftAggParNode *pn = MemoryContextAllocZero(mcx, sizeof(SiftAggParNode));

	*pn = (SiftAggParNode) {.spec = spec,.desc = desc,.base = sources,.nsources = nsources,.star = star,.snap = snap,.mcx = mcx,.tuple_cx = tuple_cx};
	pn->sources = MemoryContextAlloc(mcx, nsources * sizeof(SiftAggScanSrc));
	memcpy(pn->sources, sources, nsources * sizeof(SiftAggScanSrc));
	for (int k = 0; k < nsources; k++)
	{
		const SiftStoreParOps *ops = sift_agg_src_par(&sources[k]);

		if (ops->plan_stream)
		{
			const Size bytes = ops->plan_window();
			Relation	rel = sources[k].index != NULL ? sources[k].index : sources[k].heap;

			if (!IsParallelWorker() && rel != NULL)
				(void) sift_struct_epoch_hold(rel, mcx);
			pn->plan_window = Max(pn->plan_window, bytes);
		}
	}
	return pn;
}

bool
sift_agg_par_node_attached(const SiftAggParNode *pn)
{
	return pn->hdr != NULL && !(pn->hdr->alone && !IsParallelWorker());
}

void
sift_agg_par_node_set_alone(SiftAggParNode *pn, bool alone)
{
	pn->force_alone = alone;
	pn->alone = alone;
}

/* The keys of the source go back to its own: a rescan frees those the lookup tables of the run before it added */
static void
keys_reset(SiftAggParNode *pn, int k)
{
	if (pn->sources[k].keys != pn->base[k].keys)
		pfree(pn->sources[k].keys);
	pn->sources[k].keys = pn->base[k].keys;
	pn->sources[k].nkeys = pn->base[k].nkeys;
}

/* The index of each source is scanned with the keys of the lookup tables too (the range or the list of the keys a table holds), which every participant computes alike from the same tables */
static void
lookup_keys(SiftAggParNode *pn)
{
	MemoryContext old = MemoryContextSwitchTo(pn->mcx);

	for (int k = 0; k < pn->nsources; k++)
		if (pn->base[k].index != NULL)
		{
			keys_reset(pn, k);
			pn->sources[k].keys = sift_agg_star_scan_keys(pn->star, pn->base[k].index, pn->base[k].keys, pn->base[k].nkeys, pn->base[k].ops->zone->in_keys_max,
															&pn->sources[k].nkeys);
		}
	MemoryContextSwitchTo(old);
}

/*
 * The leader reads the lookup tables of the joins once, before the workers start: the bytes they take in the shared block. A table that needs passes of the scan (past its share of work_mem), or an
 * inner join with a table of no row, leaves the scan to the leader alone, which runs it as the serial node does.
 */
static Size
lookup_read(SiftAggParNode *pn)
{
	pn->alone = sift_agg_star_open(pn->star, 0, (uint32) pn->nsources) != SSO_SCAN || !sift_agg_star_one_pass(pn->star);
	if (pn->alone)
	{
		sift_agg_scope_route_clear_star(unconstify(SiftAggSpec *, pn->spec), pn->sources, pn->nsources);
		for (int k = 0; k < pn->nsources; k++)
			keys_reset(pn, k);
		return 0;
	}
	sift_agg_scope_route_bind_star(unconstify(SiftAggSpec *, pn->spec), pn->sources, pn->nsources,
								   pn->star, pn->snap, pn->mcx);
	lookup_keys(pn);
	return sift_agg_star_flat_bytes(pn->star);
}

/* The leader runs the scan by itself, as the serial node does, or with the workers again */
static void
set_alone(SiftAggParNode *pn, ParallelContext *pcxt, SiftAggParDsmHdr *h, bool alone)
{
	if (alone != h->alone)
		ReinitializeParallelWorkers(pcxt, alone ? 0 : pcxt->nworkers);
	h->alone = pn->alone = alone;
}

/* The tables go to the shared block (a rescan reads them again: they leave the scan to the leader when they no longer fit the bytes the block has for them) */
static void
lookup_share(SiftAggParNode *pn, ParallelContext *pcxt, SiftAggParDsmHdr *h, Size bytes)
{
	set_alone(pn, pcxt, h, pn->alone || bytes > h->lookup_bytes);
	if (!h->alone)
	{
		char	   *lookup = (char *) h + h->lookup_off;

		pn->lookup_rows = sift_agg_star_flat_write(pn->star, lookup);
		sift_agg_star_map(pn->star, lookup);
		pn->lookup_valid = sift_agg_star_immutable(pn->star);
	}
	else
		pn->lookup_valid = false;
}

void
sift_agg_par_fold_stats(SiftAggParWorkerStats *st, const SiftAggScanStats *cur, const SiftAggScanStats *seen)
{
	st->rows_scanned += cur->rows - seen->rows;
	st->grans_scanned += cur->grans - seen->grans;
	st->grans_pruned_zone += cur->grans_pruned_zone - seen->grans_pruned_zone;
	st->grans_pruned_bloom += cur->grans_pruned_bloom - seen->grans_pruned_bloom;
	st->grans_pruned_skip += cur->grans_pruned_skip - seen->grans_pruned_skip;
	st->grans_pruned_search += cur->grans_pruned_search - seen->grans_pruned_search;
	st->grans_pruned_dict += cur->grans_pruned_dict - seen->grans_pruned_dict;
	st->grans_pruned_tid += cur->grans_pruned_tid - seen->grans_pruned_tid;
	st->grans_pruned_router += cur->grans_pruned_router - seen->grans_pruned_router;
	st->l0_slabs_read += cur->l0_slabs_read - seen->l0_slabs_read;
	st->bytes_compressed += cur->bytes_compressed - seen->bytes_compressed;
	st->bytes_decoded += cur->bytes_decoded - seen->bytes_decoded;
	for (int i = 0; i < SIFT_CACHE_CLS_COUNT; i++)
	{
		st->cache_hits[i] += cur->cache.hits[i] - seen->cache.hits[i];
		st->cache_misses[i] += cur->cache.misses[i] - seen->cache.misses[i];
	}
	st->coverage_direct += cur->coverage.direct - seen->coverage.direct;
	st->coverage_parts += cur->coverage.parts - seen->coverage.parts;
	st->coverage_granules += cur->coverage.granules - seen->coverage.granules;
	st->coverage_residual += cur->coverage.residual - seen->coverage.residual;
	st->grans_preagg += cur->grans_preagg - seen->grans_preagg;
	st->grans_preagg_delta += cur->grans_preagg_delta - seen->grans_preagg_delta;
	st->grans_preagg_super += cur->grans_preagg_super - seen->grans_preagg_super;
	st->grans_preagg_net += cur->grans_preagg_net - seen->grans_preagg_net;
	st->grans_except_read += cur->grans_except_read - seen->grans_except_read;
	st->point_rows += cur->point_rows - seen->point_rows;
	st->heap_reread_rows += cur->heap_reread_rows - seen->heap_reread_rows;
	st->heap_vet_rows += cur->heap_vet_rows - seen->heap_vet_rows;
	st->log_vet_rows += cur->log_vet_rows - seen->log_vet_rows;
	st->heap_rows_dead += cur->heap_rows_dead - seen->heap_rows_dead;
	st->heap_vet_blocks += cur->heap_vet_blocks - seen->heap_vet_blocks;
	for (int w = 0; w < SIFT_VET_NWHY; w++)
		st->heap_vet_why[w] += cur->heap_vet_why[w] - seen->heap_vet_why[w];
	st->aio_batches += cur->aio_batches - seen->aio_batches;
	st->aio_blocks += cur->aio_blocks - seen->aio_blocks;
	st->dirty_rows += cur->dirty_rows - seen->dirty_rows;
}

void
sift_agg_par_node_summary(const SiftAggParNode *pn, SiftAggParSummary *out)
{
	*out = (SiftAggParSummary) {.strategy = sift_agg_par_strategy_name(pn->spec->par_strategy),.ran = pn->have_total,.escalated = pn->escalated,
		.morsels_stolen = pn->total.morsels_stolen,.radix_parts = pn->radix_parts,.partial_recs = pn->ring_recs,.partial_bytes = pn->ring_bytes,
		.rows_scanned = pn->total.rows_scanned,.grans_scanned = pn->total.grans_scanned,.grans_pruned_zone = pn->total.grans_pruned_zone,
		.grans_pruned_bloom = pn->total.grans_pruned_bloom,.grans_pruned_skip = pn->total.grans_pruned_skip,.grans_pruned_search = pn->total.grans_pruned_search,
		.grans_pruned_dict = pn->total.grans_pruned_dict,.grans_pruned_tid = pn->total.grans_pruned_tid,.grans_pruned_router = pn->total.grans_pruned_router,
		.l0_slabs_read = pn->total.l0_slabs_read,.bytes_compressed = pn->total.bytes_compressed,.bytes_decoded = pn->total.bytes_decoded,
		.coverage_direct = pn->total.coverage_direct,.coverage_parts = pn->total.coverage_parts,.coverage_granules = pn->total.coverage_granules,.coverage_residual = pn->total.coverage_residual,
		.grans_preagg = pn->total.grans_preagg,.grans_preagg_delta = pn->total.grans_preagg_delta,
		.grans_preagg_super = pn->total.grans_preagg_super,.grans_preagg_net = pn->total.grans_preagg_net,.grans_except_read = pn->total.grans_except_read,
		.point_rows = pn->total.point_rows,.heap_reread_rows = pn->total.heap_reread_rows,.heap_vet_rows = pn->total.heap_vet_rows,.log_vet_rows = pn->total.log_vet_rows,
		.heap_rows_dead = pn->total.heap_rows_dead,.heap_vet_blocks = pn->total.heap_vet_blocks,.aio_batches = pn->total.aio_batches,.aio_blocks = pn->total.aio_blocks,
		.topk_dropped = pn->total.topk_dropped,.workers = pn->total.workers,.dirty_rows = pn->total.dirty_rows};
	memcpy(out->cache.hits, pn->total.cache_hits, sizeof(out->cache.hits));
	memcpy(out->cache.misses, pn->total.cache_misses, sizeof(out->cache.misses));
	memcpy(out->heap_vet_why, pn->total.heap_vet_why, sizeof(out->heap_vet_why));
}

uint64
sift_agg_par_node_lookup_rows(const SiftAggParNode *pn)
{
	return pn->alone ? 0 : pn->lookup_rows;
}

const SiftStoreParOps *
sift_agg_par_ops(const SiftAggSpec *spec, const SiftStoreOps *ops)
{
	return spec->ext != NULL && spec->ext->unnest ? ops->jsonb->unnest_par : ops->par;
}

const SiftStoreParOps *
sift_agg_src_par(const SiftAggScanSrc *src)
{
	return sift_agg_par_ops(src->spec, src->ops);
}

uint32
sift_agg_par_count_distinct(const SiftAggSpec *spec)
{
	uint32		n = 0;

	for (int j = 0; j < spec->naggs; j++)
		n += sift_agg_kind_distinct(spec->agg[j].kind);
	return n;
}

double
sift_agg_par_participants(int nworkers)
{
	const double leader = parallel_leader_participation ? Max(1.0 - 0.3 * nworkers, 0.0) : 0.0;

	return Max((double) nworkers + leader, 1.0);
}

void
sift_agg_par_shape_fill(SiftAggParShape *sh, const SiftAggSpec *spec, SiftAggParStrategy strategy, int nworkers,
						uint32 n_parts, Size part_ref_bytes, uint32 n_children, uint32 n_staged_dead,
						double budget_bytes, Size lookup_bytes)
{
	const uint32 radix_nparts = sift_agg_par_radix_parts(strategy, nworkers);

	*sh = (SiftAggParShape) {
		.strategy = strategy,
		.nworkers = nworkers,
		.n_parts = n_parts,
		.part_ref_bytes = part_ref_bytes,
		.n_children = n_children,
		.n_staged_dead = n_staged_dead,
		.n_aggs = (uint32) spec->naggs,
		.n_dist = sift_agg_par_count_distinct(spec),
		.max_chunks = sift_agg_par_chunks(strategy, budget_bytes),
		.radix_nparts = radix_nparts,
		.plain_slot_bytes = (uint32) (sizeof(SiftAggRecHdr) + (Size) Max(spec->naggs, 1) * sizeof(AggAcc)),
		.lookup_bytes = lookup_bytes,
		.mem_budget = sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM),
	};
}

/*
 * What the partitions of the run take at most before their records go to files: the records the participants hand over, each group once for every participant that saw it. A COUNT(DISTINCT) sends
 * its values too. Each partition can end in a partly full chunk. The estimated total is capped at the lesser of the hash memory budget and SIFT_RADIX_DSM_POOL_MAX_BYTES so /dev/shm stays bounded.
 */
static double
chunk_budget(const SiftAggParNode *pn, int nparticipants, uint32 radix_nparts)
{
	const SiftAggSpec *spec = pn->spec;
	double		rows = 0;
	const double groups = Max((double) spec->groups_est, 1.0);
	const double rec_size = sizeof(SiftAggRecHdr) + (Size) spec->naggs * sizeof(AggAcc) + 32;
	double		group_recs;
	double		bytes;

	for (uint32 i = 0; i < pn->plan.nrefs; i++)
		rows += (double) sift_par_ref(pn->plan.refs, pn->plan.ref_bytes, i)->ngranules * sift_f2_granule_rows();
	group_recs = nparticipants * groups * (1.0 - exp(-rows / nparticipants / groups));
	if (sift_agg_par_count_distinct(spec) == 0)
		bytes = group_recs * rec_size;
	else if (!sift_agg_par_dist_lean(spec))
		bytes = rows * (sizeof(SiftAggRecHdr) + 32);
	else if (spec->nkeys == 0)
		bytes = rows * SIFT_PAR_DIST_FLAT_SHARE * (sizeof(SiftAggDistRec) + 8);
	else
		bytes = rows * (sizeof(SiftAggDistRec) + 8 * (spec->nkeys + 2)) + group_recs * rec_size;
	bytes = bytes * (groups >= SIFT_PAR_POOL_BIG_GROUPS ? SIFT_PAR_POOL_BIG : SIFT_PAR_POOL_SAFETY) + (double) radix_nparts * SIFT_RADIX_CHUNK_SIZE;
	return Min(Min((double) get_hash_memory_limit() * 0.50, (double) SIFT_RADIX_DSM_POOL_MAX_BYTES), bytes);
}

static void
plan_free(SiftAggParNode *pn)
{
	if (pn->cleanup.func)
		pn->cleanup.func(pn);
	pfree(pn->plan.refs);
	if (pn->plan.staged_dead)
		pfree(pn->plan.staged_dead);
	pfree(pn->staged_start);
	pn->plan.refs = NULL;
	pn->plan.staged_dead = NULL;
	pn->staged_start = NULL;
}

/* The units of every source, one after the other, each tagged with its source, and the deletes of the transaction of every source with where each starts: they replace the last listing */
static uint64
list_units(SiftAggParNode *pn)
{
	SiftAggScanStats stats = {0};
	SiftParPlan *each;
	SiftAggScan **scan;
	Size		ref_bytes = 0;
	uint64		granules = 0;
	uint32		nrefs = 0,
				nstaged = 0;

	const Size	raw = sift_mem_budget_bytes(pn->spec->rows ? SIFT_BUDGET_WORK_MEM : SIFT_BUDGET_HASH_MEM, 1, 1);
	const Size	need = add_size(sift_agg_par_leader_bytes(pn), pn->plan_window);
	const Size	budget = Max(raw, need);

	sift_mem_commit(&pn->owner.grant, pn->mcx, budget);
	if (pn->staged_start != NULL)
		plan_free(pn);
	if (pn->plan_window)
		return sift_agg_par_stream_units(pn, budget);
	each = palloc(pn->nsources * sizeof(SiftParPlan));
	scan = palloc(pn->nsources * sizeof(SiftAggScan *));
	for (int k = 0; k < pn->nsources; k++)
	{
		const SiftAggScanSrc *src = &pn->sources[k];

		scan[k] = sift_agg_src_par(src)->begin(src->spec, src->heap, src->index, src->keys, src->nkeys, src->quals, pn->snap, &stats, pn->star, NULL, NULL, NULL);
		sift_agg_src_par(src)->plan(scan[k], src->router, &each[k]);
		ref_bytes = Max(ref_bytes, each[k].ref_bytes);
		nrefs += each[k].nrefs;
		nstaged += each[k].nstaged;
	}
	ref_bytes = MAXALIGN(ref_bytes);
	pn->plan = (SiftParPlan) {.refs = palloc0(mul_size(Max(nrefs, 1), ref_bytes)),.ref_bytes = ref_bytes,.staged_dead = palloc(Max(nstaged, 1) * sizeof(uint64))};
	pn->staged_start = palloc((pn->nsources + 1) * sizeof(uint64));
	for (int k = 0; k < pn->nsources; k++)
	{
		pn->staged_start[k] = pn->plan.nstaged;
		for (uint32 i = 0; i < each[k].nrefs; i++)
		{
			SiftParPartHdr *ref = (SiftParPartHdr *) ((char *) pn->plan.refs + (Size) pn->plan.nrefs++ * ref_bytes);

			memcpy(ref, sift_par_ref(each[k].refs, each[k].ref_bytes, i), each[k].ref_bytes);
			ref->child_idx = (uint16) k;
			granules += ref->ngranules;
		}
		if (each[k].nstaged > 0)
			memcpy(pn->plan.staged_dead + pn->plan.nstaged, each[k].staged_dead, each[k].nstaged * sizeof(uint64));
		pn->plan.nstaged += each[k].nstaged;
		if (each[k].staged_dead != NULL)
			pfree(each[k].staged_dead);
		pfree(each[k].refs);
		sift_agg_src_par(&pn->sources[k])->end(scan[k]);
	}
	pn->staged_start[pn->nsources] = pn->plan.nstaged;
	pfree(scan);
	pfree(each);
	return granules;
}

uint64
sift_agg_par_node_list_units(SiftAggParNode *pn)
{
	MemoryContext old = MemoryContextSwitchTo(pn->mcx);
	const uint64 granules = list_units(pn);

	MemoryContextSwitchTo(old);
	return granules;
}

Size
sift_agg_par_leader_bytes(SiftAggParNode *pn)
{
	return GetMemoryChunkSpace(pn) + GetMemoryChunkSpace(pn->sources) +
		(pn->plan.refs ? GetMemoryChunkSpace(pn->plan.refs) : 0) +
		(pn->plan.staged_dead ? GetMemoryChunkSpace(pn->plan.staged_dead) : 0) +
		(pn->staged_start ? GetMemoryChunkSpace(pn->staged_start) : 0);
}

static Size
estimate_shape(SiftAggParNode *pn, ParallelContext *pcxt, Size lookup_bytes)
{
	const SiftAggSpec *spec = pn->spec;
	const Size	leader = sift_agg_par_leader_bytes(pn);

	if (spec->rows || pn->alone)
	{
		pn->shape = (SiftAggParShape) {.strategy = SAGG_P_ROWS,.nworkers = pn->alone ? 0 : pcxt->nworkers,.n_parts = pn->plan.nrefs,.part_ref_bytes = pn->plan.ref_bytes,
			.n_children = pn->nsources,.n_staged_dead = pn->plan.nstaged,.lookup_bytes = lookup_bytes,
			.mem_budget = sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM)};
		pn->shape.leader_bytes = leader;
		if (!pn->alone && sift_agg_par_admit_fits(&pn->shape, pn->plan_window))
			return sift_agg_par_admit(&pn->shape, pn->plan_window);
		pn->alone = true;
		pn->shape.nworkers = 0;
		pn->shape.consumers = 0;
		pn->shape.max_chunks = 0;
		return sift_agg_par_dsm_size(&pn->shape);
	}
	const SiftAggParStrategy strategy = (SiftAggParStrategy) spec->par_strategy;
	const uint32 radix_nparts = sift_agg_par_radix_parts(strategy, pcxt->nworkers);
	const int	npart = Max(pcxt->nworkers + (parallel_leader_participation ? 1 : 0), 1);

	sift_agg_par_shape_fill(&pn->shape, spec, strategy, pcxt->nworkers, pn->plan.nrefs, pn->plan.ref_bytes,
							pn->nsources, pn->plan.nstaged, chunk_budget(pn, npart, radix_nparts), lookup_bytes);
	pn->shape.leader_bytes = leader;
	if (!sift_agg_par_admit_fits(&pn->shape, pn->plan_window))
	{
		pn->alone = true;
		pn->shape = (SiftAggParShape) {.strategy = SAGG_P_ROWS,.nworkers = 0,.n_parts = pn->plan.nrefs,.part_ref_bytes = pn->plan.ref_bytes,
			.n_children = pn->nsources,.n_staged_dead = pn->plan.nstaged,.lookup_bytes = lookup_bytes,
			.leader_bytes = leader,.mem_budget = sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM)};
		return sift_agg_par_dsm_size(&pn->shape);
	}
	return sift_agg_par_admit(&pn->shape, pn->plan_window);
}

Size
sift_agg_par_node_estimate_planned(SiftAggParNode *pn, ParallelContext *pcxt)
{
	return estimate_shape(pn, pcxt, 0);
}

/* The leader lists the units of the scan once; the block holds them for every participant */
Size
sift_agg_par_node_estimate(SiftAggParNode *pn, ParallelContext *pcxt)
{
	MemoryContext old = MemoryContextSwitchTo(pn->mcx);
	const Size	lookup_bytes = pn->star != NULL && !pn->force_alone ? lookup_read(pn) : 0;
	const Size	raw = sift_mem_raw_bytes(pn->spec->rows ? SIFT_BUDGET_WORK_MEM : SIFT_BUDGET_HASH_MEM);

	if (!pn->alone && pn->plan_window && !sift_mem_fits(raw, sift_agg_par_leader_bytes(pn), pn->plan_window))
		pn->alone = true;
	if (!pn->alone)
		list_units(pn);
	MemoryContextSwitchTo(old);
	return estimate_shape(pn, pcxt, lookup_bytes);
}

/* MEM[MEM-AGG-17]: parallel granules_of array (nrefs * 4B, freed after the morsel table copied it; was leaked on every init and rescan) */
static uint32 *
granules_of(const SiftAggParNode *pn)
{
	uint32	   *g = palloc(Max(pn->plan.nrefs, 1) * sizeof(uint32));

	for (uint32 i = 0; i < pn->plan.nrefs; i++)
		g[i] = sift_par_ref(pn->plan.refs, pn->plan.ref_bytes, i)->ngranules;
	return g;
}

/* The units listed last go to the block: false when they need more room than it was laid out with (a rescan whose parameters widen the scan) */
static bool
units_share(SiftAggParNode *pn, SiftAggParDsmHdr *h)
{
	if (pn->alone)
		return true;
	if (pn->plan.nrefs > pn->shape.n_parts || pn->plan.ref_bytes > h->part_ref_bytes || pn->plan.nstaged > pn->shape.n_staged_dead)
		return false;
	for (uint32 i = 0; i < pn->plan.nrefs; i++)
		memcpy((char *) h + h->parts_off + (Size) i * h->part_ref_bytes, sift_par_ref(pn->plan.refs, pn->plan.ref_bytes, i), pn->plan.ref_bytes);
	memcpy(sift_agg_par_staged_starts(h), pn->staged_start, (Size) (pn->nsources + 1) * sizeof(uint64));
	if (pn->plan.nstaged > 0)
		memcpy(sift_agg_par_staged_starts(h) + pn->nsources + 1, pn->plan.staged_dead, (Size) pn->plan.nstaged * sizeof(uint64));
	h->streamed = pn->cleanup.func != NULL;
	h->n_parts = pn->plan.nrefs;
	h->n_staged_dead = pn->plan.nstaged;
	return true;
}

static void
rebalance_morsels(const SiftAggParNode *pn, SiftAggParDsmHdr *h)
{
	SiftMorselQueue *q = sift_agg_par_morsels(h);

	if (pn->alone || q->n_lanes <= 1 || q->total == 0)
		return;
	if (h->streamed)
	{
		sift_agg_par_stream_rebalance(h, q);
		return;
	}
	{
		SiftMorselLanePlan plan;
		uint64		total_work = 0;

		for (uint32 i = 0; i < pn->plan.nrefs; i++)
		{
			const SiftParPartHdr *ref = sift_par_ref(pn->plan.refs, pn->plan.ref_bytes, i);

			if (ref->ngranules > 0)
				total_work += ref->est_work > 0 ? ref->est_work : (uint64) ref->ngranules;
		}
		if (total_work == 0)
			return;
		sift_morsel_lane_plan_init(&plan, q->n_lanes, q->total, total_work);
		for (uint32 i = 0; i < pn->plan.nrefs; i++)
		{
			const SiftParPartHdr *ref = sift_par_ref(pn->plan.refs, pn->plan.ref_bytes, i);

			sift_morsel_lane_plan_add(&plan, ref->ngranules, ref->est_work);
		}
		sift_morsel_lane_plan_finish(&plan, q);
	}
}

void
sift_agg_par_node_initialize(SiftAggParNode *pn, ParallelContext *pcxt, void *chunk)
{
	uint32	   *granules = granules_of(pn);
	SiftAggParDsmHdr *h = sift_agg_par_dsm_init(chunk, pcxt->seg, &pn->shape, granules);

	pfree(granules);
	(void) units_share(pn, h);
	rebalance_morsels(pn, h);
	pn->hdr = h;
	pn->owner.launch = pcxt;
	if (pn->star != NULL)
		lookup_share(pn, pcxt, h, h->lookup_bytes);
	else if (pn->alone)
		set_alone(pn, pcxt, h, true);
	pn->have_total = false;
	pn->total = (SiftAggParWorkerStats) {0};
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(LOG, "ADMIT %d %d coordinator seg=%u participating=%d meta=%zu query=%zu",
			 sift_test_phase_gate, MyProcPid, h->seg_handle, parallel_leader_participation,
			 pn->shape.leader_bytes,
			 MemoryContextMemAllocated(pn->mcx, true));
#endif
}

/*
 * The scan starts again: the run of this process is over and so is what the participants left. The parameters the leader bound again may name other units than the last run's (a
 * key that widens keeps no granule a narrower one pruned), so they are listed again
 */
void
sift_agg_par_node_reinitialize(SiftAggParNode *pn, ParallelContext *pcxt, void *chunk)
{
	MemoryContext old;
	Size		lookup_bytes;
	uint32	   *granules;

	sift_agg_par_node_end(pn);
	pn->have_total = false;
	pn->total = (SiftAggParWorkerStats) {0};
	pn->owner.launch = pcxt;
	pn->hdr = sift_agg_par_dsm_block(chunk);
	if (pn->force_alone || pn->hdr->nworkers_planned == 0)
	{
		set_alone(pn, pcxt, pn->hdr, true);
		return;
	}
	pn->alone = false;
	old = MemoryContextSwitchTo(pn->mcx);
	{
		const bool	reuse = pn->star != NULL && pn->lookup_valid && sift_agg_star_reusable(pn->star);

		if (reuse)
		{
			sift_agg_star_map(pn->star, (const char *) pn->hdr + pn->hdr->lookup_off);
			lookup_keys(pn);
			lookup_bytes = pn->hdr->lookup_bytes;
		}
		else
		{
			pn->lookup_valid = false;
			lookup_bytes = pn->star != NULL ? lookup_read(pn) : 0;
		}
		list_units(pn);
		MemoryContextSwitchTo(old);
		if (!units_share(pn, pn->hdr))
		{
			set_alone(pn, pcxt, pn->hdr, true);
			return;
		}
		granules = granules_of(pn);
		sift_agg_par_dsm_reinit(pn->hdr, granules);
		pfree(granules);
		rebalance_morsels(pn, pn->hdr);
		if (pn->star != NULL && !reuse)
			lookup_share(pn, pcxt, pn->hdr, lookup_bytes);
		else
			set_alone(pn, pcxt, pn->hdr, pn->alone);
	}
}

void
sift_agg_par_node_worker(SiftAggParNode *pn, void *chunk)
{
	SiftAggParDsmHdr *h = sift_agg_par_dsm_block(chunk);

	SIFT_INVARIANT(h->magic == SIFT_AGG_PAR_DSM_MAGIC, "the leader initialized the shared block of the parallel aggregate");
	if (!h->alone && h->strategy != SAGG_P_ROWS)
		sift_par_worker_attach_custom(sift_agg_par_coord(h), dsm_find_mapping(h->seg_handle));
	pn->hdr = h;
	if (pn->star != NULL && !h->alone)
	{
		sift_agg_star_map(pn->star, (const char *) h + h->lookup_off);
		lookup_keys(pn);
	}
}

/* Only the leader knows when LaunchParallelWorkers has closed. Retire
 * vacant slots without changing the grant of any participant already in. */
void
sift_agg_par_launched(SiftAggParOwner *owner, MemoryContext cx, SiftParMemBudget *budget)
{
	if (owner->launch != NULL)
	{
		const uint32 consumers = owner->launch->nworkers_launched + 1;
		const Size	fixed = pg_atomic_read_u64(&budget->reserved_bytes);

		const bool	closed = sift_par_budget_close(budget, consumers);

		SIFT_INVARIANT(closed, "the launch covers every claimed slot");
		sift_mem_commit(&owner->grant, cx, fixed + consumers * budget->slot_bytes);
		owner->launch = NULL;
	}
}

bool
sift_agg_par_node_next(SiftAggParNode *pn, Datum *values, bool *isnull)
{
	MemoryContext old;
	bool		got;

	if (pn->hdr->alone)
		return false;
	sift_agg_par_launched(&pn->owner, pn->mcx, &pn->hdr->mem_budget);
	if (pn->run == NULL)
		pn->run_cx = sift_mem_allocset_exact_create(pn->mcx, "sift agg participant");
	old = MemoryContextSwitchTo(pn->run_cx);
	if (pn->run == NULL)
	{
		sift_agg_par_engine_make(&pn->eng, pn->spec, pn->run_cx, pn->tuple_cx, pn->desc, pn->hdr, pn->sources, pn->star, pn->snap);
		if (pn->spec->topk > 0)
			pn->topk = sift_agg_par_topk_new(pn->run_cx, pn->spec, pn->desc);
		pn->run = sift_agg_par_run_new(pn->hdr, &pn->eng, pn->topk != NULL ? sift_agg_par_topk_heap(pn->topk) : NULL);
	}
	got = pn->topk != NULL ? sift_agg_par_topk_next(pn->topk, pn->run, values, isnull) : sift_agg_par_next(pn->run, values, isnull);
	MemoryContextSwitchTo(old);
	return got;
}

static void
scan_reserved_rows(SiftAggParNode *pn, SiftAggRows *rows, SiftAggScanStats *stats)
{
	sift_phase_visit(sift_resource_id(agg_parallel_rows, scan_reserved_rows_visits, count));
	SiftAggParDsmHdr *h = pn->hdr;
	SiftMorselQueue *q = sift_agg_par_morsels(h);
	uint32		pid;
	SiftAggScan **scan;
	SiftAggParWorkerStats *work;
	SiftMorsel	m;
	SiftAggParReader *reader;

	sift_agg_rows_set_shared_bound(rows, &q->topn_theta);
	pid = pg_atomic_fetch_add_u32(&h->next_pid, 1);
	reader = sift_agg_par_reader(h);
	scan = palloc0(pn->nsources * sizeof(*scan));
	work = sift_agg_par_stats(h, (int) pid);
	while (sift_morsel_claim(q, pid, &m))
	{
		bool		stop = false;

		while (m.n)
		{
			SiftMorsel	unit;
			const SiftParPartHdr *ref = sift_agg_par_read_unit(h, reader, &m, &unit);
			const uint32 k = ref->child_idx;
			const SiftAggScanSrc *src = &pn->sources[k];
			const SiftStoreParOps *ops = sift_agg_src_par(src);

			CHECK_FOR_INTERRUPTS();
			sift_agg_rows_sync_bound(rows);
			if (sift_agg_par_unit_excluded(h, reader, sift_agg_rows_bound(rows), &stop))
			{
				stats->grans_pruned_zone += unit.n;
				if (stop)
				{
					stats->grans_pruned_zone += m.n + sift_morsel_drain(q);
					m.n = 0;
					break;
				}
				continue;
			}
			if (scan[k] == NULL)
			{
				scan[k] = ops->begin(src->spec, src->heap, src->index, src->keys, src->nkeys, src->quals, pn->snap, stats, pn->star, rows, NULL, NULL);
				sift_agg_par_begin_unit(h, reader, ops, scan[k], k);
			}
			sift_agg_rows_source(rows, k);
			ops->morsel(scan[k], NULL, ref, unit.first, unit.n);
		}
		if (m.stolen)
			work->morsels_stolen++;
		if (stop)
			break;
	}
	sift_agg_rows_set_shared_bound(rows, NULL);
	for (int k = 0; k < pn->nsources; k++)
		if (scan[k] != NULL)
			sift_agg_src_par(&pn->sources[k])->end(scan[k]);
	if (IsParallelWorker())
	{
		SiftAggScanStats zero = {0};

		sift_agg_par_fold_stats(work, stats, &zero);
		work->workers = 1;
	}
	sift_agg_par_reader_close(reader);
	pfree(scan);
}

void
sift_agg_par_node_rows(SiftAggParNode *pn, SiftAggRows *rows, SiftAggScanStats *stats)
{
	SiftParMemBudget *budget = &pn->hdr->mem_budget;
	const uint32 generation = budget->generation;

	if (pn->hdr->alone)
		return;
	sift_agg_par_launched(&pn->owner, pn->mcx, budget);
	const bool	joined = sift_par_budget_join(budget, generation);

	SIFT_INVARIANT(joined, "a parallel row scan takes an unclaimed slot");
	PG_TRY();
	{
		scan_reserved_rows(pn, rows, stats);
	}
	PG_FINALLY();
	{
		const bool	released = sift_par_budget_leave(budget, generation);

		SIFT_INVARIANT(released, "row scan releases the slot it acquired");
	}
	PG_END_TRY();
}

/* This process is done with the run: it leaves the barrier and publishes its counters before the segment goes away */
void
sift_agg_par_node_end(SiftAggParNode *pn)
{
	if (pn->star != NULL)
		sift_agg_star_close(pn->star);
	if (pn->run == NULL)
		return;
	sift_agg_par_run_end(pn->run);
	pn->run = NULL;
	if (pn->topk != NULL)
		sift_agg_par_topk_end(pn->topk);
	pn->topk = NULL;
	sift_agg_par_engine_end(&pn->eng);
	if (pn->run_cx != NULL)
		MemoryContextDelete(pn->run_cx);
	pn->run_cx = NULL;
}

static void
add_stats(SiftAggParWorkerStats *t, const SiftAggParWorkerStats *s)
{
	uint64	   *d = (uint64 *) t;
	const uint64 *p = (const uint64 *) s;

	for (Size i = 0; i < sizeof(*t) / sizeof(uint64); i++)
		d[i] += p[i];
}

void
sift_agg_par_node_shutdown(SiftAggParNode *pn)
{
	SiftAggParDsmHdr *h = pn->hdr;

	sift_agg_par_node_end(pn);
	pn->hdr = NULL;
	if (h == NULL || pn->have_total || h->alone)
		return;
	for (uint32 pid = 0; pid < pg_atomic_read_u32(&h->next_pid); pid++)
		add_stats(&pn->total, sift_agg_par_stats(h, (int) pid));
#ifdef SIFT_TESTING
	if (!IsParallelWorker())
	{
		SIFT_EXEC_DICT_STAT_ADD(code_u32_decodes, pn->total.dict_code_u32_decodes);
		SIFT_EXEC_DICT_STAT_ADD(code_i64_temps, pn->total.dict_code_i64_temps);
		SIFT_EXEC_DICT_STAT_ADD(str_view_allocs, pn->total.dict_str_view_allocs);
		SIFT_EXEC_DICT_STAT_ADD(group_batches, pn->total.dict_group_batches);
		SIFT_EXEC_DICT_STAT_ADD(dist_batches, pn->total.dict_dist_batches);
		SIFT_EXEC_DICT_STAT_ADD(shared_batches, pn->total.dict_shared_batches);
	}
#endif
	pn->ring_recs = pg_atomic_read_u64(&h->ring.total_recs);
	pn->ring_bytes = pg_atomic_read_u64(&h->ring.total_bytes);
	pn->radix_parts = h->radix_nparts;
	if (!IsParallelWorker() && h->strategy != SAGG_P_ROWS)
		elog(DEBUG1, "sift agg %s: %u of %u radix partitions spilled", sift_agg_par_strategy_name(h->strategy), sift_par_coord_parts_spilled(sift_agg_par_coord(h)), h->radix_nparts);
	pn->escalated = pg_atomic_read_u32(&h->escalated) != 0;
	pn->have_total = true;
#ifdef SIFT_TESTING
	if (sift_test_phase_gate && !IsParallelWorker() && h->strategy != SAGG_P_ROWS)
		elog(LOG, "ADMIT %d %d shutdown seg=%u active=%u peak=" UINT64_FORMAT " rows=" UINT64_FORMAT " groups=" UINT64_FORMAT
			 " recs=" UINT64_FORMAT " payload=" UINT64_FORMAT " spills=%u parts=" UINT64_FORMAT " escalated=%d",
			 sift_test_phase_gate, MyProcPid, h->seg_handle, pg_atomic_read_u32(&h->mem_budget.active_workers),
			 h->mem_budget.peak_reserved, pn->total.rows_scanned, pn->total.groups_emitted, pn->ring_recs, pn->ring_bytes,
			 sift_par_coord_parts_spilled(sift_agg_par_coord(h)), pn->total.radix_parts_claimed, pn->escalated);
#endif
}

void
sift_agg_par_node_explain(const SiftAggParNode *par, SiftAggExplainStats *ex)
{
	SiftAggParSummary ps;

	sift_agg_par_node_summary(par, &ps);
	ex->par_strategy = ps.strategy;
	ex->par_ran = ps.ran;
	ex->par_escalated = ps.escalated;
	ex->grans_scanned += ps.grans_scanned;
	ex->grans_pruned_zone += ps.grans_pruned_zone;
	ex->grans_pruned_bloom += ps.grans_pruned_bloom;
	ex->grans_pruned_skip += ps.grans_pruned_skip;
	ex->grans_pruned_search += ps.grans_pruned_search;
	ex->grans_pruned_dict += ps.grans_pruned_dict;
	ex->grans_pruned_tid += ps.grans_pruned_tid;
	ex->grans_pruned_router += ps.grans_pruned_router;
	ex->l0_slabs_read += ps.l0_slabs_read;
	ex->bytes_compressed += ps.bytes_compressed;
	ex->bytes_decoded += ps.bytes_decoded;
	for (int i = 0; i < SIFT_CACHE_CLS_COUNT; i++)
	{
		ex->cache.hits[i] += ps.cache.hits[i];
		ex->cache.misses[i] += ps.cache.misses[i];
	}
	ex->coverage.direct += ps.coverage_direct;
	ex->coverage.parts += ps.coverage_parts;
	ex->coverage.granules += ps.coverage_granules;
	ex->coverage.residual += ps.coverage_residual;
	ex->grans_preagg += ps.grans_preagg;
	ex->grans_preagg_delta += ps.grans_preagg_delta;
	ex->grans_preagg_super += ps.grans_preagg_super;
	ex->grans_preagg_net += ps.grans_preagg_net;
	ex->grans_except_read += ps.grans_except_read;
	ex->point_rows += ps.point_rows;
	ex->heap_vet_rows += ps.heap_vet_rows;
	ex->log_vet_rows += ps.log_vet_rows;
	ex->heap_rows_dead += ps.heap_rows_dead;
	ex->heap_vet_blocks += ps.heap_vet_blocks;
	for (int w = 0; w < SIFT_VET_NWHY; w++)
		ex->heap_vet_why[w] += ps.heap_vet_why[w];
	ex->aio_batches += ps.aio_batches;
	ex->aio_blocks += ps.aio_blocks;
	ex->par_morsels_stolen = ps.morsels_stolen;
	ex->par_radix_parts = ps.radix_parts;
	ex->par_partial_recs = ps.partial_recs;
	ex->par_partial_bytes = ps.partial_bytes;
}
