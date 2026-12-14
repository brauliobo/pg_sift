#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/agg/scan_int.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/plan_stream.h"
#include "col/f2/sink/sink.h"

static void
prepare_index_plan(SiftAggScan *s, const SiftScopeRouter *router)
{
	if (router != NULL)
		sift_agg_vis_set_sparse(&s->vis, router->mask.kept <= 256 || router->mask.kept * 8 <= router->mask.n);
	sift_f2_scan_set_scope_router(s->scan, router);
}

void
sift_agg_scan_plan_stream(SiftAggScan *s, const SiftScopeRouter *router, Size bytes, SiftPlanEmit emit, void *arg)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, agg_scan_plan_stream_visits, count));
	if (s->scan != NULL)
	{
		prepare_index_plan(s, router);
		sift_f2_par_plan_stream(s->scan, bytes, emit, arg);
	}
	else if (!s->unsatisfiable)
		sift_f2_store_par_stream(s->store_scan, bytes, emit, arg);
}

static void
index_morsels(SiftAggScan *s, const uint64 *dead, uint32 n, bool (*lookup) (void *, uint64), void *arg)
{
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	const SiftPendDelIndex *px = lookup ? sift_pdel_lookup(lookup, arg) : sift_f2_staged_index(dead, n);

	sift_f2_scan_morsel_begin(s->scan, sift_f2_agg_sink, s, s->leaves, s->nleaves, px);
	if (dead != NULL)
		sift_f2_scan_morsel_set_view(s->scan, dead);
	MemoryContextSwitchTo(old);
}

void
sift_agg_scan_morsel_stream(SiftAggScan *s, bool (*lookup) (void *, uint64), void *arg)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, agg_scan_morsel_stream_visits, count));
	if (s->scan != NULL)
		index_morsels(s, NULL, 0, lookup, arg);
	else
		sift_f2_store_morsel_stream(s->store_scan, lookup, arg);
}

void
sift_agg_scan_morsel_set_cdview(SiftAggScan *s, SiftParCdViewRead read_fn, void *arg)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, agg_morsel_set_cdview_visits, count));
	if (s->scan != NULL)
		sift_f2_scan_morsel_set_cdview(s->scan, read_fn, arg);
	else
		sift_f2_store_morsel_set_cdview(s->store_scan, read_fn, arg);
}

void
sift_agg_scan_plan(SiftAggScan *s, const SiftScopeRouter *router, SiftParPlan *out)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, agg_scan_plan_visits, count));
	if (s->scan != NULL)
	{
		prepare_index_plan(s, router);
		sift_f2_par_plan_build(s->scan, out);
	}
	else if (s->unsatisfiable)
		*out = (SiftParPlan) {.ref_bytes = sizeof(SiftParPartRef),.refs = palloc(sizeof(SiftParPartRef))};
	else
		sift_f2_store_par_plan(s->store_scan, out);
}

void
sift_agg_scan_morsel_begin(SiftAggScan *s, const uint64 *staged_dead, uint32 nstaged)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, agg_scan_morsel_begin_visits, count));
	if (s->scan != NULL)
		index_morsels(s, staged_dead, nstaged, NULL, NULL);
	else
		sift_f2_store_scan_morsel_begin(s->store_scan, staged_dead);
}
