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
 *   grouped by its groups and k: an inner join keeps the groups of the outer row, and one row of aggregates for every outer row is a LEFT JOIN, as above;
 * - `count(*) FROM parent p WHERE EXISTS (SELECT .. FROM child c WHERE c.fk = p.key AND q)`, p.key unique and an integer, counts the keys of the children that have a parent: the
 *   scan reads the child alone, `count(DISTINCT c.fk) .. WHERE q AND EXISTS (the parent of c.fk)`, which a connected index answers from its found flag and an index of the parent from
 *   its rows as a lookup, where the plan as written reads the child for every parent or loads its rows into a semi table. A NULL key matches no row either way. NOT EXISTS is the
 *   parents the conditions keep less those keys.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "catalog/namespace.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"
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

/* EXISTS of a sub-select the planner pulls up as a semi join: any other is a sub-plan run for each row in WHERE */
static bool
semi_subselect(const Query *q)
{
	return !q->hasAggs && !q->hasWindowFuncs && !q->hasTargetSRFs && q->groupClause == NIL && q->havingQual == NULL && q->limitCount == NULL && q->limitOffset == NULL &&
		q->setOperations == NULL && q->cteList == NIL;
}

/* the expression without the relabels that keep its collation: another cast of it is a function of the key that the rows of a group may not agree on */
static Node *
strip_key(Node *n)
{
	while (IsA(n, RelabelType) && ((RelabelType *) n)->resultcollid == exprCollation((Node *) ((RelabelType *) n)->arg))
		n = (Node *) ((RelabelType *) n)->arg;
	return n;
}

/* the grouping clause of the key that is the column v (the key as it is or relabeled) */
static SortGroupClause *
key_clause(Query *q, const Var *v)
{
	foreach_node(SortGroupClause, sgc, q->groupClause)
	{
		Node	   *e = strip_key(sift_agg_ungroup_expr(q, get_sortgroupclause_expr(sgc, q->targetList)));

		if (IsA(e, Var) && ((Var *) e)->varno == v->varno && ((Var *) e)->varattno == v->varattno)
			return sgc;
	}
	return NULL;
}

/* is op an equality the rows of a group agree by on the key column v: one of the family of the key's, in the key's collation (citext's, not text's) */
static bool
group_equality(Query *q, const OpExpr *op, const Var *v)
{
	SortGroupClause *sgc = key_clause(q, v);

	return sgc != NULL && equality_ops_are_compatible(op->opno, sgc->eqop) && op->inputcollid == v->varcollid;
}

/* are the rows of a group of the key column v alike in every function of it: its equality is image equality (an int, a text of a deterministic collation; not a numeric's scale) */
static bool
image_key(Query *q, const Var *v)
{
	TypeCacheEntry *tc = lookup_type_cache(v->vartype, TYPECACHE_BTREE_OPFAMILY);
	Oid			proc;

	if (key_clause(q, v) == NULL || !OidIsValid(tc->btree_opf))
		return false;
	proc = get_opfamily_proc(tc->btree_opf, tc->btree_opintype, tc->btree_opintype, BTEQUALIMAGE_PROC);
	return OidIsValid(proc) && DatumGetBool(OidFunctionCall1Coll(proc, v->varcollid, ObjectIdGetDatum(tc->btree_opintype)));
}

typedef struct KeyReads
{
	Query	   *q;
	int			depth;			/* how far the walk is below the query */
} KeyReads;

/* does the sub-select read the query other than as a key alike in every row of a group, or as an operand of an equality of a key: a function of a numeric key (its scale) is not */
static bool
reads_beyond_keys(Node *n, KeyReads *k)
{
	bool		r;

	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((Var *) n)->varlevelsup == k->depth && !image_key(k->q, (Var *) n);
	if (IsA(n, OpExpr))
	{
		foreach_ptr(Node, a, ((OpExpr *) n)->args)
		{
			Node	   *key = strip_key(a);

			if (!(IsA(key, Var) && ((Var *) key)->varlevelsup == k->depth && group_equality(k->q, (OpExpr *) n, (Var *) key)) && reads_beyond_keys(a, k))
				return true;
		}
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, reads_beyond_keys, k);
	k->depth++;
	r = query_tree_walker((Query *) n, reads_beyond_keys, k, 0);
	k->depth--;
	return r;
}

