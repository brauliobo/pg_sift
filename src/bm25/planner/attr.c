/*
 * bm25/planner/attr.c - which residual quals of a ranked scan the ranker can test on the INCLUDE columns of the index (bm25/attr.c): a comparison of a
 * column of an integer-like type with a constant, an IN list of constants, IS [NOT] NULL and a boolean column. The quals stay among the scan's own
 * quals: a doc that the segment holds no value of (a write buffer, a tuple gone) passes the test and is checked on the heap as always.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "nodes/makefuncs.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parsetree.h"
#include "catalog/pg_class_d.h"
#include "utils/array.h"
#include "utils/lsyscache.h"

#include "bm25/planner/int.h"
#include "bm25/segment/segment.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/limits.h"

#define MAX_IN_LIST		SIFT_SEMI_MAX_SET

static bool
int_type(Oid t)
{
	return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}

static bool
date_type(Oid t)
{
	return t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}

/* The position of the INCLUDE column that expr is, -1 when it is none */
int
scan_include_col(IndexOptInfo *ii, Node *expr, Oid *type)
{
	Var		   *var;

	while (expr && IsA(expr, RelabelType))
		expr = (Node *) ((RelabelType *) expr)->arg;
	if (expr == NULL || !IsA(expr, Var))
		return -1;
	var = (Var *) expr;
	if (var->varlevelsup != 0 || var->varno != ii->rel->relid || !int_type(var->vartype))
		return -1;
	for (int j = ii->nkeycolumns; j < ii->ncolumns && j - ii->nkeycolumns < SIFT_ATTR_MAXCOLS; j++)
		if (ii->indexkeys[j] == var->varattno)
		{
			*type = var->vartype;
			return j - ii->nkeycolumns;
		}
	return -1;
}

/* The comparison of strategy (of the btree family of the column's type), or <>, as the op of a test, -1 for another */
static int
cmp_op(Oid opno, Oid coltype)
{
	Oid			opclass = GetDefaultOpClass(coltype, BTREE_AM_OID);
	int			strat;

	if (!OidIsValid(opclass))
		return -1;
	strat = get_op_opfamily_strategy(opno, get_opclass_family(opclass));
	if (strat == 0)				/* <> is the negator of the btree equality */
	{
		Oid			neg = get_negator(opno);

		if (OidIsValid(neg) && get_op_opfamily_strategy(neg, get_opclass_family(opclass)) == BTEqualStrategyNumber)
			return SIFT_AT_NE;
	}
	switch (strat)
	{
		case BTLessStrategyNumber:
			return SIFT_AT_LT;
		case BTLessEqualStrategyNumber:
			return SIFT_AT_LE;
		case BTEqualStrategyNumber:
			return SIFT_AT_EQ;
		case BTGreaterEqualStrategyNumber:
			return SIFT_AT_GE;
		case BTGreaterStrategyNumber:
			return SIFT_AT_GT;
		default:
			return -1;
	}
}

static int
commute(int op)
{
	switch (op)
	{
		case SIFT_AT_LT:
			return SIFT_AT_GT;
		case SIFT_AT_LE:
			return SIFT_AT_GE;
		case SIFT_AT_GT:
			return SIFT_AT_LT;
		case SIFT_AT_GE:
			return SIFT_AT_LE;
		default:
			return op;
	}
}

static Const *
int8_const(int64 v)
{
	return makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(v), false, FLOAT8PASSBYVAL);
}

static Const *
int8_blob(const int64 *set, int nset)
{
	bytea	   *b;

	if (nset == 0)
		return makeConst(BYTEAOID, -1, InvalidOid, -1, (Datum) 0, true, false);
	b = palloc(VARHDRSZ + (Size) nset * sizeof(int64));
	SET_VARSIZE(b, VARHDRSZ + (Size) nset * sizeof(int64));
	memcpy(VARDATA(b), set, (Size) nset * sizeof(int64));
	return makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(b), false, false);
}

