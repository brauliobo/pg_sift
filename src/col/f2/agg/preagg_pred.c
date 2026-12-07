/*
 * col/f2/agg/preagg_pred.c - scan predicates and exact JSONB batch quals on cube dimensions.
 */
/* check-memory: allow-allocs a header of one granule and the constants of one statement */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"

#include "agg/plan/int.h"
#include "agg/qual/bqual.h"
#include "agg/qual/qual.h"
#include "col/am/preds.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"
#include "table/f2/col_delta/col_delta.h"

#define PREAGG_QUAL_MAX_LEAVES 32

static const Var *
unwrap_var(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n != NULL && IsA(n, Var) ? (const Var *) n : NULL;
}

static bool
plain_var_ok(const Var *v)
{
	if (v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0 || v->varattno <= 0)
		return false;
	switch (v->vartype)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case BOOLOID:
		case TEXTOID:
		case VARCHAROID:
			return true;
		default:
			return false;
	}
}

static const Var *
qual_var(const Node *n, int *attno, bool *is_jint)
{
	const Var  *v = unwrap_var(n);
	int			base;

	*attno = 0;
	*is_jint = false;
	if (v == NULL || v->varlevelsup != 0)
		return NULL;
	if (!sift_agg_vatt_is_json(v->varattno))
	{
		if (!plain_var_ok(v))
			return NULL;
		*attno = v->varattno;
		return v;
	}
	if (sift_agg_vatt_is_member(v->varattno))
		return NULL;
	base = v->varattno - sift_agg_vatt_leaf(v->varattno);
	if (base == SIFT_AGG_JTEXT_VATT && v->vartype == TEXTOID)
		return v;
	if (base == SIFT_AGG_JB_VATT && v->vartype == BOOLOID)
		return v;
	if (base == SIFT_AGG_JINT_VATT && sift_int_pair(v->vartype, v->vartype))
	{
		*is_jint = true;
		return v;
	}
	return NULL;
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
	int			attno;
	bool		is_jint;

	if (list_length(op->args) != 2)
		return false;
	v = qual_var(linitial(op->args), &attno, &is_jint);
	k = lsecond(op->args);
	if (v == NULL)
	{
		v = qual_var(k, &attno, &is_jint);
		k = linitial(op->args);
		opno = get_commutator(opno);
	}
	if (v == NULL || !OidIsValid(opno) || !IsA(k, Const) || ((const Const *) k)->constisnull ||
		(((const Const *) k)->consttype != v->vartype && !sift_int_pair(v->vartype, ((const Const *) k)->consttype) &&
		 !(sift_agg_class(v->vartype) == SAGG_C_TEXT && sift_agg_class(((const Const *) k)->consttype) == SAGG_C_TEXT)))
		return false;
	family = get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID));
	strategy = get_op_opfamily_strategy(opno, family);
	if (strategy == 0)
		strategy = sift_agg_qual_private_strategy(opno, family);
	if (strategy <= 0 || strategy >= lengthof(ops))
		return false;
	key_value(((const Const *) k)->consttype, -1, ((const Const *) k)->constvalue, &q->val);
	q->type = v->vartype;
	q->attno = attno;
	q->is_jint = is_jint;
	q->pred = (SiftColPred) {.col = attno > 0 ? 0 : sift_agg_vatt_leaf(v->varattno),.op = ops[strategy],.nvals = 1,.vals = &q->val,.collid = op->inputcollid};
	return true;
}

