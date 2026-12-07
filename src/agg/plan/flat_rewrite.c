/*
 * agg/plan/flat_rewrite.c - rewrites of a statement before it is planned, each giving the rows of the form it replaces, that leave the aggregate scan a statement it takes:
 * - a HAVING `key IN (sub-select)` or EXISTS of a plain GROUP BY that reads no aggregate is a condition of the rows (every row of a group has its key): it moves to WHERE, where the
 *   planner makes a semi join of it that the scan answers, where a HAVING runs it as a sub-plan once for each group. PostgreSQL moves the HAVING conditions without a sub-select
 *   itself (subquery_planner). Grouping sets stay (a key is NULL in the rows of a super-aggregate), and so does a HAVING with no GROUP BY (its one group is there when no row is).
 *   The other way, a WHERE condition with a scalar sub-select of the keys, which the scan cannot test for each row, is a condition of the groups: it moves to HAVING;
 * - a LEFT JOIN LATERAL (.. LIMIT 1) that nothing reads keeps every row of its left side once: the join is its left side. The planner does not see it, its join removal needs the
 *   right side unique on the join conditions and `ON true` gives none;
 * - a scalar sub-select of one aggregate over one table tied to the query by equalities of columns, `(SELECT max(b.v) FROM t b WHERE b.k = a.k)`, is a LEFT JOIN of the query to
 *   `t GROUP BY k`: a k has one group at most, a NULL k or a k with no row matches none, and the aggregates taken are NULL over no row as the sub-select's is. An EXISTS of the select
 *   list tied the same way is the LEFT JOIN to `t GROUP BY k` and whether the outer row found a group. A sub-select of one column of t, no aggregate, whose equalities hold a whole
 *   unique key of t, is the LEFT JOIN to t itself (PostgreSQL makes a column of it that is not NULL for a missing row NULL there). Those of a grouped level are rewritten in its WHERE,
 *   the expressions it groups by and its aggregates;
 * - a LATERAL sub-select of aggregates of one table tied the same way, the last item of the FROM list (`x, LATERAL (..)`, `x [LEFT] JOIN LATERAL (..) ON true`), is the join to the table
 *   grouped by its groups and k: an inner join keeps the groups of the outer row, and one row of aggregates for every outer row is a LEFT JOIN, as above.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parse_oper.h"
#include "parser/parse_clause.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/jsonpath.h"
#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/order/order.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/unique_key.h"

#if PG_VERSION_NUM >= 180000
typedef struct Ungroup
{
	Index		rti;
	List	   *exprs;
	int			depth;
} Ungroup;

static Node *
ungroup_mutator(Node *n, Ungroup *u)
{
	Node	   *r;

	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == u->depth && ((Var *) n)->varno == u->rti)
	{
		r = copyObject(list_nth(u->exprs, ((Var *) n)->varattno - 1));
		IncrementVarSublevelsUp(r, u->depth, 0);
		return r;
	}
	if (!IsA(n, Query))
		return expression_tree_mutator(n, ungroup_mutator, u);
	u->depth++;
	r = (Node *) query_tree_mutator((Query *) n, ungroup_mutator, u, 0);
	u->depth--;
	return r;
}
#endif

Node *
sift_agg_ungroup_expr(Query *q, Node *n)
{
#if PG_VERSION_NUM >= 180000
	Ungroup		u = {0};

	if (!q->hasGroupRTE)
		return n;
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		u.rti++;
		if (rte->rtekind == RTE_GROUP)
		{
			u.exprs = rte->groupexprs;
			return ungroup_mutator(n, &u);
		}
	}
#endif
	return n;
}

List	  **
sift_agg_group_exprs(const Query *q)
{
#if PG_VERSION_NUM >= 180000
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_GROUP)
			return &rte->groupexprs;
#endif
	return NULL;
}

/* an aggregate of pg_catalog whose value over no row is NULL, as a LEFT JOIN gives for a key with no group */
static bool
null_on_empty(const Aggref *a)
{
	static const char *const names[] = {"sum", "avg", "min", "max", "bool_and", "bool_or", "string_agg", "array_agg"};
	char	   *name = get_func_name(a->aggfnoid);

	if (a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL || name == NULL || get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE || contain_vars_of_level((Node *) a, 1))
		return false;
	for (int i = 0; i < lengthof(names); i++)
		if (strcmp(name, names[i]) == 0)
			return true;
	return false;
}

