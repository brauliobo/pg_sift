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
resolve_const(const Node *n, const List *sub_tlist, const List *inner_tlist, const Const **const_out)
{
	const Var  *v;
	const TargetEntry *te;
	const Node *e;

	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL)
		return false;
	if (IsA(n, Const))
		return (*const_out = (const Const *) n), true;
	if (!IsA(n, Var))
		return false;
	v = (const Var *) n;
	if (v->varattno < 1 || v->varno == OUTER_VAR || v->varno == INNER_VAR)
		return false;
	if (sub_tlist != NIL)
	{
		te = get_tle_by_resno((List *) sub_tlist, v->varattno);
		if (te == NULL)
			return false;
		e = sift_agg_cells_strip_relabel((const Node *) te->expr);
		if (e != NULL && IsA(e, Const))
			return (*const_out = (const Const *) e), true;
		if (e == NULL || !IsA(e, Var) || ((const Var *) e)->varattno < 1)
			return false;
		v = (const Var *) e;
	}
	te = get_tle_by_resno((List *) inner_tlist, v->varattno);
	if (te == NULL)
		return false;
	e = sift_agg_cells_strip_relabel((const Node *) te->expr);
	return e != NULL && IsA(e, Const) ? (*const_out = (const Const *) e, true) : false;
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
two_inner_raises(const SiftAggSpec *inner, uint32 skip_derive_mask)
{
	foreach_ptr(Node, q, inner->ext->elem_where)
		if (agg_node_may_raise(IsA(q, List) ? linitial((List *) q) : q))
			return true;
	for (int k = 0; k < inner->nderive; k++)
	{
		SiftAggPgItem it;

		if (inner->derive[k].kind != SVD_PG_EXPR || ((skip_derive_mask >> k) & 1))
			continue;
		sift_agg_pgexpr_item(inner, &inner->derive[k], &it);
		if (!sift_agg_cells_pgexpr_ok((const Node *) it.expr))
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

static void
set_ext_month(SiftTwoExtPlan *ext, bool shifted, SiftMonthUnit unit, SiftAggCol col, int rcol, int iv_pay, Interval iv)
{
	if (ext == NULL)
		return;
	ext->has_month = true;
	ext->month_shifted = shifted;
	ext->month_unit = unit;
	ext->month_date_col = col;
	ext->month_date_rcol = rcol;
	ext->month_iv_pay = iv_pay;
	ext->month_const_iv = iv;
}

static bool
two_inner_ok(const SiftAggSpec *inner, int unused_left_dim, bool allow_vqual, bool allow_month, bool allow_ext,
			 uint64 *elem_dims, SiftTwoExtPlan *ext)
{
	const SiftAggExt *x = inner->ext;
	int			nmonth = 0;
	int			rdim;
	int			lookup_dim = -1;
	int			dead_left_dim = -1;
	int			mapped_rcol = -1;
	uint64		raw_elem_keys = 0;
	uint32		shifted_derive_mask = 0;
	uint32		shifted_jexpr_mask = 0;
	uint32		ext_derive_mask = 0;
	uint32		ext_jexpr_mask = 0;
	uint32		elem_jexpr_mask = 0;

	if ((!allow_ext && inner->nfilters != 0) || inner->nbins > (allow_month ? 1 : 0) || inner->nfuncs != 0 ||
		(!allow_ext && inner->nderive != 0) || inner->nderive > 32 || inner->nsets != 0 ||
		inner->text_queries != NIL || inner->jsonqual != NIL || (!allow_vqual && inner->vqual != NIL) || inner->genref != NIL ||
		inner->constant_groups || inner->lock_k != 0 || inner->rows || inner->affine || inner->tid_range || inner->indexqual != NIL)
		return false;
	if (x == NULL || !x->unnest ||
		(!allow_ext ? !sift_agg_cells_filter_dims(x) : !sift_agg_two_filter_dims_ok(inner, unused_left_dim, &lookup_dim, &dead_left_dim, &mapped_rcol)) ||
		(!allow_ext && (x->nrcol != 0 || x->jexpr != NIL)) ||
		(x->jexpr == NIL && x->nrcol != 0 && dead_left_dim < 0) || (x->kexpr != NIL && dead_left_dim < 0) || x->ntests != 0 ||
		x->series.lo > 0 || x->late_joined ||
		(x->resid != NIL && (!allow_ext || dead_left_dim < 0 || mapped_rcol < 0 || ext == NULL ||
							 !sift_agg_two_dead_resid_ok(x, mapped_rcol, ext))) ||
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
			SiftMonthUnit munit = SIFT_MUNIT_MONTH;

			if (!allow_ext || k->derive > inner->nderive || k->derive > 32)
				return false;
			if (allow_month && nmonth == 0 &&
				sift_agg_month_expr_derive(inner, k->derive - 1, rdim, &munit, &date_col, &iv_pay, &const_iv) &&
				(iv_pay >= 0 || (!INTERVAL_NOT_FINITE(&const_iv) && const_iv.day == 0 && const_iv.time == 0)))
			{
				shifted_derive_mask |= UINT32_C(1) << (k->derive - 1);
				nmonth++;
				set_ext_month(ext, true, munit, date_col, -1, iv_pay, const_iv);
				continue;
			}
			if (sift_agg_cells_derive_inputs_ok(inner, k->derive - 1, lookup_dim, NULL, NULL))
			{
				ext_derive_mask |= UINT32_C(1) << (k->derive - 1);
				continue;
			}
			return false;
		}
		if (allow_ext && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM)
		{
			int			date_rcol = -1, iv_pay = -1, elem_slot = -1;
			Interval	const_iv = {0};
			SiftMonthUnit munit = SIFT_MUNIT_MONTH;

			if (k->slot < 0 || k->slot >= 32 || k->slot >= list_length(x->jexpr))
				return false;
			if (allow_month && nmonth == 0 && k->scale == 0 && k->typid == DATEOID &&
				sift_agg_month_expr_jexpr(inner, k->slot, rdim, false, &munit, &date_rcol, &iv_pay, &const_iv))
			{
				shifted_jexpr_mask |= UINT32_C(1) << k->slot;
				nmonth++;
				set_ext_month(ext, true, munit, x->rcol[date_rcol], date_rcol, iv_pay, const_iv);
				continue;
			}
			if (ext != NULL && dead_left_dim >= 0 && mapped_rcol >= 0 && sift_agg_two_dead_jexpr_elem(x, mapped_rcol, (const Node *) list_nth(x->jexpr, k->slot), &elem_slot))
			{
				if (sift_agg_key_generic(inner, k))
					return false;
				*elem_dims |= UINT64CONST(1) << elem_slot;
				ext->jexpr_elem_slot[k->slot] = (int8) elem_slot;
				elem_jexpr_mask |= UINT32_C(1) << k->slot;
				continue;
			}
			if (sift_agg_cells_jexpr_inputs_ok(inner, (const Expr *) list_nth(x->jexpr, k->slot), lookup_dim, NULL, NULL))
			{
				ext_jexpr_mask |= UINT32_C(1) << k->slot;
				continue;
			}
			return false;
		}
		if (k->src == SAGG_SRC_ELEM)
		{
			if (allow_ext && sift_agg_key_generic(inner, k))
				return false;
			*elem_dims |= UINT64CONST(1) << k->slot;
			raw_elem_keys |= UINT64CONST(1) << k->slot;
		}
		else if (rdim >= 0 && k->src == SAGG_SRC_DIM && k->dim == rdim && k->scale == 0 &&
				 sift_agg_type_native(k->typid) && !sift_agg_key_generic(inner, k))
			continue;
		else if (allow_ext && lookup_dim >= 0 && k->src == SAGG_SRC_DIM && k->dim == lookup_dim &&
				 k->scale == 0 && sift_agg_type_native(k->typid) && sift_agg_key_bin(inner, i) == NULL &&
				 !sift_agg_key_generic(inner, k))
			continue;
		else if (k->src == SAGG_SRC_ATTR && k->scale == 0 &&
				 (k->jleaf == 0 || (allow_ext && sift_agg_class(k->typid) == SAGG_C_TEXT)) &&
				 !k->jtype && !k->jsonb_cast && !k->jmember && !k->jint && !sift_agg_key_generic(inner, k))
		{
			if (sift_agg_key_bin(inner, i) != NULL)
			{
				if (!allow_month || !sift_agg_cells_month_key_ok(inner, i) || ++nmonth > 1)
					return false;
				set_ext_month(ext, false, SIFT_MUNIT_MONTH, *k, -1, -1, (Interval) {0});
			}
			else if (allow_ext && !sift_agg_type_native(k->typid))
				return false;
		}
		else
			return false;
	}
	for (int d = 0; d < inner->nderive; d++)
		if (!(((shifted_derive_mask | ext_derive_mask) >> d) & 1))
			return false;
	if (list_length(x->jexpr) > SIFT_TWO_MAX_JEXPR ||
		(uint32) list_length(x->jexpr) != (uint32) pg_popcount32(shifted_jexpr_mask | ext_jexpr_mask | elem_jexpr_mask))
		return false;
	if (!allow_ext ? sift_agg_cells_may_raise(inner) : two_inner_raises(inner, shifted_derive_mask | ext_derive_mask))
		return false;
	if (!allow_ext && *elem_dims == 0)
		return false;
	if (allow_ext && ext != NULL)
	{
		uint64		other_cols = 0,
					nn_cols = 0;

		two_elem_where_cols(x->elem_where, &other_cols, &nn_cols);
		ext->dead_lookup.raw_elem_cols = raw_elem_keys | other_cols | nn_cols;
		nn_cols &= ~(*elem_dims | other_cols);
		if (pg_popcount64(nn_cols) > 1 || (nn_cols != 0 && x->elem.col_leaf[pg_rightmost_one_pos64(nn_cols)] < 0))
			return false;
		ext->elem_where_cols = other_cols;
		ext->elem_notnull_cols = nn_cols;
		ext->lookup_dim = lookup_dim;
		sift_two_dead_lookup(x, dead_left_dim, mapped_rcol, ext);
		ext->mapped_raw_leaf = mapped_rcol >= 0 ? x->rcol[mapped_rcol].jleaf - 1 : -1;
		ext->jexpr_mask = ext_jexpr_mask;
		ext->derive_mask = ext_derive_mask;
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
			const SiftAggSpec *inner, int id_attno, bool covers_all, bool allow_ext,
			SiftTwoCellsPlan *out, SiftTwoExtPlan *ext)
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
	if (allow_ext && oa->kind == SAGG_GROUPING)
		return (am->src = STWO_AGG_GROUPING), true;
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
		if (covers_all && id_attno > 0 && attno == id_attno)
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
	bool		is_key,
				is_generic;
	int			idx,
				sub_attno = 0;
	const SiftAggCol *ik;
	const SiftAggCol *ok = outer != NULL ? &outer->key[key_idx] : NULL;
	const bool	has_bin = ok != NULL && sift_agg_key_bin(outer, key_idx) != NULL;

	const Const *const_node = NULL;

	*kp = (SiftTwoKeyPlan) {0};
	if (allow_ext && allow_spine_var && is_spine_only_expr(in_expr))
		return (*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_SPINE,.idx = ok->attno - 1}), true;
	if (allow_ext && ext != NULL && !has_bin && resolve_const(in_expr, sub_tlist, inner_tlist, &const_node))
	{
		const Node *stripped = sift_agg_cells_strip_relabel(in_expr);

		if (ext->nconsts >= lengthof(ext->consts))
			return false;
		kp->kind = STWO_KEY_CONST;
		kp->idx = ext->nconsts;
		kp->attno = stripped != NULL && IsA(stripped, Var) ? ((const Var *) stripped)->varattno : 0;
		ext->consts[ext->nconsts++] = const_node;
		return outer != NULL || kp->attno >= 1;
	}
	if ((ok != NULL && (ok->derive != 0 || (!allow_ext && (ok->scale == SIFT_AGG_SCALE_DATUM || sift_agg_key_generic(outer, ok))))) ||
		!resolve_sub_var(in_expr, sub_tlist, inner_tlist, inner, &is_key, &idx, &sub_attno) || !is_key)
		return false;
	kp->attno = (AttrNumber) sub_attno;
	ik = &inner->key[idx];
	is_generic = (ok != NULL && (ok->scale == SIFT_AGG_SCALE_DATUM || sift_agg_key_generic(outer, ok))) ||
		sift_agg_key_generic(inner, ik);
	if (allow_month && (sift_agg_cells_month_key_ok(inner, idx) ||
						(allow_ext && ext != NULL && ext->has_month && ext->month_shifted &&
						 ((ik->derive > 0 && ((ext->derive_mask >> (ik->derive - 1)) & 1) == 0 &&
						   sift_agg_month_expr_derive(inner, ik->derive - 1, rdim, NULL, NULL, NULL, NULL)) ||
						  (ik->derive == 0 && ik->src == SAGG_SRC_DIM && ik->dim == SIFT_AGG_JOINED_DIM &&
						   sift_agg_month_expr_jexpr(inner, ik->slot, rdim, false, NULL, NULL, NULL, NULL))))))
	{
		if (is_generic || (ok != NULL && (ok->scale != 0 || ok->typid != DATEOID)) || has_bin)
			return false;
		kp->kind = (ik->derive > 0 || (ik->src == SAGG_SRC_DIM && ik->dim == SIFT_AGG_JOINED_DIM))
			? STWO_KEY_SHIFTED_MONTH : STWO_KEY_MONTH;
		return (*key_ecol_out = -1, cov->month = true, *is_mon_out = true), true;
	}
	if (allow_ext && ext != NULL && !has_bin && ik->derive > 0 && ((ext->derive_mask >> (ik->derive - 1)) & 1))
	{
		uint32		lmask = 0;
		bool		reads_l = false;

		if (!sift_agg_cells_derive_inputs_ok(inner, ik->derive - 1, lookup_dim, &lmask, &reads_l))
			return false;
		*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_DERIVE,.idx = ik->derive - 1,.attno = (AttrNumber) sub_attno};
		*key_ecol_out = -1;
		cov->lookup |= lmask;
		ext->lookup_pay_mask |= lmask;
		ext->has_lookup_jexpr |= reads_l;
		return true;
	}
	if (allow_ext && ext != NULL && !has_bin && ik->derive == 0 && ik->src == SAGG_SRC_DIM &&
		ik->dim == SIFT_AGG_JOINED_DIM && ext->jexpr_elem_slot[ik->slot] >= 0)
	{
		const int	slot = ext->jexpr_elem_slot[ik->slot];

		*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_ELEM,.idx = slot,.attno = (AttrNumber) sub_attno};
		return (*key_ecol_out = slot, cov->elem |= UINT64CONST(1) << slot), true;
	}
	if (allow_ext && ext != NULL && !has_bin && ik->derive == 0 && ik->src == SAGG_SRC_DIM &&
		ik->dim == SIFT_AGG_JOINED_DIM && ((ext->jexpr_mask >> ik->slot) & 1))
	{
		uint32		lmask = 0;
		bool		reads_l = false;

		if (!sift_agg_cells_jexpr_inputs_ok(inner, (const Expr *) list_nth(inner->ext->jexpr, ik->slot), lookup_dim, &lmask, &reads_l))
			return false;
		*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_JEXPR,.idx = ik->slot,.attno = (AttrNumber) sub_attno};
		*key_ecol_out = -1;
		cov->lookup |= lmask;
		ext->lookup_pay_mask |= lmask;
		ext->has_lookup_jexpr |= reads_l;
		return true;
	}
	if (is_generic)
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
	if (ik->src == SAGG_SRC_ELEM)
	{
		*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_ELEM,.idx = ik->slot,.attno = (AttrNumber) sub_attno};
		return (*key_ecol_out = ik->slot, cov->elem |= UINT64CONST(1) << ik->slot), true;
	}
	if (allow_ext && ik->src == SAGG_SRC_ATTR && ik->derive == 0 && ik->scale == 0 &&
		(ik->jleaf == 0 || sift_agg_class(ik->typid) == SAGG_C_TEXT) &&
		!ik->jtype && !ik->jsonb_cast && !ik->jmember && !ik->jint && sift_agg_type_native(ik->typid) && !has_bin)
		return (*kp = (SiftTwoKeyPlan) {.kind = STWO_KEY_ATTR,.idx = idx,.attno = (AttrNumber) sub_attno}, *key_ecol_out = -1), true;
	return false;
}