static bool
in_list_qual(const ScalarArrayOpExpr *sa, SiftPreaggQual *q)
{
	const Var  *v;
	const Const *c;
	Oid			elem_type,
				family;
	int16		len;
	bool		byval;
	char		align;
	Datum	   *elems;
	bool	   *nulls;
	int			n,
				nv = 0,
				attno;
	bool		is_jint;

	if (!sa->useOr || list_length(sa->args) != 2)
		return false;
	v = qual_var(linitial(sa->args), &attno, &is_jint);
	c = (const Const *) lsecond(sa->args);
	if (v == NULL || !IsA(c, Const) || c->constisnull)
		return false;
	elem_type = get_element_type(c->consttype);
	if (!OidIsValid(elem_type) || (elem_type != v->vartype && !sift_int_pair(v->vartype, elem_type) &&
								   !(sift_agg_class(v->vartype) == SAGG_C_TEXT && sift_agg_class(elem_type) == SAGG_C_TEXT)))
		return false;
	family = get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID));
	if (get_op_opfamily_strategy(sa->opno, family) != BTEqualStrategyNumber)
		return false;
	get_typlenbyvalalign(elem_type, &len, &byval, &align);
	deconstruct_array(DatumGetArrayTypeP(c->constvalue), elem_type, len, byval, align, &elems, &nulls, &n);
	q->vals = palloc0(Max(n, 1) * sizeof(SiftColValue));
	for (int i = 0; i < n; i++)
	{
		if (nulls[i])
			continue;
		key_value(elem_type, -1, elems[i], &q->vals[nv]);
		if (sift_agg_class(elem_type) == SAGG_C_TEXT && q->vals[nv].len > 0)
			q->vals[nv].v.s = memcpy(palloc(q->vals[nv].len), q->vals[nv].v.s, q->vals[nv].len);
		nv++;
	}
	pfree(elems);
	pfree(nulls);
	q->type = v->vartype;
	q->attno = attno;
	q->is_jint = is_jint;
	q->pred = (SiftColPred) {.col = attno > 0 ? 0 : sift_agg_vatt_leaf(v->varattno),.op = SIFT_COLOP_IN,.nvals = nv,.vals = q->vals,.collid = sa->inputcollid};
	return true;
}

static bool
compile_node(const Node *clause, SiftPreaggQual *q, int *nleaves)
{
	const Var  *v;
	const bool	negate = is_notclause(clause);
	int			attno;
	bool		is_jint;

	*q = (SiftPreaggQual) {0};
	if (is_orclause(clause) || is_andclause(clause))
	{
		const BoolExpr *be = (const BoolExpr *) clause;

		if (be->args == NIL)
			return false;
		q->kind = be->boolop == OR_EXPR ? PQ_OR : PQ_AND;
		q->nkids = list_length(be->args);
		q->kids = palloc0(q->nkids * sizeof(SiftPreaggQual));
		foreach_ptr(Node, arg, be->args)
			if (!compile_node(arg, &q->kids[foreach_current_index(arg)], nleaves))
				return false;
		return true;
	}
	if (*nleaves >= PREAGG_QUAL_MAX_LEAVES)
		return false;
	q->kind = PQ_PRED;
	q->leaf_id = *nleaves;
	if (IsA(clause, OpExpr))
	{
		if (!compare_qual((const OpExpr *) clause, q))
			return false;
		(*nleaves)++;
		return true;
	}
	if (IsA(clause, ScalarArrayOpExpr))
	{
		if (!in_list_qual((const ScalarArrayOpExpr *) clause, q))
			return false;
		(*nleaves)++;
		return true;
	}
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;

		if (nt->argisrow || (v = qual_var((const Node *) nt->arg, &attno, &is_jint)) == NULL)
			return false;
		q->type = v->vartype;
		q->attno = attno;
		q->is_jint = is_jint;
		q->pred = (SiftColPred) {.col = attno > 0 ? 0 : sift_agg_vatt_leaf(v->varattno),.op = nt->nulltesttype == IS_NULL ? SIFT_COLOP_ISNULL : SIFT_COLOP_NOTNULL};
		(*nleaves)++;
		return true;
	}
	v = qual_var(negate ? (const Node *) get_notclausearg(clause) : clause, &attno, &is_jint);
	if (v == NULL || v->vartype != BOOLOID)
		return false;
	q->val = (SiftColValue) {.v.i = !negate};
	q->type = BOOLOID;
	q->attno = attno;
	q->is_jint = is_jint;
	q->pred = (SiftColPred) {.col = attno > 0 ? 0 : sift_agg_vatt_leaf(v->varattno),.op = SIFT_COLOP_EQ,.nvals = 1,.vals = &q->val};
	(*nleaves)++;
	return true;
}