/*
 * `column IN (sub-select)` by the equality of the column's key, the column as it is, and a sub-select that does not read the query, or EXISTS of a semi join that reads the query
 * only through equalities of its keys; no aggregate of this query and nothing volatile. NOT IN, NOT EXISTS and an expression of the key stay on the groups, where the rows form
 * would test every row.
 */
static bool
row_condition(Query *q, Node *c)
{
	SubLink    *sl = (SubLink *) c;
	OpExpr	   *op = (OpExpr *) sl->testexpr;
	KeyReads	k = {q, 0};
	Node	   *key;

	if (!IsA(c, SubLink) || contain_aggs_of_level(c, 0) || contain_volatile_functions(c))
		return false;
	if (sl->subLinkType == EXISTS_SUBLINK)
		return semi_subselect(castNode(Query, sl->subselect)) && !reads_beyond_keys(sift_agg_ungroup_expr(q, c), &k);
	if (sl->subLinkType != ANY_SUBLINK || !IsA(op, OpExpr) || contain_vars_of_level(sl->subselect, 1))
		return false;
	key = strip_key(sift_agg_ungroup_expr(q, linitial(op->args)));
	return IsA(key, Var) && group_equality(q, op, (Var *) key);
}

/* the conditions of the rows of the HAVING moved to WHERE (apply), or whether there is one */
static bool
having_to_where(Query *q, bool apply)
{
	List	   *keep = NIL,
			   *rows = NIL;

	if (q->commandType != CMD_SELECT || q->havingQual == NULL || !q->hasSubLinks || q->groupClause == NIL || q->groupingSets != NIL)
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) q->havingQual))
	{
		if (row_condition(q, c))
			rows = lappend(rows, apply ? sift_agg_ungroup_expr(q, c) : c);
		else
			keep = lappend(keep, c);
	}
	if (rows == NIL || !apply)
		return rows != NIL;
	q->havingQual = keep == NIL ? NULL : (Node *) make_ands_explicit(keep);
	q->jointree->quals = (Node *) make_ands_explicit(list_concat(make_ands_implicit((Expr *) q->jointree->quals), rows));
	return true;
}

/*
 * A condition of the WHERE that PostgreSQL runs as a sub-plan for each row and that reads the query only as keys alike in every row of a group (a scalar sub-select of the key): it
 * holds for every row of a group or for none, so it is tested once for each group. A top-level EXISTS or IN stays a condition of the rows: the planner makes a join of it.
 */
static bool
group_condition(Query *q, Node *c)
{
	KeyReads	k = {q, 0};
	const Node *test = is_notclause(c) ? (Node *) get_notclausearg((Expr *) c) : c;

	return !IsA(test, SubLink) && checkExprHasSubLink(c) && contain_vars_of_level(c, 0) && !contain_volatile_functions(c) && !reads_beyond_keys(c, &k);
}

/* the conditions of the groups of the WHERE moved to HAVING (apply), or whether there is one */
static bool
where_to_having(Query *q, bool apply)
{
	List	   *keep = NIL,
			   *groups = NIL;

	if (q->commandType != CMD_SELECT || q->jointree->quals == NULL || !q->hasSubLinks || q->groupClause == NIL || q->groupingSets != NIL)
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) q->jointree->quals))
	{
		if (group_condition(q, c))
			groups = lappend(groups, c);
		else
			keep = lappend(keep, c);
	}
	if (groups == NIL || !apply)
		return groups != NIL;
	q->jointree->quals = keep == NIL ? NULL : (Node *) make_ands_explicit(keep);
	q->havingQual = (Node *) make_ands_explicit(list_concat(make_ands_implicit((Expr *) q->havingQual), groups));
	return true;
}

