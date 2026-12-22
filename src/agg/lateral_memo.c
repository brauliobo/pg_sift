#include "agg/lateral_memo.h"

#include "agg/cost/card.h"
#include "agg/lateral_keys.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/ast.h"
#include "catalog/pg_type_d.h"
#include "core/compat.h"
#include "core/damage.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/nodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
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

typedef struct FenceKeyMap
{
	const Index *base_map;
	const Index *lat_map;
	int			nrtes;
	Query	   *sub;
} FenceKeyMap;

static bool
keys_has_deferred_srf(const Query *keys)
{
	if (keys == NULL)
		return false;
	foreach_node(RangeTblEntry, rte, keys->rtable)
		if (rte->lateral && rte->rtekind == RTE_FUNCTION)
			foreach_node(RangeTblFunction, rtf, rte->functions)
				if (IsA(rtf->funcexpr, FuncExpr) &&
					((const FuncExpr *) rtf->funcexpr)->location <= SIFT_DEFERRED_LOC_BASE)
					return true;
	return false;
}

static bool
path_has_func_scan(const Path *p)
{
	if (p == NULL)
		return false;
	if (p->pathtype == T_FunctionScan)
		return true;
	switch (nodeTag(p))
	{
		case T_SubqueryScanPath:
			return path_has_func_scan(((const SubqueryScanPath *) p)->subpath);
		case T_ProjectionPath:
			return path_has_func_scan(((const ProjectionPath *) p)->subpath);
		case T_SortPath:
			return path_has_func_scan(((const SortPath *) p)->subpath);
		case T_IncrementalSortPath:
			return path_has_func_scan(((const IncrementalSortPath *) p)->spath.subpath);
		case T_GroupPath:
			return path_has_func_scan(((const GroupPath *) p)->subpath);
		case T_AggPath:
			return path_has_func_scan(((const AggPath *) p)->subpath);
		case T_UniquePath:
			return path_has_func_scan(((const UniquePath *) p)->subpath);
		case T_LimitPath:
			return path_has_func_scan(((const LimitPath *) p)->subpath);
		case T_MaterialPath:
			return path_has_func_scan(((const MaterialPath *) p)->subpath);
		case T_MemoizePath:
			return path_has_func_scan(((const MemoizePath *) p)->subpath);
		case T_NestPath:
		case T_HashPath:
		case T_MergePath:
			return path_has_func_scan(((const JoinPath *) p)->outerjoinpath) ||
				path_has_func_scan(((const JoinPath *) p)->innerjoinpath);
		case T_CustomPath:
			foreach_ptr(Path, c, ((const CustomPath *) p)->custom_paths)
				if (path_has_func_scan(c))
					return true;
			return false;
		default:
			return false;
	}
}

static Node *
fence_base_mutator(Node *n, const Index *base_map)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		if (v->varlevelsup == 0)
			v->varno = base_map[v->varno];
		return (Node *) v;
	}
	return expression_tree_mutator(n, fence_base_mutator, (void *) base_map);
}

static Node *
fence_outer_mutator(Node *n, FenceKeyMap *m)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && v->varno >= 1 && v->varno <= m->nrtes)
		{
			if (m->lat_map[v->varno] > 0)
			{
				Var		   *nv = copyObject((Var *) v);

				nv->varno = m->lat_map[v->varno];
				return (Node *) nv;
			}
			if (m->base_map[v->varno] > 0)
			{
				const Index sub_varno = m->base_map[v->varno];
				TargetEntry *te = NULL;

				foreach_node(TargetEntry, cand, m->sub->targetList)
					if (IsA(cand->expr, Var) &&
						((const Var *) cand->expr)->varno == sub_varno &&
						((const Var *) cand->expr)->varattno == v->varattno)
					{
						te = cand;
						break;
					}
				if (te == NULL)
				{
					Var		   *sv = makeVar(sub_varno, v->varattno, v->vartype, v->vartypmod, v->varcollid, 0);

					te = sift_agg_tlist_add(&m->sub->targetList, (Expr *) sv,
											psprintf("c%d", list_length(m->sub->targetList) + 1), false);
				}
				return (Node *) makeVar(1, te->resno, v->vartype, v->vartypmod, v->varcollid, 0);
			}
		}
	}
	return expression_tree_mutator(n, fence_outer_mutator, m);
}

