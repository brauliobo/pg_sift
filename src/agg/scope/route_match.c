/*
 * agg/scope/route_match.c - conservative scope-route matching through materialized CTEs,
 * subqueries, and dimension member joins.
 */
/* check-memory: allow-allocs planner-context lists of one statement */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/safety.h"
#include "agg/scope/ast_int.h"
#include "agg/scope/ext.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"

typedef struct RouteVarRef
{
	int			rti;
	AttrNumber	att;
} RouteVarRef;

static const Var *
resolve_join_var(const Query *d, const Node *n)
{
	for (int hops = 0; hops < 8; hops++)
	{
		const Var  *v;
		const RangeTblEntry *rte;

		n = sift_strip_relabel((Node *) n);
		if (n == NULL || !IsA(n, Var))
			return NULL;
		v = (const Var *) n;
		if (v->varlevelsup != 0 || v->varattno <= 0 || v->varno < 1 || v->varno > list_length(d->rtable))
			return NULL;
		rte = rt_fetch(v->varno, d->rtable);
		if (rte->rtekind != RTE_JOIN)
			return v;
		if (rte->jointype != JOIN_INNER || v->varattno > list_length(rte->joinaliasvars))
			return NULL;
		n = (const Node *) list_nth(rte->joinaliasvars, v->varattno - 1);
	}
	return NULL;
}

static bool
route_join(const JoinExpr *j, List **rtis, List **quals, void *arg)
{
	if (j->jointype == JOIN_LEFT || j->jointype == JOIN_ANTI)
		return sift_agg_scope_flatten(j->larg, rtis, quals, route_join, arg);
	if (j->jointype != JOIN_INNER && j->jointype != JOIN_SEMI)
		return false;
	*quals = list_concat(*quals, sift_agg_scope_quals(j->quals));
	return sift_agg_scope_flatten(j->larg, rtis, quals, route_join, arg) && sift_agg_scope_flatten(j->rarg, rtis, quals, route_join, arg);
}

static bool
route_var_in(const RouteVarRef *eq, int neq, int rti, AttrNumber att)
{
	for (int i = 0; i < neq; i++)
		if (eq[i].rti == rti && eq[i].att == att)
			return true;
	return false;
}

static bool
route_int_keys(const Expr *keys)
{
	const Oid	t = exprType((const Node *) keys);

	return scope_is_int_type(type_is_array(t) ? get_element_type(t) : t);
}

static bool
route_pred_covers(const List *pred, const List *quals, int rti)
{
	if (pred == NIL)
		return true;
	foreach_ptr(Node, w, pred)
	{
		Node	   *c = copyObject(w);
		bool		found = false;

		ChangeVarNodes(c, 1, rti, 0);
		foreach_ptr(Node, q, quals)
			if (equal(q, c))
			{
				found = true;
				break;
			}
		if (!found)
			return false;
	}
	return true;
}

static bool
resolve_outer_var(const Query *outer, const Node *n, RouteVarRef *out)
{
	const Var  *v;
	Var			tmp;

	n = sift_strip_relabel((Node *) n);
	if (n == NULL || !IsA(n, Var))
		return false;
	v = (const Var *) n;
	if (v->varlevelsup != 1)
		return false;
	tmp = *v;
	tmp.varlevelsup = 0;
	v = resolve_join_var(outer, (const Node *) &tmp);
	if (v == NULL)
		return false;
	*out = (RouteVarRef) {v->varno, v->varattno};
	return true;
}

static bool route_query_key_vars(const Query *d, List *rtis, List *quals,
								 const RouteVarRef *seeds, int nseeds,
								 const SiftScopeLeg *legs, int nlegs, int depth, Expr **keys_out);

const Node *
scope_any_sublink_lhs(const SubLink *sl)
{
	const OpExpr *op;
	const Node *l,
			   *r;

	if (sl->subLinkType != ANY_SUBLINK || sl->subselect == NULL || !IsA(sl->subselect, Query) ||
		sl->testexpr == NULL || !IsA(sl->testexpr, OpExpr))
		return NULL;
	op = (const OpExpr *) sl->testexpr;
	if (!scope_is_int_eq_op(op))
		return NULL;
	l = sift_strip_relabel(linitial(op->args));
	r = sift_strip_relabel(lsecond(op->args));
	if (r != NULL && IsA(r, Param) && ((const Param *) r)->paramkind == PARAM_SUBLINK)
		return l;
	if (l != NULL && IsA(l, Param) && ((const Param *) l)->paramkind == PARAM_SUBLINK)
		return r;
	return NULL;
}

