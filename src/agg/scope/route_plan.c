/*
 * agg/scope/route_plan.c - the scope route of a plan of Sift Aggregate (agg/scope/route.h): the first dimension of its join that is an inner or semi join of the pairs relation of a scope of the
 * scanned index on the declared member column, with the scope key bound by the statement (SiftScopeOps.route_key), and how the plan carries and prices it.
 */
/* check-memory: allow-allocs the constant keys of one statement */
#include "postgres.h"

#include "access/genam.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "lib/qunique.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "agg/cost/card.h"
#include "agg/ext.h"
#include "agg/plan/int.h"
#include "agg/scope/route.h"
#include "agg/vexpr.h"
#include "col/scope/scope.h"
#include "core/memtrack.h"

/* Matches ROUTE_MAX_SHARE_PCT in the scope router: above this share, routing does not activate and every granule is read. */
#define ROUTE_SHARE_MAX		0.60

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

static int64
int_key_of(Oid typid, Datum d)
{
	return typid == INT2OID ? (int64) DatumGetInt16(d) : typid == INT4OID ? (int64) DatumGetInt32(d) : DatumGetInt64(d);
}

static bool
is_int_oid(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID;
}

static int
cmp_i64(const void *a, const void *b)
{
	return pg_cmp_s64(*(const int64 *) a, *(const int64 *) b);
}

/* Constant integer key or 1-D integer array of keys, sorted and deduplicated; returns count, or -1 when not constant integer keys */
static int
const_int_keys(const Expr *expr, int64 *stk, int stk_cap, int64 **out)
{
	const Const *c;
	Oid			elem;
	Datum	   *vals;
	bool	   *nulls;
	int			nvals,
				k = 0;
	int16		len;
	bool		byval;
	char		align;
	int64	   *keys;

	while (expr != NULL && IsA(expr, RelabelType))
		expr = ((const RelabelType *) expr)->arg;
	if (expr == NULL || !IsA(expr, Const) || ((const Const *) expr)->constisnull)
		return -1;
	c = (const Const *) expr;
	elem = get_element_type(c->consttype);
	if (!OidIsValid(elem))
	{
		if (!is_int_oid(c->consttype))
			return -1;
		stk[0] = int_key_of(c->consttype, c->constvalue);
		*out = stk;
		return 1;
	}
	if (!is_int_oid(elem))
		return -1;
	get_typlenbyvalalign(elem, &len, &byval, &align);
	deconstruct_array(DatumGetArrayTypeP(c->constvalue), elem, len, byval, align, &vals, &nulls, &nvals);
	keys = nvals <= stk_cap ? stk : palloc(Max(nvals, 1) * sizeof(int64));
	for (int i = 0; i < nvals; i++)
		if (!nulls[i])
			keys[k++] = int_key_of(elem, vals[i]);
	pfree(vals);
	pfree(nulls);
	qsort(keys, k, sizeof(int64), cmp_i64);
	*out = keys;
	return (int) qunique(keys, k, sizeof(int64), cmp_i64);
}

/* Fallback granule share from card metadata when keys are not constant integers at plan time */
static double
card_route_share(Oid indexoid, int member_col, double join_share)
{
	const SiftCardStatsView *v = sift_agg_rel_card_view(indexoid, false);
	const int	leaf = member_col > 0 ? sift_agg_rel_card_leaf(indexoid, member_col - 1) : -1;
	const SiftColCardStats *cs = leaf >= 0 ? sift_card_col(v, (uint32) leaf) : NULL;
	double		est;

	if (v == NULL || cs == NULL || v->total_granules == 0 || join_share <= 0.0 || join_share >= 1.0)
		return 1.0;
	if (cs->zone_overlap_ratio >= ROUTE_SHARE_MAX)
		return 1.0;
	est = Min(join_share + Max(cs->zone_overlap_ratio, 1.0 / (double) v->total_granules), 1.0);
	return est > ROUTE_SHARE_MAX ? 1.0 : est;
}

double
sift_agg_scope_route_share(const SiftStoreOps *ops, Oid indexoid, int ord, const Expr *keys, int member_col, double join_share)
{
	int64		stk[64];
	int64	   *k = NULL;
	int			n = 0;

	if (ops == NULL || ops->scope == NULL || ops->scope->build_router == NULL || ops->scope->router_counts == NULL || !OidIsValid(indexoid))
		return 1.0;
	if (ActiveSnapshotSet() && (n = const_int_keys(keys, stk, lengthof(stk), &k)) >= 0)
	{
		double		share = 1.0;

		if (n > 0)
		{
			Relation	index = index_open(indexoid, AccessShareLock);
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope route share");
			const struct SiftScopeRouter *r = ops->scope->build_router(index, ord, GetActiveSnapshot(), k, n, cx);

			if (r != NULL)
			{
				int64		kept = 0,
							total = 0;

				ops->scope->router_counts(r, &kept, &total);
				share = total > 0 ? Min(Max((double) kept / (double) total, 0.0), 1.0) : 1.0;
			}
			MemoryContextDelete(cx);
			index_close(index, NoLock);
		}
		if (k != stk)
			pfree(k);
		return share;
	}
	return card_route_share(indexoid, member_col, join_share);
}

double
sift_agg_scope_plan_route_share(const AggPlan *p, double join_share)
{
	SiftAggScopeRoute *r = p->spec.route;

	if (r == NULL || p->is_table || p->index == NULL)
		return 1.0;
	if (r->share < 0.0)
		r->share = sift_agg_scope_route_share(p->ops, p->relid, r->ord, r->keys, r->member_col, join_share);
	return r->share;
}

void
sift_agg_scope_route_attach(AggPlan *p)
{
	const SiftAggExt *x = p->spec.ext;

	if (p->spec.route != NULL)
		return;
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
			*p->spec.route = (SiftAggScopeRoute) {.ord = ord,.keys = keys,.once = xd->mode == SAGG_J_SEMI_EQUI,.member_col = xd->fatt[0],.share = -1.0};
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
	*r = (SiftAggScopeRoute) {.ord = intVal(linitial(l)),.keys = lsecond(l),.once = boolVal(lthird(l)),.share = -1.0};
	return r;
}