/* at every level of the statement; with apply false the walk stops at the first */
static bool
having_walker(Node *n, bool *apply)
{
	bool		found;

	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, having_walker, apply);
	found = having_to_where((Query *) n, *apply);
	found |= where_to_having((Query *) n, *apply);
	return query_tree_walker((Query *) n, having_walker, apply, 0) || (found && !*apply);
}

typedef struct Reads
{
	Index		rti;			/* the sub-select's entry */
	Index		jrti;			/* the join's entry (0: none); around: the entries of the joins around it, whose aliases hold the sub-select's columns */
	Bitmapset  *around;
	int			level;
	bool		found;
} Reads;

static bool
reads_walker(Node *n, Reads *c)
{
	bool		r;

	if (n == NULL || c->found)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) n;

		c->found = v->varlevelsup == c->level && (v->varno == c->rti || (c->jrti != 0 && v->varno == c->jrti) || bms_is_member(v->varno, c->around));
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, reads_walker, c);
	c->level++;
	r = query_tree_walker((Query *) n, reads_walker, c, QTW_IGNORE_JOINALIASES);
	c->level--;
	return r;
}

/* does anything of the query but the join's own condition read the sub-select, or a join around it; the range table too: a later lateral sub-select reads it from its own entry */
static bool
is_read(Query *q, JoinExpr *j, Index rti, Bitmapset *around)
{
	Reads		c = {rti, j->rtindex, around, 0, false};
	Node	   *quals = j->quals;

	j->quals = NULL;
	query_tree_walker(q, reads_walker, &c, QTW_IGNORE_JOINALIASES);
	j->quals = quals;
	return c.found;
}

bool
sift_agg_one_row_query(Query *sq)
{
	Const	   *limit;

	if (sq->commandType != CMD_SELECT || sq->limitOption != LIMIT_OPTION_COUNT || sq->limitCount == NULL || sq->rowMarks != NIL || sq->hasModifyingCTE ||
		contain_volatile_functions((Node *) sq))
		return false;
	limit = (Const *) eval_const_expressions(NULL, sq->limitCount);
	return IsA(limit, Const) && !limit->constisnull && limit->consttype == INT8OID && DatumGetInt64(limit->constvalue) == 1;
}

/* the joins of jt with an unread one-row lateral dropped, when nothing of it can raise or has an effect: the normal plan runs its sub-select and ON condition for each left row */
static Node *
drop_in(Query *q, Node *jt, Bitmapset *around)
{
	JoinExpr   *j = (JoinExpr *) jt;
	Bitmapset  *inner;
	RangeTblEntry *rte;

	if (IsA(jt, FromExpr))
	{
		ListCell   *lc;

		foreach(lc, ((FromExpr *) jt)->fromlist)
			lfirst(lc) = drop_in(q, lfirst(lc), around);
		return jt;
	}
	if (!IsA(jt, JoinExpr))
		return jt;
	inner = j->rtindex != 0 ? bms_add_member(bms_copy(around), j->rtindex) : around;
	j->larg = drop_in(q, j->larg, inner);
	j->rarg = drop_in(q, j->rarg, inner);
	if (j->jointype != JOIN_LEFT || !IsA(j->rarg, RangeTblRef))
		return jt;
	rte = rt_fetch(((RangeTblRef *) j->rarg)->rtindex, q->rtable);
	if (rte->rtekind != RTE_SUBQUERY || !sift_agg_one_row_query(rte->subquery) || contain_volatile_functions(j->quals) || agg_node_may_raise(j->quals) ||
		agg_node_may_raise((Node *) rte->subquery) || is_read(q, j, ((RangeTblRef *) j->rarg)->rtindex, around))
		return jt;
	/* the planner counts the outer joins of the range table and expects each in the join tree */
	if (j->rtindex != 0)
		rt_fetch(j->rtindex, q->rtable)->jointype = JOIN_INNER;
	return j->larg;
}

static void drop_level(Query *q);

static bool
drop_sublinks(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		drop_level((Query *) n);
		return false;
	}
	return expression_tree_walker(n, drop_sublinks, cx);
}