static List *
add_test(List *tests, int col, int op, int64 v, const int64 *set, int nset, int param_idx)
{
	tests = lappend(tests, int8_const(col));
	tests = lappend(tests, int8_const(op));
	tests = lappend(tests, int8_const(v));
	tests = lappend(tests, int8_blob(set, nset));
	tests = lappend(tests, int8_const(param_idx));
	return tests;
}

static Param *
attr_param_node(Node *n, Oid coltype, bool array)
{
	Param	   *p;
	Oid			t;

	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	if (n == NULL || !IsA(n, Param))
		return NULL;
	p = (Param *) n;
	if (p->paramkind != PARAM_EXTERN && p->paramkind != PARAM_EXEC)
		return NULL;
	t = array ? get_element_type(p->paramtype) : p->paramtype;
	if (!int_type(t) || (date_type(coltype) && t != coltype) || (coltype == BOOLOID) != (t == BOOLOID))
		return NULL;
	return p;
}

/* The test of one qual, appended to tests; false when the qual is not one the ranker can test */
static bool
qual_test(IndexOptInfo *ii, Node *clause, List **tests, List **params)
{
	Oid			type;
	int			col;

	if (IsA(clause, Var) && (col = scan_include_col(ii, clause, &type)) >= 0 && type == BOOLOID)
	{
		*tests = add_test(*tests, col, SIFT_AT_EQ, 1, NULL, 0, -1);
		return true;
	}
	if (IsA(clause, BoolExpr) && ((BoolExpr *) clause)->boolop == NOT_EXPR)
	{
		Node	   *arg = linitial(((BoolExpr *) clause)->args);

		if (IsA(arg, Var) && (col = scan_include_col(ii, arg, &type)) >= 0 && type == BOOLOID)
		{
			*tests = add_test(*tests, col, SIFT_AT_EQ, 0, NULL, 0, -1);
			return true;
		}
		return false;
	}
	if (IsA(clause, NullTest))
	{
		NullTest   *nt = (NullTest *) clause;

		if (nt->argisrow || (col = scan_include_col(ii, (Node *) nt->arg, &type)) < 0)
			return false;
		*tests = add_test(*tests, col, nt->nulltesttype == IS_NULL ? SIFT_AT_ISNULL : SIFT_AT_NOTNULL, 0, NULL, 0, -1);
		return true;
	}
	if (IsA(clause, OpExpr) && list_length(((OpExpr *) clause)->args) == 2)
	{
		OpExpr	   *op = (OpExpr *) clause;
		Node	   *l = linitial(op->args),
				   *r = lsecond(op->args),
				   *val;
		int			code;

		if ((col = scan_include_col(ii, l, &type)) >= 0)
			val = r, code = cmp_op(op->opno, type);
		else if ((col = scan_include_col(ii, r, &type)) >= 0)
			val = l, code = commute(cmp_op(op->opno, type));
		else
			return false;
		if (code < 0)
			return false;
		if (IsA(val, Const))
		{
			Const	   *c = (Const *) val;

			if (c->constisnull || !int_type(c->consttype) || (date_type(type) && c->consttype != type) || (type == BOOLOID) != (c->consttype == BOOLOID))
				return false;
			*tests = add_test(*tests, col, code, sift_attr_datum(c->consttype, c->constvalue), NULL, 0, -1);
			return true;
		}
		else
		{
			Param	   *p = attr_param_node(val, type, false);

			if (p == NULL)
				return false;
			*tests = add_test(*tests, col, code, 0, NULL, 0, list_length(*params));
			*params = lappend(*params, copyObject(p));
			return true;
		}
	}
	if (IsA(clause, ScalarArrayOpExpr))
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) clause;
		Node	   *rhs;
		int			op;

		if (list_length(sa->args) != 2 || (col = scan_include_col(ii, linitial(sa->args), &type)) < 0)
			return false;
		if (sa->useOr && cmp_op(sa->opno, type) == SIFT_AT_EQ)
			op = SIFT_AT_IN;
		else if (!sa->useOr && cmp_op(sa->opno, type) == SIFT_AT_NE)
			op = SIFT_AT_NOT_IN;
		else
			return false;
		rhs = lsecond(sa->args);
		if (IsA(rhs, Const))
		{
			Const	   *c = (Const *) rhs;
			ArrayType  *arr;
			int16		len;
			bool		byval;
			char		align;
			Datum	   *elems;
			bool	   *nulls;
			int			n,
						m = 0;
			int64	   *set;
			bool		any_null = false;

			if (c->constisnull || !int_type(get_element_type(c->consttype)) || (date_type(type) && get_element_type(c->consttype) != type) ||
				(type == BOOLOID) != (get_element_type(c->consttype) == BOOLOID))
				return false;
			arr = DatumGetArrayTypeP(c->constvalue);
			get_typlenbyvalalign(ARR_ELEMTYPE(arr), &len, &byval, &align);
			deconstruct_array(arr, ARR_ELEMTYPE(arr), len, byval, align, &elems, &nulls, &n);
			if (n == 0 || n > MAX_IN_LIST)
			{
				pfree(elems);
				pfree(nulls);
				return false;
			}
			set = palloc((Size) n * sizeof(int64));
			for (int i = 0; i < n; i++)
			{
				if (nulls[i])
					any_null = true;
				else
					set[m++] = sift_attr_datum(ARR_ELEMTYPE(arr), elems[i]);
			}
			pfree(elems);
			pfree(nulls);
			if (op == SIFT_AT_NOT_IN && any_null)
			{
				pfree(set);
				*tests = add_test(*tests, col, SIFT_AT_NOT_IN, 0, NULL, 0, -1);
				return true;
			}
			if (m == 0)
			{
				pfree(set);
				return false;
			}
			qsort(set, m, sizeof(int64), sift_cmp_i64);
			{
				int			u = 0;

				for (int i = 0; i < m; i++)
					if (u == 0 || set[u - 1] != set[i])
						set[u++] = set[i];
				m = u;
			}
			*tests = add_test(*tests, col, op, 0, set, m, -1);
			pfree(set);
			return true;
		}
		else
		{
			Param	   *p = attr_param_node(rhs, type, true);

			if (p == NULL)
				return false;
			*tests = add_test(*tests, col, op, 0, NULL, 0, list_length(*params));
			*params = lappend(*params, copyObject(p));
			return true;
		}
	}
	return false;
}