static int
spine_key_in_outer(const SiftAggSpec *outer, const List *outer_inputs, const Node *sk)
{
	sk = sift_agg_cells_strip_relabel(sk);
	for (int i = 0; sk != NULL && i < outer->nkeys; i++)
		if (outer->key[i].attno >= 1 && outer->key[i].attno <= list_length(outer_inputs) &&
			equal(sk, sift_agg_cells_strip_relabel((const Node *) list_nth(outer_inputs, outer->key[i].attno - 1))))
			return i;
	return -1;
}

static bool
plan_two_cells(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
			   const List *sub_tlist, const List *inner_tlist, int id_attno, int unused_left_dim,
			   bool allow_vqual, bool allow_month, bool allow_ext,
			   const List *spine_cell_keys, const List *spine_join_keys, int *month_key_idx_out,
			   SiftTwoCellsPlan *base_out, SiftTwoExtPlan *ext_out)
{
	TwoCover	inner_cov = {0}, outer_cov = {0}, common_outer_cov = {0};
	int			outer_month_idx = -1, rdim = -1;
	uint32		common_mask = ~UINT32_C(0);
	bool		covers_all;

	if (ext_out != NULL)
	{
		*ext_out = (SiftTwoExtPlan) {.base = {.month_key_idx = -1},.magic = SIFT_TWO_EXT_MAGIC,.month_date_rcol = -1,.month_iv_pay = -1,.filter_ecol = -1,.lookup_dim = -1,.dead_left_dim = -1,.mapped_raw_leaf = -1,.pair_disjoint_ecol = -1,.outer_inputs = outer_inputs,.spine_cell_keys = spine_cell_keys};
		memset(ext_out->jexpr_elem_slot, -1, sizeof(ext_out->jexpr_elem_slot));
	}
	else
		*base_out = (SiftTwoCellsPlan) {.month_key_idx = -1};
	if (month_key_idx_out != NULL)
		*month_key_idx_out = -1;
	if (outer->naggs < 1 || outer->naggs > SIFT_TWO_CELLS_MAX_AGGS || outer->nkeys > SIFT_AGG_MAX_KEYS ||
		inner->nkeys > SIFT_AGG_MAX_KEYS || outer->nfilters != 0 || outer->nbins != 0 ||
		(!allow_ext && (outer->nfuncs != 0 || outer->nsets != 0)) ||
		outer->nderive != 0 || outer->constant_groups || outer->lock_k != 0 ||
		!two_inner_ok(inner, unused_left_dim, allow_vqual, allow_month, allow_ext, &base_out->inner_elem_dims, ext_out))
		return false;
	for (int s = 0; s < outer->nsets; s++)
		common_mask &= outer->set_mask[s];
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
								 (allow_ext && ext_out != NULL && ext_out->has_month && ext_out->month_shifted &&
								  ((inner->key[i].derive > 0 && ((ext_out->derive_mask >> (inner->key[i].derive - 1)) & 1) == 0) ||
								   (inner->key[i].src == SAGG_SRC_DIM && inner->key[i].dim == SIFT_AGG_JOINED_DIM &&
									((ext_out->jexpr_mask >> inner->key[i].slot) & 1) == 0)))))
			inner_cov.month = true;
	for (int i = 0; i < outer->nkeys; i++)
	{
		const SiftAggCol *ok = &outer->key[i];
		SiftTwoKeyPlan kp;
		TwoCover	kcov = {0};
		bool		is_mon = false;

		if (ok->attno < 1 || ok->attno > list_length(outer_inputs) ||
			!two_map_key(outer, i, (const Node *) list_nth(outer_inputs, ok->attno - 1), inner, sub_tlist, inner_tlist, rdim,
						 ext_out != NULL ? ext_out->lookup_dim : -1, allow_month, allow_ext, spine_cell_keys != NIL,
						 &kcov, &is_mon, &base_out->key_ecol[i], &kp, ext_out) ||
			(is_mon && outer_month_idx >= 0))
			return false;
		outer_cov.elem |= kcov.elem;
		outer_cov.rdim |= kcov.rdim;
		outer_cov.lookup |= kcov.lookup;
		outer_cov.month |= kcov.month;
		if (outer->nsets == 0 || ((common_mask >> i) & 1))
		{
			common_outer_cov.elem |= kcov.elem;
			common_outer_cov.rdim |= kcov.rdim;
			common_outer_cov.lookup |= kcov.lookup;
			common_outer_cov.month |= kcov.month;
			if (ext_out != NULL && kp.kind == STWO_KEY_DIM)
				ext_out->common_lookup_pay_mask |= UINT32_C(1) << kp.pay;
		}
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
			const int	okey = spine_join_keys != NIL && s < list_length(spine_join_keys)
				? spine_key_in_outer(outer, outer_inputs, (const Node *) list_nth(spine_join_keys, s)) : -1;
			TwoCover	kcov = {0};
			int			dummy = -1;
			bool		is_mon = false;

			if (!two_map_key(NULL, 0, ck, inner, sub_tlist, inner_tlist, rdim, ext_out->lookup_dim,
							 allow_month, allow_ext, false, &kcov, &is_mon,
							 &dummy, &ext_out->spine_keys[ext_out->n_spine_keys++], ext_out))
				return false;
			if (okey >= 0)
			{
				outer_cov.elem |= kcov.elem;
				outer_cov.rdim |= kcov.rdim;
				outer_cov.lookup |= kcov.lookup;
				outer_cov.month |= kcov.month;
				if (outer->nsets == 0 || ((common_mask >> okey) & 1))
				{
					common_outer_cov.elem |= kcov.elem;
					common_outer_cov.rdim |= kcov.rdim;
					common_outer_cov.lookup |= kcov.lookup;
					common_outer_cov.month |= kcov.month;
				}
			}
		}
	}
	base_out->outer_dims = outer_cov.elem;
	if (ext_out != NULL)
		ext_out->common_lookup_pay_mask = common_outer_cov.lookup;
	covers_all = (inner_cov.elem & ~common_outer_cov.elem) == 0 && (inner_cov.rdim & ~common_outer_cov.rdim) == 0 &&
		(outer->nsets > 0 || (inner_cov.lookup & ~outer_cov.lookup) == 0) && (!inner_cov.month || common_outer_cov.month);
	base_out->naggs = outer->naggs;
	for (int j = 0; j < outer->naggs; j++)
	{
		const SiftAggCall *oa = &outer->agg[j];
		const Node *expr = NULL;

		if (oa->kind != SAGG_COUNT_STAR && oa->kind != SAGG_GROUPING)
		{
			if (oa->arg.attno < 1 || oa->arg.attno > list_length(outer_inputs))
				return false;
			expr = (const Node *) list_nth(outer_inputs, oa->arg.attno - 1);
		}
		if (!two_map_agg(outer, j, expr, sub_tlist, inner_tlist, inner, id_attno, covers_all, allow_ext, base_out, ext_out))
			return false;
	}
	return true;
}

