/*
 * agg/unnest/exists.c - the planning of the tests of the elements of an array column of the table (EXISTS over jsonb_to_recordset, jsonb_path_exists, @>) as the aggregate scan of an unnest
 * (agg/unnest/exists.h): each test is a boolean of the row that the WHERE keeps or a FILTER reads as a column.
 */
#include "postgres.h"

#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_operator_d.h"
#include "access/stratnum.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/kern/kern.h"
#include "core/compat.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/ext.h"
#include "agg/exists_plan.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/exists_lookup.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/path.h"
#include "agg/unnest/test.h"

/* the cost the scan of the table has for each row of it, in operators, for a test of a document: the leaves of the elements are read for every granule of the index (the pull prunes none by the
 * quals of the table); a test of an array column compares the elements of the row with the values of its constant (sift_agg_array_test_ops) */
#define EXISTS_ROW_OPERATORS	50
#define VECTOR_TEST_ROW_OPERATORS	8

/* a test of the statement: the sub-plan of an EXISTS or the jsonpath call, as the statement has it, and the WHERE clause it is the whole of (NULL: a conjunct of a FILTER) */
typedef struct TestCand
{
	const Node *node;
	bool		negated;
	const RestrictInfo *where;
	const SubPlan *sp;
	const PlannerInfo *sub;
	const CaseExpr *bind;		/* of a split (SiftAggExistsSplit): the CASE of the sub-select its constant stands for (NULL: none) */
	const Const *value;
} TestCand;

/* a candidate made a test of the elements of the array of one index */
typedef struct TestBuilt
{
	const TestCand *cand;
	int			index;
	SiftAggXTest test;
	List	   *quals;			/* of an EXISTS: the one part, built after its stream is seeded */
	List	   *ors;			/* of each disjunction of the comparisons with the row: its other arms */
	List	   *parts;			/* of a jsonpath or a containment */
	Expr	   *heap;
	int			map[SIFT_AGG_XELEM_COLS];
	RelOptInfo *elem_rel;
} TestBuilt;

/* the one relation the sub-select scans, NULL when it scans several: a sub-select PostgreSQL pulled up into it leaves its entry in the range table, but no relation */
static RelOptInfo *
sub_rel(const PlannerInfo *sub)
{
	RelOptInfo *one = NULL;

	for (int r = 1; r < sub->simple_rel_array_size; r++)
	{
		RelOptInfo *rel = sub->simple_rel_array[r];

		if (rel == NULL)
			continue;
		if (one != NULL || rel->reloptkind != RELOPT_BASEREL)
			return NULL;
		one = rel;
	}
	return one;
}

/* the sub-plan of an EXISTS whose sub-select is a single function scan, and the root it was planned under; NULL for any other clause */
static const SubPlan *
exists_subplan(const PlannerInfo *root, const Node *n, const PlannerInfo **sub)
{
	const SubPlan *sp = (const SubPlan *) n;
	const Query *q;

	if (!IsA(n, SubPlan) || sp->subLinkType != EXISTS_SUBLINK || sp->useHashTable || sp->testexpr != NULL || sp->args == NIL || list_length(sp->args) != list_length(sp->parParam))
		return NULL;
	*sub = list_nth(root->glob->subroots, sp->plan_id - 1);
	q = (*sub)->parse;
	if (sub_rel(*sub) == NULL || q->hasAggs || q->hasWindowFuncs || q->hasTargetSRFs || q->groupClause != NIL || q->havingQual != NULL || q->limitCount != NULL || q->limitOffset != NULL ||
		q->distinctClause != NIL || q->rowMarks != NIL || q->setOperations != NULL || q->cteList != NIL)
		return NULL;
	return sp;
}

/* the sub-plan or call c is, under at most one NOT, the whole under an IS TRUE, which keeps the rows a WHERE or a FILTER keeps (table: of a sift_table, agg/unnest/path.h) */
static const Node *
test_node(const Node *c, bool table, bool *negated)
{
	if (IsA(c, BooleanTest) && ((const BooleanTest *) c)->booltesttype == IS_TRUE)
		c = (const Node *) ((const BooleanTest *) c)->arg;
	*negated = IsA(c, BoolExpr) && ((const BoolExpr *) c)->boolop == NOT_EXPR;
	if (*negated)
		c = linitial(((const BoolExpr *) c)->args);
	return IsA(c, SubPlan) || sift_agg_unnest_path_call(c, table) ? c : NULL;
}

