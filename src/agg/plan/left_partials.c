/*
 * agg/plan/left_partials.c - a rewrite of a statement before it is planned (agg/plan/flat_rewrite.h): `SELECT l.k, agg(r.x) FROM l LEFT JOIN (SELECT .. FROM facts ..) r ON l.k = r.k
 * GROUP BY l.k` puts the sub-select on the nullable side of the join, where PostgreSQL pulls it up and the aggregate scan cannot take the facts. The sub-select grouped by its keys first
 * is a statement the scan takes, and its partial aggregates give the aggregates of the statement: a group of the statement holds the outer rows of one key (it groups by l.k), each
 * joined to the one group of r of that key, or to none (a NULL k, a key r lacks, a false ON condition of l). Over m outer rows of a key that has n rows of r, count(*) is m * n, or m
 * when n is 0; count, sum and avg add the partials of each outer row; min, max and count(DISTINCT) take the one partial. An aggregate may read r alone, through an expression that is
 * NULL when its columns are (the row of a missing key counts in none), and may not raise (the partials evaluate it on rows of keys l lacks); the statement reads r nowhere else.
 * Nothing the rewrite moves is volatile (it runs once per row of r, not per joined row), reads the whole row of r (the select list of r is replaced), or adds floats (the
 * partials of keys l lacks may overflow, and their sum differs from the sum in another order).
 */
#include "postgres.h"

#include "catalog/namespace.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_clause.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"

typedef enum PartKind
{
	PART_ROWS,					/* count(*): m * n, m for no row */
	PART_ADD,					/* count, sum: the partials added */
	PART_ONE,					/* min, max: the one partial */
	PART_DISTINCT,				/* count(DISTINCT): the one partial, 0 for none */
	PART_AVG,					/* avg: the added sums over the added counts */
} PartKind;

typedef struct Partials
{
	Query	   *q;
	JoinExpr   *join;
	Index		rti;
	Query	   *sub;
	CommonTableExpr *cte;		/* the CTE of the sub-select; NULL: a sub-select in FROM */
	List	   *key_vars;		/* the columns of r in the equalities of ON */
	List	   *pushed;			/* the ON conditions that read r alone */
	List	   *aggs;			/* the aggregates of the statement */
	List	   *parts;			/* the partial aggregates, the columns of r after its keys */
} Partials;

/* the sub-select of r with columns of entry rti of the query as the expressions of its select list */
static Node *
into_sub(Node *n, Partials *p)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == p->rti)
	{
		Assert(((Var *) n)->varattno > 0);
		return copyObject((Node *) get_tle_by_resno(p->sub->targetList, ((Var *) n)->varattno)->expr);
	}
	return expression_tree_mutator(n, into_sub, p);
}

static bool
whole_row_walker(Node *n, const Partials *p)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == p->rti && ((Var *) n)->varattno <= 0)
		return true;
	return expression_tree_walker(n, whole_row_walker, (void *) p);
}

/* a whole-row Var of r, or a volatile function: what the rewrite cannot move into the sub-select */
static bool
unmovable(Node *n, const Partials *p)
{
	return contain_volatile_functions(n) || whole_row_walker(n, p);
}

/* a sub-select whose columns the checks read through: one PostgreSQL may pull up, an ORDER BY without LIMIT taken as one it does */
static bool
pullable_sub(const Query *s)
{
	return s != NULL && s->commandType == CMD_SELECT && !s->hasAggs && s->groupClause == NIL && s->groupingSets == NIL && s->havingQual == NULL && !s->hasWindowFuncs &&
		!s->hasTargetSRFs && s->distinctClause == NIL && s->limitCount == NULL && s->limitOffset == NULL && s->setOperations == NULL &&
		s->rowMarks == NIL && !s->hasModifyingCTE && !contain_volatile_functions((Node *) s);
}

static bool
plain_sub(const Query *s)
{
	return pullable_sub(s) && s->sortClause == NIL;
}

