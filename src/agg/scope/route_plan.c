/*
 * agg/scope/route_plan.c - the scope route of a plan of Sift Aggregate (agg/scope/route.h): the first dimension of its join that is an inner or semi join of the pairs relation of a scope of the
 * scanned index on the declared member column, with the scope key bound by the statement (SiftScopeOps.route_key), and how the plan carries and prices it.
 */
/* check-memory: allow-allocs the constant keys of one statement */
#include "postgres.h"

#include <math.h>

#include "access/genam.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "common/int.h"
#include "lib/qunique.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "agg/cost/card.h"
#include "agg/ext.h"
#include "agg/scalar.h"
#include "agg/plan_id.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/index_advice.h"
#include "agg/refuse.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/source_rel.h"
#include "agg/vexpr.h"
#include "col/api/rel.h"
#include "core/limits.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "optimizer/pathnode.h"

/* Matches ROUTE_MAX_SHARE_PCT in the scope router: above this share, routing does not activate and every granule is read. */
#define ROUTE_SHARE_MAX		0.60

/* EXPLAIN (SIFT): why the last share sift_agg_scope_route_share_summary priced keeps every granule (NULL: it cuts them) */
static const char *route_why;
/* true when the last share sift_agg_scope_route_share_summary priced fell back to join_share (or non-const keys) */
static bool route_used_join_share;

/* dimension xd of the join keeps only the fact rows whose key k, a column of the index, has a row of it */
static bool
routing_key(const SiftAggXDim *xd, int k)
{
	return (xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI) && xd->fsrc[k] == SAGG_SRC_ATTR && xd->kx[k] == 0 && xd->kres[k] == 0 && !xd->first_row && !xd->probed;
}

/* a Param an execution sets once: the keys the node evaluates when it begins hold for every rescan */
static bool
rescan_param(Node *n, void *context)
{
	return n != NULL && ((IsA(n, Param) && ((Param *) n)->paramkind != PARAM_EXTERN) || expression_tree_walker(n, rescan_param, context));
}

/* keys a rescan changes route no scan: EXPLAIN (SIFT) names why the route was not taken */
static bool
rescan_keys(AggPlan *p, Expr *keys)
{
	p->route_why = rescan_param((Node *) keys, NULL) ? "rescan_param" : NULL;
	return p->route_why != NULL;
}

static bool
route_refused(bool refused, const char *why)
{
	if (refused)
		route_why = why;
	return refused;
}

static int
const_int_keys(const Expr *expr, int64 *stack, int capacity, int64 **out)
{
	const Const *c;

	while (expr != NULL && IsA(expr, RelabelType))
		expr = ((const RelabelType *) expr)->arg;
	if (expr == NULL || !IsA(expr, Const) || ((const Const *) expr)->constisnull)
		return -1;
	c = (const Const *) expr;
	return sift_agg_route_keys(c->consttype, c->constvalue, stack, capacity, out);
}

/*
 * The share of the granules the router keeps for keys whose rows are row_share of the facts, from the statistics of the index without opening the summary: the share of the rows where the rows of
 * a member gather in few granules, the granules rows spread at random reach (Yao) where they spread, and at least one granule. The zones of the member say how far they spread: from each zone
 * spanning its own granule's share of the range (sorted by the member) to every zone spanning all of it. The router reads every granule above ROUTE_SHARE_MAX.
 */
static double
card_route_share(const SiftCardStatsView *v, Oid indexoid, int member_col, double row_share)
{
	const int	leaf = member_col > 0 ? sift_agg_rel_card_leaf(indexoid, member_col - 1) : -1;
	const SiftColCardStats *cs = leaf >= 0 ? sift_card_col(v, (uint32) leaf) : NULL;
	double		granules,
				spread,
				est;

	if (route_refused(v == NULL || cs == NULL || v->total_granules == 0, "no_card_stats") || route_refused(row_share < 0.0 || row_share >= 1.0, "est_share >= 1"))
		return 1.0;
	granules = (double) v->total_granules;
	spread = granules > 1.0 ? Min(Max((cs->zone_overlap_ratio - 1.0 / granules) / (1.0 - 1.0 / granules), 0.0), 1.0) : 0.0;
	est = (1.0 - spread) * row_share - spread * expm1(Max((double) v->total_live_rows, 1.0) / granules * log1p(-row_share));
	est = Min(est + 1.0 / granules, 1.0);
	return route_refused(est > ROUTE_SHARE_MAX, "est_share > 0.60") ? 1.0 : est;
}

