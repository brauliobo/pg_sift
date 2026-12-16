/*
 * col/f2/agg/unnest/morsel.c - the aggregate scan of a LATERAL unnest (col/f2/agg/unnest/run.h) in the participants of a parallel run (agg/par/par.h): the leader lists the units of the index, every
 * participant runs the statement as the serial run does over the units it claims, each read by a pull of that unit (col/f2/sink/ext.h), into the groups of its own state. The cubes of the
 * elements (col/f2/agg/map_preagg.h) answer the granules of the units they can, into the same groups.
 */
#include "col/f2/agg/unnest/int.h"
#include "core/bounds.h"

#include "col/f2/plan_stream.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/sink/sink.h"
#include "core/compat.h"
#include "col/f2/scope/route.h"
#include "core/store/ops.h"

typedef struct UnPar
{
	UnRun		u;
	Relation	heap;
	Relation	index;
	SiftAggMapPreagg *map;
	bool		map_tried;
	MemoryContext cx;
} UnPar;

static bool
morsel_try_granule(void *arg, const SiftF2GranOffer *o)
{
	UnPar	   *p = arg;

	if (!p->map_tried)
	{
		MemoryContext old = MemoryContextSwitchTo(p->cx);

		p->map_tried = true;
		p->map = sift_agg_map_preagg_begin(&p->u);
		MemoryContextSwitchTo(old);
	}
	return p->map != NULL && sift_agg_map_preagg_try_granule(p->map, o);
}

static struct SiftAggScan *
par_begin(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, SiftAggScanStats *stats,
		  struct SiftAggStarRun *star, struct SiftAggRows *rows, SiftAggBatchFn emit, void *emit_arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 unnest parallel scan");
	MemoryContext old = MemoryContextSwitchTo(cx);
	UnPar	   *p = sift_palloc0_aligned(UnPar, 1);

	SIFT_INVARIANT(index != NULL, "a parallel unnest reads a sift_col index");
	p->cx = cx;
	p->heap = heap;
	p->index = index;
	sift_f2_unnest_open(&p->u, spec, NULL, heap, index, keys, nkeys, snap, stats, star);
	p->u.star = NULL;
	p->u.ps.gran_sink = morsel_try_granule;
	p->u.ps.gran_arg = p;
	MemoryContextSwitchTo(old);
	return (struct SiftAggScan *) p;
}

/* every unit of the index the router of a scope route leaves: the predicates of the statement are the pull's, which rules out the granules of a unit it reads */
static IndexScanDesc
unnest_scan(UnPar *p, const struct SiftScopeRouter *router)
{
	IndexScanDesc is = sift_index_beginscan(p->heap, p->index, p->u.snap, 0);

	index_rescan(is, NULL, 0, NULL, 0);
	sift_f2_scan_set_scope_router(is, router);
	return is;
}

static void
par_plan_stream(struct SiftAggScan *scan, const struct SiftScopeRouter *router, Size bytes, SiftPlanEmit emit, void *arg)
{
	UnPar	   *p = (UnPar *) scan;

	sift_phase_visit(sift_resource_id(col_unnest_schedule, par_plan_stream_visits, count));
	if (p->u.where_empty)
		return;
	IndexScanDesc is = unnest_scan(p, router);

	sift_f2_par_plan_stream(is, bytes, emit, arg);
	index_endscan(is);
}

static void
par_morsel_stream(struct SiftAggScan *scan, bool (*lookup) (void *, uint64), void *arg)
{
	UnPar	   *p = (UnPar *) scan;
	MemoryContext old;

	sift_phase_visit(sift_resource_id(col_unnest_schedule, par_morsel_stream_visits, count));
	if (p->u.where_empty)
		return;
	old = MemoryContextSwitchTo(p->cx);
	p->u.pull = sift_f2_pull_begin_units(p->index, p->u.snap, &p->u.ps, sift_pdel_lookup(lookup, arg));
	MemoryContextSwitchTo(old);
}

static void
par_plan(struct SiftAggScan *scan, const struct SiftScopeRouter *router, SiftParPlan *out)
{
	UnPar	   *p = (UnPar *) scan;
	IndexScanDesc is;

	if (p->u.where_empty)
	{
		*out = (SiftParPlan) {.ref_bytes = sizeof(SiftParPartRef),.refs = palloc(sizeof(SiftParPartRef))};
		return;
	}
	is = unnest_scan(p, router);
	sift_f2_par_plan_build(is, out);
	index_endscan(is);
}

static void
par_morsel_begin(struct SiftAggScan *scan, const uint64 *staged_dead, uint32 nstaged)
{
	UnPar	   *p = (UnPar *) scan;
	MemoryContext old;

	if (p->u.where_empty)
		return;
	old = MemoryContextSwitchTo(p->cx);
	p->u.pull = sift_f2_pull_begin_units(p->index, p->u.snap, &p->u.ps, sift_f2_staged_index(staged_dead, nstaged));
	MemoryContextSwitchTo(old);
}

static void
par_morsel(struct SiftAggScan *scan, SiftAggGroup *into, const SiftParPartHdr *hdr, uint32 first, uint32 n)
{
	UnPar	   *p = (UnPar *) scan;
	SiftF2PullStats since;
	const SiftF2ExtBatch *b;

	if (p->u.where_empty)
		return;
	since = *sift_f2_pull_stats(p->u.pull);

	p->u.pipe->group = into;
	sift_f2_pull_unit(p->u.pull, (const SiftParPartRef *) hdr, first, n);
	while ((b = sift_f2_pull_next(p->u.pull)) != NULL)
		sift_f2_unnest_batch(&p->u, b);
	sift_f2_unnest_count_grans(&p->u, &since);
}

static void
par_end(struct SiftAggScan *scan)
{
	UnPar	   *p = (UnPar *) scan;

	if (p->u.pull != NULL)
		sift_f2_pull_end(p->u.pull);
	if (p->map != NULL)
		sift_agg_map_preagg_end(p->map);
	sift_f2_unnest_close(&p->u);
	MemoryContextDelete(p->cx);
}

const SiftStoreParOps sift_f2_unnest_par_ops = {
	.begin = par_begin,
	.plan_window = sift_f2_plan_window,
	.plan_stream = par_plan_stream,
	.morsel_begin_stream = par_morsel_stream,
	.plan = par_plan,
	.morsel_begin = par_morsel_begin,
	.morsel = par_morsel,
	.end = par_end
};
