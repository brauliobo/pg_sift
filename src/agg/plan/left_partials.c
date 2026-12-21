/*
 * agg/plan/left_partials.c - a rewrite of a statement before it is planned (agg/plan/flat_rewrite.h): `SELECT l.k, agg(r.x) FROM l LEFT JOIN (SELECT .. FROM facts ..) r ON l.k = r.k
 * GROUP BY l.k` puts the sub-select on the nullable side of the join, where PostgreSQL pulls it up and the aggregate scan cannot take the facts. The sub-select grouped by its keys first
 * is a statement the scan takes, and its partial aggregates give the aggregates of the statement: a group of the statement holds the outer rows of one key (it groups by l.k), each
 * joined to the one group of r of that key, or to none (a NULL k, a key r lacks, a false ON condition of l). Over m outer rows of a key that has n rows of r, count(*) is m * n, or m
 * when n is 0; count, sum and avg add the partials of each outer row; min, max, count(DISTINCT) and avg of floats take the one partial. A group key that reads r alone groups r too,
 * so that a group of the statement still holds one group of r: the key of a joined row is the key of its group of r, that of an outer row without r the key of NULL columns, which
 * may not raise. An aggregate may read r alone, through an expression that is NULL when its columns are (the row of a missing key counts in none); one that may raise, or an avg of
 * floats (which may overflow), makes r read the keys of l alone (`key IN (SELECT l.key FROM l WHERE ..)`, of a table or a list of values joined by one key), the rows both plans
 * evaluate it for. The statement reads r nowhere else. Nothing the rewrite moves is volatile (it runs once per row of r, not per joined row) or reads the whole row of r (the select
 * list of r is replaced).
 */
#include "postgres.h"

#include "catalog/namespace.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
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

#include "agg/agg.h"
#include "agg/jsonpath.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/key_push.h"
#include "agg/safety.h"
#include "agg/unique_key.h"

typedef enum PartKind
{
	PART_ROWS,					/* count(*): m * n, m for no row */
	PART_ADD,					/* count, sum: the partials added */
	PART_ONE,					/* min, max: the one partial */
	PART_DISTINCT,				/* count(DISTINCT): the one partial, 0 for none */
	PART_AVG,					/* avg: the added sums over the added counts */
	PART_MEAN,					/* avg of floats: the one partial */
} PartKind;

typedef struct Partials
{
	Query	   *q;
	JoinExpr   *join;
	Index		rti;
	Query	   *sub;
	CommonTableExpr *cte;		/* the CTE of the sub-select; NULL: a sub-select in FROM */
	List	   *key_vars;		/* the columns of r in the equalities of ON */
	List	   *ties;			/* those equalities */
	List	   *pushed;			/* the ON conditions that read r alone */
	List	   *left_conds;		/* the ON conditions that do not read r */
	List	   *groups;			/* the group keys of r alone, as the statement groups by them */
	List	   *group_clauses;	/* their grouping clauses */
	bool		left_only;		/* r runs what may raise or adds floats: only for the keys of l */
	bool		need_unique_left;	/* non-DISTINCT float avg: l must be unique on the join key */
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
	SIFT_SKIP_CONST_LIST(n, false);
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

/* Unread outputs are discarded on pull-up. A sublink can prevent CTE inlining by locking rows. */
static bool
sub_may_raise(const Partials *p)
{
	Query		inputs = *p->sub;
	bool		all;
	Bitmapset  *read = sift_cte_cols_read(p->q, p->rti, true, NULL, &all);
	List	   *kept = NIL;
	List	   *parents;
	bool		raises;

	inputs.targetList = NIL;
	foreach_node(TargetEntry, te, p->sub->targetList)
		if (te->resjunk || sift_cte_kept(te, all, read) || checkExprHasSubLink((Node *) te->expr))
			kept = lappend(kept, te);
	parents = list_make1(p->q);
	raises = agg_query_qual_may_raise(p->q, (Node *) &inputs) ||
		agg_cte_body_expr_may_raise_stack(parents, p->sub, (Node *) kept, NIL, true);
	list_free(parents);
	list_free(kept);
	bms_free(read);
	return raises;
}

static bool
plain_sub(const Partials *p)
{
	return pullable_sub(p->sub) && p->sub->sortClause == NIL && !sub_may_raise(p);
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
	const TargetEntry *te;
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
	te = body != NULL && v->varattno > 0 ? get_tle_by_resno(body->targetList, v->varattno) : NULL;
	d->unsafe |= v->varattno <= 0 || (body != NULL && te == NULL);
	if (d->unsafe)
		return (Node *) v;
	e = body != NULL ? (Node *) te->expr : list_nth(rte->joinaliasvars, v->varattno - 1);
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
		return rte->lateral || rte->security_barrier ? NULL : rte->subquery;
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
	return plain_sub(p);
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
			if (!groups_by(p, lv) || agg_node_may_raise(c) || deep_may_raise(p, (Node *) lv))
				return false;
			p->key_vars = lappend(p->key_vars, rv);
			p->ties = lappend(p->ties, c);
		}
		else if (deep_may_raise(p, c))
			return false;
		else if (bms_is_member(p->rti, rels))
		{
			if (bms_membership(rels) != BMS_SINGLETON)
				return false;
			p->pushed = lappend(p->pushed, c);
		}
		else
			p->left_conds = lappend(p->left_conds, c);
	}
	return p->key_vars != NIL;
}