static bool
count_agg(const Aggref *a)
{
	const char *name = get_func_name(a->aggfnoid);

	return a->agglevelsup == 0 && a->aggkind == AGGKIND_NORMAL && name != NULL &&
		get_func_namespace(a->aggfnoid) == PG_CATALOG_NAMESPACE && strcmp(name, "count") == 0 &&
		!contain_vars_of_level((Node *) a, 1);
}

/* A tie between the inner and outer columns, using the inner type's grouping equality or its integer cross-type equivalent, in the collation the inner column groups by. */
bool
sift_agg_key_equality(Node *c, Var **in, Var **out)
{
	OpExpr	   *op = (OpExpr *) c;
	TypeCacheEntry *tc;
	Node	   *l,
			   *r;
	Oid			lt,
				rt;
	Var		   *lv,
			   *rv;

	if (!IsA(c, OpExpr) || list_length(op->args) != 2)
		return false;
	l = linitial(op->args);
	r = lsecond(op->args);
	if (!IsA(strip_relabel(l), Var) || !IsA(strip_relabel(r), Var))
		return false;
	lv = (Var *) strip_relabel(l);
	rv = (Var *) strip_relabel(r);
	*in = lv->varlevelsup == 0 ? lv : rv;
	*out = lv->varlevelsup == 0 ? rv : lv;
	if ((*in)->varlevelsup != 0 || (*in)->varno != 1 || (*in)->varattno <= 0 || (*out)->varlevelsup != 1 || (*out)->varattno <= 0 ||
		op->inputcollid != (*in)->varcollid || !op_strict(op->opno))
		return false;
	lt = exprType(l);
	rt = exprType(r);
	tc = lookup_type_cache(lv == *in ? lt : rt, TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_BTREE_OPFAMILY);
	if (!OidIsValid(tc->lt_opr))
		return false;
	if (lt == rt)
		return tc->eq_opr == op->opno;
	return ((lt == INT4OID && rt == INT8OID) || (lt == INT8OID && rt == INT4OID)) &&
		get_opfamily_member(tc->btree_opf, lt, rt, BTEqualStrategyNumber) == op->opno;
}

/* the query of one table as PostgreSQL 17 parses it, in place: no range table entry for its grouping (18 adds one for any GROUP BY), its columns the expressions they group by */
static Query *
ungrouped(Query *s)
{
#if PG_VERSION_NUM >= 180000
	if (s->hasGroupRTE && list_length(s->rtable) == 2 && llast_node(RangeTblEntry, s->rtable)->rtekind == RTE_GROUP)
	{
		s->targetList = (List *) sift_agg_ungroup_expr(s, (Node *) s->targetList);
		s->rtable = list_delete_last(s->rtable);
		s->hasGroupRTE = false;
	}
#endif
	return s;
}

/* a query of one table whose rows only its WHERE and GROUP BY pick, whose WHERE cannot raise (the rewrite reads every row of the table, the sub-select only the rows of the keys asked) */
bool
sift_agg_one_table(const Query *s)
{
	return s->commandType == CMD_SELECT && list_length(s->rtable) == 1 && rt_fetch(1, s->rtable)->rtekind == RTE_RELATION &&
		rt_fetch(1, s->rtable)->tablesample == NULL && list_length(s->jointree->fromlist) == 1 &&
		IsA(linitial(s->jointree->fromlist), RangeTblRef) && s->groupingSets == NIL && s->havingQual == NULL && !s->hasWindowFuncs && !s->hasTargetSRFs && !s->hasSubLinks &&
		s->distinctClause == NIL && s->limitCount == NULL && s->limitOffset == NULL && s->setOperations == NULL && s->cteList == NIL && s->rowMarks == NIL &&
		!contain_volatile_functions((Node *) s) && !agg_node_may_raise(s->jointree->quals);
}

/* every column of the select list is an aggregate that is NULL over no row, as the column of a left join is for an outer row without a group */
static bool
null_on_empty_tlist(const Query *s)
{
	foreach_node(TargetEntry, te, s->targetList)
		if (!IsA(te->expr, Aggref) || !null_on_empty((Aggref *) te->expr))
			return false;
	return true;
}

static bool
count_on_empty_tlist(const Query *s)
{
	const TargetEntry *te;

	return list_length(s->targetList) == 1 && !(te = linitial_node(TargetEntry, s->targetList))->resjunk &&
		IsA(te->expr, Aggref) && count_agg((const Aggref *) te->expr);
}

