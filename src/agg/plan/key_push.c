/*
 * agg/plan/key_push.c - the keys of a filtered table joined to a grouped sub-select are looked up before the groups are made.
 * `FROM (SELECT k, count(*) FROM f GROUP BY k) a JOIN d ON d.id = a.k WHERE d.name = 'x'` makes every group of f and keeps the ones d has a row for. Every row of a group has its key, so
 * the sub-select can ask for those groups alone: `WHERE k IN (SELECT id FROM d WHERE d.name = 'x')` is a semi join the planner answers with a few probes of an index of f, where the groups
 * of the whole table cost a scan. The join above stays as written. Only an inner join drops the groups d has no row for, and only a sub-select that cuts no groups itself (LIMIT, a window,
 * DISTINCT, grouping sets) has groups that can be chosen first; a security barrier view is never given a condition of the statement. d is a table of keys picked by a filter, under no
 * policy, whose equality keeps or drops every row of a group alike (the collation of the group, or one whose equal values are the same bytes); an equality of two columns whose
 * collations conflict has none, and raises when it compares.
 */
#include "postgres.h"

#include "catalog/pg_class.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/jsonpath.h"
#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/key_push.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"

/* the entries of the inner joins of the FROM list (their ON conditions and the WHERE test the same rows) and their conditions */
static void
inner_items(Node *n, List **rtis, List **quals)
{
	if (IsA(n, RangeTblRef))
		*rtis = lappend_int(*rtis, ((RangeTblRef *) n)->rtindex);
	else if (IsA(n, FromExpr) || (IsA(n, JoinExpr) && ((JoinExpr *) n)->jointype == JOIN_INNER))
	{
		Node	   *q = IsA(n, FromExpr) ? ((FromExpr *) n)->quals : ((JoinExpr *) n)->quals;

		if (q != NULL)
			*quals = list_concat(*quals, make_ands_implicit((Expr *) q));
		if (IsA(n, FromExpr))
			foreach_ptr(Node, x, ((FromExpr *) n)->fromlist)
				inner_items(x, rtis, quals);
		else
		{
			inner_items(((JoinExpr *) n)->larg, rtis, quals);
			inner_items(((JoinExpr *) n)->rarg, rtis, quals);
		}
	}
}

/* a sub-select whose rows are its groups (optionally with partition-isolated windows), each with its key */
static bool
groups_only(const Query *sub)
{
	return sub->commandType == CMD_SELECT && sub->setOperations == NULL && sub->groupClause != NIL && sub->groupingSets == NIL && !sub->hasSubLinks &&
		sub->limitCount == NULL && sub->limitOffset == NULL && sub->distinctClause == NIL && !sub->hasTargetSRFs && sub->rowMarks == NIL;
}

/* true when dropping whole partitions before grouping/windowing in sub cannot hide an error or side effect */
static bool
window_sub_quiet(Query *sub)
{
	if (contain_volatile_functions((Node *) sub->targetList) ||
		contain_volatile_functions(sub->havingQual) ||
		(sub->jointree != NULL &&
		 (contain_volatile_functions((Node *) sub->jointree) ||
		  agg_query_qual_may_raise(sub, (Node *) sub->jointree))) ||
		agg_query_sorts_raise(sub) ||
		agg_query_expr_may_raise(sub, (Node *) sub->targetList) ||
		(sub->havingQual != NULL && agg_query_expr_may_raise(sub, sub->havingQual)))
		return false;
	foreach_node(WindowClause, wc, sub->windowClause)
		if (contain_volatile_functions(wc->startOffset) || contain_volatile_functions(wc->endOffset))
			return false;
	return true;
}

/* the expression the sub-select groups by that its output column attno is, else NULL */
static Node *
group_key_of(Query *sub, AttrNumber attno)
{
	TargetEntry *te;
	Node	   *e;

	if (attno < 1 || attno > list_length(sub->targetList))
		return NULL;
	te = list_nth_node(TargetEntry, sub->targetList, attno - 1);
	e = sift_agg_ungroup_expr(sub, (Node *) te->expr);
	if (te->resjunk || te->ressortgroupref == 0 || contain_volatile_functions(e))
		return NULL;
	foreach_node(SortGroupClause, sgc, sub->groupClause)
		if (sgc->tleSortGroupRef == te->ressortgroupref)
		{
			if (sub->hasWindowFuncs && (!sift_agg_window_isolates_key(sub, sgc->tleSortGroupRef, e) || !window_sub_quiet(sub)))
				return NULL;
			return e;
		}
	return NULL;
}