typedef struct RouteMemoKey
{
	Oid			indexoid;
	Oid			summary_oid;
	int			ord;
	int			member_col;
	int			nkeys;
	uint64		keys_hash;
	const int64 *keys;
} RouteMemoKey;

typedef struct RouteShareMemo
{
	RouteMemoKey key;
	uint64		inval;
	CommandId	cid;
	int			join_share_bp;
	bool		used_join_share;
	double		share;
	const char *why;
} RouteShareMemo;

static uint64
route_keys_hash(const int64 *keys, int nkeys)
{
	return nkeys > 0 ? hash_bytes_extended((const unsigned char *) keys, (int) ((size_t) nkeys * sizeof(int64)), 0) : 0;
}

static uint32
route_memo_hash(const void *key, Size size)
{
	const RouteMemoKey *k = (const RouteMemoKey *) key;
	uint64		h = hash_combine64(murmurhash64((uint64) k->indexoid),
								   murmurhash64((uint64) k->summary_oid));

	h = hash_combine64(h, murmurhash64(((uint64) (uint32) k->ord << 32) | (uint32) k->member_col));
	h = hash_combine64(h, murmurhash64((uint64) k->nkeys));
	h = hash_combine64(h, k->keys_hash);
	return (uint32) (h ^ (h >> 32));
}

static int
route_memo_cmp(const void *a, const void *b, Size size)
{
	const RouteMemoKey *l = (const RouteMemoKey *) a;
	const RouteMemoKey *r = (const RouteMemoKey *) b;

	if (l->indexoid != r->indexoid || l->summary_oid != r->summary_oid ||
		l->ord != r->ord || l->member_col != r->member_col ||
		l->nkeys != r->nkeys || l->keys_hash != r->keys_hash)
		return 1;
	return l->nkeys > 0 && memcmp(l->keys, r->keys, (size_t) l->nkeys * sizeof(int64)) != 0;
}

