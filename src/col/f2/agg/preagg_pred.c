/*
 * col/f2/agg/preagg_pred.c - scan predicates and exact JSONB batch quals on cube dimensions.
 */
/* check-memory: allow-allocs a header of one granule and the constants of one statement */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"
#include "core/opclass.h"

#include "agg/plan/int.h"
#include "agg/qual/bqual.h"
#include "agg/qual/qual.h"
#include "agg/star/star.h"
#include "agg/unnest/cells.h"
#include "col/am/preds.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/point_dir.h"
#include "col/f2/pred/pred.h"
#include "core/limits.h"
#include "core/steps.h"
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
	family = sift_default_btree_opfamily(v->vartype);
	if (!OidIsValid(family))
		return false;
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
	const ArrayType *arr;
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

	if (list_length(sa->args) != 2)
		return false;
	v = qual_var(linitial(sa->args), &attno, &is_jint);
	c = (const Const *) lsecond(sa->args);
	if (v == NULL || !IsA(c, Const) || c->constisnull)
		return false;
	elem_type = get_element_type(c->consttype);
	if (!OidIsValid(elem_type) || (elem_type != v->vartype && !sift_int_pair(v->vartype, elem_type) &&
								   !(sift_agg_class(v->vartype) == SAGG_C_TEXT && sift_agg_class(elem_type) == SAGG_C_TEXT)))
		return false;
	family = lookup_type_cache(v->vartype, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
	if (!OidIsValid(family))
		return false;
	if (sa->useOr ? get_op_opfamily_strategy(sa->opno, family) != BTEqualStrategyNumber :
		sift_agg_qual_private_strategy(sa->opno, family) != COL_STRAT_NE)
		return false;
	arr = DatumGetArrayTypeP(c->constvalue);
	if (!sa->useOr &&
		(ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr)) > sift_limit(point_values, SIFT_POINT_MAX_VALUES) ||
		 array_contains_nulls((ArrayType *) arr)))
		return false;
	get_typlenbyvalalign(elem_type, &len, &byval, &align);
	deconstruct_array((ArrayType *) arr, elem_type, len, byval, align, &elems, &nulls, &n);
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
	q->pred = (SiftColPred) {.col = attno > 0 ? 0 : sift_agg_vatt_leaf(v->varattno),.op = sa->useOr ? SIFT_COLOP_IN : SIFT_COLOP_NOTIN,.nvals = nv,.vals = q->vals,.collid = sa->inputcollid};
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
		if (compare_qual((const OpExpr *) clause, q))
		{
			(*nleaves)++;
			return true;
		}
		return sift_agg_preagg_time_bound_qual(clause, q, nleaves);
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

static int
pred_dim(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftColPred *p, int col)
{
	const int	leaf = sift_f2_offer_leaf(o, col);
	const SiftColDef *d = &o->schema->cols[col];

	for (int i = 0; i < cd->ndims; i++)
		if (cd->dim_leaf[i] == leaf && sift_agg_preagg_pred_on_dim(d, p, cd->dim_kind[i]))
			return i;
	return -1;
}

int
sift_agg_preagg_qual_col(const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggQual *q)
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
		const int	col = sift_agg_preagg_qual_col(pb, o, q);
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

