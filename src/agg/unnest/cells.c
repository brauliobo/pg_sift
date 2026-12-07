/*
 * agg/unnest/cells.c - the statements of a LATERAL unnest the cells of a cube of the elements answer (agg/unnest/cells.h).
 */
#include "postgres.h"

#include <math.h>

#include "access/nbtree.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"

#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/qual/bqual.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/jsonb.h"
#include "agg/win/datebin.h"

/* The aggregate counts the elements, counts unique rows of a map unnest, or reads a column of them as it is */
static bool
agg_ok(const SiftAggSpec *spec, const SiftAggCall *a)
{
	const SiftAggClass cls = sift_agg_class(a->arg.typid);

	if (a->nxcols != 0 || a->arg.derive > 0)
		return false;
	if (a->kind == SAGG_COUNT_STAR)
		return true;
	if (a->kind == SAGG_COUNT_ROWS)
		return spec->ext != NULL &&
			(spec->ext->elem.fn == SAGG_E_EACH || spec->ext->elem.fn == SAGG_E_EACH_TEXT);
	if (a->kind == SAGG_COUNT_DISTINCT)
	{
		if (a->arg.src == SAGG_SRC_ELEM)
			return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT;
		return a->arg.src == SAGG_SRC_ATTR && a->arg.scale == 0 && a->arg.jleaf == 0 && !a->arg.jtype && !a->arg.jsonb_cast && !a->arg.jmember && !a->arg.jint &&
			(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT);
	}
	if (a->arg.src != SAGG_SRC_ELEM)
		return false;
	if (a->kind == SAGG_COUNT)
		return true;
	if (sift_agg_exact_float && cls == SAGG_C_F64 && (a->kind == SAGG_SUM || a->kind == SAGG_AVG))
		return false;
	return (a->kind == SAGG_SUM || a->kind == SAGG_AVG || a->kind == SAGG_MIN || a->kind == SAGG_MAX) && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64);
}

static bool derive_dims(const SiftAggSpec *spec, int k, uint64 *dims);

/* The column is an element column, or a derivation of element columns: those are dimensions */
static bool
col_dims(const SiftAggSpec *spec, const SiftAggCol *c, uint64 *dims)
{
	if (c->derive > 0)
		return derive_dims(spec, c->derive - 1, dims);
	if (c->src != SAGG_SRC_ELEM)
		return false;
	*dims |= UINT64CONST(1) << c->slot;
	return true;
}

static bool
derive_dims(const SiftAggSpec *spec, int k, uint64 *dims)
{
	const SiftAggDerive *d = &spec->derive[k];
	SiftAggPgItem it;

	if (d->kind != SVD_PG_EXPR)
	{
		for (int c = 0; c < d->ncond; c++)
			if (!col_dims(spec, &d->cond[c], dims))
				return false;
		return col_dims(spec, &d->src, dims);
	}
	sift_agg_pgexpr_item(spec, d, &it);
	for (int c = 0; c < it.nin; c++)
		if (!col_dims(spec, &it.col[c], dims))
			return false;
	return true;
}

/* Bit i: the clause of some FILTER (WHERE ..) reads fcol[i]; the others are columns of the WHERE of the rows */
static uint64
filter_cols(const SiftAggSpec *spec)
{
	uint64		cols = 0;
	SiftClause	cl;

	for (int f = 0; f < spec->nfilters; f++)
	{
		const bool	bound = sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &cl);

		SIFT_INVARIANT(bound, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
		for (int p = 0; p < cl.npred; p++)
			cols |= UINT64CONST(1) << cl.pred[p].vec;
	}
	return cols;
}

/* The single SAGG_J_RANGE_SMALL period dimension of x, or -1 if none */
static int
range_dim_of(const SiftAggExt *x)
{
	if (x == NULL)
		return -1;
	for (int d = 0; d < x->ndims; d++)
		if (x->dim[d].mode == SAGG_J_RANGE_SMALL)
			return d;
	return -1;
}

