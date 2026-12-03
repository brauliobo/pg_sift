/*
 * agg/hybrid/par.c - parallel Sift Hybrid Aggregate: partitions the BM25 match space into disjoint
 * heap/table block ranges distributed through SiftMorselQueue, folds each morsel's surviving store
 * rows into each participant's SiftAggGroup, and combines partial groups through SiftAggParRun
 * (two-stage or radix exchange in DSM).
 */
#include "postgres.h"

#include <math.h>

#include "access/parallel.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeAgg.h"
#include "miscadmin.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"
#include "storage/dsm.h"
#include "utils/dsa.h"
#include "utils/guc.h"

#include "agg/agg.h"
#include "agg/expr/pg.h"
#include "agg/gen/gen.h"
#include "agg/hybrid/par.h"
#include "agg/par/pg.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/test_gucs.h"
#include "bm25/eval/eval.h"
#include "core/sift.h"

#define SIFT_HYB_PAR_MAGIC		0x53485041U
#define SIFT_HYB_PAR_MIN_ROWS	2000.0

typedef struct HybridParHdr
{
	uint32		magic;
	uint32		n_units;
	uint32		blk_step;
	BlockNumber nblocks;
	Size		agg_off;
	dsa_pointer dir_dp;
	pg_atomic_uint64 chunks;
	pg_atomic_uint64 bridge_tids;
	pg_atomic_uint64 grans_seen;
	pg_atomic_uint64 grans_skipped;
	pg_atomic_uint64 rows_agg;
	pg_atomic_uint64 heap_vet_rows;
	pg_atomic_uint64 workers_ran;
} HybridParHdr;

struct HybridAggPar
{
	HybridState *h;
	const SiftAggSpec *spec;
	TupleDesc	desc;
	MemoryContext mcx;
	MemoryContext tuple_cx;
	HybridParFoldFn fold_morsel;
	void	   *fold_arg;

	HybridParHdr *hdr;
	SiftAggParDsmHdr *agg_hdr;
	SiftAggParShape shape;
	SiftAggParEngine eng;
	SiftAggParRun *run;

	void	   *dir_buf;
	Size		dir_len;
	dsa_pointer dir_dp;
	uint32		n_units;
	uint32		blk_step;
	BlockNumber nblocks;

	bool		published;
	bool		have_total;
	uint64		total_chunks;
	uint64		total_bridge_tids;
	uint64		total_grans_seen;
	uint64		total_grans_skipped;
	uint64		total_rows_agg;
	uint64		total_heap_vet_rows;
	uint64		total_workers;
	uint64		ring_recs;
	uint64		ring_bytes;
	uint32		radix_parts;
	bool		escalated;
};

static uint32
count_distinct(const SiftAggSpec *spec)
{
	uint32		n = 0;

	for (int j = 0; j < spec->naggs; j++)
		n += sift_agg_kind_distinct(spec->agg[j].kind);
	return n;
}

static bool
has_float_sum_avg(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
		if ((spec->agg[j].kind == SAGG_SUM || spec->agg[j].kind == SAGG_AVG) &&
			(spec->agg[j].arg.typid == FLOAT4OID || spec->agg[j].arg.typid == FLOAT8OID))
			return true;
	return false;
}

static double
participants_of(int workers)
{
	double		leader = parallel_leader_participation ? Max(1.0 - 0.3 * workers, 0.0) : 0.0;

	return Max((double) workers + leader, 1.0);
}