static bool
route_exists_key(const Query *outer, const RouteVarRef *outer_eq, int outer_neq,
				 const Query *sub, const SiftScopeLeg *legs, int nlegs, int depth, Expr **keys_out)
{
	List	   *rtis = NIL,
			   *quals = NIL;
	RouteVarRef seeds[8];
	int			nseeds = 0;

	if (depth >= 4 || !sift_agg_scope_flatten((Node *) sub->jointree, &rtis, &quals, route_join, NULL))
		return false;
	foreach_ptr(Node, q, quals)
	{
		const OpExpr *op;
		RouteVarRef ov;
		const Var  *iv = NULL;

		if (!IsA(q, OpExpr) || !scope_is_int_eq_op((op = (const OpExpr *) q)))
			continue;
		if (resolve_outer_var(outer, linitial(op->args), &ov))
			iv = resolve_join_var(sub, lsecond(op->args));
		else if (resolve_outer_var(outer, lsecond(op->args), &ov))
			iv = resolve_join_var(sub, linitial(op->args));
		if (iv != NULL && list_member_int(rtis, iv->varno) &&
			route_var_in(outer_eq, outer_neq, ov.rti, ov.att) &&
			!route_var_in(seeds, nseeds, iv->varno, iv->varattno) &&
			nseeds < (int) lengthof(seeds))
			seeds[nseeds++] = (RouteVarRef) {iv->varno, iv->varattno};
	}
	return nseeds > 0 && route_query_key_vars(sub, rtis, quals, seeds, nseeds, legs, nlegs, depth, keys_out);
}

static bool
route_query_key(const Query *d, AttrNumber out_att, const SiftScopeLeg *legs, int nlegs, int depth, Expr **keys_out)
{
	const TargetEntry *te = NULL;
	const Var  *tv;
	List	   *rtis = NIL,
			   *quals = NIL;
	RouteVarRef seed;

	if (depth >= 4 || d == NULL || d->commandType != CMD_SELECT || d->hasRowSecurity ||
		agg_query_reads_rls(d) || d->setOperations != NULL || d->jointree == NULL)
		return false;
	foreach_node(TargetEntry, t, d->targetList)
		if (!t->resjunk && t->resno == out_att)
		{
			te = t;
			break;
		}
	if (te == NULL || (tv = resolve_join_var(d, (const Node *) te->expr)) == NULL)
		return false;
	if (!sift_agg_scope_flatten((Node *) d->jointree, &rtis, &quals, route_join, NULL) || !list_member_int(rtis, tv->varno))
		return false;
	seed = (RouteVarRef) {tv->varno, tv->varattno};
	return route_query_key_vars(d, rtis, quals, &seed, 1, legs, nlegs, depth, keys_out);
}