bool
sift_agg_preagg_compile_qual(const Node *clause, SiftPreaggQual *q, int *nleaves)
{
	return compile_node(clause, q, nleaves);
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
pred_dim(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftColPred *p, int col)
{
	const int	leaf = sift_f2_offer_leaf(o, col);
	const SiftColDef *d = &o->schema->cols[col];

	for (int i = 0; i < cd->ndims; i++)
		if (cd->dim_leaf[i] == leaf && pred_on_dim(d, p, cd->dim_kind[i]))
			return i;
	return -1;
}

static int
qual_col(const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggQual *q)
{
	int			attno = q->attno;

	if (attno <= 0)
		return q->pred.col >= 0 && q->pred.col < o->schema->ncols ? q->pred.col : -1;
	if (o->rel->rd_index != NULL)
	{
		int			found = -1;

		for (int i = 0; i < o->rel->rd_index->indnatts; i++)
			if (o->rel->rd_index->indkey.values[i] == attno)
			{
				found = i + 1;
				break;
			}
		if (found < 0)
			return -1;
		attno = found;
	}
	else if (attno > RelationGetDescr(o->rel)->natts)
		return -1;
	return pb->first[attno] >= 0 && pb->first[attno] < o->schema->ncols ? pb->first[attno] : -1;
}

static bool
bind_qual_node(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb, const SiftPreaggQual *q)
{
	if (q->kind == PQ_PRED)
	{
		const int	col = qual_col(pb, o, q);
		const SiftColDef *d = col >= 0 ? &o->schema->cols[col] : NULL;
		int			dim;

		if (d == NULL)
			return false;
		if (q->attno <= 0)
		{
			const SiftAggCol arg = {.typid = q->type,.jint = q->is_jint};

			if (!sift_agg_preagg_path_count(&arg, d))
				return false;
		}
		else if (!sift_agg_preagg_row_dim(d) || (sift_agg_class(q->type) == SAGG_C_TEXT ? d->type != SIFT_COLT_TEXT : d->store != SIFT_COLS_INT))
			return false;
		dim = pred_dim(o, cd, &q->pred, col);
		pb->qual_dim[q->leaf_id] = dim;
		return dim >= 0;
	}
	for (int i = 0; i < q->nkids; i++)
		if (!bind_qual_node(o, cd, pb, &q->kids[i]))
			return false;
	return true;
}

int
sift_agg_preagg_bind_preds(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb)
{
	int			score = 0;

	for (int k = 0; k < o->npreds; k++)
	{
		pb->pred_dim[k] = pred_dim(o, cd, &o->preds[k], o->preds[k].col);
		score += pb->pred_dim[k] >= 0 ? 0 : 1000;
	}
	for (int k = 0; k < pb->nquals; k++)
		if (!bind_qual_node(o, cd, pb, &pb->quals[k]))
			return -1;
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

static bool
qual_exact_node(const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggQual *q, const SiftGranuleHeader **hdr)
{
	if (q->kind == PQ_PRED)
		return sift_agg_preagg_leaf_exact(pb, o, qual_col(pb, o, q), hdr);
	for (int i = 0; i < q->nkids; i++)
		if (!qual_exact_node(pb, o, &q->kids[i], hdr))
			return false;
	return true;
}

bool
sift_agg_preagg_quals_exact(const PartBind *pb, const SiftF2GranOffer *o, const SiftGranuleHeader **hdr)
{
	for (int k = 0; k < pb->nquals; k++)
		if (!qual_exact_node(pb, o, &pb->quals[k], hdr))
			return false;
	return true;
}

static bool
qual_patched_node(const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggQual *q)
{
	if (q->kind == PQ_PRED)
	{
		const int	leaf = qual_col(pb, o, q);

		return o->patch != NULL && leaf >= 0 && (o->patch_attno == NULL || (o->patch->attnum_bloom & sift_cd_att_bit(o->patch_attno[leaf])) != 0);
	}
	for (int i = 0; i < q->nkids; i++)
		if (qual_patched_node(pb, o, &q->kids[i]))
			return true;
	return false;
}

bool
sift_agg_preagg_quals_patched(const PartBind *pb, const SiftF2GranOffer *o)
{
	for (int k = 0; k < pb->nquals; k++)
		if (qual_patched_node(pb, o, &pb->quals[k]))
			return false;
	return true;
}

static bool
qual_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, const SiftPreaggQual *q)
{
	if (q->kind == PQ_PRED)
		return dim_passes(pb, cd, grp, pb->qual_dim[q->leaf_id], &q->pred, NULL);
	if (q->kind == PQ_AND)
	{
		for (int i = 0; i < q->nkids; i++)
			if (!qual_passes(pb, cd, grp, &q->kids[i]))
				return false;
		return true;
	}
	for (int i = 0; i < q->nkids; i++)
		if (qual_passes(pb, cd, grp, &q->kids[i]))
			return true;
	return false;
}

bool
sift_agg_preagg_cell_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp)
{
	for (int k = 0; k < o->npreds; k++)
		if (pb->pred_dim[k] >= 0 && !o->decided[k] && !dim_passes(pb, cd, grp, pb->pred_dim[k], &o->preds[k], &o->psets[k]))
			return false;
	for (int k = 0; k < pb->nquals; k++)
		if (!qual_passes(pb, cd, grp, &pb->quals[k]))
			return false;
	return true;
}
