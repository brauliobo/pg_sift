/*
 * agg/plan/union_partial.c - an aggregate over the rows of a UNION ALL as the aggregate of the groups of each arm (agg/plan/union_partial.h).
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_agg.h"
#include "parser/parse_coerce.h"
#include "parser/parse_func.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/ht/ht.h"
#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/union_partial.h"

typedef struct Partial
{
	Query	   *q;				/* the aggregate over the rows of the UNION ALL */
	Index		rti;			/* its one FROM item, the sub-select or CTE of the UNION ALL */
	CommonTableExpr *cte;		/* non-NULL when rti is a single-ref RTE_CTE to inline */
	Query	   *setop;
	List	   *arms;			/* the RangeTblRef of each arm in setop, in the order of the set operation */
	List	   *keys;			/* the GROUP BY expressions of q, of the columns of the UNION ALL */
	Expr	   *dist_expr;		/* single non-disjoint DISTINCT agg argument pushed as an arm key */
	List	   *aggs;			/* the aggregates of q, each once */
	List	   *parts;			/* what each arm computes of them, in their order: an average its sum and its count, any other aggregate itself */
	List	   *part_at;		/* of each aggregate, the position of its first part */
	Bitmapset  *read;			/* the columns of the UNION ALL that q reads */
	bool		disjoint;		/* a key is a different constant in each arm: every group is the rows of one arm */
	bool		distinct;		/* SELECT DISTINCT over UNION ALL converted to GROUP BY */
	bool		ok;
} Partial;

/* an arm whose rows are those of its FROM list: no aggregate, grouping, window, set-returning function, DISTINCT, sort, limit, row lock or WITH */
static bool
plain_arm(const Query *a)
{
	return a->commandType == CMD_SELECT && a->setOperations == NULL && !a->hasAggs && a->groupClause == NIL && a->groupingSets == NIL && a->havingQual == NULL &&
		!a->hasWindowFuncs && !a->hasTargetSRFs && a->distinctClause == NIL && a->sortClause == NIL && a->limitCount == NULL && a->limitOffset == NULL && a->rowMarks == NIL &&
		a->cteList == NIL;
}

/* the arms of the tree n under UNION ALL alone, each a plain sub-select */
static bool
collect_arms(Partial *p, const Node *n)
{
	const SetOperationStmt *op = (const SetOperationStmt *) n;

	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, p->setop->rtable);

		if (rte->rtekind != RTE_SUBQUERY || !plain_arm(rte->subquery))
			return false;
		p->arms = lappend(p->arms, (Node *) n);
		return true;
	}
	return IsA(n, SetOperationStmt) && op->op == SETOP_UNION && op->all &&
		collect_arms(p, op->larg) && collect_arms(p, op->rarg);
}

typedef enum PartialKind
{
	PARTIAL_NONE,
	PARTIAL_SUM,				/* the sum of the arms' values: a count, an exact sum */
	PARTIAL_SAME,				/* the aggregate of the arms' values: a min, a max */
	PARTIAL_AVG,				/* the sum of the arms' sums over the sum of their counts, as numeric_div of avg's final function */
	PARTIAL_DISTINCT			/* count/sum(DISTINCT x) over non-disjoint arms: arms deduplicate (keys, x), outer aggregates DISTINCT x */
} PartialKind;

static bool
exact_sum_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || t == NUMERICOID;
}

/* how the values of the arms give an aggregate of pg_catalog over their rows: count, sum and average of integers or numerics (a float sum depends on the order), min, max;
 * count(DISTINCT) the sum of the arms' counts when no group takes rows of two arms; count/sum(DISTINCT x) when arms group by x too */
