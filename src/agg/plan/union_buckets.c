/*
 * agg/plan/union_buckets.c - rewrite a UNION ALL of scalar aggregates over
 * equality constants on one scannable relation into one grouped aggregate
 * restricted to the requested keys, left-joined back to the ordered arm list
 * (agg/plan/union_buckets.h).
 */
/* check-memory: allow-allocs every array here follows the arms and columns of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/datum.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/qual.h"
#include "agg/plan/union_buckets.h"
#include "agg/safety.h"
#include "agg/source_rel.h"

typedef struct BucketArm
{
	Query	   *query;
	List	   *quals;
	Const	   *key_const;
} BucketArm;

typedef enum BucketColKind
{
	BUCKET_COL_CONST,
	BUCKET_COL_AGG
} BucketColKind;

typedef struct BucketSpec
{
	BucketArm  *arms;
	int			narms;
	Var		   *key_var;
	Oid			key_type;
	int32		key_typmod;
	Oid			key_coll;
	Oid			eq_op;
	Oid			array_type;
	List	   *common_quals;
	BucketColKind *col_kind;
	int		   *val_att;
	int			ncols;
	List	   *inner_aggs;
} BucketSpec;

static bool
null_on_empty_agg(const Aggref *a)
{
	static const char *const names[] = {"sum", "avg", "min", "max", "bool_and", "bool_or", "string_agg", "array_agg"};
	char	   *name = get_func_name(a->aggfnoid);

	if (a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL || a->aggdirectargs != NIL || a->aggvariadic ||
		name == NULL || get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE)
		return false;
	for (int i = 0; i < lengthof(names); i++)
		if (strcmp(name, names[i]) == 0)
			return true;
	return false;
}

static bool
count_empty_zero_agg(const Aggref *a)
{
	char	   *name = get_func_name(a->aggfnoid);

	return a->agglevelsup == 0 && a->aggkind == AGGKIND_NORMAL && a->aggdirectargs == NIL && !a->aggvariadic &&
		name != NULL && get_func_namespace(a->aggfnoid) == PG_CATALOG_NAMESPACE && strcmp(name, "count") == 0;
}

static bool
scalar_agg_arm(const Query *a)
{
	const RangeTblRef *ref;

	if (a->commandType != CMD_SELECT || a->setOperations != NULL || !a->hasAggs ||
		a->groupClause != NIL || a->groupingSets != NIL || a->havingQual != NULL ||
		a->hasWindowFuncs || a->hasTargetSRFs || a->hasSubLinks ||
		a->distinctClause != NIL || a->sortClause != NIL ||
		a->limitCount != NULL || a->limitOffset != NULL ||
		a->cteList != NIL || a->rowMarks != NIL || a->hasModifyingCTE || a->hasRowSecurity ||
		list_length(a->rtable) != 1 || a->jointree == NULL || list_length(a->jointree->fromlist) != 1 ||
		!IsA(linitial(a->jointree->fromlist), RangeTblRef))
		return false;
	ref = castNode(RangeTblRef, linitial(a->jointree->fromlist));
	return ref->rtindex == 1 && !sift_agg_has_outer_vars((Node *) a, 0) &&
		!contain_volatile_functions((Node *) a) &&
		!agg_node_may_raise((Node *) a->targetList) && !agg_node_may_raise(a->jointree->quals);
}

static bool
collect_arms(BucketSpec *s, const Query *set, const Node *n, int cap)
{
	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, SetOperationStmt))
	{
		const SetOperationStmt *op = castNode(SetOperationStmt, n);

		return op->op == SETOP_UNION && op->all &&
			collect_arms(s, set, op->larg, cap) && collect_arms(s, set, op->rarg, cap);
	}
	if (!IsA(n, RangeTblRef) || s->narms >= cap)
		return false;
	{
		const RangeTblEntry *rte = rt_fetch(castNode(RangeTblRef, n)->rtindex, set->rtable);

		if (rte->rtekind != RTE_SUBQUERY || rte->security_barrier || !scalar_agg_arm(rte->subquery))
			return false;
		s->arms[s->narms].query = rte->subquery;
		s->arms[s->narms].quals = sift_agg_conjuncts((Expr *) rte->subquery->jointree->quals);
		s->narms++;
	}
	return true;
}

static bool
matching_base_rel(const BucketSpec *s)
{
	const Query *first = s->arms[0].query;
	const RangeTblEntry *rte0 = rt_fetch(1, first->rtable);

	if (rte0->rtekind != RTE_RELATION || rte0->tablesample != NULL || rte0->securityQuals != NIL ||
		rte0->security_barrier || rte0->relkind == RELKIND_FOREIGN_TABLE || !sift_agg_rel_scannable(rte0->relid))
		return false;
	for (int i = 1; i < s->narms; i++)
	{
		const Query *q = s->arms[i].query;
		const RangeTblEntry *rte = rt_fetch(1, q->rtable);

		if (rte->rtekind != RTE_RELATION || rte->relid != rte0->relid || rte->inh != rte0->inh ||
			rte->relkind != rte0->relkind || rte->tablesample != NULL || rte->securityQuals != NIL ||
			rte->security_barrier || !equal(q->rteperminfos, first->rteperminfos))
			return false;
	}
	return true;
}

static bool
parse_arm_key_eq(BucketSpec *s, BucketArm *arm)
{
	const OpExpr *op;
	Node	   *lhs,
			   *rhs;
	Oid			opno;
	Var		   *v;
	Const	   *c;

	if (list_length(arm->quals) != 1 || !IsA(linitial(arm->quals), OpExpr))
		return false;
	op = castNode(OpExpr, linitial(arm->quals));
	if (list_length(op->args) != 2 || !agg_coll_det(op->inputcollid) || !op_strict(op->opno))
		return false;
	lhs = linitial(op->args);
	rhs = lsecond(op->args);
	opno = op->opno;
	if (IsA(lhs, Const) && IsA(rhs, Var))
	{
		Node	   *tmp = lhs;

		lhs = rhs;
		rhs = tmp;
		opno = get_commutator(opno);
		if (!OidIsValid(opno))
			return false;
	}
	if (!IsA(lhs, Var) || !IsA(rhs, Const))
		return false;
	v = castNode(Var, lhs);
	c = castNode(Const, rhs);
	if (v->varlevelsup != 0 || v->varno != 1 || v->varattno <= 0 || !agg_coll_det(v->varcollid) ||
		c->consttype != v->vartype || op->inputcollid != v->varcollid)
		return false;
	if (s->key_var == NULL)
	{
		const TypeCacheEntry *tc = lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR);
		const Oid	arr = get_array_type(v->vartype);

		if (!OidIsValid(tc->eq_opr) || !OidIsValid(tc->lt_opr) || !OidIsValid(arr) || opno != tc->eq_opr)
			return false;
		s->key_var = v;
		s->key_type = v->vartype;
		s->key_typmod = v->vartypmod;
		s->key_coll = v->varcollid;
		s->eq_op = tc->eq_opr;
		s->array_type = arr;
	}
	else if (!equal(v, s->key_var) || opno != s->eq_op)
		return false;
	arm->key_const = c;
	return true;
}

static bool
extract_key_quals(BucketSpec *s)
{
	foreach_ptr(Node, qual, list_copy(s->arms[0].quals))
	{
		bool		shared = true;

		for (int i = 1; i < s->narms && shared; i++)
			shared = list_member(s->arms[i].quals, qual);
		if (!shared)
			continue;
		s->common_quals = lappend(s->common_quals, qual);
		for (int i = 0; i < s->narms; i++)
			s->arms[i].quals = list_delete(s->arms[i].quals, qual);
	}
	for (int i = 0; i < s->narms; i++)
		if (!parse_arm_key_eq(s, &s->arms[i]))
			return false;
	return s->key_var != NULL;
}

typedef struct AggCollectCx
{
	BucketSpec *s;
	bool		ok;
	bool		found_agg;
} AggCollectCx;

static bool
collect_supported_aggs(Node *n, AggCollectCx *cx)
{
	if (n == NULL || !cx->ok)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref))
	{
		Aggref	   *a = (Aggref *) n;

		if (!null_on_empty_agg(a) && !count_empty_zero_agg(a))
		{
			cx->ok = false;
			return false;
		}
		cx->found_agg = true;
		if (!list_member(cx->s->inner_aggs, a))
			cx->s->inner_aggs = lappend(cx->s->inner_aggs, a);
		return false;
	}
	if (IsA(n, Var))
	{
		cx->ok = false;
		return false;
	}
	return expression_tree_walker(n, collect_supported_aggs, cx);
}

static bool
expr_matches_col(const Node *e, const SetOperationStmt *set, int col)
{
	const Oid	want_type = list_nth_oid(set->colTypes, col);
	const int32 want_typmod = list_nth_int(set->colTypmods, col);
	const Oid	want_coll = list_nth_oid(set->colCollations, col);
	const Oid	ecoll = exprCollation(e);

	return exprType(e) == want_type && exprTypmod(e) == want_typmod &&
		(ecoll == want_coll || ecoll == InvalidOid || want_coll == InvalidOid);
}

static bool
classify_columns(BucketSpec *s, const SetOperationStmt *set)
{
	bool		has_agg = false;

	s->ncols = list_length(set->colTypes);
	if (s->ncols <= 0)
		return false;
	for (int i = 0; i < s->narms; i++)
	{
		if (list_length(s->arms[i].query->targetList) != s->ncols)
			return false;
		foreach_node(TargetEntry, te, s->arms[i].query->targetList)
			if (te->resjunk)
				return false;
	}
	s->col_kind = palloc_array(BucketColKind, s->ncols);
	s->val_att = palloc_array(int, s->ncols);
	for (int c = 0; c < s->ncols; c++)
	{
		Expr	   *e0 = list_nth_node(TargetEntry, s->arms[0].query->targetList, c)->expr;
		bool		all_const = true,
					all_equal = true;

		if (!expr_matches_col((Node *) e0, set, c))
			return false;
		for (int i = 0; i < s->narms; i++)
		{
			Expr	   *ei = list_nth_node(TargetEntry, s->arms[i].query->targetList, c)->expr;

			if (!expr_matches_col((Node *) ei, set, c))
				return false;
			all_const &= IsA(ei, Const);
			if (i > 0)
				all_equal &= equal(ei, e0);
		}
		if (all_const)
		{
			s->col_kind[c] = BUCKET_COL_CONST;
			continue;
		}
		if (all_equal)
		{
			AggCollectCx cx = {.s = s, .ok = true};

			collect_supported_aggs((Node *) e0, &cx);
			if (cx.ok && cx.found_agg)
			{
				s->col_kind[c] = BUCKET_COL_AGG;
				has_agg = true;
				continue;
			}
		}
		return false;
	}
	return has_agg;
}

static uint32
const_datum_hash(const void *key, Size keysize)
{
	const Const *c = *(const Const *const *) key;

	return datum_image_hash(c->constvalue, c->constbyval, c->constlen);
}

static int
const_datum_match(const void *key1, const void *key2, Size keysize)
{
	const Const *a = *(const Const *const *) key1;
	const Const *b = *(const Const *const *) key2;

	return !datum_image_eq(a->constvalue, b->constvalue, a->constbyval, a->constlen);
}

static Node *
build_key_filter(const BucketSpec *s)
{
	HASHCTL		ctl = {
		.keysize = sizeof(const Const *),
		.entrysize = sizeof(const Const *),
		.hash = const_datum_hash,
		.match = const_datum_match,
		.hcxt = CurrentMemoryContext
	};
	HTAB	   *seen = hash_create("sift bucket keys", s->narms, &ctl,
								   HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
	const Const **uniq = palloc_array(const Const *, s->narms);
	int			nuniq = 0;
	Node	   *qual;

	for (int i = 0; i < s->narms; i++)
	{
		const Const *c = s->arms[i].key_const;
		bool		found;

		if (c->constisnull)
			continue;
		hash_search(seen, &c, HASH_ENTER, &found);
		if (!found)
			uniq[nuniq++] = c;
	}
	hash_destroy(seen);
	if (nuniq == 0)
		return (Node *) makeBoolConst(false, false);
	if (nuniq == 1)
	{
		OpExpr	   *op = (OpExpr *) make_opclause(s->eq_op, BOOLOID, false,
												  (Expr *) copyObject(s->key_var),
												  (Expr *) copyObject(uniq[0]),
												  InvalidOid, s->key_coll);

		op->opfuncid = get_opcode(s->eq_op);
		return (Node *) op;
	}
	{
		Datum	   *elems = palloc_array(Datum, nuniq);
		int16		typlen;
		bool		typbyval;
		char		typalign;
		ArrayType  *arr;
		Const	   *arr_const;
		ScalarArrayOpExpr *saop = makeNode(ScalarArrayOpExpr);

		get_typlenbyvalalign(s->key_type, &typlen, &typbyval, &typalign);
		for (int i = 0; i < nuniq; i++)
			elems[i] = uniq[i]->constvalue;
		arr = construct_array(elems, nuniq, s->key_type, typlen, typbyval, typalign);
		arr_const = makeConst(s->array_type, -1, s->key_coll, -1, PointerGetDatum(arr), false, false);
		saop->opno = s->eq_op;
		saop->opfuncid = get_opcode(s->eq_op);
		saop->hashfuncid = InvalidOid;
		saop->negfuncid = InvalidOid;
		saop->useOr = true;
		saop->inputcollid = s->key_coll;
		saop->args = list_make2(copyObject(s->key_var), arr_const);
		saop->location = -1;
		qual = (Node *) saop;
	}
	return qual;
}

typedef struct RewriteAggCx
{
	const BucketSpec *s;
	Index		sub_rti;
	Bitmapset  *nulled;
} RewriteAggCx;

static Node *
wrap_count_zero(Var *v)
{
	CoalesceExpr *ce = makeNode(CoalesceExpr);
	Const	   *zero = makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);

	ce->coalescetype = INT8OID;
	ce->coalescecollid = InvalidOid;
	ce->args = list_make2(v, zero);
	ce->location = -1;
	return (Node *) ce;
}

static Node *
rewrite_outer_agg_expr(Node *n, RewriteAggCx *cx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;
		int			idx = 0;
		Var		   *v;

		foreach_node(Aggref, cand, cx->s->inner_aggs)
		{
			if (equal(cand, a))
				break;
			idx++;
		}
		v = makeVar(cx->sub_rti, (AttrNumber) (2 + idx), a->aggtype, -1, a->aggcollid, 0);
		v->varnullingrels = bms_copy(cx->nulled);
		return count_empty_zero_agg(a) ? wrap_count_zero(v) : (Node *) v;
	}
	return expression_tree_mutator(n, rewrite_outer_agg_expr, cx);
}

static bool
rewrite_union_buckets(Query *q, int *narms_out)
{
	BucketSpec	s = {0};
	const SetOperationStmt *set;
	const int	nrtes = list_length(q->rtable);
	Query	   *inner;
	List	   *inner_quals,
			   *inner_tlist = NIL,
			   *val_names = NIL,
			   *sub_names = NIL,
			   *outputs = NIL;
	TargetEntry *key_tle;
	SortGroupClause *sgc;
	RangeTblEntry *rte_val,
			   *rte_sub,
			   *rte_join;
	JoinExpr   *join;
	OpExpr	   *on_eq;
	RewriteAggCx agg_cx;
	int			val_col = 1;

	if (q->commandType != CMD_SELECT || q->setOperations == NULL ||
		q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->havingQual != NULL ||
		q->hasWindowFuncs || q->hasTargetSRFs || q->distinctClause != NIL ||
		q->rowMarks != NIL || q->hasModifyingCTE || q->hasRowSecurity ||
		q->jointree == NULL || q->jointree->fromlist != NIL || q->jointree->quals != NULL ||
		q->rteperminfos != NIL || nrtes < 2)
		return false;

	s.arms = palloc_array(BucketArm, nrtes);
	if (!collect_arms(&s, q, q->setOperations, nrtes) || s.narms != nrtes || s.narms < 2)
		return false;
	if (!matching_base_rel(&s) || !extract_key_quals(&s))
		return false;
	set = castNode(SetOperationStmt, q->setOperations);
	if (!classify_columns(&s, set))
		return false;

	/* Inner grouped query: restrict to requested keys + common quals, group by key. */
	inner_quals = lcons(build_key_filter(&s), copyObject(s.common_quals));
	key_tle = sift_agg_tlist_add(&inner_tlist, (Expr *) copyObject(s.key_var), "_key", false);
	sub_names = lappend(sub_names, makeString("_key"));
	{
		int			idx = 1;

		foreach_node(Aggref, agg, s.inner_aggs)
		{
			char	   *name = psprintf("_a%d", idx++);

			sift_agg_tlist_add(&inner_tlist, (Expr *) copyObject(agg), name, false);
			sub_names = lappend(sub_names, makeString(name));
		}
	}
	inner = sift_agg_single_rel_query(copyObject(rt_fetch(1, s.arms[0].query->rtable)),
									  copyObject(s.arms[0].query->rteperminfos),
									  (Node *) make_ands_explicit(inner_quals),
									  inner_tlist);
	inner->hasAggs = true;
	sgc = sift_agg_sort_clause(inner, key_tle);
	if (sgc == NULL)
		return false;
	inner->groupClause = list_make1(sgc);

	/* VALUES RTE holding each arm's key and per-arm constant columns in arm order. */
	rte_val = makeNode(RangeTblEntry);
	rte_val->rtekind = RTE_VALUES;
	rte_val->inFromCl = true;
	val_names = lappend(val_names, makeString("_key"));
	rte_val->coltypes = list_make1_oid(s.key_type);
	rte_val->coltypmods = list_make1_int(s.key_typmod);
	rte_val->colcollations = list_make1_oid(s.key_coll);
	for (int c = 0; c < s.ncols; c++)
	{
		if (s.col_kind[c] != BUCKET_COL_CONST)
			continue;
		s.val_att[c] = ++val_col;
		val_names = lappend(val_names, makeString(psprintf("_c%d", c + 1)));
		rte_val->coltypes = lappend_oid(rte_val->coltypes, list_nth_oid(set->colTypes, c));
		rte_val->coltypmods = lappend_int(rte_val->coltypmods, list_nth_int(set->colTypmods, c));
		rte_val->colcollations = lappend_oid(rte_val->colcollations, list_nth_oid(set->colCollations, c));
	}
	rte_val->eref = makeAlias("_sift_ub", val_names);
	for (int i = 0; i < s.narms; i++)
	{
		List	   *row = list_make1(copyObject(s.arms[i].key_const));

		for (int c = 0; c < s.ncols; c++)
			if (s.col_kind[c] == BUCKET_COL_CONST)
				row = lappend(row, copyObject(list_nth_node(TargetEntry, s.arms[i].query->targetList, c)->expr));
		rte_val->values_lists = lappend(rte_val->values_lists, row);
	}

	rte_sub = makeNode(RangeTblEntry);
	rte_sub->rtekind = RTE_SUBQUERY;
	rte_sub->subquery = inner;
	rte_sub->eref = makeAlias("_sift_ua", sub_names);
	rte_sub->inFromCl = true;

	rte_join = makeNode(RangeTblEntry);
	rte_join->rtekind = RTE_JOIN;
	rte_join->jointype = JOIN_LEFT;
	rte_join->eref = makeAlias("unnamed_join", NIL);
	rte_join->inFromCl = true;

	on_eq = (OpExpr *) make_opclause(s.eq_op, BOOLOID, false,
									 (Expr *) makeVar(1, 1, s.key_type, s.key_typmod, s.key_coll, 0),
									 (Expr *) makeVar(2, 1, s.key_type, s.key_typmod, s.key_coll, 0),
									 InvalidOid, s.key_coll);
	on_eq->opfuncid = get_opcode(s.eq_op);

	join = makeNode(JoinExpr);
	join->jointype = JOIN_LEFT;
	join->larg = (Node *) sift_agg_rtr(1);
	join->rarg = (Node *) sift_agg_rtr(2);
	join->quals = (Node *) on_eq;
	join->rtindex = 3;

	agg_cx = (RewriteAggCx) {.s = &s, .sub_rti = 2, .nulled = bms_make_singleton(3)};
	foreach_node(TargetEntry, orig_tle, q->targetList)
	{
		TargetEntry *te = copyObject(orig_tle);
		const int	col = te->resno - 1;

		if (te->resjunk || col < 0 || col >= s.ncols)
			return false;
		if (s.col_kind[col] == BUCKET_COL_CONST)
			te->expr = (Expr *) makeVar(1, (AttrNumber) s.val_att[col],
										list_nth_oid(set->colTypes, col),
										list_nth_int(set->colTypmods, col),
										list_nth_oid(set->colCollations, col), 0);
		else
			te->expr = (Expr *) rewrite_outer_agg_expr(
				copyObject((Node *) list_nth_node(TargetEntry, s.arms[0].query->targetList, col)->expr),
				&agg_cx);
		outputs = lappend(outputs, te);
	}

	q->setOperations = NULL;
	q->rtable = list_make3(rte_val, rte_sub, rte_join);
	q->jointree = makeFromExpr(list_make1(join), NULL);
	q->targetList = outputs;
	*narms_out = s.narms;
	return true;
}

typedef struct BucketWalk
{
	bool		changed;
	int			max_arms;
} BucketWalk;

static bool
walk_union_buckets(Node *n, BucketWalk *w)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);
		int			narms = 0;

		if (q->commandType == CMD_SELECT && q->rowMarks == NIL && !q->hasRowSecurity &&
			rewrite_union_buckets(q, &narms))
		{
			w->changed = true;
			w->max_arms = Max(w->max_arms, narms);
			return false;
		}
		foreach_node(CommonTableExpr, cte, q->cteList)
			walk_union_buckets(cte->ctequery, w);
		foreach_node(RangeTblEntry, rte, q->rtable)
			if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier)
				walk_union_buckets((Node *) rte->subquery, w);
		return false;
	}
	return expression_tree_walker(n, walk_union_buckets, w);
}

bool
sift_agg_union_buckets_rewrite(Query *q, int *max_arms)
{
	BucketWalk	w = {0};

	if (max_arms != NULL)
		*max_arms = 0;
	if (q == NULL || q->commandType != CMD_SELECT || q->rowMarks != NIL || q->hasRowSecurity)
		return false;
	walk_union_buckets((Node *) q, &w);
	if (max_arms != NULL)
		*max_arms = w.max_arms;
	return w.changed;
}
