/*
 * agg/plan/union_partial.c - an aggregate over the rows of a UNION ALL as the aggregate of the
 * groups of each arm (agg/plan/union_partial.h): supports count, exact sum, min, max,
 * exact avg (decomposed into partial sum + count per arm), and count(DISTINCT x) (deduplicated
 * per arm via arm GROUP BY keys + x).
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_clause.h"
#include "parser/parse_coerce.h"
#include "parser/parse_func.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/union_partial.h"

typedef enum PartialKind
{
	PARTIAL_NONE,
	PARTIAL_SUM,				/* the sum of the arms' values: a count, an exact sum */
	PARTIAL_SAME,				/* the aggregate of the arms' values: a min, a max */
	PARTIAL_AVG,				/* exact avg(int2/int4/int8/numeric): partial sum + partial count per arm */
	PARTIAL_DIST				/* count(DISTINCT x): push x into arm GROUP BY to deduplicate per arm */
} PartialKind;

typedef struct Partial
{
	Query	   *q;
	Index		rti;
	Query	   *setop;
	List	   *arms;
	List	   *keys;			/* GROUP BY expressions of q */
	Node	   *dist_key;		/* extra arm GROUP BY expression for count(DISTINCT x), or NULL */
	int			dist_attno;		/* 1-based column number of dist_key in the rewritten UNION ALL */
	List	   *aggs;			/* Aggrefs of q, each once */
	List	   *arm_aggs;		/* partial Aggrefs emitted by each arm (avg expands to sum + count; dist emits none) */
	List	   *agg_attnos;		/* 1-based starting column in UNION ALL for each Aggref in aggs */
	Bitmapset  *read;
	bool		ok;
} Partial;

static bool
plain_arm(const Query *a)
{
	return a->commandType == CMD_SELECT && a->setOperations == NULL && !a->hasAggs && a->groupClause == NIL && a->groupingSets == NIL && a->havingQual == NULL &&
		!a->hasWindowFuncs && !a->hasTargetSRFs && a->distinctClause == NIL && a->sortClause == NIL && a->limitCount == NULL && a->limitOffset == NULL && a->rowMarks == NIL &&
		a->cteList == NIL;
}

static bool
collect_arms(Partial *p, const Node *n)
{
	const SetOperationStmt *op = (const SetOperationStmt *) n;

	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, p->setop->rtable);

		if (rte->rtekind != RTE_SUBQUERY || !plain_arm(rte->subquery))
			return false;
		p->arms = lappend(p->arms, (Node *) n);
		return true;
	}
	return IsA(n, SetOperationStmt) && op->op == SETOP_UNION && op->all && collect_arms(p, op->larg) && collect_arms(p, op->rarg);
}

static PartialKind
partial_kind(const Aggref *a)
{
	char	   *name = get_func_name(a->aggfnoid);
	Oid			arg = list_length(a->aggargtypes) == 1 ? linitial_oid(a->aggargtypes) : InvalidOid;

	if (name == NULL || a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL || a->aggorder != NIL || a->aggdirectargs != NIL || a->aggvariadic ||
		get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE)
		return PARTIAL_NONE;
	if (a->aggdistinct != NIL)
	{
		TypeCacheEntry *tc;

		if (strcmp(name, "count") != 0 || a->aggfilter != NULL || list_length(a->args) != 1)
			return PARTIAL_NONE;
		tc = lookup_type_cache(arg, TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR);
		return (OidIsValid(tc->eq_opr) && OidIsValid(tc->lt_opr)) ? PARTIAL_DIST : PARTIAL_NONE;
	}
	if (strcmp(name, "min") == 0 || strcmp(name, "max") == 0)
		return PARTIAL_SAME;
	if (strcmp(name, "count") == 0 || (strcmp(name, "sum") == 0 && (arg == INT2OID || arg == INT4OID || arg == INT8OID || arg == NUMERICOID)))
		return PARTIAL_SUM;
	if (strcmp(name, "avg") == 0 && (arg == INT2OID || arg == INT4OID || arg == INT8OID || arg == NUMERICOID))
		return PARTIAL_AVG;
	return PARTIAL_NONE;
}