/* the aggregates, their columns of r alone; *bad: r or the join read outside them */
static bool
aggs_walker(Node *n, Partials *p)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref))
	{
		p->aggs = lappend(p->aggs, n);
		return false;
	}
	if (list_member(p->groups, n))
		return false;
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
part_kind(Partials *p, const Aggref *a, PartKind *kind)
{
	const char *name = get_func_name(a->aggfnoid);
	const Oid	t = a->aggargtypes != NIL ? linitial_oid(a->aggargtypes) : InvalidOid;
	const bool	number = t == INT2OID || t == INT4OID || t == INT8OID || t == NUMERICOID;
	Relids		rels = pull_varnos(NULL, (Node *) a);

	if (unmovable((Node *) a, p) || a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL || a->aggorder != NIL || a->aggdirectargs != NIL || name == NULL || get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE ||
		!bms_is_empty(bms_del_member(bms_del_member(rels, p->rti), p->join->rtindex)) || !null_with_r(p, (Node *) a->aggfilter))
		return false;
	p->left_only |= deep_may_raise(p, (Node *) a);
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
	else if (a->aggfnoid == F_AVG_FLOAT8 || a->aggfnoid == F_AVG_FLOAT4)
	{
		*kind = PART_MEAN;
		p->left_only = true;
		p->need_unique_left |= a->aggdistinct == NIL;
	}
	else
		return false;
	return true;
}

static bool
join_var_walker(Node *n, const Partials *p)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == p->join->rtindex)
		return true;
	return expression_tree_walker(n, join_var_walker, (void *) p);
}

/* the group keys that read r alone: r is grouped by them too, which may not raise (a key of an outer row without r is the key of NULL columns) */
static bool
groups_of_r(Partials *p)
{
	foreach_node(SortGroupClause, g, p->q->groupClause)
	{
		Node	   *e = sift_agg_ungroup_expr(p->q, (Node *) get_sortgroupclause_expr(g, p->q->targetList));
		Relids		rels = pull_varnos(NULL, e);

		if (!bms_is_member(p->rti, rels) && !bms_is_member(p->join->rtindex, rels))
			continue;
		if (!bms_equal(bms_del_member(rels, p->join->rtindex), bms_make_singleton(p->rti)) || join_var_walker(e, p) || deep_may_raise(p, e))
			return false;
		p->groups = lappend(p->groups, e);
		p->group_clauses = lappend(p->group_clauses, g);
	}
	return true;
}

static bool
outer_var_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
		return ((Var *) n)->varlevelsup != 0;
	return expression_tree_walker(n, outer_var_walker, cx);
}

static List *
left_conds_of(const Partials *p)
{
	return list_concat(list_copy(p->left_conds), make_ands_implicit((Expr *) p->q->jointree->quals));
}

/* a list of values that reads nothing else and gives the same rows each time it runs */
static bool
values_list(const RangeTblEntry *l)
{
	const Query *s = l->subquery;

	return l->rtekind == RTE_SUBQUERY && !l->lateral && s != NULL && list_length(s->rtable) == 1 && linitial_node(RangeTblEntry, s->rtable)->rtekind == RTE_VALUES &&
		!s->hasSubLinks && s->cteList == NIL && !contain_volatile_functions((Node *) s);
}