List *
scan_attr_tests(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ii, List *residual, List **params, double *sel, bool *all)
{
	List	   *tests = NIL,
			   *tested = NIL;

	*params = NIL;
	if (ii->ncolumns <= ii->nkeycolumns)
		return NIL;
	foreach_node(RestrictInfo, rinfo, residual)
	{
		List	   *before = tests;
		int			pbefore = list_length(*params);

		if (contain_volatile_functions((Node *) rinfo->clause) || !qual_test(ii, (Node *) rinfo->clause, &tests, params))
		{
			tests = before;
			*params = list_truncate(*params, pbefore);
		}
		else
			tested = lappend(tested, rinfo);
	}
	if (tested != NIL)
		*sel = clauselist_selectivity(root, tested, rel->relid, JOIN_INNER, NULL);
	*all = tested != NIL && list_length(tested) == list_length(residual);
	return tests;
}

/*
 * A table that an inner join keys to an INCLUDE column of the scan and that has quals of its own: every row the join keeps of the scan has a
 * key in the set the table's rows with those quals hold, so the scan may test the column against that set (SIFT_PRIV_SEMI; the join itself still
 * runs). Small tables only: the set is read when the scan starts.
 */

static bool
semi_expr_ok(Node *node, void *ctx)
{
	if (node == NULL)
		return false;
	if (IsA(node, Param) || IsA(node, SubPlan) || IsA(node, SubLink) || IsA(node, CurrentOfExpr))
		return true;
	return expression_tree_walker(node, semi_expr_ok, ctx);
}