static bool
collect_aggs(Node *n, Partial *p)
{
	if (n == NULL || !p->ok)
		return false;
	if (IsA(n, Aggref))
	{
		Aggref	   *a = (Aggref *) n;
		const PartialKind pk = partial_kind(a);

		if (pk == PARTIAL_NONE)
		{
			p->ok = false;
			return false;
		}
		if (pk == PARTIAL_DIST)
		{
			Node	   *dexpr = (Node *) linitial_node(TargetEntry, a->args)->expr;

			if (p->dist_key == NULL)
				p->dist_key = copyObject(dexpr);
			else if (!equal(p->dist_key, dexpr))
			{
				p->ok = false;
				return false;
			}
		}
		if (!list_member(p->aggs, n))
			p->aggs = lappend(p->aggs, n);
		return false;
	}
	return expression_tree_walker(n, collect_aggs, p);
}

static bool
collect_reads(Node *n, Partial *p)
{
	const Var  *v = (const Var *) n;

	if (n == NULL || !p->ok)
		return false;
	if (IsA(n, Var))
	{
		p->ok = v->varlevelsup == 0 && v->varno == (int) p->rti && v->varattno > 0;
		p->read = p->ok ? bms_add_member(p->read, v->varattno) : p->read;
		return false;
	}
	return expression_tree_walker(n, collect_reads, p);
}

static List *
arm_columns(const Partial *p, const RangeTblRef *ref)
{
	List	   *cols = NIL;

	foreach_node(TargetEntry, te, rt_fetch(ref->rtindex, p->setop->rtable)->subquery->targetList)
		if (!te->resjunk)
			cols = lappend(cols, te->expr);
	return cols;
}

static bool
columns_alike(const Partial *p)
{
	const SetOperationStmt *top = castNode(SetOperationStmt, p->setop->setOperations);

	foreach_node(RangeTblRef, ref, p->arms)
	{
		List	   *cols = arm_columns(p, ref);
		int			c = -1;

		if (list_length(cols) != list_length(top->colTypes))
			return false;
		while ((c = bms_next_member(p->read, c)) >= 0)
		{
			Node	   *e = c <= list_length(cols) ? list_nth(cols, c - 1) : NULL;

			if (e == NULL || exprType(e) != list_nth_oid(top->colTypes, c - 1) || exprCollation(e) != list_nth_oid(top->colCollations, c - 1) ||
				contain_volatile_functions(e) || checkExprHasSubLink(e))
				return false;
		}
	}
	return true;
}

static Aggref *
make_partial_agg(const char *funcname, Oid argtype, Expr *arg, Expr *filter)
{
	Oid			farg = strcmp(funcname, "count") == 0 ? ANYOID : argtype;
	Oid			fn = LookupFuncName(list_make2(makeString("pg_catalog"), makeString((char *) funcname)), 1, &farg, false);
	Aggref	   *a = makeNode(Aggref);

	a->aggfnoid = fn;
	a->aggtype = get_func_rettype(fn);
	a->aggcollid = InvalidOid;
	a->inputcollid = InvalidOid;
	a->aggargtypes = list_make1_oid(argtype);
	a->args = list_make1(makeTargetEntry(copyObject(arg), 1, NULL, false));
	a->aggfilter = copyObject(filter);
	a->aggkind = AGGKIND_NORMAL;
	a->location = -1;
	return a;
}

/* Build arm_aggs and column offsets for each Aggref in p->aggs */
static void
plan_arm_outputs(Partial *p)
{
	int			col = list_length(p->keys);

	if (p->dist_key != NULL)
		p->dist_attno = ++col;
	foreach_node(Aggref, a, p->aggs)
	{
		const PartialKind pk = partial_kind(a);

		if (pk == PARTIAL_DIST)
			p->agg_attnos = lappend_int(p->agg_attnos, p->dist_attno);
		else if (pk == PARTIAL_AVG)
		{
			Oid			argtype = linitial_oid(a->aggargtypes);
			Expr	   *arg = linitial_node(TargetEntry, a->args)->expr;

			p->agg_attnos = lappend_int(p->agg_attnos, col + 1);
			p->arm_aggs = lappend(p->arm_aggs, make_partial_agg("sum", argtype, arg, a->aggfilter));
			p->arm_aggs = lappend(p->arm_aggs, make_partial_agg("count", argtype, arg, a->aggfilter));
			col += 2;
		}
		else
		{
			p->agg_attnos = lappend_int(p->agg_attnos, ++col);
			p->arm_aggs = lappend(p->arm_aggs, a);
		}
	}
}