static void *
route_memo_enter(HTAB **entries, MemoryContext *memo_cx, uint64 *epoch, MemoryContext cx, uint64 cache_epoch,
				 const char *name, Size entrysize, const RouteMemoKey *key, bool *found)
{
	const long	max_entries = sift_limit(route_memo_entries, SIFT_ROUTE_MEMO_MAX);
	RouteMemoKey *hdr;

	if (*epoch != cache_epoch || *entries == NULL || *memo_cx == NULL || hash_get_num_entries(*entries) >= max_entries)
	{
		HASHCTL		ctl = {
			.keysize = sizeof(RouteMemoKey),
			.entrysize = entrysize,
			.hash = route_memo_hash,
			.match = route_memo_cmp
		};

		if (*epoch == cache_epoch && *memo_cx != NULL)
			MemoryContextReset(*memo_cx);
		else
			*memo_cx = AllocSetContextCreate(cx, "sift route memo", ALLOCSET_SMALL_SIZES);
		ctl.hcxt = *memo_cx;
		*entries = hash_create(name, 16, &ctl, HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
		*epoch = cache_epoch;
	}
	hdr = hash_search(*entries, key, HASH_ENTER, found);
	if (!*found)
	{
		if (key->nkeys > 0)
		{
			int64	   *copy = MemoryContextAlloc(*memo_cx, (size_t) key->nkeys * sizeof(int64));

			memcpy(copy, key->keys, (size_t) key->nkeys * sizeof(int64));
			hdr->keys = copy;
		}
		else
			hdr->keys = NULL;
	}
	return hdr;
}

static RouteShareMemo *
route_share_memo_entry(const RouteMemoKey *key, int jsbp, bool *hit)
{
	static HTAB *entries;
	static MemoryContext memo_cx;
	static uint64 epoch;
	uint64		plan;
	uint64		cache_epoch;
	MemoryContext cx;
	const uint64 inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	RouteShareMemo *e;
	bool		found = false;

	*hit = false;
	if (sift_col_plan_memo(&plan) == NULL)
		return NULL;
	cx = sift_col_plan_cache_memo(&cache_epoch);
	e = route_memo_enter(&entries, &memo_cx, &epoch, cx, cache_epoch,
						 "sift route share", sizeof(RouteShareMemo), key, &found);
	if (found && e->inval == inval && e->cid == cid &&
		(!e->used_join_share || e->join_share_bp == jsbp))
	{
		*hit = true;
		return e;
	}
	e->inval = inval;
	e->cid = cid;
	e->join_share_bp = jsbp;
	e->used_join_share = false;
	return e;
}

typedef struct RouteExactMemo
{
	RouteMemoKey key;
	uint64		inval;
	CommandId	cid;
	double		exact;
} RouteExactMemo;

static double
route_exact_share_memo(const SiftStoreOps *ops, Oid relid, bool is_table, Oid summary_oid, int ord, const int64 *k, int n)
{
	static HTAB *entries;
	static MemoryContext memo_cx;
	static uint64 epoch;
	uint64		plan;
	const uint64 inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	const Snapshot snap = GetActiveSnapshot();
	RouteExactMemo *e = NULL;
	double		exact = 1.0;

	if (sift_col_plan_memo(&plan) != NULL && n >= 0)
	{
		uint64		cache_epoch;
		MemoryContext cx = sift_col_plan_cache_memo(&cache_epoch);
		RouteMemoKey key = {
			.indexoid = relid,
			.summary_oid = summary_oid,
			.ord = ord,
			.member_col = 0,
			.nkeys = n,
			.keys_hash = route_keys_hash(k, n),
			.keys = n > 0 ? k : NULL
		};
		bool		found = false;

		e = route_memo_enter(&entries, &memo_cx, &epoch, cx, cache_epoch,
							 "sift route exact share", sizeof(RouteExactMemo), &key, &found);
		if (found && e->inval == inval && e->cid == cid)
			return e->exact;
		e->inval = inval;
		e->cid = cid;
	}
	{
		Relation	rel = sift_agg_source_open(relid, is_table, AccessShareLock, NULL);
		Relation	summary = index_open(summary_oid, AccessShareLock);
		MemoryContext rcx = sift_mem_allocset_create(CurrentMemoryContext, "sift route share");
		const struct SiftScopeRouter *r = ops->scope->build_router(rel, summary, ord, snap, k, n, rcx);

		if (r != NULL)
		{
			int64		kept = 0,
						total = 0;

			ops->scope->router_counts(r, &kept, &total);
			if (total > 0 && kept < total)
				exact = (double) kept / (double) total;
		}
		MemoryContextDelete(rcx);
		index_close(summary, AccessShareLock);
		sift_agg_source_close(rel, is_table, AccessShareLock);
	}
	if (e != NULL)
		e->exact = exact;
	return exact;
}

double
sift_agg_scope_route_share_summary(const SiftStoreOps *ops, Oid relid, bool is_table, Oid summary_oid, int ord, const Expr *keys, int member_col, double join_share)
{
	const SiftCardStatsView *v;
	int64		stk[64];
	int64	   *k = NULL;
	int			n;
	RouteShareMemo *memo = NULL;
	bool		hit = false;
	const int	jsbp = join_share > 0.0 ? (int) (Min(join_share, 1.0) * 10000.0 + 0.5) : -1;

	route_why = NULL;
	route_used_join_share = false;
	if (route_refused(ops == NULL || ops->scope == NULL || ops->scope->build_router == NULL || ops->scope->router_counts == NULL || !OidIsValid(relid), "no_router"))
		return 1.0;
	n = const_int_keys(keys, stk, lengthof(stk), &k);
	if (n >= 0)
	{
		RouteMemoKey mkey = {
			.indexoid = relid,
			.summary_oid = summary_oid,
			.ord = ord,
			.member_col = member_col,
			.nkeys = n,
			.keys_hash = route_keys_hash(k, n),
			.keys = n > 0 ? k : NULL
		};

		memo = route_share_memo_entry(&mkey, jsbp, &hit);
		if (hit)
		{
			if (k != stk)
				pfree(k);
			route_why = memo->why;
			route_used_join_share = memo->used_join_share;
			return memo->share;
		}
	}
	v = sift_agg_rel_card_view(relid, is_table);
	if (n >= 0)
	{
		double		share = 1.0;
		double		key_share = -1.0;
		uint64		summary_rows = 0;
		bool		used_join_share = false;

		if (n > 0 && ord == 0 && v != NULL && v->n_scope > 0 && v->total_live_rows > 0)
		{
			bool		exact = false;
			double		rows = sift_card_scope_rows(v, (const uint64 *) k, (uint32) n, &exact);

			key_share = Min(Max(rows / (double) v->total_live_rows, 0.0), 1.0);
			share = card_route_share(v, relid, member_col, key_share);
		}
		else if (n > 0 && OidIsValid(summary_oid) && v != NULL && v->total_live_rows > 0 &&
				 ops->scope->key_rows != NULL && ops->scope->key_rows(relid, summary_oid, ord, k, n, &summary_rows))
		{
			key_share = Min(Max((double) summary_rows / (double) v->total_live_rows, 0.0), 1.0);
			share = card_route_share(v, relid, member_col, key_share);
		}
		else if (n > 0 && join_share > 0.0)
		{
			used_join_share = true;
			share = card_route_share(v, relid, member_col, join_share);
		}
		else
		{
			used_join_share = true;
			route_refused(true, n == 0 ? "no_keys" : ord != 0 ? "ord != 0" : "no_card_stats");
		}
		if (share >= 1.0 && key_share <= ROUTE_SHARE_MAX && n > 0 && OidIsValid(summary_oid) && ActiveSnapshotSet())
		{
			double		exact = 1.0;

			if (ops->scope->route_share_est == NULL ||
				!ops->scope->route_share_est(summary_oid, ord, k, n, &exact))
				exact = route_exact_share_memo(ops, relid, is_table, summary_oid, ord, k, n);
			if (exact <= ROUTE_SHARE_MAX)
			{
				share = exact;
				route_why = NULL;
			}
		}
		if (k != stk)
			pfree(k);
		route_used_join_share = used_join_share;
		if (memo != NULL)
		{
			memo->used_join_share = used_join_share;
			memo->join_share_bp = jsbp;
			memo->share = share;
			memo->why = route_why;
		}
		return share;
	}
	route_used_join_share = true;
	return join_share > 0.0 ? card_route_share(v, relid, member_col, join_share) : 1.0;
}

double
sift_agg_scope_plan_route_share(const AggPlan *p, double join_share)
{
	SiftAggScopeRoute *r = p->spec.route;

	if (r == NULL)
		return 1.0;
	if (r->share < 0.0)
	{
		double		share = sift_agg_scope_route_share_summary(p->ops, p->relid, p->is_table, r->summary_oid, r->ord, r->keys, r->member_col, join_share);
		const char *why = route_why;

		for (SiftAggScopeRoute *n = r->next; n != NULL; n = n->next)
		{
			const double ns = n->share >= 0.0 ? n->share :
				sift_agg_scope_route_share_summary(p->ops, p->relid, p->is_table, n->summary_oid, n->ord, n->keys, n->member_col, -1.0);

			if (ns < 1.0)
			{
				share = share < 1.0 ? share * ns : ns;
				why = NULL;
			}
		}
		r->share = share;
		r->why = why;
	}
	return r->share;
}

/* the column of base relation r that every row of the join holds equal to column att of the fact, as the scope compares its members (an equivalence no outer join nulls); 0 for none */
static AttrNumber
equal_att(PlannerInfo *root, Index fact, AttrNumber att, int r)
{
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		const Var  *found = NULL;
		bool		has_fact = false;

		if (ec->ec_has_const || ec->ec_has_volatile)
			continue;
		foreach_node(EquivalenceMember, em, sift_ec_parent_members(ec))
		{
			const Var  *v = sift_agg_plain_var((const Node *) em->em_expr);

			if (v == NULL || !bms_is_empty(v->varnullingrels))
				continue;
			has_fact |= v->varno == fact && v->varattno == att;
			found = (int) v->varno == r ? v : found;
		}
		if (has_fact && found != NULL && sift_agg_scope_member_equality(ec, found->vartype))
			return found->varattno;
	}
	return InvalidAttrNumber;
}