/* Each dimension only filters the fact rows (equi/semi) or is a single period range join (<@) whose payload may be grouped by */
static bool
filter_dims(const SiftAggExt *x)
{
	bool		has_range = false;

	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		if (xd->first_row || xd->probed || xd->nkeys != 1 || xd->fsrc[0] != SAGG_SRC_ATTR || xd->kx[0] != 0 || x->on[d] != NIL)
			return false;
		if (xd->mode == SAGG_J_RANGE_SMALL)
		{
			if (has_range || xd->fatt[0] <= 0)
				return false;
			has_range = true;
		}
		else if ((xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_SEMI_EQUI) || xd->npay != 0)
			return false;
	}
	return true;
}

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
vqual_atom_ok(const Node *atom, int *attno, Oid *vartype)
{
	const OpExpr *op;
	const Node *lhs, *rhs, *vn = NULL, *kn = NULL;
	const Var  *v = NULL;
	const Const *c = NULL;
	Oid			opno = InvalidOid, family;
	int			strat;
	bool		ok = atom != NULL && IsA(atom, OpExpr) && list_length(((const OpExpr *) atom)->args) == 2;

	if (ok)
	{
		op = (const OpExpr *) atom;
		lhs = (const Node *) linitial(op->args);
		rhs = (const Node *) lsecond(op->args);
		opno = op->opno;
		vn = strip_relabel(lhs);
		kn = rhs;
		if (vn == NULL || !IsA(vn, Var))
		{
			vn = strip_relabel(rhs);
			kn = lhs;
			opno = get_commutator(opno);
		}
		ok = vn != NULL && IsA(vn, Var) && OidIsValid(opno) && kn != NULL && IsA(kn, Const);
	}
	if (ok)
	{
		v = (const Var *) vn;
		c = (const Const *) kn;
		ok = v->varno == SIFT_AGG_BQ_RELID && v->varlevelsup == 0 && v->varattno > 0 && !c->constisnull && c->consttype == v->vartype;
	}
	if (ok)
	{
		if (v->vartype == DATEOID)
		{
			const DateADT d = DatumGetDateADT(c->constvalue);

			ok = !DATE_NOT_FINITE(d) && d >= SIFT_DATEBIN_MONTH_DAY_MIN && d <= SIFT_DATEBIN_MONTH_DAY_MAX;
		}
		else if (v->vartype == TIMESTAMPOID || v->vartype == TIMESTAMPTZOID)
			ok = !TIMESTAMP_NOT_FINITE(DatumGetTimestamp(c->constvalue));
		else
			ok = false;
	}
	if (ok)
	{
		if (*attno == 0)
			*attno = v->varattno, *vartype = v->vartype;
		else
			ok = *attno == v->varattno && *vartype == v->vartype;
	}
	if (ok)
	{
		family = get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID));
		strat = get_op_opfamily_strategy(opno, family);
		ok = strat >= BTLessStrategyNumber && strat <= BTGreaterStrategyNumber;
	}
	return ok;
}

static bool
vqual_preagg_ok(const SiftAggSpec *spec, int rdim)
{
	int			attno = 0;
	Oid			vartype = InvalidOid;
	bool		ok = true;

	if (spec->vqual == NIL)
		return true;
	foreach_ptr(Node, clause, spec->vqual)
	{
		const BoolExpr *or_be = (const BoolExpr *) clause;

		ok = !contain_volatile_functions(clause) && !contain_subplans(clause) && !agg_node_may_raise(clause) &&
			is_orclause(clause) && or_be->args != NIL;
		for (ListCell *lc = ok ? list_head(or_be->args) : NULL; ok && lc != NULL; lc = lnext(or_be->args, lc))
		{
			const Node *arm = (const Node *) lfirst(lc);

			if (is_andclause(arm))
			{
				const BoolExpr *and_be = (const BoolExpr *) arm;

				ok = and_be->args != NIL;
				for (ListCell *ac = ok ? list_head(and_be->args) : NULL; ok && ac != NULL; ac = lnext(and_be->args, ac))
					ok = vqual_atom_ok((const Node *) lfirst(ac), &attno, &vartype);
			}
			else
				ok = vqual_atom_ok(arm, &attno, &vartype);
		}
		if (!ok)
			break;
	}
	return ok && attno > 0 && (rdim < 0 || vartype == spec->ext->dim[rdim].ftype[0]);
}

static bool
month_key_ok(const SiftAggSpec *spec, int key_idx)
{
	const SiftAggCol *k = &spec->key[key_idx];
	const SiftAggBin *bin = sift_agg_key_bin(spec, key_idx);

	return k->derive == 0 && k->src == SAGG_SRC_ATTR && k->attno > 0 &&
		k->scale == 0 && k->jleaf == 0 && !k->jtype && !k->jsonb_cast &&
		!k->jmember && !k->jint && k->typid == DATEOID &&
		bin != NULL && bin->stride_us == SIFT_DATEBIN_MONTH;
}

