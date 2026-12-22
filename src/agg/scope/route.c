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
#include "agg/source_rel.h"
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

/* The keys keys gives under econtext, as sift_agg_route_keys; -1 when NULL or not integers */
static int
route_eval_keys(ExprState *keys, ExprContext *econtext, int64 *stack, int capacity, int64 **out)
{
	bool		isnull;
	const Datum d = ExecEvalExprSwitchContext(keys, econtext, &isnull);

	return isnull ? -1 : sift_agg_route_keys(exprType((Node *) keys->expr), d, stack, capacity, out);
}

static const struct SiftScopeRouter *
route_build_keys(const SiftStoreOps *ops, Relation index, Oid summary_oid, int ord, const int64 *k, int n, Snapshot snap, MemoryContext cx)
{
	Relation	summary = OidIsValid(summary_oid) ? try_index_open(summary_oid, AccessShareLock) : index;
	const struct SiftScopeRouter *router = summary != NULL ? ops->scope->build_router(index, summary, ord, snap, k, n, cx) : NULL;

	if (summary != NULL && summary != index)
	{
		if (router != NULL)
			pgstat_count_index_scan(summary);
		index_close(summary, NoLock);
	}
	return router;
}

const struct SiftScopeRouter *
sift_agg_scope_route_build(const SiftStoreOps *ops, Relation index, Oid summary_oid, int ord, ExprState *keys, ExprContext *econtext, Snapshot snap, MemoryContext cx)
{
	int64		stack[64], *k;
	const int	n = route_eval_keys(keys, econtext, stack, lengthof(stack), &k);

	return n < 0 ? NULL : route_build_keys(ops, index, summary_oid, ord, k, n, snap, cx);
}

/* The routers the scans of one query built, so that scans with the same route (the arms of a two-level aggregate) read the summary and the pair journals once */
typedef struct SharedRoute
{
	struct SharedRoute *next;
	MemoryContext cx;
	Oid			index;
	Oid			summary_oid;
	int			ord;
	bool		by_member;
	Snapshot	snap;
	int			nkeys;
	int64	   *keys;
	const struct SiftScopeRouter *router;
	MemoryContextCallback gone;
} SharedRoute;

static SharedRoute *shared_routes;

static void
shared_route_gone(void *arg)
{
	for (SharedRoute **pp = &shared_routes; *pp != NULL; pp = &(*pp)->next)
		if (*pp == arg)
		{
			*pp = (*pp)->next;
			return;
		}
}

static const struct SiftScopeRouter *
route_build_members(const SiftStoreOps *ops, Relation index, Oid summary_oid, int ord, const int64 *m, int n, Snapshot snap, MemoryContext cx)
{
	Relation	summary = OidIsValid(summary_oid) ? try_index_open(summary_oid, AccessShareLock) : index;
	const struct SiftScopeRouter *router = summary != NULL ? ops->scope->build_member_router(index, summary, ord, snap, m, n, cx) : NULL;

	if (summary != NULL && summary != index)
	{
		if (router != NULL)
			pgstat_count_index_scan(summary);
		index_close(summary, NoLock);
	}
	return router;
}

static const struct SiftScopeRouter *
shared_route_lookup(const SiftStoreOps *ops, Relation index, const SiftAggScopeRoute *r, bool by_member,
					const int64 *k, int n, Snapshot snap, MemoryContext cx)
{
	SharedRoute *e;

	for (e = shared_routes; e != NULL; e = e->next)
		if (e->cx == cx && e->index == RelationGetRelid(index) && e->summary_oid == r->summary_oid &&
			e->ord == r->ord && e->by_member == by_member && e->snap == snap && e->nkeys == n &&
			(n == 0 || memcmp(e->keys, k, (Size) n * sizeof(int64)) == 0))
			return e->router;
	e = MemoryContextAllocZero(cx, sizeof(SharedRoute));
	*e = (SharedRoute) {
		.cx = cx, .index = RelationGetRelid(index), .summary_oid = r->summary_oid, .ord = r->ord,
		.by_member = by_member, .snap = snap, .nkeys = n,
		.keys = MemoryContextAlloc(cx, Max(n, 1) * sizeof(int64)),
		.router = by_member
			? route_build_members(ops, index, r->summary_oid, r->ord, k, n, snap, cx)
			: route_build_keys(ops, index, r->summary_oid, r->ord, k, n, snap, cx),
		.gone = {.func = shared_route_gone, .arg = e},
		.next = shared_routes
	};
	if (n > 0)
		memcpy(e->keys, k, (Size) n * sizeof(int64));
	MemoryContextRegisterResetCallback(cx, &e->gone);
	shared_routes = e;
	return e->router;
}

static const struct SiftScopeRouter *
shared_route(const SiftStoreOps *ops, Relation index, const SiftAggScopeRoute *r, const int64 *k, int n, EState *estate)
{
	return shared_route_lookup(ops, index, r, false, k, n, estate->es_snapshot, estate->es_query_cxt);
}

void
sift_agg_scope_route_free(SiftAggScopeRoute *r)
{
	while (r != NULL)
	{
		SiftAggScopeRoute *next = r->next;

		pfree(r);
		r = next;
	}
}