static TestCand *
cand_of(const PlannerInfo *root, const Node *clause, bool table, const RestrictInfo *where, const SiftAggRel *aggrel)
{
	TestCand   *c = palloc0(sizeof(TestCand));

	c->node = test_node(clause, table, &c->negated);
	c->where = where;
	if (c->node == NULL || (IsA(c->node, SubPlan) && (c->sp = exists_subplan(root, c->node, &c->sub)) == NULL))
		return NULL;
	if (aggrel != NULL && c->sp == NULL && sift_agg_json_presence(aggrel, (const Expr *) c->node) != InvalidAttrNumber)
		return NULL;
	return c;
}

/* the conditions of the CASE of an argument of an aggregate, which the plan makes FILTERs of (an aggregate of CASE WHEN c THEN x ELSE y END is a FILTER on c and one on c IS NOT TRUE) */
static bool
case_conds(Node *n, List **filters)
{
	if (n != NULL && IsA(n, CaseExpr))
		foreach_node(CaseWhen, when, ((CaseExpr *) n)->args)
			*filters = lappend(*filters, when->expr);
	return n != NULL && expression_tree_walker(n, case_conds, filters);
}

static bool
collect_filters(Node *n, List **filters)
{
	if (n != NULL && IsA(n, CaseExpr))
		foreach_node(CaseWhen, when, ((CaseExpr *) n)->args)
			*filters = lappend(*filters, when->expr);
	if (n == NULL || !IsA(n, Aggref))
		return n != NULL && expression_tree_walker(n, collect_filters, filters);
	if (((Aggref *) n)->aggfilter != NULL)
		*filters = lappend(*filters, ((Aggref *) n)->aggfilter);
	return case_conds((Node *) ((Aggref *) n)->args, filters) && false;
}

static List *member_cands(PlannerInfo *root, Node *clause, bool table, List *cands, const SiftAggRel *aggrel);

/* the tests among the conjuncts of a FILTER, the arms of its ORs and the members of its containments, added to cands (a clause equal to one already found is the same test) */
static List *
filter_cands(PlannerInfo *root, Node *clause, bool table, List *cands, const SiftAggRel *aggrel)
{
	foreach_ptr(Node, conjunct, make_ands_implicit((Expr *) clause))
	{
		TestCand   *c = is_orclause(conjunct) ? NULL : cand_of(root, conjunct, table, NULL, aggrel);
		bool		seen = false;

		if (is_orclause(conjunct))
			foreach_ptr(Node, arm, ((const BoolExpr *) conjunct)->args)
				cands = filter_cands(root, arm, table, cands, aggrel);
		else if (c == NULL)
			cands = member_cands(root, conjunct, table, cands, aggrel);
		foreach_ptr(TestCand, o, cands)
			seen |= c != NULL && o->where == NULL && o->bind == NULL && equal(o->node, c->node);
		if (c != NULL && !seen)
			cands = lappend(cands, c);
	}
	return cands;
}

/* the tests of the arms of an OR of the WHERE: the calls alone, which a row read from the heap evaluates with the whole clause (a sub-plan has no parent plan there) */
static List *
where_or_cands(PlannerInfo *root, Node *clause, bool table, List *cands, const SiftAggRel *aggrel)
{
	foreach_ptr(TestCand, c, filter_cands(root, clause, table, NIL, aggrel))
	{
		bool		seen = c->sp != NULL;

		foreach_ptr(TestCand, o, cands)
			seen |= o->where == NULL && o->bind == NULL && equal(o->node, c->node);
		if (!seen)
			cands = lappend(cands, c);
	}
	return cands;
}

/* the three values of a boolean, and the bit of each in a set of them */
typedef enum
{
	TV_TRUE,
	TV_FALSE,
	TV_NULL
} TruthValue;

#define TV_BIT(v)	(1 << (v))

/* x passes the test t (IS [NOT] TRUE, FALSE or UNKNOWN) */
static bool
boolean_test(BoolTestType t, TruthValue x)
{
	static const TruthValue of[] = {[IS_TRUE] = TV_TRUE, [IS_NOT_TRUE] = TV_TRUE, [IS_FALSE] = TV_FALSE, [IS_NOT_FALSE] = TV_FALSE, [IS_UNKNOWN] = TV_NULL, [IS_NOT_UNKNOWN] = TV_NULL};

	return (x == of[t]) == (t == IS_TRUE || t == IS_FALSE || t == IS_UNKNOWN);
}

/* the clause under its NOTs and IS [NOT] TRUE, FALSE or UNKNOWN, and in v the value of the whole for each value of it */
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

/* the clause under its NOTs and boolean tests, and the values of it for which the whole is true (TV_BIT set) */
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

