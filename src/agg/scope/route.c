/*
 * agg/scope/route.c - the run of the scope route of a scan (agg/scope/route.h): the keys the statement binds the pairs to, evaluated when the node begins, as the router of the granules the
 * summary names for them; and its EXPLAIN lines.
 */
/* check-memory: allow-allocs the keys of one statement */
#include "postgres.h"
#include "core/int_key.h"

#include "access/genam.h"
#include "pgstat.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "executor/executor.h"
#include "lib/qunique.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/exec/int.h"
#include "agg/scalar.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "agg/star/star.h"
#include "col/scope/scope.h"
#include "core/store/ops.h"

/* The keys of d (one, or the elements of an array that are not NULL), ascending and distinct */
int
sift_agg_route_keys(Oid type, Datum value, int64 *stack, int capacity, int64 **out)
{
	Oid			elem = get_element_type(type);
	Oid			base = OidIsValid(elem) ? elem : type;
	int			n = 0;
	ArrayType  *array;
	ArrayIterator it;
	Datum		d;
	bool		isnull;
	int64	   *keys = stack;

	if (base != INT2OID && base != INT4OID && base != INT8OID)
		return -1;
	if (!OidIsValid(elem))
	{
		stack[0] = sift_int_key(type, value);
		*out = stack;
		return 1;
	}
	array = DatumGetArrayTypeP(value);
	it = array_create_iterator(array, 0, NULL);
	while (array_iterate(it, &d, &isnull))
	{
		if (isnull)
			continue;
		if (n == capacity)
		{
			capacity = ArrayGetNItems(ARR_NDIM(array), ARR_DIMS(array));
			keys = palloc_array(int64, capacity);
			memcpy(keys, stack, n * sizeof(int64));
		}
		keys[n++] = sift_int_key(elem, d);
	}
	array_free_iterator(it);
	if ((Pointer) array != DatumGetPointer(value))
		pfree(array);
	*out = keys;
	qsort(keys, n, sizeof(int64), sift_cmp_i64);
	return (int) qunique(keys, n, sizeof(int64), sift_cmp_i64);
}

const struct SiftScopeRouter *
sift_agg_scope_route_build(const SiftStoreOps *ops, Relation index, Oid summary_oid, int ord, ExprState *keys, ExprContext *econtext, Snapshot snap, MemoryContext cx)
{
	bool		isnull;
	const Datum d = ExecEvalExprSwitchContext(keys, econtext, &isnull);
	int			n;
	int64		stack[64], *k;

	if (isnull)
		return NULL;
	n = sift_agg_route_keys(exprType((Node *) keys->expr), d, stack, lengthof(stack), &k);
	if (n < 0)
		return NULL;
	Relation    summary = OidIsValid(summary_oid) ? try_index_open(summary_oid, AccessShareLock) : index;
	const struct SiftScopeRouter *router = summary != NULL ? ops->scope->build_router(index, summary, ord, snap, k, n, cx) : NULL;

	if (summary != NULL && summary != index)
	{
		if (router != NULL)
			pgstat_count_index_scan(summary);
		index_close(summary, NoLock);
	}
	return router;
}

void
sift_agg_scope_route_begin(SiftAggSpec *spec, PlanState *ps, int eflags)
{
	SiftAggScopeRoute *r = spec->route;
	const SiftStoreOps *ops;
	Relation	index;

	if (r == NULL || r->keys == NULL || (eflags & EXEC_FLAG_EXPLAIN_ONLY))
		return;
	ops = sift_store_ops_require(spec->relid, false);
	index = index_open(spec->relid, AccessShareLock);
	r->router = sift_agg_scope_route_build(ops, index, r->summary_oid, r->ord, ExecInitExpr(r->keys, ps), ps->ps_ExprContext, ps->state->es_snapshot, ps->state->es_query_cxt);
	if (r->router != NULL)
		ops->scope->router_counts(r->router, &r->kept, &r->total);
	index_close(index, NoLock);
}

void
sift_agg_scope_route_clear_star(SiftAggSpec *spec, SiftAggScanSrc *sources, int nsources)
{
	SiftAggScopeRoute *r = spec != NULL ? spec->route : NULL;

	if (r == NULL || r->keys != NULL)
		return;
	r->router = NULL;
	r->kept = 0;
	r->total = 0;
	for (int k = 0; k < nsources; k++)
		sources[k].router = sift_agg_scope_router(spec);
}

void
sift_agg_scope_route_bind_star(SiftAggSpec *spec, SiftAggScanSrc *sources, int nsources,
							   SiftAggStarRun *star, Snapshot snap, MemoryContext cx)
{
	SiftAggScopeRoute *r = spec != NULL ? spec->route : NULL;
	const SiftStarDim *dim;
	Relation	summary;

	if (r == NULL || r->keys != NULL)
		return;
	sift_agg_scope_route_clear_star(spec, sources, nsources);
	if (star == NULL || nsources != 1 || sources[0].index == NULL ||
		sources[0].ops == NULL || sources[0].ops->scope == NULL ||
		sources[0].ops->scope->build_member_router == NULL ||
		sources[0].ops->scope->router_counts == NULL)
		return;
	dim = sift_agg_star_dim_try(star, r->dim);
	if (dim == NULL || dim->shape.kcls[0] != SSC_INT || dim->shape.null_safe ||
		dim->shape.date_to_ts_mask || dim->shape.dim_date_to_ts_mask || dim->exact == NULL)
		return;
	summary = OidIsValid(r->summary_oid) ? try_index_open(r->summary_oid, AccessShareLock) : sources[0].index;
	if (summary == NULL)
		return;
	r->router = sources[0].ops->scope->build_member_router(sources[0].index, summary, r->ord, snap, dim->exact, (int) dim->nexact, cx);
	if (summary != sources[0].index)
	{
		if (r->router != NULL)
			pgstat_count_index_scan(summary);
		index_close(summary, NoLock);
	}
	if (r->router != NULL)
	{
		sources[0].ops->scope->router_counts(r->router, &r->kept, &r->total);
		sources[0].router = sift_agg_scope_router(spec);
	}
}

bool
sift_agg_scope_routers_equal(const SiftAggScanSrc *a, const SiftAggScanSrc *b)
{
	if (a->router == b->router)
		return true;
	if (a->router == NULL || b->router == NULL || a->ops == NULL || a->ops->scope == NULL ||
		a->ops->scope->router_equal == NULL)
		return false;
	return a->ops->scope->router_equal(a->router, b->router);
}

const struct SiftScopeRouter *
sift_agg_scope_router(const SiftAggSpec *spec)
{
	if (spec->marker != NULL && spec->marker->router != NULL)
		return spec->marker->router;
	return spec->route != NULL ? spec->route->router : NULL;
}

void
sift_agg_scope_route_explain(const SiftAggScopeRoute *r, Oid indexoid, ExplainState *es)
{
	Relation	index;

	if (r == NULL || (r->keys == NULL && (!es->analyze || r->router == NULL)))
		return;
	index = index_open(OidIsValid(r->summary_oid) ? r->summary_oid : indexoid, AccessShareLock);
	ExplainPropertyText("Scope Route", psprintf("%s (%s)", RelationGetRelationName(index), sift_scope_specs(index)->s[r->ord]->key_name), es);
	index_close(index, AccessShareLock);
	ExplainPropertyText("Scope Row Matching", r->once ? "Once per member" : "Once per matching key and member", es);
	if (es->analyze && r->router != NULL)
	{
		ExplainPropertyInteger("Scope Granules Kept", NULL, r->kept, es);
		ExplainPropertyInteger("Scope Granules Total", NULL, r->total, es);
	}
}