static bool
partial_of(Partial *p)
{
	Query	   *q = p->q;
	const Node *from;
	const RangeTblEntry *rte;
	Node	   *where = q->jointree->quals;

	if (q->commandType != CMD_SELECT || (!q->hasAggs && q->groupClause == NIL) || q->groupingSets != NIL || q->hasSubLinks || q->hasTargetSRFs || q->rowMarks != NIL ||
		q->setOperations != NULL || list_length(q->jointree->fromlist) != 1 || !IsA((from = linitial(q->jointree->fromlist)), RangeTblRef))
		return false;
	p->rti = ((const RangeTblRef *) from)->rtindex;
	rte = rt_fetch(p->rti, q->rtable);
	if (rte->rtekind != RTE_SUBQUERY || rte->lateral || rte->security_barrier || (p->setop = rte->subquery)->setOperations == NULL || p->setop->sortClause != NIL ||
		p->setop->limitCount != NULL || p->setop->limitOffset != NULL || p->setop->rowMarks != NIL || p->setop->cteList != NIL || !collect_arms(p, p->setop->setOperations))
		return false;
	foreach_node(SortGroupClause, sgc, q->groupClause)
		p->keys = lappend(p->keys, copyObject(sift_agg_ungroup_expr(q, get_sortgroupclause_expr(sgc, q->targetList))));
	p->ok = true;
	collect_aggs((Node *) q->targetList, p);
	collect_aggs(q->havingQual, p);
	foreach_node(Aggref, a, p->aggs)
		collect_reads((Node *) a, p);
	collect_reads((Node *) p->keys, p);
	collect_reads(where, p);
	if (!p->ok || contain_volatile_functions((Node *) p->keys) || contain_volatile_functions((Node *) p->aggs) ||
		contain_volatile_functions(where) || !columns_alike(p))
		return false;
	plan_arm_outputs(p);
	return true;
}

typedef struct ToArm
{
	Index		rti;
	List	   *cols;
} ToArm;

static Node *
to_arm(Node *n, ToArm *t)
{
	if (n != NULL && IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == (int) t->rti)
		return copyObject(list_nth(t->cols, ((Var *) n)->varattno - 1));
	return expression_tree_mutator(n, to_arm, t);
}

static Query *
arm_groups(const Partial *p, const RangeTblRef *ref)
{
	ToArm		t = {p->rti, arm_columns(p, ref)};
	Query	   *a = copyObject(rt_fetch(ref->rtindex, p->setop->rtable)->subquery);
	ListCell   *sgc = list_head(p->q->groupClause);
	AttrNumber	resno = 0;

	a->targetList = NIL;
	foreach_ptr(Node, key, p->keys)
	{
		TargetEntry *te = makeTargetEntry((Expr *) to_arm(key, &t), resno + 1, psprintf("k%d", resno + 1), false);
		SortGroupClause *g = copyObject(lfirst_node(SortGroupClause, sgc));

		te->ressortgroupref = g->tleSortGroupRef = ++resno;
		a->targetList = lappend(a->targetList, te);
		a->groupClause = lappend(a->groupClause, g);
		sgc = lnext(p->q->groupClause, sgc);
	}
	if (p->dist_key != NULL)
	{
		Node	   *dk = to_arm(p->dist_key, &t);
		TargetEntry *te = makeTargetEntry((Expr *) dk, resno + 1, psprintf("d%d", resno + 1), false);
		SortGroupClause *g = makeNode(SortGroupClause);

		get_sort_group_operators(exprType(dk), true, true, false, &g->sortop, &g->eqop, NULL, &g->hashable);
		te->ressortgroupref = g->tleSortGroupRef = ++resno;
		a->targetList = lappend(a->targetList, te);
		a->groupClause = lappend(a->groupClause, g);
	}
	foreach_ptr(Node, agg, p->arm_aggs)
	{
		resno++;
		a->targetList = lappend(a->targetList, makeTargetEntry((Expr *) to_arm(agg, &t), resno, psprintf("a%d", resno), false));
	}
	if (p->q->jointree->quals != NULL)
		a->jointree->quals = (Node *) make_and_qual(a->jointree->quals, to_arm(p->q->jointree->quals, &t));
	a->hasAggs = p->arm_aggs != NIL;
	return a;
}

