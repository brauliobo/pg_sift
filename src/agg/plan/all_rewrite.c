/*
 * agg/plan/all_rewrite.c - pre-planner rewrite of `x <> ALL (SELECT y FROM ...)` (agg/plan/flat_rewrite.h):
 * - correlated in top-level WHERE when both x and y are proven non-nullable (and subquery is plain non-raising):
 *   `NOT EXISTS (SELECT 1 FROM ... WHERE ... AND x = y)`, which PostgreSQL lowers to an anti-join (JOIN_ANTI -> SAGG_J_ANTI_EQUI);
 * - uncorrelated anywhere when <> has a strict hashable equality negator = (and non-raising):
 *   `NOT (x = ANY (SELECT y FROM ...))`, which PostgreSQL plans as a hashed SubPlan preserving exact 3VL NULL semantics.
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "agg/agg.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"
#include "core/compat.h"

/* Does outer join structure under jt potentially NULL relation rti? */
static bool
may_be_nulled_in_tree(const Node *jt, Index rti, bool under_nulling)
{
	const JoinExpr *j;

	if (jt == NULL)
		return false;
	if (IsA(jt, RangeTblRef))
		return under_nulling && ((const RangeTblRef *) jt)->rtindex == rti;
	if (IsA(jt, FromExpr))
	{
		foreach_ptr(Node, item, ((const FromExpr *) jt)->fromlist)
			if (may_be_nulled_in_tree(item, rti, under_nulling))
				return true;
		return false;
	}
	if (!IsA(jt, JoinExpr))
		return true;
	j = (const JoinExpr *) jt;
	if (j->jointype == JOIN_FULL || j->jointype == JOIN_RIGHT)
		return may_be_nulled_in_tree(j->larg, rti, true) || may_be_nulled_in_tree(j->rarg, rti, true);
	if (j->jointype == JOIN_LEFT)
		return may_be_nulled_in_tree(j->larg, rti, under_nulling) || may_be_nulled_in_tree(j->rarg, rti, true);
	if (j->jointype == JOIN_INNER)
		return may_be_nulled_in_tree(j->larg, rti, under_nulling) || may_be_nulled_in_tree(j->rarg, rti, under_nulling);
	return true;
}

static bool
single_att_notnull(Oid relid, AttrNumber att)
{
	HeapTuple	tp;
	bool		nn;

	tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(relid), Int16GetDatum(att));
	nn = HeapTupleIsValid(tp) && !((Form_pg_attribute) GETSTRUCT(tp))->attisdropped &&
		((Form_pg_attribute) GETSTRUCT(tp))->attnotnull && sift_att_notnull_validated(relid, att);
	if (HeapTupleIsValid(tp))
		ReleaseSysCache(tp);
	return nn;
}

static bool
rel_att_notnull(const RangeTblEntry *rte, AttrNumber att)
{
	const char *colname;
	List	   *rels;

	if (att < 0)
		return true;
	if (att == 0 || (colname = get_attname(rte->relid, att, true)) == NULL)
		return false;
	rels = rte->inh ? find_all_inheritors(rte->relid, AccessShareLock, NULL) : list_make1_oid(rte->relid);
	foreach_oid(oid, rels)
	{
		const char	relkind = get_rel_relkind(oid);
		const AttrNumber catt = oid == rte->relid ? att : get_attnum(oid, colname);

		if (relkind == RELKIND_FOREIGN_TABLE ||
			(relkind != RELKIND_RELATION && relkind != RELKIND_PARTITIONED_TABLE && relkind != RELKIND_MATVIEW) ||
			catt <= 0 || !single_att_notnull(oid, catt))
			return false;
	}
	return true;
}