static Node *
empty_agg_mutator(Node *n, bool *ok)
{
	if (n == NULL || !*ok)
		return NULL;
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;

		if (null_on_empty(a))
			return (Node *) makeNullConst(a->aggtype, -1, a->aggcollid);
		if (count_agg(a))
			return (Node *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);
		*ok = false;
		return n;
	}
	return expression_tree_mutator(n, empty_agg_mutator, ok);
}

/* for an ungrouped aggregate subquery s, the constant value of each non-junk target entry on 0 rows (NULL when already NULL on LEFT JOIN); ok = false if any column cannot be evaluated */
static List *
lateral_empty_defaults(const Query *s, bool *ok, bool *any_nonnull)
{
	List	   *defs = NIL;

	*ok = true;
	*any_nonnull = false;
	foreach_node(TargetEntry, te, s->targetList)
	{
		Node	   *rep;
		Const	   *c;

		if (te->resjunk)
		{
			defs = lappend(defs, NULL);
			continue;
		}
		rep = empty_agg_mutator(copyObject((Node *) te->expr), ok);
		if (!*ok)
			return NIL;
		c = (Const *) eval_const_expressions(NULL, rep);
		if (!IsA(c, Const))
		{
			*ok = false;
			return NIL;
		}
		if (c->constisnull)
			defs = lappend(defs, NULL);
		else
		{
			defs = lappend(defs, c);
			*any_nonnull = true;
		}
	}
	return defs;
}

/* the WHERE of s split into the equalities that tie it to the query a level up and the rest, which reads only its table */
bool
sift_agg_split_ties(const Query *s, List **eqs, List **rest)
{
	*eqs = *rest = NIL;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) s->jointree->quals))
	{
		Var		   *in,
				   *out;

		if (sift_agg_key_equality(c, &in, &out))
			*eqs = lappend(*eqs, c);
		else if (contain_vars_of_level(c, 1))
			return false;
		else
			*rest = lappend(*rest, c);
	}
	return *eqs != NIL;
}

/* a sub-select of one column of a plain table, no aggregate, whose equalities hold a whole unique key of the table: an outer row has one row of it at most */
static bool
unique_lookup(const Query *s, List *eqs)
{
	const Oid	relid = rt_fetch(1, s->rtable)->relid;
	SiftAggKey *keys = palloc_array(SiftAggKey, list_length(eqs));

	if (s->hasAggs || contain_vars_of_level((Node *) s->targetList, 1) || get_rel_relkind(relid) != RELKIND_RELATION || has_subclass(relid))
		return false;
	foreach_node(OpExpr, eq, eqs)
	{
		Var		   *in,
				   *out;

		sift_agg_key_equality((Node *) eq, &in, &out);
		if (!agg_coll_det(eq->inputcollid))
			return false;
		keys[foreach_current_index(eq)] = (SiftAggKey) {.expr = (Node *) in,.opno = eq->opno,.collid = eq->inputcollid};
	}
	return sift_agg_unique_key(relid, 1, list_length(eqs), 0, keys);
}

static bool
topk_ties(const Query *s, List **eqs, List **rest)
{
	if (!sift_agg_split_ties(s, eqs, rest))
		return false;
	foreach_node(OpExpr, eq, *eqs)
	{
		Var		   *inner,
				   *outer;

		sift_agg_key_equality((Node *) eq, &inner, &outer);
		if (inner->vartype != INT2OID && inner->vartype != INT4OID && inner->vartype != INT8OID)
			return false;
	}
	return true;
}

/* a sub-select of one aggregate, a lookup by a unique key, or an EXISTS, over one table tied to the query by equalities */
static bool
decor_subselect(const SubLink *sl, List **eqs, List **rest, bool *lookup, bool *zero)
{
	Query	   *s = (Query *) sl->subselect;

	*lookup = false;
	*zero = false;
	if (sl->subLinkType == EXPR_SUBLINK && sift_agg_topk_limit(s, NULL) == 1 && count_nonjunk_tlist_entries(s->targetList) == 1)
		return topk_ties(s, eqs, rest);
	if (!sift_agg_one_table(s) || s->groupClause != NIL)
		return false;
	if (sl->subLinkType == EXISTS_SUBLINK)
		return !s->hasAggs && sift_agg_split_ties(s, eqs, rest);
	if (sl->subLinkType != EXPR_SUBLINK || list_length(s->targetList) != 1 || !sift_agg_split_ties(s, eqs, rest))
		return false;
	*lookup = unique_lookup(s, *eqs);
	if (*lookup)
		return true;
	if (agg_node_may_raise((Node *) s->targetList))
		return false;
	if (null_on_empty_tlist(s))
		return true;
	if (count_on_empty_tlist(s))
		return *zero = true;
	return false;
}

