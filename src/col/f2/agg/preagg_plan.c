#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/cost/card.h"
#include "agg/plan/preagg_am.h"
#include "agg/plan/rewrite.h"
#include "agg/refuse.h"
#include "agg/cost/derived_preagg.h"
#include "agg/source_rel.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/am.h"
#include "core/catalog.h"


static double
base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel, const SiftAggSpec *spec, double groups)
{
	const double rows = Max(rel->rows, 1.0);

	if (spec->is_table)
	{
		const double prune = sift_agg_table_prune(root, rel->relid, rel->baserestrictinfo, sift_agg_table_lead(baserel));
		const double gran = Min(rel->tuples, (double) sift_f2_granule_rows());

		return Max(rel->tuples * prune, Max(gran, rows));
	}
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		if (ix->indexoid == baserel)
			return Max(sift_agg_agg_price(root, rel, ix, spec, groups).rows_in_units, rows);
	return Max(rel->tuples, rows);
}

static double
choose_preagg(PlannerInfo *root, RelOptInfo *rel, Oid baserel, SiftAggSpec *spec, double groups, double rows)
{
	const Oid   am = sift_catalog()->preagg_am;
	SiftDerivedPreaggCost best = {.rows = rows};
	Relation    heap;
	Relation    base;
	List       *clauses;
	bool        any = false;

	if (!sift_enable_scan || !OidIsValid(am) || sift_agg_limit_of(root->parse) != 0 || spec->ext != NULL || spec->nparts != 0 || spec->tid_range || spec->route != NULL ||
		!bms_equal(root->all_baserels, rel->reloptkind == RELOPT_OTHER_MEMBER_REL ? rel->top_parent_relids : rel->relids))
		return rows;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		if (ix->relam == am && !ix->hypothetical)
		{
			any = true;
			break;
		}
	if (!any || extract_actual_clauses(rel->baserestrictinfo, true) != NIL)
		return rows;
	clauses = extract_actual_clauses(rel->baserestrictinfo, false);
	heap = table_open(planner_rt_fetch(rel->relid, root)->relid, NoLock);
	base = spec->is_table ? heap : index_open(baserel, NoLock);
	foreach_node(IndexOptInfo, ix, rel->indexlist)
	{
		Relation    index;
		SiftDerivedPreaggCost cost;
		SiftAggSpec probe = *spec;
		bool		implied;
		Oid			base_oid;

		if (ix->relam != am || ix->hypothetical)
			continue;
		base_oid = sift_derived_base_oid(heap, ix->indexoid);
		if (!OidIsValid(base_oid))
		{
			if (sift_agg_arms_noted())
				sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_DETACHED, get_rel_name(ix->indexoid));
			continue;
		}
		if (base_oid != baserel)
			continue;
		implied = ix->indpred != NIL && predicate_implied_by(clauses, ix->indpred, false);
		if (ix->indpred != NIL && !ix->predOK)
		{
			if (sift_agg_arms_noted())
				sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_PREDICATE, get_rel_name(ix->indexoid));
			continue;
		}
		index = index_open(ix->indexoid, AccessShareLock);
		probe.derived_preagg = ix->indexoid;
		probe.derived_quals_implied = implied;
		cost = sift_agg_derived_preagg_cost(heap, index, base, &probe, groups, rows);
		if (cost.rows < rows && (best.rows == rows || cost.rank < best.rank))
		{
			best = cost;
			spec->derived_preagg = ix->indexoid;
			spec->derived_quals_implied = implied;
		}
		index_close(index, AccessShareLock);
	}
	if (base != heap)
		index_close(base, NoLock);
	table_close(heap, NoLock);
	if (OidIsValid(spec->derived_preagg))
		root->glob->relationOids = list_append_unique_oid(root->glob->relationOids, spec->derived_preagg);
	return best.rows;
}

double
sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec,
					  double groups, double input_rows, Path *path)
{
	const Cost normal = path->total_cost;
	const double scan_rows = base_scan_rows(root, rel, base, spec, groups);
	const double rows = choose_preagg(root, rel, base, spec, groups, scan_rows);
	const double scale = rows / scan_rows;
	const Cost emit = Max(path->total_cost - path->startup_cost, 0.0);

	if (!OidIsValid(spec->derived_preagg))
		return input_rows;
	path->startup_cost *= scale;
	path->total_cost = path->startup_cost + emit;
	sift_agg_arm_priced("sift_preagg", path->total_cost, normal);
	return Min(input_rows, rows);
}
