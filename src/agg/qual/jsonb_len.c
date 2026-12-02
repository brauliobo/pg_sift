/*
 * agg/qual/jsonb_len.c - jsonb_array_length(doc) or of doc -> 'key' compared with an integer constant, over a list the paths option of an index of format major 2 declares: besides the batch
 * qual that decides the comparison, a scan key of the element count the group leaf of the list holds (COL_STRAT_JSONB_LENGTH), whose zones prune the granules no row of which passes. A row
 * whose value is no array (a JSON null, a scalar, an object, a list the index cut) is an exception of the leaf: it passes the key, the granule it is in is never pruned, and the batch qual
 * decides it as jsonb_array_length does, its error included. A document or key that is missing is NULL and passes neither.
 */
/* check-memory: allow-allocs a qual of one statement */
#include "postgres.h"

#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/engine.h"
#include "agg/qual/qual.h"
#include "agg/unnest/jsonb.h"
#include "col/am.h"
#include "col/am/preds.h"

/* the group leaf of the list jsonb_array_length(e) reads, -1: e is no such call over a declared list of a document of the index */
static int
length_leaf(const SiftAggRel *rel, const Expr *e, int *att)
{
	const FuncExpr *f = (const FuncExpr *) e;
	List	   *path = NIL;
	const Var  *doc;
	SiftAggLeaves leaves;

	if (rel->table != NULL || rel->ops == NULL || rel->ops->jsonb == NULL || !rel->ops->jsonb->array_length || !IsA(e, FuncExpr) || f->funcid != F_JSONB_ARRAY_LENGTH ||
		(doc = sift_agg_doc_chain(linitial(f->args), &path)) == NULL || list_length(path) > 1 || !sift_agg_json_doc_att(rel, (const Expr *) doc, att))
		return -1;
	leaves = (SiftAggLeaves) {.schema = rel->colrel->schema,.first = rel->colrel->first,.nleaves = rel->colrel->nleaves,.json = rel->colrel->json};
	return sift_agg_unnest_group_of(&leaves, *att, path != NIL ? strVal(linitial(path)) : NULL);
}

/* an integer constant that is an int4, the type of jsonb_array_length */
static bool
int4_const(const Expr *e, int32 *n)
{
	const Const *c = (const Const *) e;
	int64		v;

	if (!IsA(e, Const) || c->constisnull || (c->consttype != INT2OID && c->consttype != INT4OID && c->consttype != INT8OID))
		return false;
	v = c->consttype == INT2OID ? DatumGetInt16(c->constvalue) : c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);
	*n = (int32) v;
	return v >= PG_INT32_MIN && v <= PG_INT32_MAX;
}

/* the b-tree strategy of an integer comparison, COL_STRAT_NE for <>; 0: another operator */
static int
int_strategy(Oid opno)
{
	const int	strat = get_op_opfamily_strategy(opno, INTEGER_BTREE_FAM_OID);
	const Oid	neg = get_negator(opno);

	if (strat != 0)
		return strat;
	return OidIsValid(neg) && get_op_opfamily_strategy(neg, INTEGER_BTREE_FAM_OID) == BTEqualStrategyNumber ? COL_STRAT_NE : 0;
}

List *
sift_agg_json_length_qual(const SiftAggRel *rel, const Expr *clause)
{
	const OpExpr *op = (const OpExpr *) clause;
	const Expr *l,
			   *r;
	Oid			opno;
	int			att,
				leaf,
				strat;
	int32		n;

	if (!IsA(clause, OpExpr) || list_length(op->args) != 2)
		return NIL;
	l = linitial(op->args);
	r = lsecond(op->args);
	opno = op->opno;
	if (IsA(l, Const))
	{
		const Expr *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno) || !int4_const(r, &n) || (strat = int_strategy(opno)) == 0 || (leaf = length_leaf(rel, l, &att)) < 0)
		return NIL;
	return list_make5(makeInteger(JQ_LENGTH), makeInteger(att), makeInteger(leaf), makeInteger(strat), makeInteger(n));
}

ScanKeyData
sift_agg_json_length_key(const List *q)
{
	return (ScanKeyData) {.sk_attno = intVal(lsecond(q)),.sk_strategy = COL_STRAT_JSONB_LENGTH,
		.sk_argument = Int64GetDatum(COL_JSON_LENGTH_ARG(intVal(lthird(q)), intVal(lfourth(q)), intVal(list_nth(q, 4))))};
}