static AttrNumber
route_fact_attno(const AggPlan *p, AttrNumber fatt)
{
	return p->is_table ? fatt : p->index->indexkeys[fatt - 1];
}

#define SIFT_AGG_SCOPE_ROUTES_MAX	8

typedef struct RouteCand
{
	SiftAggScopeRoute route;
	bool		needs_join_share;
} RouteCand;

static bool
route_better(const RouteCand *a, const RouteCand *b)
{
	return a->route.share < b->route.share ||
		(a->route.share == b->route.share && a->route.once && !b->route.once);
}

static void
consider_route(AggPlan *p, SiftAggXDim *xd, int d, int k, RelOptInfo *dim,
			   RelOptInfo *rel, AttrNumber fatt, AttrNumber att,
			   RouteCand *cands, int *ncands)
{
	int			ord;
	Expr	   *keys;
	Oid			summary = InvalidOid;

	if (p->ops->scope->route_key(p->root, p->rel, rel, p->index, fatt, att, &ord, &keys, &summary) &&
		!rescan_keys(p, keys))
	{
		const bool	once = xd->mode == SAGG_J_SEMI_EQUI;
		const bool	joined = dim->reloptkind != RELOPT_BASEREL || planner_rt_fetch(dim->relid, p->root)->rtekind != RTE_RELATION;
		const double share = sift_agg_scope_route_share_summary(p->ops, p->relid, p->is_table, summary, ord, keys, xd->fatt[k], -1.0);
		RouteCand	cand = {
			.route = {.summary_oid = summary, .ord = ord, .keys = keys, .dim = d, .joined = joined, .once = once, .member_col = xd->fatt[k], .share = share, .why = route_why},
			.needs_join_share = route_used_join_share
		};

		if (xd->nkeys == 1 && xd->npay == 0 && p->spec.ext->on[d] == NIL && !OidIsValid(xd->scope_summary_oid))
		{
			xd->scope_summary_oid = summary;
			xd->scope_ord = ord;
			xd->scope_keys = keys;
		}
		for (int i = 0; i < *ncands; i++)
			if (cands[i].route.summary_oid == summary && cands[i].route.ord == ord && equal(cands[i].route.keys, keys))
			{
				if (route_better(&cand, &cands[i]))
					cands[i] = cand;
				return;
			}
		if (*ncands < SIFT_AGG_SCOPE_ROUTES_MAX)
			cands[(*ncands)++] = cand;
		else
		{
			int			worst = 0;

			for (int i = 1; i < *ncands; i++)
				if (route_better(&cands[worst], &cands[i]))
					worst = i;
			if (route_better(&cand, &cands[worst]))
				cands[worst] = cand;
		}
	}
}

