/*
 * col/f2/agg/preagg_source_pred.c - The predicates of a query that the partial-index predicate of a stored
 * preaggregate implies, so the read skips them (col/f2/agg/preagg_source.c).
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "optimizer/optimizer.h"
#include "utils/typcache.h"

#include "col/f2/agg/preagg_source.h"

static bool
pred_val_datum(const SiftColDef *d, Oid typ, const SiftColValue *v, Datum *out)
{
	if (v->isnull || v->overflow)
		return false;
	if (d->store == SIFT_COLS_INT)
	{
		switch (typ)
		{
			case BOOLOID: *out = BoolGetDatum(v->v.i != 0); return true;
			case INT2OID: *out = Int16GetDatum((int16) v->v.i); return true;
			case INT4OID: *out = Int32GetDatum((int32) v->v.i); return true;
			case INT8OID: *out = Int64GetDatum(v->v.i); return true;
			case DATEOID: *out = DateADTGetDatum((DateADT) v->v.i); return true;
			case TIMESTAMPOID:
			case TIMESTAMPTZOID: *out = Int64GetDatum(v->v.i); return true;
			default: return false;
		}
	}
	if (d->store == SIFT_COLS_F4 && typ == FLOAT4OID)
	{
		*out = Float4GetDatum((float4) v->v.f);
		return true;
	}
	if (d->store == SIFT_COLS_F8 && typ == FLOAT8OID)
	{
		*out = Float8GetDatum(v->v.f);
		return true;
	}
	if (d->store == SIFT_COLS_STR && (typ == TEXTOID || typ == VARCHAROID))
	{
		*out = PointerGetDatum(cstring_to_text_with_len(v->v.s, v->len));
		return true;
	}
	return false;
}

static bool
pred_implied_by_list(Oid indrelid, AttrNumber att, const SiftColDef *d, const SiftColPred *p, List *predicate)
{
	Oid			typ,
				coll;
	int32		typmod;
	Var		   *var;
	Expr	   *lhs;
	TypeCacheEntry *tce;
	int16		elmlen;
	bool		elmbyval;
	char		elmalign;

	get_atttypetypmodcoll(indrelid, att, &typ, &typmod, &coll);
	var = makeVar(1, att, typ, typmod, coll, 0);
	if (p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL)
	{
		NullTest   *test = makeNode(NullTest);

		test->arg = (Expr *) var;
		test->nulltesttype = p->op == SIFT_COLOP_ISNULL ? IS_NULL : IS_NOT_NULL;
		test->location = -1;
		return predicate_implied_by(list_make1(test), predicate, false);
	}
	tce = lookup_type_cache(typ, TYPECACHE_BTREE_OPFAMILY | TYPECACHE_EQ_OPR);
	if (!OidIsValid(tce->btree_opf) || !OidIsValid(tce->btree_opintype))
		return false;
	lhs = tce->btree_opintype == typ ? (Expr *) var :
		(Expr *) makeRelabelType((Expr *) var, tce->btree_opintype, -1, coll, COERCE_IMPLICIT_CAST);
	get_typlenbyvalalign(tce->btree_opintype, &elmlen, &elmbyval, &elmalign);
	if (p->op >= SIFT_COLOP_EQ && p->op <= SIFT_COLOP_GE)
	{
		static const StrategyNumber strat[] = {
			BTEqualStrategyNumber, InvalidStrategy, BTLessStrategyNumber,
			BTLessEqualStrategyNumber, BTGreaterStrategyNumber, BTGreaterEqualStrategyNumber
		};
		Oid			opno;
		Datum		val;
		Const	   *cst;
		Expr	   *clause;

		if (p->nvals != 1 || !pred_val_datum(d, typ, &p->vals[0], &val))
			return false;
		opno = p->op == SIFT_COLOP_NE ? get_negator(tce->eq_opr) :
			get_opfamily_member(tce->btree_opf, tce->btree_opintype, tce->btree_opintype,
								strat[p->op - SIFT_COLOP_EQ]);
		if (!OidIsValid(opno))
			return false;
		cst = makeConst(tce->btree_opintype, -1, coll, elmlen, val, false, elmbyval);
		clause = make_opclause(opno, BOOLOID, false, lhs, (Expr *) cst, InvalidOid, coll);
		if (predicate_implied_by(list_make1(clause), predicate, false))
			return true;
		if (typ == BOOLOID && (p->op == SIFT_COLOP_EQ || p->op == SIFT_COLOP_NE))
		{
			const bool	want_true = (p->vals[0].v.i != 0) == (p->op == SIFT_COLOP_EQ);
			Expr	   *bexpr = want_true ? (Expr *) var :
				makeBoolExpr(NOT_EXPR, list_make1(var), -1);

			return predicate_implied_by(list_make1(bexpr), predicate, false);
		}
		return false;
	}
	if ((p->op == SIFT_COLOP_IN || p->op == SIFT_COLOP_NOTIN) && p->nvals > 0 && p->nvals <= 256)
	{
		Oid			opno = p->op == SIFT_COLOP_IN ? tce->eq_opr : get_negator(tce->eq_opr);
		Oid			arrtype = get_array_type(tce->btree_opintype);
		Datum		elems[256];
		ArrayType  *arr;
		Const	   *cst;
		ScalarArrayOpExpr *saop;

		if (!OidIsValid(opno) || !OidIsValid(arrtype))
			return false;
		for (int j = 0; j < p->nvals; j++)
			if (!pred_val_datum(d, typ, &p->vals[j], &elems[j]))
				return false;
		arr = construct_array(elems, p->nvals, tce->btree_opintype, elmlen, elmbyval, elmalign);
		cst = makeConst(arrtype, -1, coll, -1, PointerGetDatum(arr), false, false);
		saop = makeNode(ScalarArrayOpExpr);
		saop->opno = opno;
		saop->opfuncid = get_opcode(opno);
		saop->useOr = (p->op == SIFT_COLOP_IN);
		saop->inputcollid = coll;
		saop->args = list_make2(lhs, cst);
		saop->location = -1;
		return predicate_implied_by(list_make1(saop), predicate, false);
	}
	return false;
}

Bitmapset *
sift_preagg_stored_implied_preds(const SiftPreaggStored *stored, Relation base, const SiftColSchema *schema,
								const SiftColPred *pred, int npred)
{
	List *predicate = RelationGetIndexPredicate(stored->index);
	Bitmapset *implied = NULL;

	for (int k = 0; predicate != NIL && k < npred; k++)
	{
		const SiftColDef *d = &schema->cols[pred[k].col];
		AttrNumber att = d->attno;

		if (d->parent >= 0 || d->lane != 0 || (d->path != NULL && *d->path != '\0') || att <= 0)
			continue;
		if (base->rd_index != NULL)
			att = base->rd_index->indkey.values[att - 1];
		if (att > 0 && pred_implied_by_list(stored->index->rd_index->indrelid, att, d, &pred[k], predicate))
			implied = bms_add_member(implied, k);
	}
	return implied;
}