static bool
spec_ok(const SiftAggSpec *spec, bool allow_vqual, bool allow_month)
{
	const SiftAggExt *x = spec->ext;

	if (spec->nbins > (allow_month ? 1 : 0) || spec->nfuncs != 0 || spec->text_queries != NIL || spec->jsonqual != NIL ||
		(!allow_vqual && spec->vqual != NIL) || spec->genref != NIL || spec->constant_groups ||
		spec->lock_k != 0 || spec->rows || spec->affine || spec->naggs < 1 || spec->tid_range || spec->indexqual != NIL)
		return false;
	if (x == NULL || !x->unnest || !filter_dims(x) || x->nrcol != 0 || x->ntests != 0 || x->resid != NIL || x->jexpr != NIL || x->elem.left || x->elem.semi ||
		sift_agg_elem_null_cast_raises(&x->elem, 1))
		return false;
	if (spec->vqual != NIL && !vqual_preagg_ok(spec, range_dim_of(x)))
		return false;
	for (int c = 0; c < x->elem.ncols; c++)
		if (x->elem.col_leaf[c] == SIFT_AGG_ORD_LEAF || x->elem.col_kind[c] || sift_agg_elem_int_bits(&x->elem, c) > 0)
			return false;
	for (int j = 0; j < spec->naggs; j++)
		if (!agg_ok(spec, &spec->agg[j]))
			return false;
	return true;
}

/* A qual of the element or a derivation PostgreSQL evaluates may raise for some value: on the cells it would meet the values in another order than on the elements, and raise another error */
static bool
may_raise(const SiftAggSpec *spec)
{
	foreach_ptr(Node, q, spec->ext->elem_where)
		if (agg_node_may_raise(IsA(q, List) ? linitial((List *) q) : q))
			return true;
	for (int k = 0; k < spec->nderive; k++)
	{
		SiftAggPgItem it;

		if (spec->derive[k].kind != SVD_PG_EXPR)
			continue;
		sift_agg_pgexpr_item(spec, &spec->derive[k], &it);
		if (agg_node_may_raise((Node *) it.expr))
			return true;
	}
	return false;
}

uint64
sift_agg_elem_filter_only(const SiftAggSpec *spec, const SiftAggElemEval *ee)
{
	uint64		other = ee != NULL ? sift_agg_elem_eval_cols(ee) : 0,
				only = 0;

	for (int i = 0; i < spec->nkeys; i++)
		(void) col_dims(spec, &spec->key[i], &other);
	for (int k = 0; k < spec->nderive; k++)
		(void) derive_dims(spec, k, &other);
	for (uint64 f = filter_cols(spec); f != 0; f &= f - 1)
	{
		const SiftAggCol *c = &spec->fcol[pg_rightmost_one_pos64(f)];

		if (c->derive > 0)
			(void) col_dims(spec, c, &other);
		else if (c->src == SAGG_SRC_ELEM)
			only |= UINT64CONST(1) << c->slot;
	}
	return only & ~other;
}

bool
sift_agg_elem_cells_ok_f2(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims, bool allow_vqual, bool allow_month)
{
	int			rdim;
	bool		has_month = false;
	bool		ok = true;

	*dims = ee != NULL ? sift_agg_elem_eval_cols(ee) : 0;
	if (!spec_ok(spec, allow_vqual, allow_month) || may_raise(spec))
		ok = false;
	rdim = ok ? range_dim_of(spec->ext) : -1;
	for (int i = 0; ok && i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (rdim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == rdim &&
			k->scale == 0 && sift_agg_type_native(k->typid) && sift_agg_key_bin(spec, i) == NULL)
			continue;
		if (allow_month && month_key_ok(spec, i))
		{
			if (has_month)
				ok = false;
			has_month = true;
			continue;
		}
		if (!col_dims(spec, k, dims))
			ok = false;
	}
	for (uint64 f = ok ? filter_cols(spec) : 0; ok && f != 0; f &= f - 1)
		if (!col_dims(spec, &spec->fcol[pg_rightmost_one_pos64(f)], dims))
			ok = false;
	for (int k = 0; ok && k < spec->nderive; k++)
		if (!derive_dims(spec, k, dims))
			ok = false;
	return ok && (!allow_month || spec->nbins == 0 || has_month);
}

bool
sift_agg_elem_cells_ok(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims)
{
	if (!sift_agg_elem_cells_ok_f2(spec, ee, dims, false, false))
		return false;
	return true;
}

