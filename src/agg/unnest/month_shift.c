/*
 * agg/unnest/month_shift.c - shared shifted-month derive recognizer for map_preagg and two_preagg (agg/unnest/cells.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/expr/pg.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"

static bool
match_month_trunc(const Node *n, const SiftAggPgItem *it, SiftAggCol *date_col_out)
{
	const FuncExpr *date_cast;
	const FuncExpr *trunc;
	const FuncExpr *tz_cast;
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
	if (v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 || v->varattno < 1 || v->varattno > it->nin)
		return false;

	dc = &it->col[v->varattno - 1];
	if (dc->derive != 0 || dc->src != SAGG_SRC_ATTR || dc->attno <= 0 || dc->scale != 0 ||
		dc->jleaf != 0 || dc->jtype || dc->jsonb_cast || dc->jmember != 0 || dc->jint || dc->typid != DATEOID)
		return false;
	*date_col_out = *dc;
	return true;
}

bool
sift_agg_shifted_month_derive(const SiftAggSpec *spec, int derive_idx, int rdim,
							  SiftAggCol *date_col_out, int *iv_pay_out, Interval *const_iv_out)
{
	const SiftAggDerive *d;
	SiftAggPgItem it;
	const Node *n;
	const FuncExpr *outer_cast;
	const OpExpr *op;
	Oid			opfn;
	const Node *dt_node;
	const Node *iv_node;
	SiftAggCol	date_col;

	if (spec == NULL || derive_idx < 0 || derive_idx >= spec->nderive)
		return false;
	d = &spec->derive[derive_idx];
	if (d->kind != SVD_PG_EXPR || d->aux < 0 || d->aux >= list_length(spec->pgexpr))
		return false;
	sift_agg_pgexpr_item(spec, d, &it);
	if (it.restype != DATEOID || it.nin < 1 || it.nin > 2)
		return false;

	n = sift_agg_cells_strip_relabel((const Node *) it.expr);
	if (n == NULL || !IsA(n, FuncExpr))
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
		dt_node = (const Node *) linitial(op->args);
		iv_node = (const Node *) lsecond(op->args);
	}
	else if (opfn == F_INTERVAL_PL_DATE)
	{
		iv_node = (const Node *) linitial(op->args);
		dt_node = (const Node *) lsecond(op->args);
	}
	else
		return false;

	if (!match_month_trunc(dt_node, &it, &date_col))
		return false;

	iv_node = sift_agg_cells_strip_relabel(iv_node);
	if (iv_node != NULL && IsA(iv_node, Const))
	{
		const Const *c = (const Const *) iv_node;
		const Interval *iv;

		if (it.nin != 1 || c->constisnull || c->consttype != INTERVALOID)
			return false;
		iv = DatumGetIntervalP(c->constvalue);
		if (INTERVAL_NOT_FINITE(iv))
			return false;
		if (date_col_out != NULL)
			*date_col_out = date_col;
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

		if (rdim < 0 || it.nin != 2 || v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
			v->varattno < 1 || v->varattno > it.nin)
			return false;
		ic = &it.col[v->varattno - 1];
		if (ic->derive != 0 || ic->src != SAGG_SRC_DIM || (ic->dim != rdim && ic->dim != 0) ||
			ic->slot < 0 || ic->typid != INTERVALOID || ic->scale != 0)
			return false;
		if (spec->ext == NULL || rdim >= spec->ext->ndims || spec->ext->dim[rdim].mode != SAGG_J_RANGE_SMALL ||
			ic->slot >= spec->ext->dim[rdim].npay || spec->ext->dim[rdim].ptype[ic->slot] != INTERVALOID)
			return false;
		if (date_col_out != NULL)
			*date_col_out = date_col;
		if (iv_pay_out != NULL)
			*iv_pay_out = ic->slot;
		if (const_iv_out != NULL)
			memset(const_iv_out, 0, sizeof(*const_iv_out));
		return true;
	}
	return false;
}