/* Whether the zone of a numeric/integer/float column says that every row of the granule passes the test */
static bool
zone_all(const SiftColDef *d, const SiftColPred *p, const SiftZone *z, bool exceptions)
{
	if (z == NULL || exceptions || !sift_agg_preagg_row_dim(d) || sift_col_def_has_kinds(d) || z->nnull != 0)
		return false;
	for (int j = 0; j < p->nvals; j++)
		if (p->vals[j].isnull || p->vals[j].overflow)
			return false;
	if (d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8)
	{
		double		c;

		if (!(z->flags & SIFT_ZONE_FLOAT) ||
			(z->flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO | SIFT_ZONE_PROMO_EXC | SIFT_ZONE_HAS_NAN)) != 0 ||
			p->nvals != 1 || isnan(p->vals[0].v.f))
			return false;
		c = p->vals[0].v.f;
		switch (p->op)
		{
			case SIFT_COLOP_EQ:
				return z->fmin == z->fmax && z->fmin == c;
			case SIFT_COLOP_NE:
				return c < z->fmin || c > z->fmax;
			case SIFT_COLOP_LT:
				return z->fmax < c;
			case SIFT_COLOP_LE:
				return z->fmax <= c;
			case SIFT_COLOP_GT:
				return z->fmin > c;
			case SIFT_COLOP_GE:
				return z->fmin >= c;
			default:
				return false;
		}
	}
	if (d->store != SIFT_COLS_INT ||
		(z->flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO | SIFT_ZONE_PROMO_EXC | SIFT_ZONE_FLOAT | SIFT_ZONE_HAS_NAN)) != 0)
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
		case SIFT_COLOP_NOTIN:
			for (int j = 0; j < p->nvals; j++)
				if (p->vals[j].v.i >= z->min && p->vals[j].v.i <= z->max)
					return false;
			return p->nvals > 0;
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
		if (pb->pred_dim[k] < 0 && (o->decided == NULL ||
			(!o->decided[k] && !zone_all(&o->schema->cols[o->preds[k].col], &o->preds[k], o->zones[k], o->exceptions[k]))))
			return false;
	return true;
}

static bool
qual_exact_node(const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggQual *q, const SiftGranuleHeader **hdr)
{
	if (q->kind == PQ_PRED)
		return sift_agg_preagg_leaf_exact(pb, o, sift_agg_preagg_qual_col(pb, o, q), hdr);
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
		const int	leaf = sift_agg_preagg_qual_col(pb, o, q);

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
		return sift_agg_preagg_dim_passes(cd, pb->dict, grp, pb->qual_dim[q->leaf_id], &q->pred, NULL);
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
		if (pb->pred_dim[k] >= 0 && (o->decided == NULL || !o->decided[k]) && !sift_agg_preagg_dim_passes(cd, pb->dict, grp, pb->pred_dim[k], &o->preds[k], &o->psets[k]))
			return false;
	for (int k = 0; k < pb->nquals; k++)
		if (!qual_passes(pb, cd, grp, &pb->quals[k]))
			return false;
	return true;
}

/* ---- OR-of-ANDs date/time vqual compilation & interval evaluation ---- */

typedef struct VqSpan
{
	int64		lo;
	int64		hi;
} VqSpan;

static int
vq_span_cmp(const void *a, const void *b)
{
	const VqSpan *x = a,
			   *y = b;

	if (x->lo != y->lo)
		return x->lo < y->lo ? -1 : 1;
	return x->hi < y->hi ? -1 : x->hi > y->hi;
}

static bool
vq_arm_span(const SiftPreaggQual *arm, int *attno, Oid *vartype, VqSpan *out)
{
	const int	n = arm->kind == PQ_AND ? arm->nkids : 1;
	const SiftPreaggQual *kids = arm->kind == PQ_AND ? arm->kids : arm;

	*out = (VqSpan) {.lo = PG_INT64_MIN,.hi = PG_INT64_MAX};
	for (int i = 0; i < n; i++)
	{
		const SiftPreaggQual *p = &kids[i];
		int64		k;

		if (p->kind != PQ_PRED || p->attno <= 0)
			return false;
		if (p->type != DATEOID && p->type != TIMESTAMPOID && p->type != TIMESTAMPTZOID)
			return false;
		if (*attno == 0)
		{
			*attno = p->attno;
			*vartype = p->type;
		}
		else if (*attno != p->attno || *vartype != p->type)
			return false;
		if (p->pred.nvals != 1 || p->pred.vals[0].isnull || p->pred.vals[0].overflow)
			return false;
		k = p->pred.vals[0].v.i;
		if (p->type == DATEOID ? (k < SIFT_PAG_MONTH_DAY_MIN || k > SIFT_PAG_MONTH_DAY_MAX) : TIMESTAMP_NOT_FINITE(k))
			return false;
		switch (p->pred.op)
		{
			case SIFT_COLOP_GE:
				out->lo = Max(out->lo, k);
				break;
			case SIFT_COLOP_GT:
				if (k == PG_INT64_MAX)
					out->lo = 1, out->hi = 0;
				else
					out->lo = Max(out->lo, k + 1);
				break;
			case SIFT_COLOP_LE:
				out->hi = Min(out->hi, k);
				break;
			case SIFT_COLOP_LT:
				if (k == PG_INT64_MIN)
					out->lo = 1, out->hi = 0;
				else
					out->hi = Min(out->hi, k - 1);
				break;
			case SIFT_COLOP_EQ:
				out->lo = Max(out->lo, k);
				out->hi = Min(out->hi, k);
				break;
			default:
				return false;
		}
	}
	return true;
}

