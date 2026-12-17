/*
 * agg/scope/match.c - the pairs side of a statement (the relation, a view, a single-table sub-select or CTE over it, the semi join of IN or EXISTS) and the scope of the relation that summarizes
 * it. A scope of two paths is matched as well: the pairs of the scope are the distinct (member, key) of the rows of
 * its first path (the pairs relation, by its predicate) and of its second (the groups the key has in a relation, by its predicate, and the members of each group in a via relation, by its predicate).
 * The statement asks for the pairs of one key K as
 *
 *   - the UNION (not UNION ALL, which counts a member of both paths twice) of a sub-select of each path, each stating the predicate of its path and the same key K, or no key at all when the
 *     sub-selects also return the key (a view of the pairs: the statement binds the key above it); or
 *   - SELECT DISTINCT COALESCE(first path member, via member) of the first relation LEFT JOIN the via relation, where the relation holds each row on one path only (a CHECK constraint says so).
 *
 * What is returned stands for the pairs side in the planner of the scope: a sub-select over the first path with its predicate and the key K, the one-path form that the rest of the planner takes.
 */
#include "postgres.h"

#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_opfamily_d.h"
#include "commands/defrem.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/prep.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/ruleutils.h"
#include "utils/typcache.h"

#include "agg/explain.h"
#include "agg/plan/ast.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "core/compat.h"

/* The conditions of a query as its clauses: the parser keeps them as one expression, the planner as a list (the query of a sub-select it has planned) */
static List *
quals_of(const Node *quals)
{
	return quals == NULL ? NIL : IsA(quals, List) ? (List *) quals : make_ands_implicit((Expr *) quals);
}

static bool
select_only(const Query *q)
{
	foreach_node(TargetEntry, te, q->targetList)
		if (te->resjunk)
			return false;
	return q->commandType == CMD_SELECT && !q->hasAggs && !q->hasWindowFuncs && !q->hasSubLinks && !q->hasTargetSRFs && q->groupClause == NIL && q->sortClause == NIL && q->limitCount == NULL &&
		q->limitOffset == NULL && q->cteList == NIL && q->rowMarks == NIL && q->havingQual == NULL;
}

static bool
int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

/* A key of the type of the key column (any integer for an integer one), or an array of them, that the node evaluates once: a constant that is not NULL, or an expression that reads no column and
 * calls no volatile function */
static bool
key_operand(const Node *n, Oid key_type, bool array)
{
	const Oid	t = array ? get_element_type(exprType((Node *) n)) : exprType((Node *) n);

	if (int_type(key_type) ? !int_type(t) : t != key_type)
		return false;
	if (IsA(n, Const))
		return !((const Const *) n)->constisnull;
	return !contain_var_clause((Node *) n) && !contain_volatile_functions((Node *) n) && !contain_subplans((Node *) n);
}

static bool
is_var(const Node *n, int varno, AttrNumber attno)
{
	return IsA(n, Var) && ((const Var *) n)->varno == varno && ((const Var *) n)->varattno == attno && ((const Var *) n)->varlevelsup == 0;
}

/* The columns of an arm of the union: the member, or the member and the key in either order; role[i] is 'm' or 'k' */
typedef struct Roles
{
	int			n;
	char		role[2];
} Roles;

static bool
roles_of(const Query *q, int member_rel, AttrNumber member, int key_rel, AttrNumber key, Roles *out)
{
	*out = (Roles) {list_length(q->targetList)};
	if (out->n < 1 || out->n > 2)
		return false;
	for (int i = 0; i < out->n; i++)
	{
		const Node *e = (Node *) ((TargetEntry *) list_nth(q->targetList, i))->expr;

		if (((TargetEntry *) list_nth(q->targetList, i))->resjunk || !(is_var(e, member_rel, member) || is_var(e, key_rel, key)))
			return false;
		out->role[i] = is_var(e, member_rel, member) ? 'm' : 'k';
	}
	return out->n == 1 ? out->role[0] == 'm' : out->role[0] != out->role[1];
}

static bool
returns_key(const Roles *r)
{
	return r->n == 2;
}

static bool
same_roles(const Roles *a, const Roles *b)
{
	return a->n == b->n && memcmp(a->role, b->role, a->n) == 0;
}

static bool
integer_eq(const OpExpr *op)
{
	return list_length(op->args) == 2 && get_op_opfamily_strategy(op->opno, INTEGER_BTREE_FAM_OID) == BTEqualStrategyNumber;
}

/* The equality of the btree of the key column's type, under a deterministic collation for a string key */
static bool
key_equality(Oid key_type, Oid opno, Oid inputcollid)
{
	const Oid	opfamily = lookup_type_cache(key_type, TYPECACHE_BTREE_OPFAMILY)->btree_opf;

	if (type_is_collatable(key_type) && OidIsValid(inputcollid) && !get_collation_isdeterministic(inputcollid))
		return false;
	return OidIsValid(opfamily) && get_op_opfamily_strategy(opno, opfamily) == BTEqualStrategyNumber;
}

/* var(varno, attno) = K (or K = var) or var(varno, attno) IN (K1, K2, ..) by the equality of the key column: the keys an arm binds */
static bool
key_clause(const Node *c, int varno, AttrNumber attno, Expr **k)
{
	const bool	array = IsA(c, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) c)->useOr;
	const List *args = IsA(c, OpExpr) ? ((const OpExpr *) c)->args : array ? ((const ScalarArrayOpExpr *) c)->args : NIL;
	Oid			opno = IsA(c, OpExpr) ? ((const OpExpr *) c)->opno : array ? ((const ScalarArrayOpExpr *) c)->opno : InvalidOid;
	const Oid	collid = IsA(c, OpExpr) ? ((const OpExpr *) c)->inputcollid : array ? ((const ScalarArrayOpExpr *) c)->inputcollid : InvalidOid;
	Node	   *l,
			   *r;

	if (list_length(args) != 2)
		return false;
	l = sift_agg_strip_relabel(linitial(args));
	r = sift_agg_strip_relabel(lsecond(args));
	if (!array && !is_var(l, varno, attno) && is_var(r, varno, attno))
	{
		Node	   *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno) || !is_var(l, varno, attno) || !key_equality(exprType(l), opno, collid) ||
		!key_operand(r, exprType(l), array))
		return false;
	*k = (Expr *) r;
	return true;
}
bool sift_agg_scope_key_clause(const Node *c, int varno, AttrNumber attno, Expr **k) { return key_clause(c, varno, attno, k); }

