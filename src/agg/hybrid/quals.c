/*
 * agg/hybrid/quals.c - the structured quals of Sift Hybrid Scan (agg/hybrid/quals.h).
 */
#include "postgres.h"
#include "core/bounds.h"

#include <math.h>

#include "access/stratnum.h"
#include "access/htup_details.h"
#include "access/nbtree.h"
#include "catalog/pg_operator_d.h"
#include "commands/defrem.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/hybrid/quals.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "core/compat.h"
#include "core/float4.h"
#include "core/store/ops.h"
#include "core/store/table_qual.h"
#include "core/int_key.h"

bool
sift_hybrid_type_usable(Oid typid)
{
	switch (typid)
	{
		case BOOLOID:
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case FLOAT4OID:
		case FLOAT8OID:
		case UUIDOID:
		case TEXTOID:
		case VARCHAROID:
			return true;
		default:
			return false;
	}
}

static bool
sift_hybrid_filter_type(Oid typid)
{
	return typid == NUMERICOID || sift_hybrid_type_usable(typid);
}

static bool
is_text(Oid typid)
{
	return typid == TEXTOID || typid == VARCHAROID;
}

static Node *
strip(Node *e)
{
	while (e && IsA(e, RelabelType))
		e = (Node *) ((RelabelType *) e)->arg;
	return e;
}

/* The 0-based column of the index that expression e is a plain reference of, -1 for none */
static int
store_column(IndexOptInfo *ix, Node *e)
{
	e = strip(e);
	if (e == NULL || !IsA(e, Var) || ((Var *) e)->varlevelsup != 0)
		return -1;
	for (int i = 0; i < ix->nkeycolumns; i++)
		if (ix->indexkeys[i] == ((Var *) e)->varattno)
			return i;
	return -1;
}

/* A value the scan evaluates when it starts: no column of the row, nothing that changes within a statement but a parameter, no sub-select (its SubPlan needs a parent the store's keys have not) */
bool
sift_hybrid_runtime_value(Node *e)
{
	return e != NULL && !contain_var_clause(e) && !contain_volatile_functions(e) && !contain_subplans(e) && !(IsA(e, Const) && ((Const *) e)->constisnull);
}

static bool
runtime_value(Node *e)
{
	return sift_hybrid_runtime_value(e);
}

static const SiftColDef *
leaf_def(Relation indexrel, int col)
{
	return &sift_col_rel(indexrel)->schema->cols[sift_col_rel(indexrel)->first[col + 1]];
}

bool
sift_hybrid_numeric_stored(Relation index, const SiftColDef *def)
{
	return def->type == SIFT_COLT_NUMERIC && !sift_col_def_is_wide(def) && sift_store_ops_require(RelationGetRelid(index), false)->hybrid->numeric_keys;
}

static bool
float_key_value(Oid type, Datum value)
{
	return !isnan(type == FLOAT4OID ? sift_f4_datum_wide(value) : DatumGetFloat8(value));
}

bool
sift_hybrid_key_exact(Relation index, const ScanKeyData *key)
{
	Oid			type = TupleDescAttr(RelationGetDescr(index), key->sk_attno - 1)->atttypid;

	if (key->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL | SK_SEARCHARRAY))
		return true;
	if (type == NUMERICOID)
		return sift_col_numeric_key_fits(leaf_def(index, key->sk_attno - 1)->scale, key->sk_argument);
	if (type == FLOAT4OID || type == FLOAT8OID)
		return float_key_value(OidIsValid(key->sk_subtype) ? key->sk_subtype : type, key->sk_argument);
	return true;
}

/* A comparison or = ANY on a column whose store decides it exactly for every value of the other side */
static bool
std_exact(Relation index, const SiftColDef *def, Oid typid, Oid collid, int strat, Node *rhs, bool any)
{
	if (!sift_hybrid_filter_type(typid) || !runtime_value(rhs))
		return false;
	if (typid == NUMERICOID)
		return !any && exprType(rhs) == NUMERICOID && sift_hybrid_numeric_stored(index, def) &&
			(IsA(rhs, Param) || (IsA(rhs, Const) && sift_col_numeric_key_fits(def->scale, ((Const *) rhs)->constvalue)));
	if (typid == FLOAT4OID || typid == FLOAT8OID)
		return !any && (IsA(rhs, Param) || (IsA(rhs, Const) && float_key_value(((Const *) rhs)->consttype, ((Const *) rhs)->constvalue)));
	if (is_text(typid))
		return OidIsValid(collid) && get_collation_isdeterministic(collid) && (strat == BTEqualStrategyNumber || sift_collate_is_c(collid));
	return true;
}