static int
vq_merge_spans(VqSpan *sp, int n)
{
	int			out = 0;

	if (n <= 0)
		return 0;
	qsort(sp, n, sizeof(VqSpan), vq_span_cmp);
	for (int i = 0; i < n; i++)
	{
		if (out == 0 || (sp[out - 1].hi < PG_INT64_MAX && sp[i].lo > sp[out - 1].hi + 1))
			sp[out++] = sp[i];
		else
			sp[out - 1].hi = Max(sp[out - 1].hi, sp[i].hi);
	}
	return out;
}

static int
vq_find_leaf(const SiftF2GranOffer *o, int attno, int *col_out)
{
	int			idx_att = attno;

	if (col_out != NULL)
		*col_out = -1;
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
		idx_att = found;
	}
	{
		SIFT_FIXED_WALK(col_w, o->schema->ncols);
		for (int c = 0; c < o->schema->ncols; c++)
		{
			const SiftColDef *d = &o->schema->cols[c];

			SIFT_WALK_STEP(col_w);
			if (d->attno == idx_att && d->parent < 0 && d->lane == 0 && d->kind == SIFT_COLK_SCALAR &&
				(d->path == NULL || d->path[0] == '\0') && sift_agg_preagg_row_dim(d))
			{
				if (col_out != NULL)
					*col_out = c;
				return sift_f2_offer_leaf(o, c);
			}
		}
	}
	return -1;
}

