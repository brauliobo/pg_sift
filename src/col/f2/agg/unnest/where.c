/*
 * col/f2/agg/unnest/where.c - the quals of the table an unnest reads (SiftAggExt.where) as predicates of the leaves of the index, and the equalities of the elements every row it keeps has
 * (sift_agg_ext_required_elems) as predicates of the element leaves, which the pull of the unnest prunes its granules by.
 */
/* check-memory: allow-allocs the keys and predicates follow the quals of one statement */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/ht/ht.h"
#include "agg/qual/qual.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/test.h"
#include "col/am/preds.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/point_dir.h"
#include "col/f2/agg/unnest/int.h"
#include "core/limits.h"

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
eval_where_rhs(ExprContext *econtext, const Node *rhs, Oid *typid_out, Datum *val_out, bool *isnull_out)
{
	rhs = strip_relabel(rhs);
	if (rhs == NULL)
		return false;
	if (IsA(rhs, Const))
	{
		const Const *c = (const Const *) rhs;

		*typid_out = c->consttype;
		*val_out = c->constvalue;
		*isnull_out = c->constisnull;
		return true;
	}
	if (IsA(rhs, Param) && econtext != NULL && econtext->ecxt_param_list_info != NULL)
	{
		const Param *p = (const Param *) rhs;
		ExprState  *es;

		if (p->paramkind != PARAM_EXTERN)
			return false;
		es = ExecInitExpr((Expr *) rhs, NULL);
		*typid_out = p->paramtype;
		*val_out = ExecEvalExpr(es, econtext, isnull_out);
		return true;
	}
	return false;
}

/* a qual of the table on a column of the index (a comparison, an IN list or a null test with constants or extern params) as the key an index scan has of it; false for a virtual column and an OR */
static bool
where_key(Relation index, ExprContext *econtext, const Node *q, ScanKeyData *k)
{
	const Node *arg;
	const Node *rhs;
	AttrNumber	att;
	Oid			opno;
	Oid			rhstype;
	Datum		rhsval;
	bool		rhsisnull;
	int			strategy;
	Oid			lefttype,
				righttype;

	if (!IsA(q, NullTest) && !IsA(q, OpExpr) && !IsA(q, ScalarArrayOpExpr))
		return false;
	if (IsA(q, NullTest))
	{
		const NullTest *nt = (const NullTest *) q;

		if (nt->argisrow)
			return false;
		arg = strip_relabel((const Node *) nt->arg);
		if (arg == NULL || !IsA(arg, Var))
			return false;
		att = ((const Var *) arg)->varattno;
		if (att < 1 || att > IndexRelationGetNumberOfKeyAttributes(index))
			return false;
		*k = (ScanKeyData) {.sk_attno = att,
			.sk_flags = SK_ISNULL | (nt->nulltesttype == IS_NULL ? SK_SEARCHNULL : SK_SEARCHNOTNULL)};
		return true;
	}
	if (IsA(q, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) q;

		if (!sa->useOr || list_length(sa->args) != 2)
			return false;
		opno = sa->opno;
		arg = strip_relabel((const Node *) linitial(sa->args));
		rhs = (const Node *) lsecond(sa->args);
	}
	else
	{
		const OpExpr *op = (const OpExpr *) q;

		if (list_length(op->args) != 2)
			return false;
		opno = op->opno;
		arg = strip_relabel((const Node *) linitial(op->args));
		rhs = (const Node *) lsecond(op->args);
		if ((arg == NULL || !IsA(arg, Var)) && strip_relabel(rhs) != NULL && IsA(strip_relabel(rhs), Var))
		{
			opno = get_commutator(opno);
			if (!OidIsValid(opno))
				return false;
			rhs = (const Node *) linitial(op->args);
			arg = strip_relabel((const Node *) lsecond(op->args));
		}
	}
	if (arg == NULL || !IsA(arg, Var))
		return false;
	att = ((const Var *) arg)->varattno;
	if (att < 1 || att > IndexRelationGetNumberOfKeyAttributes(index))
		return false;
	if (!eval_where_rhs(econtext, rhs, &rhstype, &rhsval, &rhsisnull))
		return false;
	*k = (ScanKeyData) {.sk_attno = att};
	if (get_op_opfamily_strategy(opno, index->rd_opfamily[att - 1]) == 0)
		strategy = sift_agg_qual_private_strategy(opno, index->rd_opfamily[att - 1]);
	else
		get_op_opfamily_properties(opno, index->rd_opfamily[att - 1], false, &strategy, &lefttype, &righttype);
	k->sk_strategy = (StrategyNumber) strategy;
	k->sk_subtype = rhstype;
	k->sk_collation = exprInputCollation((const Node *) q);
	k->sk_argument = rhsval;
	k->sk_flags = (IsA(q, ScalarArrayOpExpr) ? SK_SEARCHARRAY : 0) | (rhsisnull ? SK_ISNULL : 0);
	return strategy != 0;
}