static bool
route_query_key_vars(const Query *d, List *rtis, List *quals,
					 const RouteVarRef *seeds, int nseeds,
					 const SiftScopeLeg *legs, int nlegs, int depth, Expr **keys_out)
{
	RouteVarRef eq[32];
	int			neq = 0;
	bool		changed = true;

	for (int i = 0; i < nseeds && neq < (int) lengthof(eq); i++)
		eq[neq++] = seeds[i];
	while (changed)
	{
		changed = false;
		foreach_ptr(Node, q, quals)
		{
			const OpExpr *op;
			const Var  *lv,
					   *rv;

			if (!IsA(q, OpExpr) || !scope_is_int_eq_op((op = (const OpExpr *) q)))
				continue;
			lv = resolve_join_var(d, linitial(op->args));
			rv = resolve_join_var(d, lsecond(op->args));
			if (lv == NULL || rv == NULL || !list_member_int(rtis, lv->varno) || !list_member_int(rtis, rv->varno))
				continue;
			if (route_var_in(eq, neq, lv->varno, lv->varattno) && !route_var_in(eq, neq, rv->varno, rv->varattno) && neq < (int) lengthof(eq))
			{
				eq[neq++] = (RouteVarRef) {rv->varno, rv->varattno};
				changed = true;
			}
			else if (route_var_in(eq, neq, rv->varno, rv->varattno) && !route_var_in(eq, neq, lv->varno, lv->varattno) && neq < (int) lengthof(eq))
			{
				eq[neq++] = (RouteVarRef) {lv->varno, lv->varattno};
				changed = true;
			}
		}
	}
	if (nlegs == 1)
	{
		for (int i = 0; i < neq; i++)
		{
			if (!scope_plain_rel_rte(d, eq[i].rti, legs[0].rel) || eq[i].att != legs[0].member ||
				!route_pred_covers(legs[0].pred, quals, eq[i].rti))
				continue;
			foreach_ptr(Node, q, quals)
			{
				Expr	   *k = NULL;

				if (sift_agg_scope_key_clause(q, eq[i].rti, legs[0].key, &k) && k != NULL &&
					!contain_var_clause((Node *) k) && !contain_volatile_functions((Node *) k) &&
					!contain_subplans((Node *) k) && route_int_keys(k))
				{
					*keys_out = k;
					return true;
				}
			}
		}
	}
	foreach_ptr(Node, q, quals)
	{
		const SubLink *sl;
		const Node *lhs;
		const Var  *v = NULL;
		const Query *sub;

		if (!IsA(q, SubLink))
			continue;
		sl = (const SubLink *) q;
		if (sl->subLinkType == EXISTS_SUBLINK)
		{
			if (sl->subselect == NULL || !IsA(sl->subselect, Query))
				continue;
			sub = (const Query *) sl->subselect;
			if (sub->commandType != CMD_SELECT || sub->hasRowSecurity || agg_query_reads_rls(sub) ||
				sub->setOperations != NULL || sub->jointree == NULL ||
				sub->hasAggs || sub->groupClause != NIL || sub->groupingSets != NIL || sub->havingQual != NULL)
				continue;
			if (route_exists_key(d, eq, neq, sub, legs, nlegs, depth + 1, keys_out))
				return true;
			continue;
		}
		lhs = scope_any_sublink_lhs(sl);
		if (lhs == NULL)
			continue;
		v = resolve_join_var(d, lhs);
		if (v == NULL || !route_var_in(eq, neq, v->varno, v->varattno))
			continue;
		sub = (const Query *) sl->subselect;
		if (contain_vars_of_level((Node *) sub, 1) || sub->hasRowSecurity || agg_query_reads_rls(sub))
			continue;
		if (nlegs == 1 && route_query_key(sub, 1, legs, nlegs, depth + 1, keys_out))
			return true;
		if (nlegs == 2)
		{
			const char *why = NULL;
			Query	   *matched = sift_agg_scope_match_two_paths(sub, legs, true, &why);

			if (matched != NULL && route_query_key(matched, 1, &legs[0], 1, depth + 1, keys_out))
				return true;
		}
	}
	return false;
}

bool
sift_agg_scope_route_match_query(ScopePlan *p, int ord, AttrNumber fact_att, AttrNumber pairs_att, Expr **keys_out)
{
	SiftScopeLeg legs[2];
	Relation	owner = p->summary != NULL ? p->summary : p->irel;
	const int	nlegs = sift_scope_legs(owner, ord, legs);
	const RangeTblEntry *rte;
	Oid			key_type;

	if (!p->route || p->pairs == NULL || p->pairs_raw == NULL || nlegs <= 0)
		return false;
	rte = planner_rt_fetch(p->pairs->relid, p->root);
	if (rte->rtekind != RTE_SUBQUERY && sift_agg_scope_cte_query(p->root, rte) == NULL)
		return false;
	if (sift_scope_pairs_multiset(owner, sift_scope_specs(owner)->s[ord]) ||
		!(p->summary != NULL ? p->scope->derived_layout(p->irel, p->summary, &p->layout) : p->scope->layout(p->irel, ord, &p->layout)))
		return false;
	if (sift_agg_scope_fact_attno(p, p->layout.member_col) != fact_att)
		return false;
	key_type = get_atttype(legs[0].rel, legs[0].key);
	if (!scope_is_int_type(key_type) || !p->scope->key_codes(key_type, key_type))
		return false;
	return route_query_key(p->pairs_raw, pairs_att, legs, nlegs, 0, keys_out);
}