/* the arms of a set operation stay alike (the two-level scan joins arms of one shape), and so do a security_barrier view and a statement that locks rows */
static void
drop_level(Query *q)
{
	if (q->commandType != CMD_SELECT || q->rowMarks != NIL)
		return;
	foreach_node(CommonTableExpr, cte, q->cteList)
		drop_level(castNode(Query, cte->ctequery));
	if (q->setOperations == NULL)
		foreach_node(RangeTblEntry, rte, q->rtable)
			if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier)
				drop_level(rte->subquery);
	if (q->hasSubLinks)
		query_tree_walker(q, drop_sublinks, NULL, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
	q->jointree = (FromExpr *) drop_in(q, (Node *) q->jointree, NULL);
}

void
sift_agg_drop_unused_laterals(Query *q)
{
	drop_level(q);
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

/* `table.column = outer column` of one type, by the equality that groups the type, which has an ordering (the GROUP BY of the rewrite takes its sort operator) */
static bool
key_equality(Node *c, Var **in, Var **out)
{
	OpExpr	   *op = (OpExpr *) c;
	TypeCacheEntry *tc;
	Var		   *l,
			   *r;

	if (!IsA(c, OpExpr) || list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !IsA(lsecond(op->args), Var))
		return false;
	l = linitial(op->args);
	r = lsecond(op->args);
	*in = l->varlevelsup == 0 ? l : r;
	*out = l->varlevelsup == 0 ? r : l;
	if ((*in)->varlevelsup != 0 || (*in)->varno != 1 || (*in)->varattno <= 0 || (*out)->varlevelsup != 1 || (*out)->varattno <= 0 || (*in)->vartype != (*out)->vartype)
		return false;
	tc = lookup_type_cache((*in)->vartype, TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR);
	return tc->eq_opr == op->opno && OidIsValid(tc->lt_opr);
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
static bool
one_table(const Query *s)
{
	return s->commandType == CMD_SELECT && list_length(s->rtable) == 1 && rt_fetch(1, s->rtable)->rtekind == RTE_RELATION && list_length(s->jointree->fromlist) == 1 &&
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

/* the WHERE of s split into the equalities that tie it to the query a level up and the rest, which reads only its table */
static bool
split_ties(const Query *s, List **eqs, List **rest)
{
	*eqs = *rest = NIL;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) s->jointree->quals))
	{
		Var		   *in,
				   *out;

		if (key_equality(c, &in, &out))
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
	int		   *atts = palloc_array(int, list_length(eqs));

	if (s->hasAggs || contain_vars_of_level((Node *) s->targetList, 1) || get_rel_relkind(relid) != RELKIND_RELATION || has_subclass(relid))
		return false;
	foreach_node(OpExpr, eq, eqs)
	{
		Var		   *in,
				   *out;

		key_equality((Node *) eq, &in, &out);
		atts[foreach_current_index(eq)] = in->varattno;
	}
	return sift_v6_unique_key(relid, list_length(eqs), 0, atts, NULL);
}

/* a sub-select of one aggregate, a lookup by a unique key, or an EXISTS, over one table tied to the query by equalities */
static bool
decor_subselect(const SubLink *sl, List **eqs, List **rest, bool *lookup)
{
	Query	   *s = (Query *) sl->subselect;

	*lookup = false;
	if (!one_table(s) || s->groupClause != NIL)
		return false;
	if (sl->subLinkType == EXISTS_SUBLINK)
		return !s->hasAggs && split_ties(s, eqs, rest);
	if (sl->subLinkType != EXPR_SUBLINK || list_length(s->targetList) != 1 || !split_ties(s, eqs, rest))
		return false;
	*lookup = unique_lookup(s, *eqs);
	return *lookup || (null_on_empty_tlist(s) && !agg_node_may_raise((Node *) s->targetList));
}

/* the sub-select of a LATERAL item of the query that is aggregates of one table tied to it by equalities: its groups, or one row of aggregates that are NULL over no row (a copy, ungrouped) */
static Query *
decor_lateral(const RangeTblEntry *rte, List **eqs, List **rest)
{
	Query	   *s;

	if (rte->rtekind != RTE_SUBQUERY || !rte->lateral)
		return NULL;
	s = ungrouped(copyObject(rte->subquery));
	if (!one_table(s) || agg_node_may_raise((Node *) s->targetList) || !s->hasAggs || (s->groupClause == NIL && !null_on_empty_tlist(s)) || contain_vars_of_level((Node *) s->targetList, 1) || !split_ties(s, eqs, rest))
		return NULL;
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
			   *on = NIL;

	g->jointree->quals = (Node *) make_ands_explicit(rest);
	foreach_node(OpExpr, eq, eqs)
	{
		Var		   *in,
				   *out;
		SortGroupClause *sgc = group ? makeNode(SortGroupClause) : NULL;
		const int	resno = list_length(g->targetList) + 1;
		TargetEntry *key;

		key_equality((Node *) eq, &in, &out);
		out = copyObject(out);
		out->varlevelsup = 0;
		key = makeTargetEntry((Expr *) copyObject(in), resno, psprintf("k%d", resno), false);
		g->targetList = lappend(g->targetList, key);
		if (group)
		{
			get_sort_group_operators(in->vartype, true, true, false, &sgc->sortop, &sgc->eqop, NULL, &sgc->hashable);
			sgc->tleSortGroupRef = key->ressortgroupref = resno;
			g->groupClause = lappend(g->groupClause, sgc);
		}
		on = lappend(on, make_opclause(eq->opno, BOOLOID, false, (Expr *) makeVar(rti, resno, in->vartype, in->vartypmod, in->varcollid, 0), (Expr *) out, InvalidOid,
									   eq->inputcollid));
	}
	foreach_node(TargetEntry, te, g->targetList)
		names = lappend(names, makeString(te->resname != NULL ? te->resname : psprintf("c%d", te->resno)));
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = g;
	rte->lateral = false;
	rte->eref = makeAlias(rte->alias != NULL ? rte->alias->aliasname : "sift_decor", names);
	rte->inFromCl = true;
	return on;
}

typedef struct Decor
{
	Query	   *q;
	bool		apply;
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

/*
 * The sub-select grouped by the columns of its equalities (a lookup by a unique key: not grouped), and the LEFT JOIN of the query to it on them, around the join tree of the query: for an
 * aggregate its column, for a lookup its expression, for an EXISTS whether the outer row has a group (the key of a group is not NULL, the equality took no NULL)
 */
static Node *
decorrelate(Decor *d, SubLink *sl, List *eqs, List *rest, bool lookup)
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
	return sl->subLinkType == EXISTS_SUBLINK ? not_null((Expr *) col) : (Node *) col;
}

static Node *
decor_mutator(Node *n, Decor *d)
{
	List	   *eqs,
			   *rest;
	bool		lookup;
	const bool	here = d->here;
	Node	   *r;

	if (n == NULL || IsA(n, Query))
		return n;
	for (int i = 0; IsA(n, SubLink) && i < list_length(d->done); i += 2)
		if (equal(n, list_nth(d->done, i)))
			return copyObject(list_nth(d->done, i + 1));
	if (IsA(n, SubLink) && d->here && !(d->in_where && ((SubLink *) n)->subLinkType == EXISTS_SUBLINK) && decor_subselect((SubLink *) n, &eqs, &rest, &lookup))
	{
		if (!d->apply)
			return d->changed = true, n;
		d->done = lappend(d->done, copyObject(n));
		r = decorrelate(d, (SubLink *) n, eqs, rest, lookup);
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
	Node	   *r;

	d->here = here;
	r = decor_mutator(n, d);
	return d->apply ? r : n;
}

/*
 * The sub-selects of a level whose rows are those of its FROM list, or of a plain GROUP BY: those of its WHERE and of the expressions it groups by, which read the rows before they are
 * grouped, and those inside its aggregates; a column outside an aggregate of a grouped level is one only when it is a key, so a sub-select there is replaced only by the key it equals
 */
static bool
decorrelate_level(Query *q, bool apply)
{
	Decor		d = {.q = q,.apply = apply};

	if (!q->hasSubLinks || q->jointree->fromlist == NIL || q->groupingSets != NIL || q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations != NULL)
		return false;
#if PG_VERSION_NUM >= 180000
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_GROUP)
			rte->groupexprs = (List *) decor_at(&d, (Node *) rte->groupexprs, true);
#endif
	foreach_node(TargetEntry, te, q->targetList)
		if (get_sortgroupref_clause_noerr(te->ressortgroupref, q->groupClause) != NULL)
			te->expr = (Expr *) decor_at(&d, (Node *) te->expr, true);
	d.in_where = true;
	q->jointree->quals = decor_at(&d, q->jointree->quals, true);
	d.in_where = false;
	q->targetList = (List *) decor_at(&d, (Node *) q->targetList, flat_level(q));
	return d.changed;
}

/* the join of the query whose right side is its last FROM item, `x, LATERAL (..)` (NULL: the comma form) or `x [LEFT] JOIN LATERAL (..) ON true`; 0: none */
static Index
lateral_item(const Query *q, JoinExpr **j)
{
	Node	   *last = llast(q->jointree->fromlist);

	*j = NULL;
	if (IsA(last, RangeTblRef))
		return list_length(q->jointree->fromlist) > 1 ? ((RangeTblRef *) last)->rtindex : 0;
	*j = (JoinExpr *) last;
	if (list_length(q->jointree->fromlist) != 1 || !IsA(last, JoinExpr) || ((*j)->jointype != JOIN_INNER && (*j)->jointype != JOIN_LEFT) || !IsA((*j)->rarg, RangeTblRef) ||
		((*j)->quals != NULL && !(IsA((*j)->quals, Const) && DatumGetBool(((Const *) (*j)->quals)->constvalue) && !((Const *) (*j)->quals)->constisnull)))
		return 0;
	return ((RangeTblRef *) (*j)->rarg)->rtindex;
}

/*
 * The lateral sub-select g tied to the query by eqs becomes g grouped by the tied columns as well, joined to the rest of the FROM list on the ties: an inner join keeps it for its groups; one row
 * of aggregates of every outer row is a left join, whose columns the conditions and the select list above it read as nulled by it
 */
static void
decorrelate_lateral(Query *q, Index lrti, JoinExpr *j, Query *g, List *eqs, List *rest)
{
	if (j == NULL)
	{
		j = make_join(q, JOIN_INNER, list_length(q->jointree->fromlist) == 2 ? linitial(q->jointree->fromlist) :
					  (Node *) makeFromExpr(list_delete_last(list_copy(q->jointree->fromlist)), NULL), (Node *) rt_ref(lrti));
		q->jointree->fromlist = list_make1(j);
	}
	if (g->groupClause == NIL && j->jointype != JOIN_LEFT)
	{
		const Bitmapset *l = bms_make_singleton(lrti),
				   *nulled = bms_make_singleton(j->rtindex);
		RangeTblEntry *jrte = rt_fetch(j->rtindex, q->rtable);

		q->targetList = (List *) add_nulling_relids((Node *) q->targetList, l, nulled);
		q->jointree->quals = add_nulling_relids(q->jointree->quals, l, nulled);
		jrte->joinaliasvars = (List *) add_nulling_relids((Node *) jrte->joinaliasvars, l, nulled);
		j->jointype = jrte->jointype = JOIN_LEFT;
	}
	j->quals = (Node *) make_ands_explicit(group_by_ties(g, rt_fetch(lrti, q->rtable), lrti, eqs, rest, true));
}

static bool
decorrelate_from(Query *q, bool apply)
{
	JoinExpr   *j;
	Index		lrti;
	List	   *eqs,
			   *rest;
	Query	   *g;

	if (!flat_level(q) || (lrti = lateral_item(q, &j)) == 0 || (g = decor_lateral(rt_fetch(lrti, q->rtable), &eqs, &rest)) == NULL)
		return false;
	if (apply)
		decorrelate_lateral(q, lrti, j, g, eqs, rest);
	return true;
}

/* the statement `SELECT count(*) FROM parent WHERE [NOT] EXISTS (<child tied by its key>) AND <the parent's conditions>` */
typedef struct Invert
{
	TargetEntry *count;			/* count(*), the one column of the statement */
	Query	   *sub;			/* the child's sub-select */
	OpExpr	   *eq;				/* child.fk = parent.key */
	Var		   *ckey;
	Var		   *pkey;
	List	   *crest;			/* the child's other conditions */
	List	   *prest;			/* the parent's conditions */
	bool		not;
} Invert;

/* count(*) alone: its entry */
static TargetEntry *
counts_rows(const Query *q)
{
	TargetEntry *te = list_length(q->targetList) == 1 ? linitial_node(TargetEntry, q->targetList) : NULL;
	const Aggref *a = te != NULL ? (const Aggref *) te->expr : NULL;

	return a != NULL && IsA(a, Aggref) && a->aggfnoid == F_COUNT_ && a->agglevelsup == 0 && a->aggfilter == NULL && a->aggorder == NIL && a->aggdistinct == NIL ? te : NULL;
}

/* one plain table, one count(*), nothing but a WHERE */
static bool
count_of_table(const Query *q)
{
	const RangeTblEntry *rte;

	if (q->commandType != CMD_SELECT || !q->hasAggs || !q->hasSubLinks || q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations != NULL || q->cteList != NIL ||
		q->rowMarks != NIL || q->groupClause != NIL || q->groupingSets != NIL || q->havingQual != NULL || q->distinctClause != NIL || q->sortClause != NIL ||
		q->limitCount != NULL || q->limitOffset != NULL || list_length(q->rtable) != 1 || list_length(q->jointree->fromlist) != 1 ||
		!IsA(linitial(q->jointree->fromlist), RangeTblRef) || q->jointree->quals == NULL)
		return false;
	rte = rt_fetch(1, q->rtable);
	return rte->rtekind == RTE_RELATION && rte->relkind == RELKIND_RELATION && !has_subclass(rte->relid);
}

/* the sub-select of one table tied to the parent by one equality of an integer key: the child's other conditions read it alone */
static bool
child_tie(Invert *iv, Query *sq)
{
	List	   *eqs;

	if (!one_table(sq) || sq->groupClause != NIL || sq->hasAggs || !split_ties(sq, &eqs, &iv->crest) || list_length(eqs) != 1)
		return false;
	iv->eq = linitial_node(OpExpr, eqs);
	key_equality((Node *) iv->eq, &iv->ckey, &iv->pkey);
	iv->sub = sq;
	return iv->pkey->varno == 1 && (iv->ckey->vartype == INT2OID || iv->ckey->vartype == INT4OID || iv->ckey->vartype == INT8OID);
}

/* the parent's key unique (a NULL key matches no child either way), one [NOT] EXISTS, the other conditions plain and unable to raise (the rewrite tests them on fewer rows) */
static bool
invert_of(Query *q, Invert *iv)
{
	SubLink    *link = NULL;

	*iv = (Invert) {.count = counts_rows(q)};
	if (iv->count == NULL || !count_of_table(q))
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) q->jointree->quals))
	{
		const bool	not = is_notclause(c);
		Node	   *n = not ? (Node *) get_notclausearg((Expr *) c) : c;

		if (link == NULL && IsA(n, SubLink) && ((SubLink *) n)->subLinkType == EXISTS_SUBLINK)
		{
			link = (SubLink *) n;
			iv->not = not;
		}
		else if (checkExprHasSubLink(c) || contain_volatile_functions(c) || agg_node_may_raise(c))
			return false;
		else
			iv->prest = lappend(iv->prest, c);
	}
	return link != NULL && child_tie(iv, castNode(Query, link->subselect)) && sift_v6_unique_key(rt_fetch(1, q->rtable)->relid, 1, 0, &(int) {iv->pkey->varattno}, NULL);
}