static PartialKind
partial_kind(const Partial *p, const Aggref *a)
{
	char	   *name = get_func_name(a->aggfnoid);
	Oid			arg = list_length(a->aggargtypes) == 1 ? linitial_oid(a->aggargtypes) : InvalidOid;
	const bool	count = name != NULL && strcmp(name, "count") == 0;
	const bool	exact_sum = name != NULL && strcmp(name, "sum") == 0 && exact_sum_type(arg);

	if (name == NULL || a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL || a->aggorder != NIL ||
		a->aggdirectargs != NIL || a->aggvariadic || get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE)
		return PARTIAL_NONE;
	if (a->aggdistinct != NIL)
	{
		if (p->disjoint)
		{
			if (count || exact_sum)
				return PARTIAL_SUM;
			if (strcmp(name, "min") == 0 || strcmp(name, "max") == 0)
				return PARTIAL_SAME;
			if (strcmp(name, "avg") == 0 && exact_sum_type(arg))
				return PARTIAL_AVG;
		}
		if (list_length(a->aggdistinct) == 1 && (count || exact_sum) && a->aggfilter == NULL &&
			list_length(a->args) == 1)
			return PARTIAL_DISTINCT;
		return PARTIAL_NONE;
	}
	if (strcmp(name, "min") == 0 || strcmp(name, "max") == 0)
		return PARTIAL_SAME;
	if (count || exact_sum || (p->disjoint && strcmp(name, "sum") == 0 && (arg == FLOAT4OID || arg == FLOAT8OID)))
		return PARTIAL_SUM;
	if (strcmp(name, "avg") == 0 && exact_sum_type(arg))
		return PARTIAL_AVG;
	if (p->disjoint && p->q->groupingSets == NIL && strcmp(name, "avg") == 0 && arg == FLOAT8OID)
		return PARTIAL_SAME;
	return PARTIAL_NONE;
}

/* the aggregates of q, each once (ok turns false for one that the groups of the arms do not give) */
static bool
collect_aggs(Node *n, Partial *p)
{
	if (n == NULL || !p->ok)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref))
	{
		Aggref	   *a = (Aggref *) n;
		const PartialKind k = partial_kind(p, a);

		if (k == PARTIAL_NONE)
			p->ok = false;
		else if (k == PARTIAL_DISTINCT)
		{
			Expr	   *e = linitial_node(TargetEntry, a->args)->expr;

			if (p->dist_expr == NULL)
				p->dist_expr = e;
			else if (!equal(p->dist_expr, e))
				p->ok = false;
		}
		if (!list_member(p->aggs, n))
			p->aggs = lappend(p->aggs, n);
		return false;
	}
	return expression_tree_walker(n, collect_aggs, p);
}

/* what the arms compute reads only columns of the UNION ALL, and nothing volatile; the columns it reads */
static bool
collect_reads(Node *n, Partial *p)
{
	const Var  *v = (const Var *) n;

	if (n == NULL || !p->ok)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		p->ok = v->varlevelsup == 0 && v->varno == (int) p->rti && v->varattno > 0;
		p->read = p->ok ? bms_add_member(p->read, v->varattno) : p->read;
		return false;
	}
	return expression_tree_walker(n, collect_reads, p);
}

/* the expressions of the output columns of the arm */
static List *
arm_columns(const Partial *p, const RangeTblRef *ref)
{
	List	   *cols = NIL;

	foreach_node(TargetEntry, te, rt_fetch(ref->rtindex, p->setop->rtable)->subquery->targetList)
		if (!te->resjunk)
			cols = lappend(cols, te->expr);
	return cols;
}

/* every column q reads is in each arm of the type and collation of the set operation's, and computed alike however often the arm computes it */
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
			const Oid	want_coll = list_nth_oid(top->colCollations, c - 1);
			const Oid	ecoll = e != NULL ? exprCollation(e) : InvalidOid;

			if (e == NULL || exprType(e) != list_nth_oid(top->colTypes, c - 1) ||
				(ecoll != want_coll && ecoll != InvalidOid && want_coll != InvalidOid) ||
				contain_volatile_functions(e) || checkExprHasSubLink(e))
				return false;
		}
	}
	return true;
}