static bool
two_const_double(const Node *n, double *out)
{
	const Const *c;
	double		v;

	n = strip_relabel(n);
	if (n == NULL || !IsA(n, Const))
		return false;
	c = (const Const *) n;
	if (c->constisnull)
		return false;
	switch (c->consttype)
	{
		case INT2OID:
			v = (double) DatumGetInt16(c->constvalue);
			break;
		case INT4OID:
			v = (double) DatumGetInt32(c->constvalue);
			break;
		case INT8OID:
			v = (double) DatumGetInt64(c->constvalue);
			if (v >= 9223372036854775808.0 || (int64) v != DatumGetInt64(c->constvalue))
				return false;
			break;
		case FLOAT4OID:
			v = (double) DatumGetFloat4(c->constvalue);
			break;
		case FLOAT8OID:
			v = DatumGetFloat8(c->constvalue);
			break;
		case NUMERICOID:
			v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, c->constvalue));
			if (!isfinite(v) || !DatumGetBool(DirectFunctionCall2(numeric_eq, c->constvalue, DirectFunctionCall1(float8_numeric, Float8GetDatum(v)))))
				return false;
			break;
		default:
			return false;
	}
	if (!isfinite(v))
		return false;
	*out = v;
	return true;
}

static const Node *
unwrap_num_cast(const Node *n)
{
	n = strip_relabel(n);
	while (n != NULL && IsA(n, FuncExpr))
	{
		const FuncExpr *fe = (const FuncExpr *) n;
		const Node *arg;
		Oid			atyp;

		if (fe->funcformat != COERCE_IMPLICIT_CAST || list_length(fe->args) != 1)
			break;
		arg = strip_relabel((const Node *) linitial(fe->args));
		atyp = exprType(arg);
		if (atyp != INT2OID && atyp != INT4OID && atyp != INT8OID && atyp != FLOAT4OID && atyp != FLOAT8OID)
			break;
		n = arg;
	}
	return n;
}

static bool
resolve_sub_var(const Node *n, const List *sub_tlist, const List *inner_tlist, const SiftAggSpec *inner, bool *is_key, int *idx, int *sub_attno)
{
	const Var  *v;
	const TargetEntry *te1;
	const TargetEntry *te2;
	const Var  *v1;
	const Var  *v2;

	n = strip_relabel(n);
	if (n == NULL || !IsA(n, Var))
		return false;
	v = (const Var *) n;
	if (v->varattno < 1)
		return false;
	if (sub_attno != NULL)
		*sub_attno = v->varattno;
	if (sub_tlist != NIL)
	{
		te1 = get_tle_by_resno((List *) sub_tlist, v->varattno);
		if (te1 == NULL)
			return false;
		v1 = (const Var *) strip_relabel((const Node *) te1->expr);
		if (v1 == NULL || !IsA(v1, Var) || v1->varattno < 1)
			return false;
	}
	else
		v1 = v;
	te2 = get_tle_by_resno((List *) inner_tlist, v1->varattno);
	if (te2 == NULL)
		return false;
	v2 = (const Var *) strip_relabel((const Node *) te2->expr);
	if (v2 == NULL || !IsA(v2, Var) || v2->varno != INDEX_VAR || v2->varattno < 1)
		return false;
	if (v2->varattno <= inner->nkeys)
	{
		*is_key = true;
		*idx = v2->varattno - 1;
		return true;
	}
	if (v2->varattno <= inner->nkeys + inner->naggs)
	{
		*is_key = false;
		*idx = v2->varattno - 1 - inner->nkeys;
		return true;
	}
	return false;
}

static bool
two_bin_op_of(Oid opno, bool flip, uint8 *op_out)
{
	const char *name = get_opname(opno);

	if (name == NULL)
		return false;
	if (strcmp(name, "<") == 0)
		*op_out = flip ? STWO_BOP_GT : STWO_BOP_LT;
	else if (strcmp(name, "<=") == 0)
		*op_out = flip ? STWO_BOP_GE : STWO_BOP_LE;
	else if (strcmp(name, "=") == 0)
		*op_out = STWO_BOP_EQ;
	else if (strcmp(name, ">=") == 0)
		*op_out = flip ? STWO_BOP_LE : STWO_BOP_GE;
	else if (strcmp(name, ">") == 0)
		*op_out = flip ? STWO_BOP_LT : STWO_BOP_GT;
	else if (strcmp(name, "<>") == 0)
		*op_out = STWO_BOP_NE;
	else
		return false;
	return true;
}