static bool
semi_scan_worthwhile(RelOptInfo *dim)
{
	return dim->tuples > 0 && dim->tuples <= sift_limit(semi_set, SIFT_SEMI_MAX_SET) && dim->pages <= (2 * 1024 * 1024) / BLCKSZ;
}

static bool
add_semi(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ii, Node *docs_side, Node *key_side, Oid opno, List **semi, Relids *rels, double *sel)
{
	Oid			type;
	int			col = scan_include_col(ii, docs_side, &type);
	Var		   *kv;
	RelOptInfo *dim;
	RangeTblEntry *rte;
	List	   *quals = NIL;

	if (col < 0 || key_side == NULL || !IsA(key_side, Var) || cmp_op(opno, type) != SIFT_AT_EQ)
		return false;
	kv = (Var *) key_side;
	if (kv->varlevelsup != 0 || kv->varno == rel->relid || !int_type(kv->vartype) || (date_type(type) && kv->vartype != type) ||
		(type == BOOLOID) != (kv->vartype == BOOLOID) || bms_is_member(kv->varno, *rels))
		return false;
	dim = root->simple_rel_array[kv->varno];
	rte = planner_rt_fetch(kv->varno, root);
	if (dim == NULL || dim->reloptkind != RELOPT_BASEREL || rte->rtekind != RTE_RELATION || rte->inh || rte->relkind != RELKIND_RELATION ||
		dim->baserestrictinfo == NIL || !semi_scan_worthwhile(dim))
		return false;
	foreach_node(RestrictInfo, ri, dim->baserestrictinfo)
	{
		if (contain_volatile_functions((Node *) ri->clause) || semi_expr_ok((Node *) ri->clause, NULL) || !sift_rinfo_pushable(ri))
			return false;
		quals = lappend(quals, copyObject(ri->clause));
	}
	*semi = lappend(*semi, makeConst(OIDOID, -1, InvalidOid, sizeof(Oid), ObjectIdGetDatum(rte->relid), false, true));
	*semi = lappend(*semi, int8_const(col));
	*semi = lappend(*semi, int8_const(kv->varattno));
	*semi = lappend(*semi, quals);
	*rels = bms_add_member(*rels, kv->varno);
	*sel *= Min(1.0, dim->rows / dim->tuples);
	return true;
}

static bool
semi_var_pair(Node *a, Node *b, Index relid, Index dim_relid, Node **mine, Node **other, bool *swapped)
{
	a = strip_implicit_coercions(a);
	b = strip_implicit_coercions(b);
	if (!IsA(a, Var) || !IsA(b, Var))
		return false;
	if (((Var *) a)->varnullingrels != NULL || ((Var *) b)->varnullingrels != NULL)
		return false;
	if (((Var *) a)->varno == relid && (dim_relid == 0 || ((Var *) b)->varno == dim_relid) && ((Var *) b)->varno != relid)
	{
		*mine = a;
		*other = b;
		if (swapped != NULL)
			*swapped = false;
		return true;
	}
	if (((Var *) b)->varno == relid && (dim_relid == 0 || ((Var *) a)->varno == dim_relid) && ((Var *) a)->varno != relid)
	{
		*mine = b;
		*other = a;
		if (swapped != NULL)
			*swapped = true;
		return true;
	}
	return false;
}