/* try every pairs relation of a scope key k of dimension dim of the join: the dimension itself, or each member relation of the join that holds the key of the fact */
static void
route_by(AggPlan *p, RelOptInfo *dim, SiftAggXDim *xd, int d, int k,
		 RouteCand *cands, int *ncands)
{
	const AttrNumber fatt = route_fact_attno(p, xd->fatt[k]);
	int			r = -1;

	if (dim->reloptkind == RELOPT_BASEREL)
	{
		consider_route(p, xd, d, k, dim, dim, fatt, xd->kcol[k], cands, ncands);
		return;
	}
	while ((r = bms_next_member(dim->relids, r)) >= 0)
	{
		RelOptInfo *rel = p->root->simple_rel_array[r];
		const AttrNumber att = rel != NULL ? equal_att(p->root, p->rel->relid, fatt, r) : InvalidAttrNumber;

		if (att != InvalidAttrNumber)
			consider_route(p, xd, d, k, dim, rel, fatt, att, cands, ncands);
	}
}

void
sift_agg_scope_route_attach(AggPlan *p)
{
	SiftAggExt *x = p->spec.ext;
	RelOptInfo *candidate = NULL;
	AttrNumber fact = InvalidAttrNumber;
	AttrNumber member = InvalidAttrNumber;
	RouteCand	cands[SIFT_AGG_SCOPE_ROUTES_MAX];
	int			ncands = 0;

	if (!sift_agg_scope || p->spec.route != NULL || x == NULL || x->quals_first || (!p->is_table && p->index == NULL) || p->spec.nparts != 0 || p->ops == NULL || p->ops->scope == NULL || p->ops->scope->route_key == NULL)
		return;
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
		{
			SiftAggXDim *xd = &x->dim[d];

			if (!routing_key(xd, k) || (p->index != NULL && xd->fatt[k] > p->index->ncolumns))
				continue;
			RelOptInfo *dim = list_nth(p->dim_rels, d);

			route_by(p, dim, xd, d, k, cands, &ncands);
			if (ncands == 0 && candidate == NULL && dim->reloptkind == RELOPT_BASEREL && xd->nkeys == 1)
			{
				candidate = dim;
				fact = route_fact_attno(p, xd->fatt[k]);
				member = xd->kcol[k];
			}
		}
	if (ncands > 0)
	{
		SiftAggScopeRoute **tail = &p->spec.route;

		for (int i = 1; i < ncands; i++)
		{
			RouteCand	cur = cands[i];
			int			j = i - 1;

			while (j >= 0 && route_better(&cur, &cands[j]))
			{
				cands[j + 1] = cands[j];
				j--;
			}
			cands[j + 1] = cur;
		}
		p->route_why = NULL;
		{
			double		share = cands[0].route.share;
			const char *why = cands[0].route.why;

			for (int i = 0; i < ncands; i++)
			{
				SiftAggScopeRoute *node = palloc0(sizeof(SiftAggScopeRoute));

				cands[i].route.next = NULL;
				*node = cands[i].route;
				*tail = node;
				tail = &node->next;
				if (i > 0 && cands[i].route.share < 1.0)
				{
					share = share < 1.0 ? share * cands[i].route.share : cands[i].route.share;
					why = NULL;
				}
			}
			if (cands[0].needs_join_share)
			{
				p->spec.route->share = -1.0;
				p->spec.route->why = NULL;
			}
			else
			{
				p->spec.route->share = share;
				p->spec.route->why = why;
			}
		}
		return;
	}
	if (p->ops->scope->route_member != NULL && p->ops->scope->build_member_router != NULL)
		for (int d = 0; d < x->ndims; d++)
		{
			const SiftAggXDim *xd = &x->dim[d];
			int			ords[SIFT_AGG_SCOPE_ROUTES_MAX];
			Oid			summaries[SIFT_AGG_SCOPE_ROUTES_MAX];
			int			nm;
			AttrNumber	fatt;
			Oid			ftyp;
			RelOptInfo *dim;
			SiftAggScopeRoute **tail;

			if (xd->nkeys <= 0 || !routing_key(xd, 0) || (p->index != NULL && xd->fatt[0] > p->index->ncolumns))
				continue;
			fatt = route_fact_attno(p, xd->fatt[0]);
			ftyp = xd->ftype[0];
			if (ftyp != INT2OID && ftyp != INT4OID && ftyp != INT8OID)
				continue;
			dim = list_nth(p->dim_rels, d);
			nm = sift_agg_scope_route_members(p->ops->scope, p->root, p->rel, dim, p->index, fatt, ords, summaries, SIFT_AGG_SCOPE_ROUTES_MAX);
			if (nm <= 0)
				continue;
			tail = &p->spec.route;
			for (int i = 0; i < nm; i++)
			{
				SiftAggScopeRoute *node = palloc0(sizeof(SiftAggScopeRoute));

				*node = (SiftAggScopeRoute) {.summary_oid = summaries[i], .ord = ords[i], .keys = NULL, .dim = d, .joined = dim->reloptkind != RELOPT_BASEREL || planner_rt_fetch(dim->relid, p->root)->rtekind != RTE_RELATION, .once = xd->mode == SAGG_J_SEMI_EQUI, .member_col = xd->fatt[0], .share = -1.0};
				*tail = node;
				tail = &node->next;
			}
			return;
		}
	if (candidate != NULL)
		sift_agg_scope_index_advice(p, candidate, fact, member);
}

