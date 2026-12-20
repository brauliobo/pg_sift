#include "agg/lateral_memo.h"

#include "agg/cost/card.h"
#include "agg/lateral_keys.h"
#include "core/compat.h"
#include "core/damage.h"
#include "nodes/nodeFuncs.h"
#include "nodes/nodes.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "utils/memutils.h"

bool
sift_agg_lat_levels_walker(Node *n, SiftAggLatLevels *r)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const int	up = ((const Var *) n)->varlevelsup;

		r->local |= up == 0;
		r->up1 |= up == 1;
		r->up2 |= up == 2;
		r->deeper |= up > 2;
		return false;
	}
	if (IsA(n, PlaceHolderVar))
	{
		const PlaceHolderVar *phv = (const PlaceHolderVar *) n;

		if (phv->phnullingrels == NULL && phv->phlevelsup == 1 && IsA(phv->phexpr, Var))
			return sift_agg_lat_levels_walker((Node *) phv->phexpr, r);
		r->deeper = true;
		return false;
	}
	if (IsA(n, SubLink) || IsA(n, Aggref) || IsA(n, WindowFunc))
	{
		r->deeper = true;
		return false;
	}
	return expression_tree_walker(n, sift_agg_lat_levels_walker, r);
}

SiftAggLatLevels
sift_agg_lat_levels_of(Node *n)
{
	SiftAggLatLevels r = {0};

	sift_agg_lat_levels_walker(n, &r);
	return r;
}

Node *
sift_agg_lat_lift_columns(Node *n, SiftAggLatLift *l)
{
	Var		   *v;

	if (n == NULL)
		return NULL;
	if (IsA(n, PlaceHolderVar))
	{
		const PlaceHolderVar *phv = (const PlaceHolderVar *) n;

		if (phv->phnullingrels == NULL && phv->phlevelsup == 1 && IsA(phv->phexpr, Var))
			return sift_agg_lat_lift_columns((Node *) phv->phexpr, l);
	}
	if (!IsA(n, Var))
		return expression_tree_mutator(n, sift_agg_lat_lift_columns, l);
	v = copyObject((Var *) n);
	if (l->map != NULL && v->varlevelsup == 1)
	{
		v->varno = v->varnosyn = l->map[v->varno];
		l->ok &= v->varno != 0;
	}
	v->varlevelsup = 0;
	v->varnullingrels = NULL;
	return (Node *) v;
}

#ifdef SIFT_TESTING
#include "access/htup_details.h"
#include "funcapi.h"
#include "agg/join/plan.h"

static int64 lateral_dim_subq_plans;
static int64 keyed_dim_subq_plans;
static int64 lateral_dim_memo_hits;
static int64 keyed_dim_memo_hits;

void sift_agg_lateral_memo_note_dim_plan(void) { lateral_dim_subq_plans++; }
#endif

typedef struct LateralDimMemoEntry
{
	Query	   *dq;
	Oid			ix_oid;
	Bitmapset  *attrs;
	bool		unread;
	bool		ranked;
	bool		ok;
	SiftAggLatDimPlan plan;
	struct LateralDimMemoEntry *next;
} LateralDimMemoEntry;

typedef struct KeyedDimMemoEntry
{
	Query	   *kq;
	Bitmapset  *attrs;
	List	   *cte_roots;
	bool		ok;
	SiftAggLatKeyedPlan plan;
	struct KeyedDimMemoEntry *next;
} KeyedDimMemoEntry;

typedef struct LateralPlanMemo
{
	MemoryContextCallback gone;
	MemoryContext cxt;
	PlannerGlobal *glob;
	LateralDimMemoEntry *dims;
	KeyedDimMemoEntry *keyed;
	struct LateralPlanMemo *prev;
	struct LateralPlanMemo *next;
} LateralPlanMemo;

static LateralPlanMemo *lateral_memos;

static void
lateral_memo_gone(void *arg)
{
	LateralPlanMemo *m = (LateralPlanMemo *) arg;

	if (m->prev != NULL)
		m->prev->next = m->next;
	else if (lateral_memos == m)
		lateral_memos = m->next;
	if (m->next != NULL)
		m->next->prev = m->prev;
	m->prev = m->next = NULL;
}

