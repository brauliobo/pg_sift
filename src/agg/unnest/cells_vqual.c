/* Virtual-qual dictionary and calendar-month key checks for unnest cell plans. */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/datum.h"
#include "agg/safety.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "agg/win/datebin.h"

const Var *
sift_agg_cells_vqual_dict_var(const Node *clause)
{
	List	   *vars;
	const Var  *ref = NULL;

	if (clause == NULL || contain_volatile_functions((Node *) clause) ||
		contain_subplans((Node *) clause) || agg_node_may_raise((Node *) clause) ||
		exprType(clause) != BOOLOID)
		return NULL;
	vars = pull_var_clause((Node *) clause,
						   PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return NULL;
	foreach_ptr(Node, n, vars)
	{
		const Var  *v;

		if (!IsA(n, Var))
		{
			list_free(vars);
			return NULL;
		}
		v = (const Var *) n;
		if (v->varattno <= 0 || v->varlevelsup != 0 || sift_agg_class(v->vartype) != SAGG_C_TEXT)
		{
			list_free(vars);
			return NULL;
		}
		if (ref == NULL)
			ref = v;
		else if (v->varno != ref->varno || v->varattno != ref->varattno || v->vartype != ref->vartype)
		{
			list_free(vars);
			return NULL;
		}
	}
	list_free(vars);
	return ref;
}

bool
sift_agg_cells_month_key_ok(const SiftAggSpec *spec, int key_idx)
{
	const SiftAggCol *k = &spec->key[key_idx];
	const SiftAggBin *bin = sift_agg_key_bin(spec, key_idx);

	return k->derive == 0 && k->src == SAGG_SRC_ATTR && k->attno > 0 &&
		k->scale == 0 && k->jleaf == 0 && !k->jtype && !k->jsonb_cast &&
		!k->jmember && !k->jint &&
		(k->typid == DATEOID || k->typid == TIMESTAMPOID || k->typid == TIMESTAMPTZOID) &&
		bin != NULL && bin->status == SDB_OK && bin->origin == 0 &&
		sift_calendar_stride_ok(bin->stride_us);
}