/* r only for the keys of l: one equality of a column of a table or of a list of values, with safe ON and outer WHERE conditions */
static bool
restrictable(const Partials *p)
{
	const Index lrti = IsA(p->join->larg, RangeTblRef) ? ((RangeTblRef *) p->join->larg)->rtindex : 0;
	const RangeTblEntry *l = lrti != 0 ? rt_fetch(lrti, p->q->rtable) : NULL;
	List	   *conds;

	if (l == NULL || p->q->havingQual != NULL || list_length(p->ties) != 1 || l->securityQuals != NIL ||
		!((l->rtekind == RTE_RELATION && l->tablesample == NULL) || values_list(l)))
		return false;
	conds = left_conds_of(p);
	return !outer_var_walker((Node *) conds, NULL) &&
		bms_is_empty(bms_del_member(pull_varnos(NULL, (Node *) conds), lrti)) &&
		!agg_node_may_raise((Node *) conds);
}

static bool
values_unique(const RangeTblEntry *l, const Var *lv, const OpExpr *tie)
{
	const Query *s = l->subquery;
	const RangeTblEntry *vrte = list_length(s->rtable) == 1 ? linitial_node(RangeTblEntry, s->rtable) : NULL;
	const TargetEntry *te = get_tle_by_resno(s->targetList, lv->varattno);
	const Var  *v = te != NULL ? (const Var *) sift_strip_relabel((Node *) te->expr) : NULL;
	List	   *seen = NIL;
	Oid			eqfn;

	if (vrte == NULL || vrte->rtekind != RTE_VALUES || v == NULL || !IsA(v, Var) || v->varno != 1 || v->varlevelsup != 0 || v->varattno < 1 ||
		s->jointree == NULL || s->jointree->quals != NULL || s->hasAggs || s->groupClause != NIL ||
		s->havingQual != NULL || s->distinctClause != NIL || s->limitCount != NULL || s->limitOffset != NULL ||
		list_length(vrte->values_lists) > 256)
		return false;
	eqfn = get_opcode(tie->opno);
	foreach_ptr(List, row, vrte->values_lists)
	{
		const Node *cell = sift_strip_relabel(list_nth(row, v->varattno - 1));
		const Const *c;

		if (!IsA(cell, Const))
			return false;
		c = (const Const *) cell;
		if (c->constisnull)
			continue;
		if (c->consttype != lv->vartype && !(IsA(te->expr, RelabelType) && c->consttype == v->vartype))
			return false;
		foreach_ptr(Const, prev, seen)
			if (DatumGetBool(OidFunctionCall2Coll(eqfn, tie->inputcollid, prev->constvalue, c->constvalue)))
				return false;
		seen = lappend(seen, (void *) c);
	}
	return true;
}

static bool
unique_left(const Partials *p)
{
	OpExpr	   *tie = linitial_node(OpExpr, p->ties);
	Var		   *lv = linitial_node(Var, tie->args)->varno == p->rti ? lsecond_node(Var, tie->args) : linitial_node(Var, tie->args);
	const RangeTblEntry *l = rt_fetch(lv->varno, p->q->rtable);

	if (!op_strict(tie->opno))
		return false;
	if (l->rtekind == RTE_SUBQUERY)
		return values_unique(l, lv, tie);
	if ((l->relkind != RELKIND_RELATION && l->relkind != RELKIND_PARTITIONED_TABLE) ||
		(l->relkind == RELKIND_RELATION && l->inh && has_subclass(l->relid)))
		return false;
	{
		SiftAggKey	key = {.expr = (Node *) lv,.opno = tie->opno,.collid = tie->inputcollid};

		return sift_agg_unique_key_under(l->relid, lv->varno, 1, &key, left_conds_of(p));
	}
}

static bool
partials_of(Partials *p)
{
	PartKind	kind;

	if (aggs_walker(p->q->jointree->quals, p) || !groups_of_r(p) || aggs_walker(sift_agg_ungroup_expr(p->q, (Node *) p->q->targetList), p) ||
		aggs_walker(sift_agg_ungroup_expr(p->q, p->q->havingQual), p))
		return false;
	foreach_node(Aggref, a, p->aggs)
		if (!part_kind(p, a, &kind))
			return false;
	return (!p->left_only || restrictable(p)) && (!p->need_unique_left || unique_left(p));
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
	a->args = sift_agg_arg_list(arg);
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
	int			at = list_length(p->key_vars) + list_length(p->groups) + 1;
	Var		   *v;

	foreach_ptr(Aggref, have, p->parts)
	{
		if (equal(have, a))
			break;
		at++;
	}
	if (at > list_length(p->key_vars) + list_length(p->groups) + list_length(p->parts))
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
		case PART_MEAN:
			return (Expr *) make_agg(F_MAX_FLOAT8, FLOAT8OID, col, NULL);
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

static Node *
null_r(Node *n, Partials *p)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == p->rti)
		return (Node *) makeNullConst(((Var *) n)->vartype, ((Var *) n)->vartypmod, ((Var *) n)->varcollid);
	return expression_tree_mutator(n, null_r, p);
}