static uint32
const_hash(const void *key, Size keysize)
{
	const Const *c = *(const Const *const *) key;

	return datum_image_hash(c->constvalue, c->constbyval, c->constlen);
}

static int
const_match(const void *key1, const void *key2, Size keysize)
{
	const Const *a = *(const Const *const *) key1;
	const Const *b = *(const Const *const *) key2;

	return !datum_image_eq(a->constvalue, b->constvalue, a->constbyval, a->constlen);
}

static bool
const_key_type(Oid type, Oid collid)
{
	switch (type)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case BOOLOID:
		case DATEOID:
			return true;
		case TEXTOID:
		case VARCHAROID:
			return sift_text_bytes_equal(collid);
		default:
			return false;
	}
}

/* column attno of the UNION ALL is a constant, not NULL, in each arm, and no two arms have the same one */
static bool
discriminates(const Partial *p, AttrNumber attno)
{
	const SetOperationStmt *top = castNode(SetOperationStmt, p->setop->setOperations);
	const Oid	type = list_nth_oid(top->colTypes, attno - 1);
	const Oid	collid = list_nth_oid(top->colCollations, attno - 1);
	HASHCTL		ctl = {.keysize = sizeof(Const *), .entrysize = sizeof(Const *), .hash = const_hash, .match = const_match};
	HTAB	   *seen;
	bool		unique = true;

	if (!const_key_type(type, collid))
		return false;
	seen = hash_create("sift union arm keys", list_length(p->arms), &ctl, HASH_ELEM | HASH_FUNCTION | HASH_COMPARE);
	foreach_node(RangeTblRef, ref, p->arms)
	{
		List	   *cols = arm_columns(p, ref);
		const Const *k = attno <= list_length(cols) ? list_nth(cols, attno - 1) : NULL;
		bool		found;

		CHECK_FOR_INTERRUPTS();
		list_free(cols);
		if (k == NULL || !IsA(k, Const) || k->constisnull || k->consttype != type)
		{
			unique = false;
			break;
		}
		hash_search(seen, &k, HASH_ENTER, &found);
		if (found)
		{
			unique = false;
			break;
		}
	}
	hash_destroy(seen);
	return unique;
}

/* key's sortgroupref appears in every expanded grouping set when groupingSets != NIL */
static bool
key_in_all_sets(const Query *q, Index ref)
{
	if (q->groupingSets == NIL)
		return true;
	foreach_ptr(List, set, expand_grouping_sets(q->groupingSets, q->groupDistinct, -1))
		if (!list_member_int(set, (int) ref))
			return false;
	return true;
}

/* some key of q is a column of the UNION ALL that discriminates its arms (and stays in every grouping set) */
static bool
keys_disjoint(const Partial *p)
{
	ListCell   *key_cell;
	ListCell   *sgc_cell;
	List	   *clauses = p->distinct ? p->q->distinctClause : p->q->groupClause;

	forboth(key_cell, p->keys, sgc_cell, clauses)
	{
		Node	   *key = lfirst(key_cell);
		const SortGroupClause *sgc = lfirst_node(SortGroupClause, sgc_cell);
		const Var  *v = (const Var *) key;

		if (IsA(key, Var) && v->varlevelsup == 0 && v->varno == (int) p->rti && v->varattno > 0 &&
			discriminates(p, v->varattno) && key_in_all_sets(p->q, sgc->tleSortGroupRef))
			return true;
	}
	return false;
}

/* the aggregate of pg_catalog name over the argument and FILTER of a */
static Aggref *
part_of(const Aggref *a, const char *name)
{
	Aggref	   *c = (Aggref *) copyObjectImpl(a);
	const Oid	argtype = strcmp(name, "count") == 0 ? ANYOID : linitial_oid(a->aggargtypes);

	c->aggfnoid = LookupFuncName(list_make2(makeString("pg_catalog"), makeString(pstrdup(name))), 1, &argtype, false);
	c->aggtype = get_func_rettype(c->aggfnoid);
	c->aggcollid = InvalidOid;
	return c;
}