typedef struct WholeRowWalk
{
	Index		rti;
	Index		jrti;
	int			depth;
	bool		found;
} WholeRowWalk;

static bool
whole_row_walker(Node *n, WholeRowWalk *w)
{
	bool		r;

	if (n == NULL || w->found)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		w->found |= v->varlevelsup == w->depth &&
			(v->varno == w->rti || (w->jrti != 0 && v->varno == w->jrti)) && v->varattno <= 0;
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, whole_row_walker, w);
	w->depth++;
	r = query_tree_walker((Query *) n, whole_row_walker, w, 0);
	w->depth--;
	return r;
}

/* the sub-select of a LATERAL item of the query that is aggregates of one table tied to it by equalities: its groups, or one row of aggregates (a copy, ungrouped) */
static Query *
decor_lateral(const Query *q, Index lrti, Index jrti, const RangeTblEntry *rte, List **eqs, List **rest)
{
	Query	   *s;
	bool		ok,
				any_nonnull;

	if (rte->rtekind != RTE_SUBQUERY || !rte->lateral)
		return NULL;
	s = ungrouped(copyObject(rte->subquery));
	if (sift_agg_topk_limit(s, NULL) > 0 && sift_agg_rel_scannable(rt_fetch(1, s->rtable)->relid) && topk_ties(s, eqs, rest))
		return s;
	if (!sift_agg_one_table(s) || agg_node_may_raise((Node *) s->targetList) || !s->hasAggs ||
		contain_vars_of_level((Node *) s->targetList, 1) || !sift_agg_split_ties(s, eqs, rest))
		return NULL;
	if (s->groupClause == NIL)
	{
		(void) lateral_empty_defaults(s, &ok, &any_nonnull);
		if (!ok)
			return NULL;
		if (any_nonnull)
		{
			WholeRowWalk w = {.rti = lrti,.jrti = jrti,.depth = 0};

			query_tree_walker((Query *) q, whole_row_walker, &w, 0);
			if (w.found)
				return NULL;
		}
	}
	return s;
}

static RangeTblEntry *
join_entry(JoinType jointype)
{
	RangeTblEntry *j = makeNode(RangeTblEntry);

	j->rtekind = RTE_JOIN;
	j->jointype = jointype;
	j->eref = makeAlias("unnamed_join", NIL);
	j->inFromCl = true;
	return j;
}

/* the join of larg and rarg, a new range table entry */
static JoinExpr *
make_join(Query *q, JoinType jointype, Node *larg, Node *rarg)
{
	JoinExpr   *j = makeNode(JoinExpr);

	q->rtable = lappend(q->rtable, join_entry(jointype));
	j->jointype = jointype;
	j->larg = larg;
	j->rarg = rarg;
	j->rtindex = list_length(q->rtable);
	return j;
}

static RangeTblRef *
rt_ref(Index rti)
{
	RangeTblRef *r = makeNode(RangeTblRef);

	r->rtindex = rti;
	return r;
}

/*
 * g, of one table, without the ties in its WHERE and with their columns as the last of its select list, grouped by them unless they are a unique key (group), as entry rti of the
 * query; the equalities of the join to it. The columns of its select list are the names of the entry.
 */
static List *
group_by_ties(Query *g, RangeTblEntry *rte, Index rti, List *eqs, List *rest, bool group)
{
	List	   *names = NIL,
			   *on = NIL,
			   *junk = NIL;
	bool		unique = false;
	const int32	k = sift_agg_topk_limit(g, &unique);

	if (k > 0)
	{
		List	   *out = NIL;

		foreach_node(TargetEntry, te, g->targetList)
			if (te->resjunk)
				junk = lappend(junk, te);
			else
				out = lappend(out, te);
		g->targetList = out;
	}

	g->jointree->quals = (Node *) make_ands_explicit(rest);
	foreach_node(OpExpr, eq, eqs)
	{
		Var		   *in,
				   *out;
		const int	resno = list_length(g->targetList) + 1;
		bool		inner_left;
		Node	   *inner,
				   *outer;
		TargetEntry *key;
		Expr	   *v;

		sift_agg_key_equality((Node *) eq, &in, &out);
		inner_left = strip_relabel(linitial(eq->args)) == (Node *) in;
		inner = list_nth(eq->args, !inner_left);
		outer = copyObject((Node *) list_nth(eq->args, inner_left));
		IncrementVarSublevelsUp(outer, -1, 1);
		key = sift_agg_tlist_add(&g->targetList, (Expr *) copyObject(inner), psprintf("k%d", resno), false);
		if (group)
			g->groupClause = lappend(g->groupClause, sift_agg_add_sort_clause(key, list_concat_copy(g->targetList, junk), true));
		v = (Expr *) makeVarFromTargetEntry(rti, key);
		on = lappend(on, make_opclause(eq->opno, BOOLOID, false, inner_left ? v : (Expr *) outer,
									  inner_left ? (Expr *) outer : v, InvalidOid, eq->inputcollid));
	}
	foreach_node(TargetEntry, te, g->targetList)
		names = lappend(names, makeString(te->resname != NULL ? te->resname : psprintf("c%d", te->resno)));
	if (k > 0)
	{
		foreach_node(TargetEntry, te, junk)
		{
			te->resno = list_length(g->targetList) + 1;
			g->targetList = lappend(g->targetList, te);
		}
	}
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = k > 0 ? sift_agg_grouped_topk(g, k, unique) : g;
	rte->lateral = false;
	rte->eref = makeAlias(rte->alias != NULL ? rte->alias->aliasname : "sift_decor", names);
	rte->inFromCl = true;
	return on;
}