static Query *
new_select(const Query *like, List *rtable, List *perms, List *from, List *quals, Expr *out, char *name)
{
	Query	   *r = makeNode(Query);

	r->commandType = CMD_SELECT;
	r->querySource = QSRC_ORIGINAL;
	r->canSetTag = like->canSetTag;
	r->rtable = copyObject(rtable);
	r->rteperminfos = copyObject(perms);
	r->jointree = makeFromExpr(copyObject(from), (Node *) make_ands_explicit(quals));
	r->targetList = list_make1(makeTargetEntry(out, 1, name, false));
	return r;
}

static SubLink *
sublink_of(SubLinkType type, Query *sub)
{
	SubLink    *sl = makeNode(SubLink);

	sl->subLinkType = type;
	sl->subselect = (Node *) sub;
	sl->location = -1;
	return sl;
}

/* count(DISTINCT col) */
static Aggref *
count_distinct(const Var *col)
{
	Aggref	   *a = makeNode(Aggref);
	TargetEntry *arg = makeTargetEntry((Expr *) copyObject(col), 1, NULL, false);
	SortGroupClause *g = makeNode(SortGroupClause);

	arg->ressortgroupref = g->tleSortGroupRef = 1;
	get_sort_group_operators(col->vartype, true, true, false, &g->sortop, &g->eqop, NULL, &g->hashable);
	a->aggfnoid = F_COUNT_ANY;
	a->aggtype = INT8OID;
	a->aggargtypes = list_make1_oid(col->vartype);
	a->args = list_make1(arg);
	a->aggdistinct = list_make1(g);
	a->aggkind = AGGKIND_NORMAL;
	a->aggsplit = AGGSPLIT_SIMPLE;
	a->aggno = a->aggtransno = -1;
	a->location = -1;
	return a;
}