/* Fence non-lateral FROM items of sift_keys in an OFFSET 0 subquery when PG picks FunctionScan for a deferred-fenced JSONB SRF. */
static bool
fence_deferred_keys(Query *keys)
{
	const int	n = list_length(keys->rtable);
	Index		base_map[3 + SIFT_STAR_MAX_DIMS] = {0},
				lat_map[3 + SIFT_STAR_MAX_DIMS] = {0};
	Bitmapset  *lat_set = NULL;
	List	   *sub_rtes = NIL,
			   *sub_from = NIL,
			   *lat_rtes = NIL,
			   *out_from = list_make1(sift_agg_rtr(1)),
			   *sub_quals = NIL,
			   *out_quals = NIL;
	Query	   *sub;
	FenceKeyMap fm;

	if (n > 2 + SIFT_STAR_MAX_DIMS)
		return false;

	foreach_node(RangeTblEntry, rte, keys->rtable)
	{
		const int	i = foreach_current_index(rte) + 1;

		if (rte->lateral && rte->rtekind == RTE_FUNCTION)
		{
			lat_set = bms_add_member(lat_set, i);
			lat_rtes = lappend(lat_rtes, rte);
			lat_map[i] = 1 + list_length(lat_rtes);
			out_from = lappend(out_from, sift_agg_rtr(lat_map[i]));
		}
		else
		{
			if (rte->rtekind == RTE_CTE)
				rte->ctelevelsup++;
			sub_rtes = lappend(sub_rtes, rte);
			base_map[i] = list_length(sub_rtes);
			sub_from = lappend(sub_from, sift_agg_rtr(base_map[i]));
		}
	}
	if (sub_rtes == NIL || lat_rtes == NIL)
		return false;
	sub = sift_agg_make_query(sub_rtes, keys->rteperminfos, sub_from, NULL, NIL);
	foreach_ptr(Node, qual, make_ands_implicit((Expr *) keys->jointree->quals))
	{
		Relids		vnos = pull_varnos(NULL, qual);

		if (!bms_overlap(vnos, lat_set))
			sub_quals = lappend(sub_quals, fence_base_mutator(qual, base_map));
		else
			out_quals = lappend(out_quals, qual);
		bms_free(vnos);
	}
	sub->jointree->quals = sub_quals != NIL ? (Node *) make_ands_explicit(sub_quals) : NULL;
	sub->limitOffset = (Node *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);
	fm = (FenceKeyMap) {.base_map = base_map, .lat_map = lat_map, .nrtes = n, .sub = sub};
	foreach_node(RangeTblEntry, rte, lat_rtes)
	{
		rte->functions = (List *) fence_outer_mutator((Node *) rte->functions, &fm);
		foreach_node(RangeTblFunction, rtf, rte->functions)
			if (IsA(rtf->funcexpr, FuncExpr) &&
				((FuncExpr *) rtf->funcexpr)->location <= SIFT_DEFERRED_LOC_BASE)
				((FuncExpr *) rtf->funcexpr)->location = -1;
	}
	out_quals = (List *) fence_outer_mutator((Node *) out_quals, &fm);
	foreach_node(TargetEntry, te, keys->targetList)
		te->expr = (Expr *) fence_outer_mutator((Node *) te->expr, &fm);
	keys->rtable = lcons(sift_agg_subquery_rte(sub, "sift_keys_base", false), lat_rtes);
	keys->rteperminfos = NIL;
	keys->jointree = makeFromExpr(out_from, out_quals != NIL ? (Node *) make_ands_explicit(out_quals) : NULL);
	return true;
}

static bool
plan_keyed_once(PlannerInfo *root, Query *kq, const char *aliasname, SiftAggLatKeyedPlan *out)
{
	const JoinPath *loop;
	Cost		run;

	out->planned = sift_subquery_planner(root->glob, kq, root, aliasname);
	set_cheapest(fetch_upper_rel(out->planned, UPPERREL_FINAL, NULL));
	out->final_path = fetch_upper_rel(out->planned, UPPERREL_FINAL, NULL)->cheapest_total_path;
	loop = (const JoinPath *) (IsA(out->final_path, ProjectionPath) ?
							   ((const ProjectionPath *) out->final_path)->subpath : out->final_path);
	if (IsA(loop, NestPath) && (run = sift_agg_probe_run_cost(loop->innerjoinpath)) >= 0)
	{
		out->outerjoinpath = loop->outerjoinpath;
		out->run_cost = run;
		return true;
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
		MemoryContext oldcxt;
		KeyedDimMemoEntry *e;

#ifdef SIFT_TESTING
		keyed_dim_subq_plans++;
#endif
		ok = plan_keyed_once(root, kq, aliasname, out);
		if (ok && keys_has_deferred_srf(keys) && path_has_func_scan(out->outerjoinpath))
		{
			Query	   *kq_fenced = copyObject(kq_key);

			if (kq_fenced->rtable != NIL)
			{
				RangeTblEntry *krte = linitial_node(RangeTblEntry, kq_fenced->rtable);

				if (krte->rtekind == RTE_SUBQUERY && fence_deferred_keys(krte->subquery))
					ok = plan_keyed_once(root, kq_fenced, aliasname, out);
			}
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