static LateralPlanMemo *
lateral_memo_of(PlannerInfo *root)
{
	PlannerGlobal *glob = root->glob;
	MemoryContext cxt;
	LateralPlanMemo *m;

	for (m = lateral_memos; m != NULL; m = m->next)
		if (m->glob == glob)
			return m;
	cxt = GetMemoryChunkContext(glob);
	m = MemoryContextAllocZero(cxt, sizeof(LateralPlanMemo));
	m->cxt = cxt;
	m->glob = glob;
	m->gone = (MemoryContextCallback) {.func = lateral_memo_gone,.arg = m};
	MemoryContextRegisterResetCallback(cxt, &m->gone);
	m->next = lateral_memos;
	if (lateral_memos != NULL)
		lateral_memos->prev = m;
	lateral_memos = m;
	return m;
}

static bool
memo_ptr_list_equal(const List *a, const List *b)
{
	ListCell   *la,
			   *lb;

	if (list_length(a) != list_length(b))
		return false;
	forboth(la, a, lb, b)
		if (lfirst(la) != lfirst(lb))
			return false;
	return true;
}

static bool
memo_superset_matches(const Bitmapset *need, const Bitmapset *have, const Query *cached,
					  SiftAggLatSupersetFn build_sup, void *sup_arg)
{
	Query	   *sup;

	if (bms_equal(have, need) || !bms_is_subset(need, have))
		return false;
	sup = build_sup(have, sup_arg);
	return sup != NULL && equal(cached, sup);
}

/* Resolve each RTE_CTE in keys->rtable to its owning PlannerInfo so distinct WITH scopes never conflate. */
static List *
keyed_cte_roots(PlannerInfo *root, const Query *keys)
{
	List	   *owners = NIL;

	foreach_node(RangeTblEntry, rte, keys->rtable)
	{
		PlannerInfo *p = root;
		Index		up;

		if (rte->rtekind != RTE_CTE)
			continue;
		for (up = rte->ctelevelsup > 2 ? rte->ctelevelsup - 2 : 0; up > 0 && p != NULL; up--)
			p = p->parent_root;
		owners = lappend(owners, p);
	}
	return owners;
}

bool
sift_agg_lateral_memo_find_dim(PlannerInfo *root, const Query *dq, Oid ix_oid,
							   const Bitmapset *attrs, bool unread, bool ranked,
							   SiftAggLatSupersetFn build_sup, void *sup_arg,
							   SiftAggLatDimPlan *out, bool *ok_out)
{
	LateralPlanMemo *memo = lateral_memo_of(root);

	for (LateralDimMemoEntry *e = memo->dims; e != NULL; e = e->next)
		if (e->unread == unread && e->ranked == ranked && e->ix_oid == ix_oid &&
			bms_equal(e->attrs, attrs) && equal(e->dq, dq))
		{
#ifdef SIFT_TESTING
			lateral_dim_memo_hits++;
#endif
			if (e->ok)
				*out = e->plan;
			*ok_out = e->ok;
			return true;
		}
	if (!unread && !ranked && build_sup != NULL)
	{
		for (LateralDimMemoEntry *e = memo->dims; e != NULL; e = e->next)
		{
			if (!e->ok || e->unread || e->ranked || e->ix_oid != ix_oid ||
				!memo_superset_matches(attrs, e->attrs, e->dq, build_sup, sup_arg))
				continue;
#ifdef SIFT_TESTING
			lateral_dim_memo_hits++;
#endif
			*out = e->plan;
			*ok_out = true;
			return true;
		}
	}
	return false;
}

void
sift_agg_lateral_memo_put_dim(PlannerInfo *root, const Query *dq, Oid ix_oid,
							  const Bitmapset *attrs, bool unread, bool ranked,
							  bool ok, const SiftAggLatDimPlan *plan)
{
	LateralPlanMemo *memo = lateral_memo_of(root);
	MemoryContext oldcxt = MemoryContextSwitchTo(memo->cxt);
	LateralDimMemoEntry *e = palloc0(sizeof(LateralDimMemoEntry));

	e->dq = copyObject(unconstify(Query *, dq));
	e->ix_oid = ix_oid;
	e->attrs = bms_copy(attrs);
	e->unread = unread;
	e->ranked = ranked;
	e->ok = ok;
	if (ok)
		e->plan = *plan;
	e->next = memo->dims;
	memo->dims = e;
	MemoryContextSwitchTo(oldcxt);
}