void
sift_hybrid_agg_add_par_path(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, const SiftHybridEst *e, SiftHybridDir dir, double cost,
							 const SiftAggSpec *spec, double groups, List *priv_base, List *exprs, List *scan_tlist, List *having, int ngroup,
							 const CustomPathMethods *methods)
{
	RangeTblEntry *rte;
	SiftAggSpec par_spec;
	SiftAggParStrategy strategy;
	CustomPath *cp;
	GatherPath *gather;
	int			nworkers;
	double		part;
	Cost		par_cost;
	bool		force;

	if (max_parallel_workers_per_gather <= 0 || !sift_parallel_scan || !rel->consider_parallel || !root->glob->parallelModeOK)
		return;
	if (dir == SIFT_HYB_OR || e->reads_score || spec->lock_k > 0 || spec->proj != NULL || spec->ext != NULL)
		return;
	rte = planner_rt_fetch(rel->relid, root);
	if (root->parse->hasRowSecurity || rte->securityQuals != NIL || rte->security_barrier)
		return;
	if (!is_parallel_safe(root, (Node *) exprs) || !is_parallel_safe(root, (Node *) out->reltarget->exprs) || !is_parallel_safe(root, (Node *) having))
		return;
	if (sift_agg_spec_serial_why(root, spec) != NULL)
		return;
	foreach_node(Aggref, a, spec->gen_written)
		if (sift_agg_gen_serial_why(root, a) != NULL)
			return;
	if (sift_agg_exact_float && has_float_sum_avg(spec))
		return;
	{
		const uint32 ndist = count_distinct(spec);
		bool		plain_set = spec->nkeys == 0 && spec->nsets == 0;

		for (int i = 0; i < spec->nsets; i++)
			plain_set |= spec->set_mask[i] == 0;
		if (ndist > SIFT_PAR_MAX_DIST || (ndist > 0 && plain_set && (spec->nkeys > 0 || spec->nsets > 0)))
			return;
	}
	force = parallel_setup_cost == 0.0 || debug_parallel_query != DEBUG_PARALLEL_OFF || sift_agg_par_min_rows == 0;
	if (!force && e->rows * e->sel_bm25 < Max((double) sift_agg_par_min_rows, SIFT_HYB_PAR_MIN_ROWS))
		return;
	nworkers = force ? max_parallel_workers_per_gather : Min(max_parallel_workers_per_gather, Max(1, (int) ceil(Max(e->heap_blocks, 1.0) / 4.0)));
	if (count_distinct(spec) > 0)
		strategy = spec->nkeys == 0 ? SAGG_P_RADIX_UNGROUPED_DIST : SAGG_P_RADIX_GROUPED;
	else if (groups <= (double) sift_agg_par_two_stage_cap((uint32) nworkers))
		strategy = SAGG_P_TWO_STAGE;
	else
		strategy = SAGG_P_RADIX_GROUPED;
	part = participants_of(nworkers);
	par_cost = parallel_setup_cost + cost / part + (cpu_tuple_cost + parallel_tuple_cost) * groups;
	par_spec = *spec;
	par_spec.par_strategy = strategy;
	par_spec.par_workers = nworkers;
	par_spec.part_finish = false;
	par_spec.serial_because = NULL;
	cp = makeNode(CustomPath);
	cp->path.pathtype = T_CustomScan;
	cp->path.parent = out;
	cp->path.pathtarget = out->reltarget;
	cp->path.parallel_aware = true;
	cp->path.parallel_safe = true;
	cp->path.parallel_workers = nworkers;
	cp->path.rows = clamp_row_est(groups / part);
	cp->path.startup_cost = cp->path.total_cost = par_cost;
	cp->methods = methods;
	cp->custom_private = list_make5(priv_base, exprs, sift_agg_spec_pack(&par_spec), scan_tlist, list_make2(having, makeInteger(ngroup)));
	gather = create_gather_path(root, out, &cp->path, out->reltarget, NULL, &groups);
	gather->path.startup_cost = gather->path.total_cost = par_cost;
	add_path(out, (Path *) gather);
}

/* ---- executor ---- */

static HybridParHdr *
hdr_of(void *chunk)
{
	return (HybridParHdr *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, chunk);
}

static void
plan_units(HybridAggPar *par, int nworkers)
{
	const BlockNumber nblocks = sift_vis_nblocks(par->h->heap);
	const uint32 target = Max(8U, (uint32) (nworkers + 1) * 4U);

	par->nblocks = nblocks;
	if (nblocks <= 1)
	{
		par->blk_step = 1;
		par->n_units = 1;
		return;
	}
	par->blk_step = (uint32) (((uint64) nblocks + target - 1) / target);
	if (par->blk_step > SIFT_SB_PAGES)
		par->blk_step = SIFT_SB_PAGES;
	if (par->blk_step < 1)
		par->blk_step = 1;
	par->n_units = (uint32) (((uint64) nblocks + par->blk_step - 1) / par->blk_step);
}

static void
free_dir_dsa(HybridAggPar *par)
{
	dsa_area   *dsa = par->h->css.ss.ps.state->es_query_dsa;

	if (DsaPointerIsValid(par->dir_dp))
	{
		if (dsa != NULL)
			dsa_free(dsa, par->dir_dp);
		par->dir_dp = InvalidDsaPointer;
	}
	if (par->dir_buf != NULL)
	{
		pfree(par->dir_buf);
		par->dir_buf = NULL;
		par->dir_len = 0;
	}
	par->h->shared_dir = NULL;
}