typedef struct MemberWalk
{
	PlannerInfo *root;
	bool		table;
	List	   *cands;
	const SiftAggRel *aggrel;
} MemberWalk;

/* the tests of the lists of strings among the members of the pattern of a containment anywhere in a clause, whose flags the clause reads (sift_agg_tests_split) */
static bool
member_walker(Node *n, MemberWalk *w)
{
	Expr	   *rest;
	List	   *members = n != NULL ? sift_agg_unnest_path_members(n, &rest) : NIL;

	if (members != NIL)
		w->cands = filter_cands(w->root, (Node *) make_ands_explicit(members), w->table, w->cands, w->aggrel);
	return n != NULL && members == NIL && expression_tree_walker(n, member_walker, w);
}

static List *
member_cands(PlannerInfo *root, Node *clause, bool table, List *cands, const SiftAggRel *aggrel)
{
	MemberWalk	w = {root, table, cands, aggrel};

	(void) member_walker(clause, &w);
	return w.cands;
}

/* the tests of a split: its EXISTS with each constant of its CASE */
static List *
split_cands(PlannerInfo *root, const List *splits, bool table, List *cands, const SiftAggRel *aggrel)
{
	foreach_ptr(SiftAggExistsSplit, sx, splits)
		foreach_node(Const, value, sift_agg_exists_split_values(sx))
		{
			TestCand   *c = cand_of(root, (const Node *) sx->sp, table, NULL, aggrel);

			if (c == NULL)
				return NIL;
			c->bind = sx->inner;
			c->value = value;
			cands = lappend(cands, c);
		}
	return cands;
}

/* the unnest of the EXISTS n (under a NOT, an IS TRUE), and whether its own conditions may raise; false for any other arm */
static bool
exists_unnest(const PlannerInfo *root, const Node *n, SiftAggElemRte *one, bool *raises)
{
	const PlannerInfo *sub;
	const SubPlan *sp;
	bool		negated;

	if ((n = test_node(n, false, &negated)) == NULL || (sp = exists_subplan(root, n, &sub)) == NULL)
		return false;
	*raises = agg_planned_rinfos_may_raise((PlannerInfo *) sub, sub_rel(sub)->baserestrictinfo);
	return sift_agg_unnest_exists_rte(planner_rt_fetch(sub_rel(sub)->relid, (PlannerInfo *) sub), sp, one);
}

/* the FILTER f tests its sub-plans first: f is the test, or an AND or an OR (tested from the left) whose first arm does, and whose other arms hold none but EXISTS over the unnest of the
 * first, whose function raised for the row there, with conditions that cannot raise */
static bool
test_first(const PlannerInfo *root, const Node *f)
{
	const List *args = is_andclause(f) || is_orclause(f) ? ((const BoolExpr *) f)->args : NIL;
	SiftAggElemRte first, one;
	bool		negated, raises;
	const bool	unnest = args != NIL && exists_unnest(root, linitial(args), &first, &raises);
	bool		ok = args == NIL ? test_node(f, false, &negated) != NULL : test_first(root, linitial(args));

	for (int i = 1; i < list_length(args); i++)
		ok &= !contain_subplans(list_nth(args, i)) || (unnest && exists_unnest(root, list_nth(args, i), &one, &raises) && !raises && one.fn == first.fn &&
													   equal(one.array, first.array) && equal(one.names, first.names) && equal(one.types, first.types));
	return ok;
}

/* the error of the function of an EXISTS of a FILTER is raised when the pair reaches the groups, after their keys and before the arguments of the aggregates: PostgreSQL tests the arms of the
 * FILTER from the left, so an EXISTS after another arm keeps the normal plan, as one beside a key or an aggregate that may raise does (sift_agg_exists_filters_late) */
static bool
filter_exists_ordered(const PlannerInfo *root, const List *filters, Node *exprs)
{
	bool		ordered = !sift_agg_exists_filters_late(filters, exprs);

	foreach_ptr(Node, f, filters)
		ordered &= !contain_subplans(f) || test_first(root, f);
	return ordered;
}

/* the tests the WHERE and the FILTERs of the statement have (a SELECT DISTINCT has no extra, and no FILTER): a WHERE that is a test, the tests of the arms of an OR of the WHERE where the scan reads their flags
 * (agg/plan/filter.c), and those of the splits of its join */