static bool
where_jtext_key(const UnLeaves *r, ExprContext *econtext, const Node *q, SiftColPred *p)
{
	const OpExpr *op;
	const Var  *v;
	Oid			rhstype;
	Datum		rhsval;
	bool		rhsisnull;
	const SiftColDef *d;
	int			leaf;
	Oid			family;
	SiftColValue *val;

	if (!IsA(q, OpExpr))
		return false;
	op = (const OpExpr *) q;
	if (list_length(op->args) != 2 || !IsA(linitial(op->args), Var) ||
		!eval_where_rhs(econtext, (const Node *) lsecond(op->args), &rhstype, &rhsval, &rhsisnull))
		return false;
	v = (const Var *) linitial(op->args);
	if (v->varattno < SIFT_AGG_JTEXT_VATT || v->varattno >= SIFT_AGG_JTEXT_VATT + r->schema->ncols ||
		v->vartype != TEXTOID || rhsisnull || rhstype != TEXTOID)
		return false;
	leaf = v->varattno - SIFT_AGG_JTEXT_VATT;
	d = &r->schema->cols[leaf];
	if (d->parent >= 0 || d->lane != 0 || sift_col_def_is_wide(d) || d->kind != SIFT_COLK_SCALAR ||
		d->store != SIFT_COLS_STR || d->type != SIFT_COLT_TEXT)
		return false;
	family = get_opclass_family(GetDefaultOpClass(TEXTOID, BTREE_AM_OID));
	if (get_op_opfamily_strategy(op->opno, family) != BTEqualStrategyNumber || !sift_text_bytes_equal(op->inputcollid))
		return false;
	val = palloc0(sizeof(SiftColValue));
	key_value(TEXTOID, -1, rhsval, val);
	*p = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_EQ,.nvals = 1,.vals = val,.collid = op->inputcollid};
	return true;
}

static SiftUnnestQualsState
parse_quals_ctx(Relation host, ExprContext *econtext, const UnLeaves *r, const List *where, ScanKey star, int nstar,
				const SiftColPred **preds_out, int *npred_out)
{
	ColKeys		ck = {.defs = r->schema->cols,.ndefs = r->schema->ncols,.first = r->first,.idesc = RelationGetDescr(host)};
	const int	cap = Max(list_length(where) + nstar, 1);
	ScanKeyData *keys = palloc(cap * sizeof(ScanKeyData));
	SiftColPred *preds = palloc(cap * sizeof(SiftColPred));
	SiftColPred *jpreds = palloc(Max(list_length(where), 1) * sizeof(SiftColPred));
	int			n = 0,
				nj = 0,
				kept = 0;

	for (; n < nstar; n++)
		keys[n] = star[n];
	foreach_ptr(Node, q, where)
	{
		if (where_key(host, econtext, q, &keys[n]))
			n++;
		else if (where_jtext_key(r, econtext, q, &jpreds[nj]))
			nj++;
	}
	if (n > 0 && !sift_col_key_preds(keys, n, &ck, preds))
	{
		*npred_out = 0;
		*preds_out = NULL;
		return SIFT_UNNEST_QUALS_EMPTY;
	}
	kept = n > 0 ? sift_col_preds_keep(preds, n) : 0;
	for (int i = 0; i < nj; i++)
		preds[kept + i] = jpreds[i];
	*npred_out = kept + nj;
	*preds_out = preds;
	if ((n == 0 && nj == 0) ? (where == NIL) : (!ck.recheck && *npred_out == nstar + list_length(where)))
		return SIFT_UNNEST_QUALS_EXACT;
	return SIFT_UNNEST_QUALS_PARTIAL;
}

