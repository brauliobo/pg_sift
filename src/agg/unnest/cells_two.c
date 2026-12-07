/*
 * agg/unnest/cells_two.c - two-level post-cube re-aggregation eligibility over per-fact element cubes (agg/unnest/cells.h).
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"

#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/settings.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/jsonb.h"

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
resolve_sub_var(const Node *n, const List *sub_tlist, const List *inner_tlist, const SiftAggSpec *inner, bool *is_key, int *idx, int *sub_attno)
{
	const Var  *v;
	const TargetEntry *te1;
	const TargetEntry *te2;
	const Var  *v1;
	const Var  *v2;

	n = sift_agg_cells_strip_relabel(n);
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
		v1 = (const Var *) sift_agg_cells_strip_relabel((const Node *) te1->expr);
		if (v1 == NULL || !IsA(v1, Var) || v1->varattno < 1)
			return false;
	}
	else
		v1 = v;
	te2 = get_tle_by_resno((List *) inner_tlist, v1->varattno);
	if (te2 == NULL)
		return false;
	v2 = (const Var *) sift_agg_cells_strip_relabel((const Node *) te2->expr);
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

	n = sift_agg_cells_strip_relabel(n);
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
two_inner_ok(const SiftAggSpec *inner, bool allow_vqual, bool allow_month, uint64 *elem_dims)
{
	const SiftAggExt *x = inner->ext;
	int			nmonth = 0;

	if (inner->nfilters != 0 || inner->nbins > (allow_month ? 1 : 0) || inner->nfuncs != 0 || inner->nderive != 0 || inner->nsets != 0 ||
		inner->text_queries != NIL || inner->jsonqual != NIL || (!allow_vqual && inner->vqual != NIL) || inner->genref != NIL ||
		inner->constant_groups || inner->lock_k != 0 || inner->rows || inner->affine || inner->tid_range || inner->indexqual != NIL)
		return false;
	if (x == NULL || !x->unnest || !sift_agg_cells_filter_dims(x) || x->nrcol != 0 || x->ntests != 0 || x->resid != NIL || x->jexpr != NIL ||
		x->elem.left || x->elem.semi || sift_agg_elem_null_cast_raises(&x->elem, 1) || sift_agg_cells_may_raise(inner))
		return false;
	if (inner->vqual != NIL && !sift_agg_cells_vqual_ok(inner, sift_agg_cells_range_dim(x)))
		return false;
	for (int c = 0; c < x->elem.ncols; c++)
		if (x->elem.col_leaf[c] == SIFT_AGG_ORD_LEAF || x->elem.col_kind[c] || sift_agg_elem_int_bits(&x->elem, c) > 0)
			return false;
	const int	rdim = sift_agg_cells_range_dim(x);

	*elem_dims = 0;
	for (int i = 0; i < inner->nkeys; i++)
	{
		const SiftAggCol *k = &inner->key[i];

		if (k->derive != 0)
			return false;
		if (k->src == SAGG_SRC_ELEM)
			*elem_dims |= UINT64CONST(1) << k->slot;
		else if (rdim >= 0 && k->src == SAGG_SRC_DIM && k->dim == rdim && k->scale == 0 &&
				 sift_agg_type_native(k->typid) && !sift_agg_key_generic(inner, k))
			continue;
		else if (k->src == SAGG_SRC_ATTR && k->scale == 0 && k->jleaf == 0 && !k->jtype && !k->jsonb_cast && !k->jmember && !k->jint)
		{
			if (sift_agg_key_bin(inner, i) != NULL)
			{
				if (!allow_month || !sift_agg_cells_month_key_ok(inner, i) || ++nmonth > 1)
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
		res = sift_agg_cells_strip_relabel(res);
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
		expr = sift_agg_cells_strip_relabel(expr);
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
		rdim = sift_agg_cells_range_dim(inner->ext);
		for (int i = 0; i < inner->nkeys; i++)
		{
			if (rdim >= 0 && inner->key[i].src == SAGG_SRC_DIM && inner->key[i].dim == rdim)
				inner_rdim_pay |= UINT32_C(1) << inner->key[i].slot;
			else if (allow_month && sift_agg_cells_month_key_ok(inner, i))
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
			if (inner->key[idx].scale != 0 || !sift_agg_type_native(inner->key[idx].typid) ||
				sift_agg_key_generic(inner, &inner->key[idx]) || sift_agg_key_generic(outer, ok) ||
				sift_agg_key_bin(outer, i) != NULL)
			{
				ok_plan = false;
				break;
			}
			out->key_ecol[i] = -1 - inner->key[idx].slot;
			outer_rdim_pay |= UINT32_C(1) << inner->key[idx].slot;
		}
		else if (allow_month && sift_agg_cells_month_key_ok(inner, idx))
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