static bool
expr_proven_notnull(const Query *q, const Node *e)
{
	const Var  *v;
	const RangeTblEntry *rte;
	List	   *nn;

	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	if (e == NULL)
		return false;
	if (IsA(e, Const))
		return !((const Const *) e)->constisnull;
	if (!IsA(e, Var))
		return false;
	v = (const Var *) e;
	if (v->varlevelsup != 0 || !bms_is_empty(v->varnullingrels) || v->varno < 1 || v->varno > (Index) list_length(q->rtable))
		return false;
	if (may_be_nulled_in_tree((const Node *) q->jointree, v->varno, false))
		return false;
	rte = rt_fetch(v->varno, q->rtable);
	if (rte->rtekind == RTE_RELATION && rel_att_notnull(rte, v->varattno))
		return true;
	if (q->jointree == NULL || q->jointree->quals == NULL)
		return false;
	nn = find_nonnullable_vars(q->jointree->quals);
	return v->varno < (Index) list_length(nn) &&
		bms_is_member(v->varattno - FirstLowInvalidHeapAttributeNumber, list_nth(nn, v->varno));
}

static const TargetEntry *
single_output(const Query *q)
{
	const TargetEntry *out = NULL;

	foreach_node(TargetEntry, te, q->targetList)
	{
		if (te->resjunk)
			continue;
		if (out != NULL)
			return NULL;
		out = te;
	}
	return out;
}

static bool
plain_anti_sub(const Query *sub)
{
	return sub->commandType == CMD_SELECT && sub->setOperations == NULL && !sub->hasAggs && sub->groupClause == NIL &&
		sub->groupingSets == NIL && sub->havingQual == NULL && !sub->hasWindowFuncs && !sub->hasTargetSRFs &&
		sub->distinctClause == NIL && sub->limitCount == NULL && sub->limitOffset == NULL && sub->cteList == NIL &&
		sub->rowMarks == NIL && sub->jointree != NULL && list_length(sub->jointree->fromlist) >= 1 &&
		!contain_volatile_functions((Node *) sub) && !agg_node_may_raise((Node *) sub);
}

static bool
all_eq_op(const SubLink *sl, OpExpr **op_out, Oid *eq_out)
{
	OpExpr	   *op;
	Oid			eq;

	if (sl->subLinkType != ALL_SUBLINK || !IsA(sl->testexpr, OpExpr) || !IsA(sl->subselect, Query))
		return false;
	op = (OpExpr *) sl->testexpr;
	if (list_length(op->args) != 2 || !IsA(lsecond(op->args), Param) ||
		((const Param *) lsecond(op->args))->paramkind != PARAM_SUBLINK ||
		((const Param *) lsecond(op->args))->paramid != 1 || op->opno >= FirstNormalObjectId)
		return false;
	eq = get_negator(op->opno);
	if (!OidIsValid(eq) || eq >= FirstNormalObjectId || !op_strict(op->opno) || !op_strict(eq) ||
		!op_hashjoinable(eq, exprType(linitial(op->args))))
		return false;
	if (contain_volatile_functions((Node *) sl) || agg_node_may_raise((Node *) sl->testexpr))
		return false;
	*op_out = op;
	*eq_out = eq;
	return true;
}

static Node *
rewrite_correlated_anti(const Query *outer_q, const SubLink *sl, const OpExpr *op, Oid eq_op)
{
	const Query *sub = (const Query *) sl->subselect;
	const TargetEntry *te;
	const Node *lhs = linitial(op->args);
	Query	   *nsub;
	Node	   *lhs_sub;
	Expr	   *eq;
	SubLink    *ex;

	if (!plain_anti_sub(sub) || (te = single_output(sub)) == NULL || agg_node_may_raise((Node *) te->expr) ||
		contain_vars_of_level((Node *) lhs, 1) || contain_volatile_functions((Node *) lhs) ||
		contain_agg_clause((Node *) lhs) || contain_window_function((Node *) lhs) ||
		checkExprHasSubLink((Node *) lhs) || agg_node_may_raise((Node *) lhs) ||
		!expr_proven_notnull(outer_q, lhs) || !expr_proven_notnull(sub, (const Node *) te->expr))
		return NULL;
	nsub = copyObject((Query *) sub);
	lhs_sub = copyObject((Node *) lhs);
	IncrementVarSublevelsUp(lhs_sub, 1, 0);
	eq = make_opclause(eq_op, BOOLOID, false, (Expr *) lhs_sub, (Expr *) copyObject(te->expr), InvalidOid, op->inputcollid);
	((OpExpr *) eq)->opfuncid = get_opcode(eq_op);
	nsub->jointree->quals = nsub->jointree->quals == NULL ? (Node *) eq : (Node *) make_and_qual(nsub->jointree->quals, (Node *) eq);
	nsub->targetList = list_make1(makeTargetEntry((Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(1), false, true),
												  1, NULL, false));
	ex = makeNode(SubLink);
	ex->subLinkType = EXISTS_SUBLINK;
	ex->subselect = (Node *) nsub;
	ex->location = sl->location;
	return (Node *) make_notclause((Expr *) ex);
}