/* `d.col = a.col` by the default equality of their type, d and a the entries: the two columns, d's first */
static bool
join_equality(Node *c, Index d, Index a, Var **dv, Var **av)
{
	OpExpr	   *op = (OpExpr *) c;
	Var		   *l,
			   *r;

	if (!IsA(c, OpExpr) || list_length(op->args) != 2 || !IsA(sift_strip_relabel(linitial(op->args)), Var) || !IsA(sift_strip_relabel(lsecond(op->args)), Var))
		return false;
	l = (Var *) sift_strip_relabel(linitial(op->args));
	r = (Var *) sift_strip_relabel(lsecond(op->args));
	if (l->varno == a)
	{
		Var		   *t = l;

		l = r;
		r = t;
	}
	if (l->varno != d || r->varno != a || l->varlevelsup != 0 || r->varlevelsup != 0 || l->varattno <= 0 || r->varattno <= 0 || l->vartype != r->vartype ||
		lookup_type_cache(l->vartype, TYPECACHE_EQ_OPR)->eq_opr != op->opno)
		return false;
	*dv = l;
	*av = r;
	return true;
}

/* `key = ANY (SELECT d.col FROM d WHERE dconds)`, the sublink a parsed IN makes; d is entry 1 of the sub-select, with its permission entry if it has one */
SubLink *
sift_agg_key_sublink(Query *q, RangeTblEntry *drte, Index d, Var *dv, Node *key, OpExpr *eq, List *dconds)
{
	Query	   *k;
	SubLink    *sl = makeNode(SubLink);
	OpExpr	   *op = copyObject(eq);
	Param	   *p = makeNode(Param);
	RangeTblEntry *rte = copyObject(drte);
	Var		   *out = copyObject(dv);
	List	   *quals = copyObject(dconds);

	ChangeVarNodes((Node *) quals, d, 1, 0);
	out->varno = out->varnosyn = 1;
	rte->perminfoindex = drte->perminfoindex == 0 ? 0 : 1;
	k = sift_agg_single_rel_query(rte, drte->perminfoindex == 0 ? NIL : list_make1(copyObject(getRTEPermissionInfo(q->rteperminfos, drte))),
								  (Node *) make_ands_explicit(quals),
								  list_make1(makeTargetEntry((Expr *) out, 1, "k", false)));
	p->paramkind = PARAM_SUBLINK;
	p->paramid = 1;
	p->paramtype = dv->vartype;
	p->paramtypmod = dv->vartypmod;
	p->paramcollid = dv->varcollid;
	p->location = -1;
	op->args = ((Var *) sift_strip_relabel(linitial(op->args)))->varno == d ? list_make2(p, copyObject(key)) : list_make2(copyObject(key), p);
	sl->subLinkType = ANY_SUBLINK;
	sl->testexpr = (Node *) op;
	sl->operName = list_make1(makeString("="));
	sl->subselect = (Node *) k;
	sl->location = -1;
	return sl;
}

/* a constant of the statement: a literal, a parameter, a list of them */
static bool
fixed_operand(Node *n)
{
	n = sift_strip_relabel(n);
	if (IsA(n, ArrayExpr))
	{
		foreach_ptr(Node, e, ((ArrayExpr *) n)->elements)
			if (!fixed_operand(e))
				return false;
		return true;
	}
	return IsA(n, Const) || (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXTERN);
}

/* `col op constant`: a condition that picks rows of the table of keys */
static bool
picks_rows(Node *c)
{
	List	   *args = IsA(c, OpExpr) ? ((OpExpr *) c)->args : IsA(c, ScalarArrayOpExpr) ? ((ScalarArrayOpExpr *) c)->args : NIL;

	if (IsA(c, BoolExpr) && ((BoolExpr *) c)->boolop == NOT_EXPR)
		c = linitial(((BoolExpr *) c)->args);
	if (IsA(c, NullTest))
		return !((NullTest *) c)->argisrow && IsA(sift_strip_relabel((Node *) ((NullTest *) c)->arg), Var);
	if (IsA(c, Var))
		return ((Var *) c)->vartype == BOOLOID;
	return list_length(args) == 2 && ((IsA(sift_strip_relabel(linitial(args)), Var) && fixed_operand(lsecond(args))) ||
									  (IsA(sift_strip_relabel(lsecond(args)), Var) && fixed_operand(linitial(args))));
}

