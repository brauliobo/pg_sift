/*
 * agg/scope/route_plan.c - the scope route of a plan of Sift Aggregate (agg/scope/route.h): the first dimension of its join that is an inner or semi join of the pairs relation of a scope of the
 * scanned index on the declared member column, with the scope key bound by the statement (SiftScopeOps.route_key), and how the plan carries it.
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"

#include "agg/ext.h"
#include "agg/plan/int.h"
#include "agg/scope/route.h"
#include "col/scope/scope.h"

/* dimension d of the join keeps the fact rows whose one key, a column of the index, has a row of it */
static bool
routing_dim(const SiftAggXDim *xd)
{
	return (xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI) && xd->nkeys == 1 && xd->fsrc[0] == SAGG_SRC_ATTR && xd->kx[0] == 0 && xd->kres[0] == 0 &&
		!xd->first_row && !xd->probed;
}

/* a Param an execution sets once: the keys the node evaluates when it begins hold for every rescan */
static bool
rescan_param(Node *n, void *context)
{
	return n != NULL && ((IsA(n, Param) && ((Param *) n)->paramkind != PARAM_EXTERN) || expression_tree_walker(n, rescan_param, context));
}

void
sift_agg_scope_route_attach(AggPlan *p)
{
	const SiftAggExt *x = p->spec.ext;

	p->spec.route = NULL;
	if (!sift_agg_scope || x == NULL || p->index == NULL || p->spec.nparts != 0 || p->ops == NULL || p->ops->scope == NULL || p->ops->scope->route_key == NULL)
		return;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		int			ord;
		Expr	   *keys;

		if (routing_dim(xd) && xd->fatt[0] <= p->index->ncolumns &&
			p->ops->scope->route_key(p->root, p->rel, list_nth(p->dim_rels, d), p->index, p->index->indexkeys[xd->fatt[0] - 1], xd->kcol[0], &ord, &keys) &&
			!rescan_param((Node *) keys, NULL))
		{
			p->spec.route = palloc0(sizeof(SiftAggScopeRoute));
			*p->spec.route = (SiftAggScopeRoute) {.ord = ord,.keys = keys,.once = xd->mode == SAGG_J_SEMI_EQUI};
			return;
		}
	}
}

List *
sift_agg_scope_route_pack(const SiftAggScopeRoute *r)
{
	return r == NULL ? NIL : list_make3(makeInteger(r->ord), r->keys, makeBoolean(r->once));
}

SiftAggScopeRoute *
sift_agg_scope_route_unpack(const List *l)
{
	SiftAggScopeRoute *r;

	if (l == NIL)
		return NULL;
	r = palloc0(sizeof(SiftAggScopeRoute));
	*r = (SiftAggScopeRoute) {.ord = intVal(linitial(l)),.keys = lsecond(l),.once = boolVal(lthird(l))};
	return r;
}