typedef struct Deep
{
	List	   *levels;			/* the query of each level, the innermost first */
	bool		unsafe;			/* a whole-row column of a level */
} Deep;

static Node *deep_mutator(Node *n, Deep *d);

static Query *
inline_cte(const Query *owner, const char *name)
{
	foreach_node(CommonTableExpr, cte, owner->cteList)
		if (strcmp(cte->ctename, name) == 0)
			return !cte->cterecursive && (cte->ctematerialized == CTEMaterializeNever || (cte->cterefcount == 1 && cte->ctematerialized != CTEMaterializeAlways)) &&
				pullable_sub(castNode(Query, cte->ctequery)) ? castNode(Query, cte->ctequery) : NULL;
	return NULL;
}

/* the expression of a column of a level: through a join, and through a plain sub-select or an inlined CTE, which PostgreSQL pulls up; NULL: the column of a relation or of a query it keeps */
static Node *
deep_var(const Var *v, Deep *d)
{
	List	   *outer = list_copy_tail(d->levels, v->varlevelsup);
	const RangeTblEntry *rte = rt_fetch(v->varno, linitial_node(Query, outer)->rtable);
	List	   *saved = d->levels;
	Query	   *body = NULL;
	Node	   *e;

	if (rte->rtekind == RTE_SUBQUERY && pullable_sub(rte->subquery))
		body = rte->subquery;
	else if (rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup < (Index) list_length(outer))
	{
		outer = list_copy_tail(outer, rte->ctelevelsup);
		body = inline_cte(linitial_node(Query, outer), rte->ctename);
	}
	if (rte->rtekind != RTE_JOIN && body == NULL)
		return NULL;
	d->unsafe |= v->varattno <= 0;
	if (d->unsafe)
		return (Node *) v;
	e = body != NULL ? (Node *) get_tle_by_resno(body->targetList, v->varattno)->expr : list_nth(rte->joinaliasvars, v->varattno - 1);
	d->levels = body != NULL ? lcons(body, outer) : outer;
	e = deep_mutator(e, d);
	d->levels = saved;
	return e;
}

static Node *
deep_mutator(Node *n, Deep *d)
{
	Node	   *e;

	check_stack_depth();
	if (n == NULL || IsA(n, Query))
		return n;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup < (Index) list_length(d->levels) && (e = deep_var((Var *) n, d)) != NULL)
		return e;
	return expression_tree_mutator(n, deep_mutator, d);
}

/*
 * the expression with the columns of r read through every level PostgreSQL pulls up into the statement (into_sub reads one): what the checks of raising and of NULL inputs see. NULL: a
 * level it cannot read through, which the checks take as one that raises and gives a value for NULL
 */
static Node *
deep_sub(const Partials *p, Node *n)
{
	Deep		d = {.levels = list_make1(p->q)};
	Node	   *e = deep_mutator(n, &d);

	return d.unsafe ? NULL : e;
}

static bool
deep_may_raise(const Partials *p, Node *n)
{
	Node	   *e = deep_sub(p, n);

	return e == NULL || agg_node_may_raise(e);
}

/* the sub-select of r: a sub-select in FROM, or the CTE of the statement that PostgreSQL would inline there, read once and not materialized */
static Query *
sub_of(Partials *p, const RangeTblEntry *rte)
{
	if (rte->rtekind == RTE_SUBQUERY)
		return rte->lateral ? NULL : rte->subquery;
	if (rte->rtekind != RTE_CTE || rte->ctelevelsup != 0 || rte->self_reference)
		return NULL;
	foreach_node(CommonTableExpr, cte, p->q->cteList)
		if (strcmp(cte->ctename, rte->ctename) == 0)
		{
			p->cte = cte;
			return !cte->cterecursive && cte->cterefcount == 1 && cte->ctematerialized != CTEMaterializeAlways ? castNode(Query, cte->ctequery) : NULL;
		}
	return NULL;
}

