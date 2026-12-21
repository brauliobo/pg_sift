/* Fact-source compilation for Sift Aggregate planning. */
#include "postgres.h"

#include "optimizer/paths.h"
#include "parser/parsetree.h"

#include "agg/plan/int.h"
#include "agg/plan/part.h"
#include "agg/source_rel.h"

bool
sift_agg_compile_fact_source(AggPlan *p, GroupPathExtraData *extra, Relation rel)
{
	List	   *groups = sift_agg_group_exprs_of(p->root);

	if (p->index != NULL)
		sift_agg_plan_index(p, rel);
	else if (!sift_agg_plan_table(p, p->relid))
		return false;
	if (sift_agg_compile_on(p, extra, groups))
		return true;
	if (p->why != AGG_REFUSE_WHERE)
		return false;
	p->batch_ok = true;
	return sift_agg_compile_on(p, extra, groups);
}

bool
sift_agg_compile_fact(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, IndexOptInfo *ix, GroupPathExtraData *extra, SiftAggSpec *spec, List **scan_tlist)
{
	const Oid	relid = ix != NULL ? ix->indexoid : planner_rt_fetch(fact->relid, root)->relid;
	AggPlan		p = {.root = root,.rel = fact,.out = out,.relid = relid,.index = ix};
	Relation	rel = sift_agg_source_open(relid, ix == NULL, AccessShareLock, NULL);
	const bool	ok = sift_agg_compile_fact_source(&p, extra, rel);

	sift_agg_source_close(rel, ix == NULL, NoLock);
	*spec = p.spec;
	*scan_tlist = p.scan_tlist;
	return ok;
}