/* var(v1, a1) = var(v2, a2), in either order */
static bool
join_clause(const Node *c, int v1, AttrNumber a1, int v2, AttrNumber a2)
{
	const OpExpr *op = IsA(c, OpExpr) ? (const OpExpr *) c : NULL;

	return op != NULL && integer_eq(op) && ((is_var(linitial(op->args), v1, a1) && is_var(lsecond(op->args), v2, a2)) || (is_var(linitial(op->args), v2, a2) && is_var(lsecond(op->args), v1, a1)));
}

static bool
not_null_clause(const Node *c, int varno, AttrNumber attno)
{
	return IsA(c, NullTest) && ((const NullTest *) c)->nulltesttype == IS_NOT_NULL && !((const NullTest *) c)->argisrow && is_var((Node *) ((const NullTest *) c)->arg, varno, attno);
}

/* The clauses are the rows of the btree that gives the path: exactly its predicate (over Vars of varno 1) once it is over varno */
static bool
holds_predicate(List *pred, List *clauses, int varno)
{
	List	   *p = copyObject(pred);

	if (p == NIL || clauses == NIL)
		return p == clauses;
	ChangeVarNodes((Node *) p, 1, varno, 0);
	return predicate_implied_by(p, clauses, false) && predicate_implied_by(clauses, p, false);
}

/* The relations a join tree of inner joins reads, and the conditions it puts on them */
static bool
flatten(Node *n, List **rtis, List **quals)
{
	if (IsA(n, RangeTblRef))
	{
		*rtis = lappend_int(*rtis, ((RangeTblRef *) n)->rtindex);
		return true;
	}
	if (IsA(n, FromExpr))
	{
		const FromExpr *f = (FromExpr *) n;

		if (f->quals != NULL)
			*quals = list_concat(*quals, quals_of(f->quals));
		foreach_ptr(Node, c, f->fromlist)
			if (!flatten(c, rtis, quals))
				return false;
		return true;
	}
	if (IsA(n, JoinExpr) && ((JoinExpr *) n)->jointype == JOIN_INNER && ((JoinExpr *) n)->alias == NULL)
	{
		const JoinExpr *j = (JoinExpr *) n;

		if (j->quals != NULL)
			*quals = list_concat(*quals, quals_of(j->quals));
		return flatten(j->larg, rtis, quals) && flatten(j->rarg, rtis, quals);
	}
	return false;
}

static const RangeTblEntry *
plain_rte(const Query *q, int rtindex, Oid rel)
{
	const RangeTblEntry *rte = rt_fetch(rtindex, q->rtable);

	return rte->rtekind == RTE_RELATION && rte->relid == rel && rte->relkind == RELKIND_RELATION && rte->tablesample == NULL && rte->securityQuals == NIL && !(rte->inh && has_subclass(rel)) ? rte : NULL;
}

static bool
only_var(const Node *c, int varno)
{
	Bitmapset  *v = pull_varnos(NULL, (Node *) c);
	const bool	ok = bms_is_member(varno, v) && bms_num_members(v) == 1;

	bms_free(v);
	return ok;
}

/* The conditions of a query on one relation: the key K, and the others, which must be the predicate of the path */
typedef struct Cond
{
	Node	   *clause;
	Expr	   *key;
	List	   *rest;
} Cond;

static bool
split_conditions(List *quals, int varno, AttrNumber key, AttrNumber member, Cond *out)
{
	*out = (Cond) {0};
	foreach_ptr(Node, c, quals)
	{
		Expr	   *k;

		if (key_clause(c, varno, key, &k))
		{
			if (out->key != NULL && equal(c, out->clause))
				continue;
			if (out->key != NULL)
				return false;
			out->clause = c;
			out->key = k;
		}
		else if (!not_null_clause(c, varno, member))
			out->rest = lappend(out->rest, c);
	}
	return true;
}

static const char *const why_columns = "the union projects other columns than the member and the key of the pairs";
static const char *const why_join = "the select of the joined path does not join its groups to the relation of their member by the group column";

/* A condition of an arm over relation rel (varno in the arm) as the statement wrote it */
static char *
arm_text(Node *c, int varno, Oid rel)
{
	Node	   *e = copyObject(c);

	ChangeVarNodes(e, varno, 1, 0);
	return deparse_expression(e, deparse_context_for(get_rel_name(rel), rel), false, false);
}

static List *
strip_not_null(List *pred, int varno, AttrNumber a1, AttrNumber a2)
{
	List	   *out = NIL;

	foreach_ptr(Node, c, pred)
		if (!((a1 != InvalidAttrNumber && not_null_clause(c, varno, a1)) ||
			  (a2 != InvalidAttrNumber && not_null_clause(c, varno, a2))))
			out = lappend(out, c);
	return out;
}

/* Why the conditions of an arm on relation rel are not the rows of the btree of its path: a condition its predicate does not imply, or a predicate they do not state; NULL: they are */
static const char *
arm_predicate_why(List *pred, List *rest, int varno, Oid rel, AttrNumber nn1, AttrNumber nn2)
{
	List	   *p = strip_not_null(copyObject(pred), 1, nn1, nn2);

	ChangeVarNodes((Node *) p, 1, varno, 0);
	foreach_ptr(Node, c, rest)
		if (p == NIL || !predicate_implied_by(list_make1(c), p, false))
			return psprintf("an arm of the union on %s: the scope relation has another condition: %s", get_rel_name(rel), arm_text(c, varno, rel));
	if (p != NIL && (rest == NIL || !predicate_implied_by(p, rest, false)))
		return psprintf("an arm of the union on %s: the pairs of the scope are the rows of its unique btree that satisfy %s: the statement does not state it", get_rel_name(rel),
						arm_text((Node *) make_ands_explicit(p), varno, rel));
	return NULL;
}