static int
opfamily_strategy(Oid opno, Oid opfamily)
{
	return get_op_opfamily_strategy(opno, opfamily);
}

static Oid
int_family(void)
{
	static Oid	fam;

	if (!OidIsValid(fam))
		fam = get_opclass_family(GetDefaultOpClass(INT4OID, BTREE_AM_OID));
	return fam;
}

static SiftColOp
btree_op(int strat)
{
	static const SiftColOp ops[] = {0, SIFT_COLOP_LT, SIFT_COLOP_LE, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT};

	return ops[strat];
}

/* lower(col), col ILIKE and the like: the column of the text a case folded pattern is matched to */
static int
folded_column(IndexOptInfo *ix, Node *l)
{
	if (l && IsA(l, FuncExpr) && ((FuncExpr *) l)->funcid == F_LOWER_TEXT)
		return store_column(ix, linitial(((FuncExpr *) l)->args));
	return -1;
}

/* The collation that folds the case of the operator's left side: the one of lower() for lower(col), else the operator's own (ILIKE) */
static Oid
fold_collation(OpExpr *op)
{
	Node	   *l = linitial(op->args);

	return IsA(l, FuncExpr) && ((FuncExpr *) l)->funcid == F_LOWER_TEXT ? ((FuncExpr *) l)->inputcollid : op->inputcollid;
}

static OpExpr *
commuted(OpExpr *op)
{
	OpExpr	   *q = copyObject(op);
	Node	   *l = linitial(q->args);

	if (strip(l) != NULL && IsA(strip(l), Var))
		return q;
	if (IsA(strip(lsecond(q->args)), Var) && OidIsValid(get_commutator(q->opno)))
	{
		q->opno = get_commutator(q->opno);
		q->opfuncid = get_opcode(q->opno);
		q->args = list_make2(lsecond(q->args), linitial(q->args));
	}
	return q;
}

/* col <> rhs where col = rhs is a comparison of the store, for a constant its leaf holds as the column does (the same type, an integer of another width, a varchar for a text) */
static bool
ne_exact(IndexOptInfo *ix, Relation index, int col, OpExpr *op, const SiftColDef *def, Node *r)
{
	Oid			negator = get_negator(op->opno);
	Oid			ltype = exprType(strip(linitial(op->args))),
				rtype = exprType(r);

	return OidIsValid(negator) && opfamily_strategy(negator, ix->opfamily[col]) == BTEqualStrategyNumber && sift_hybrid_type_usable(ltype) && sift_hybrid_type_usable(rtype) &&
		(ltype == rtype || (sift_oid_is_int(ltype) && sift_oid_is_int(rtype)) || (is_text(ltype) && is_text(rtype))) && std_exact(index, def, ltype, op->inputcollid, BTEqualStrategyNumber, r, false);
}