/* what the arms compute of the aggregates */
static void
collect_parts(Partial *p)
{
	int			at = 0;

	foreach_node(Aggref, a, p->aggs)
	{
		const PartialKind kind = partial_kind(p, a);

		if (kind == PARTIAL_DISTINCT)
		{
			p->part_at = lappend_int(p->part_at, -1);
			continue;
		}
		p->part_at = lappend_int(p->part_at, at);
		if (kind == PARTIAL_AVG)
		{
			p->parts = lappend(lappend(p->parts, part_of(a, "sum")), part_of(a, "count"));
			at += 2;
		}
		else
		{
			p->parts = lappend(p->parts, a);
			at++;
		}
	}
}

static CommonTableExpr *
resolve_single_cte(const Query *q, const RangeTblEntry *rte)
{
	if (rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup != 0)
		return NULL;
	foreach_node(CommonTableExpr, cte, q->cteList)
		if (strcmp(cte->ctename, rte->ctename) == 0)
			return !cte->cterecursive && cte->cterefcount == 1 &&
				cte->ctematerialized != CTEMaterializeAlways && IsA(cte->ctequery, Query) ? cte : NULL;
	return NULL;
}

static bool
has_cte_ref(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	if (IsA(n, RangeTblEntry))
		return ((const RangeTblEntry *) n)->rtekind == RTE_CTE;
	if (IsA(n, Query))
		return query_tree_walker((Query *) n, has_cte_ref, ctx, QTW_EXAMINE_RTES_BEFORE);
	return expression_tree_walker(n, has_cte_ref, ctx);
}

/* the aggregate query (or SELECT DISTINCT) over one UNION ALL sub-select (or single-ref CTE) whose keys, aggregates and WHERE the arms can compute */
static bool
partial_of(Partial *p)
{
	Query	   *q = p->q;
	const Node *from;
	const RangeTblEntry *rte;
	Node	   *where = q->jointree->quals;
	List	   *clauses;

	if (q->commandType != CMD_SELECT || q->hasSubLinks || q->hasTargetSRFs || q->rowMarks != NIL ||
		q->hasWindowFuncs || q->hasDistinctOn || q->setOperations != NULL ||
		list_length(q->jointree->fromlist) != 1 || !IsA((from = linitial(q->jointree->fromlist)), RangeTblRef))
		return false;
	p->distinct = q->distinctClause != NIL && !q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && q->havingQual == NULL;
	if (!p->distinct && ((!q->hasAggs && q->groupClause == NIL) || q->distinctClause != NIL))
		return false;
	p->rti = ((const RangeTblRef *) from)->rtindex;
	rte = rt_fetch(p->rti, q->rtable);
	if (rte->lateral || rte->security_barrier)
		return false;
	if (rte->rtekind == RTE_SUBQUERY)
		p->setop = rte->subquery;
	else if ((p->cte = resolve_single_cte(q, rte)) != NULL)
	{
		p->setop = castNode(Query, p->cte->ctequery);
		if (has_cte_ref((Node *) p->setop, NULL))
			return false;
	}
	else
		return false;
	if (p->setop->setOperations == NULL || p->setop->sortClause != NIL ||
		p->setop->limitCount != NULL || p->setop->limitOffset != NULL || p->setop->rowMarks != NIL || p->setop->cteList != NIL ||
		!collect_arms(p, p->setop->setOperations))
		return false;
	clauses = p->distinct ? q->distinctClause : q->groupClause;
	foreach_node(SortGroupClause, sgc, clauses)
		p->keys = lappend(p->keys, copyObject(sift_agg_ungroup_expr(q, get_sortgroupclause_expr(sgc, q->targetList))));
	p->ok = true;
	p->disjoint = keys_disjoint(p);
	collect_aggs((Node *) q->targetList, p);
	collect_aggs(q->havingQual, p);
	foreach_node(Aggref, a, p->aggs)
		collect_reads((Node *) a, p);
	collect_reads((Node *) p->keys, p);
	if (p->dist_expr != NULL)
		collect_reads((Node *) p->dist_expr, p);
	collect_reads(where, p);
	if (!p->ok || contain_volatile_functions((Node *) p->keys) || contain_volatile_functions((Node *) p->aggs) ||
		contain_volatile_functions((Node *) p->dist_expr) || contain_volatile_functions(where) || !columns_alike(p))
		return false;
	collect_parts(p);
	return true;
}