static Node *
rewrite_uncorrelated_any(const SubLink *sl, const OpExpr *op, Oid eq_op)
{
	const Query *sub = (const Query *) sl->subselect;
	OpExpr	   *eq;
	SubLink    *any;

	if (contain_vars_of_level((Node *) sub, 1) || agg_node_may_raise((Node *) sub))
		return NULL;
	eq = (OpExpr *) make_opclause(eq_op, BOOLOID, false, copyObject(linitial(op->args)), copyObject(lsecond(op->args)),
								  InvalidOid, op->inputcollid);
	eq->opfuncid = get_opcode(eq_op);
	any = copyObject((SubLink *) sl);
	any->subLinkType = ANY_SUBLINK;
	any->testexpr = (Node *) eq;
	return (Node *) make_notclause((Expr *) any);
}

typedef struct AllWalk
{
	const Query *q;
	bool		found;
	bool		in_where_conj;
} AllWalk;

static Node *
walk_expr(Node *n, AllWalk *w)
{
	bool		saved_conj = w->in_where_conj;
	Node	   *out;

	if (n == NULL)
		return NULL;
	SIFT_SKIP_CONST_LIST(n, n);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		const Query *saved_q = w->q;

		w->q = q;
		w->in_where_conj = false;
		if (q->commandType == CMD_SELECT && q->rowMarks == NIL && q->hasSubLinks)
		{
			if (q->jointree != NULL && q->jointree->quals != NULL)
			{
				List	   *quals = NIL;

				foreach_ptr(Node, c, make_ands_implicit((Expr *) q->jointree->quals))
				{
					w->in_where_conj = true;
					c = walk_expr(c, w);
					quals = lappend(quals, c);
				}
				w->in_where_conj = false;
				q->jointree->quals = (Node *) make_ands_explicit(quals);
			}
		}
		if (q->commandType == CMD_SELECT && q->rowMarks == NIL)
		{
			q->targetList = (List *) walk_expr((Node *) q->targetList, w);
			q->havingQual = walk_expr(q->havingQual, w);
			foreach_node(CommonTableExpr, cte, q->cteList)
				cte->ctequery = walk_expr(cte->ctequery, w);
			foreach_node(RangeTblEntry, rte, q->rtable)
			{
				if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier)
					rte->subquery = (Query *) walk_expr((Node *) rte->subquery, w);
#if PG_VERSION_NUM >= 180000
				else if (rte->rtekind == RTE_GROUP)
					rte->groupexprs = (List *) walk_expr((Node *) rte->groupexprs, w);
#endif
			}
			if (q->setOperations != NULL)
				q->setOperations = walk_expr(q->setOperations, w);
		}
		w->q = saved_q;
		w->in_where_conj = saved_conj;
		return (Node *) q;
	}
	if (IsA(n, SubLink))
	{
		SubLink    *sl = (SubLink *) n;
		OpExpr	   *op;
		Oid			eq_op;
		Node	   *rep = NULL;

		w->in_where_conj = false;
		if (all_eq_op(sl, &op, &eq_op))
		{
			if (contain_vars_of_level(sl->subselect, 1))
			{
				if (saved_conj && w->q != NULL)
					rep = rewrite_correlated_anti(w->q, sl, op, eq_op);
			}
			else
				rep = rewrite_uncorrelated_any(sl, op, eq_op);
		}
		if (rep != NULL)
		{
			w->found = true;
			return walk_expr(rep, w);
		}
		sl->subselect = walk_expr(sl->subselect, w);
		sl->testexpr = walk_expr(sl->testexpr, w);
		w->in_where_conj = saved_conj;
		return (Node *) sl;
	}
	w->in_where_conj = false;
	out = expression_tree_mutator(n, walk_expr, w);
	w->in_where_conj = saved_conj;
	return out;
}