/* A select of relations joined by inner joins, nothing else: no DISTINCT, grouping, limit, aggregate or sub-select */
static bool
plain_arm(const Query *a, List **rtis, List **quals)
{
	*rtis = *quals = NIL;
	return select_only(a) && a->distinctClause == NIL && a->setOperations == NULL && flatten((Node *) a->jointree, rtis, quals);
}

/* The first path reads the pairs relation alone; the second its joined relation (g) and the relation that lists the member of each group (m), in either order */
static bool
first_shape(const Query *a, List *rtis, const SiftScopeLeg *leg)
{
	return list_length(rtis) == 1 && plain_rte(a, linitial_int(rtis), leg->rel) != NULL;
}

static bool
second_shape(const Query *b, List *rtis, const SiftScopeLeg *leg, int *g, int *m)
{
	if (list_length(rtis) != 2)
		return false;
	*g = linitial_int(rtis);
	*m = lsecond_int(rtis);
	if (plain_rte(b, *g, leg->rel) == NULL || plain_rte(b, *m, leg->via_rel) == NULL)
	{
		*g = lsecond_int(rtis);
		*m = linitial_int(rtis);
	}
	return plain_rte(b, *g, leg->rel) != NULL && plain_rte(b, *m, leg->via_rel) != NULL;
}

/* The first path: the relation by its predicate, the members that are not NULL, the key K when the statement states it; why it is not (NULL: it is) */
static const char *
first_path(const Query *a, int r, List *quals, const SiftScopeLeg *leg, Cond *c, Roles *roles)
{
	if (!roles_of(a, r, leg->member, r, leg->key, roles))
		return why_columns;
	if (!split_conditions(quals, r, leg->key, leg->member, c))
		return "an arm of the union binds the scope key twice";
	return arm_predicate_why(leg->pred, c->rest, r, leg->rel, leg->member, InvalidAttrNumber);
}

/* The second path: the groups of the key K (the relation by its predicate) joined to their members (the via relation by its predicate); why it is not (NULL: it is) */
static const char *
second_path(const Query *b, int g, int m, List *quals, const SiftScopeLeg *leg, Expr **key, Roles *roles)
{
	List	   *on_group = NIL,
			   *on_via = NIL;
	bool		joined = false;
	const char *why;
	Cond		c;

	if (!roles_of(b, m, leg->via_member, g, leg->key, roles))
		return why_columns;
	foreach_ptr(Node, q, quals)
	{
		if (join_clause(q, g, leg->member, m, leg->via_join))
			joined = true;
		else if (not_null_clause(q, g, leg->member) || not_null_clause(q, m, leg->via_join) || not_null_clause(q, m, leg->via_member))
			continue;
		else if (only_var(q, m))
			on_via = lappend(on_via, q);
		else if (only_var(q, g))
			on_group = lappend(on_group, q);
		else
			return why_join;
	}
	if (!joined)
		return why_join;
	if (!split_conditions(on_group, g, leg->key, InvalidAttrNumber, &c))
		return "an arm of the union binds the scope key twice";
	if ((why = arm_predicate_why(leg->pred, c.rest, g, leg->rel, leg->member, InvalidAttrNumber)) != NULL ||
		(why = arm_predicate_why(leg->via_pred, on_via, m, leg->via_rel, leg->via_join, leg->via_member)) != NULL)
		return why;
	*key = c.key;
	return NULL;
}

/* The sub-select that stands for the pairs: the rows of the first path by the key K and its predicate, their members */
static Query *
one_path(const Query *a, const Cond *c, int varno, const SiftScopeLeg *leg)
{
	Query	   *s = copyObject((Query *) a);
	List	   *quals = c->key != NULL ? lcons(c->clause, c->rest) : list_copy(c->rest);

	foreach_ptr(Node, pc, leg->pred)
		if (not_null_clause(pc, 1, leg->member))
		{
			Node	   *nn = copyObject(pc);

			ChangeVarNodes(nn, 1, varno, 0);
			quals = lappend(quals, nn);
		}
	s->jointree->quals = quals != NIL ? (Node *) make_ands_explicit(quals) : NULL;
	return s;
}

static const char *
union_arms(const Query *q, const SiftScopeLeg legs[2], const Query **a, const Query **b, List **qa, List **qb, int *r, int *g, int *m, bool *nested)
{
	const SetOperationStmt *so = (const SetOperationStmt *) q->setOperations;
	List	   *ra = NIL, *rb = NIL;
	bool		pa, pb;

	*nested = false;
	*a = rt_fetch(((RangeTblRef *) so->larg)->rtindex, q->rtable)->subquery;
	*b = rt_fetch(((RangeTblRef *) so->rarg)->rtindex, q->rtable)->subquery;
	pa = *a != NULL && plain_arm(*a, &ra, qa);
	pb = *b != NULL && plain_arm(*b, &rb, qb);
	if (!pa && !pb)
		return "an arm of the union is not a plain select: it has DISTINCT, GROUP BY, LIMIT, an aggregate, a sub-select or a join that is not an inner join";
	if (!(pa && first_shape(*a, ra, &legs[0])))
	{
		const Query *t = *a; List *tq = *qa, *tr = ra; bool tp = pa;
		*a = *b; *b = t; *qa = *qb; *qb = tq; ra = rb; rb = tr; pa = pb; pb = tp;
	}
	if (!pa || !first_shape(*a, ra, &legs[0]))
		return !pa || !pb ? "an arm of the union is not a plain select: it has DISTINCT, GROUP BY, LIMIT, an aggregate, a sub-select or a join that is not an inner join" : "the union is not the two paths of a scope: one select reads only the pairs relation, the other its joined relation and the relation that lists the member of each group";
	*r = linitial_int(ra);
	if (!pb)
		*nested = true;
	else if (!second_shape(*b, rb, &legs[1], g, m))
		return "the union is not the two paths of a scope: one select reads only the pairs relation, the other its joined relation and the relation that lists the member of each group";
	return NULL;
}