static List *
collect_cands(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, GroupPathExtraData *extra, bool or_arms, bool table, const List *splits, const SiftAggRel *aggrel)
{
	List	   *cands = NIL;
	List	   *filters = NIL;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		TestCand   *c = ri->pseudoconstant ? NULL : cand_of(root, (Node *) ri->clause, table, ri, aggrel);

		if (c != NULL)
			cands = lappend(cands, c);
		else if (or_arms && !ri->pseudoconstant && is_orclause(ri->clause))
			cands = member_cands(root, (Node *) ri->clause, table, where_or_cands(root, (Node *) ri->clause, table, cands, aggrel), aggrel);
		else if (or_arms && !ri->pseudoconstant)
			cands = member_cands(root, (Node *) ri->clause, table, cands, aggrel);
	}
	collect_filters((Node *) out->reltarget->exprs, &filters);
	if (root->parse->groupClause != NIL)
		collect_filters((Node *) sift_agg_group_exprs_of(root), &filters);
	if (extra != NULL)
		collect_filters(extra->havingQual, &filters);
	foreach_ptr(Expr, filter, filters)
		cands = member_cands(root, (Node *) filter, table, filter_cands(root, (Node *) filter, table, cands, aggrel), aggrel);
	if (splits != NIL && (cands = split_cands(root, splits, table, cands, aggrel)) == NIL)
		return NIL;
	return filter_exists_ordered(root, filters, (Node *) list_make2(out->reltarget->exprs, extra != NULL ? extra->havingQual : NULL)) && (aggrel == NULL || list_length(cands) <= SIFT_AGG_XTESTS) ? cands : NIL;
}

/* ---- the columns of the elements the tests of the plan read, and one test's comparisons with the columns of its row ---- */

static bool
is_int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

/* the SiftCmpOp of the comparison opno: its btree strategy, or <> as the negator of an equality */
static bool
cmp_op_of(Oid opno, int *op)
{
	static const int ops[] = {SCMP_LT, SCMP_LE, SCMP_EQ, SCMP_GE, SCMP_GT};
	const Oid	neg = get_negator(opno);

	foreach_int(strat, sift_op_strategies(opno))
		if (strat >= BTLessStrategyNumber && strat <= BTGreaterStrategyNumber)
		{
			*op = ops[strat - 1];
			return true;
		}
	if (OidIsValid(neg))
		foreach_int(strat, sift_op_strategies(neg))
			if (strat == BTEqualStrategyNumber)
			{
				*op = SCMP_NE;
				return true;
			}
	return false;
}

/* the comparison `element column <op> $n` (or commuted), $n standing for a column of the row of the table, of the sub-select of test b */
static bool
outer_cmp(AggPlan *p, const TestBuilt *b, const OpExpr *op, SiftAggXCmp *out)
{
	const SubPlan *sp = b->cand->sp;
	Node	   *l = linitial(op->args),
			   *r = lsecond(op->args);
	Oid			opno = op->opno;
	SiftAggCol	col;
	int			k = 0;

	if (IsA(l, Param) && IsA(r, Var))
	{
		Node	   *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno) || !IsA(l, Var) || !IsA(r, Param) || ((const Var *) l)->varno != b->elem_rel->relid || ((const Var *) l)->varlevelsup != 0 || ((const Param *) r)->paramkind != PARAM_EXEC)
		return false;
	foreach_int(id, sp->parParam)
	{
		if (id == ((const Param *) r)->paramid)
			break;
		k++;
	}
	if (k == list_length(sp->parParam) || !sift_agg_plan_column(p, list_nth(sp->args, k), false, &col))
		return false;
	if (!((((const Var *) l)->vartype == FLOAT8OID && col.typid == FLOAT8OID) || (is_int_type(((const Var *) l)->vartype) && is_int_type(col.typid))) || !cmp_op_of(opno, &out->op))
		return false;
	out->elem = b->map[((const Var *) l)->varattno - 1];
	out->outer = col.attno;
	out->outer_type = col.typid;
	return true;
}

/* the quals over the columns of the element are one clause the scan evaluates (agg/filter/pg.c) */
static bool
elem_clause_ok(Expr *q)
{
	SiftClause	clause;
	int			col[SIFT_AGG_MAX_FCOLS],
				nvec;

	return sift_agg_unnest_elem_clause_exec(CurrentMemoryContext, list_make1(q), NULL, NULL, true, &clause, col, &nvec);
}

/* a comparison with a column of the row of test b, a conjunct (group 0) or an arm of disjunction group */
static bool
add_cmp(AggPlan *p, TestBuilt *b, const Node *clause, int group)
{
	SiftAggXCmp	cmp = {.group = group};

	if (!IsA(clause, OpExpr) || list_length(((const OpExpr *) clause)->args) != 2 || b->test.ncmps == SIFT_AGG_XCMPS || !outer_cmp(p, b, (const OpExpr *) clause, &cmp))
		return false;
	b->test.cmp[b->test.ncmps++] = cmp;
	return true;
}