static dsa_pointer
share_dir_dsa(HybridAggPar *par)
{
	dsa_area   *dsa = par->h->css.ss.ps.state->es_query_dsa;
	dsa_pointer dp;

	if (par->dir_buf == NULL)
		par->dir_buf = sift_index_dir_export(par->h->text_index, &par->dir_len);
	if (par->dir_buf == NULL || par->dir_len == 0 || dsa == NULL)
		return InvalidDsaPointer;
	dp = dsa_allocate_extended(dsa, par->dir_len, DSA_ALLOC_NO_OOM);
	if (!DsaPointerIsValid(dp))
		return InvalidDsaPointer;
	memcpy(dsa_get_address(dsa, dp), par->dir_buf, par->dir_len);
	pfree(par->dir_buf);
	par->dir_buf = NULL;
	par->dir_dp = dp;
	par->h->shared_dir = dsa_get_address(dsa, dp);
	return dp;
}

static void
init_hdr_atomics(HybridParHdr *h)
{
	pg_atomic_init_u64(&h->chunks, 0);
	pg_atomic_init_u64(&h->bridge_tids, 0);
	pg_atomic_init_u64(&h->grans_seen, 0);
	pg_atomic_init_u64(&h->grans_skipped, 0);
	pg_atomic_init_u64(&h->rows_agg, 0);
	pg_atomic_init_u64(&h->heap_vet_rows, 0);
	pg_atomic_init_u64(&h->workers_ran, 0);
}

static double
chunk_budget(const SiftAggSpec *spec, int nparticipants, uint32 radix_nparts)
{
	const double groups = Max((double) spec->groups_est, 1.0);
	const double rec_size = sizeof(SiftAggRecHdr) + (Size) Max(spec->naggs, 1) * sizeof(AggAcc) + 32;
	double		bytes = (double) nparticipants * groups * rec_size * 1.25 + (double) radix_nparts * SIFT_RADIX_CHUNK_SIZE;

	return Min(Min((double) get_hash_memory_limit(), (double) SIFT_RADIX_DSM_POOL_MAX_BYTES), bytes);
}

HybridAggPar *
sift_hybrid_agg_par_new(HybridState *h, const SiftAggSpec *spec, TupleDesc desc, MemoryContext mcx, MemoryContext tuple_cx,
						HybridParFoldFn fold_morsel, void *fold_arg)
{
	HybridAggPar *par = MemoryContextAllocZero(mcx, sizeof(HybridAggPar));

	*par = (HybridAggPar) {.h = h,.spec = spec,.desc = desc,.mcx = mcx,.tuple_cx = tuple_cx,.fold_morsel = fold_morsel,.fold_arg = fold_arg,.dir_dp = InvalidDsaPointer};
	return par;
}

Size
sift_hybrid_agg_par_estimate(HybridAggPar *par, ParallelContext *pcxt)
{
	const SiftAggSpec *spec = par->spec;
	const SiftAggParStrategy strategy = spec->par_strategy != SAGG_P_SERIAL ? (SiftAggParStrategy) spec->par_strategy : SAGG_P_TWO_STAGE;
	const uint32 radix_nparts = sift_agg_par_radix_parts(strategy, pcxt->nworkers);
	MemoryContext old = MemoryContextSwitchTo(par->mcx);

	if (par->dir_buf == NULL)
		par->dir_buf = sift_index_dir_export(par->h->text_index, &par->dir_len);
	plan_units(par, pcxt->nworkers);
	par->shape = (SiftAggParShape) {
		.strategy = strategy,
		.nworkers = pcxt->nworkers,
		.n_parts = 1,
		.part_ref_bytes = 0,
		.n_children = 0,
		.n_staged_dead = 0,
		.n_aggs = (uint32) spec->naggs,
		.n_dist = count_distinct(spec),
		.max_chunks = sift_agg_par_chunks(strategy, chunk_budget(spec, pcxt->nworkers + 1, radix_nparts)),
		.radix_nparts = radix_nparts,
		.plain_slot_bytes = (uint32) (sizeof(SiftAggRecHdr) + (Size) Max(spec->naggs, 1) * sizeof(AggAcc)),
		.lookup_bytes = 0
	};
	MemoryContextSwitchTo(old);
	return SIFT_PAR_SHM_ALIGN + TYPEALIGN(SIFT_PAR_SHM_ALIGN, sizeof(HybridParHdr)) + sift_agg_par_dsm_size(&par->shape);
}