typedef struct ToArm
{
	Index		rti;
	List	   *cols;
} ToArm;

/* the expression of the query as the arm computes it: each column of the UNION ALL the arm's expression of it */
static Node *
to_arm(Node *n, ToArm *t)
{
	if (n != NULL && IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == (int) t->rti)
		return copyObject(list_nth(t->cols, ((Var *) n)->varattno - 1));
	return expression_tree_mutator(n, to_arm, t);
}

/* the arm grouped by the keys of the query (and distinct agg arg when non-disjoint), its columns the keys, optional distinct arg, and the aggregates of its rows that pass the WHERE of the query too */
static Query *
arm_groups(const Partial *p, const RangeTblRef *ref)
{
	ToArm		t = {p->rti, arm_columns(p, ref)};
	Query	   *a = copyObject(rt_fetch(ref->rtindex, p->setop->rtable)->subquery);
	List	   *clauses = p->distinct ? p->q->distinctClause : p->q->groupClause;
	ListCell   *sgc = list_head(clauses);
	AttrNumber	resno = 0;

	a->targetList = NIL;
	foreach_ptr(Node, key, p->keys)
	{
		TargetEntry *te = makeTargetEntry((Expr *) to_arm(key, &t), resno + 1, psprintf("k%d", resno + 1), false);
		SortGroupClause *g = copyObject(lfirst_node(SortGroupClause, sgc));

		te->ressortgroupref = g->tleSortGroupRef = ++resno;
		a->targetList = lappend(a->targetList, te);
		a->groupClause = lappend(a->groupClause, g);
		sgc = lnext(clauses, sgc);
	}
	if (p->dist_expr != NULL)
	{
		Expr	   *de = (Expr *) to_arm((Node *) p->dist_expr, &t);
		TargetEntry *te = makeTargetEntry(de, resno + 1, psprintf("d%d", resno + 1), false);
		SortGroupClause *g = makeNode(SortGroupClause);

		get_sort_group_operators(exprType((Node *) de), true, true, false, &g->sortop, &g->eqop, NULL, &g->hashable);
		te->ressortgroupref = g->tleSortGroupRef = ++resno;
		a->targetList = lappend(a->targetList, te);
		a->groupClause = lappend(a->groupClause, g);
	}
	foreach_ptr(Node, agg, p->parts)
	{
		resno++;
		a->targetList = lappend(a->targetList, makeTargetEntry((Expr *) to_arm(agg, &t), resno, psprintf("a%d", resno), false));
	}
	if (p->q->jointree->quals != NULL)
		a->jointree->quals = (Node *) make_and_qual(a->jointree->quals, to_arm(p->q->jointree->quals, &t));
	a->hasAggs = true;
	return a;
}

/* the set operation n over the grouped arms, its columns of the types of cols */
static void
set_grouped_columns(Node *n, const List *cols)
{
	SetOperationStmt *op;

	check_stack_depth();
	if (IsA(n, RangeTblRef))
		return;
	op = castNode(SetOperationStmt, n);
	set_grouped_columns(op->larg, cols);
	set_grouped_columns(op->rarg, cols);
	op->colTypes = op->colTypmods = op->colCollations = NIL;
	foreach_ptr(Node, c, cols)
	{
		op->colTypes = lappend_oid(op->colTypes, exprType(c));
		op->colTypmods = lappend_int(op->colTypmods, exprTypmod(c));
		op->colCollations = lappend_oid(op->colCollations, exprCollation(c));
	}
}