/* the conditions of d alone (no other entry, no sub-select, nothing volatile), NIL when none picks rows */
static List *
alone_conds(List *quals, Index d, Node *join)
{
	List	   *r = NIL;
	bool		picks = false;

	foreach_ptr(Node, c, quals)
	{
		Bitmapset  *rels = pull_varnos_of_level(NULL, c, 0);

		if (c == join || checkExprHasSubLink(c) || contain_volatile_functions(c) || contain_vars_of_level(c, 1) || bms_membership(rels) != BMS_SINGLETON || !bms_is_member(d, rels))
			continue;
		r = lappend(r, c);
		picks |= picks_rows(c);
	}
	return picks ? r : NIL;
}

/* `key = ANY (ARRAY(SELECT d.col FROM d WHERE dconds))` for a partition-isolated window sub-select */
static Node *
make_key_array_saop(RangeTblEntry *drte, List *perminfos, Index d, Var *dv, Node *key, Oid opno, Oid inputcollid, List *dconds)
{
	Query	   *k;
	SubLink    *arr;
	ScalarArrayOpExpr *saop;
	RangeTblEntry *rte;
	Var		   *out;
	List	   *quals;

	if (!OidIsValid(get_array_type(dv->vartype)))
		return NULL;
	rte = copyObject(drte);
	out = copyObject(dv);
	quals = copyObject(dconds);
	if (d != 1)
	{
		ChangeVarNodes((Node *) quals, d, 1, 0);
		out->varno = out->varnosyn = 1;
	}
	rte->perminfoindex = perminfos == NIL ? 0 : 1;
	k = sift_agg_single_rel_query(rte, perminfos, (Node *) make_ands_explicit(quals),
								  list_make1(makeTargetEntry((Expr *) out, 1, "k", false)));
	arr = makeNode(SubLink);
	arr->subLinkType = ARRAY_SUBLINK;
	arr->subselect = (Node *) k;
	arr->location = -1;
	saop = makeNode(ScalarArrayOpExpr);
	saop->opno = opno;
	saop->opfuncid = get_opcode(opno);
	saop->useOr = true;
	saop->inputcollid = inputcollid;
	saop->args = list_make2(copyObject(key), arr);
	saop->location = -1;
	return (Node *) saop;
}

/* `key = ANY (ARRAY(SELECT d.col FROM d WHERE dconds))` for an inner-joined key table d */
static Node *
key_array_pred(Query *q, RangeTblEntry *drte, Index d, Var *dv, Node *key, OpExpr *eq, List *dconds)
{
	Oid			opno = eq->opno;
	List	   *perminfos = drte->perminfoindex == 0 ? NIL : list_make1(copyObject(getRTEPermissionInfo(q->rteperminfos, drte)));

	if (((Var *) sift_strip_relabel(linitial(eq->args)))->varno == d)
	{
		opno = get_commutator(opno);
		if (!OidIsValid(opno))
			return NULL;
	}
	return make_key_array_saop(drte, perminfos, d, dv, key, opno, eq->inputcollid, dconds);
}

