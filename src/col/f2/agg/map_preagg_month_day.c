#include "postgres.h"

#include "access/relation.h"
#include "nodes/pathnodes.h"
#include "utils/rel.h"

#include "col/f2/agg/map_preagg_month_day.h"

bool
sift_agg_map_month_day_split_ok(const SiftPreaggMonthDaySplit *split)
{
	if (split == NULL)
		return false;
	if (split->nboundary > 0)
	{
		int64		interior_days = (int64) split->interior_hi - (int64) split->interior_lo + 1;
		int64		boundary_days = 0;

		for (int i = 0; i < split->nboundary; i++)
			boundary_days += (int64) split->boundary[i].hi - (int64) split->boundary[i].lo + 1;
		if (interior_days <= boundary_days)
			return false;
	}
	return true;
}

Oid
sift_agg_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel,
							Relation heap, Relation base,
							const SiftAggSpec *spec,
							List *indexes,
							double rows,
							List **veto_io,
							double *cover_share_out)
{
	Relation	base_idx = spec->is_table ? NULL : base;
	double		full_days = 0.0,
				window_days = 0.0,
				span_days = 0.0;
	Oid			month_oid = InvalidOid;
	Oid			day_oid = InvalidOid;
	List	   *kept = NIL;

	if (rows <= 0.0)
		return InvalidOid;
	if (!sift_agg_spec_range_days(root, rel, heap, base_idx, spec, &full_days, &window_days, &span_days) ||
		window_days <= 0.0 || full_days <= 0.0 || full_days >= window_days)
		return InvalidOid;
	if (full_days <= (window_days - full_days))
		return InvalidOid;

	foreach_node(IndexOptInfo, ix, indexes)
	{
		Relation	index;
		const SiftPreaggIndexSpec *def;

		if (OidIsValid(month_oid) && OidIsValid(day_oid))
			break;
		index = index_open(ix->indexoid, AccessShareLock);
		def = sift_agg_derived_preagg_catalog_def(heap, index, base);
		if (def != NULL && def->plan.ncubes > 0)
		{
			if (!OidIsValid(month_oid) && sift_preagg_plan_is_month_only(def))
				month_oid = ix->indexoid;
			else if (!OidIsValid(day_oid) && !sift_preagg_plan_is_month_only(def))
				day_oid = ix->indexoid;
		}
		index_close(index, AccessShareLock);
	}
	if (!OidIsValid(month_oid) || !OidIsValid(day_oid))
		return InvalidOid;

	if (veto_io != NULL && *veto_io != NIL)
	{
		const char *month_veto = sift_preagg_veto_reason(*veto_io, month_oid);
		const char *day_veto = sift_preagg_veto_reason(*veto_io, day_oid);

		if ((month_veto != NULL && strcmp(month_veto, "cube_cost_exceeds_raw") == 0) ||
			(day_veto != NULL && strcmp(day_veto, "cube_cost_exceeds_raw") == 0))
			return InvalidOid;
		foreach_node(List, entry, *veto_io)
		{
			const Oid	oid = (Oid) intVal(linitial(entry));

			if (oid == month_oid || oid == day_oid)
				continue;
			kept = lappend(kept, entry);
		}
		*veto_io = kept;
	}
	if (cover_share_out != NULL)
		*cover_share_out = full_days / window_days;
	return month_oid;
}