/* the UNION ALL of the grouped arms: its columns the keys, optional distinct col, then the parts of the aggregates of each arm's rows */
static void
group_arms(Partial *p, RangeTblEntry *rte)
{
	List	   *cols = list_copy(p->keys);
	List	   *names = NIL;
	const Index leftmost = linitial_node(RangeTblRef, p->arms)->rtindex;
	AttrNumber	resno = 0;

	if (p->dist_expr != NULL)
		cols = lappend(cols, p->dist_expr);
	cols = list_concat(cols, list_copy(p->parts));
	set_grouped_columns(p->setop->setOperations, cols);
	p->setop->targetList = NIL;
	foreach_ptr(Node, c, cols)
	{
		const int	nkeys = list_length(p->keys) + (p->dist_expr != NULL ? 1 : 0);
		char	   *name = psprintf("%c%d", resno < list_length(p->keys) ? 'k' : resno < nkeys ? 'd' : 'a', resno + 1);
		Var		   *v = makeVar(leftmost, ++resno, exprType(c), exprTypmod(c), exprCollation(c), 0);

		p->setop->targetList = lappend(p->setop->targetList, makeTargetEntry((Expr *) v, resno, name, false));
		names = lappend(names, makeString(name));
	}
	/* the planner makes the arms members of the UNION ALL relation and sizes each by the names of its entry */
	foreach_node(RangeTblRef, ref, p->arms)
	{
		RangeTblEntry *arm = rt_fetch(ref->rtindex, p->setop->rtable);

		arm->subquery = arm_groups(p, ref);
		arm->eref->colnames = list_copy(names);
	}
	rte->eref->colnames = names;
}

/* the aggregate of the values of part, the column of the arms at attno: the sum of the counts or the sums, or the min or the max of the minima or maxima */
static Aggref *
over_arms(const Partial *p, const Aggref *part, AttrNumber attno, bool sum)
{
	Var		   *v = makeVar(p->rti, attno, part->aggtype, -1, part->aggcollid, 0);
	Aggref	   *c = (Aggref *) copyObjectImpl(part);

	c->args = sift_agg_arg_list((Expr *) v);
	c->aggfilter = NULL;
	c->aggstar = false;
	c->aggdistinct = NIL;
	if (!sum)
		return c;
	c->aggfnoid = LookupFuncName(list_make2(makeString("pg_catalog"), makeString("sum")), 1, &part->aggtype, false);
	c->aggtype = get_func_rettype(c->aggfnoid);
	c->aggargtypes = list_make1_oid(part->aggtype);
	c->aggcollid = c->inputcollid = InvalidOid;
	return c;
}

static bool
is_count_agg(const Aggref *a)
{
	const char *name = get_func_name(a->aggfnoid);

	return name != NULL && get_func_namespace(a->aggfnoid) == PG_CATALOG_NAMESPACE && strcmp(name, "count") == 0;
}