static Query *
match_union(const Query *q, const SiftScopeLeg legs[2], bool once, const char **why)
{
	const SetOperationStmt *so = (const SetOperationStmt *) q->setOperations;
	const Query *a, *b;
	List	   *qa, *qb;
	int			r, g = 0, m = 0;
	bool		nested = false;
	Cond		ca;
	Expr	   *kb = NULL;
	Roles		ra, rb;

	if (!IsA(so, SetOperationStmt) || so->op != SETOP_UNION || !IsA(so->larg, RangeTblRef) || !IsA(so->rarg, RangeTblRef) || q->sortClause != NIL || q->limitCount != NULL ||
		q->limitOffset != NULL || q->cteList != NIL || q->rowMarks != NIL)
		*why = "the sub-select is not a union of two selects";
	else if (so->all && !once)
		*why = "a join to a UNION ALL of the two paths of the scope counts a member that both paths reach twice: the pairs are the distinct rows of a UNION";
	else if ((*why = union_arms(q, legs, &a, &b, &qa, &qb, &r, &g, &m, &nested)) == NULL && (*why = first_path(a, r, qa, &legs[0], &ca, &ra)) == NULL)
	{
		if (nested)
		{
			if (!sift_agg_scope_nested_arm(b, &legs[1], &kb, why))
				*why = "an arm of the union is not a plain select: it has DISTINCT, GROUP BY, LIMIT, an aggregate, a sub-select or a join that is not an inner join";
			rb = (Roles) {1, {'m'}};
		}
		else
			*why = second_path(b, g, m, qb, &legs[1], &kb, &rb);
		if (*why == NULL)
			*why = !same_roles(&ra, &rb) ? why_columns :
				(ca.key == NULL) != (kb == NULL) ? "an arm of the union does not bind the scope key" :
				ca.key != NULL && !equal(ca.key, kb) ? "the arms of the union bind different keys" :
				ca.key == NULL && !returns_key(&ra) ? "the scope key is not bound by an equality or an IN list of constants or parameters" : NULL;
	}
	return *why == NULL ? one_path(a, &ca, r, &legs[0]) : NULL;
}

/* A relation that holds each row on one path only: a CHECK constraint refutes both members being given */
static bool
paths_exclusive(const SiftScopeLeg legs[2])
{
	Relation	rel = table_open(legs[0].rel, AccessShareLock);
	const TupleConstr *constr = rel->rd_att->constr;
	List	   *both = NIL,
			   *checks = NIL;
	bool		exclusive;

	for (int j = 0; j < 2; j++)
	{
		NullTest   *nt = makeNode(NullTest);
		Oid			type;
		int32		typmod;
		Oid			coll;

		get_atttypetypmodcoll(legs[0].rel, legs[j].member, &type, &typmod, &coll);
		nt->arg = (Expr *) makeVar(1, legs[j].member, type, typmod, coll, 0);
		nt->nulltesttype = IS_NOT_NULL;
		both = lappend(both, nt);
	}
	for (int i = 0; constr != NULL && i < constr->num_check; i++)
		if (constr->check[i].ccvalid && sift_check_enforced(&constr->check[i]))
			checks = list_concat(checks, make_ands_implicit((Expr *) stringToNode(constr->check[i].ccbin)));
	exclusive = predicate_refuted_by(both, checks, false);
	table_close(rel, NoLock);
	return exclusive;
}

/* The WHERE of the union but `COALESCE(g.member, m.member) IS NOT NULL`: a NULL member joins no fact */
static List *
member_quals(const Query *q, const Node *member)
{
	List	   *where = NIL;

	foreach_ptr(Node, x, quals_of(q->jointree->quals))
		if (!(IsA(x, NullTest) && ((NullTest *) x)->nulltesttype == IS_NOT_NULL && !((NullTest *) x)->argisrow && equal(((NullTest *) x)->arg, member)))
			where = lappend(where, x);
	return where;
}

/* g LEFT JOIN m ON m.group = g.group AND (the predicate of the via relation) WHERE g.key = K AND (the predicate of both paths), DISTINCT COALESCE(g.member, m.member) */
static Query *
match_left(const Query *q, const SiftScopeLeg legs[2])
{
	const JoinExpr *j = q->jointree != NULL && list_length(q->jointree->fromlist) == 1 && IsA(linitial(q->jointree->fromlist), JoinExpr) ? linitial(q->jointree->fromlist) : NULL;
	const CoalesceExpr *co = list_length(q->targetList) == 1 ? (const CoalesceExpr *) ((TargetEntry *) linitial(q->targetList))->expr : NULL;
	List	   *on_via = NIL,
			   *where;
	bool		joined = false;
	int			g,
				m;
	Cond		c;
	Oid			type;
	int32		typmod;
	Oid			coll;

	if (j == NULL || j->jointype != JOIN_LEFT || !IsA(j->larg, RangeTblRef) || !IsA(j->rarg, RangeTblRef) || co == NULL || !IsA(co, CoalesceExpr) || list_length(co->args) != 2 ||
		list_length(q->distinctClause) != 1 || !select_only(q) || q->setOperations != NULL || legs[0].rel != legs[1].rel || legs[0].key != legs[1].key)
		return NULL;
	where = member_quals(q, (const Node *) co);
	g = ((RangeTblRef *) j->larg)->rtindex;
	m = ((RangeTblRef *) j->rarg)->rtindex;
	if (plain_rte(q, g, legs[0].rel) == NULL || plain_rte(q, m, legs[1].via_rel) == NULL || !is_var(linitial(co->args), g, legs[0].member) || !is_var(lsecond(co->args), m, legs[1].via_member))
		return NULL;
	foreach_ptr(Node, x, quals_of(j->quals))
	{
		if (join_clause(x, g, legs[1].member, m, legs[1].via_join))
			joined = true;
		else if (only_var(x, m))
			on_via = lappend(on_via, x);
		else
			return NULL;
	}
	if (!joined || !holds_predicate(legs[1].via_pred, on_via, m) || !split_conditions(where, g, legs[0].key, InvalidAttrNumber, &c) || c.key == NULL || !holds_predicate(legs[0].pred, c.rest, g) ||
		!holds_predicate(legs[1].pred, c.rest, g) || !paths_exclusive(legs))
		return NULL;
	get_atttypetypmodcoll(legs[0].rel, legs[0].member, &type, &typmod, &coll);
	{
		List	   *quals = copyObject(lcons(c.clause, c.rest));

		ChangeVarNodes((Node *) quals, g, 1, 0);
		return sift_agg_single_rel_query(copyObject(rt_fetch(g, q->rtable)), NIL,
										 (Node *) make_ands_explicit(quals),
										 list_make1(makeTargetEntry((Expr *) makeVar(1, legs[0].member, type, typmod, coll, 0), 1, NULL, false)));
	}
}