static bool
op_pushable(IndexOptInfo *ix, Relation indexrel, OpExpr *op0, SiftHybQual *qual, Expr **norm)
{
	OpExpr	   *op = commuted(op0);
	Node	   *l = linitial(op->args),
			   *r = lsecond(op->args);
	int			col,
				strat;
	Oid			typid;

	if (list_length(op->args) != 2)
		return false;
	if ((col = folded_column(ix, l)) >= 0 && is_text(exprType(strip(linitial(((FuncExpr *) l)->args)))))
	{
		Oid			collid = fold_collation(op);

		if (!runtime_value(r) || !OidIsValid(collid) || !get_collation_isdeterministic(collid) || !OidIsValid(op->inputcollid) || !get_collation_isdeterministic(op->inputcollid) ||
			(op->opno != OID_TEXT_LIKE_OP && op->opno != TextEqualOperator))
			return false;
		*qual = (SiftHybQual) {op->opno == TextEqualOperator ? SHQ_IEQ : SHQ_IPREFIX, col, false};
		*norm = (Expr *) op0;
		return true;
	}
	if ((col = store_column(ix, l)) >= 0)
	{
		const SiftColDef *def = leaf_def(indexrel, col);
		Oid			collid = op->inputcollid;

		typid = exprType(strip(l));
		if (op->opno == OID_TEXT_ICLIKE_OP && is_text(typid) && runtime_value(r) && OidIsValid(collid) && get_collation_isdeterministic(collid))
		{
			*qual = (SiftHybQual) {SHQ_IPREFIX, col, true};
			*norm = (Expr *) op;
			return true;
		}
		strat = opfamily_strategy(op->opno, ix->opfamily[col]);
		if ((strat == COL_STRAT_LIKE || strat == COL_STRAT_STARTS_WITH) && is_text(typid) && runtime_value(r) && is_text(exprType(r)) && OidIsValid(collid) && get_collation_isdeterministic(collid))
		{
			*qual = (SiftHybQual) {SHQ_STD, col, false};
			*norm = (Expr *) op;
			return true;
		}
		if ((op->opno == OID_ARRAY_OVERLAP_OP || op->opno == OID_ARRAY_CONTAINS_OP) && runtime_value(r) && sift_col_def_array_image(def) &&
			(typid == INT4ARRAYOID || typid == INT8ARRAYOID || (typid == TEXTARRAYOID && OidIsValid(collid) && get_collation_isdeterministic(collid))) &&
			exprType(r) == typid)
		{
			*qual = (SiftHybQual) {op->opno == OID_ARRAY_OVERLAP_OP ? SHQ_ARR_OVERLAP : SHQ_ARR_CONTAINS, col, false};
			*norm = (Expr *) op;
			return true;
		}
		if (strat >= BTLessStrategyNumber && strat <= BTGreaterStrategyNumber && std_exact(indexrel, def, typid, op->inputcollid, strat, r, false) && sift_hybrid_filter_type(exprType(r)))
		{
			*qual = (SiftHybQual) {SHQ_STD, col, false};
			*norm = (Expr *) op;
			return true;
		}
		if (ne_exact(ix, indexrel, col, op, def, r))
		{
			*qual = (SiftHybQual) {SHQ_NE, col, false};
			*norm = (Expr *) op;
			return true;
		}
	}
	if (l && IsA(l, FuncExpr) && ((FuncExpr *) l)->funcid == F_CARDINALITY && (col = store_column(ix, linitial(((FuncExpr *) l)->args))) >= 0 &&
		sift_col_def_arrlen_head(leaf_def(indexrel, col)) && runtime_value(r) && (exprType(r) == INT4OID || exprType(r) == INT8OID) &&
		(strat = opfamily_strategy(op->opno, int_family())) >= BTLessStrategyNumber && strat <= BTGreaterStrategyNumber)
	{
		*qual = (SiftHybQual) {SHQ_CARD, col, false};
		*norm = (Expr *) op;
		return true;
	}
	return false;
}

bool
sift_hybrid_qual_pushable(IndexOptInfo *ix, Relation indexrel, Expr *clause, SiftHybQual *qual, Expr **norm)
{
	switch (nodeTag(clause))
	{
		case T_Var:
		case T_BoolExpr:
			{
				OpExpr	   *op = sift_store_bool_qual(clause);

				return op != NULL && op_pushable(ix, indexrel, op, qual, norm);
			}
		case T_OpExpr:
			return op_pushable(ix, indexrel, (OpExpr *) clause, qual, norm);
		case T_NullTest:
			{
				NullTest   *nt = (NullTest *) clause;
				int			col = store_column(ix, (Node *) nt->arg);

				if (nt->argisrow || col < 0 || !sift_hybrid_filter_type(exprType(strip((Node *) nt->arg))))
					return false;
				*qual = (SiftHybQual) {SHQ_STD, col, false};
				*norm = clause;
				return true;
			}
		case T_ScalarArrayOpExpr:
			{
				ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) clause;
				Node	   *l = linitial(sa->args),
						   *r = lsecond(sa->args);
				int			col;

				if (!sa->useOr)
				{
					Oid			neg;

					if ((col = store_column(ix, l)) < 0 || !OidIsValid(neg = get_negator(sa->opno)) ||
						opfamily_strategy(neg, ix->opfamily[col]) != BTEqualStrategyNumber ||
						!std_exact(indexrel, leaf_def(indexrel, col), exprType(strip(l)), sa->inputcollid, BTEqualStrategyNumber, r, true) ||
						!sift_hybrid_type_usable(get_element_type(exprType(r))))
						return false;
					*qual = (SiftHybQual) {SHQ_NOTIN, col, false};
					*norm = clause;
					return true;
				}
				if ((col = store_column(ix, l)) >= 0)
				{
					if (opfamily_strategy(sa->opno, ix->opfamily[col]) != BTEqualStrategyNumber ||
						!std_exact(indexrel, leaf_def(indexrel, col), exprType(strip(l)), sa->inputcollid, BTEqualStrategyNumber, r, true) ||
						!sift_hybrid_type_usable(get_element_type(exprType(r))))
						return false;
					*qual = (SiftHybQual) {SHQ_STD, col, false};
					*norm = clause;
					return true;
				}
				if ((col = folded_column(ix, l)) >= 0 && is_text(exprType(strip(linitial(((FuncExpr *) l)->args)))))
				{
					Oid			collid = ((FuncExpr *) l)->inputcollid;
					Oid			elem = get_element_type(exprType(r));

					if (sa->opno != TextEqualOperator || !is_text(elem) || !runtime_value(r) ||
						!OidIsValid(collid) || !get_collation_isdeterministic(collid) ||
						!OidIsValid(sa->inputcollid) || !get_collation_isdeterministic(sa->inputcollid))
						return false;
					*qual = (SiftHybQual) {SHQ_IIN, col, false};
					*norm = clause;
					return true;
				}
				return false;
			}
		default:
			return false;
	}
}