static bool
out_has_scope_path(const RelOptInfo *out)
{
	const Cost	normal = out != NULL ? sift_agg_normal_cost(out, -1) : -1.0;

	if (out == NULL)
		return false;
	foreach_ptr(Path, path, out->pathlist)
		if (IsA(path, CustomPath) && ((const CustomPath *) path)->methods == &sift_agg_scope_path_methods &&
			(normal < 0 || path->total_cost < normal))
			return true;
	return false;
}

void
sift_agg_scope_route_price(AggPlan *p, double input_rows)
{
	sift_agg_scope_route_attach(p);
	if (p->spec.route != NULL)
	{
		const double denom = Max(p->rel->rows * (p->elem_rel != NULL ? Max(p->elem_rel->tuples, 1.0) : 1.0), 1.0);
		const double rshare = sift_agg_scope_plan_route_share(p, Min(input_rows / denom, 1.0));

		if (p->spec.key_runs == 0 && !out_has_scope_path(p->out) && rshare < p->spec.key_share)
		{
			p->spec.key_share = rshare;
			p->spec.key_runs = 1.0;
		}
	}
}

List *
sift_agg_scope_route_pack(const SiftAggScopeRoute *r)
{
	List	   *l;

	if (r == NULL)
		return NIL;
	l = lappend(lappend(list_make5(makeInteger(r->ord), r->keys, makeBoolean(r->once), makeInteger(r->dim), makeBoolean(r->joined)),
						makeInteger(r->summary_oid)),
				makeConst(FLOAT8OID, -1, InvalidOid, sizeof(float8), Float8GetDatum(r->share), false, FLOAT8PASSBYVAL));
	if (r->next != NULL)
		l = lappend(l, sift_agg_scope_route_pack(r->next));
	return l;
}

SiftAggScopeRoute *
sift_agg_scope_route_unpack(const List *l)
{
	SiftAggScopeRoute *r;

	if (l == NIL)
		return NULL;
	r = palloc0(sizeof(SiftAggScopeRoute));
	*r = (SiftAggScopeRoute) {.summary_oid = (Oid) intVal(list_nth(l, 5)),.ord = intVal(linitial(l)),.keys = lsecond(l),.once = boolVal(lthird(l)),.dim = intVal(lfourth(l)),.joined = boolVal(list_nth(l, 4)),.share = DatumGetFloat8(((const Const *) list_nth(l, 6))->constvalue)};
	if (list_length(l) > 7)
		r->next = sift_agg_scope_route_unpack(list_nth(l, 7));
	return r;
}