Query *
sift_agg_scope_match_two_paths(const Query *q, const SiftScopeLeg legs[2], bool once, const char **why)
{
	*why = NULL;
	return q->setOperations != NULL ? match_union(q, legs, once, why) : match_left(q, legs);
}

static bool
semi_joins(const PlannerInfo *root, Index pairs_relid)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->jointype == JOIN_SEMI && bms_equal(sj->min_righthand, bms_make_singleton(pairs_relid)))
			return true;
	return false;
}

/* the equality of ec is the one the scope keys its members by: of the default btree family of the member's type, and of a deterministic collation ('a' and 'A' differ) */
bool
sift_agg_scope_member_equality(const EquivalenceClass *ec, Oid type)
{
	return !ec->ec_broken && (!OidIsValid(ec->ec_collation) || get_collation_isdeterministic(ec->ec_collation)) &&
		list_member_oid(ec->ec_opfamilies, lookup_type_cache(type, TYPECACHE_BTREE_OPFAMILY)->btree_opf);
}

/*
 * s.member = f.fk by the member equality, and nothing else joins the two: the equivalence class of the two columns has no other member, but for a route, whose join runs as written (other
 * relations of the lookup hold the member too); no other equivalence class equates a column of pairs with one of fact
 */
static bool
joined_by_member(const ScopePlan *p, AttrNumber fk)
{
	const Relids allowed = p->folded != 0 ? bms_add_member(bms_copy(p->pairs->relids), p->folded) : p->pairs->relids;
	bool		found = false;

	foreach_node(EquivalenceClass, ec, p->root->eq_classes)
	{
		List	   *members = sift_ec_parent_members(ec);
		bool		has_fact = false,
					is_vars = true,
					has_folded_att = (p->folded_member_att == InvalidAttrNumber);
		Oid			pairs = InvalidOid;
		int			folded = 0;

		foreach_node(EquivalenceMember, em, members)
			folded += p->folded != 0 && bms_is_member(p->folded, em->em_relids);
		if (!ec->ec_has_const && !ec->ec_has_volatile && (p->route || list_length(members) - folded == 2))
		{
			foreach_node(EquivalenceMember, em, members)
			{
				const Var  *v = sift_agg_plain_var((const Node *) em->em_expr);

				if (v == NULL || !bms_is_empty(v->varnullingrels))
				{
					is_vars = false;
					break;
				}
				has_fact |= v->varno == p->fact->relid && v->varattno == fk;
				if (p->folded != 0 && p->folded_member_att != InvalidAttrNumber &&
					v->varno == p->folded && v->varattno == p->folded_member_att)
					has_folded_att = true;
				if (sift_agg_scope_pairs_attno(p, v) == p->leg.member)
					pairs = v->vartype;
			}
			if (is_vars && has_fact && has_folded_att && OidIsValid(pairs) && sift_agg_scope_member_equality(ec, pairs))
			{
				found = true;
				continue;
			}
		}
		if (!p->route && !(ec->ec_has_const && !ec->ec_broken) &&
			bms_overlap(ec->ec_relids, p->pairs->relids) &&
			(bms_overlap(ec->ec_relids, p->fact->relids) ||
			 (p->key_path == NULL && !bms_is_subset(ec->ec_relids, allowed))))
			return false;
	}
	return found;
}

bool
sift_agg_plain_table(const RangeTblEntry *rte)
{
	return rte->rtekind == RTE_RELATION && rte->relkind == RELKIND_RELATION && !rte->inh && rte->tablesample == NULL && rte->securityQuals == NIL;
}

bool
sift_agg_scope_plain_relation(PlannerInfo *root, RelOptInfo *rel)
{
	return rel != NULL && rel->reloptkind == RELOPT_BASEREL && sift_agg_plain_table(planner_rt_fetch(rel->relid, root)) && rel->lateral_relids == NULL && rel->joininfo == NIL;
}

/* An output of a planned sub-select that the statement does not read: PostgreSQL computes NULL in its place */
static bool
unread_output(const Expr *e)
{ return IsA(e, Const) && ((const Const *) e)->constisnull; }

static bool
plain_table_entry(const RangeTblEntry *rte)
{ return rte->rtekind == RTE_RELATION && rte->relkind == RELKIND_RELATION && !(rte->inh && has_subclass(rte->relid)) && rte->tablesample == NULL && rte->securityQuals == NIL; }

/* One table, its rows by one condition, its columns as they are: no row it says is another's (a security qual, a limit, a grouping, a second relation) */
static bool
single_table_query(const Query *q)
{
	if (q->commandType != CMD_SELECT || q->hasAggs || q->hasWindowFuncs || q->hasSubLinks || q->hasTargetSRFs || q->hasRowSecurity || q->groupClause != NIL || q->distinctClause != NIL ||
		q->sortClause != NIL || q->limitCount != NULL || q->limitOffset != NULL || q->setOperations != NULL || q->cteList != NIL || q->rowMarks != NIL || q->havingQual != NULL ||
		list_length(q->rtable) != 1 || list_length(q->jointree->fromlist) != 1 || !plain_table_entry(linitial(q->rtable)) || !IsA(linitial(q->jointree->fromlist), RangeTblRef))
		return false;
	foreach_node(TargetEntry, te, q->targetList)
		if (te->resjunk || !(IsA(te->expr, Var) ? ((Var *) te->expr)->varno == 1 : unread_output(te->expr)))
			return false;
	return true;
}

/* The pairs side that is a sub-select or a materialized CTE over one table: the query it computes; a sub-select as it was planned, with the conditions PostgreSQL pushed into it (those of a security
 * barrier view stay there) */
