/*
 * agg/unnest/exists_flags.c - test flag rewriting for containment members in projections and quals (agg/plan/unnest.h).
 */
#include "postgres.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"

#include "agg/plan/int.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/path.h"

typedef enum
{
	TV_TRUE,
	TV_FALSE,
	TV_NULL
} TruthValue;

#define TV_BIT(v)	(1 << (v))

static bool
boolean_test(BoolTestType t, TruthValue x)
{
	static const TruthValue of[] = {[IS_TRUE] = TV_TRUE,[IS_NOT_TRUE] = TV_TRUE,[IS_FALSE] = TV_FALSE,[IS_NOT_FALSE] = TV_FALSE,[IS_UNKNOWN] = TV_NULL,[IS_NOT_UNKNOWN] = TV_NULL};

	return (x == of[t]) == (t == IS_TRUE || t == IS_FALSE || t == IS_UNKNOWN);
}

static const Node *
truth_under(const Node *n, TruthValue v[3])
{
	const BooleanTest *bt = IsA(n, BooleanTest) ? (const BooleanTest *) n : NULL;
	const Node *arg = bt != NULL ? (const Node *) bt->arg : is_notclause(n) ? (const Node *) get_notclausearg((const Expr *) n) : NULL;
	const Node *c;

	if (arg == NULL)
	{
		v[TV_TRUE] = TV_TRUE;
		v[TV_FALSE] = TV_FALSE;
		v[TV_NULL] = TV_NULL;
		return n;
	}
	c = truth_under(arg, v);
	for (int i = 0; i < 3; i++)
		v[i] = bt != NULL ? (boolean_test(bt->booltesttype, v[i]) ? TV_TRUE : TV_FALSE) : v[i] == TV_NULL ? TV_NULL : v[i] == TV_TRUE ? TV_FALSE : TV_TRUE;
	return c;
}

static const Node *
truth_of(const Node *n, int *passes)
{
	TruthValue	v[3];
	const Node *c = truth_under(n, v);

	*passes = 0;
	for (int i = 0; i < 3; i++)
		*passes |= v[i] == TV_TRUE ? TV_BIT(i) : 0;
	return c;
}

static Expr *
member_doc(const Expr *member)
{
	return linitial(((const OpExpr *) linitial(((const OpExpr *) member)->args))->args);
}

static Expr *
is_null(const Expr *doc)
{
	NullTest   *nt = makeNode(NullTest);

	*nt = (NullTest) {.xpr.type = T_NullTest,.arg = copyObject(unconstify(Expr *, doc)),.nulltesttype = IS_NULL,.location = -1};
	return (Expr *) nt;
}

static List *
member_flags(const AggPlan *p, const Node *c, Expr **rest)
{
	List	   *flags = NIL;

	*rest = NULL;
	foreach_ptr(Expr, member, p->tests == NIL ? NIL : sift_agg_unnest_path_members(c, rest))
	{
		Expr	   *q = sift_agg_unnest_test_qual(p, (const Node *) member);

		if (q == NULL)
			return NIL;
		flags = lappend(flags, q);
	}
	return flags;
}

static Node *
split_mutator(Node *n, const AggPlan *p)
{
	Expr	   *rest;
	List	   *parts = n != NULL ? member_flags(p, n, &rest) : NIL;
	BooleanTest *holds;
	CaseExpr   *value;
	CaseWhen   *null_doc;
	Expr	   *doc;

	if (parts == NIL)
		return expression_tree_mutator(n, split_mutator, (void *) p);
	parts = sift_agg_unnest_path_members(n, &rest);
	doc = member_doc(linitial(parts));
	holds = makeNode(BooleanTest);
	*holds = (BooleanTest) {.xpr.type = T_BooleanTest,.arg = make_ands_explicit(rest != NULL ? lappend(parts, rest) : parts),.booltesttype = IS_TRUE,.location = -1};
	if (IsA(doc, Var) && bms_is_member(((const Var *) doc)->varattno, sift_agg_plan_rel(p).notnull))
		return (Node *) holds;
	null_doc = makeNode(CaseWhen);
	*null_doc = (CaseWhen) {.xpr.type = T_CaseWhen,.expr = is_null(doc),.result = (Expr *) makeNullConst(BOOLOID, -1, InvalidOid),.location = -1};
	value = makeNode(CaseExpr);
	*value = (CaseExpr) {.xpr.type = T_CaseExpr,.casetype = BOOLOID,.args = list_make1(null_doc),.defresult = (Expr *) holds,.location = -1};
	return (Node *) value;
}

Expr *
sift_agg_tests_split(const AggPlan *p, const Expr *e)
{
	return p->tests == NIL ? (Expr *) e : (Expr *) split_mutator((Node *) e, p);
}

static NullTest *
null_test(Expr *arg, NullTestType type)
{
	NullTest   *nt = makeNode(NullTest);

	*nt = (NullTest) {.xpr.type = T_NullTest,.arg = arg,.nulltesttype = type,.location = -1};
	return nt;
}

static Expr *
doc_null_qual(AggPlan *p, const Node *c, NullTestType type, bool in_or)
{
	const bool	was = p->in_filter;
	Expr	   *q;

	p->in_filter |= in_or;
	q = sift_agg_index_qual(p, (Expr *) null_test(copyObject(unconstify(Expr *, sift_agg_unnest_path_doc(c))), type));
	p->in_filter = was;
	return q;
}

static List *
truth_quals(AggPlan *p, const Node *c, List *flags, int passes)
{
	const Expr *doc = sift_agg_unnest_path_doc(c);
	const SiftAggRel rel = sift_agg_plan_rel(p);
	const bool	nullable = !IsA(doc, Var) || !bms_is_member(((const Var *) doc)->varattno, rel.notnull);
	List	   *arms = NIL;
	Expr	   *q;

	foreach_node(OpExpr, f, flags)
		arms = lappend(arms, makeBoolExpr(OR_EXPR, list_make2(make_opclause(f->opno, BOOLOID, false, linitial(f->args), (Expr *) makeBoolConst(false, false), InvalidOid, InvalidOid),
															  null_test(copyObject(linitial(f->args)), IS_NULL)), -1));
	switch (passes)
	{
		case TV_BIT(TV_FALSE) | TV_BIT(TV_NULL):
			return list_make1(make_orclause(arms));
		case TV_BIT(TV_FALSE):
			return !nullable ? list_make1(make_orclause(arms)) : (q = doc_null_qual(p, c, IS_NOT_NULL, false)) != NULL ? list_make2(make_orclause(arms), q) : NIL;
		case TV_BIT(TV_TRUE) | TV_BIT(TV_NULL):
			return !nullable ? flags : (q = doc_null_qual(p, c, IS_NULL, true)) != NULL ? list_make1(make_orclause(list_make2(make_ands_explicit(flags), q))) : NIL;
		default:
			return NIL;
	}
}

List *
sift_agg_tests_contains_quals(AggPlan *p, const Expr *clause, Expr **rest)
{
	int			passes;
	const Node *c = truth_of((const Node *) clause, &passes);
	List	   *flags = member_flags(p, c, rest);

	if (passes == TV_BIT(TV_TRUE) || flags == NIL)
		return flags;
	if (*rest != NULL)
	{
		*rest = NULL;
		return NIL;
	}
	return truth_quals(p, c, flags, passes);
}
