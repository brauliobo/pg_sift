/*
 * col/f2/agg/unnest/where.c - the quals of the table an unnest reads (SiftAggExt.where) as predicates of the leaves of the index, and the equalities of the elements every row it keeps has
 * (sift_agg_ext_required_elems) as predicates of the element leaves, which the pull of the unnest prunes its granules by.
 */
/* check-memory: allow-allocs the keys and predicates follow the quals of one statement */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/qual/qual.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/test.h"
#include "col/am/preds.h"
#include "col/f2/point_dir.h"
#include "col/f2/agg/unnest/int.h"
#include "core/limits.h"

/* a qual of the table on a column of the index (a comparison, an IN list or a null test with constants) as the key an index scan has of it; false for a virtual column and an OR */
static bool
where_key(Relation index, const Node *q, ScanKeyData *k)
{
	const Node *arg;
	AttrNumber	att;
	const Oid	opno = IsA(q, OpExpr) ? ((const OpExpr *) q)->opno : IsA(q, ScalarArrayOpExpr) ? ((const ScalarArrayOpExpr *) q)->opno : InvalidOid;
	const Const *c;
	int			strategy;
	Oid			lefttype,
				righttype;

	if (!IsA(q, NullTest) && !IsA(q, OpExpr) && !IsA(q, ScalarArrayOpExpr))
		return false;
	arg = IsA(q, NullTest) ? (const Node *) ((const NullTest *) q)->arg : linitial(IsA(q, OpExpr) ? ((const OpExpr *) q)->args : ((const ScalarArrayOpExpr *) q)->args);
	att = ((const Var *) arg)->varattno;
	if (att < 1 || att > IndexRelationGetNumberOfKeyAttributes(index))
		return false;
	*k = (ScanKeyData) {.sk_attno = att};
	if (IsA(q, NullTest))
	{
		k->sk_flags = SK_ISNULL | (((const NullTest *) q)->nulltesttype == IS_NULL ? SK_SEARCHNULL : SK_SEARCHNOTNULL);
		return true;
	}
	c = lsecond(IsA(q, OpExpr) ? ((const OpExpr *) q)->args : ((const ScalarArrayOpExpr *) q)->args);
	if (get_op_opfamily_strategy(opno, index->rd_opfamily[att - 1]) == 0)
		strategy = sift_agg_qual_private_strategy(opno, index->rd_opfamily[att - 1]);
	else
		get_op_opfamily_properties(opno, index->rd_opfamily[att - 1], false, &strategy, &lefttype, &righttype);
	k->sk_strategy = (StrategyNumber) strategy;
	k->sk_subtype = c->consttype;
	k->sk_collation = exprInputCollation((const Node *) q);
	k->sk_argument = c->constvalue;
	k->sk_flags = (IsA(q, ScalarArrayOpExpr) ? SK_SEARCHARRAY : 0) | (c->constisnull ? SK_ISNULL : 0);
	return strategy != 0;
}

/*
 * The quals of the table on columns of the index, and the keys of the dimensions of a star join (star), as predicates of their leaves: the pull reads no granule whose zones they leave out (the
 * batches are filtered by the quals, and the pairs by the join, again); true when every qual is one of them
 */
bool
sift_f2_unnest_where_preds(UnRun *u, const UnLeaves *r, ScanKey star, int nstar, SiftF2PullSpec *ps)
{
	ColKeys		ck = {.defs = r->schema->cols,.ndefs = r->schema->ncols,.first = r->first,.idesc = RelationGetDescr(u->host)};
	const int	cap = Max(list_length(u->x->where) + nstar, 1);
	ScanKeyData *keys = palloc(cap * sizeof(ScanKeyData));
	SiftColPred *preds = palloc(cap * sizeof(SiftColPred));
	int			n = 0;

	for (; n < nstar; n++)
		keys[n] = star[n];
	foreach_ptr(Node, q, u->x->where)
		n += where_key(u->host, q, &keys[n]);
	if (n == 0 || !sift_col_key_preds(keys, n, &ck, preds))
		return u->x->where == NIL;
	ps->npred = sift_col_preds_keep(preds, n);
	ps->pred = preds;
	return !ck.recheck && ps->npred == nstar + list_length(u->x->where);
}