typedef struct Decor
{
	Query	   *q;
	bool		changed;
	bool		here;			/* a sub-select at this place may be rewritten: a flat level, its WHERE, the expressions it groups by, the inside of an aggregate */
	bool		in_where;		/* the WHERE, whose EXISTS PostgreSQL makes semi and anti joins of, which the scan has arms for */
	List	   *done;			/* the sub-selects rewritten (copies, as written) and their replacements, by turns: an equal one elsewhere is the same column */
} Decor;

static Node *
not_null(Expr *e)
{
	NullTest   *t = makeNode(NullTest);

	t->arg = e;
	t->nulltesttype = IS_NOT_NULL;
	t->location = -1;
	return (Node *) t;
}

/* the columns a lookup reads of its table, the select list of its sub-select, and the entry of the join their Vars read through */
typedef struct LookupCols
{
	List	   *vars;
	Index		rti;
	Bitmapset  *nulled;
} LookupCols;

static Node *
lookup_col(Node *n, LookupCols *c)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		int			at = 0;
		Var		   *r;

		while (!equal(list_nth(c->vars, at), v))
			at++;
		r = makeVar(c->rti, at + 1, v->vartype, v->vartypmod, v->varcollid, 0);
		r->varnullingrels = c->nulled;
		return (Node *) r;
	}
	return expression_tree_mutator(n, lookup_col, c);
}

/* the select list of the lookup g as the columns its expression reads, which the join makes NULL for an outer row with no row of the table as Vars (an expression would be a placeholder) */
static List *
lookup_vars(Query *g)
{
	List	   *vars = NIL;

	foreach_node(Var, v, pull_var_clause((Node *) g->targetList, 0))
		if (!list_member(vars, v))
			vars = lappend(vars, v);
	g->targetList = NIL;
	foreach_node(Var, v, vars)
		g->targetList = lappend(g->targetList, makeTargetEntry((Expr *) copyObject(v), list_length(g->targetList) + 1, psprintf("c%d", list_length(g->targetList) + 1), false));
	return vars;
}

/* the expression of a lookup over the columns of the join, NULL where the outer row has no row of the table (its key column is NULL there, the equality took no NULL) */
static Node *
lookup_expr(Expr *e, LookupCols *c, Var *key)
{
	Node	   *r = lookup_col((Node *) e, c);
	CaseWhen   *when;
	CaseExpr   *ce;

	if (IsA(r, Var))
		return r;
	when = makeNode(CaseWhen);
	when->expr = (Expr *) not_null((Expr *) key);
	when->result = (Expr *) r;
	ce = makeNode(CaseExpr);
	ce->casetype = exprType((Node *) e);
	ce->casecollid = exprCollation((Node *) e);
	ce->args = list_make1(when);
	ce->defresult = (Expr *) makeNullConst(ce->casetype, exprTypmod((Node *) e), ce->casecollid);
	ce->location = -1;
	return (Node *) ce;
}

static Node *
coalesce_const(Node *e, const Const *def)
{
	CoalesceExpr *ce = makeNode(CoalesceExpr);

	ce->coalescetype = def->consttype;
	ce->coalescecollid = def->constcollid;
	ce->args = list_make2(e, copyObject((Node *) def));
	ce->location = -1;
	return (Node *) ce;
}