/* an OR whose arms compare with the columns of the row: those arms are comparisons of its group, the others quals over the columns of the element */
static bool
add_or(AggPlan *p, TestBuilt *b, const BoolExpr *or)
{
	const int	group = list_length(b->ors) + 1;
	List	   *arms = NIL;

	foreach_ptr(Node, arm, or->args)
	{
		Expr	   *q = NULL;

		if (!sift_agg_exists_has_subplan_param(arm, b->cand->sp) &&
			sift_agg_exists_collect_inits(p, b->cand->sub, b->cand->sp, arm, &p->xseed->test_inits))
			q = sift_agg_unnest_exists_qual(p, arm);
		if (q == NULL && !add_cmp(p, b, arm, group))
			return false;
		if (q != NULL)
			arms = lappend(arms, q);
	}
	b->ors = lappend(b->ors, arms);
	return arms == NIL || elem_clause_ok(sift_agg_unnest_or_arms(arms));
}

static Node *
bind_case(Node *n, const TestCand *c)
{
	if (n != NULL && equal(n, c->bind))
		return (Node *) copyObject(c->value);
	return expression_tree_mutator(n, bind_case, unconstify(TestCand *, c));
}

/* a clause of the sub-select of test b with the constant of its split for the CASE the split binds */
static Node *
bound_clause(const TestBuilt *b, Node *clause)
{
	return b->cand->bind == NULL ? clause : bind_case(clause, b->cand);
}

/* the quals of the sub-select of an EXISTS over the columns of the elements, and its comparisons with the columns of the row */
static bool
exists_quals(AggPlan *p, TestBuilt *b)
{
	foreach_node(RestrictInfo, ri, b->elem_rel->baserestrictinfo)
	{
		Node	   *clause = bound_clause(b, (Node *) ri->clause);
		Expr	   *q;

		if (ri->pseudoconstant)
			return false;
		if (sift_agg_exists_has_subplan_param(clause, b->cand->sp))
		{
			if (!(is_orclause(clause) ? add_or(p, b, (const BoolExpr *) clause) : add_cmp(p, b, clause, 0)))
				return false;
			continue;
		}
		if (!sift_agg_exists_collect_inits(p, b->cand->sub, b->cand->sp, clause, &p->xseed->test_inits) ||
			(q = sift_agg_unnest_exists_qual(p, clause)) == NULL || !elem_clause_ok(q))
			return false;
		b->quals = lappend(b->quals, q);
	}
	return true;
}

/*
 * The stream of the plan whose elements a test of kind fn over array reads: the one of the tests before it over the same array, or a new one (the first nfixed are the plan's own, which no test
 * joins); NULL when the source reads no more arrays of a row
 */
static SiftAggElemRte *
stream_of(const AggPlan *p, SiftAggTestStreams *st, const Expr *array, SiftAggElemFn fn, int *at)
{
	for (*at = st->nfixed; *at < st->n; (*at)++)
		if (st->rte[*at].fn == fn && equal(st->rte[*at].array, array))
			return &st->rte[*at];
	if (st->n == SIFT_AGG_XSTREAMS || (st->n > 0 && (p->ops->jsonb == NULL || !p->ops->jsonb->streams)))
		return NULL;
	st->rte[st->n] = (SiftAggElemRte) {0};
	return &st->rte[st->n++];
}

/* the declared columns of an EXISTS among the columns of the elements of its stream, which they join */
static bool
merge_declared(SiftAggElemRte *rte, const SiftAggElemRte *one, TestBuilt *b)
{
	int			c = 0;

	if (rte->array == NULL)
		*rte = (SiftAggElemRte) {.fn = SAGG_E_RECORDSET,.array = one->array,.base = one->base,.key = one->key};
	foreach_node(String, n, one->names)
	{
		const int	at = sift_agg_unnest_rte_col(rte, strVal(n), list_nth_oid(one->types, c), false);

		if (at < 0)
			return false;
		b->map[c++] = at;
	}
	return true;
}

static bool
build_exists(AggPlan *p, SiftAggTestStreams *st, TestBuilt *b)
{
	const TestCand *c = b->cand;
	SiftAggElemRte one;
	SiftAggElemRte *rte;
	SiftAggElemFn fn;

	b->elem_rel = sub_rel(c->sub);
	if (!sift_agg_unnest_exists_rte(planner_rt_fetch(b->elem_rel->relid, (PlannerInfo *) c->sub), c->sp, &one) || !sift_agg_unnest_array_ok(p->root, p->rel, one.array))
		return false;
	fn = one.fn == SAGG_E_MEMBERS || one.fn == SAGG_E_ELEMS_TEXT || one.fn == SAGG_E_OBJECT_KEYS ? one.fn : SAGG_E_RECORDSET;
	if ((rte = stream_of(p, st, one.array, fn, &b->test.stream)) == NULL)
		return false;
	if (fn != SAGG_E_RECORDSET && rte->array == NULL)
		*rte = one;
	return fn != SAGG_E_RECORDSET || merge_declared(rte, &one, b);
}