static Query *
pairs_subquery(PlannerInfo *root, const RelOptInfo *rel)
{
	const RangeTblEntry *rte = planner_rt_fetch(rel->relid, root);
	Query	   *q = NULL;

	if (rte->rtekind == RTE_SUBQUERY)
		q = rel->subroot != NULL ? rel->subroot->parse : rte->subquery;
	else if (rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup == 0)
		foreach_node(CommonTableExpr, cte, root->parse->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0)
				q = castNode(Query, cte->ctequery);
	return q;
}

/*
 * Did the statement write the pairs as the right side of IN or EXISTS: PostgreSQL makes an inner join of a semi join whose right side is unique, which counts a fact once all the same. A sub-select
 * it pulled up is a join with no range table entry, which the parser gives every join the statement writes
 */
static bool
written_semi(Node *n, Index pairs_relid)
{
	if (n == NULL)
		return false;
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, ((FromExpr *) n)->fromlist)
			if (written_semi(item, pairs_relid))
				return true;
		return false;
	}
	if (!IsA(n, JoinExpr))
		return false;
	if ((((JoinExpr *) n)->jointype == JOIN_SEMI || (((JoinExpr *) n)->jointype == JOIN_INNER && ((JoinExpr *) n)->rtindex == 0)) &&
		bms_is_member(pairs_relid, get_relids_in_jointree(((JoinExpr *) n)->rarg, false, false)))
		return true;
	return written_semi(((JoinExpr *) n)->larg, pairs_relid) || written_semi(((JoinExpr *) n)->rarg, pairs_relid);
}

/* The statement joins the two relations by one join, or by the semi join of IN or EXISTS: a member of the pairs of one key is there once, so a semi join keeps the rows an inner join does.
 * An outer or anti join is noted for the scope that matches the pairs to refuse */
bool
sift_agg_scope_pairs_joined(ScopePlan *p)
{
	const bool	has_semi = semi_joins(p->root, p->pairs->relid);
	bool		has_outer = false;

	foreach_node(SpecialJoinInfo, sj, p->root->join_info_list)
	{
		if (sj->jointype == JOIN_SEMI)
		{
			if (!bms_equal(sj->min_righthand, bms_make_singleton(p->pairs->relid)) &&
				!(p->folded != 0 && bms_equal(sj->min_righthand, bms_make_singleton(p->folded))))
				has_outer = true;
		}
		else if (sj->jointype == JOIN_LEFT)
		{
			if (bms_is_member(p->fact->relid, sj->syn_righthand) ||
				bms_is_member(p->pairs->relid, sj->syn_righthand) ||
				bms_num_members(sj->min_righthand) != 1 ||
				!bms_equal(sj->syn_righthand, sj->min_righthand))
				has_outer = true;
		}
		else if (sj->jointype != JOIN_INNER)
			has_outer = true;
	}
	p->semi = has_semi;
	p->written_once = p->semi || written_semi((Node *) p->root->parse->jointree, p->pairs->relid);
	p->once = p->written_once;
	p->outer = has_outer;
	return p->outer || !p->semi || has_semi;
}

/* The column of rel the only member of ec from rel is, 0 when it has none or another expression of it */
static AttrNumber
ec_column(const EquivalenceClass *ec, Index rel)
{
	AttrNumber	att = 0;

	foreach_node(EquivalenceMember, em, sift_ec_parent_members(ec))
	{
		const Var  *v = (const Var *) sift_agg_strip_relabel((Node *) em->em_expr);

		if (!bms_is_member(rel, em->em_relids))
			continue;
		if (att != 0 || !IsA(v, Var) || v->varno != rel || v->varlevelsup != 0)
			return 0;
		att = v->varattno;
	}
	return att;
}

/* b is the table of a read by conditions that include each of a's, and each class that equates a column of a holds the same column of b whose value cannot be NULL */
static bool
covers(PlannerInfo *root, const RelOptInfo *a, const RelOptInfo *b)
{
	if (b->reloptkind != RELOPT_BASEREL || !sift_agg_plain_table(planner_rt_fetch(b->relid, root)) ||
		planner_rt_fetch(a->relid, root)->relid != planner_rt_fetch(b->relid, root)->relid)
		return false;
	if (contain_volatile_functions((Node *) a->baserestrictinfo))
		return false;
	foreach_node(RestrictInfo, ri, a->baserestrictinfo)
	{
		Node	   *c = copyObject((Node *) ri->clause);
		bool		found = false;

		ChangeVarNodes(c, a->relid, b->relid, 0);
		foreach_node(RestrictInfo, rb, b->baserestrictinfo)
			found |= equal(c, rb->clause);
		if (!found)
			return false;
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		AttrNumber	acol,
					bcol;

		if (!bms_is_member(a->relid, ec->ec_relids))
			continue;
		acol = ec_column(ec, a->relid);
		bcol = ec_column(ec, b->relid);
		if (ec->ec_broken || ec->ec_has_volatile || acol <= 0 || acol != bcol)
			return false;
		if (!bms_is_member(bcol, b->notnullattnums))
			return false;
	}
	return true;
}

/*
 * The right side of the one semi join of the statement (IN, EXISTS) when the statement also joins its table by an inner join that covers it: every row the inner join keeps finds its own
 * row of the table on the right of the semi join, which so keeps every row and can be left out of the scope read (its join is the child's). 0: none
 */
Index
sift_agg_scope_folded_semi(PlannerInfo *root, Relids rels)
{
	const SpecialJoinInfo *sj = list_length(root->join_info_list) == 1 ? linitial(root->join_info_list) : NULL;
	RelOptInfo *semi;
	int			m,
				g = -1;

	if (sj == NULL || sj->jointype != JOIN_SEMI || !bms_get_singleton_member(sj->syn_righthand, &m) || !bms_is_member(m, rels))
		return 0;
	semi = root->simple_rel_array[m];
	if (semi == NULL || !sift_agg_scope_plain_relation(root, semi) || !agg_rel_security_ok(root, semi))
		return 0;
	while ((g = bms_next_member(rels, g)) >= 0)
		if (g != m && root->simple_rel_array[g] != NULL && covers(root, semi, root->simple_rel_array[g]))
			return m;
	return 0;
}

/*
 * When two scope semi-joins (or unique-reduced semi-joins) constrain the same integer member column of the fact table and neither is referenced outside its own filter and the member
 * equality, pick the wider one to verify at runtime (M(K) subset D) so the narrower scope can serve from its precomputed summary.
 */
