#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/pathnode.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"

#include "agg/lateral_plan.h"
#include "core/compat.h"

void
sift_agg_lateral_register(PlannerInfo *root, RelOptInfo *dim, Plan *plan)
{
	RelOptInfo *slot;
	RangeTblEntry *rte;
	const Index original = dim->relid;
	Index		rti = original;

	if (original == 0 || dim->rtekind != RTE_SUBQUERY)
		return;
	slot = root->simple_rel_array[original];
	if (slot != NULL && slot->subroot == dim->subroot)
		return;
	rte = planner_rt_fetch(rti, root);
	if (slot != NULL)
	{
		SubqueryScan *scan = castNode(SubqueryScan, plan);
		RelOptInfo *registered = makeNode(RelOptInfo);

		rte = copyObject(rte);
		rte->subquery = NULL;
		rte->lateral = false;
		expand_planner_arrays(root, 1);
		root->parse->rtable = lappend(root->parse->rtable, rte);
		rti = list_length(root->parse->rtable);
		root->simple_rte_array[rti] = rte;
		scan->scan.scanrelid = rti;
		scan->scan.plan.targetlist = copyObject(scan->scan.plan.targetlist);
		scan->scan.plan.qual = copyObject(scan->scan.plan.qual);
		ChangeVarNodes((Node *) scan->scan.plan.targetlist, original, rti, 0);
		ChangeVarNodes((Node *) scan->scan.plan.qual, original, rti, 0);
		*registered = *dim;
		registered->relid = rti;
		registered->relids = bms_make_singleton(rti);
		dim = registered;
	}
	root->simple_rel_array[rti] = dim;
	foreach_node(TargetEntry, te, dim->subroot->processed_tlist)
		if (!te->resjunk && te->resno > list_length(rte->eref->colnames))
			rte->eref->colnames = lappend(rte->eref->colnames, makeString(te->resname));
}