static bool
two_bin_atom(const Node *n, const List *sub_tlist, const List *inner_tlist, const SiftAggSpec *inner,
			 int *inner_agg_io, bool *map_only, uint8 *op_out, double *val_out)
{
	bool		is_key;
	int			idx;
	const SiftAggCall *ia;
	const Node *var_node;

	n = strip_relabel(n);
	if (n == NULL)
		return false;
	if (IsA(n, NullTest))
	{
		const NullTest *nt = (const NullTest *) n;

		if (nt->argisrow)
			return false;
		var_node = unwrap_num_cast((const Node *) nt->arg);
		*op_out = nt->nulltesttype == IS_NULL ? STWO_BOP_IS_NULL : STWO_BOP_NOT_NULL;
		*val_out = 0;
	}
	else if (IsA(n, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) n;
		const Node *lhs;
		const Node *rhs;
		bool		flip = false;

		if (list_length(op->args) != 2)
			return false;
		lhs = (const Node *) linitial(op->args);
		rhs = (const Node *) lsecond(op->args);
		if (two_const_double(rhs, val_out))
			var_node = unwrap_num_cast(lhs);
		else if (two_const_double(lhs, val_out))
		{
			var_node = unwrap_num_cast(rhs);
			flip = true;
		}
		else
			return false;
		if (!two_bin_op_of(op->opno, flip, op_out))
			return false;
	}
	else
		return false;
	if (!resolve_sub_var(var_node, sub_tlist, inner_tlist, inner, &is_key, &idx, NULL) || is_key)
		return false;
	ia = &inner->agg[idx];
	if (ia->fclause != 0 || ia->nxcols != 0 || ia->arg.derive != 0 || ia->arg.src != SAGG_SRC_ELEM)
		return false;
	if (ia->kind != SAGG_AVG && ia->kind != SAGG_SUM && ia->kind != SAGG_MIN && ia->kind != SAGG_MAX)
		return false;
	if (*inner_agg_io >= 0 && *inner_agg_io != idx)
		return false;
	*inner_agg_io = idx;
	if (ia->kind != SAGG_AVG)
		*map_only = true;
	return true;
}

static bool
two_bin_pred(const Node *pred, const List *sub_tlist, const List *inner_tlist, const SiftAggSpec *inner,
			 int *inner_agg_out, bool *map_only, SiftTwoBinPred *bp)
{
	int			ia_idx = -1;

	*bp = (SiftTwoBinPred) {0};
	*map_only = false;
	pred = strip_relabel(pred);
	if (pred != NULL && IsA(pred, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) pred;

		if ((be->boolop != AND_EXPR && be->boolop != OR_EXPR) ||
			list_length(be->args) < 1 || list_length(be->args) > SIFT_TWO_BIN_MAX_CLAUSES)
			return false;
		bp->is_or = be->boolop == OR_EXPR;
		foreach_ptr(Node, a, be->args)
		{
			if (!two_bin_atom(a, sub_tlist, inner_tlist, inner, &ia_idx, map_only, &bp->op[bp->nclauses], &bp->val[bp->nclauses]))
				return false;
			bp->nclauses++;
		}
	}
	else
	{
		if (!two_bin_atom(pred, sub_tlist, inner_tlist, inner, &ia_idx, map_only, &bp->op[0], &bp->val[0]))
			return false;
		bp->nclauses = 1;
	}
	if (ia_idx < 0)
		return false;
	bp->ecol = inner->agg[ia_idx].arg.slot;
	if (inner_agg_out != NULL)
		*inner_agg_out = ia_idx;
	return true;
}

