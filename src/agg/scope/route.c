/*
 * agg/scope/route.c - the run of the scope route of a scan (agg/scope/route.h): the keys the statement binds the pairs to, evaluated when the node begins, as the router of the granules the
 * summary names for them; and its EXPLAIN lines.
 */
/* check-memory: allow-allocs the keys of one statement */
#include "postgres.h"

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

#include "agg/scalar.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "col/scope/scope.h"
#include "core/store/ops.h"

static int64
key_of(Oid typid, Datum d)
{
	return typid == INT2OID ? (int64) DatumGetInt16(d) : typid == INT4OID ? (int64) DatumGetInt32(d) : DatumGetInt64(d);
}

/* The keys of d (one, or the elements of an array that are not NULL), ascending and distinct */
static int64 *
keys_of(Oid typid, Datum d, int *n)
{
	const Oid	elem = get_element_type(typid);
	int64	   *keys;
	Datum	   *vals;
	bool	   *nulls;
	int			nvals,
				k = 0;
	int16		len;
	bool		byval;
	char		align;

	if (!OidIsValid(elem))
	{
		*n = 1;
		keys = palloc(sizeof(int64));
		keys[0] = key_of(typid, d);
		return keys;
	}
	get_typlenbyvalalign(elem, &len, &byval, &align);
	deconstruct_array(DatumGetArrayTypeP(d), elem, len, byval, align, &vals, &nulls, &nvals);
	keys = palloc(Max(nvals, 1) * sizeof(int64));
	for (int i = 0; i < nvals; i++)
		if (!nulls[i])
			keys[k++] = key_of(elem, vals[i]);
	qsort(keys, k, sizeof(int64), sift_cmp_i64);
	*n = (int) qunique(keys, k, sizeof(int64), sift_cmp_i64);
	return keys;
}

const struct SiftScopeRouter *
sift_agg_scope_route_build(const SiftStoreOps *ops, Relation index, Oid summary_oid, int ord, ExprState *keys, ExprContext *econtext, Snapshot snap, MemoryContext cx)
{
	bool		isnull;
	const Datum d = ExecEvalExprSwitchContext(keys, econtext, &isnull);
	int			n;
	const int64 *k;

	if (isnull)
		return NULL;
	k = keys_of(exprType((Node *) keys->expr), d, &n);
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

	if (r == NULL || (eflags & EXEC_FLAG_EXPLAIN_ONLY))
		return;
	ops = sift_store_ops_require(spec->relid, false);
	index = index_open(spec->relid, AccessShareLock);
	r->router = sift_agg_scope_route_build(ops, index, r->summary_oid, r->ord, ExecInitExpr(r->keys, ps), ps->ps_ExprContext, ps->state->es_snapshot, ps->state->es_query_cxt);
	if (r->router != NULL)
		ops->scope->router_counts(r->router, &r->kept, &r->total);
	index_close(index, NoLock);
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

	if (r == NULL)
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