static bool
semi_pair_safe(PlannerInfo *root, Index relid, Index dim_relid)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		switch (sj->jointype)
		{
			case JOIN_SEMI:
				if (bms_membership(sj->min_righthand) == BMS_SINGLETON &&
					bms_singleton_member(sj->min_righthand) == dim_relid &&
					bms_is_member(relid, sj->min_lefthand))
					break;
				sift_fallthrough;
			case JOIN_LEFT:
			case JOIN_ANTI:
				if (bms_is_member(relid, sj->min_righthand) || bms_is_member(relid, sj->syn_righthand) ||
					bms_is_member(dim_relid, sj->min_righthand) || bms_is_member(dim_relid, sj->syn_righthand))
					return false;
				break;
			case JOIN_FULL:
				if (bms_is_member(relid, sj->min_lefthand) || bms_is_member(relid, sj->syn_lefthand) ||
					bms_is_member(relid, sj->min_righthand) || bms_is_member(relid, sj->syn_righthand) ||
					bms_is_member(dim_relid, sj->min_lefthand) || bms_is_member(dim_relid, sj->syn_lefthand) ||
					bms_is_member(dim_relid, sj->min_righthand) || bms_is_member(dim_relid, sj->syn_righthand))
					return false;
				break;
			default:
				return false;
		}
	}
	return true;
}

List *
scan_semi_tests(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ii, Relids *rels, double *sel)
{
	List	   *semi = NIL;
	int			i = -1;

	*rels = NULL;
	*sel = 1.0;
	if (bms_membership(root->all_baserels) == BMS_SINGLETON)
		return NIL;
	while ((i = bms_next_member(rel->eclass_indexes, i)) >= 0)
	{
		EquivalenceClass *ec = list_nth_node(EquivalenceClass, root->eq_classes, i);
		EquivalenceMember *em1,
				   *em2;
		Node	   *mine,
				   *other;
		Oid			opno;

		if (ec->ec_has_const || ec->ec_broken || list_length(ec->ec_members) != 2)
			continue;
		em1 = linitial_node(EquivalenceMember, ec->ec_members);
		em2 = lsecond_node(EquivalenceMember, ec->ec_members);
		if (em1->em_is_child || em2->em_is_child)
			continue;
		if (!semi_var_pair((Node *) em1->em_expr, (Node *) em2->em_expr, rel->relid, 0, &mine, &other, NULL))
			continue;
		if (!semi_pair_safe(root, rel->relid, ((Var *) other)->varno))
			continue;
		opno = get_opfamily_member(linitial_oid(ec->ec_opfamilies), ((Var *) mine)->vartype, ((Var *) other)->vartype, BTEqualStrategyNumber);
		if (OidIsValid(opno))
			add_semi(root, rel, ii, mine, other, opno, &semi, rels, sel);
	}
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		Index		dim_relid;

		if (sj->jointype != JOIN_SEMI || bms_membership(sj->min_righthand) != BMS_SINGLETON ||
			!bms_is_member(rel->relid, sj->min_lefthand))
			continue;
		dim_relid = bms_singleton_member(sj->min_righthand);
		if (!semi_pair_safe(root, rel->relid, dim_relid))
			continue;
		foreach_node(RestrictInfo, ri, rel->joininfo)
		{
			OpExpr	   *op;
			Node	   *mine,
					   *other;
			bool		swapped;
			Oid			opno,
						eq_opno;

			if (ri->mergeopfamilies == NIL || !IsA(ri->clause, OpExpr))
				continue;
			op = (OpExpr *) ri->clause;
			if (list_length(op->args) != 2)
				continue;
			if (!semi_var_pair((Node *) linitial(op->args), (Node *) lsecond(op->args), rel->relid, dim_relid, &mine, &other, &swapped))
				continue;
			opno = swapped ? get_commutator(op->opno) : op->opno;
			eq_opno = get_opfamily_member(linitial_oid(ri->mergeopfamilies), ((Var *) mine)->vartype, ((Var *) other)->vartype, BTEqualStrategyNumber);
			if (OidIsValid(opno) && opno == eq_opno)
				add_semi(root, rel, ii, mine, other, opno, &semi, rels, sel);
		}
	}
	return semi;
}