Index
sift_agg_scope_cover_semi(PlannerInfo *root, Relids rels, AttrNumber *member_att_out)
{
	Relids		used = bms_union(pull_varnos(root, (Node *) root->parse->targetList),
								 pull_varnos(root, root->parse->havingQual));
	Index		best = 0;
	AttrNumber	best_att = InvalidAttrNumber;
	double		best_rows = -1.0;

	*member_att_out = InvalidAttrNumber;
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		List	   *members = sift_ec_parent_members(ec);
		int			ncand = 0,
					nother = 0;
		Index		ec_best = 0;
		AttrNumber	ec_att = InvalidAttrNumber;
		double		ec_rows = -1.0;

		if (ec->ec_broken || ec->ec_has_const || ec->ec_has_volatile || list_length(members) < 3)
			continue;
		foreach_node(EquivalenceMember, em, members)
		{
			const Var  *v = sift_agg_plain_var((const Node *) em->em_expr);
			RelOptInfo *rel;
			bool		other_ec = false;

			if (v == NULL || !bms_is_empty(v->varnullingrels) || !bms_is_member(v->varno, rels))
			{
				ncand = 0;
				break;
			}
			rel = root->simple_rel_array[v->varno];
			if (rel == NULL || !sift_agg_scope_plain_relation(root, rel) || !agg_rel_security_ok(root, rel) ||
				rel->cheapest_total_path == NULL || bms_is_member(v->varno, used) ||
				!(semi_joins(root, v->varno) || written_semi((Node *) root->parse->jointree, v->varno)) ||
				(v->vartype != INT2OID && v->vartype != INT4OID && v->vartype != INT8OID) ||
				!sift_agg_scope_member_equality(ec, v->vartype))
			{
				nother++;
				continue;
			}
			foreach_node(EquivalenceClass, oec, root->eq_classes)
				if (oec != ec && !(oec->ec_has_const && !oec->ec_broken) && bms_overlap(oec->ec_relids, rel->relids))
				{
					other_ec = true;
					break;
				}
			if (other_ec)
			{
				nother++;
				continue;
			}
			ncand++;
			if (rel->rows > ec_rows || (rel->rows == ec_rows && v->varno < ec_best))
			{
				ec_rows = rel->rows;
				ec_best = v->varno;
				ec_att = v->varattno;
			}
		}
		if (ncand >= 2 && nother >= 1 && ec_best != 0 && ec_rows > best_rows)
		{
			best_rows = ec_rows;
			best = ec_best;
			best_att = ec_att;
		}
	}
	bms_free(used);
	*member_att_out = best_att;
	return best;
}

/* The statement joins its two relations by an outer or an anti join (LEFT JOIN, NOT EXISTS): the scope that matches the pairs refuses it, and says so */
bool
sift_agg_scope_outer_join(const PlannerInfo *root)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->jointype != JOIN_SEMI && sj->jointype != JOIN_INNER)
			return true;
	return false;
}

/* A semi join names no key of the pairs and counts a member once: one key, or the keys of an array that the scan of their members reads once (the cubes of the keys add up) */
bool
sift_agg_scope_semi_ok(ScopePlan *p)
{
	return !(p->semi || p->once) || (sift_agg_scope_key_bound(p) && (!p->spec.key_array || p->spec.scan || p->spec.topk) && !p->spec.by_key);
}

/*
 * A security barrier view over the pairs relation without row-level security: the scope read evaluates no function of the statement over its rows, since its own conditions must be the
 * predicate of the pairs (sift_agg_scope_key_filter) and the statement may bind its key only
 */
static bool
barrier_view_ok(PlannerInfo *root, const RelOptInfo *rel)
{
	const RangeTblEntry *rte = planner_rt_fetch(rel->relid, root);
	const Query *q = rte->rtekind == RTE_SUBQUERY ? rte->subquery : NULL;

	if (q == NULL || !rte->security_barrier || rte->securityQuals != NIL || root->qual_security_level > 0 || agg_query_reads_rls(q))
		return false;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (ri->security_level > 0)
			return false;
	return true;
}

bool
sift_agg_scope_pairs_ok(ScopePlan *p)
{
	RelOptInfo *rel = p->pairs;

	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL || rel->lateral_relids != NULL ||
		!(agg_rel_security_ok(p->root, rel) || barrier_view_ok(p->root, rel)))
		return false;
	if (sift_agg_plain_table(planner_rt_fetch(rel->relid, p->root)))
		return true;
	p->pairs_query = pairs_subquery(p->root, rel);
	if (p->pairs_query != NULL && !single_table_query(p->pairs_query))
	{
		p->pairs_raw = rel->subroot != NULL ? rel->subroot->parse : p->pairs_query;
		p->pairs_query = NULL;
	}
	return p->pairs_query != NULL || p->pairs_raw != NULL;
}

static bool
reads_rel_walker(Node *n, Oid *rel)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
		return query_tree_walker((Query *) n, reads_rel_walker, rel, QTW_EXAMINE_RTES_BEFORE);
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_RELATION && ((RangeTblEntry *) n)->relid == *rel;
	return expression_tree_walker(n, reads_rel_walker, rel);
}

/* Why the pairs side the statement names is not the pairs of a scope whose paths are legs: it reads their relation in another form */
static void
refuse_form(ScopePlan *p, const SiftScopeLeg *legs, int nlegs)
{
	Oid			rel = legs[0].rel;
	const Query *written = planner_rt_fetch(p->pairs->relid, p->root)->subquery;
	const RangeTblEntry *only = p->pairs_raw != NULL && written != NULL && list_length(written->rtable) == 1 ? linitial(written->rtable) : NULL;

	if (p->why != NULL)
		return;
	if (p->pairs_raw == NULL && nlegs == 2 && planner_rt_fetch(p->pairs->relid, p->root)->relid == rel)
		p->why = "the pairs of the scope are the union of two paths: a join to one of its relations is not the pair set";
	else if (only != NULL && only->rtekind == RTE_RELATION && only->relid == rel && ((only->inh && has_subclass(rel)) || only->tablesample != NULL))
		p->why = "the view over the scope relation reads its child tables or a sample of it: their rows are rows of the join, not pairs";
	else if (p->pairs_raw != NULL && reads_rel_walker((Node *) p->pairs_raw, &rel))
		p->why = sift_agg_scope_why_subselect;
}