/* the lookup of the keys of d for the sub-select of entry a, NULL: d is no filtered table of keys joined to a group key of a */
static Node *
keys_of(Query *q, List *quals, Index a, Index d)
{
	RangeTblEntry *drte = rt_fetch(d, q->rtable);
	Query	   *sub = rt_fetch(a, q->rtable)->subquery;
	Var		   *dv,
			   *av;
	List	   *dconds;

	if (d == a || drte->rtekind != RTE_RELATION || (drte->relkind != RELKIND_RELATION && drte->relkind != RELKIND_PARTITIONED_TABLE) || drte->tablesample != NULL ||
		drte->securityQuals != NIL || agg_query_rte_has_rls(q, drte))
		return NULL;
	foreach_ptr(Node, c, quals)
	{
		Node	   *key;

		if (!join_equality(c, d, a, &dv, &av) || (key = group_key_of(sub, av->varattno)) == NULL ||
			(((OpExpr *) c)->inputcollid != exprCollation(key) && (!agg_coll_det(exprCollation(key)) || !OidIsValid(((OpExpr *) c)->inputcollid))))
			continue;
		dconds = alone_conds(quals, d, c);
		if (dconds == NIL)
			return NULL;
		if (sub->hasWindowFuncs)
		{
			if (agg_query_qual_may_raise(q, (Node *) dconds))
				return NULL;
			return key_array_pred(q, drte, d, dv, key, (OpExpr *) c, dconds);
		}
		return (Node *) sift_agg_key_sublink(q, drte, d, dv, key, (OpExpr *) c, dconds);
	}
	return NULL;
}

/* `a.col IN (SELECT d.col FROM d WHERE dconds)` or `EXISTS (SELECT FROM d WHERE d.col = a.col AND dconds)` on a window sub-select */
static Node *
sublink_keys_of(Query *sub, Index a, SubLink *sl)
{
	Query	   *sq;
	RangeTblEntry *drte;
	Var		   *dv = NULL,
			   *av = NULL;
	OpExpr	   *eq = NULL;
	List	   *dconds = NIL;
	Node	   *key;
	Oid			opno = InvalidOid;

	if ((sl->subLinkType != ANY_SUBLINK && sl->subLinkType != EXISTS_SUBLINK) || !IsA(sl->subselect, Query))
		return NULL;
	sq = (Query *) sl->subselect;
	if (sq->commandType != CMD_SELECT || sq->setOperations != NULL || sq->groupClause != NIL || sq->groupingSets != NIL ||
		sq->havingQual != NULL || sq->hasAggs || sq->hasWindowFuncs || sq->hasSubLinks || sq->hasTargetSRFs ||
		sq->limitCount != NULL || sq->limitOffset != NULL || sq->distinctClause != NIL || sq->rowMarks != NIL ||
		sq->cteList != NIL || sq->jointree == NULL || list_length(sq->jointree->fromlist) != 1 ||
		!IsA(linitial(sq->jointree->fromlist), RangeTblRef))
		return NULL;
	if (linitial_node(RangeTblRef, sq->jointree->fromlist)->rtindex != 1 || list_length(sq->rtable) != 1)
		return NULL;
	drte = linitial_node(RangeTblEntry, sq->rtable);
	if (drte->rtekind != RTE_RELATION || (drte->relkind != RELKIND_RELATION && drte->relkind != RELKIND_PARTITIONED_TABLE) ||
		drte->tablesample != NULL || drte->securityQuals != NIL || agg_query_rte_has_rls(sq, drte))
		return NULL;

	if (sl->subLinkType == ANY_SUBLINK)
	{
		OpExpr	   *op = (OpExpr *) sl->testexpr;
		TargetEntry *tle = NULL;
		Node	   *l,
				   *r;

		if (!IsA(op, OpExpr) || list_length(op->args) != 2)
			return NULL;
		l = sift_strip_relabel(linitial(op->args));
		r = sift_strip_relabel(lsecond(op->args));
		if (IsA(l, Var) && IsA(r, Param) && ((Param *) r)->paramkind == PARAM_SUBLINK && ((Param *) r)->paramid == 1)
		{
			av = (Var *) l;
			opno = op->opno;
		}
		else if (IsA(r, Var) && IsA(l, Param) && ((Param *) l)->paramkind == PARAM_SUBLINK && ((Param *) l)->paramid == 1)
		{
			av = (Var *) r;
			opno = get_commutator(op->opno);
		}
		else
			return NULL;
		foreach_node(TargetEntry, te, sq->targetList)
		{
			if (te->resjunk)
				continue;
			if (tle != NULL)
				return NULL;
			tle = te;
		}
		if (tle == NULL || !IsA(sift_strip_relabel((Node *) tle->expr), Var))
			return NULL;
		dv = (Var *) sift_strip_relabel((Node *) tle->expr);
		if (dv->varno != 1 || dv->varlevelsup != 0 || dv->varattno <= 0 || av->varno != a || av->varlevelsup != 0 || av->varattno <= 0)
			return NULL;
		if (dv->vartype != av->vartype || !OidIsValid(opno) || lookup_type_cache(dv->vartype, TYPECACHE_EQ_OPR)->eq_opr != opno)
			return NULL;
		eq = op;
		if (sq->jointree->quals != NULL)
			dconds = alone_conds(make_ands_implicit((Expr *) sq->jointree->quals), 1, NULL);
	}
	else
	{
		List	   *squal;
		bool		picks = false;

		if (sq->jointree->quals == NULL)
			return NULL;
		squal = make_ands_implicit((Expr *) sq->jointree->quals);
		foreach_ptr(Node, c, squal)
		{
			if (IsA(c, OpExpr) && list_length(((OpExpr *) c)->args) == 2 && eq == NULL)
			{
				OpExpr	   *op = (OpExpr *) c;
				Node	   *l = sift_strip_relabel(linitial(op->args));
				Node	   *r = sift_strip_relabel(lsecond(op->args));

				if (IsA(l, Var) && IsA(r, Var))
				{
					Var		   *lv = (Var *) l;
					Var		   *rv = (Var *) r;

					if (lv->varno == 1 && lv->varlevelsup == 0 && rv->varno == a && rv->varlevelsup == 1)
					{
						dv = lv;
						av = rv;
						eq = op;
						opno = get_commutator(op->opno);
						continue;
					}
					if (rv->varno == 1 && rv->varlevelsup == 0 && lv->varno == a && lv->varlevelsup == 1)
					{
						dv = rv;
						av = lv;
						eq = op;
						opno = op->opno;
						continue;
					}
				}
			}
			if (checkExprHasSubLink(c) || contain_volatile_functions(c) || contain_vars_of_level(c, 1))
				return NULL;
			dconds = lappend(dconds, c);
			picks |= picks_rows(c);
		}
		if (eq == NULL || !picks || dv->varattno <= 0 || av->varattno <= 0 || dv->vartype != av->vartype ||
			!OidIsValid(opno) || lookup_type_cache(dv->vartype, TYPECACHE_EQ_OPR)->eq_opr != opno)
			return NULL;
	}

	if (dconds == NIL)
		return NULL;
	key = group_key_of(sub, av->varattno);
	if (key == NULL || (eq->inputcollid != exprCollation(key) && (!agg_coll_det(exprCollation(key)) || !OidIsValid(eq->inputcollid))))
		return NULL;
	if (agg_query_qual_may_raise(sq, (Node *) dconds))
		return NULL;
	return make_key_array_saop(drte, copyObject(sq->rteperminfos), 1, dv, key, opno, eq->inputcollid, dconds);
}

