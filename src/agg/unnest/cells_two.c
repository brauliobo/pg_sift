/*
 * agg/unnest/cells_two.c - two-level post-cube re-aggregation eligibility over per-fact element cubes (agg/unnest/cells.h).
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"

#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/ht/ht.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/jsonb.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

static bool
two_const_double(const Node *n, double *out)
{
	const Const *c;
	double		v;

	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, Const))
		return false;
	c = (const Const *) n;
	if (c->constisnull)
		return false;
	switch (c->consttype)
	{
		case INT2OID: v = (double) DatumGetInt16(c->constvalue); break;
		case INT4OID: v = (double) DatumGetInt32(c->constvalue); break;
		case INT8OID:
			v = (double) DatumGetInt64(c->constvalue);
			if (v >= 9223372036854775808.0 || (int64) v != DatumGetInt64(c->constvalue))
				return false;
			break;
		case FLOAT4OID: v = (double) DatumGetFloat4(c->constvalue); break;
		case FLOAT8OID: v = DatumGetFloat8(c->constvalue); break;
		case NUMERICOID:
			v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, c->constvalue));
			if (!isfinite(v) || !DatumGetBool(DirectFunctionCall2(numeric_eq, c->constvalue, DirectFunctionCall1(float8_numeric, Float8GetDatum(v)))))
				return false;
			break;
		default: return false;
	}
	return isfinite(v) ? (*out = v, true) : false;
}

static const Node *
unwrap_num_cast(const Node *n)
{
	n = sift_agg_cells_strip_relabel(n);
	while (n != NULL && IsA(n, FuncExpr))
	{
		const FuncExpr *fe = (const FuncExpr *) n;
		const Node *arg;
		Oid			atyp;

		if (fe->funcformat != COERCE_IMPLICIT_CAST || list_length(fe->args) != 1)
			break;
		arg = sift_agg_cells_strip_relabel((const Node *) linitial(fe->args));
		atyp = exprType(arg);
		if (atyp != INT2OID && atyp != INT4OID && atyp != INT8OID && atyp != FLOAT4OID && atyp != FLOAT8OID)
			break;
		n = arg;
	}
	return n;
}

static bool
is_const_null_node(const Node *n)
{
	n = sift_agg_cells_strip_relabel(n);
	return n != NULL && IsA(n, Const) && ((const Const *) n)->constisnull;
}

static bool
resolve_const_null(const Node *n, const List *sub_tlist, const List *inner_tlist)
{
	const Var  *v;
	const TargetEntry *te;

	if (is_const_null_node(n))
		return true;
	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, Var))
		return false;
	v = (const Var *) n;
	if (v->varattno < 1 || v->varno == OUTER_VAR || v->varno == INNER_VAR)
		return false;
	if (sub_tlist != NIL)
	{
		te = get_tle_by_resno((List *) sub_tlist, v->varattno);
		if (te == NULL)
			return false;
		if (is_const_null_node((const Node *) te->expr))
			return true;
		v = (const Var *) sift_agg_cells_strip_relabel((const Node *) te->expr);
		if (v == NULL || !IsA(v, Var) || v->varattno < 1)
			return false;
	}
	te = get_tle_by_resno((List *) inner_tlist, v->varattno);
	return te != NULL && is_const_null_node((const Node *) te->expr);
}

static bool
is_spine_only_expr(const Node *n)
{
	List	   *vars;

	if (n == NULL)
		return false;
	vars = pull_var_clause((Node *) n, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return false;
	foreach_node(Var, v, vars)
		if (v->varno != OUTER_VAR || v->varlevelsup != 0 || v->varattno < 1)
			return false;
	return !contain_agg_clause((Node *) n) && !contain_window_function((Node *) n) &&
		!contain_subplans((Node *) n) && !contain_volatile_functions((Node *) n);
}

static bool
elem_var_cols_walker(Node *n, uint64 *cols)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == INDEX_VAR && v->varattno >= SIFT_AGG_ELEM_VATT && v->varattno < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS)
			*cols |= UINT64CONST(1) << (v->varattno - SIFT_AGG_ELEM_VATT);
		return false;
	}
	return expression_tree_walker(n, elem_var_cols_walker, cols);
}

static void
two_elem_where_cols(const List *elem_where, uint64 *other_cols, uint64 *notnull_cols)
{
	*other_cols = 0;
	*notnull_cols = 0;
	foreach_ptr(Node, q, elem_where)
	{
		const Node *s = sift_agg_cells_strip_relabel(q);

		if (s != NULL && IsA(s, NullTest) && !((const NullTest *) s)->argisrow && ((const NullTest *) s)->nulltesttype == IS_NOT_NULL)
		{
			const Node *arg = sift_agg_cells_strip_relabel((const Node *) ((const NullTest *) s)->arg);

			if (arg != NULL && IsA(arg, Var) && ((const Var *) arg)->varno == INDEX_VAR &&
				((const Var *) arg)->varattno >= SIFT_AGG_ELEM_VATT && ((const Var *) arg)->varattno < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS)
			{
				*notnull_cols |= UINT64CONST(1) << (((const Var *) arg)->varattno - SIFT_AGG_ELEM_VATT);
				continue;
			}
		}
		if (IsA(q, List))
		{
			const List *ints = lsecond((const List *) q);

			for (int i = 0; i < list_length(ints) / 2; i++)
			{
				const int	c = list_nth_int(ints, 2 * i);

				if (c >= 0 && c < SIFT_AGG_XELEM_COLS)
					*other_cols |= UINT64CONST(1) << c;
			}
		}
		else
			elem_var_cols_walker(q, other_cols);
	}
}

static bool
two_filter_dims_ok(const SiftAggExt *x, bool allow_lookup, int *lookup_dim_out)
{
	bool		has_range = false;

	*lookup_dim_out = -1;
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
		else if ((xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI) && xd->npay == 0)
			continue;
		else if (allow_lookup && xd->mode == SAGG_J_INNER_EQUI && *lookup_dim_out < 0 &&
				 xd->npay > 0 && (sift_agg_class(xd->ftype[0]) == SAGG_C_I32 || sift_agg_class(xd->ftype[0]) == SAGG_C_I64))
			*lookup_dim_out = d;
		else
			return false;
	}
	return true;
}

static bool
two_inner_raises(const SiftAggSpec *inner, uint32 shifted_derive_mask)
{
	foreach_ptr(Node, q, inner->ext->elem_where)
		if (agg_node_may_raise(IsA(q, List) ? linitial((List *) q) : q))
			return true;
	for (int k = 0; k < inner->nderive; k++)
	{
		SiftAggPgItem it;

		if (inner->derive[k].kind != SVD_PG_EXPR || ((shifted_derive_mask >> k) & 1))
			continue;
		sift_agg_pgexpr_item(inner, &inner->derive[k], &it);
		if (agg_node_may_raise((Node *) it.expr))
			return true;
	}
	return false;
}

static bool
resolve_sub_var(const Node *n, const List *sub_tlist, const List *inner_tlist, const SiftAggSpec *inner, bool *is_key, int *idx, int *sub_attno)
{
	const Var  *v, *v1, *v2;
	const TargetEntry *te;

	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, Var) || (v = (const Var *) n)->varattno < 1 || v->varno == OUTER_VAR || v->varno == INNER_VAR)
		return false;
	if (sub_attno != NULL)
		*sub_attno = v->varattno;
	if (sub_tlist != NIL)
	{
		if ((te = get_tle_by_resno((List *) sub_tlist, v->varattno)) == NULL ||
			(v1 = (const Var *) sift_agg_cells_strip_relabel((const Node *) te->expr)) == NULL ||
			!IsA(v1, Var) || v1->varattno < 1)
			return false;
	}
	else
		v1 = v;
	if ((te = get_tle_by_resno((List *) inner_tlist, v1->varattno)) == NULL ||
		(v2 = (const Var *) sift_agg_cells_strip_relabel((const Node *) te->expr)) == NULL ||
		!IsA(v2, Var) || v2->varno != INDEX_VAR || v2->varattno < 1)
		return false;
	if (v2->varattno <= inner->nkeys)
		return (*is_key = true, *idx = v2->varattno - 1), true;
	if (v2->varattno <= inner->nkeys + inner->naggs)
		return (*is_key = false, *idx = v2->varattno - 1 - inner->nkeys), true;
	return false;
}

static bool
two_bin_op_of(Oid opno, bool flip, uint8 *op_out)
{
	static const struct { const char *name; uint8 op; uint8 flipped; } map[] = {
		{"<", STWO_BOP_LT, STWO_BOP_GT}, {"<=", STWO_BOP_LE, STWO_BOP_GE},
		{"=", STWO_BOP_EQ, STWO_BOP_EQ}, {">=", STWO_BOP_GE, STWO_BOP_LE},
		{">", STWO_BOP_GT, STWO_BOP_LT}, {"<>", STWO_BOP_NE, STWO_BOP_NE}
	};
	const char *name = get_opname(opno);

	if (name == NULL)
		return false;
	for (int i = 0; i < lengthof(map); i++)
		if (strcmp(name, map[i].name) == 0)
			return (*op_out = flip ? map[i].flipped : map[i].op), true;
	return false;
}

static bool
two_bin_atom(const Node *n, const List *sub_tlist, const List *inner_tlist, const SiftAggSpec *inner,
			 int *inner_agg_io, bool *map_only, uint8 *op_out, double *val_out)
{
	bool		is_key;
	int			idx;
	const SiftAggCall *ia;
	const Node *var_node;

	if ((n = sift_agg_cells_strip_relabel(n)) == NULL)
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
		bool		flip = false;

		if (list_length(op->args) != 2)
			return false;
		if (two_const_double((const Node *) lsecond(op->args), val_out))
			var_node = unwrap_num_cast((const Node *) linitial(op->args));
		else if (two_const_double((const Node *) linitial(op->args), val_out))
			var_node = unwrap_num_cast((const Node *) lsecond(op->args)), flip = true;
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
	if (ia->fclause != 0 || ia->nxcols != 0 || ia->arg.derive != 0 || ia->arg.src != SAGG_SRC_ELEM ||
		(ia->kind != SAGG_AVG && ia->kind != SAGG_SUM && ia->kind != SAGG_MIN && ia->kind != SAGG_MAX) ||
		(*inner_agg_io >= 0 && *inner_agg_io != idx))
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
	pred = sift_agg_cells_strip_relabel(pred);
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
two_match_month_trunc(const Node *n, const SiftAggExt *x, SiftAggCol *date_col_out, int *date_rcol_out)
{
	const FuncExpr *f;
	const Const *unit;
	const Var  *v;
	const SiftAggCol *dc;
	char	   *u;
	bool		ok;

	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, FuncExpr) || ((f = (const FuncExpr *) n)->funcid != F_DATE_TIMESTAMPTZ) || list_length(f->args) != 1)
		return false;
	n = sift_agg_cells_strip_relabel((const Node *) linitial(f->args));
	if (n == NULL || !IsA(n, FuncExpr) || ((f = (const FuncExpr *) n)->funcid != F_DATE_TRUNC_TEXT_TIMESTAMPTZ) || list_length(f->args) != 2)
		return false;
	n = sift_agg_cells_strip_relabel((const Node *) linitial(f->args));
	if (n == NULL || !IsA(n, Const) || ((unit = (const Const *) n)->constisnull) || unit->consttype != TEXTOID)
		return false;
	u = TextDatumGetCString(unit->constvalue);
	ok = pg_strcasecmp(u, "month") == 0;
	pfree(u);
	if (!ok)
		return false;
	n = sift_agg_cells_strip_relabel((const Node *) lsecond(f->args));
	if (n == NULL || !IsA(n, FuncExpr) || ((f = (const FuncExpr *) n)->funcid != F_TIMESTAMPTZ_DATE) || list_length(f->args) != 1)
		return false;
	n = sift_agg_cells_strip_relabel((const Node *) linitial(f->args));
	if (n == NULL || !IsA(n, Var) || (v = (const Var *) n)->varno != 1 || v->varlevelsup != 0 ||
		v->varattno < 1 || v->varattno > x->nrcol)
		return false;
	dc = &x->rcol[v->varattno - 1];
	if (dc->derive != 0 || dc->src != SAGG_SRC_ATTR || dc->attno <= 0 || dc->scale != 0 ||
		dc->jleaf != 0 || dc->jtype || dc->jsonb_cast || dc->jmember != 0 || dc->jint || dc->typid != DATEOID)
		return false;
	*date_col_out = *dc;
	*date_rcol_out = v->varattno - 1;
	return true;
}

static bool
two_shifted_month_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim, int *date_rcol_out,
						SiftAggCol *date_col_out, int *iv_pay_out, Interval *const_iv_out)
{
	const SiftAggExt *x = spec != NULL ? spec->ext : NULL;
	const Node *expr, *n, *dt_node, *iv_node;
	const FuncExpr *outer_cast;
	const OpExpr *op;
	Oid			opfn;
	SiftAggCol	date_col;
	int			date_rcol = -1;

	if (x == NULL || jexpr_idx < 0 || jexpr_idx >= list_length(x->jexpr))
		return false;
	expr = (const Node *) list_nth(x->jexpr, jexpr_idx);
	n = exprType(expr) == DATEOID ? sift_agg_cells_strip_relabel(expr) : NULL;
	if (n == NULL || !IsA(n, FuncExpr) || (outer_cast = (const FuncExpr *) n)->funcid != F_DATE_TIMESTAMP ||
		list_length(outer_cast->args) != 1)
		return false;
	n = sift_agg_cells_strip_relabel((const Node *) linitial(outer_cast->args));
	if (n == NULL || !IsA(n, OpExpr) || list_length((op = (const OpExpr *) n)->args) != 2)
		return false;
	opfn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
	if (opfn != F_DATE_PL_INTERVAL && opfn != F_INTERVAL_PL_DATE)
		return false;
	dt_node = (const Node *) (opfn == F_DATE_PL_INTERVAL ? linitial(op->args) : lsecond(op->args));
	iv_node = sift_agg_cells_strip_relabel((const Node *) (opfn == F_DATE_PL_INTERVAL ? lsecond(op->args) : linitial(op->args)));
	if (!two_match_month_trunc(dt_node, x, &date_col, &date_rcol))
		return false;
	if (iv_node != NULL && IsA(iv_node, Const))
	{
		const Const *c = (const Const *) iv_node;
		const Interval *iv;

		if (c->constisnull || c->consttype != INTERVALOID ||
			INTERVAL_NOT_FINITE(iv = DatumGetIntervalP(c->constvalue)) || iv->day != 0 || iv->time != 0)
			return false;
		if (date_rcol_out != NULL) *date_rcol_out = date_rcol;
		if (date_col_out != NULL) *date_col_out = date_col;
		if (iv_pay_out != NULL) *iv_pay_out = -1;
		if (const_iv_out != NULL) *const_iv_out = *iv;
		return true;
	}
	if (iv_node != NULL && IsA(iv_node, Var))
	{
		const Var  *v = (const Var *) iv_node;
		const SiftAggCol *ic;

		if (rdim < 0 || rdim >= x->ndims || v->varno != 1 || v->varlevelsup != 0 ||
			v->varattno < 1 || v->varattno > x->nrcol)
			return false;
		ic = &x->rcol[v->varattno - 1];
		if (ic->derive != 0 || ic->src != SAGG_SRC_DIM || ic->dim != rdim || ic->slot < 0 ||
			ic->typid != INTERVALOID || (ic->scale != 0 && ic->scale != SIFT_AGG_SCALE_DATUM) ||
			x->dim[rdim].mode != SAGG_J_RANGE_SMALL || ic->slot >= x->dim[rdim].npay ||
			x->dim[rdim].ptype[ic->slot] != INTERVALOID)
			return false;
		if (date_rcol_out != NULL) *date_rcol_out = date_rcol;
		if (date_col_out != NULL) *date_col_out = date_col;
		if (iv_pay_out != NULL) *iv_pay_out = ic->slot;
		if (const_iv_out != NULL) memset(const_iv_out, 0, sizeof(*const_iv_out));
		return true;
	}
	return false;
}

static void
set_ext_month(SiftTwoExtPlan *ext, bool shifted, SiftAggCol col, int rcol, int iv_pay, Interval iv)
{
	if (ext == NULL)
		return;
	ext->has_month = true;
	ext->month_shifted = shifted;
	ext->month_date_col = col;
	ext->month_date_rcol = rcol;
	ext->month_iv_pay = iv_pay;
	ext->month_const_iv = iv;
}

static bool
two_inner_ok(const SiftAggSpec *inner, bool allow_vqual, bool allow_month, bool allow_ext,
			 uint64 *elem_dims, SiftTwoExtPlan *ext)
{
	const SiftAggExt *x = inner->ext;
	int			nmonth = 0;
	int			rdim;
	int			lookup_dim = -1;
	uint32		shifted_derive_mask = 0;
	uint32		shifted_jexpr_mask = 0;

	if ((!allow_ext && inner->nfilters != 0) || inner->nbins > (allow_month ? 1 : 0) || inner->nfuncs != 0 ||
		(!allow_ext && inner->nderive != 0) || inner->nsets != 0 ||
		inner->text_queries != NIL || inner->jsonqual != NIL || (!allow_vqual && inner->vqual != NIL) || inner->genref != NIL ||
		inner->constant_groups || inner->lock_k != 0 || inner->rows || inner->affine || inner->tid_range || inner->indexqual != NIL)
		return false;
	if (x == NULL || !x->unnest ||
		(!allow_ext ? !sift_agg_cells_filter_dims(x) : !two_filter_dims_ok(x, true, &lookup_dim)) ||
		(!allow_ext && (x->nrcol != 0 || x->jexpr != NIL)) ||
		(x->jexpr == NIL && x->nrcol != 0) || x->kexpr != NIL || x->ntests != 0 || x->resid != NIL ||
		x->elem.left || x->elem.semi || sift_agg_elem_null_cast_raises(&x->elem, 1))
		return false;
	if (inner->vqual != NIL && !sift_agg_cells_vqual_ok(inner, sift_agg_cells_range_dim(x)))
		return false;
	for (int c = 0; c < x->elem.ncols; c++)
		if (x->elem.col_leaf[c] == SIFT_AGG_ORD_LEAF || x->elem.col_kind[c] || sift_agg_elem_int_bits(&x->elem, c) > 0)
			return false;
	rdim = sift_agg_cells_range_dim(x);
	*elem_dims = 0;
	for (int i = 0; i < inner->nkeys; i++)
	{
		const SiftAggCol *k = &inner->key[i];

		if (k->derive != 0)
		{
			SiftAggCol	date_col;
			int			iv_pay = -1;
			Interval	const_iv = {0};

			if (!allow_ext || !allow_month || nmonth > 0 || k->derive > inner->nderive || k->derive > 32 ||
				!sift_agg_shifted_month_derive(inner, k->derive - 1, rdim, &date_col, &iv_pay, &const_iv) ||
				(iv_pay < 0 && (INTERVAL_NOT_FINITE(&const_iv) || const_iv.day != 0 || const_iv.time != 0)))
				return false;
			shifted_derive_mask |= UINT32_C(1) << (k->derive - 1);
			nmonth++;
			set_ext_month(ext, true, date_col, -1, iv_pay, const_iv);
			continue;
		}
		if (allow_ext && allow_month && nmonth == 0 && k->derive == 0 && k->src == SAGG_SRC_DIM &&
			k->dim == SIFT_AGG_JOINED_DIM && k->scale == 0 && k->typid == DATEOID)
		{
			SiftAggCol	date_col;
			int			date_rcol = -1, iv_pay = -1;
			Interval	const_iv = {0};

			if (k->slot < 0 || k->slot >= 32 ||
				!two_shifted_month_jexpr(inner, k->slot, rdim, &date_rcol, &date_col, &iv_pay, &const_iv))
				return false;
			shifted_jexpr_mask |= UINT32_C(1) << k->slot;
			nmonth++;
			set_ext_month(ext, true, date_col, date_rcol, iv_pay, const_iv);
			continue;
		}
		if (k->src == SAGG_SRC_ELEM)
		{
			if (allow_ext && sift_agg_key_generic(inner, k))
				return false;
			*elem_dims |= UINT64CONST(1) << k->slot;
		}
		else if (rdim >= 0 && k->src == SAGG_SRC_DIM && k->dim == rdim && k->scale == 0 &&
				 sift_agg_type_native(k->typid) && !sift_agg_key_generic(inner, k))
			continue;
		else if (allow_ext && lookup_dim >= 0 && k->src == SAGG_SRC_DIM && k->dim == lookup_dim &&
				 k->scale == 0 && sift_agg_type_native(k->typid) && sift_agg_key_bin(inner, i) == NULL &&
				 !sift_agg_key_generic(inner, k))
			continue;
		else if (k->src == SAGG_SRC_ATTR && k->scale == 0 && k->jleaf == 0 && !k->jtype && !k->jsonb_cast &&
				 !k->jmember && !k->jint && !sift_agg_key_generic(inner, k))
		{
			if (sift_agg_key_bin(inner, i) != NULL)
			{
				if (!allow_month || !sift_agg_cells_month_key_ok(inner, i) || ++nmonth > 1)
					return false;
				set_ext_month(ext, false, *k, -1, -1, (Interval) {0});
			}
			else if (allow_ext && !sift_agg_type_native(k->typid))
				return false;
		}
		else
			return false;
	}
	for (int d = 0; d < inner->nderive; d++)
		if (!((shifted_derive_mask >> d) & 1))
			return false;
	if (list_length(x->jexpr) > 32 || (uint32) list_length(x->jexpr) != (uint32) pg_popcount32(shifted_jexpr_mask))
		return false;
	if (!allow_ext ? sift_agg_cells_may_raise(inner) : two_inner_raises(inner, shifted_derive_mask))
		return false;
	if (!allow_ext && *elem_dims == 0)
		return false;
	if (allow_ext && ext != NULL)
	{
		uint64		other_cols = 0,
					nn_cols = 0;

		two_elem_where_cols(x->elem_where, &other_cols, &nn_cols);
		nn_cols &= ~(*elem_dims | other_cols);
		if (pg_popcount64(nn_cols) > 1 || (nn_cols != 0 && x->elem.col_leaf[pg_rightmost_one_pos64(nn_cols)] < 0))
			return false;
		ext->elem_where_cols = other_cols;
		ext->elem_notnull_cols = nn_cols;
		ext->lookup_dim = lookup_dim;
	}
	return (!allow_month || inner->nbins == 0 || nmonth == 1);
}

static bool
two_filter_eq_ok(const SiftAggSpec *inner, int fclause, int *ecol_out)
{
	SiftClause	cl;
	const SiftAggCol *fc;

	if (fclause < 1 || fclause > inner->nfilters)
		return false;
	if (!sift_agg_clause_bind(CurrentMemoryContext, list_nth(inner->filter, fclause - 1), inner, &cl))
		return false;
	if (cl.npred != 1 || cl.pred[0].op != SPO_EQ || (cl.pred[0].kind != SPK_STR && cl.pred[0].kind != SPK_INT))
		return false;
	fc = &inner->fcol[cl.pred[0].vec];
	if (fc->derive != 0 || fc->src != SAGG_SRC_ELEM || fc->slot < 0 || fc->slot >= SIFT_AGG_XELEM_COLS)
		return false;
	if (cl.pred[0].kind == SPK_STR)
	{
		const List *quals = (const List *) list_nth(inner->filter, fclause - 1);
		const Node *qn = list_length(quals) == 1 ? (const Node *) linitial(quals) : NULL;

		if (qn == NULL || !IsA(qn, OpExpr) || !sift_text_bytes_equal(((const OpExpr *) qn)->inputcollid))
			return false;
	}
	*ecol_out = fc->slot;
	return true;
}

static bool
inner_id_col(const List *sub_tlist, const List *inner_tlist, const SiftAggSpec *inner, int id_attno, SiftAggCol *col_out)
{
	Var			dummy = {.xpr = {.type = T_Var},.varno = 1,.varattno = (AttrNumber) id_attno};
	bool		is_key;
	int			idx;

	if (id_attno < 1 || !resolve_sub_var((const Node *) &dummy, sub_tlist, inner_tlist, inner, &is_key, &idx, NULL) || !is_key)
		return false;
	*col_out = inner->key[idx];
	return true;
}

static bool
two_map_agg(const SiftAggSpec *outer, int j, const Node *expr, const List *sub_tlist, const List *inner_tlist,
			const SiftAggSpec *inner, int id_attno, bool covers_all, SiftTwoCellsPlan *out, SiftTwoExtPlan *ext)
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
		return (am->src = STWO_AGG_FACT_COUNT), true;
	if (expr == NULL)
		return false;
	if ((oa->kind == SAGG_COUNT || (oa->kind == SAGG_SUM && oa->restype == INT8OID)) &&
		(pred = sift_agg_case_count_pred(expr, oa->kind == SAGG_SUM, &res)) != NULL)
	{
		int			ia_idx = -1;
		bool		want_nn = false;

		if (!two_bin_pred(pred, sub_tlist, inner_tlist, inner, &ia_idx, &am->map_only_bin, &am->bin))
			return false;
		res = sift_agg_cells_strip_relabel(res);
		if (IsA(res, Const) && !((const Const *) res)->constisnull)
			want_nn = false;
		else if (resolve_sub_var(res, sub_tlist, inner_tlist, inner, &is_key, &idx, &attno) &&
				 ((id_attno > 0 && attno == id_attno) || (!is_key && idx == ia_idx)))
			want_nn = !(id_attno > 0 && attno == id_attno);
		else
			return false;
		return (am->src = STWO_AGG_BIN_COUNT, am->has_bin = true, am->bin.want_nonnull = want_nn), true;
	}
	if (oa->kind == SAGG_COUNT)
	{
		expr = sift_agg_cells_strip_relabel(expr);
		if (IsA(expr, Const) && !((const Const *) expr)->constisnull)
			return (am->src = STWO_AGG_FACT_COUNT), true;
		if (!resolve_sub_var(expr, sub_tlist, inner_tlist, inner, &is_key, &idx, &attno))
			return false;
		if (id_attno > 0 && attno == id_attno)
			return (am->src = STWO_AGG_FACT_COUNT), true;
		if (is_key)
			return inner->key[idx].src == SAGG_SRC_ELEM ? (am->src = STWO_AGG_DIM_COUNT, am->ecol = inner->key[idx].slot, true) : false;
		const SiftAggCall *ia = &inner->agg[idx];

		if (ia->fclause != 0 || ia->nxcols != 0 || ia->arg.derive != 0)
			return false;
		if (ia->kind == SAGG_COUNT_STAR || ia->kind == SAGG_COUNT)
			return (am->src = STWO_AGG_FACT_COUNT), true;
		if ((ia->kind == SAGG_AVG || ia->kind == SAGG_SUM || ia->kind == SAGG_MIN || ia->kind == SAGG_MAX) &&
			ia->arg.src == SAGG_SRC_ELEM)
			return (am->src = STWO_AGG_FACT_NONNULL, am->ecol = ia->arg.slot), true;
		return false;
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
				return (am->src = STWO_AGG_FACT_COUNT), true;
			if (!two_bin_pred(pred, sub_tlist, inner_tlist, inner, NULL, &am->map_only_bin, &am->bin))
				return false;
			return (am->src = STWO_AGG_BIN_COUNT, am->has_bin = true, am->bin.want_nonnull = false), true;
		}
		if (!is_key || inner->key[idx].src != SAGG_SRC_ATTR || (cls != SAGG_C_I32 && cls != SAGG_C_I64 && cls != SAGG_C_TEXT) ||
			sift_agg_key_generic(inner, &inner->key[idx]) ||
			(cls == SAGG_C_TEXT && OidIsValid(oa->arg.collid) && !sift_text_bytes_equal(oa->arg.collid)))
			return false;
		if (pred != NULL)
		{
			if (!two_bin_pred(pred, sub_tlist, inner_tlist, inner, NULL, &am->map_only_bin, &am->bin))
				return false;
			am->has_bin = true;
			am->bin.want_nonnull = false;
		}
		return (am->src = STWO_AGG_DIST_ATTR, am->inner_key = idx), true;
	}
	if (oa->kind == SAGG_AVG || oa->kind == SAGG_SUM || oa->kind == SAGG_MIN || oa->kind == SAGG_MAX)
	{
		const SiftAggClass cls = sift_agg_class(oa->arg.typid);
		const SiftAggCall *ia;
		SiftAggCol	id_col = {0};

		if (sift_agg_exact_float && cls == SAGG_C_F64 && (oa->kind == SAGG_SUM || oa->kind == SAGG_AVG))
			return false;
		if (!resolve_sub_var(expr, sub_tlist, inner_tlist, inner, &is_key, &idx, NULL) || is_key)
			return false;
		ia = &inner->agg[idx];
		if (ia->nxcols != 0 || ia->arg.derive != 0)
			return false;
		if ((oa->kind == SAGG_SUM || oa->kind == SAGG_AVG) && oa->arg.typid == INT8OID &&
			(ia->kind == SAGG_COUNT_STAR ||
			 (ext != NULL && ia->kind == SAGG_COUNT && ia->arg.src == SAGG_SRC_ATTR &&
			  inner_id_col(sub_tlist, inner_tlist, inner, id_attno, &id_col) &&
			  sift_agg_col_same(&ia->arg, &id_col))))
		{
			if (ia->fclause != 0)
			{
				int			ecol = -1;

				if (ext == NULL || !two_filter_eq_ok(inner, ia->fclause, &ecol) ||
					(ext->filter_ecol >= 0 && ext->filter_ecol != ecol))
					return false;
				ext->filter_ecol = ecol;
				ext->agg_fclause[j] = ia->fclause;
			}
			return (am->src = STWO_AGG_ELEM_CNT_STAR), true;
		}
		if (ia->fclause != 0)
			return false;
		if (ia->kind == SAGG_AVG && ia->arg.src == SAGG_SRC_ELEM && cls == SAGG_C_F64)
			return (am->src = STWO_AGG_FACT_AVG, am->ecol = ia->arg.slot), true;
		if (ia->kind == SAGG_SUM && ia->arg.src == SAGG_SRC_ELEM &&
			(oa->kind == SAGG_SUM || oa->kind == SAGG_AVG) && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64))
			return (am->src = oa->kind == SAGG_SUM ? STWO_AGG_ELEM_SUM : STWO_AGG_ELEM_SUM_AVG, am->ecol = ia->arg.slot), true;
		if (((oa->kind == SAGG_MIN && ia->kind == SAGG_MIN) || (oa->kind == SAGG_MAX && ia->kind == SAGG_MAX)) &&
			ia->arg.src == SAGG_SRC_ELEM && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64))
			return (am->src = STWO_AGG_ELEM_MINMAX, am->ecol = ia->arg.slot), true;
		if ((oa->kind == SAGG_SUM || oa->kind == SAGG_AVG) && ia->kind == SAGG_COUNT && ia->arg.src == SAGG_SRC_ELEM && oa->arg.typid == INT8OID)
			return (am->src = STWO_AGG_ELEM_CNT_COL, am->ecol = ia->arg.slot), true;
	}
	return false;
}

typedef struct TwoCover
{
	uint64		elem;
	uint32		rdim;
	uint32		lookup;
	bool		month;
} TwoCover;

static bool
two_map_key(const SiftAggSpec *outer, int key_idx, const Node *in_expr, const SiftAggSpec *inner,
			const List *sub_tlist, const List *inner_tlist, int rdim, int lookup_dim,
			bool allow_month, bool allow_ext, bool allow_spine_var,
			TwoCover *cov, bool *is_mon_out, int *key_ecol_out, SiftTwoKeyPlan *kp, SiftTwoExtPlan *ext)
{
	bool		is_key;
	int			idx,
				sub_attno = 0;
	const SiftAggCol *ik;
	const SiftAggCol *ok = outer != NULL ? &outer->key[key_idx] : NULL;
	const bool	has_bin = ok != NULL && sift_agg_key_bin(outer, key_idx) != NULL;

	*kp = (SiftTwoKeyPlan) {0};
	if (allow_ext && allow_spine_var && is_spine_only_expr(in_expr))
		return (*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_SPINE,.idx = ok->attno - 1}), true;
	if (allow_ext && resolve_const_null(in_expr, sub_tlist, inner_tlist))
	{
		const Node *stripped = sift_agg_cells_strip_relabel(in_expr);

		kp->kind = STWO_KEY_CONST_NULL;
		kp->attno = stripped != NULL && IsA(stripped, Var) ? ((const Var *) stripped)->varattno : 0;
		return allow_spine_var || kp->attno >= 1;
	}
	if ((ok != NULL && (ok->derive != 0 || ok->scale == SIFT_AGG_SCALE_DATUM || sift_agg_key_generic(outer, ok))) ||
		!resolve_sub_var(in_expr, sub_tlist, inner_tlist, inner, &is_key, &idx, &sub_attno) || !is_key)
		return false;
	kp->attno = (AttrNumber) sub_attno;
	ik = &inner->key[idx];
	if (sift_agg_key_generic(inner, ik))
		return false;
	if (rdim >= 0 && ik->src == SAGG_SRC_DIM && ik->dim == rdim)
	{
		if (ik->scale != 0 || !sift_agg_type_native(ik->typid) || has_bin || ik->slot < 0 || ik->slot >= SIFT_STAR_MAX_PAY)
			return false;
		*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_RDIM_PAY,.idx = ik->slot,.attno = (AttrNumber) sub_attno};
		*key_ecol_out = -1 - ik->slot;
		cov->rdim |= UINT32_C(1) << ik->slot;
		return true;
	}
	if (allow_ext && lookup_dim >= 0 && ik->src == SAGG_SRC_DIM && ik->dim == lookup_dim)
	{
		if (ik->scale != 0 || !sift_agg_type_native(ik->typid) || has_bin || ik->slot < 0 || ik->slot >= SIFT_STAR_MAX_PAY)
			return false;
		*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_DIM,.dim = lookup_dim,.pay = ik->slot,.attno = (AttrNumber) sub_attno};
		*key_ecol_out = -1;
		if (ext != NULL)
			ext->lookup_pay_mask |= UINT32_C(1) << ik->slot;
		cov->lookup |= UINT32_C(1) << ik->slot;
		return true;
	}
	if (allow_month && (sift_agg_cells_month_key_ok(inner, idx) ||
						(allow_ext && ext != NULL && ext->has_month && ext->month_shifted &&
						 (ik->derive > 0 || (ik->src == SAGG_SRC_DIM && ik->dim == SIFT_AGG_JOINED_DIM)))))
	{
		if ((ok != NULL && (ok->scale != 0 || ok->typid != DATEOID)) || has_bin)
			return false;
		kp->kind = (ik->derive > 0 || (ik->src == SAGG_SRC_DIM && ik->dim == SIFT_AGG_JOINED_DIM))
			? STWO_KEY_SHIFTED_MONTH : STWO_KEY_MONTH;
		return (*key_ecol_out = -1, cov->month = true, *is_mon_out = true), true;
	}
	if (ik->src == SAGG_SRC_ELEM)
	{
		*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_ELEM,.idx = ik->slot,.attno = (AttrNumber) sub_attno};
		return (*key_ecol_out = ik->slot, cov->elem |= UINT64CONST(1) << ik->slot), true;
	}
	if (allow_ext && ik->src == SAGG_SRC_ATTR && ik->derive == 0 && ik->scale == 0 && ik->jleaf == 0 &&
		!ik->jtype && !ik->jsonb_cast && !ik->jmember && !ik->jint && sift_agg_type_native(ik->typid) && !has_bin)
		return (*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_ATTR,.idx = idx,.attno = (AttrNumber) sub_attno}, *key_ecol_out = -1), true;
	return false;
}

static bool
spine_key_in_outer(const SiftAggSpec *outer, const List *outer_inputs, const Node *sk)
{
	sk = sift_agg_cells_strip_relabel(sk);
	for (int i = 0; sk != NULL && i < outer->nkeys; i++)
		if (outer->key[i].attno >= 1 && outer->key[i].attno <= list_length(outer_inputs) &&
			equal(sk, sift_agg_cells_strip_relabel((const Node *) list_nth(outer_inputs, outer->key[i].attno - 1))))
			return true;
	return false;
}

static bool
plan_two_cells(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
			   const List *sub_tlist, const List *inner_tlist, int id_attno,
			   bool allow_vqual, bool allow_month, bool allow_ext,
			   const List *spine_cell_keys, const List *spine_join_keys, int *month_key_idx_out,
			   SiftTwoCellsPlan *base_out, SiftTwoExtPlan *ext_out)
{
	TwoCover	inner_cov = {0}, outer_cov = {0};
	int			outer_month_idx = -1, rdim = -1;
	bool		covers_all;

	if (ext_out != NULL)
		*ext_out = (SiftTwoExtPlan) {.base = {.month_key_idx = -1},.magic = SIFT_TWO_EXT_MAGIC,.month_date_rcol = -1,.month_iv_pay = -1,.filter_ecol = -1,.lookup_dim = -1,.outer_inputs = outer_inputs,.spine_cell_keys = spine_cell_keys};
	else
		*base_out = (SiftTwoCellsPlan) {.month_key_idx = -1};
	if (month_key_idx_out != NULL)
		*month_key_idx_out = -1;
	if (outer->naggs < 1 || outer->naggs > SIFT_TWO_CELLS_MAX_AGGS || outer->nkeys > SIFT_AGG_MAX_KEYS ||
		inner->nkeys > SIFT_AGG_MAX_KEYS || outer->nfilters != 0 || outer->nbins != 0 || outer->nfuncs != 0 ||
		outer->nderive != 0 || outer->constant_groups || outer->lock_k != 0 ||
		!two_inner_ok(inner, allow_vqual, allow_month, allow_ext, &base_out->inner_elem_dims, ext_out))
		return false;
	inner_cov.elem = base_out->inner_elem_dims;
	rdim = sift_agg_cells_range_dim(inner->ext);
	for (int i = 0; i < inner->nkeys; i++)
		if (rdim >= 0 && inner->key[i].src == SAGG_SRC_DIM && inner->key[i].dim == rdim)
			inner_cov.rdim |= UINT32_C(1) << inner->key[i].slot;
		else if (allow_ext && ext_out != NULL && ext_out->lookup_dim >= 0 &&
				 inner->key[i].src == SAGG_SRC_DIM && inner->key[i].dim == ext_out->lookup_dim &&
				 inner->key[i].slot >= 0 && inner->key[i].slot < SIFT_STAR_MAX_PAY)
			inner_cov.lookup |= UINT32_C(1) << inner->key[i].slot;
		else if (allow_month && (sift_agg_cells_month_key_ok(inner, i) ||
								 (allow_ext && (inner->key[i].derive > 0 ||
												(inner->key[i].src == SAGG_SRC_DIM && inner->key[i].dim == SIFT_AGG_JOINED_DIM)))))
			inner_cov.month = true;
	for (int i = 0; i < outer->nkeys; i++)
	{
		const SiftAggCol *ok = &outer->key[i];
		SiftTwoKeyPlan kp;
		bool		is_mon = false;

		if (ok->attno < 1 || ok->attno > list_length(outer_inputs) ||
			!two_map_key(outer, i, (const Node *) list_nth(outer_inputs, ok->attno - 1), inner, sub_tlist, inner_tlist, rdim,
						 ext_out != NULL ? ext_out->lookup_dim : -1, allow_month, allow_ext, spine_cell_keys != NIL,
						 &outer_cov, &is_mon, &base_out->key_ecol[i], &kp, ext_out) ||
			(is_mon && outer_month_idx >= 0))
			return false;
		if (is_mon)
		{
			base_out->month_key_idx = outer_month_idx = i;
			if (month_key_idx_out != NULL) *month_key_idx_out = i;
		}
		if (ext_out != NULL) ext_out->keys[i] = kp;
	}
	if (spine_cell_keys != NIL)
	{
		if (!allow_ext || ext_out == NULL || list_length(spine_cell_keys) > SIFT_STAR_MAX_KEYS)
			return false;
		foreach_ptr(Node, ck, spine_cell_keys)
		{
			const int	s = foreach_current_index(ck);
			const bool	in_outer = spine_join_keys != NIL && s < list_length(spine_join_keys) &&
				spine_key_in_outer(outer, outer_inputs, (const Node *) list_nth(spine_join_keys, s));
			TwoCover	sc = {0};
			int			dummy = -1;
			bool		is_mon = false;

			if (!two_map_key(NULL, 0, ck, inner, sub_tlist, inner_tlist, rdim, ext_out->lookup_dim,
							 allow_month, allow_ext, false, in_outer ? &outer_cov : &sc, &is_mon,
							 &dummy, &ext_out->spine_keys[ext_out->n_spine_keys++], ext_out))
				return false;
		}
	}
	base_out->outer_dims = outer_cov.elem;
	covers_all = (inner_cov.elem & ~outer_cov.elem) == 0 && (inner_cov.rdim & ~outer_cov.rdim) == 0 &&
		(inner_cov.lookup & ~outer_cov.lookup) == 0 && (!inner_cov.month || outer_cov.month);
	base_out->naggs = outer->naggs;
	for (int j = 0; j < outer->naggs; j++)
	{
		const SiftAggCall *oa = &outer->agg[j];
		const Node *expr = NULL;

		if (oa->kind != SAGG_COUNT_STAR)
		{
			if (oa->arg.attno < 1 || oa->arg.attno > list_length(outer_inputs))
				return false;
			expr = (const Node *) list_nth(outer_inputs, oa->arg.attno - 1);
		}
		if (!two_map_agg(outer, j, expr, sub_tlist, inner_tlist, inner, id_attno, covers_all, base_out, ext_out))
			return false;
	}
	return true;
}

bool
sift_agg_two_ext_plan_f2(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						  const List *sub_tlist, const List *inner_tlist, int id_attno,
						  bool allow_vqual, bool allow_month, const List *spine_cell_keys,
						  const List *spine_join_keys, SiftTwoExtPlan *out)
{
	return plan_two_cells(outer, outer_inputs, inner, sub_tlist, inner_tlist, id_attno,
						  allow_vqual, allow_month, true, spine_cell_keys, spine_join_keys, NULL, &out->base, out);
}

bool
sift_agg_two_cells_plan_f2(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						   const List *sub_tlist, const List *inner_tlist, int id_attno,
						   bool allow_vqual, bool allow_month, int *month_key_idx_out, SiftTwoCellsPlan *out)
{
	return plan_two_cells(outer, outer_inputs, inner, sub_tlist, inner_tlist, id_attno,
						  allow_vqual, allow_month, false, NIL, NIL, month_key_idx_out, out, NULL);
}

bool
sift_agg_two_cells_plan(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						const List *sub_tlist, const List *inner_tlist, int id_attno, SiftTwoCellsPlan *out)
{
	return sift_agg_two_cells_plan_f2(outer, outer_inputs, inner, sub_tlist, inner_tlist, id_attno,
									  false, false, NULL, out);
}