/*
 * The sub-select grouped by the columns of its equalities (a lookup by a unique key: not grouped), and the LEFT JOIN of the query to it on them, around the join tree of the query: for an
 * aggregate its column (coalesced to 0 for count), for a lookup its expression, for an EXISTS whether the outer row has a group (the key of a group is not NULL, the equality took no NULL)
 */
static Node *
decorrelate(Decor *d, SubLink *sl, List *eqs, List *rest, bool lookup, bool zero)
{
	Query	   *q = d->q,
			   *g = (Query *) sl->subselect;
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	const Index rti = list_length(q->rtable) + 1;
	Expr	   *e = lookup ? linitial_node(TargetEntry, g->targetList)->expr : NULL;
	LookupCols	c = {.rti = rti};
	JoinExpr   *j;
	Var		   *col;

	if (sl->subLinkType == EXISTS_SUBLINK)
		g->targetList = NIL;
	if (lookup)
		c.vars = lookup_vars(g);
	rte->alias = makeAlias("sift_decor", NIL);
	q->rtable = lappend(q->rtable, rte);
	j = make_join(q, JOIN_LEFT, list_length(q->jointree->fromlist) == 1 ? linitial(q->jointree->fromlist) : (Node *) makeFromExpr(q->jointree->fromlist, NULL),
				  (Node *) rt_ref(rti));
	j->quals = (Node *) make_ands_explicit(group_by_ties(g, rte, rti, eqs, rest, !lookup));
	q->jointree->fromlist = list_make1(j);
	c.nulled = bms_make_singleton(j->rtindex);
	col = makeVarFromTargetEntry(rti, list_nth_node(TargetEntry, g->targetList, list_length(c.vars)));
	col->varnullingrels = c.nulled;
	d->changed = true;
	if (lookup)
		return lookup_expr(e, &c, col);
	if (zero)
	{
		Const	   *z = makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);

		return coalesce_const((Node *) col, z);
	}
	return sl->subLinkType == EXISTS_SUBLINK ? not_null((Expr *) col) : (Node *) col;
}

static Node *
decor_mutator(Node *n, Decor *d)
{
	List	   *eqs,
			   *rest;
	bool		lookup,
				zero;
	const bool	here = d->here;
	Node	   *r;

	if (n == NULL || IsA(n, Query))
		return n;
	for (int i = 0; IsA(n, SubLink) && i < list_length(d->done); i += 2)
		if (equal(n, list_nth(d->done, i)))
			return copyObject(list_nth(d->done, i + 1));
	if (IsA(n, SubLink) && d->here && !(d->in_where && ((SubLink *) n)->subLinkType == EXISTS_SUBLINK) && decor_subselect((SubLink *) n, &eqs, &rest, &lookup, &zero))
	{
		d->done = lappend(d->done, copyObject(n));
		r = decorrelate(d, (SubLink *) n, eqs, rest, lookup, zero);
		d->done = lappend(d->done, r);
		return r;
	}
	d->here |= IsA(n, Aggref);
	r = expression_tree_mutator(n, decor_mutator, d);
	d->here = here;
	return r;
}

/* a level of the statement whose rows are those of its FROM list: no aggregate, grouping, window, set-returning function or set operation */
static bool
flat_level(const Query *q)
{
	return !q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && !q->hasWindowFuncs && !q->hasTargetSRFs && q->setOperations == NULL && q->jointree->fromlist != NIL;
}

static Node *
decor_at(Decor *d, Node *n, bool here)
{
	d->here = here;
	return decor_mutator(n, d);
}

/*
 * The sub-selects of a level whose rows are those of its FROM list, or of a plain GROUP BY: those of its WHERE and of the expressions it groups by, which read the rows before they are
 * grouped, and those inside its aggregates; a column outside an aggregate of a grouped level is one only when it is a key, so a sub-select there is replaced only by the key it equals
 */
static bool
decorrelate_level(Query *q)
{
	Decor		d = {.q = q};

	List	  **ge;

	if (!q->hasSubLinks || q->jointree->fromlist == NIL || q->groupingSets != NIL || q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations != NULL)
		return false;
	ge = sift_agg_group_exprs(q);
	if (ge != NULL)
		*ge = (List *) decor_at(&d, (Node *) *ge, true);
	foreach_node(TargetEntry, te, q->targetList)
		if (get_sortgroupref_clause_noerr(te->ressortgroupref, q->groupClause) != NULL)
			te->expr = (Expr *) decor_at(&d, (Node *) te->expr, true);
	d.in_where = true;
	q->jointree->quals = decor_at(&d, q->jointree->quals, true);
	d.in_where = false;
	q->havingQual = decor_at(&d, q->havingQual, false);
	q->targetList = (List *) decor_at(&d, (Node *) q->targetList, flat_level(q));
	return d.changed;
}