bool
sift_agg_all_sublink_rewrite(Query *q)
{
	AllWalk		w = {.q = q};

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL)
		return false;
	walk_expr((Node *) q, &w);
	return w.found;
}

/* EXISTS of a sub-select the planner pulls up as a semi join: any other is a sub-plan run for each row in WHERE */
static bool
semi_subselect(const Query *q)
{
	return !q->hasAggs && !q->hasWindowFuncs && !q->hasTargetSRFs && q->groupClause == NIL && q->havingQual == NULL && q->limitCount == NULL && q->limitOffset == NULL &&
		q->setOperations == NULL && q->cteList == NIL;
}

static Node *
strip_key(Node *n)
{
	while (IsA(n, RelabelType) && ((RelabelType *) n)->resultcollid == exprCollation((Node *) ((RelabelType *) n)->arg))
		n = (Node *) ((RelabelType *) n)->arg;
	return n;
}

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

static bool
group_equality(Query *q, const OpExpr *op, const Var *v)
{
	SortGroupClause *sgc = key_clause(q, v);

	return sgc != NULL && equality_ops_are_compatible(op->opno, sgc->eqop) && op->inputcollid == v->varcollid;
}

static bool
image_key(Query *q, const Var *v)
{
	return key_clause(q, v) != NULL && agg_type_equal_image(v->vartype, v->varcollid);
}

typedef struct KeyReads
{
	Query	   *q;
	int			depth;
} KeyReads;

static bool
reads_beyond_keys(Node *n, KeyReads *k)
{
	bool		r;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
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

static bool
having_to_where(Query *q)
{
	List	   *keep = NIL,
			   *rows = NIL;

	if (q->commandType != CMD_SELECT || q->havingQual == NULL || !q->hasSubLinks || q->groupClause == NIL || q->groupingSets != NIL)
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) q->havingQual))
	{
		if (row_condition(q, c))
			rows = lappend(rows, sift_agg_ungroup_expr(q, c));
		else
			keep = lappend(keep, c);
	}
	if (rows == NIL)
		return false;
	q->havingQual = keep == NIL ? NULL : (Node *) make_ands_explicit(keep);
	q->jointree->quals = (Node *) make_ands_explicit(list_concat(make_ands_implicit((Expr *) q->jointree->quals), rows));
	return true;
}

static bool
group_condition(Query *q, Node *c)
{
	KeyReads	k = {q, 0};
	const Node *test = is_notclause(c) ? (Node *) get_notclausearg((Expr *) c) : c;

	return !IsA(test, SubLink) && checkExprHasSubLink(c) && contain_vars_of_level(c, 0) && !contain_volatile_functions(c) && !reads_beyond_keys(c, &k);
}

static bool
where_to_having(Query *q)
{
	List	   *keep = NIL,
			   *groups = NIL;

	if (q->commandType != CMD_SELECT || q->jointree->quals == NULL || !q->hasSubLinks || q->groupClause == NIL || q->groupingSets != NIL ||
		agg_node_may_raise((Node *) list_make2(q->targetList, q->havingQual)))
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) q->jointree->quals))
	{
		if (group_condition(q, c))
			groups = lappend(groups, c);
		else
			keep = lappend(keep, c);
	}
	if (groups == NIL)
		return false;
	q->jointree->quals = keep == NIL ? NULL : (Node *) make_ands_explicit(keep);
	q->havingQual = (Node *) make_ands_explicit(list_concat(make_ands_implicit((Expr *) q->havingQual), groups));
	return true;
}

static bool
having_walker(Node *n, bool *found)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, having_walker, found);
	*found |= having_to_where((Query *) n);
	*found |= where_to_having((Query *) n);
	return query_tree_walker((Query *) n, having_walker, found, 0);
}

bool
sift_agg_having_to_where(Query *q)
{
	bool		found = false;

	if (q->commandType == CMD_SELECT && q->rowMarks == NIL)
		having_walker((Node *) q, &found);
	return found;
}