/* The output column of a UNION of the two paths that is the scope key (0: none) */
static AttrNumber
union_key_col(const Query *u, const SiftScopeLeg *leg)
{
	const Query *a = rt_fetch(((RangeTblRef *) ((SetOperationStmt *) u->setOperations)->larg)->rtindex, u->rtable)->subquery;

	foreach_node(TargetEntry, te, a->targetList)
		if (IsA(te->expr, Var) && ((Var *) te->expr)->varattno == leg->key && rt_fetch(((Var *) te->expr)->varno, a->rtable)->relid == leg->rel)
			return te->resno;
	return InvalidAttrNumber;
}

/* Why the union the statement wrote, which is the two paths of the scope, is not once planned: a condition of the statement on it other than the binding of the key went into its arms */
static const char *
union_condition_why(const ScopePlan *p, const Query *written, const SiftScopeLeg *leg)
{
	const AttrNumber key = union_key_col(written, leg);
	Expr	   *k;

	foreach_ptr(Node, c, quals_of(p->root->parse->jointree->quals))
		if (bms_equal(pull_varnos(p->root, c), bms_make_singleton(p->pairs->relid)) && !key_clause(c, p->pairs->relid, key, &k))
			return psprintf("the union of the two paths of the scope has another condition: %s", sift_agg_deparse_planning(p->root, c, true));
	return NULL;
}

/* The pairs of a scope of two paths the planned sub-select is, its first path standing for it; why it is not */
static Query *
match_planned(ScopePlan *p, const SiftScopeLeg legs[2])
{
	const Query *written = planner_rt_fetch(p->pairs->relid, p->root)->subquery;
	const char *why,
			   *ignored;
	Query	   *q = sift_agg_scope_match_two_paths(p->pairs_raw, legs, p->once, &why);
	Oid			rel = legs[0].rel;

	if (q == NULL && written != NULL && written != p->pairs_raw && written->setOperations != NULL && sift_agg_scope_match_two_paths(written, legs, p->once, &ignored) != NULL)
		why = union_condition_why(p, written, &legs[0]);
	if (p->why == NULL && reads_rel_walker((Node *) p->pairs_raw, &rel))
		p->why = why;
	return q;
}

static Oid
pairs_table(const ScopePlan *p)
{
	return p->pairs_query != NULL ? ((RangeTblEntry *) linitial(p->pairs_query->rtable))->relid : planner_rt_fetch(p->pairs->relid, p->root)->relid;
}

/* Does scope ord of the relation summarize the pairs relation: its paths, unique pairs, every row of the relation a pair, a key the summary codes, the facts joined by its member */
bool
sift_agg_scope_matches(ScopePlan *p, int ord)
{
	SiftScopeLeg legs[2];
	Relation	owner = p->summary != NULL ? p->summary : p->irel;
	const int	nlegs = sift_scope_legs(owner, ord, legs);
	AttrNumber	fk;

	p->once = p->written_once;
	p->pairs_member_att = InvalidAttrNumber;
	p->member_cover_path = NULL;
	p->spec.has_member_rel = false;
	if (p->pairs_raw != NULL && (p->pairs_query = nlegs == 2 ? match_planned(p, legs) : NULL) == NULL)
		sift_agg_scope_match_mat_cte(p, legs, nlegs, &p->pairs_query);
	p->once = p->once || (p->pairs_query != NULL && p->pairs_raw != NULL && list_length(p->pairs_raw->targetList) == 1);
	if ((nlegs != (p->pairs_raw != NULL ? 2 : 1) && !p->spec.has_member_rel) || (p->pairs_raw != NULL && p->pairs_query == NULL) || legs[0].rel != pairs_table(p))
	{
		refuse_form(p, legs, nlegs);
		return false;
	}
	if (p->outer)
	{
		if (p->why == NULL)
			p->why = "the scope relation is not joined by an inner or semi join (IN, EXISTS)";
		return false;
	}
	if (sift_scope_pairs_multiset(owner, sift_scope_specs(owner)->s[ord]) ||
		!(p->summary != NULL ? p->scope->derived_layout(p->irel, p->summary, &p->layout) : p->scope->layout(p->irel, ord, &p->layout)))
		return false;
	p->spec.summary_gen = p->layout.summary_gen;
	p->leg = legs[0];
	p->spec.key_type = get_atttype(p->leg.rel, p->leg.key);
	if (!p->scope->key_codes(p->spec.key_type, p->spec.key_type))
		return false;
	fk = sift_agg_scope_fact_attno(p, p->layout.member_col);
	if (joined_by_member(p, fk))
	{
		if (p->folded != 0 && p->folded_member_att != InvalidAttrNumber)
		{
			RelOptInfo *crel = p->root->simple_rel_array[p->folded];
			Oid			mtype;
			int32		mtypmod;
			Oid			mcollid;
			Var		   *mv;
			PathTarget *pt;

			if (p->spec.has_member_rel || crel == NULL || crel->cheapest_total_path == NULL)
				return false;
			get_atttypetypmodcoll(planner_rt_fetch(p->folded, p->root)->relid, p->folded_member_att, &mtype, &mtypmod, &mcollid);
			mv = makeVar(p->folded, p->folded_member_att, mtype, mtypmod, mcollid, 0);
			pt = create_empty_pathtarget();
			add_column_to_pathtarget(pt, (Expr *) mv, 0);
			set_pathtarget_cost_width(p->root, pt);
			p->member_cover_path = (Path *) create_projection_path(p->root, crel, crel->cheapest_total_path, pt);
			p->spec.has_member_rel = true;
			p->spec.has_member_subset = true;
		}
		return true;
	}
	if (p->why == NULL)
		p->why = psprintf("the join is not by the declared member column %s and the declared column %s of the scanned table", get_attname(p->leg.rel, p->leg.member, false),
						  get_attname(planner_rt_fetch(p->fact->relid, p->root)->relid, fk, false));
	return false;
}
