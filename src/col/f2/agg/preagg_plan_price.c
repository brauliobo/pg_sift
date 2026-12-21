#include "postgres.h"

#include "optimizer/optimizer.h"

#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/derived_preagg.h"
#include "agg/cost/model.h"
#include "agg/plan/preagg_am.h"
#include "col/api/rel.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/f2.h"
#include "col/f2/slab_view.h"
#include "core/memtrack.h"

Cost
sift_agg_preagg_open_cost(const RelOptInfo *rel, Cost open_cost)
{
	return SIFT_OPEN_F2_PART_OPS * cpu_operator_cost + (open_cost > SIFT_CACHED_OPEN_OPS * cpu_operator_cost && rel->rows < 256.0 ? open_cost : 0.0);
}

double
sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec, const SiftAggAggPrice *scan,
					  double groups, double input_rows, Path *path, double *scale_out)
{
	const Cost	normal = path->total_cost;
	const double scan_rows = sift_agg_preagg_base_scan_rows(root, rel, base, spec, scan);
	const Cost	emit = Max(path->total_cost - path->startup_cost, 0.0);
	const double rows = sift_agg_preagg_choose(root, rel, base, spec, groups, scan_rows, normal, emit);
	const double scale = rows / scan_rows;

	if (scale_out != NULL)
		*scale_out = 1.0;
	if (!OidIsValid(spec->derived_preagg))
		return input_rows;
	{
		const Cost	open_cost = Min(sift_agg_open_cost(root, rel, spec, base, spec->is_table), path->startup_cost);
		const Cost	scan_work = Max(path->startup_cost - open_cost, 0.0);

		path->startup_cost = sift_agg_preagg_open_cost(rel, open_cost) + scan_work * scale;
		path->total_cost = path->startup_cost + emit;
	}
	if (scale_out != NULL)
		*scale_out = scale;
	return Min(Min(input_rows, rows), Max(input_rows * scale, groups));
}

void
sift_preagg_probe_first_granule(Relation heap, Relation base, Snapshot snap,
								void (*probe_fn) (void *, const SiftF2GranOffer *), void *arg)
{
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg probe");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(base, scratch);
	const SiftPartDesc *desc = NULL;
	uint32		part_id = SIFT_PART_ID_ANY;

	if (heap == base && plan != NULL)
		plan = sift_f2_slab_view(base, sift_f2_store_open(base), plan, scratch);
	if (plan != NULL)
	{
		const SiftAggProjHost host = {.heap = heap != base ? heap : NULL,.rel = base,.snap = snap};
		const SiftAggBaseParts parts = sift_agg_host_base(&host, &plan, false);

		for (int p = 0; p < parts.n; p++)
			if (parts.part[p].ngranules > 0)
			{
				if (desc == NULL || (desc->level == 0 && parts.part[p].level > 0))
				{
					desc = &parts.part[p];
					part_id = parts.part_id[p];
				}
				if (desc->level > 0)
					break;
			}
	}
	if (desc != NULL)
	{
		const SiftF2Store *store = heap == base ? sift_f2_store_open(base) : NULL;
		const SiftColSchema *schema = store != NULL ? store->schema : sift_col_rel(base)->schema;
		const SiftPart *part = sift_f2_view_part_open(base, store, desc, part_id);
		const SiftGranuleDesc *dir = sift_part_granule_dir(base, part);
		const SiftF2GranOffer offer = {.rel = base,.part = part,.desc = desc,.schema = schema,
			.g = 0,.gd = &dir[0],.dead = NULL,.snap = snap,.vis = SIFT_GVIS_SETTLED};

		MemoryContextSwitchTo(old);
		probe_fn(arg, &offer);
	}
	else
		MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}
