/*
 * agg/unnest/month_shift.c - shared shifted-month derive and jexpr recognizer for map_preagg and two_preagg (agg/unnest/cells.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/expr/pg.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"

static bool
shifted_month_interval_ok(const Interval *iv)
{
	return !INTERVAL_NOT_FINITE(iv) && iv->time == 0 && iv->day == 0 &&
		iv->month >= -12000 && iv->month <= 12000;
}

static bool
match_month_trunc(const Node *n, const SiftAggCol *cols, int ncols, SiftAggCol *date_col_out, int *col_idx_out)
{
	const FuncExpr *date_cast,
			   *trunc,
			   *tz_cast;
	const Const *unit;
	const Var  *v;
	const SiftAggCol *dc;
	char	   *unit_str;
	bool		is_month;

	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, FuncExpr))
		return false;
	date_cast = (const FuncExpr *) n;
	if (date_cast->funcid != F_DATE_TIMESTAMPTZ || list_length(date_cast->args) != 1)
		return false;

	n = sift_agg_cells_strip_relabel((const Node *) linitial(date_cast->args));
	if (n == NULL || !IsA(n, FuncExpr))
		return false;
	trunc = (const FuncExpr *) n;
	if (trunc->funcid != F_DATE_TRUNC_TEXT_TIMESTAMPTZ || list_length(trunc->args) != 2)
		return false;

	n = sift_agg_cells_strip_relabel((const Node *) linitial(trunc->args));
	if (n == NULL || !IsA(n, Const))
		return false;
	unit = (const Const *) n;
	if (unit->constisnull || unit->consttype != TEXTOID)
		return false;
	unit_str = TextDatumGetCString(unit->constvalue);
	is_month = pg_strcasecmp(unit_str, "month") == 0;
	pfree(unit_str);
	if (!is_month)
		return false;

	n = sift_agg_cells_strip_relabel((const Node *) lsecond(trunc->args));
	if (n == NULL || !IsA(n, FuncExpr))
		return false;
	tz_cast = (const FuncExpr *) n;
	if (tz_cast->funcid != F_TIMESTAMPTZ_DATE || list_length(tz_cast->args) != 1)
		return false;

	n = sift_agg_cells_strip_relabel((const Node *) linitial(tz_cast->args));
	if (n == NULL || !IsA(n, Var))
		return false;
	v = (const Var *) n;
	if (v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 || v->varattno < 1 || v->varattno > ncols)
		return false;

	dc = &cols[v->varattno - 1];
	if (dc->derive != 0 || dc->src != SAGG_SRC_ATTR || dc->attno <= 0 || dc->scale != 0 ||
		dc->jleaf != 0 || dc->jtype || dc->jsonb_cast || dc->jmember != 0 || dc->jint || dc->typid != DATEOID)
		return false;
	if (date_col_out != NULL)
		*date_col_out = *dc;
	if (col_idx_out != NULL)
		*col_idx_out = v->varattno - 1;
	return true;
}

static bool
split_shifted_month_op(const Node *expr, const Node **dt_out, const Node **iv_out)
{
	const Node *n = sift_agg_cells_strip_relabel(expr);
	const FuncExpr *outer_cast;
	const OpExpr *op;
	Oid			opfn;

	if (n == NULL || !IsA(n, FuncExpr) || exprType(n) != DATEOID)
		return false;
	outer_cast = (const FuncExpr *) n;
	if (outer_cast->funcid != F_DATE_TIMESTAMP || list_length(outer_cast->args) != 1)
		return false;

	n = sift_agg_cells_strip_relabel((const Node *) linitial(outer_cast->args));
	if (n == NULL || !IsA(n, OpExpr))
		return false;
	op = (const OpExpr *) n;
	if (list_length(op->args) != 2)
		return false;
	opfn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
	if (opfn == F_DATE_PL_INTERVAL)
	{
		*dt_out = (const Node *) linitial(op->args);
		*iv_out = (const Node *) lsecond(op->args);
		return true;
	}
	if (opfn == F_INTERVAL_PL_DATE)
	{
		*iv_out = (const Node *) linitial(op->args);
		*dt_out = (const Node *) lsecond(op->args);
		return true;
	}
	return false;
}

bool
sift_agg_shifted_month_derive(const SiftAggSpec *spec, int derive_idx, int rdim,
							  SiftAggCol *date_col_out, int *iv_pay_out, Interval *const_iv_out)
{
	const SiftAggDerive *d;
	SiftAggPgItem it;
	const Node *dt_node,
			   *iv_node;
	SiftAggCol	date_col;

	(void) rdim;
	if (spec == NULL || derive_idx < 0 || derive_idx >= spec->nderive)
		return false;
	d = &spec->derive[derive_idx];
	if (d->kind != SVD_PG_EXPR || d->aux < 0 || d->aux >= list_length(spec->pgexpr))
		return false;
	sift_agg_pgexpr_item(spec, d, &it);
	if (it.restype != DATEOID || it.nin != 1)
		return false;
	if (!split_shifted_month_op((const Node *) it.expr, &dt_node, &iv_node))
		return false;
	if (!match_month_trunc(dt_node, it.col, it.nin, &date_col, NULL))
		return false;

	iv_node = sift_agg_cells_strip_relabel(iv_node);
	if (iv_node != NULL && IsA(iv_node, Const))
	{
		const Const *c = (const Const *) iv_node;
		const Interval *iv;

		if (c->constisnull || c->consttype != INTERVALOID)
			return false;
		iv = DatumGetIntervalP(c->constvalue);
		if (!shifted_month_interval_ok(iv))
			return false;
		if (date_col_out != NULL)
			*date_col_out = date_col;
		if (iv_pay_out != NULL)
			*iv_pay_out = -1;
		if (const_iv_out != NULL)
			*const_iv_out = *iv;
		return true;
	}
	return false;
}

bool
sift_agg_shifted_month_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim,
							 int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out)
{
	const SiftAggExt *x = spec != NULL ? spec->ext : NULL;
	const Node *expr,
			   *dt_node,
			   *iv_node;
	int			date_rcol;

	if (x == NULL || jexpr_idx < 0 || jexpr_idx >= list_length(x->jexpr))
		return false;
	expr = (const Node *) list_nth(x->jexpr, jexpr_idx);
	if (!split_shifted_month_op(expr, &dt_node, &iv_node))
		return false;
	if (!match_month_trunc(dt_node, x->rcol, x->nrcol, NULL, &date_rcol))
		return false;

	iv_node = sift_agg_cells_strip_relabel(iv_node);
	if (iv_node != NULL && IsA(iv_node, Const))
	{
		const Const *c = (const Const *) iv_node;
		const Interval *iv;

		if (c->constisnull || c->consttype != INTERVALOID)
			return false;
		iv = DatumGetIntervalP(c->constvalue);
		if (!shifted_month_interval_ok(iv))
			return false;
		if (date_rcol_out != NULL)
			*date_rcol_out = date_rcol;
		if (iv_pay_out != NULL)
			*iv_pay_out = -1;
		if (const_iv_out != NULL)
			*const_iv_out = *iv;
		return true;
	}
	if (iv_node != NULL && IsA(iv_node, Var))
	{
		const Var  *v = (const Var *) iv_node;
		const SiftAggCol *ic;

		if (rdim < 0 || rdim >= x->ndims || v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
			v->varattno < 1 || v->varattno > x->nrcol)
			return false;
		ic = &x->rcol[v->varattno - 1];
		if (ic->derive != 0 || ic->src != SAGG_SRC_DIM || ic->dim != rdim || ic->slot < 0 ||
			ic->typid != INTERVALOID || (ic->scale != 0 && ic->scale != SIFT_AGG_SCALE_DATUM) ||
			x->dim[rdim].mode != SAGG_J_RANGE_SMALL || ic->slot >= x->dim[rdim].npay ||
			x->dim[rdim].ptype[ic->slot] != INTERVALOID)
			return false;
		if (date_rcol_out != NULL)
			*date_rcol_out = date_rcol;
		if (iv_pay_out != NULL)
			*iv_pay_out = ic->slot;
		if (const_iv_out != NULL)
			memset(const_iv_out, 0, sizeof(*const_iv_out));
		return true;
	}
	return false;
}