static Node *
setop_of(Node *n, const List *cols)
{
	SetOperationStmt *op;

	if (IsA(n, RangeTblRef))
		return copyObject(n);
	op = copyObject((SetOperationStmt *) n);
	op->larg = setop_of(op->larg, cols);
	op->rarg = setop_of(op->rarg, cols);
	op->colTypes = op->colTypmods = op->colCollations = NIL;
	foreach_ptr(Node, c, cols)
	{
		op->colTypes = lappend_oid(op->colTypes, exprType(c));
		op->colTypmods = lappend_int(op->colTypmods, exprTypmod(c));
		op->colCollations = lappend_oid(op->colCollations, exprCollation(c));
	}
	return (Node *) op;
}

static void
group_arms(Partial *p, RangeTblEntry *rte)
{
	List	   *cols = list_copy(p->keys);
	List	   *names = NIL;
	const Index leftmost = linitial_node(RangeTblRef, p->arms)->rtindex;
	AttrNumber	resno = 0;

	if (p->dist_key != NULL)
		cols = lappend(cols, p->dist_key);
	cols = list_concat(cols, list_copy(p->arm_aggs));
	p->setop->setOperations = setop_of(p->setop->setOperations, cols);
	p->setop->targetList = NIL;
	foreach_ptr(Node, c, cols)
	{
		char	   *name = psprintf("%c%d", resno < list_length(p->keys) ? 'k' : 'a', resno + 1);
		Var		   *v = makeVar(leftmost, ++resno, exprType(c), exprTypmod(c), exprCollation(c), 0);

		p->setop->targetList = lappend(p->setop->targetList, makeTargetEntry((Expr *) v, resno, name, false));
		names = lappend(names, makeString(name));
	}
	foreach_node(RangeTblRef, ref, p->arms)
	{
		RangeTblEntry *arm = rt_fetch(ref->rtindex, p->setop->rtable);

		arm->subquery = arm_groups(p, ref);
		arm->eref->colnames = list_copy(names);
	}
	rte->eref->colnames = names;
}

static Node *
sum_of_col(Index rti, AttrNumber attno, Oid coltype, Oid target_type)
{
	Var		   *v = makeVar(rti, attno, coltype, -1, InvalidOid, 0);
	Oid			sum = LookupFuncName(list_make2(makeString("pg_catalog"), makeString("sum")), 1, &coltype, false);
	Aggref	   *c = makeNode(Aggref);

	c->aggfnoid = sum;
	c->aggtype = get_func_rettype(sum);
	c->aggargtypes = list_make1_oid(coltype);
	c->args = list_make1(makeTargetEntry((Expr *) v, 1, NULL, false));
	c->aggkind = AGGKIND_NORMAL;
	c->location = -1;
	if (c->aggtype == target_type)
		return (Node *) c;
	return coerce_to_target_type(NULL, (Node *) c, c->aggtype, target_type, -1, COERCION_EXPLICIT, COERCE_IMPLICIT_CAST, -1);
}