typedef struct AddNullCtx
{
	Index		rti;
	Bitmapset  *added;
	int			depth;
} AddNullCtx;

static Node *
add_null_mutator(Node *n, AddNullCtx *c)
{
	Node	   *r;

	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		if (v->varlevelsup == c->depth && v->varno == c->rti)
			v->varnullingrels = bms_union(v->varnullingrels, c->added);
		return (Node *) v;
	}
	if (!IsA(n, Query))
		return expression_tree_mutator(n, add_null_mutator, c);
	c->depth++;
	r = (Node *) query_tree_mutator((Query *) n, add_null_mutator, c, 0);
	c->depth--;
	return r;
}

void
sift_agg_add_nulling_relids(Query *q, Index target_rti, Bitmapset *added)
{
	AddNullCtx	c = {.rti = target_rti,.added = added,.depth = 0};

	query_tree_mutator(q, add_null_mutator, &c, QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES);
}

typedef struct WrapCols
{
	Index		lrti;
	List	   *defs;
	const List *tlist;
	const Var  *pres_key;
	int			depth;
} WrapCols;

static Node *
null_default_case(const Var *v, const Var *pres_key, const Const *def)
{
	NullTest   *nt = makeNode(NullTest);
	Var		   *kv = copyObject((Var *) pres_key);
	CaseWhen   *cw = makeNode(CaseWhen);
	CaseExpr   *ce = makeNode(CaseExpr);

	kv->varlevelsup = v->varlevelsup;
	kv->varnullingrels = bms_copy(v->varnullingrels);
	nt->arg = (Expr *) kv;
	nt->nulltesttype = IS_NULL;
	nt->location = -1;
	cw->expr = (Expr *) nt;
	cw->result = copyObject((Expr *) def);
	ce->casetype = v->vartype;
	ce->casecollid = v->varcollid;
	ce->args = list_make1(cw);
	ce->defresult = copyObject((Expr *) v);
	ce->location = -1;
	return (Node *) ce;
}

static Node *
wrap_lateral_mutator(Node *n, WrapCols *wc)
{
	Node	   *r;

	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == wc->depth && v->varno == wc->lrti && v->varattno >= 1 && v->varattno <= (AttrNumber) list_length(wc->defs))
		{
			const Const *def = (const Const *) list_nth(wc->defs, v->varattno - 1);

			if (def != NULL)
			{
				const TargetEntry *te = list_nth_node(TargetEntry, wc->tlist, v->varattno - 1);

				if (IsA(te->expr, Aggref) && count_agg((const Aggref *) te->expr))
					return coalesce_const(copyObject(n), def);
				return null_default_case(v, wc->pres_key, def);
			}
		}
		return n;
	}
	if (!IsA(n, Query))
		return expression_tree_mutator(n, wrap_lateral_mutator, wc);
	wc->depth++;
	r = (Node *) query_tree_mutator((Query *) n, wrap_lateral_mutator, wc, 0);
	wc->depth--;
	return r;
}

static bool
decor_from_level(const Query *q)
{
	return q->commandType == CMD_SELECT && q->rowMarks == NIL && q->setOperations == NULL &&
		!q->hasWindowFuncs && !q->hasTargetSRFs && !q->hasDistinctOn && q->jointree->fromlist != NIL;
}

static bool
on_true_const(const Node *quals)
{
	const Const *c = (const Const *) quals;

	return c == NULL || (IsA(c, Const) && !c->constisnull && DatumGetBool(c->constvalue));
}

/* a decorrelatable LATERAL item in jt, `x, LATERAL (..)` or `x [LEFT] JOIN LATERAL (..) ON true`, walking down larg of INNER/LEFT joins */
static Index
lateral_in_tree(const Query *q, Node *jt, JoinExpr **j, List **eqs, List **rest, Query **g)
{
	JoinExpr   *cur;
	Index		lrti;

	if (IsA(jt, RangeTblRef))
	{
		if (list_length(q->jointree->fromlist) <= 1)
			return 0;
		lrti = ((const RangeTblRef *) jt)->rtindex;
		if ((*g = decor_lateral(q, lrti, 0, rt_fetch(lrti, q->rtable), eqs, rest)) == NULL)
			return 0;
		*j = NULL;
		return lrti;
	}
	if (!IsA(jt, JoinExpr))
		return 0;
	cur = (JoinExpr *) jt;
	if ((cur->jointype == JOIN_INNER || cur->jointype == JOIN_LEFT) && IsA(cur->rarg, RangeTblRef) && on_true_const(cur->quals))
	{
		lrti = ((const RangeTblRef *) cur->rarg)->rtindex;
		if ((*g = decor_lateral(q, lrti, cur->rtindex, rt_fetch(lrti, q->rtable), eqs, rest)) != NULL)
		{
			*j = cur;
			return lrti;
		}
	}
	if (cur->jointype == JOIN_INNER || cur->jointype == JOIN_LEFT)
		return lateral_in_tree(q, cur->larg, j, eqs, rest, g);
	return 0;
}