/* a over the values of its parts at attno: a sum in the type of a, an average the numeric quotient of the sums of the sums and the counts, a min or a max as it is, or DISTINCT over pushed arm key */
static Node *
combined(const Partial *p, Aggref *a, AttrNumber attno)
{
	const PartialKind kind = partial_kind(p, a);
	const int	nkeycols = list_length(p->keys) + (p->dist_expr != NULL ? 1 : 0);
	Aggref	   *c;
	Node	   *res;

	if (kind == PARTIAL_DISTINCT)
	{
		Var		   *v = makeVar(p->rti, list_length(p->keys) + 1, exprType((Node *) p->dist_expr),
								exprTypmod((Node *) p->dist_expr), exprCollation((Node *) p->dist_expr), 0);

		c = copyObject(a);
		linitial_node(TargetEntry, c->args)->expr = (Expr *) v;
		return (Node *) c;
	}
	if (kind == PARTIAL_AVG)
		return (Node *) makeFuncExpr(F_NUMERIC_DIV, NUMERICOID,
									 list_make2(over_arms(p, list_nth(p->parts, attno - nkeycols - 1), attno, true),
												over_arms(p, list_nth(p->parts, attno - nkeycols), attno + 1, true)),
									 InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	c = over_arms(p, a, attno, kind == PARTIAL_SUM);
	if (kind == PARTIAL_SAME)
		return (Node *) c;
	res = coerce_to_target_type(NULL, (Node *) c, c->aggtype, a->aggtype, -1, COERCION_EXPLICIT, COERCE_IMPLICIT_CAST, -1);
	if (is_count_agg(a))
	{
		CoalesceExpr *co = makeNode(CoalesceExpr);

		co->coalescetype = INT8OID;
		co->coalescecollid = InvalidOid;
		co->args = list_make2(res, makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true));
		co->location = -1;
		return (Node *) co;
	}
	return res;
}

/* the position of the first element of l equal to n, -1 for none */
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

/* an expression of q above its rows: a key the column of the arms that holds it, an aggregate the combination of the arms' values; ok turns false for any other read of the UNION ALL */
static Node *
to_combined(Node *n, Partial *p)
{
	int			at;

	if (n == NULL)
		return NULL;
	if ((at = index_of(p->keys, n)) >= 0)
		return (Node *) makeVar(p->rti, at + 1, exprType(n), exprTypmod(n), exprCollation(n), 0);
	if (IsA(n, Aggref))
	{
		const int	nkeycols = list_length(p->keys) + (p->dist_expr != NULL ? 1 : 0);
		const int	at_part = list_nth_int(p->part_at, index_of(p->aggs, n));

		return combined(p, (Aggref *) n, nkeycols + at_part + 1);
	}
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == (int) p->rti)
		p->ok = false;
	return expression_tree_mutator(n, to_combined, p);
}

/* q as the aggregate of the groups of its arms, or false when q reads the UNION ALL otherwise than through its keys and aggregates */
static bool
rewrite_level(Query *q)
{
	Partial		p = {.q = q};
	List	  **group = sift_agg_group_exprs(q);
	List	   *tlist,
			   *grouped;
	Node	   *having;

	if (!partial_of(&p))
		return false;
	tlist = (List *) to_combined((Node *) q->targetList, &p);
	having = to_combined(q->havingQual, &p);
	grouped = group != NULL ? (List *) to_combined((Node *) *group, &p) : NIL;
	if (!p.ok)
		return false;
	if (p.cte != NULL)
	{
		RangeTblEntry *rte = rt_fetch(p.rti, q->rtable);

		p.setop = copyObject(p.setop);
		p.arms = NIL;
		collect_arms(&p, p.setop->setOperations);
		p.cte->cterefcount--;
		rte->rtekind = RTE_SUBQUERY;
		rte->subquery = p.setop;
		rte->ctename = NULL;
		rte->ctelevelsup = 0;
		rte->self_reference = false;
	}
	group_arms(&p, rt_fetch(p.rti, q->rtable));
	q->targetList = tlist;
	q->havingQual = having;
	q->jointree->quals = NULL;
	if (group != NULL)
		*group = grouped;
	if (p.distinct)
	{
		q->groupClause = copyObject(q->distinctClause);
		q->distinctClause = NIL;
		q->hasAggs = true;
	}
	return true;
}

static bool
walk(Node *n, bool *found)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, walk, found);
	*found |= rewrite_level((Query *) n);
	return query_tree_walker((Query *) n, walk, found, 0);
}

bool
sift_agg_union_partials(Query *q)
{
	bool		found = false;

	if (q->commandType != CMD_SELECT)
		return false;
	walk((Node *) q, &found);
	return found;
}
