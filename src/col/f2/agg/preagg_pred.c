/*
 * col/f2/agg/preagg_pred.c - scan predicates and exact JSONB batch quals on cube dimensions.
 */
/* check-memory: allow-allocs a header of one granule and the constants of one statement */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/qual/qual.h"
#include "col/am/preds.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"

static const Var *
path_var(const Node *n)
{
	const Var  *v = (const Var *) n;
	int			base;

	if (!IsA(n, Var) || v->varlevelsup != 0 || !sift_agg_vatt_is_json(v->varattno) || sift_agg_vatt_is_member(v->varattno))
		return NULL;
	base = v->varattno - sift_agg_vatt_leaf(v->varattno);
	if (base == SIFT_AGG_JTEXT_VATT && v->vartype == TEXTOID)
		return v;
	if (base == SIFT_AGG_JB_VATT && v->vartype == BOOLOID)
		return v;
	return base == SIFT_AGG_JINT_VATT && sift_int_pair(v->vartype, v->vartype) ? v : NULL;
}

static bool
compare_qual(const OpExpr *op, SiftPreaggQual *q)
{
	static const SiftColOp ops[] = {0, SIFT_COLOP_LT, SIFT_COLOP_LE, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_NE};
	const Var  *v;
	const Node *k;
	Oid			opno = op->opno;
	Oid			family;
	int			strategy;

	if (list_length(op->args) != 2)
		return false;
	v = path_var(linitial(op->args));
	k = lsecond(op->args);
	if (v == NULL)
	{
		v = path_var(k);
		k = linitial(op->args);
		opno = get_commutator(opno);
	}
	if (v == NULL || !OidIsValid(opno) || !IsA(k, Const) || ((const Const *) k)->constisnull ||
		(((const Const *) k)->consttype != v->vartype && !sift_int_pair(v->vartype, ((const Const *) k)->consttype)))
		return false;
	family = get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID));
	strategy = get_op_opfamily_strategy(opno, family);
	if (strategy == 0)
		strategy = sift_agg_qual_private_strategy(opno, family);
	if (strategy <= 0 || strategy >= lengthof(ops))
		return false;
	key_value(((const Const *) k)->consttype, -1, ((const Const *) k)->constvalue, &q->val);
	q->type = v->vartype;
	q->pred = (SiftColPred) {.col = sift_agg_vatt_leaf(v->varattno),.op = ops[strategy],.nvals = 1,.vals = &q->val,.collid = op->inputcollid};
	return true;
}

bool
sift_agg_preagg_compile_qual(const Node *clause, SiftPreaggQual *q)
{
	const Var  *v;
	const bool	negate = is_notclause(clause);

	if (IsA(clause, OpExpr))
		return compare_qual((const OpExpr *) clause, q);
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;

		if (nt->argisrow || (v = path_var((const Node *) nt->arg)) == NULL)
			return false;
		q->type = v->vartype;
		q->pred = (SiftColPred) {.col = sift_agg_vatt_leaf(v->varattno),.op = nt->nulltesttype == IS_NULL ? SIFT_COLOP_ISNULL : SIFT_COLOP_NOTNULL};
		return true;
	}
	v = path_var(negate ? (const Node *) get_notclausearg(clause) : clause);
	if (v == NULL || v->vartype != BOOLOID)
		return false;
	q->val = (SiftColValue) {.v.i = !negate};
	q->type = BOOLOID;
	q->pred = (SiftColPred) {.col = sift_agg_vatt_leaf(v->varattno),.op = SIFT_COLOP_EQ,.nvals = 1,.vals = &q->val};
	return true;
}

/* A test the cube can make on the keys of a dimension */
static bool
pred_on_dim(const SiftColDef *d, const SiftColPred *p, SiftPreaggDimKind kind)
{
	if (!sift_agg_preagg_row_dim(d) || (kind != SIFT_PDIM_DICT32 ? d->store != SIFT_COLS_INT : (d->store != SIFT_COLS_STR || d->type != SIFT_COLT_TEXT)))
		return false;
	if (kind == SIFT_PDIM_NULLFLAG)
		return p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL;
	for (int j = 0; j < p->nvals; j++)
		if (p->vals[j].isnull || p->vals[j].overflow)
			return false;
	switch (p->op)
	{
		case SIFT_COLOP_ISNULL:
		case SIFT_COLOP_NOTNULL:
			return true;
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_NE:
		case SIFT_COLOP_IN:
		case SIFT_COLOP_NOTIN:
			return kind == SIFT_PDIM_INT64 || !sift_f2_collation_undecided(p);
		case SIFT_COLOP_LT:
		case SIFT_COLOP_LE:
		case SIFT_COLOP_GT:
		case SIFT_COLOP_GE:
			return kind == SIFT_PDIM_INT64;
		case SIFT_COLOP_PREFIX:
		case SIFT_COLOP_CONTAINS:
		case SIFT_COLOP_NOTCONTAINS:
		case SIFT_COLOP_SUFFIX:
			return kind == SIFT_PDIM_DICT32 && p->nvals == 1;
		default:
			return false;
	}
}

static int
pred_dim(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftColPred *p)
{
	const int	leaf = sift_f2_offer_leaf(o, p->col);
	const SiftColDef *d = &o->schema->cols[p->col];

	for (int i = 0; i < cd->ndims; i++)
		if (cd->dim_leaf[i] == leaf && pred_on_dim(d, p, cd->dim_kind[i]))
			return i;
	return -1;
}