/* a jsonpath or containment test: over an index the quals of the elements of its array, over a table the call itself decides each row, which the scan reads again by its address */
static bool
build_path(AggPlan *p, SiftAggTestStreams *st, TestBuilt *b)
{
	const Node *e = b->cand->node;
	const Expr *array = sift_agg_unnest_path_array(e, p->is_table);
	SiftAggElemRte *rte;

	if (array == NULL || !sift_agg_unnest_array_ok(p->root, p->rel, array) || (rte = stream_of(p, st, array, sift_agg_unnest_path_fn(e), &b->test.stream)) == NULL)
		return false;
	if (rte->array == NULL)
	{
		sift_agg_unnest_array_rte(array, rte);
		rte->fn = sift_agg_unnest_path_fn(e);
	}
	b->test.nullable = true;
	b->heap = copyObject(unconstify(Expr *, (const Expr *) e));
	if (!p->is_table)
		return sift_agg_unnest_path_quals(p, rte, e, &b->parts) &&
			(!sift_agg_unnest_path_keyed(e) || sift_agg_unnest_doc_leaf(p, rte, &b->test.doc_leaf) || b->test.need == 1);
	if (p->ops->jsonb->exact_values && b->test.need == 1 && sift_agg_unnest_path_keyed(e))
	{
		SiftAggElemRte typed = *rte;

		typed.names = list_copy(rte->names);
		typed.types = list_copy(rte->types);
		typed.kinds = list_copy(rte->kinds);
		if (sift_agg_unnest_path_quals(p, &typed, e, &b->parts))
		{
			*rte = typed;
			return true;
		}
	}
	p->heap_rows = true;
	return true;
}

/* the leaves of the index hold the elements of the array of the array test e: one they do not hold (an array kept as its image alone too) stays a qual of the table, which the scan decides on its image or refuses */
static bool
array_elems_held(AggPlan *p, const Node *e)
{
	SiftAggElemRte rte;
	SiftAggXElem el;
	List	   *names;

	sift_agg_unnest_array_rte(sift_agg_array_test_array(e), &rte);
	rte.fn = SAGG_E_UNNEST;
	return sift_agg_unnest_elem_seed(p, &rte, false, &el, &names) && el.image == 0;
}

/* the tests of the plan for the candidates: their streams, their columns among those of the elements of the stream, and their quals */
static bool
build_tests(AggPlan *p, const List *cands, SiftAggTestStreams *st)
{
	foreach_ptr(TestCand, c, cands)
	{
		TestBuilt  *b;

		if (c->sp == NULL && sift_agg_array_test_call(c->node) && !array_elems_held(p, c->node))
			continue;
		b = palloc0(sizeof(TestBuilt));
		b->cand = c;
		b->index = list_length(p->tests);
		b->test = (SiftAggXTest) {.need = c->where == NULL ? 0 : c->negated ? 2 : 1,.joined = c->bind != NULL,.doc_leaf = -1};
		if (!(c->sp != NULL ? build_exists(p, st, b) : build_path(p, st, b)))
			return false;
		p->tests = lappend(p->tests, b);
	}
	return true;
}

/* the streams of the tests after the plan's own, seeded into its Ext */
static bool
seed_streams(AggPlan *p, const SiftAggTestStreams *st)
{
	SiftAggExt  *x = p->xseed;

	for (int s = Max(st->nfixed, 1); s < st->n; s++)
	{
		List	   *names;

		if (!sift_agg_unnest_elem_seed(p, &st->rte[s], false, &x->streams[x->nstreams], &names))
			return false;
		x->stream_names = lappend(x->stream_names, names);
		x->stream_arrays = lappend(x->stream_arrays, copyObject(unconstify(Expr *, st->rte[s].array)));
		x->nstreams++;
	}
	return true;
}