void
sift_hybrid_agg_par_initialize(HybridAggPar *par, ParallelContext *pcxt, void *chunk)
{
	HybridParHdr *hdr = hdr_of(chunk);
	const Size	agg_off = TYPEALIGN(SIFT_PAR_SHM_ALIGN, sizeof(HybridParHdr));
	uint32		granules[1] = {par->n_units};

	memset(hdr, 0, sizeof(*hdr));
	hdr->magic = SIFT_HYB_PAR_MAGIC;
	hdr->n_units = par->n_units;
	hdr->blk_step = par->blk_step;
	hdr->nblocks = par->nblocks;
	hdr->agg_off = agg_off;
	hdr->dir_dp = share_dir_dsa(par);
	init_hdr_atomics(hdr);
	par->agg_hdr = sift_agg_par_dsm_init((char *) hdr + agg_off, pcxt->seg, &par->shape, granules);
	par->hdr = hdr;
	par->published = false;
	par->have_total = false;
}

void
sift_hybrid_agg_par_reinitialize(HybridAggPar *par, ParallelContext *pcxt, void *chunk)
{
	HybridParHdr *hdr = hdr_of(chunk);
	uint32		granules[1];

	sift_hybrid_agg_par_end(par);
	free_dir_dsa(par);
	plan_units(par, pcxt->nworkers);
	hdr->n_units = par->n_units;
	hdr->blk_step = par->blk_step;
	hdr->nblocks = par->nblocks;
	hdr->dir_dp = share_dir_dsa(par);
	init_hdr_atomics(hdr);
	granules[0] = par->n_units;
	par->agg_hdr = sift_agg_par_dsm_block((char *) hdr + hdr->agg_off);
	sift_agg_par_dsm_reinit(par->agg_hdr, granules);
	par->hdr = hdr;
	par->published = false;
	par->have_total = false;
}

void
sift_hybrid_agg_par_worker(HybridAggPar *par, void *chunk)
{
	HybridParHdr *hdr = hdr_of(chunk);
	SiftAggParDsmHdr *ah;
	dsa_area   *dsa = par->h->css.ss.ps.state->es_query_dsa;

	SIFT_INVARIANT(hdr->magic == SIFT_HYB_PAR_MAGIC, "sift: leader initialized hybrid parallel shared block");
	ah = sift_agg_par_dsm_block((char *) hdr + hdr->agg_off);
	SIFT_INVARIANT(ah->magic == SIFT_AGG_PAR_DSM_MAGIC, "sift: leader initialized aggregate parallel shared block");
	sift_par_worker_attach_custom(sift_agg_par_coord(ah), dsm_find_mapping(ah->seg_handle));
	par->hdr = hdr;
	par->agg_hdr = ah;
	par->published = false;
	if (DsaPointerIsValid(hdr->dir_dp) && dsa != NULL)
		par->h->shared_dir = dsa_get_address(dsa, hdr->dir_dp);
}

bool
sift_hybrid_agg_par_attached(const HybridAggPar *par)
{
	return par != NULL && par->hdr != NULL && par->agg_hdr != NULL;
}

static HybridAggPar *cur_par;

static void
hybrid_par_scan_morsel(void *local, const SiftMorsel *m, SiftAggParWorkerStats *stats)
{
	HybridAggPar *par = cur_par;
	const HybridParHdr *hdr = par->hdr;
	const uint64 lo64 = (uint64) m->first * hdr->blk_step;
	const uint64 hi64 = (uint64) (m->first + m->n) * hdr->blk_step;
	const BlockNumber blk_lo = (BlockNumber) lo64;
	const BlockNumber blk_hi = (m->first + m->n >= hdr->n_units || hi64 >= (uint64) InvalidBlockNumber) ? InvalidBlockNumber : (BlockNumber) hi64;
	SiftAggGroup *group = sift_agg_par_local_group(local);

	par->fold_morsel(par->fold_arg, group, blk_lo, blk_hi);
	(void) stats;
}

bool
sift_hybrid_agg_par_next(HybridAggPar *par, Datum *values, bool *isnull)
{
	MemoryContext old = MemoryContextSwitchTo(par->mcx);
	HybridAggPar *prev = cur_par;
	bool		got;

	if (par->run == NULL)
	{
		sift_agg_par_engine_make(&par->eng, par->spec, par->mcx, par->tuple_cx, par->desc, par->agg_hdr, NULL, NULL, par->h->css.ss.ps.state->es_snapshot);
		par->eng.scan_morsel = hybrid_par_scan_morsel;
		par->eng.scan_unmatched = NULL;
		par->run = sift_agg_par_run_new(par->agg_hdr, &par->eng, NULL);
	}
	cur_par = par;
	PG_TRY();
	{
		got = sift_agg_par_next(par->run, values, isnull);
	}
	PG_CATCH();
	{
		cur_par = prev;
		MemoryContextSwitchTo(old);
		PG_RE_THROW();
	}
	PG_END_TRY();
	cur_par = prev;
	MemoryContextSwitchTo(old);
	return got;
}