bool
sift_agg_two_ext_plan_f2(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						  const List *sub_tlist, const List *inner_tlist, int id_attno, int unused_left_dim,
						  bool allow_vqual, bool allow_month, const List *spine_cell_keys,
						  const List *spine_join_keys, SiftTwoExtPlan *out)
{
	return plan_two_cells(outer, outer_inputs, inner, sub_tlist, inner_tlist, id_attno, unused_left_dim,
						  allow_vqual, allow_month, true, spine_cell_keys, spine_join_keys, NULL, &out->base, out);
}

bool
sift_agg_two_cells_plan_f2(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						   const List *sub_tlist, const List *inner_tlist, int id_attno,
						   bool allow_vqual, bool allow_month, int *month_key_idx_out, SiftTwoCellsPlan *out)
{
	return plan_two_cells(outer, outer_inputs, inner, sub_tlist, inner_tlist, id_attno, -1,
						  allow_vqual, allow_month, false, NIL, NIL, month_key_idx_out, out, NULL);
}

bool
sift_agg_two_cells_plan(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
						const List *sub_tlist, const List *inner_tlist, int id_attno, SiftTwoCellsPlan *out)
{
	return sift_agg_two_cells_plan_f2(outer, outer_inputs, inner, sub_tlist, inner_tlist, id_attno,
									  false, false, NULL, out);
}