static Node *
combined(const Partial *p, Aggref *a, int agg_idx)
{
	const PartialKind pk = partial_kind(a);
	const AttrNumber attno = (AttrNumber) list_nth_int(p->agg_attnos, agg_idx);

	if (pk == PARTIAL_DIST)
	{
		Aggref	   *c = copyObject(a);
		Var		   *v = makeVar(p->rti, attno, exprType(p->dist_key), exprTypmod(p->dist_key), exprCollation(p->dist_key), 0);
		TargetEntry *te = makeTargetEntry((Expr *) v, 1, NULL, false);

		te->ressortgroupref = linitial_node(TargetEntry, a->args)->ressortgroupref;
		c->args = list_make1(te);
		c->aggfilter = NULL;
		return (Node *) c;
	}
	if (pk == PARTIAL_AVG)
	{
		Oid			argtype = linitial_oid(a->aggargtypes);
		Oid			arm_sum_fn = LookupFuncName(list_make2(makeString("pg_catalog"), makeString("sum")), 1, &argtype, false);
		Oid			arm_sum_type = get_func_rettype(arm_sum_fn);
		Node	   *num_sum = sum_of_col(p->rti, attno, arm_sum_type, NUMERICOID);
		Node	   *num_cnt = sum_of_col(p->rti, attno + 1, INT8OID, NUMERICOID);
		Oid			gt_op = LookupOperName(NULL, list_make2(makeString("pg_catalog"), makeString(">")), NUMERICOID, NUMERICOID, false, -1);
		Oid			div_op = LookupOperName(NULL, list_make2(makeString("pg_catalog"), makeString("/")), NUMERICOID, NUMERICOID, false, -1);
		Const	   *zero = makeConst(NUMERICOID, -1, InvalidOid, -1, DirectFunctionCall1(int8_numeric, Int64GetDatum(0)), false, false);
		CaseWhen   *when = makeNode(CaseWhen);
		CaseExpr   *ce = makeNode(CaseExpr);

		when->expr = (Expr *) make_opclause(gt_op, BOOLOID, false, (Expr *) copyObject(num_cnt), (Expr *) zero, InvalidOid, InvalidOid);
		when->result = (Expr *) make_opclause(div_op, NUMERICOID, false, (Expr *) num_sum, (Expr *) num_cnt, InvalidOid, InvalidOid);
		when->location = -1;
		ce->casetype = NUMERICOID;
		ce->casecollid = InvalidOid;
		ce->args = list_make1(when);
		ce->defresult = (Expr *) makeNullConst(NUMERICOID, -1, InvalidOid);
		ce->location = -1;
		return (Node *) ce;
	}
	if (pk == PARTIAL_SAME)
	{
		Var		   *v = makeVar(p->rti, attno, a->aggtype, -1, a->aggcollid, 0);
		Aggref	   *c = copyObject(a);

		c->args = list_make1(makeTargetEntry((Expr *) v, 1, NULL, false));
		c->aggfilter = NULL;
		c->aggstar = false;
		return (Node *) c;
	}
	{
		Node	   *s = sum_of_col(p->rti, attno, a->aggtype, a->aggtype);
		char	   *name = get_func_name(a->aggfnoid);

		if (p->keys == NIL && p->dist_key != NULL && a->aggtype == INT8OID && name != NULL && strcmp(name, "count") == 0)
		{
			CoalesceExpr *ce = makeNode(CoalesceExpr);
			Const	   *zero = makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);

			ce->coalescetype = INT8OID;
			ce->coalescecollid = InvalidOid;
			ce->args = list_make2(s, zero);
			ce->location = -1;
			return (Node *) ce;
		}
		return s;
	}
}

static int
index_of(const List *l, const Node *n)
{
	int			i = 0;

	foreach_ptr(Node, e, l)
	{
		if (equal(e, n))
			return i;
		i++;
	}
	return -1;
}

static Node *
to_combined(Node *n, Partial *p)
{
	int			at;

	if (n == NULL)
		return NULL;
	if ((at = index_of(p->keys, n)) >= 0)
		return (Node *) makeVar(p->rti, at + 1, exprType(n), exprTypmod(n), exprCollation(n), 0);
	if (IsA(n, Aggref))
		return combined(p, (Aggref *) n, index_of(p->aggs, n));
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == (int) p->rti)
		p->ok = false;
	return expression_tree_mutator(n, to_combined, p);
}

static List **
group_exprs(const Query *q)
{
#if PG_VERSION_NUM >= 180000
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_GROUP)
			return &rte->groupexprs;
#endif
	return NULL;
}

static bool
rewrite_level(Query *q, bool apply)
{
	Partial		p = {.q = q};
	List	  **group = group_exprs(q);
	List	   *tlist,
			   *grouped;
	Node	   *having;

	if (!partial_of(&p))
		return false;
	tlist = (List *) to_combined((Node *) q->targetList, &p);
	having = to_combined(q->havingQual, &p);
	grouped = group != NULL ? (List *) to_combined((Node *) *group, &p) : NIL;
	if (!p.ok || !apply)
		return p.ok;
	group_arms(&p, rt_fetch(p.rti, q->rtable));
	q->targetList = tlist;
	q->havingQual = having;
	q->jointree->quals = NULL;
	if (group != NULL)
		*group = grouped;
	return true;
}

typedef struct Walk
{
	bool		apply;
	bool		found;
} Walk;

static bool
walk(Node *n, Walk *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, walk, w);
	w->found |= rewrite_level((Query *) n, w->apply);
	return query_tree_walker((Query *) n, walk, w, 0);
}

bool
sift_agg_union_partials(Query *q, bool apply)
{
	Walk		w = {.apply = apply};

	if (q->commandType != CMD_SELECT)
		return false;
	walk((Node *) q, &w);
	return w.found;
}