int
sift_agg_preagg_bind_preds(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb)
{
	int			score = 0;

	for (int k = 0; k < o->npreds; k++)
	{
		pb->pred_dim[k] = pred_dim(o, cd, &o->preds[k]);
		score += pb->pred_dim[k] >= 0 ? 0 : 1000;
	}
	for (int k = 0; k < pb->nquals; k++)
	{
		const SiftPreaggQual *q = &pb->quals[k];
		const SiftColDef *d = &o->schema->cols[q->pred.col];
		const SiftAggCol arg = {.typid = q->type,.jint = sift_int_pair(q->type, q->type)};

		if (!sift_agg_preagg_path_count(&arg, d) || (pb->qual_dim[k] = pred_dim(o, cd, &q->pred)) < 0)
			return -1;
	}
	return score;
}

/* ---- the tests of a granule ---- */

/* Whether the zone of an integer column says that every row of the granule passes the test (its least and greatest, no NULL, no value the column could not hold) */
static bool
zone_all(const SiftColDef *d, const SiftColPred *p, const SiftZone *z, bool exceptions)
{
	if (z == NULL || exceptions || !sift_agg_preagg_row_dim(d) || sift_col_def_has_kinds(d) || d->store != SIFT_COLS_INT || z->nnull != 0 ||
		(z->flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO | SIFT_ZONE_PROMO_EXC | SIFT_ZONE_FLOAT | SIFT_ZONE_HAS_NAN)) != 0)
		return false;
	for (int j = 0; j < p->nvals; j++)
		if (p->vals[j].isnull)
			return false;
	switch (p->op)
	{
		case SIFT_COLOP_EQ:
			return z->min == z->max && z->min == p->vals[0].v.i;
		case SIFT_COLOP_NE:
			return p->vals[0].v.i < z->min || p->vals[0].v.i > z->max;
		case SIFT_COLOP_LT:
			return z->max < p->vals[0].v.i;
		case SIFT_COLOP_LE:
			return z->max <= p->vals[0].v.i;
		case SIFT_COLOP_GT:
			return z->min > p->vals[0].v.i;
		case SIFT_COLOP_GE:
			return z->min >= p->vals[0].v.i;
		case SIFT_COLOP_IN:
			for (int j = 0; z->min == z->max && j < p->nvals; j++)
				if (p->vals[j].v.i == z->min)
					return true;
			return false;
		default:
			return false;
	}
}

bool
sift_agg_preagg_leaf_exact(const PartBind *pb, const SiftF2GranOffer *o, int leaf, const SiftGranuleHeader **hdr)
{
	const int	phys = sift_f2_offer_leaf(o, leaf);

	if (!sift_col_def_has_kinds(&o->schema->cols[leaf]) || !sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys))
		return true;
	if (*hdr == NULL)
	{
		SiftLazyGranule lg;

		sift_lazy_granule_open_desc(o->rel, o->part, o->g, o->gd, &lg);
		*hdr = sift_granule_open_part(o->rel, o->part, lg.rec, lg.gd.data_len, &lg.gd).hdr;
	}
	return !((*hdr)->chunks[phys + 1].flags & SIFT_CHUNK_HAS_OVERFLOW);
}

/* Every predicate is one the cube tests on its keys or one the granule's zones or skipping indexes found true of every row */
bool
sift_agg_preagg_preds_answerable(const PartBind *pb, const SiftF2GranOffer *o)
{
	for (int k = 0; k < o->npreds; k++)
		if (pb->pred_dim[k] < 0 && !o->decided[k] && !zone_all(&o->schema->cols[o->preds[k].col], &o->preds[k], o->zones[k], o->exceptions[k]))
			return false;
	return true;
}

static bool
int_pred(SiftPredSet *ps, const SiftColPred *p, int64 x)
{
	switch (p->op)
	{
		case SIFT_COLOP_EQ:
			return x == p->vals[0].v.i;
		case SIFT_COLOP_NE:
			return x != p->vals[0].v.i;
		case SIFT_COLOP_LT:
			return x < p->vals[0].v.i;
		case SIFT_COLOP_LE:
			return x <= p->vals[0].v.i;
		case SIFT_COLOP_GT:
			return x > p->vals[0].v.i;
		case SIFT_COLOP_GE:
			return x >= p->vals[0].v.i;
		default:
			return sift_f2_in_i64(ps, p, x) == (p->op == SIFT_COLOP_IN);
	}
}

static bool
dim_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int d, const SiftColPred *p, SiftPredSet *ps)
{
	const bool	null = cd->dim_kind[d] == SIFT_PDIM_NULLFLAG ? grp->keys[d] == 0 : (grp->dim_null_mask >> d) & 1;
	const SiftGranuleDict *dict = &pb->dict[d].d;
	uint32		code,
				off;

	if (p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL)
		return null == (p->op == SIFT_COLOP_ISNULL);
	if (null)
		return false;
	if (cd->dim_kind[d] == SIFT_PDIM_INT64)
		return int_pred(ps, p, grp->keys[d]);
	code = sift_granule_dict_code(grp->keys[d], dict);
	off = dict->off[code];
	return sift_f2_str_pred_in(ps, p, dict->bytes + off, dict->off[code + 1] - off);
}

bool
sift_agg_preagg_cell_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp)
{
	for (int k = 0; k < o->npreds; k++)
		if (pb->pred_dim[k] >= 0 && !o->decided[k] && !dim_passes(pb, cd, grp, pb->pred_dim[k], &o->preds[k], &o->psets[k]))
			return false;
	for (int k = 0; k < pb->nquals; k++)
		if (!dim_passes(pb, cd, grp, pb->qual_dim[k], &pb->quals[k].pred, NULL))
			return false;
	return true;
}