/* a volatile function the statement runs for every joined row: in WHERE, ON or a group key, which the rewrite would run once for the rows of r of a key */
static bool
volatile_per_row(Query *q)
{
	foreach_node(SortGroupClause, g, q->groupClause)
		if (contain_volatile_functions(sift_agg_ungroup_expr(q, (Node *) get_sortgroupclause_expr(g, q->targetList))))
			return true;
	return contain_volatile_functions((Node *) q->jointree);
}

/* a grouped statement of one LEFT JOIN of a sub-select, which no sub-select, window or set-returning function reads */
static bool
shape(Partials *p)
{
	Query	   *q = p->q;

	if (q->commandType != CMD_SELECT || volatile_per_row(q) || !q->hasAggs || q->groupClause == NIL || q->groupingSets != NIL || q->hasWindowFuncs || q->hasTargetSRFs || q->hasSubLinks ||
		q->setOperations != NULL || q->rowMarks != NIL || list_length(q->jointree->fromlist) != 1 || !IsA(linitial(q->jointree->fromlist), JoinExpr))
		return false;
	p->join = linitial_node(JoinExpr, q->jointree->fromlist);
	if (p->join->jointype != JOIN_LEFT || !IsA(p->join->rarg, RangeTblRef) || rt_fetch(p->join->rtindex, q->rtable)->joinmergedcols != 0)
		return false;
	p->rti = ((RangeTblRef *) p->join->rarg)->rtindex;
	p->sub = sub_of(p, rt_fetch(p->rti, q->rtable));
	return plain_sub(p->sub);
}

/* `l.col = r.col` by the equality that groups their type, in the collation both group by: *rv the column of r */
static bool
key_tie(const Partials *p, Node *c, Var **rv, Var **lv)
{
	const OpExpr *op = (const OpExpr *) c;
	Var		   *a,
			   *b;

	if (!IsA(c, OpExpr) || list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !IsA(lsecond(op->args), Var))
		return false;
	a = linitial_node(Var, op->args);
	b = lsecond_node(Var, op->args);
	*rv = a->varno == p->rti ? a : b;
	*lv = a->varno == p->rti ? b : a;
	if ((*rv)->varno != p->rti || (*lv)->varno == p->rti || (*lv)->varno == p->join->rtindex || (*rv)->varlevelsup != 0 || (*lv)->varlevelsup != 0 ||
		(*rv)->varattno <= 0 || (*lv)->varattno <= 0 || (*rv)->vartype != (*lv)->vartype || op->inputcollid != (*rv)->varcollid || op->inputcollid != (*lv)->varcollid)
		return false;
	return lookup_type_cache((*rv)->vartype, TYPECACHE_EQ_OPR)->eq_opr == op->opno;
}

/* the statement groups by the column of l */
static bool
groups_by(Partials *p, const Var *lv)
{
	foreach_node(SortGroupClause, g, p->q->groupClause)
	{
		const Node *e = sift_agg_ungroup_expr(p->q, (Node *) get_sortgroupclause_expr(g, p->q->targetList));

		if (IsA(e, Var) && ((const Var *) e)->varno == lv->varno && ((const Var *) e)->varattno == lv->varattno && ((const Var *) e)->varlevelsup == 0)
			return true;
	}
	return false;
}

/* the ON conditions: equalities of r and l the statement groups by, conditions of l, and conditions of r alone, which do not raise (they run before the join) */
static bool
split_on(Partials *p)
{
	if (unmovable(p->join->quals, p))
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) p->join->quals))
	{
		Relids		rels = pull_varnos(NULL, c);
		Var		   *rv,
				   *lv;

		if (checkExprHasSubLink(c) || bms_is_member(p->join->rtindex, rels))
			return false;
		if (key_tie(p, c, &rv, &lv))
		{
			if (!groups_by(p, lv))
				return false;
			p->key_vars = lappend(p->key_vars, rv);
		}
		else if (bms_is_member(p->rti, rels) && (bms_membership(rels) != BMS_SINGLETON || deep_may_raise(p, c)))
			return false;
		else if (bms_is_member(p->rti, rels))
			p->pushed = lappend(p->pushed, c);
	}
	return p->key_vars != NIL;
}