static bool
two_inner_ok(const SiftAggSpec *inner, bool allow_vqual, bool allow_month, uint64 *elem_dims)
{
	const SiftAggExt *x = inner->ext;
	int			nmonth = 0;

	if (inner->nfilters != 0 || inner->nbins > (allow_month ? 1 : 0) || inner->nfuncs != 0 || inner->nderive != 0 || inner->nsets != 0 ||
		inner->text_queries != NIL || inner->jsonqual != NIL || (!allow_vqual && inner->vqual != NIL) || inner->genref != NIL ||
		inner->constant_groups || inner->lock_k != 0 || inner->rows || inner->affine || inner->tid_range || inner->indexqual != NIL)
		return false;
	if (x == NULL || !x->unnest || !filter_dims(x) || x->nrcol != 0 || x->ntests != 0 || x->resid != NIL || x->jexpr != NIL ||
		x->elem.left || x->elem.semi || sift_agg_elem_null_cast_raises(&x->elem, 1) || may_raise(inner))
		return false;
	if (inner->vqual != NIL && !vqual_preagg_ok(inner, range_dim_of(x)))
		return false;
	for (int c = 0; c < x->elem.ncols; c++)
		if (x->elem.col_leaf[c] == SIFT_AGG_ORD_LEAF || x->elem.col_kind[c] || sift_agg_elem_int_bits(&x->elem, c) > 0)
			return false;
	const int	rdim = range_dim_of(x);

	*elem_dims = 0;
	for (int i = 0; i < inner->nkeys; i++)
	{
		const SiftAggCol *k = &inner->key[i];

		if (k->derive != 0)
			return false;
		if (k->src == SAGG_SRC_ELEM)
			*elem_dims |= UINT64CONST(1) << k->slot;
		else if (rdim >= 0 && k->src == SAGG_SRC_DIM && k->dim == rdim && k->scale == 0 && sift_agg_type_native(k->typid))
			continue;
		else if (k->src == SAGG_SRC_ATTR && k->scale == 0 && k->jleaf == 0 && !k->jtype && !k->jsonb_cast && !k->jmember && !k->jint)
		{
			if (sift_agg_key_bin(inner, i) != NULL)
			{
				if (!allow_month || !month_key_ok(inner, i) || ++nmonth > 1)
					return false;
			}
		}
		else
			return false;
	}
	return *elem_dims != 0 && (!allow_month || inner->nbins == 0 || nmonth == 1);
}