bool
sift_agg_scope_route_same(const SiftAggScopeRoute *a, const SiftAggScopeRoute *b)
{
	while (a != NULL && b != NULL)
	{
		if (a->summary_oid != b->summary_oid || a->ord != b->ord || a->once != b->once ||
			(a->keys == NULL) != (b->keys == NULL) ||
			(a->keys != NULL && !equal(a->keys, b->keys)))
			return false;
		a = a->next;
		b = b->next;
	}
	return a == NULL && b == NULL;
}

void
sift_agg_scope_route_begin(SiftAggSpec *spec, PlanState *ps, int eflags)
{
	SiftAggScopeRoute *head = spec->route;
	const SiftStoreOps *ops;
	Relation	index;
	const struct SiftScopeRouter *combined = NULL;

	if (head == NULL || head->keys == NULL || (eflags & EXEC_FLAG_EXPLAIN_ONLY))
		return;
	ops = sift_store_ops_require(spec->relid, spec->is_table);
	index = sift_agg_source_open(spec->relid, spec->is_table, AccessShareLock, NULL);
	for (SiftAggScopeRoute *r = head; r != NULL; r = r->next)
	{
		int64		stack[64],
				   *k;
		int			n;
		const struct SiftScopeRouter *router;

		if (r->keys == NULL)
			continue;
		n = route_eval_keys(ExecInitExpr(r->keys, ps), ps->ps_ExprContext, stack, lengthof(stack), &k);
		if (n < 0)
			continue;
		router = shared_route(ops, index, r, k, n, ps->state);
		if (k != stack)
			pfree(k);
		if (router == NULL)
			continue;
		r->router = router;
		if (combined == NULL)
			combined = router;
		else if (ops->scope->router_intersect != NULL)
			combined = ops->scope->router_intersect(combined, router, ps->state->es_query_cxt);
	}
	head->router = combined;
	if (combined != NULL)
		ops->scope->router_counts(combined, &head->kept, &head->total);
	sift_agg_source_close(index, spec->is_table, NoLock);
}

void
sift_agg_scope_route_clear_star(SiftAggSpec *spec, SiftAggScanSrc *sources, int nsources)
{
	SiftAggScopeRoute *head = spec != NULL ? spec->route : NULL;

	if (head == NULL || head->keys != NULL)
		return;
	for (SiftAggScopeRoute *r = head; r != NULL; r = r->next)
	{
		r->router = NULL;
		r->active_summary_oid = InvalidOid;
		r->active_ord = 0;
		r->kept = 0;
		r->total = 0;
	}
	for (int k = 0; k < nsources; k++)
		sources[k].router = sift_agg_scope_router(spec);
}

void
sift_agg_scope_route_bind_star(SiftAggSpec *spec, SiftAggScanSrc *sources, int nsources,
							   SiftAggStarRun *star, Snapshot snap, MemoryContext cx)
{
	SiftAggScopeRoute *head = spec != NULL ? spec->route : NULL;
	const struct SiftScopeRouter *combined = NULL;
	const SiftAggScopeRoute *winner = NULL;

	if (head == NULL || head->keys != NULL)
		return;
	sift_agg_scope_route_clear_star(spec, sources, nsources);
	if (star == NULL || nsources != 1 || sources[0].index == NULL ||
		sources[0].ops == NULL || sources[0].ops->scope == NULL ||
		sources[0].ops->scope->build_member_router == NULL ||
		sources[0].ops->scope->router_counts == NULL)
		return;
	for (SiftAggScopeRoute *r = head; r != NULL; r = r->next)
	{
		const SiftStarDim *dim;
		const struct SiftScopeRouter *router;

		if (r->keys != NULL)
			continue;
		dim = sift_agg_star_dim_try(star, r->dim);
		if (dim == NULL || dim->shape.kcls[0] != SSC_INT || dim->shape.null_safe ||
			dim->shape.date_to_ts_mask || dim->shape.dim_date_to_ts_mask || dim->exact == NULL)
			continue;
		router = shared_route_lookup(sources[0].ops, sources[0].index, r, true,
									 dim->exact, (int) dim->nexact, snap, cx);
		if (router == NULL)
			continue;
		r->router = router;
		if (combined == NULL)
		{
			combined = router;
			winner = r;
		}
		else if (sources[0].ops->scope->router_intersect != NULL)
			combined = sources[0].ops->scope->router_intersect(combined, router, cx);
	}
	if (combined != NULL)
	{
		head->router = combined;
		if (winner != NULL && winner != head)
		{
			head->active_summary_oid = winner->summary_oid;
			head->active_ord = winner->ord;
		}
		sources[0].ops->scope->router_counts(combined, &head->kept, &head->total);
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
	Oid			soid;
	int			ord;

	if (r == NULL || (r->keys == NULL && (!es->analyze || r->router == NULL)))
		return;
	soid = OidIsValid(r->active_summary_oid) ? r->active_summary_oid : r->summary_oid;
	ord = OidIsValid(r->active_summary_oid) ? r->active_ord : r->ord;
	index = index_open(OidIsValid(soid) ? soid : indexoid, AccessShareLock);
	ExplainPropertyText("Scope Route", psprintf("%s (%s)", RelationGetRelationName(index), sift_scope_specs(index)->s[ord]->key_name), es);
	index_close(index, AccessShareLock);
	ExplainPropertyText("Scope Row Matching", r->once ? "Once per member" : "Once per matching key and member", es);
	if (es->analyze && r->router != NULL)
	{
		ExplainPropertyInteger("Scope Granules Kept", NULL, r->kept, es);
		ExplainPropertyInteger("Scope Granules Total", NULL, r->total, es);
	}
}