static bool
vq_compile_span_clause(const Node *clause, SiftPreaggVqual *vq, int *span_clauses)
{
	SiftPreaggQual pq;
	int			nleaves = 0;
	const SiftPreaggQual *arms;
	int			narms;
	VqSpan		sp[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			nsp = 0;

	if (!sift_agg_preagg_compile_qual(clause, &pq, &nleaves))
		return false;
	narms = pq.kind == PQ_OR ? pq.nkids : 1;
	arms = pq.kind == PQ_OR ? pq.kids : &pq;
	if (narms > SIFT_PREAGG_VQUAL_MAX_SPANS)
		return false;
	for (int i = 0; i < narms; i++)
	{
		VqSpan		s;

		if (!vq_arm_span(&arms[i], &vq->attno, &vq->vartype, &s))
			return false;
		if (s.lo <= s.hi && nsp < SIFT_PREAGG_VQUAL_MAX_SPANS)
			sp[nsp++] = s;
	}
	nsp = vq_merge_spans(sp, nsp);
	if ((*span_clauses)++ == 0)
	{
		vq->nspans = nsp;
		for (int i = 0; i < nsp; i++)
		{
			vq->lo[i] = sp[i].lo;
			vq->hi[i] = sp[i].hi;
		}
		return true;
	}
	{
		VqSpan		isect[SIFT_PREAGG_VQUAL_MAX_SPANS];
		int			ni = 0;
		int			a = 0,
					b = 0;

		while (a < vq->nspans && b < nsp)
		{
			const int64 lo = Max(vq->lo[a], sp[b].lo);
			const int64 hi = Min(vq->hi[a], sp[b].hi);

			if (lo <= hi)
			{
				if (ni >= SIFT_PREAGG_VQUAL_MAX_SPANS)
					return false;
				isect[ni++] = (VqSpan) {lo, hi};
			}
			if (vq->hi[a] < sp[b].hi)
				a++;
			else
				b++;
		}
		vq->nspans = vq_merge_spans(isect, ni);
		for (int i = 0; i < vq->nspans; i++)
		{
			vq->lo[i] = isect[i].lo;
			vq->hi[i] = isect[i].hi;
		}
	}
	return true;
}

SiftPreaggVqual *
sift_agg_preagg_vqual_compile(const SiftAggSpec *spec, const SiftF2GranOffer *o)
{
	SiftPreaggVqual *vq;
	int			absent;
	int			span_clauses = 0;

	if (spec->vqual_prune_n != list_length(spec->vqual))
		return NULL;
	vq = palloc0(sizeof(SiftPreaggVqual));
	absent = spec->naggs == 0 && list_length(spec->vqual) == 1 ?
		sift_agg_cells_vqual_absent_leaf(linitial(spec->vqual)) : -1;
	if (spec->vqual == NIL)
	{
		vq->always_true = true;
		return vq;
	}
	if (absent >= 0)
	{
		vq->leaf = sift_f2_offer_leaf(o, absent);
		vq->key_absent = true;
		return vq->leaf >= 0 ? vq : NULL;
	}
	{
		SIFT_LINEAR_WALK(vq_w, list_length(spec->vqual));
		foreach_ptr(Node, clause, spec->vqual)
		{
			SIFT_WALK_STEP(vq_w);
			if (IsA(clause, ScalarArrayOpExpr) && !((const ScalarArrayOpExpr *) clause)->useOr)
			{
				SiftPreaggQual pq;
				int			col = -1;
				const SiftColDef *d;

				if (vq->nexcl >= SIFT_PREAGG_VQUAL_MAX_SPANS ||
					!in_list_qual((const ScalarArrayOpExpr *) clause, &pq) || pq.attno <= 0 ||
					vq_find_leaf(o, pq.attno, &col) < 0 || col < 0)
					return NULL;
				d = &o->schema->cols[col];
				if (sift_agg_class(pq.type) == SAGG_C_TEXT ? d->type != SIFT_COLT_TEXT : d->store != SIFT_COLS_INT)
					return NULL;
				pq.pred.col = col;
				vq->excl[vq->nexcl++] = pq.pred;
				continue;
			}
			{
				const Var  *dv = sift_agg_cells_vqual_dict_var(clause);

				if (dv != NULL)
				{
					int			col = -1;
					const SiftColDef *d;

					if (vq->ndpred >= SIFT_PREAGG_VQUAL_MAX_SPANS ||
						vq_find_leaf(o, dv->varattno, &col) < 0 || col < 0)
						return NULL;
					d = &o->schema->cols[col];
					if (d->type != SIFT_COLT_TEXT)
						return NULL;
					vq->dpred[vq->ndpred++] = (SiftPreaggDictPred) {
						.expr = clause,
						.attno = dv->varattno,
						.vartype = dv->vartype,
						.typmod = dv->vartypmod,
						.collid = dv->varcollid,
						.col = col
					};
					continue;
				}
			}
			if (!vq_compile_span_clause(clause, vq, &span_clauses))
				return NULL;
		}
	}
	if (span_clauses == 0)
	{
		vq->always_true = true;
		return vq;
	}
	if (vq->attno <= 0 || (vq->leaf = vq_find_leaf(o, vq->attno, NULL)) < 0)
		return NULL;
	return vq;
}

bool
sift_agg_preagg_vqual_implied(const SiftPreaggVqual *vq, const struct SiftStarDim *dim, int range_leaf)
{
	if (vq == NULL)
		return false;
	if (vq->always_true)
		return true;
	if (vq->key_absent || vq->leaf != range_leaf)
		return false;
	for (uint32 r = 0; r < dim->nrng; r++)
	{
		int64		lo = dim->rng_lo[r],
					hi = dim->rng_hi[r];
		bool		covered = false;

		if (!dim->shape.lo_inc)
		{
			if (lo == PG_INT64_MAX)
				continue;
			lo++;
		}
		if (!dim->shape.hi_inc)
		{
			if (hi == PG_INT64_MIN)
				continue;
			hi--;
		}
		if (lo > hi)
			continue;
		for (int i = 0; i < vq->nspans; i++)
			if (vq->lo[i] <= lo && hi <= vq->hi[i])
			{
				covered = true;
				break;
			}
		if (!covered)
			return false;
	}
	return true;
}

static ZoneVerdict
vq_interval_verdict(const SiftPreaggVqual *vq, int64 lo, int64 hi, bool nonnull)
{
	bool		any = false;

	for (int i = 0; i < vq->nspans; i++)
	{
		if (nonnull && vq->lo[i] <= lo && hi <= vq->hi[i])
			return Z_ALL;
		if (hi >= vq->lo[i] && lo <= vq->hi[i])
			any = true;
	}
	return any ? Z_MAYBE : Z_NONE;
}

bool
sift_agg_preagg_map_vqual_bind(SiftPreaggElemBind *eb, const SiftAggSpec *spec, const SiftF2GranOffer *o,
							   const struct SiftStarDim *rdim, int range_leaf, int npred,
							   const List *vqual_exact, MemoryContext pcx)
{
	List	   *absent = NIL;
	List	   *ranges = NIL;
	SiftAggSpec *range_spec;
	bool		skipped = false;
	bool		ok;

	if (spec->vqual == NIL)
		return sift_agg_preagg_elem_bind_init(eb, spec, o, rdim, range_leaf, npred);
	if (spec->vqual_prune_n != list_length(spec->vqual))
		return false;
	SIFT_LINEAR_WALK(vqual_w, list_length(spec->vqual));
	foreach_ptr(Node, clause, spec->vqual)
	{
		const int	logical = spec->naggs == 0 ? sift_agg_cells_vqual_absent_leaf(clause) : -1;

		SIFT_WALK_STEP(vqual_w);
		if (list_member_ptr(vqual_exact, clause))
			skipped = true;
		else if (logical < 0)
			ranges = lappend(ranges, clause);
		else
		{
			const int	leaf = sift_f2_offer_leaf(o, logical);

			if (leaf < 0)
				return false;
			absent = lappend(absent, (void *) sift_agg_preagg_read_zones(o, pcx, leaf));
		}
	}
	if (!skipped && absent == NIL)
		return sift_agg_preagg_elem_bind_init(eb, spec, o, rdim, range_leaf, npred);
	range_spec = palloc(sizeof(*range_spec));
	*range_spec = *spec;
	range_spec->vqual = ranges;
	range_spec->vqual_prune_n = list_length(ranges);
	ok = sift_agg_preagg_elem_bind_init(eb, range_spec, o, rdim, range_leaf, npred);
	pfree(range_spec);
	if (ok && absent != NIL)
		eb->vq->absent_zones = absent;
	return ok;
}

static ZoneVerdict
vq_absent_zone(const SiftZone *z)
{
	if (z == NULL || !(z->flags & SIFT_ZONE_KEY_EXACT))
		return Z_MAYBE;
	return (z->flags & SIFT_ZONE_KEY_ALL_ABSENT) ? Z_ALL : (z->flags & SIFT_ZONE_KEY_ALL_PRESENT) ? Z_NONE : Z_MAYBE;
}

ZoneVerdict
sift_agg_preagg_vqual_absence(const SiftPreaggVqual *vq, const SiftF2GranOffer *o)
{
	ZoneVerdict verdict = Z_ALL;

	if (o->gd == NULL)
		return vq->absent_zones != NIL ? Z_MAYBE : Z_ALL;
	foreach_ptr(const SiftZone, zones, vq->absent_zones)
	{
		const ZoneVerdict zv = vq_absent_zone(zones != NULL ? &zones[o->g] : NULL);

		if (zv == Z_NONE)
			return Z_NONE;
		if (zv == Z_MAYBE)
			verdict = Z_MAYBE;
	}
	return verdict;
}

ZoneVerdict
sift_agg_preagg_vqual_zone(const SiftPreaggVqual *vq, const SiftZone *z, uint16 nrows, bool exc)
{
	if (vq == NULL)
		return Z_MAYBE;
	if (vq->always_true)
		return Z_ALL;
	if (z == NULL || exc)
		return Z_MAYBE;
	if (vq->key_absent)
		return vq_absent_zone(z);
	if (z->flags & SIFT_ZONE_NONE)
		return Z_NONE;
	if (!sift_zone_has_int_range(z) || (z->flags & (SIFT_ZONE_PROMO | SIFT_ZONE_PROMO_EXC | SIFT_ZONE_FLOAT | SIFT_ZONE_HAS_NAN)))
		return Z_MAYBE;
	(void) nrows;
	return vq_interval_verdict(vq, z->min, z->max, z->nnull == 0);
}

ZoneVerdict
sift_agg_preagg_vqual_month(const SiftPreaggVqual *vq, int32 month_id)
{
	int64		lo,
				hi;

	if (vq == NULL)
		return Z_MAYBE;
	if (vq->always_true)
		return Z_ALL;
	if (vq->vartype != DATEOID)
		return Z_MAYBE;
	lo = sift_pag_month_first_day(month_id);
	hi = (int64) sift_pag_month_first_day(month_id + 1) - 1;
	return vq_interval_verdict(vq, lo, hi, true);
}

typedef struct DictPredParamCtx
{
	AttrNumber	attno;
	Oid			vartype;
	int32		typmod;
	Oid			collid;
} DictPredParamCtx;

static Node *
dpred_var_to_param_mutator(Node *node, void *context)
{
	const DictPredParamCtx *ctx = (const DictPredParamCtx *) context;

	if (node == NULL)
		return NULL;
	if (IsA(node, Var))
	{
		const Var  *v = (const Var *) node;

		if (v->varattno == ctx->attno && v->varlevelsup == 0)
		{
			Param	   *p = makeNode(Param);

			p->paramkind = PARAM_EXTERN;
			p->paramid = 1;
			p->paramtype = ctx->vartype;
			p->paramtypmod = ctx->typmod;
			p->paramcollid = ctx->collid;
			p->location = v->location;
			return (Node *) p;
		}
	}
	return expression_tree_mutator(node, dpred_var_to_param_mutator, context);
}

void
sift_agg_preagg_dpred_eval_mask(const SiftPreaggDictPred *dp, const SiftGranuleDict *dict,
								SiftPreaggDictMask *mask, MemoryContext pcx)
{
	MemoryContext old;
	MemoryContext scratch;
	DictPredParamCtx pctx;
	Node	   *expr;
	ExprContext *econtext;
	ExprState  *estate;
	ParamListInfo pli;
	bool		isnull;
	Datum		res;
	uint32		n = dict->n;
	uint32		nwords = (n + 63u) >> 6;

	old = MemoryContextSwitchTo(pcx);
	mask->dict = dict;
	mask->n = n;
	mask->null_pass = false;
	mask->bits = nwords > 0 ? palloc0(nwords * sizeof(uint64)) : NULL;
	MemoryContextSwitchTo(old);

	scratch = AllocSetContextCreate(CurrentMemoryContext, "sift_preagg_dpred", ALLOCSET_DEFAULT_SIZES);
	old = MemoryContextSwitchTo(scratch);
	pctx = (DictPredParamCtx) {
		.attno = dp->attno,
		.vartype = dp->vartype,
		.typmod = dp->typmod,
		.collid = dp->collid
	};
	expr = dpred_var_to_param_mutator(dp->expr, &pctx);
	econtext = CreateStandaloneExprContext();
	pli = makeParamList(1);
	pli->params[0].ptype = dp->vartype;
	pli->params[0].pflags = PARAM_FLAG_CONST;
	pli->params[0].isnull = true;
	pli->params[0].value = (Datum) 0;
	econtext->ecxt_param_list_info = pli;
	estate = ExecInitExpr((Expr *) expr, NULL);

	res = ExecEvalExpr(estate, econtext, &isnull);
	mask->null_pass = !isnull && DatumGetBool(res);
	for (uint32 code = 0; code < n; code++)
	{
		const char *s = dict->bytes + dict->off[code];
		const uint32 len = dict->off[code + 1] - dict->off[code];
		text	   *t;

		ResetExprContext(econtext);
		t = cstring_to_text_with_len(s, (int) len);
		pli->params[0].isnull = false;
		pli->params[0].value = PointerGetDatum(t);
		res = ExecEvalExpr(estate, econtext, &isnull);
		if (!isnull && DatumGetBool(res))
			mask->bits[code >> 6] |= UINT64CONST(1) << (code & 63);
		pfree(t);
	}
	FreeExprContext(econtext, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}