static Expr *
r_col(const Partials *p, int at, Oid type, int32 typmod, Oid coll)
{
	Var		   *v = makeVar(p->rti, at, type, typmod, coll, 0);

	v->varnullingrels = bms_make_singleton(p->join->rtindex);
	return (Expr *) v;
}

/* a group key of r: the key of the group of r the row joins, else (no key column) the key of NULL columns */
static Expr *
group_of(Partials *p, Node *g, int i)
{
	const Var  *k = linitial_node(Var, p->key_vars);
	CaseExpr   *c = makeNode(CaseExpr);
	CaseWhen   *w = makeNode(CaseWhen);
	NullTest   *t = makeNode(NullTest);

	t->arg = r_col(p, 1, k->vartype, k->vartypmod, k->varcollid);
	t->nulltesttype = IS_NULL;
	t->location = -1;
	w->expr = (Expr *) t;
	w->result = (Expr *) null_r(copyObject(g), p);
	w->location = -1;
	c->casetype = exprType(g);
	c->casecollid = exprCollation(g);
	c->args = list_make1(w);
	c->defresult = r_col(p, list_length(p->key_vars) + i + 1, exprType(g), exprTypmod(g), exprCollation(g));
	c->location = -1;
	return (Expr *) c;
}

static Node *
groups_mutator(Node *n, Partials *p)
{
	if (n == NULL || IsA(n, Aggref))
		return n;
	foreach_ptr(Node, g, p->groups)
		if (equal(n, g))
			return (Node *) group_of(p, g, foreach_current_index(g));
	return expression_tree_mutator(n, groups_mutator, p);
}

/* `key IN (SELECT l.key FROM l WHERE <ON and WHERE conditions of l>)`: r makes no group of a key l lacks */
static Node *
left_keys(Partials *p)
{
	OpExpr	   *tie = linitial_node(OpExpr, p->ties);
	Var		   *lv = linitial_node(Var, tie->args)->varno == p->rti ? lsecond_node(Var, tie->args) : linitial_node(Var, tie->args);

	return (Node *) sift_agg_key_sublink(p->q, rt_fetch(lv->varno, p->q->rtable), lv->varno, lv, into_sub(linitial(p->key_vars), p), tie, left_conds_of(p));
}

/* r grouped by its keys and its group keys: the keys, the group keys, then the partials; the join reads them by position */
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

	if (p->left_only)
	{
		s->jointree->quals = (Node *) make_ands_explicit(lappend(make_ands_implicit((Expr *) s->jointree->quals), left_keys(p)));
		s->hasSubLinks = true;
	}
	foreach_node(Var, rv, p->key_vars)
	{
		TargetEntry *te;

		resno++;
		te = sift_agg_tlist_add(&tl, (Expr *) copyObject(get_tle_by_resno(s->targetList, rv->varattno)->expr), psprintf("k%d", resno), false);
		s->groupClause = lappend(s->groupClause, sift_agg_add_sort_clause(te, tl, false));
		rv->varattno = resno;
	}
	foreach_ptr(Node, e, p->groups)
	{
		SortGroupClause *g = copyObject(list_nth_node(SortGroupClause, p->group_clauses, foreach_current_index(e)));
		TargetEntry *te;

		resno++;
		te = makeTargetEntry((Expr *) into_sub(e, p), resno, psprintf("g%d", resno), false);

		tl = lappend(tl, te);
		g->tleSortGroupRef = assignSortGroupRef(te, tl);
		s->groupClause = lappend(s->groupClause, g);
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
sift_agg_left_join_partials(Query *q)
{
	Partials	p = {.q = q};
	List	  **group;

	if (!shape(&p) || !split_on(&p) || !partials_of(&p))
		return false;
	group = sift_agg_group_exprs(q);
	if (group != NULL)
		*group = (List *) groups_mutator((Node *) *group, &p);
	q->targetList = (List *) groups_mutator((Node *) q->targetList, &p);
	q->havingQual = groups_mutator(q->havingQual, &p);
	q->targetList = (List *) outer_mutator((Node *) q->targetList, &p);
	q->havingQual = outer_mutator(q->havingQual, &p);
	group_sub(&p);
	return true;
}