bool
sift_agg_key_push(Query *q)
{
	List	   *rtis = NIL,
			   *quals = NIL;
	bool		changed = false;

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL || q->jointree == NULL)
		return false;
	inner_items((Node *) q->jointree, &rtis, &quals);
	foreach_int(a, rtis)
	{
		RangeTblEntry *arte = rt_fetch(a, q->rtable);
		Query	   *sub;

		if (arte->rtekind != RTE_SUBQUERY || arte->lateral || arte->security_barrier || !groups_only(arte->subquery))
			continue;
		sub = arte->subquery;
		foreach_int(d, rtis)
		{
			Node	   *pred = keys_of(q, quals, a, d);

			if (pred == NULL)
				continue;
			changed = true;
			sub->jointree->quals = sub->jointree->quals == NULL ? pred : (Node *) makeBoolExpr(AND_EXPR, list_make2(sub->jointree->quals, pred), -1);
			sub->hasSubLinks = true;
		}
		if (sub->hasWindowFuncs && !sub->hasSubLinks)
		{
			foreach_ptr(Node, c, quals)
			{
				Node	   *pred;

				if (!IsA(c, SubLink))
					continue;
				pred = sublink_keys_of(sub, a, (SubLink *) c);
				if (pred == NULL)
					continue;
				changed = true;
				sub->jointree->quals = sub->jointree->quals == NULL ? pred : (Node *) makeBoolExpr(AND_EXPR, list_make2(sub->jointree->quals, pred), -1);
				sub->hasSubLinks = true;
				break;
			}
		}
	}
	return changed;
}