SiftUnnestQualsState
sift_f2_unnest_parse_quals(Relation host, const UnLeaves *r, const List *where, ScanKey star, int nstar,
						   const SiftColPred **preds_out, int *npred_out)
{
	return parse_quals_ctx(host, NULL, r, where, star, nstar, preds_out, npred_out);
}

bool
sift_f2_unnest_in_dim_keys(const SiftColPred *in, const SiftStarDim *dim)
{
	const SiftStarPush push = sift_star_push(dim, 0);

	if (push.kind != SSP_EXACT || push.nkeys == 0 || in->nvals == 0)
		return false;
	for (int i = 0; i < in->nvals; i++)
		if (!sift_set_meets_i64(push.keys, push.nkeys, in->vals[i].v.i, in->vals[i].v.i))
			return false;
	return true;
}

SiftUnnestQualsState
sift_f2_unnest_where_preds(UnRun *u, const UnLeaves *r, ScanKey star, int nstar, SiftF2PullSpec *ps)
{
	return parse_quals_ctx(u->host, u->econtext, r, u->x->where, star, nstar, &ps->pred, &ps->npred);
}

void
sift_f2_unnest_star_zones(UnRun *u, const UnLeaves *r, SiftF2PullSpec *ps)
{
	SiftColPrune *zones;
	int			nzones = 0;

	if (u->star == NULL)
		return;
	zones = palloc((SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS) * sizeof(SiftColPrune));
	sift_f2_agg_star_zone_tests(u->star, r->schema, r->first, u->table, zones, &nzones);
	if (nzones > 0)
	{
		ps->zones = zones;
		ps->nzones = nzones;
	}
	else
		pfree(zones);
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

bool
sift_f2_unnest_nn_elem(const Node *q, int ecol)
{
	const NullTest *nt;
	const Node *arg;
	const Var  *v;

	while (q != NULL && IsA(q, RelabelType))
		q = (const Node *) ((const RelabelType *) q)->arg;
	if (q == NULL || !IsA(q, NullTest))
		return false;
	nt = (const NullTest *) q;
	if (nt->argisrow || nt->nulltesttype != IS_NOT_NULL)
		return false;
	arg = (const Node *) nt->arg;
	while (arg != NULL && IsA(arg, RelabelType))
		arg = (const Node *) ((const RelabelType *) arg)->arg;
	if (arg == NULL || !IsA(arg, Var))
		return false;
	v = (const Var *) arg;
	return v->varno == INDEX_VAR && v->varattno == SIFT_AGG_ELEM_VATT + ecol;
}

bool
sift_f2_unnest_bin_mask(const double cut[2], const SiftTwoBinPred *bp, uint8 keep, uint8 *mask_out)
{
	uint8		acc = bp->is_or ? 0 : 63;

	for (int k = 0; k < bp->nclauses; k++)
	{
		uint8		m = 0;

		if (bp->op[k] == STWO_BOP_IS_NULL)
			m = 32;
		else if (bp->op[k] == STWO_BOP_NOT_NULL)
			m = 31;
		else
		{
			const int	ci = bp->val[k] == cut[0] ? 0 : bp->val[k] == cut[1] ? 1 : -1;

			if (ci < 0)
				return false;
			switch (bp->op[k])
			{
				case STWO_BOP_LT:
					m = ci == 0 ? 0x01 : 0x07;
					break;
				case STWO_BOP_LE:
					m = ci == 0 ? 0x03 : 0x0F;
					break;
				case STWO_BOP_EQ:
					m = ci == 0 ? 0x02 : 0x08;
					break;
				case STWO_BOP_GE:
					m = ci == 0 ? 0x1E : 0x18;
					break;
				case STWO_BOP_GT:
					m = ci == 0 ? 0x1C : 0x10;
					break;
				case STWO_BOP_NE:
					m = ci == 0 ? 0x1D : 0x17;
					break;
				default:
					return false;
			}
		}
		acc = bp->is_or ? (acc | m) : (acc & m);
	}
	*mask_out = acc & keep;
	return true;
}
