#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/cost/card.h"
#include "core/store/ops.h"

/* a qual of rel as the scan binds its cubes: over Vars of varno 1, a parameter of a type passed by value standing for a value of it (the cubes bind a test by its leaf, not by its value) */
static Node *
probe_qual(Node *n, void *relid)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((Var *) n)->varno == *(Index *) relid && ((Var *) n)->varlevelsup == 0)
	{
		Var		   *v = copyObject((Var *) n);

		v->varno = v->varnosyn = 1;
		return (Node *) v;
	}
	if (IsA(n, Param) && get_typbyval(((Param *) n)->paramtype))
		return (Node *) makeConst(((Param *) n)->paramtype, ((Param *) n)->paramtypmod, ((Param *) n)->paramcollid, get_typlen(((Param *) n)->paramtype), (Datum) 0, false, true);
	return expression_tree_mutator(n, probe_qual, relid);
}

/*
 * the share of the rows of the index whose units the format answers from its pre-aggregates for the spec under the quals of rel, when rel is the one relation of the statement (a join keeps
 * rows its quals do not say); 0: none, or the format does not say
 */
double
sift_agg_preagg_answered(PlannerInfo *root, const RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(ix->indexoid, false);
	Index		relid = rel->relid;
	List	   *quals = NIL;

	if (ops == NULL || ops->preagg == NULL || ops->preagg->answered == NULL || spec->ext != NULL || !bms_equal(root->all_baserels, rel->relids))
		return 0;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		quals = lappend(quals, probe_qual((Node *) ri->clause, &relid));
	return ops->preagg->answered(ix->indexoid, false, spec, quals);
}
