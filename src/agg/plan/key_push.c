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
#include "optimizer/optimizer.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/typcache.h"

#include "agg/jsonpath.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/key_push.h"
#include "agg/safety.h"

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

/* a sub-select whose rows are its groups, each with its key; one with a sub-select of its own in a condition is left as it is */
static bool
groups_only(const Query *sub)
{
	return sub->commandType == CMD_SELECT && sub->setOperations == NULL && sub->groupClause != NIL && sub->groupingSets == NIL && !sub->hasWindowFuncs && !sub->hasSubLinks &&
		sub->limitCount == NULL && sub->limitOffset == NULL && sub->distinctClause == NIL && !sub->hasTargetSRFs && sub->rowMarks == NIL;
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
			return e;
	return NULL;
}

/* `d.col = a.col` by the default equality of their type, d and a the entries: the two columns, d's first */
static bool
join_equality(Node *c, Index d, Index a, Var **dv, Var **av)
{
	OpExpr	   *op = (OpExpr *) c;
	Var		   *l,
			   *r;

	if (!IsA(c, OpExpr) || list_length(op->args) != 2 || !IsA(strip_relabel(linitial(op->args)), Var) || !IsA(strip_relabel(lsecond(op->args)), Var))
		return false;
	l = (Var *) strip_relabel(linitial(op->args));
	r = (Var *) strip_relabel(lsecond(op->args));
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
	Query	   *k = makeNode(Query);
	SubLink    *sl = makeNode(SubLink);
	OpExpr	   *op = copyObject(eq);
	Param	   *p = makeNode(Param);
	RangeTblEntry *rte = copyObject(drte);
	Var		   *out = copyObject(dv);
	List	   *quals = copyObject(dconds);
	RangeTblRef *ref = makeNode(RangeTblRef);

	ChangeVarNodes((Node *) quals, d, 1, 0);
	out->varno = out->varnosyn = ref->rtindex = 1;
	rte->perminfoindex = drte->perminfoindex == 0 ? 0 : 1;
	k->commandType = CMD_SELECT;
	k->querySource = QSRC_ORIGINAL;
	k->canSetTag = true;
	k->rtable = list_make1(rte);
	k->rteperminfos = drte->perminfoindex == 0 ? NIL : list_make1(copyObject(getRTEPermissionInfo(q->rteperminfos, drte)));
	k->jointree = makeFromExpr(list_make1(ref), (Node *) make_ands_explicit(quals));
	k->targetList = list_make1(makeTargetEntry((Expr *) out, 1, "k", false));
	p->paramkind = PARAM_SUBLINK;
	p->paramid = 1;
	p->paramtype = dv->vartype;
	p->paramtypmod = dv->vartypmod;
	p->paramcollid = dv->varcollid;
	p->location = -1;
	op->args = ((Var *) strip_relabel(linitial(op->args)))->varno == d ? list_make2(p, copyObject(key)) : list_make2(copyObject(key), p);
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
	n = strip_relabel(n);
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
		return !((NullTest *) c)->argisrow && IsA(strip_relabel((Node *) ((NullTest *) c)->arg), Var);
	if (IsA(c, Var))
		return ((Var *) c)->vartype == BOOLOID;
	return list_length(args) == 2 && ((IsA(strip_relabel(linitial(args)), Var) && fixed_operand(lsecond(args))) ||
									  (IsA(strip_relabel(lsecond(args)), Var) && fixed_operand(linitial(args))));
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

/* the lookup of the keys of d for the sub-select of entry a, NULL: d is no filtered table of keys joined to a group key of a */
static SubLink *
keys_of(Query *q, List *quals, Index a, Index d)
{
	RangeTblEntry *drte = rt_fetch(d, q->rtable);
	Query	   *sub = rt_fetch(a, q->rtable)->subquery;
	Var		   *dv,
			   *av;
	List	   *dconds;

	if (d == a || drte->rtekind != RTE_RELATION || (drte->relkind != RELKIND_RELATION && drte->relkind != RELKIND_PARTITIONED_TABLE) || drte->tablesample != NULL ||
		drte->securityQuals != NIL)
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
		return sift_agg_key_sublink(q, drte, d, dv, key, (OpExpr *) c, dconds);
	}
	return NULL;
}

bool
sift_agg_key_push(Query *q, bool apply)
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

		if (arte->rtekind != RTE_SUBQUERY || arte->lateral || arte->security_barrier || !groups_only(arte->subquery))
			continue;
		foreach_int(d, rtis)
		{
			SubLink    *sl = keys_of(q, quals, a, d);
			Query	   *sub = arte->subquery;

			if (sl == NULL)
				continue;
			changed = true;
			if (!apply)
				return true;
			sub->jointree->quals = sub->jointree->quals == NULL ? (Node *) sl : (Node *) makeBoolExpr(AND_EXPR, list_make2(sub->jointree->quals, sl), -1);
			sub->hasSubLinks = true;
		}
	}
	return changed;
}