/* the aggregates, their columns of r alone; *bad: r or the join read outside them */
static bool
aggs_walker(Node *n, Partials *p)
{
	if (n == NULL)
		return false;
	if (IsA(n, Aggref))
	{
		p->aggs = lappend(p->aggs, n);
		return false;
	}
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && (((Var *) n)->varno == p->rti || ((Var *) n)->varno == p->join->rtindex))
		return true;
	return expression_tree_walker(n, aggs_walker, p);
}

/* NULL when the columns of r are: the row of an outer row without a key of r adds nothing */
static bool
null_with_r(const Partials *p, Node *n)
{
	Node	   *deep = n == NULL ? NULL : deep_sub(p, n);

	return n == NULL || (!agg_node_nonstrict(n) && deep != NULL && !agg_node_nonstrict(deep) && bms_is_member(p->rti, pull_varnos(NULL, n)));
}

static bool
part_kind(const Partials *p, const Aggref *a, PartKind *kind)
{
	const char *name = get_func_name(a->aggfnoid);
	const Oid	t = a->aggargtypes != NIL ? linitial_oid(a->aggargtypes) : InvalidOid;
	const bool	number = t == INT2OID || t == INT4OID || t == INT8OID || t == NUMERICOID;
	Relids		rels = pull_varnos(NULL, (Node *) a);

	if (unmovable((Node *) a, p) || a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL || a->aggorder != NIL || a->aggdirectargs != NIL || name == NULL || get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE ||
		!bms_is_empty(bms_del_member(bms_del_member(rels, p->rti), p->join->rtindex)) || !null_with_r(p, (Node *) a->aggfilter) || deep_may_raise(p, (Node *) a))
		return false;
	foreach_node(TargetEntry, te, a->args)
		if (!null_with_r(p, (Node *) te->expr))
			return false;
	if (a->aggfnoid == F_COUNT_)
		*kind = a->aggfilter == NULL ? PART_ROWS : PART_ADD;
	else if (a->aggfnoid == F_COUNT_ANY)
		*kind = a->aggdistinct != NIL ? PART_DISTINCT : PART_ADD;
	else if (strcmp(name, "min") == 0 || strcmp(name, "max") == 0)
		*kind = PART_ONE;
	else if (strcmp(name, "sum") == 0 && a->aggdistinct == NIL && number)
		*kind = PART_ADD;
	else if (strcmp(name, "avg") == 0 && a->aggdistinct == NIL && number)
		*kind = PART_AVG;
	else
		return false;
	return true;
}

static bool
partials_of(Partials *p)
{
	PartKind	kind;

	if (aggs_walker(sift_agg_ungroup_expr(p->q, (Node *) p->q->targetList), p) || aggs_walker(sift_agg_ungroup_expr(p->q, p->q->havingQual), p) ||
		aggs_walker(p->q->jointree->quals, p))
		return false;
	foreach_node(Aggref, a, p->aggs)
		if (!part_kind(p, a, &kind))
			return false;
	return true;
}

static Aggref *
make_agg(Oid fn, Oid type, Expr *arg, Expr *filter)
{
	Aggref	   *a = makeNode(Aggref);

	a->aggfnoid = fn;
	a->aggtype = type;
	a->aggcollid = exprCollation((Node *) arg);
	a->inputcollid = a->aggcollid;
	a->aggargtypes = list_make1_oid(exprType((Node *) arg));
	a->args = list_make1(makeTargetEntry(arg, 1, NULL, false));
	a->aggfilter = filter;
	a->aggkind = AGGKIND_NORMAL;
	a->aggsplit = AGGSPLIT_SIMPLE;
	a->aggno = a->aggtransno = -1;
	a->location = -1;
	return a;
}

