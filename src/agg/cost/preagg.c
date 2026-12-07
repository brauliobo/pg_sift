#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/uuid.h"

#include "agg/cost/card.h"
#include "agg/ext.h"
#include "core/store/ops.h"

/* a qual of rel as the scan binds its cubes: over Vars of varno 1, a typed placeholder for a parameter (the cubes bind a test by its leaf, not by its value) */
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
	if (IsA(n, Param))
	{
		const Param *p = (const Param *) n;
		Datum		value = 0;
		int16		len;
		bool		byval;

		get_typlenbyval(p->paramtype, &len, &byval);
		if (p->paramtype == TEXTOID || p->paramtype == VARCHAROID || p->paramtype == BPCHAROID)
			value = PointerGetDatum(cstring_to_text(""));
		else if (p->paramtype == UUIDOID)
			value = PointerGetDatum(palloc0(sizeof(pg_uuid_t)));
		else if (p->paramtype == NUMERICOID)
			value = NumericGetDatum(int64_to_numeric(0));
		else if (!byval)
			return copyObject(n);
		return (Node *) makeConst(p->paramtype, p->paramtypmod, p->paramcollid, len, value, false, byval);
	}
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

	if (ops == NULL || ops->preagg == NULL || ops->preagg->answered == NULL)
		return 0;
	if (spec->ext != NULL)
	{
		if (!spec->ext->unnest || ops->jsonb == NULL || ops->jsonb->unnest_two_level == NULL)
			return 0;
	}
	else if (!bms_equal(root->all_baserels, rel->reloptkind == RELOPT_OTHER_MEMBER_REL ? rel->top_parent_relids : rel->relids))
		return 0;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		quals = lappend(quals, probe_qual((Node *) ri->clause, &relid));
	return ops->preagg->answered(ix->indexoid, false, spec, quals);
}