/* ---- the executor's side ---- */

SiftHybExt *
sift_hybrid_ext_init(PlanState *ps, const SiftHybQual *q, Expr *clause, int leaf, bool has_arrlen)
{
	SiftHybExt *e = palloc0(sizeof(SiftHybExt));
	Expr	   *rhs_expr;

	e->qual = *q;
	e->leaf = leaf;
	e->has_arrlen = has_arrlen;
	if (q->kind == SHQ_IIN)
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) clause;
		FuncExpr   *fn = (FuncExpr *) linitial(sa->args);

		e->collid = fn->inputcollid;
		rhs_expr = (Expr *) lsecond(sa->args);
	}
	else if (q->kind == SHQ_NOTIN)
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) clause;

		e->collid = sa->inputcollid;
		rhs_expr = (Expr *) lsecond(sa->args);
	}
	else
	{
		OpExpr	   *op = (OpExpr *) clause;
		Oid			lt = exprType(strip(linitial(op->args)));

		e->collid = q->kind == SHQ_IEQ || q->kind == SHQ_IPREFIX ? fold_collation(commuted(op)) : op->inputcollid;
		e->akind = lt == INT4ARRAYOID ? SIFT_ARR_INT4 : lt == INT8ARRAYOID ? SIFT_ARR_INT8 : SIFT_ARR_TEXT;
		e->op = q->kind == SHQ_CARD ? btree_op(opfamily_strategy(op->opno, int_family())) : 0;
		rhs_expr = (Expr *) lsecond(op->args);
	}
	e->rhs = ExecInitExpr(rhs_expr, ps);
	return e;
}

static void
lower_ascii(const char *s, uint32 len, char *out)
{
	for (uint32 i = 0; i < len; i++)
		out[i] = s[i] >= 'A' && s[i] <= 'Z' ? s[i] | 0x20 : s[i];
}

static bool
has_upper_or_high(const char *s, uint32 len)
{
	for (uint32 i = 0; i < len; i++)
		if ((s[i] >= 'A' && s[i] <= 'Z') || (uint8) s[i] >= 0x80)
			return true;
	return false;
}

static void
eval_string(SiftHybExt *e, Datum d, MemoryContext cx)
{
	text	   *t = DatumGetTextPP(d);
	uint32		len = VARSIZE_ANY_EXHDR(t);
	char	   *lit = MemoryContextAlloc(cx, Max(len, 1));
	uint32		litlen = len;
	SiftLikeShape shape = SIFT_LIKE_EQUAL;
	SiftColOp	op;

	if (e->qual.fold)
		lower_ascii(VARDATA_ANY(t), len, lit);
	else
		memcpy(lit, VARDATA_ANY(t), len);
	if (e->qual.kind != SHQ_IEQ)
	{
		shape = sift_like_parse((const uint8 *) lit, len, (uint8 *) lit, &litlen);
		if (shape != SIFT_LIKE_PREFIX && shape != SIFT_LIKE_EQUAL && !(e->qual.fold && shape == SIFT_LIKE_CONTAINS))
		{
			e->to_heap = true;
			return;
		}
	}
	for (uint32 i = 0; i < litlen; i++)
		if ((uint8) lit[i] >= 0x80)
		{
			e->to_heap = true;
			return;
		}
	if (has_upper_or_high(lit, litlen))
	{
		e->unsat = true;				/* lower() of a string has no capital */
		return;
	}
	e->vals[0][0] = (SiftColValue) {.v.s = lit,.len = litlen};
	e->vals[0][1] = (SiftColValue) {.v.i = !sift_ctype_is_c(e->collid)};
	op = shape == SIFT_LIKE_EQUAL ? SIFT_COLOP_IEQ : shape == SIFT_LIKE_PREFIX ? SIFT_COLOP_IPREFIX : SIFT_COLOP_ICONTAINS;
	e->pred[0] = (SiftColPred) {.col = e->leaf,.op = op,.nvals = op == SIFT_COLOP_ICONTAINS ? 1 : 2,.vals = e->vals[0],.collid = e->collid};
	e->npreds = 1;
}