/* the outer column of the partial a of r: a column of the nullable side of the join */
static Expr *
part_col(Partials *p, Aggref *a)
{
	int			at = list_length(p->key_vars) + 1;
	Var		   *v;

	foreach_ptr(Aggref, have, p->parts)
	{
		if (equal(have, a))
			break;
		at++;
	}
	if (at > list_length(p->key_vars) + list_length(p->parts))
		p->parts = lappend(p->parts, a);
	v = makeVar(p->rti, at, a->aggtype, -1, a->aggcollid, 0);
	v->varnullingrels = bms_make_singleton(p->join->rtindex);
	return (Expr *) v;
}

static Expr *
func(Oid fn, Oid type, Expr *arg)
{
	return (Expr *) makeFuncExpr(fn, type, list_make1(arg), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
}

static Expr *
coalesce(Expr *e, Expr *other)
{
	CoalesceExpr *c = makeNode(CoalesceExpr);

	c->coalescetype = exprType((Node *) e);
	c->args = list_make2(e, other);
	c->location = -1;
	return (Expr *) c;
}

static Expr *
int8_const(int64 v)
{
	return (Expr *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(v), false, true);
}

/* the sum of the partials of a sum: of int8 partials an int8 as the sum of int2 and int4 is, else a numeric */
static Expr *
sum_of(Expr *col)
{
	if (exprType((Node *) col) == INT8OID)
		return func(F_INT8_NUMERIC, INT8OID, (Expr *) make_agg(F_SUM_INT8, NUMERICOID, col, NULL));
	return (Expr *) make_agg(F_SUM_NUMERIC, NUMERICOID, col, NULL);
}

static Expr *
divide(Expr *l, Expr *r)
{
	const Oid	t = exprType((Node *) l);
	const Oid	op = OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("/")), t, t);
	OpExpr	   *e = (OpExpr *) make_opclause(op, t, false, l, r, InvalidOid, InvalidOid);

	e->opfuncid = get_opcode(op);
	return (Expr *) e;
}

/* avg(x): the numeric sums of x over the counts, as avg divides them */
static Expr *
avg_of(Partials *p, Aggref *a)
{
	const Oid	t = linitial_oid(a->aggargtypes);
	Expr	   *x = linitial_node(TargetEntry, a->args)->expr;
	const Oid	sum_fn = t == INT2OID ? F_SUM_INT2 : t == INT4OID ? F_SUM_INT4 : t == INT8OID ? F_SUM_INT8 : F_SUM_NUMERIC;
	const Oid	sum_type = t == INT2OID || t == INT4OID ? INT8OID : NUMERICOID;
	Expr	   *part = part_col(p, make_agg(sum_fn, sum_type, copyObject(x), copyObject(a->aggfilter)));
	Expr	   *sums = (Expr *) make_agg(sum_type == INT8OID ? F_SUM_INT8 : F_SUM_NUMERIC, NUMERICOID, part, NULL);
	Expr	   *counts = (Expr *) make_agg(F_SUM_INT8, NUMERICOID, part_col(p, make_agg(F_COUNT_ANY, INT8OID, copyObject(x), copyObject(a->aggfilter))), NULL);

	return divide(sums, counts);
}

/* the aggregate of the statement over the partials of r */
static Expr *
outer_of(Partials *p, Aggref *a)
{
	PartKind	kind;
	Aggref	   *part = copyObject(a);
	Expr	   *col;

	part_kind(p, a, &kind);
	part->location = -1;
	if (kind == PART_AVG)
		return avg_of(p, part);
	col = part_col(p, part);
	switch (kind)
	{
		case PART_ROWS:
			return func(F_INT8_NUMERIC, INT8OID, (Expr *) make_agg(F_SUM_INT8, NUMERICOID, coalesce(col, int8_const(1)), NULL));
		case PART_DISTINCT:
			return coalesce((Expr *) make_agg(F_MIN_INT8, INT8OID, col, NULL), int8_const(0));
		case PART_ONE:
			return (Expr *) make_agg(a->aggfnoid, a->aggtype, col, NULL);
		default:
			return a->aggfnoid == F_COUNT_ || a->aggfnoid == F_COUNT_ANY ? coalesce(sum_of(col), int8_const(0)) : sum_of(col);
	}
}