static bool
two_map_agg(const SiftAggSpec *outer, int j, const Node *expr, const List *sub_tlist, const List *inner_tlist,
			const SiftAggSpec *inner, int id_attno, bool covers_all, SiftTwoCellsPlan *out)
{
	const SiftAggCall *oa = &outer->agg[j];
	SiftTwoAggMap *am = &out->agg[j];
	const Node *pred = NULL;
	const Node *res = NULL;
	bool		is_key;
	int			idx,
				attno = 0;

	if (oa->nxcols != 0 || oa->fclause != 0 || oa->arg.derive != 0)
		return false;
	if (oa->kind == SAGG_COUNT_STAR)
	{
		am->src = STWO_AGG_FACT_COUNT;
		return true;
	}
	if (expr == NULL)
		return false;
	if ((oa->kind == SAGG_COUNT || (oa->kind == SAGG_SUM && oa->restype == INT8OID)) && (pred = sift_agg_case_count_pred(expr, oa->kind == SAGG_SUM, &res)) != NULL)
	{
		int			ia_idx = -1;
		bool		want_nn = false;

		if (!two_bin_pred(pred, sub_tlist, inner_tlist, inner, &ia_idx, &am->map_only_bin, &am->bin))
			return false;
		res = strip_relabel(res);
		if (IsA(res, Const) && !((const Const *) res)->constisnull)
			want_nn = false;
		else if (resolve_sub_var(res, sub_tlist, inner_tlist, inner, &is_key, &idx, &attno))
		{
			if (id_attno > 0 && attno == id_attno)
				want_nn = false;
			else if (!is_key && idx == ia_idx)
				want_nn = true;
			else
				return false;
		}
		else
			return false;
		am->src = STWO_AGG_BIN_COUNT;
		am->has_bin = true;
		am->bin.want_nonnull = want_nn;
		return true;
	}
	if (oa->kind == SAGG_COUNT)
	{
		expr = strip_relabel(expr);
		if (IsA(expr, Const) && !((const Const *) expr)->constisnull)
		{
			am->src = STWO_AGG_FACT_COUNT;
			return true;
		}
		if (!resolve_sub_var(expr, sub_tlist, inner_tlist, inner, &is_key, &idx, &attno))
			return false;
		if (id_attno > 0 && attno == id_attno)
		{
			am->src = STWO_AGG_FACT_COUNT;
			return true;
		}
		if (is_key)
		{
			if (inner->key[idx].src != SAGG_SRC_ELEM)
				return false;
			am->src = STWO_AGG_DIM_COUNT;
			am->ecol = inner->key[idx].slot;
			return true;
		}
		{
			const SiftAggCall *ia = &inner->agg[idx];

			if (ia->fclause != 0 || ia->nxcols != 0 || ia->arg.derive != 0)
				return false;
			if (ia->kind == SAGG_COUNT_STAR || ia->kind == SAGG_COUNT)
			{
				am->src = STWO_AGG_FACT_COUNT;
				return true;
			}
			if ((ia->kind == SAGG_AVG || ia->kind == SAGG_SUM || ia->kind == SAGG_MIN || ia->kind == SAGG_MAX) &&
				ia->arg.src == SAGG_SRC_ELEM)
			{
				am->src = STWO_AGG_FACT_NONNULL;
				am->ecol = ia->arg.slot;
				return true;
			}
			return false;
		}
	}
	if (oa->kind == SAGG_COUNT_DISTINCT)
	{
		const SiftAggClass cls = sift_agg_class(oa->arg.typid);
		const Node *target = expr;

		if ((pred = sift_agg_case_count_pred(expr, false, &res)) != NULL)
			target = res;
		if (!resolve_sub_var(target, sub_tlist, inner_tlist, inner, &is_key, &idx, &attno))
			return false;
		if (covers_all && outer->nsets == 0 && id_attno > 0 && attno == id_attno)
		{
			out->rewrite_dist_id |= UINT64CONST(1) << j;
			if (pred == NULL)
			{
				am->src = STWO_AGG_FACT_COUNT;
				return true;
			}
			if (!two_bin_pred(pred, sub_tlist, inner_tlist, inner, NULL, &am->map_only_bin, &am->bin))
				return false;
			am->src = STWO_AGG_BIN_COUNT;
			am->has_bin = true;
			am->bin.want_nonnull = false;
			return true;
		}
		if (!is_key || inner->key[idx].src != SAGG_SRC_ATTR ||
			(cls != SAGG_C_I32 && cls != SAGG_C_I64 && cls != SAGG_C_TEXT))
			return false;
		if (pred != NULL)
		{
			if (!two_bin_pred(pred, sub_tlist, inner_tlist, inner, NULL, &am->map_only_bin, &am->bin))
				return false;
			am->has_bin = true;
			am->bin.want_nonnull = false;
		}
		am->src = STWO_AGG_DIST_ATTR;
		am->inner_key = idx;
		return true;
	}
	if (oa->kind == SAGG_AVG || oa->kind == SAGG_SUM || oa->kind == SAGG_MIN || oa->kind == SAGG_MAX)
	{
		const SiftAggClass cls = sift_agg_class(oa->arg.typid);
		const SiftAggCall *ia;

		if (sift_agg_exact_float && cls == SAGG_C_F64 && (oa->kind == SAGG_SUM || oa->kind == SAGG_AVG))
			return false;
		if (!resolve_sub_var(expr, sub_tlist, inner_tlist, inner, &is_key, &idx, NULL) || is_key)
			return false;
		ia = &inner->agg[idx];
		if (ia->fclause != 0 || ia->nxcols != 0 || ia->arg.derive != 0)
			return false;
		if (ia->kind == SAGG_AVG && ia->arg.src == SAGG_SRC_ELEM && cls == SAGG_C_F64)
		{
			am->src = STWO_AGG_FACT_AVG;
			am->ecol = ia->arg.slot;
			return true;
		}
		if (ia->kind == SAGG_SUM && ia->arg.src == SAGG_SRC_ELEM &&
			(oa->kind == SAGG_SUM || oa->kind == SAGG_AVG) &&
			(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64))
		{
			am->src = oa->kind == SAGG_SUM ? STWO_AGG_ELEM_SUM : STWO_AGG_ELEM_SUM_AVG;
			am->ecol = ia->arg.slot;
			return true;
		}
		if (((oa->kind == SAGG_MIN && ia->kind == SAGG_MIN) || (oa->kind == SAGG_MAX && ia->kind == SAGG_MAX)) &&
			ia->arg.src == SAGG_SRC_ELEM && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64))
		{
			am->src = STWO_AGG_ELEM_MINMAX;
			am->ecol = ia->arg.slot;
			return true;
		}
		if ((oa->kind == SAGG_SUM || oa->kind == SAGG_AVG) && ia->kind == SAGG_COUNT_STAR && oa->arg.typid == INT8OID)
		{
			am->src = STWO_AGG_ELEM_CNT_STAR;
			return true;
		}
		if ((oa->kind == SAGG_SUM || oa->kind == SAGG_AVG) && ia->kind == SAGG_COUNT &&
			ia->arg.src == SAGG_SRC_ELEM && oa->arg.typid == INT8OID)
		{
			am->src = STWO_AGG_ELEM_CNT_COL;
			am->ecol = ia->arg.slot;
			return true;
		}
	}
	return false;
}