static void
eval_iin(SiftHybExt *e, Datum d, MemoryContext cx)
{
	ArrayType  *a = DatumGetArrayTypeP(d);
	Datum	   *el;
	bool	   *nulls;
	int			n,
				m = 0;
	MemoryContext old = MemoryContextSwitchTo(cx);

	deconstruct_array(a, ARR_ELEMTYPE(a), -1, false, TYPALIGN_INT, &el, &nulls, &n);
	e->iin_vals = palloc0(Max(n, 1) * sizeof(SiftColValue));
	for (int i = 0; i < n; i++)
	{
		text	   *t;
		uint32		len;
		const char *s;

		if (nulls[i])
			continue;
		t = DatumGetTextPP(el[i]);
		len = VARSIZE_ANY_EXHDR(t);
		s = VARDATA_ANY(t);
		for (uint32 k = 0; k < len; k++)
			if ((uint8) s[k] >= 0x80)
			{
				MemoryContextSwitchTo(old);
				e->to_heap = true;
				return;
			}
		if (has_upper_or_high(s, len))
			continue;
		e->iin_vals[m++] = (SiftColValue) {.v.s = memcpy(palloc(Max(len, 1)), s, len),.len = len};
	}
	MemoryContextSwitchTo(old);
	if (m == 0)
	{
		e->unsat = true;
		return;
	}
	e->pred[0] = (SiftColPred) {.col = e->leaf,.op = SIFT_COLOP_IIN,.nvals = m,.vals = e->iin_vals,.collid = e->collid};
	e->npreds = 1;
}

static void
eval_ne(SiftHybExt *e, Datum d, MemoryContext cx)
{
	Oid			rtype = exprType((Node *) e->rhs->expr);
	SiftColValue *v = &e->vals[0][0];

	key_value(rtype == VARCHAROID ? TEXTOID : rtype, -1, d, v);
	if (is_text(rtype))
		v->v.s = memcpy(MemoryContextAlloc(cx, Max(v->len, 1)), v->v.s, v->len);
	e->pred[0] = (SiftColPred) {.col = e->leaf,.op = SIFT_COLOP_NE,.nvals = 1,.vals = e->vals[0],.collid = e->collid};
	e->npreds = 1;
}

static void
eval_notin(SiftHybExt *e, Datum d, MemoryContext cx)
{
	ArrayType  *a = DatumGetArrayTypeP(d);
	Oid			elem = ARR_ELEMTYPE(a);
	int16		typlen;
	bool		typbyval;
	char		typalign;
	Datum	   *el;
	bool	   *nulls;
	int			n;
	MemoryContext old = MemoryContextSwitchTo(cx);

	get_typlenbyvalalign(elem, &typlen, &typbyval, &typalign);
	deconstruct_array(a, elem, typlen, typbyval, typalign, &el, &nulls, &n);
	for (int i = 0; i < n; i++)
		if (nulls[i])
		{
			MemoryContextSwitchTo(old);
			e->unsat = true;
			return;
		}
	if (n == 0)
	{
		MemoryContextSwitchTo(old);
		e->npreds = 0;
		return;
	}
	e->iin_vals = palloc0(n * sizeof(SiftColValue));
	for (int i = 0; i < n; i++)
	{
		SiftColValue *v = &e->iin_vals[i];

		key_value(elem == VARCHAROID ? TEXTOID : elem, -1, el[i], v);
		if (is_text(elem))
			v->v.s = memcpy(palloc(Max(v->len, 1)), v->v.s, v->len);
	}
	MemoryContextSwitchTo(old);
	e->pred[0] = (SiftColPred) {.col = e->leaf,.op = SIFT_COLOP_NOTIN,.nvals = n,.vals = e->iin_vals,.collid = e->collid};
	e->npreds = 1;
}