static JoinExpr *
find_join_for_rti(Node *jt, Index rti)
{
	JoinExpr   *j;
	JoinExpr   *found;

	if (jt == NULL)
		return NULL;
	if (IsA(jt, FromExpr))
	{
		foreach_ptr(Node, item, ((const FromExpr *) jt)->fromlist)
			if ((found = find_join_for_rti(item, rti)) != NULL)
				return found;
		return NULL;
	}
	if (!IsA(jt, JoinExpr))
		return NULL;
	j = (JoinExpr *) jt;
	if (IsA(j->rarg, RangeTblRef) && ((const RangeTblRef *) j->rarg)->rtindex == rti)
		return j;
	if ((found = find_join_for_rti(j->larg, rti)) != NULL)
		return found;
	return find_join_for_rti(j->rarg, rti);
}

/*
 * The lateral sub-select g tied to the query by eqs becomes g grouped by the tied columns as well, joined to the rest of the FROM list on the ties: an inner join keeps it for its groups; one row
 * of aggregates of every outer row is a left join, whose columns the conditions and the select list above it read as nulled by it (and count/non-null-on-empty columns wrapped with defaults)
 */
static void
decorrelate_lateral(Query *q, Index lrti, JoinExpr *j, Query *g, List *eqs, List *rest)
{
	List	   *defs = NIL,
			   *orig_tlist = NIL,
			   *on;
	int			orig_len;
	bool		ok = false,
				any_nonnull = false;

	if (g->groupClause == NIL && g->limitCount == NULL && g->hasAggs)
		defs = lateral_empty_defaults(g, &ok, &any_nonnull);
	if (j == NULL)
	{
		j = make_join(q, JOIN_INNER, list_length(q->jointree->fromlist) == 2 ? linitial(q->jointree->fromlist) :
					  (Node *) makeFromExpr(list_delete_last(list_copy(q->jointree->fromlist)), NULL), (Node *) rt_ref(lrti));
		q->jointree->fromlist = list_make1(j);
	}
	if (g->groupClause == NIL && g->limitCount == NULL && j->jointype != JOIN_LEFT)
	{
		Relids		nulled = bms_make_singleton(j->rtindex);
		RangeTblEntry *jrte = rt_fetch(j->rtindex, q->rtable);

		j->jointype = jrte->jointype = JOIN_LEFT;
		sift_agg_add_nulling_relids(q, lrti, nulled);
		j = find_join_for_rti((Node *) q->jointree, lrti);
	}
	orig_len = list_length(g->targetList);
	if (ok && any_nonnull)
		orig_tlist = list_copy(g->targetList);
	on = group_by_ties(g, rt_fetch(lrti, q->rtable), lrti, eqs, rest, true);
	j->quals = (Node *) make_ands_explicit(on);
	if (ok && any_nonnull)
	{
		Var		   *pres_key = makeVarFromTargetEntry(lrti, list_nth_node(TargetEntry, g->targetList, orig_len));
		WrapCols	wc = {.lrti = lrti,.defs = defs,.tlist = orig_tlist,.pres_key = pres_key,.depth = 0};

		query_tree_mutator(q, wrap_lateral_mutator, &wc, QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES);
	}
}

static bool
decorrelate_from(Query *q)
{
	JoinExpr   *j;
	Index		lrti;
	List	   *eqs,
			   *rest;
	Query	   *g;

	if (!decor_from_level(q) || q->jointree->fromlist == NIL ||
		(lrti = lateral_in_tree(q, llast(q->jointree->fromlist), &j, &eqs, &rest, &g)) == 0)
		return false;
	decorrelate_lateral(q, lrti, j, g, eqs, rest);
	return true;
}

bool
sift_agg_flat_decorrelate(Query *q)
{
	bool		from;

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL)
		return false;
	from = decorrelate_from(q);
	return decorrelate_level(q) || from;
}