static Node *
outer_mutator(Node *n, Partials *p)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Aggref))
		return (Node *) outer_of(p, (Aggref *) n);
	return expression_tree_mutator(n, outer_mutator, p);
}

/* r grouped by its keys: the keys, then the partials; the join reads them by position */
static void
group_sub(Partials *p)
{
	Query	   *s = p->sub;
	RangeTblEntry *rte = rt_fetch(p->rti, p->q->rtable),
			   *jrte = rt_fetch(p->join->rtindex, p->q->rtable);
	List	   *tl = NIL,
			   *names = NIL,
			   *right = NIL,
			   *aliases = list_copy_head(jrte->joinaliasvars, list_length(jrte->joinleftcols));
	List	   *jnames = list_copy_head(jrte->eref->colnames, list_length(jrte->joinleftcols));
	int			resno = 0;

	foreach_node(Var, rv, p->key_vars)
	{
		SortGroupClause *g = makeNode(SortGroupClause);
		TargetEntry *te;

		resno++;
		te = makeTargetEntry((Expr *) copyObject(get_tle_by_resno(s->targetList, rv->varattno)->expr), resno, psprintf("k%d", resno), false);

		tl = lappend(tl, te);
		get_sort_group_operators(exprType((Node *) te->expr), false, true, false, &g->sortop, &g->eqop, NULL, &g->hashable);
		g->tleSortGroupRef = assignSortGroupRef(te, tl);
		s->groupClause = lappend(s->groupClause, g);
		rv->varattno = resno;
	}
	foreach_node(Aggref, a, p->parts)
	{
		resno++;
		tl = lappend(tl, makeTargetEntry((Expr *) into_sub((Node *) a, p), resno, psprintf("p%d", resno), false));
	}
	foreach_ptr(Node, c, p->pushed)
		s->jointree->quals = (Node *) make_ands_explicit(lappend(make_ands_implicit((Expr *) s->jointree->quals), into_sub(c, p)));
	s->targetList = tl;
	s->hasAggs = true;
	foreach_node(TargetEntry, te, tl)
	{
		names = lappend(names, makeString(te->resname));
		right = lappend_int(right, te->resno);
		aliases = lappend(aliases, makeVarFromTargetEntry(p->rti, te));
	}
	if (p->cte != NULL)
	{
		p->q->cteList = list_delete_ptr(p->q->cteList, p->cte);
		rte->rtekind = RTE_SUBQUERY;
		rte->subquery = s;
		rte->ctename = NULL;
		rte->coltypes = rte->coltypmods = rte->colcollations = NIL;
	}
	rte->eref = makeAlias(rte->eref->aliasname, names);
	if (rte->alias != NULL)
		rte->alias->colnames = NIL;
	jrte->joinaliasvars = aliases;
	jrte->joinrightcols = right;
	jrte->eref = makeAlias(jrte->eref->aliasname, list_concat(jnames, names));
	if (jrte->alias != NULL)
		jrte->alias->colnames = NIL;
	p->join->quals = (Node *) make_ands_explicit(list_difference_ptr(make_ands_implicit((Expr *) p->join->quals), p->pushed));
}

bool
sift_agg_left_join_partials(Query *q, bool apply)
{
	Partials	p = {.q = q};

	if (!shape(&p) || !split_on(&p) || !partials_of(&p))
		return false;
	if (apply)
	{
		q->targetList = (List *) outer_mutator((Node *) q->targetList, &p);
		q->havingQual = outer_mutator(q->havingQual, &p);
		group_sub(&p);
	}
	return true;
}