static bool
memo_find_keyed(LateralPlanMemo *memo, const Query *kq, const Bitmapset *attrs,
				const List *cte_roots, SiftAggLatSupersetFn build_sup, void *sup_arg,
				SiftAggLatKeyedPlan *out, bool *ok_out)
{
	for (KeyedDimMemoEntry *e = memo->keyed; e != NULL; e = e->next)
		if (bms_equal(e->attrs, attrs) && memo_ptr_list_equal(e->cte_roots, cte_roots) &&
			equal(e->kq, kq))
		{
#ifdef SIFT_TESTING
			keyed_dim_memo_hits++;
#endif
			if (e->ok)
				*out = e->plan;
			*ok_out = e->ok;
			return true;
		}
	if (build_sup != NULL)
	{
		for (KeyedDimMemoEntry *e = memo->keyed; e != NULL; e = e->next)
		{
			if (!e->ok || !memo_ptr_list_equal(e->cte_roots, cte_roots) ||
				!memo_superset_matches(attrs, e->attrs, e->kq, build_sup, sup_arg))
				continue;
#ifdef SIFT_TESTING
			keyed_dim_memo_hits++;
#endif
			*out = e->plan;
			*ok_out = true;
			return true;
		}
	}
	return false;
}

bool
sift_agg_lateral_memo_plan_keyed(PlannerInfo *root, Query *kq, const Query *keys,
								 const Bitmapset *attrs, const char *aliasname,
								 SiftAggLatSupersetFn build_sup, void *sup_arg,
								 SiftAggLatKeyedPlan *out)
{
	LateralPlanMemo *memo = lateral_memo_of(root);
	List	   *cte_roots = keyed_cte_roots(root, keys);
	bool		ok = false;

	if (!memo_find_keyed(memo, kq, attrs, cte_roots, build_sup, sup_arg, out, &ok))
	{
		Query	   *kq_key = copyObject(kq);
		const JoinPath *loop;
		Cost		run;
		MemoryContext oldcxt;
		KeyedDimMemoEntry *e;

#ifdef SIFT_TESTING
		keyed_dim_subq_plans++;
#endif
		out->planned = sift_subquery_planner(root->glob, kq, root, aliasname);
		set_cheapest(fetch_upper_rel(out->planned, UPPERREL_FINAL, NULL));
		out->final_path = fetch_upper_rel(out->planned, UPPERREL_FINAL, NULL)->cheapest_total_path;
		loop = (const JoinPath *) (IsA(out->final_path, ProjectionPath) ?
								   ((const ProjectionPath *) out->final_path)->subpath : out->final_path);
		if (IsA(loop, NestPath) && (run = sift_agg_probe_run_cost(loop->innerjoinpath)) >= 0)
		{
			out->outerjoinpath = loop->outerjoinpath;
			out->run_cost = run;
			ok = true;
		}
		oldcxt = MemoryContextSwitchTo(memo->cxt);
		e = palloc0(sizeof(KeyedDimMemoEntry));
		e->kq = copyObject(kq_key);
		e->attrs = bms_copy(attrs);
		e->cte_roots = list_copy(cte_roots);
		e->ok = ok;
		if (ok)
			e->plan = *out;
		e->next = memo->keyed;
		memo->keyed = e;
		MemoryContextSwitchTo(oldcxt);
	}
	list_free(cte_roots);
	return ok;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_lateral_plan_stats);
Datum
sift_test_lateral_plan_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	TupleDesc	tupdesc;
	Datum		values[5];
	bool		nulls[5] = {false, false, false, false, false};

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "sift_test_lateral_plan_stats requires a composite return type");
	values[0] = Int64GetDatum(lateral_dim_subq_plans);
	values[1] = Int64GetDatum(keyed_dim_subq_plans);
	values[2] = Int64GetDatum(sift_agg_join_test_try_fact_calls(reset));
	values[3] = Int64GetDatum(lateral_dim_memo_hits);
	values[4] = Int64GetDatum(keyed_dim_memo_hits);
	if (reset)
	{
		lateral_dim_subq_plans = 0;
		keyed_dim_subq_plans = 0;
		lateral_dim_memo_hits = 0;
		keyed_dim_memo_hits = 0;
	}
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}
#endif