/* value i of what the keys of column k of the table prove, as a constant of the leaf of the element */
static SiftColValue
push_value(const SiftStarDim *d, int k, const SiftStarPush *p, uint32 i)
{
	if (d->shape.kcls[k] == SSC_INT)
		return (SiftColValue) {.v.i = p->keys != NULL ? p->keys[i] : (int64) d->col[k][p->rows[i]]};
	return (SiftColValue) {.v.s = d->arena + d->col[k][p->rows[i]],.len = d->len[k][p->rows[i]]};
}

/* the leaf holds values of the class of the keys: integers, or the strings of a text */
static bool
leaf_takes(const SiftColDef *def, SiftStarCls cls)
{
	if (cls == SSC_INT)
		return def->type == SIFT_COLT_INT2 || def->type == SIFT_COLT_INT4 || def->type == SIFT_COLT_INT8;
	return cls == SSC_STR && def->type == SIFT_COLT_TEXT;
}

/*
 * The required equalities of the first element stream and the keys of the inner and semi joins on a column of the element as predicates of its leaf (SiftF2PullSpec.elem_pred): a granule in which no element can hold one of them is not read. Not
 * when a row with no element is kept (LEFT JOIN LATERAL), whose rows a granule of no matching element still gives.
 */
void
sift_f2_unnest_elem_preds(UnRun *u, const UnLeaves *r, SiftAggStarRun *star, SiftF2PullSpec *ps)
{
	int			elem[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				n,
				m = 0;
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	SiftStarPush push[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	bool		calls;
	const List *eqs = u->table ? NIL : sift_agg_ext_required_elems(u->x, 0, &calls);
	SiftColPred *preds;
	SiftColValue *eqvals;
	Bitmapset  *leaves = NULL;

	n = star != NULL && !u->x->elem.left ? sift_agg_star_elem_pushes(star, elem, dim, key, push) : 0;
	preds = palloc(Max(list_length(eqs) + 2 * n, 1) * sizeof(SiftColPred));
	eqvals = palloc0(list_length(eqs) * sizeof(SiftColValue));
	foreach_node(OpExpr, o, eqs)
		m += sift_agg_elem_leaf_pred(u->st[0].el, o, &preds[m], &eqvals[m]);
	for (int i = 0; i < n; i++)
	{
		const int	leaf = u->x->elem.col_leaf[elem[i]];
		const SiftStarCls cls = dim[i]->shape.kcls[key[i]];
		const bool	in = push[i].kind == SSP_EXACT && (cls != SSC_INT || push[i].nkeys <= (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES));
		SiftColValue *vals = palloc(Max(push[i].nkeys, 2) * sizeof(SiftColValue));

		if (leaf < 0 || u->x->elem.col_kind[elem[i]] || push[i].empty || !leaf_takes(&r->schema->cols[leaf], cls))
			continue;
		for (uint32 v = 0; v < push[i].nkeys && in; v++)
			vals[v] = push_value(dim[i], key[i], &push[i], v);
		if (in)
			preds[m++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = (int) push[i].nkeys,.vals = vals};
		else
		{
			vals[0] = (SiftColValue) {.v.i = push[i].lo};
			vals[1] = (SiftColValue) {.v.i = push[i].hi};
			preds[m++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[0]};
			preds[m++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[1]};
		}
		leaves = bms_add_member(leaves, leaf);
	}
	ps->nelem_pred = m;
	ps->elem_pred = preds;
	if (leaves != NULL)
		sift_agg_star_add_key_filters(star, (uint32) bms_num_members(leaves));
}