/* the quals of the sub-selects, which need the Ext of the plan for the columns of the elements of their stream; the relation of the plan's own elements is its again after */
static bool
build_exists_quals(AggPlan *p)
{
	RelOptInfo *own = p->elem_rel;
	bool		ok = true;

	foreach_ptr(TestBuilt, b, p->tests)
	{
		p->elem_rel = b->elem_rel;
		p->elem_map = b->map;
		p->elem_stream = b->test.stream;
		ok = ok && (b->cand->sp == NULL || exists_quals(p, b));
	}
	p->elem_rel = own;
	p->elem_map = NULL;
	p->elem_stream = 0;
	return ok;
}

static bool
store_tests(AggPlan *p)
{
	SiftAggExt  *x = p->xseed;

	foreach_ptr(TestBuilt, b, p->tests)
	{
		x->test[x->ntests++] = b->test;
		x->test_quals = lappend(x->test_quals, list_make3(b->cand->sp != NULL ? list_make1(b->quals) : b->parts, b->heap != NULL ? list_make1(b->heap) : NIL, b->ors));
	}
	return true;
}

/* the source reads the elements of several arrays of a row (SiftAggExt.nstreams) */
static bool
source_streams(const AggPlan *p)
{
	return p->ops->jsonb != NULL && p->ops->jsonb->streams;
}

/* the batches of the source give the WHERE the flags of the tests to read (a table decides its quals in the scan of its store, which reads no flag) */
static bool
where_flags(const AggPlan *p)
{
	return p->ops->jsonb != NULL && p->ops->jsonb->where_flags && !p->is_table;
}

void
sift_agg_unnest_tests_beside(AggPlan *p, const SiftAggElemRte *own, RelOptInfo *out, GroupPathExtraData *extra, const List *splits)
{
	SiftAggTestStreams st = {.n = 1,.nfixed = 1,.rte = {*own}};
	const bool	streams = source_streams(p);
	const SiftAggRel aggrel = sift_agg_plan_rel(p);
	const List *cands = collect_cands(p->root, p->rel, out, extra, where_flags(p), p->is_table, splits, &aggrel);
	SiftAggExt  *x = p->xseed;

	if (cands == NIL || (streams && build_tests(p, cands, &st) && seed_streams(p, &st) && build_exists_quals(p) && store_tests(p)))
		return;
	p->tests = NIL;
	x->nstreams = x->ntests = 0;
	x->stream_names = x->stream_arrays = x->test_quals = x->test_inits = NIL;
}

/* the test of the plan whose flag a FILTER reads that the node is, -1: none */
static int
test_flag(const AggPlan *p, const Node *node)
{
	foreach_ptr(TestBuilt, b, p->tests)
		if (b->cand->where == NULL && equal(b->cand->node, node))
			return b->index;
	return -1;
}

Expr *
sift_agg_unnest_test_qual(const AggPlan *p, const Node *conjunct)
{
	bool		negated;
	const Node *node = test_node(conjunct, p->is_table, &negated);
	const int	k = node != NULL ? test_flag(p, node) : -1;
	Var		   *flag = makeVar(INDEX_VAR, SIFT_AGG_XFLAG_VATT + k, BOOLOID, -1, InvalidOid, 0);

	return k < 0 ? NULL : make_opclause(BooleanEqualOperator, BOOLOID, false, (Expr *) flag, (Expr *) makeBoolConst(!negated, false), InvalidOid, InvalidOid);
}

int
sift_agg_unnest_test_vatt(const AggPlan *p, const Expr *e)
{
	bool		negated;
	const Node *node = test_node((const Node *) e, p->is_table, &negated);
	const int	k = node != NULL && !negated && node == (const Node *) e ? test_flag(p, node) : -1;

	return k < 0 ? InvalidAttrNumber : SIFT_AGG_XFLAG_VATT + k;
}

/* the document side of a member test (doc -> 'key') @> '[..]' (sift_agg_unnest_path_members) */
static Expr *
member_doc(const Expr *member)
{
	return linitial(((const OpExpr *) linitial(((const OpExpr *) member)->args))->args);
}

/* doc IS NULL */
static Expr *
is_null(const Expr *doc)
{
	NullTest   *nt = makeNode(NullTest);

	*nt = (NullTest) {.xpr.type = T_NullTest,.arg = copyObject(unconstify(Expr *, doc)),.nulltesttype = IS_NULL,.location = -1};
	return (Expr *) nt;
}

/* the quals of the flags of the lists of strings among the members of the containment c, and in rest the containment of the other members; NIL: none, or one the plan does not test */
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

/*
 * A containment whose lists of strings the tests of the plan read, as the value it is: NULL exactly where its document is, else true where the flags of the tests and the containment of the
 * other members all are (where it is false the parts are false or NULL, a missing key)
 */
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

/* IS [NOT] NULL of the document of the containment c, as a qual of the scan (inside an OR, as a FILTER reads it); NULL: none */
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

