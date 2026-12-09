#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"

#include "agg/plan/preagg_am.h"
#include "agg/plan/rewrite.h"
#include "agg/cost/derived_preagg.h"
#include "col/f2/preagg/am.h"
#include "core/catalog.h"


static double
choose_preagg(PlannerInfo *root, RelOptInfo *rel, Oid baserel, SiftAggSpec *spec, double groups)
{
	const Oid   am = sift_catalog()->preagg_am;
	double      rows = Max(rel->rows, 1.0);
	double      best = rows;
	Relation    heap;
	Relation    base;
	List       *clauses;
	bool        any = false;

	if (!sift_enable_scan || !OidIsValid(am) || sift_agg_limit_of(root->parse) != 0 || spec->ext != NULL || spec->nparts != 0 || spec->tid_range || spec->route != NULL ||
		!bms_equal(root->all_baserels, rel->relids))
		return best;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		if (ix->relam == am && (ix->indpred == NIL || ix->predOK))
		{
			any = true;
			break;
		}
	if (!any || extract_actual_clauses(rel->baserestrictinfo, true) != NIL)
		return best;
	clauses = extract_actual_clauses(rel->baserestrictinfo, false);
	heap = table_open(planner_rt_fetch(rel->relid, root)->relid, NoLock);
	base = spec->is_table ? heap : index_open(baserel, NoLock);
	foreach_node(IndexOptInfo, ix, rel->indexlist)
	{
		Relation    index;
		double      cost;
		SiftAggSpec probe = *spec;
		bool        implied;

		if (ix->relam != am || (ix->indpred != NIL && !ix->predOK) ||
			sift_derived_base_oid(heap, ix->indexoid) != baserel)
			continue;
		implied = ix->indpred != NIL && predicate_implied_by(clauses, ix->indpred, false);
		if (!implied && spec->vqual != NIL)
			continue;
		index = index_open(ix->indexoid, AccessShareLock);
		probe.derived_preagg = ix->indexoid;
		probe.derived_quals_implied = implied;
		cost = sift_agg_derived_preagg_cost(heap, index, base, &probe, groups, rows);
		if (cost < best)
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
	return best;
}

double
sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec,
					  double groups, double input_rows, Path *path)
{
	const double rows = choose_preagg(root, rel, base, spec, groups);

	if (!OidIsValid(spec->derived_preagg))
		return input_rows;
	path->total_cost = path->startup_cost + (path->total_cost - path->startup_cost) * (rows / Max(rel->rows, 1.0));
	return Min(input_rows, rows);
}