bool
sift_agg_two_cells_plan_f2(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						   const List *sub_tlist, const List *inner_tlist, int id_attno,
						   bool allow_vqual, bool allow_month, int *month_key_idx_out, SiftTwoCellsPlan *out)
{
	uint64		outer_keys_mask = 0;
	uint32		inner_rdim_pay = 0,
				outer_rdim_pay = 0;
	int			inner_month_idx = -1,
				outer_month_idx = -1;
	int			rdim = -1;
	bool		covers_all;
	bool		ok_plan = true;

	*out = (SiftTwoCellsPlan) {.month_key_idx = -1};
	if (month_key_idx_out != NULL)
		*month_key_idx_out = -1;
	if (outer->naggs < 1 || outer->naggs > SIFT_TWO_CELLS_MAX_AGGS || outer->nfilters != 0 ||
		outer->nbins != 0 || outer->nfuncs != 0 || outer->nderive != 0 ||
		outer->constant_groups || outer->lock_k != 0)
		ok_plan = false;
	if (ok_plan && !two_inner_ok(inner, allow_vqual, allow_month, &out->inner_elem_dims))
		ok_plan = false;
	if (ok_plan)
	{
		rdim = range_dim_of(inner->ext);
		for (int i = 0; i < inner->nkeys; i++)
		{
			if (rdim >= 0 && inner->key[i].src == SAGG_SRC_DIM && inner->key[i].dim == rdim)
				inner_rdim_pay |= UINT32_C(1) << inner->key[i].slot;
			else if (allow_month && month_key_ok(inner, i))
				inner_month_idx = i;
		}
	}
	for (int i = 0; ok_plan && i < outer->nkeys; i++)
	{
		const SiftAggCol *ok = &outer->key[i];
		const Node *in_expr;
		bool		is_key;
		int			idx;

		if (ok->attno < 1 || ok->attno > list_length(outer_inputs) || ok->derive != 0 ||
			ok->scale == SIFT_AGG_SCALE_DATUM)
		{
			ok_plan = false;
			break;
		}
		in_expr = (const Node *) list_nth(outer_inputs, ok->attno - 1);
		if (!resolve_sub_var(in_expr, sub_tlist, inner_tlist, inner, &is_key, &idx, NULL) || !is_key)
		{
			ok_plan = false;
			break;
		}
		if (rdim >= 0 && inner->key[idx].src == SAGG_SRC_DIM && inner->key[idx].dim == rdim)
		{
			if (inner->key[idx].scale != 0 || !sift_agg_type_native(inner->key[idx].typid) || sift_agg_key_bin(outer, i) != NULL)
			{
				ok_plan = false;
				break;
			}
			out->key_ecol[i] = -1 - inner->key[idx].slot;
			outer_rdim_pay |= UINT32_C(1) << inner->key[idx].slot;
		}
		else if (allow_month && month_key_ok(inner, idx))
		{
			if (outer_month_idx >= 0 || ok->scale != 0 || ok->typid != DATEOID || sift_agg_key_bin(outer, i) != NULL)
			{
				ok_plan = false;
				break;
			}
			out->key_ecol[i] = -1;
			out->month_key_idx = i;
			outer_month_idx = i;
			if (month_key_idx_out != NULL)
				*month_key_idx_out = i;
		}
		else if (inner->key[idx].src == SAGG_SRC_ELEM)
		{
			out->key_ecol[i] = inner->key[idx].slot;
			outer_keys_mask |= UINT64CONST(1) << inner->key[idx].slot;
		}
		else
			ok_plan = false;
	}
	if (ok_plan)
	{
		out->outer_dims = outer_keys_mask;
		covers_all = (out->inner_elem_dims & ~outer_keys_mask) == 0 &&
			(inner_rdim_pay & ~outer_rdim_pay) == 0 &&
			(inner_month_idx < 0 || outer_month_idx >= 0);
		out->naggs = outer->naggs;
		for (int j = 0; j < outer->naggs; j++)
		{
			const SiftAggCall *oa = &outer->agg[j];
			const Node *expr = NULL;

			if (oa->kind != SAGG_COUNT_STAR)
			{
				if (oa->arg.attno < 1 || oa->arg.attno > list_length(outer_inputs))
				{
					ok_plan = false;
					break;
				}
				expr = (const Node *) list_nth(outer_inputs, oa->arg.attno - 1);
			}
			if (!two_map_agg(outer, j, expr, sub_tlist, inner_tlist, inner, id_attno, covers_all, out))
			{
				ok_plan = false;
				break;
			}
		}
	}
	return ok_plan;
}

bool
sift_agg_two_cells_plan(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						const List *sub_tlist, const List *inner_tlist, int id_attno, SiftTwoCellsPlan *out)
{
	if (!sift_agg_two_cells_plan_f2(outer, outer_inputs, inner, sub_tlist, inner_tlist, id_attno,
									   false, false, NULL, out))
		return false;
	return true;
}