static void
eval_array(SiftHybExt *e, Datum d, MemoryContext cx, Size *remaining)
{
	sift_phase_visit(sift_resource_id(agg_hybrid_arrays, eval_array_visits, count));
	ArrayType  *a = DatumGetArrayTypeP(d);
	ArrayIterator it = array_create_iterator(a, 0, NULL);
	const bool	contains = e->qual.kind == SHQ_ARR_CONTAINS;
	MemoryContext old = MemoryContextSwitchTo(cx);
	Datum		value;
	bool		isnull;

	e->aq = palloc0(sizeof(SiftArrQuery));
	e->aq->kind = e->akind;
	while (array_iterate(it, &value, &isnull))
	{
		const uint8 *p = NULL;
		uint32		len = 0;
		int64		v = 0;

		if (isnull)
		{
			e->aq->has_null = true;
			continue;
		}
		if (e->akind == SIFT_ARR_TEXT)
		{
			text	   *t = DatumGetTextPP(value);

			p = (const uint8 *) VARDATA_ANY(t);
			len = VARSIZE_ANY_EXHDR(t);
		}
		else
			v = e->akind == SIFT_ARR_INT4 ? DatumGetInt32(value) : DatumGetInt64(value);
		if (!sift_arr_query_add(e->aq, p, len, v, remaining))
		{
			e->to_heap = true;
			break;
		}
	}
	array_free_iterator(it);
	e->to_heap |= contains && e->aq->has_null;
	if (!e->to_heap && e->aq->n)
		e->aq->seen = palloc0_array(uint32, e->aq->n);
	MemoryContextSwitchTo(old);
	if (e->to_heap)
		return;
	if (e->aq->n == 0)
	{
		e->unsat = !contains;
		e->pred[0] = (SiftColPred) {.col = e->leaf,.op = SIFT_COLOP_NOTNULL};
		e->npreds = contains ? 1 : 0;
		return;
	}
	e->vals[0][0] = (SiftColValue) {.v.s = (const char *) e->aq,.len = sizeof(SiftArrQuery)};
	e->pred[0] = (SiftColPred) {.col = e->leaf,.op = contains ? SIFT_COLOP_ARR_CONTAINS : SIFT_COLOP_ARR_OVERLAP,.nvals = 1,.vals = e->vals[0],.collid = e->collid};
	if (e->has_arrlen)
	{
		e->vals[1][0] = (SiftColValue) {.v.i = contains ? e->aq->n : 1};
		e->pred[1] = (SiftColPred) {.col = e->leaf + 1,.op = SIFT_COLOP_GE,.nvals = 1,.vals = e->vals[1]};
		e->npreds = 2;
	}
	else
		e->npreds = 1;
}

void
sift_hybrid_ext_eval(SiftHybExt *e, ExprContext *econtext, MemoryContext cx, Size *remaining)
{
	bool		isnull;
	Datum		d = ExecEvalExprSwitchContext(e->rhs, econtext, &isnull);

	e->unsat = e->to_heap = false;
	e->npreds = 0;
	if (isnull)
	{
		e->unsat = true;
		return;
	}
	switch (e->qual.kind)
	{
		case SHQ_IPREFIX:
		case SHQ_IEQ:
			eval_string(e, d, cx);
			break;
		case SHQ_IIN:
			eval_iin(e, d, cx);
			break;
		case SHQ_ARR_OVERLAP:
		case SHQ_ARR_CONTAINS:
			eval_array(e, d, cx, remaining);
			break;
		case SHQ_NE:
			eval_ne(e, d, cx);
			break;
		case SHQ_NOTIN:
			eval_notin(e, d, cx);
			break;
		case SHQ_CARD:
			e->vals[0][0] = (SiftColValue) {.v.i = exprType((Node *) e->rhs->expr) == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d)};
			e->pred[0] = (SiftColPred) {.col = e->leaf + 1,.op = (SiftColOp) e->op,.nvals = 1,.vals = e->vals[0]};
			e->npreds = 1;
			break;
		default:
			SIFT_INVARIANT(false, "sift: a standard qual is no extended one");
	}
}