void
sift_hybrid_agg_par_publish_hybrid(HybridAggPar *par, const SiftHybridStats *hs, uint64 grans_seen, uint64 grans_skipped, const SiftAggScanStats *fs)
{
	if (par == NULL || par->hdr == NULL || par->published)
		return;
	par->published = true;
	if (hs != NULL)
	{
		pg_atomic_fetch_add_u64(&par->hdr->chunks, (int64) hs->chunks);
		pg_atomic_fetch_add_u64(&par->hdr->bridge_tids, (int64) hs->bridge_tids);
	}
	pg_atomic_fetch_add_u64(&par->hdr->grans_seen, (int64) grans_seen);
	pg_atomic_fetch_add_u64(&par->hdr->grans_skipped, (int64) grans_skipped);
	if (fs != NULL)
	{
		pg_atomic_fetch_add_u64(&par->hdr->rows_agg, (int64) fs->rows);
		pg_atomic_fetch_add_u64(&par->hdr->heap_vet_rows, (int64) fs->heap_vet_rows);
	}
	if (IsParallelWorker())
		pg_atomic_fetch_add_u64(&par->hdr->workers_ran, 1);
}

void
sift_hybrid_agg_par_end(HybridAggPar *par)
{
	if (par == NULL)
		return;
	if (par->run != NULL)
	{
		sift_agg_par_run_end(par->run);
		par->run = NULL;
		sift_agg_par_engine_end(&par->eng);
	}
}

void
sift_hybrid_agg_par_shutdown(HybridAggPar *par)
{
	if (par == NULL)
		return;
	sift_hybrid_agg_par_end(par);
	if (par->hdr != NULL && !par->have_total)
	{
		par->total_chunks = pg_atomic_read_u64(&par->hdr->chunks);
		par->total_bridge_tids = pg_atomic_read_u64(&par->hdr->bridge_tids);
		par->total_grans_seen = pg_atomic_read_u64(&par->hdr->grans_seen);
		par->total_grans_skipped = pg_atomic_read_u64(&par->hdr->grans_skipped);
		par->total_rows_agg = pg_atomic_read_u64(&par->hdr->rows_agg);
		par->total_heap_vet_rows = pg_atomic_read_u64(&par->hdr->heap_vet_rows);
		par->total_workers = pg_atomic_read_u64(&par->hdr->workers_ran);
		if (par->agg_hdr != NULL)
		{
			par->ring_recs = pg_atomic_read_u64(&par->agg_hdr->ring.total_recs);
			par->ring_bytes = pg_atomic_read_u64(&par->agg_hdr->ring.total_bytes);
			par->radix_parts = par->agg_hdr->radix_nparts;
			par->escalated = pg_atomic_read_u32(&par->agg_hdr->escalated) != 0;
		}
		par->have_total = true;
		par->hdr = NULL;
		par->agg_hdr = NULL;
	}
	if (!IsParallelWorker())
		free_dir_dsa(par);
}

void
sift_hybrid_agg_par_rescan(HybridAggPar *par)
{
	if (par == NULL)
		return;
	sift_hybrid_agg_par_end(par);
	par->published = false;
	par->have_total = false;
}

bool
sift_hybrid_agg_par_explain(const HybridAggPar *par, ExplainState *es, uint64 *chunks, uint64 *bridge_tids, uint64 *grans_seen, uint64 *grans_skipped,
							uint64 *rows_agg, uint64 *heap_vet_rows)
{
	if (par == NULL || !par->have_total)
		return false;
	ExplainPropertyText("Parallel Strategy", par->escalated ? "radix" : sift_agg_par_strategy_name(par->spec->par_strategy), es);
	*chunks = par->total_chunks;
	*bridge_tids = par->total_bridge_tids;
	*grans_seen = par->total_grans_seen;
	*grans_skipped = par->total_grans_skipped;
	*rows_agg = par->total_rows_agg;
	*heap_vet_rows = par->total_heap_vet_rows;
	return true;
}