static bool
dim_has_rel(PlannerInfo *root, const RelOptInfo *dim, Oid relid)
{
	int			r = -1;

	if (dim == NULL || !OidIsValid(relid))
		return false;
	while ((r = bms_next_member(dim->relids, r)) >= 0)
	{
		const RangeTblEntry *rte = planner_rt_fetch(r, root);

		if (rte->rtekind == RTE_RELATION && rte->relid == relid)
			return true;
	}
	return false;
}

static bool
route_member_matches(ScopePlan *p, const RelOptInfo *dim, AttrNumber fact_att, int *ord)
{
	bool		ok = false;

	sift_agg_scope_open(p);
	for (int o = 0; o < sift_agg_scope_count(p) && !ok; o++)
	{
		Relation	owner = p->summary != NULL ? p->summary : p->irel;
		SiftScopeLeg legs[2];
		int			nlegs;

		if (!(p->summary != NULL ? p->scope->derived_layout(p->irel, p->summary, &p->layout) : p->scope->layout(p->irel, o, &p->layout)))
			continue;
		if (sift_agg_scope_fact_attno(p, p->layout.member_col) != fact_att)
			continue;
		if (sift_scope_pairs_multiset(owner, sift_scope_specs(owner)->s[o]))
			continue;
		nlegs = sift_scope_legs(owner, o, legs);
		if (nlegs > 0 && dim_has_rel(p->root, dim, legs[0].rel))
			continue;
		*ord = o;
		ok = true;
	}
	sift_agg_scope_close(p);
	return ok;
}

/* The scope index ix routes the fact itself, or through a scope summary of the fact built on it (summary: its oid) */
bool
sift_agg_scope_route_find(ScopePlan *p, IndexOptInfo *ix, AttrNumber fact_att, Oid *summary, ScopeRouteMatch match, void *arg)
{
	if (ix != NULL && sift_agg_scope_index_usable(p, ix) && match(p, arg))
	{
		if (summary != NULL)
			*summary = InvalidOid;
		return true;
	}
	if (summary != NULL)
		foreach_node(IndexOptInfo, candidate, p->fact->indexlist)
			if (candidate->relam == sift_catalog()->scope_am &&
				(candidate->nkeycolumns < 1 || candidate->indexkeys[0] == 0 || candidate->indexkeys[0] == fact_att) &&
				sift_agg_scope_candidate(p, p->fact, candidate) &&
				p->index == ix && match(p, arg))
			{
				*summary = candidate->indexoid;
				return true;
			}
	return false;
}

bool
sift_agg_scope_route_member(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *fact, RelOptInfo *dim, IndexOptInfo *ix, AttrNumber fact_att, int *ord, Oid *summary)
{
	return sift_agg_scope_route_members(scope, root, fact, dim, ix, fact_att, ord, summary, 1) > 0;
}

int
sift_agg_scope_route_members(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *fact, RelOptInfo *dim, IndexOptInfo *ix, AttrNumber fact_att, int *ords, Oid *summaries, int cap)
{
	ScopePlan	p = {.scope = scope,.root = root,.fact = fact,.index = ix,.route = true};
	int			n = 0;

	if (cap <= 0 || !sift_agg_scope || fact->reloptkind != RELOPT_BASEREL || !sift_agg_plain_table(planner_rt_fetch(fact->relid, root)) ||
		(dim != NULL && dim->reloptkind == RELOPT_BASEREL && dim->baserestrictinfo == NIL &&
		 planner_rt_fetch(dim->relid, root)->rtekind == RTE_RELATION))
		return 0;
	if (ix != NULL && sift_agg_scope_index_usable(&p, ix) && route_member_matches(&p, dim, fact_att, &ords[n]))
	{
		summaries[n++] = InvalidOid;
		if (n >= cap)
			return n;
	}
	foreach_node(IndexOptInfo, candidate, fact->indexlist)
	{
		ScopePlan	cp = {.scope = scope,.root = root,.fact = fact,.index = ix,.route = true};

		if (candidate->relam == sift_catalog()->scope_am &&
			(candidate->nkeycolumns < 1 || candidate->indexkeys[0] == 0 || candidate->indexkeys[0] == fact_att) &&
			sift_agg_scope_candidate(&cp, fact, candidate) &&
			cp.index == ix && route_member_matches(&cp, dim, fact_att, &ords[n]))
		{
			summaries[n++] = candidate->indexoid;
			if (n >= cap)
				break;
		}
	}
	return n;
}