/* `SELECT count(DISTINCT c.fk) FROM child c WHERE <the child's conditions> AND EXISTS (SELECT 1 FROM parent p WHERE p.key = c.fk AND <the parent's conditions>)` */
static Query *
keys_query(const Query *q, const Invert *iv)
{
	OpExpr	   *eq = copyObject(iv->eq);
	Var		   *pk = copyObject(iv->pkey),
			   *fk = copyObject(iv->ckey);
	Query	   *parents,
			   *keys;

	pk->varlevelsup = 0;
	fk->varlevelsup = 1;
	eq->args = list_make2(pk, fk);
	parents = new_select(q, q->rtable, q->rteperminfos, q->jointree->fromlist, lcons(eq, copyObject(iv->prest)),
						 (Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(1), false, true), NULL);
	keys = new_select(q, iv->sub->rtable, iv->sub->rteperminfos, iv->sub->jointree->fromlist,
					  lappend(copyObject(iv->crest), sublink_of(EXISTS_SUBLINK, parents)), (Expr *) count_distinct(iv->ckey), iv->count->resname);
	keys->hasAggs = keys->hasSubLinks = true;
	return keys;
}

/* the EXISTS: the keys alone, the statement's own fields kept; NOT EXISTS: the count of the parents its conditions keep, less those keys */
static void
invert_parents(Query *q, const Invert *iv)
{
	Query	   *keys = keys_query(q, iv);
	TargetEntry *te = iv->count;
	Oid			minus = OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("-")), INT8OID, INT8OID);

	if (iv->not)
	{
		te->expr = make_opclause(minus, INT8OID, false, te->expr, (Expr *) sublink_of(EXPR_SUBLINK, keys), InvalidOid, InvalidOid);
		((OpExpr *) te->expr)->opfuncid = get_opcode(minus);
		q->jointree->quals = (Node *) make_ands_explicit(iv->prest);
		return;
	}
	keys->queryId = q->queryId;
	keys->stmt_location = q->stmt_location;
	keys->stmt_len = q->stmt_len;
	*q = *keys;
}

bool
sift_agg_invert_parents(Query *q, bool apply)
{
	Invert		iv;

	if (!invert_of(q, &iv))
		return false;
	if (apply)
		invert_parents(q, &iv);
	return true;
}

bool
sift_agg_having_to_where(Query *q, bool apply)
{
	return q->commandType == CMD_SELECT && q->rowMarks == NIL && having_walker((Node *) q, &apply);
}

bool
sift_agg_flat_decorrelate(Query *q, bool apply)
{
	bool		from;

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL)
		return false;
	from = decorrelate_from(q, apply);
	return decorrelate_level(q, apply) || from;
}