/*
 * The quals of a test of the containment c that passes where it is false or NULL too (passes): where it is true, every flag is true (a NULL document has none); where it is false, one flag is
 * not true (it is NULL for a document without the member's key, whose containment is false) and the document is not NULL. NIL: a test the flags do not decide
 */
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

int
sift_agg_unnest_split_flag(const AggPlan *p, const SubPlan *sp, const Const *value)
{
	foreach_ptr(TestBuilt, b, p->tests)
		if (b->cand->sp == sp && b->cand->bind != NULL && equal(b->cand->value, value))
			return b->index;
	return -1;
}

bool
sift_agg_unnest_test_ri(const AggPlan *p, const RestrictInfo *ri)
{
	if (ri == p->sub_qual)
		return true;
	foreach_ptr(TestBuilt, b, p->tests)
		if (b->cand->where == ri)
			return true;
	return false;
}

Cost
sift_agg_unnest_exists_cost(const AggPlan *p)
{
	double		ops = 0;
	double		predicates = 0;

	foreach_ptr(TestBuilt, b, p->tests)
	{
		const bool array_test = b->cand->sp == NULL && sift_agg_array_test_call(b->cand->node);
		const double test_ops = array_test ? sift_agg_array_test_ops(p->root, b->cand->node) :
			b->parts != NIL && !p->heap_rows ? VECTOR_TEST_ROW_OPERATORS : EXISTS_ROW_OPERATORS;

		ops = Max(ops, test_ops);
		predicates += list_length(b->parts);
	}
	return sift_agg_unnest_read_share(p, p->rel->rows) * p->rel->tuples * cpu_operator_cost * (ops + Max(predicates - 1, 0)) +
		(p->xseed != NULL ? sift_agg_exists_inits_cost(p->root, p->xseed->test_inits) : 0);
}

bool
sift_agg_unnest_tests_seed(AggPlan *p, GroupPathExtraData *extra, const List *splits)
{
	SiftAggTestStreams st = {0};
	const SiftAggRel aggrel = sift_agg_plan_rel(p);
	const List *cands = collect_cands(p->root, p->rel, p->out, extra, where_flags(p), p->is_table, splits, &aggrel);

	if (cands == NIL)
		return true;
	if (!build_tests(p, cands, &st))
		return false;
	if (p->tests == NIL)
		return true;
	if (!sift_agg_unnest_seed(p, NULL, &st.rte[0], false) || !seed_streams(p, &st) || !build_exists_quals(p))
		return false;
	p->xseed->row_tests = true;
	return store_tests(p);
}

bool
sift_agg_unnest_exists_seed(AggPlan *p, GroupPathExtraData *extra)
{
	const bool	batch_ok = p->batch_ok;
	const bool	seeded = sift_agg_unnest_tests_seed(p, extra, NIL) && p->xseed != NULL;

	if (!seeded)
	{
		p->tests = NIL;
		p->xseed = NULL;
		p->batch_ok = batch_ok;
	}
	return seeded;
}

bool
sift_agg_unnest_exists_compile(AggPlan *p, GroupPathExtraData *extra, List *group_exprs)
{
	return sift_agg_unnest_compile(p, extra, group_exprs) && sift_agg_unnest_where(p) && sift_agg_unnest_matches_native(p);
}

static void
try_source(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, GroupPathExtraData *extra, List *group_exprs, const SiftAggRelSource *src)
{
	AggPlan		p = {.root = root,.rel = rel,.out = out};
	Relation	source = sift_agg_source_open(src->reloid, src->is_table, AccessShareLock, NULL);

	if (sift_agg_plan_bind(&p, src, source) && sift_agg_unnest_exists_seed(&p, extra) && sift_agg_unnest_exists_compile(&p, extra, group_exprs))
		sift_agg_add_join_path(&p, group_exprs, (List *) extra->havingQual, NIL, 0, sift_agg_unnest_exists_cost(&p), rel->rows);
	sift_agg_source_close(source, src->is_table, NoLock);
}

void
sift_agg_unnest_exists_paths(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, GroupPathExtraData *extra, List *group_exprs)
{
	SiftAggRelSource *src;
	int			nsrc;

	if (!sift_agg_plan_fact_ok(root, rel))
		return;
	src = sift_agg_rel_sources_alloc(root, rel, &nsrc);
	for (int i = 0; i < nsrc; i++)
		if (collect_cands(root, rel, out, extra, true, src[i].is_table, NIL, NULL) != NIL)
			try_source(root, rel, out, extra, group_exprs, &src[i]);
}
