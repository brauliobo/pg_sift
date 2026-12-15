/*
 * agg/unnest/month_shift.c - shared shifted-month derive and jexpr recognizer for map_preagg and two_preagg (agg/unnest/cells.h).
 */
#include "postgres.h"

#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "optimizer/optimizer.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"

#include "agg/expr/pg.h"
#include "agg/star/dense.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "agg/win/datebin.h"
#include "core/calendar.h"
#include "core/zoneoff.h"

int64
sift_agg_month_unit_stride(SiftMonthUnit unit)
{
	switch (unit)
	{
		case SIFT_MUNIT_DAY:		return SIFT_DATEBIN_DAY;
		case SIFT_MUNIT_WEEK:		return SIFT_DATEBIN_WEEK;
		case SIFT_MUNIT_QUARTER:	return SIFT_DATEBIN_QUARTER;
		case SIFT_MUNIT_YEAR:		return SIFT_DATEBIN_YEAR;
		default:					return SIFT_DATEBIN_MONTH;
	}
}

bool
sift_agg_shift_interval_ok(const Interval *iv)
{
	return !INTERVAL_NOT_FINITE(iv) && iv->time == 0 &&
		iv->month >= -12000 && iv->month <= 12000 &&
		iv->day >= -365000 && iv->day <= 365000;
}

bool
sift_agg_shift_date(int32 d0, const Interval *iv, int32 *out)
{
	int64		res;

	if (d0 < SIFT_DATEBIN_MONTH_DAY_MIN || d0 > SIFT_DATEBIN_MONTH_DAY_MAX ||
		!sift_agg_shift_interval_ok(iv))
		return false;
	if (iv->month == 0)
		res = (int64) d0 + iv->day;
	else
	{
		static const uint8 mdays[2][12] = {
			{31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31},
			{31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31}
		};
		int			y, m, dom, m2, leap, maxd;
		int64		total_m, y2;

		j2date(d0 + POSTGRES_EPOCH_JDATE, &y, &m, &dom);
		total_m = (int64) (y - 2000) * 12 + (m - 1) + iv->month;
		y2 = 2000 + sift_pag_floor_div(total_m, 12);
		m2 = (int) (total_m - (y2 - 2000) * 12) + 1;
		if (y2 < -4712 || y2 > 294275)
			return false;
		leap = (y2 % 4 == 0 && (y2 % 100 != 0 || y2 % 400 == 0)) ? 1 : 0;
		maxd = mdays[leap][m2 - 1];
		if (dom > maxd)
			dom = maxd;
		res = (int64) (date2j((int) y2, m2, dom) - POSTGRES_EPOCH_JDATE) + iv->day;
	}
	if (res < SIFT_DATEBIN_MONTH_DAY_MIN || res > SIFT_DATEBIN_MONTH_DAY_MAX)
		return false;
	if (out != NULL)
		*out = (int32) res;
	return true;
}

static const FuncExpr *
strip_func(const Node *n, Oid fnid, int nargs)
{
	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, FuncExpr))
		return NULL;
	const FuncExpr *f = (const FuncExpr *) n;

	return f->funcid == fnid && list_length(f->args) == nargs ? f : NULL;
}

static bool
match_date_var(const Node *n, const SiftAggCol *cols, int ncols, SiftMonthUnit munit,
			   SiftMonthUnit *unit_out, SiftAggCol *date_col_out, int *col_idx_out)
{
	const Var  *v;
	const SiftAggCol *dc;

	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, Var))
		return false;
	v = (const Var *) n;
	if (v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 || v->varattno < 1 || v->varattno > ncols)
		return false;
	dc = &cols[v->varattno - 1];
	if (dc->derive != 0 || dc->src != SAGG_SRC_ATTR || dc->attno <= 0 || dc->scale != 0 ||
		dc->jleaf != 0 || dc->jtype || dc->jsonb_cast || dc->jmember != 0 || dc->jint || dc->typid != DATEOID)
		return false;
	if (unit_out != NULL)
		*unit_out = munit;
	if (date_col_out != NULL)
		*date_col_out = *dc;
	if (col_idx_out != NULL)
		*col_idx_out = v->varattno - 1;
	return true;
}

static bool
match_month_trunc(const Node *n, const SiftAggCol *cols, int ncols,
				  SiftMonthUnit *unit_out, SiftAggCol *date_col_out, int *col_idx_out)
{
	const FuncExpr *date_cast,
			   *trunc,
			   *source_cast;
	const Const *unit;
	char	   *unit_str;
	SiftMonthUnit munit;
	bool		tz;

	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || !IsA(n, FuncExpr))
		return false;
	date_cast = (const FuncExpr *) n;
	tz = date_cast->funcid == F_DATE_TIMESTAMPTZ;
	if ((!tz && date_cast->funcid != F_DATE_TIMESTAMP) || list_length(date_cast->args) != 1)
		return false;

	trunc = strip_func((const Node *) linitial(date_cast->args),
					   tz ? F_DATE_TRUNC_TEXT_TIMESTAMPTZ : F_DATE_TRUNC_TEXT_TIMESTAMP, 2);
	if (trunc == NULL)
		return false;

	n = sift_agg_cells_strip_relabel((const Node *) linitial(trunc->args));
	if (n == NULL || !IsA(n, Const))
		return false;
	unit = (const Const *) n;
	if (unit->constisnull || unit->consttype != TEXTOID)
		return false;
	unit_str = TextDatumGetCString(unit->constvalue);
	if (pg_strcasecmp(unit_str, "day") == 0)
		munit = SIFT_MUNIT_DAY;
	else if (pg_strcasecmp(unit_str, "week") == 0)
		munit = SIFT_MUNIT_WEEK;
	else if (pg_strcasecmp(unit_str, "month") == 0)
		munit = SIFT_MUNIT_MONTH;
	else if (pg_strcasecmp(unit_str, "quarter") == 0)
		munit = SIFT_MUNIT_QUARTER;
	else if (pg_strcasecmp(unit_str, "year") == 0)
		munit = SIFT_MUNIT_YEAR;
	else
	{
		pfree(unit_str);
		return false;
	}
	pfree(unit_str);

	source_cast = strip_func((const Node *) lsecond(trunc->args),
							 tz ? F_TIMESTAMPTZ_DATE : F_TIMESTAMP_DATE, 1);
	return source_cast != NULL &&
		match_date_var((const Node *) linitial(source_cast->args), cols, ncols, munit,
					   unit_out, date_col_out, col_idx_out);
}

static bool
split_shifted_month_op(const Node *expr, const Node **dt_out, const Node **iv_out,
					   bool *int_days_out, bool *neg_days_out)
{
	const Node *n = sift_agg_cells_strip_relabel(expr);
	const FuncExpr *outer_cast;
	const OpExpr *op;
	Oid			opfn;

	*int_days_out = false;
	*neg_days_out = false;
	if (n == NULL || exprType(n) != DATEOID)
		return false;
	if (IsA(n, OpExpr))
	{
		op = (const OpExpr *) n;
		if (list_length(op->args) != 2)
			return false;
		opfn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
		if (opfn == F_DATE_PLI || opfn == F_DATE_MII)
		{
			*dt_out = (const Node *) linitial(op->args);
			*iv_out = (const Node *) lsecond(op->args);
			*int_days_out = true;
			*neg_days_out = (opfn == F_DATE_MII);
			return true;
		}
		if (opfn == F_INTEGER_PL_DATE)
		{
			*iv_out = (const Node *) linitial(op->args);
			*dt_out = (const Node *) lsecond(op->args);
			*int_days_out = true;
			return true;
		}
		return false;
	}
	if (!IsA(n, FuncExpr))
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

/*
 * expr as a calendar truncation (or shifted date) of a date column of cols, maybe shifted by an interval: a constant one
 * (*const_iv, bounded when check_iv_bound) or a Var (*iv_var); a zero *const_iv and no *iv_var when not shifted.
 */
static bool
match_month_expr(const Node *expr, const SiftAggCol *cols, int ncols, bool check_iv_bound, SiftMonthUnit *munit, SiftAggCol *date_col,
				 int *date_idx, const Var **iv_var, Interval *const_iv)
{
	const Node *dt_node,
			   *iv_node;
	bool		int_days = false,
				neg_days = false;

	*iv_var = NULL;
	memset(const_iv, 0, sizeof(*const_iv));
	if (!split_shifted_month_op(expr, &dt_node, &iv_node, &int_days, &neg_days))
		return match_month_trunc(expr, cols, ncols, munit, date_col, date_idx);
	if (!match_month_trunc(dt_node, cols, ncols, munit, date_col, date_idx) &&
		!match_date_var(dt_node, cols, ncols, SIFT_MUNIT_DAY, munit, date_col, date_idx))
		return false;
	iv_node = sift_agg_cells_strip_relabel(iv_node);
	if (int_days)
	{
		if (iv_node != NULL && IsA(iv_node, Const))
		{
			const Const *c = (const Const *) iv_node;
			int64		days;

			if (c->constisnull || c->consttype != INT4OID)
				return false;
			days = (int64) DatumGetInt32(c->constvalue);
			if (neg_days)
				days = -days;
			if (days < -365000 || days > 365000)
				return false;
			const_iv->day = (int32) days;
			return true;
		}
		if (neg_days)
			return false;
		*iv_var = iv_node != NULL && IsA(iv_node, Var) ? (const Var *) iv_node : NULL;
		return *iv_var != NULL;
	}
	if (iv_node != NULL && IsA(iv_node, Const))
	{
		const Const *c = (const Const *) iv_node;
		const Interval *iv;

		if (c->constisnull || c->consttype != INTERVALOID)
			return false;
		iv = DatumGetIntervalP(c->constvalue);
		if (check_iv_bound ? !sift_agg_shift_interval_ok(iv) : (INTERVAL_NOT_FINITE(iv) || iv->time != 0))
			return false;
		*const_iv = *iv;
		return true;
	}
	*iv_var = iv_node != NULL && IsA(iv_node, Var) ? (const Var *) iv_node : NULL;
	return *iv_var != NULL;
}

bool
sift_agg_month_expr_derive(const SiftAggSpec *spec, int derive_idx, int rdim,
						   SiftMonthUnit *unit_out, SiftAggCol *date_col_out,
						   int *iv_pay_out, Interval *const_iv_out)
{
	const SiftAggDerive *d;
	SiftAggPgItem it;
	const Var  *iv_var;
	SiftAggCol	date_col;
	SiftMonthUnit munit;
	Interval	iv;

	(void) rdim;
	if (spec == NULL || derive_idx < 0 || derive_idx >= spec->nderive)
		return false;
	d = &spec->derive[derive_idx];
	if (d->kind != SVD_PG_EXPR || d->aux < 0 || d->aux >= list_length(spec->pgexpr))
		return false;
	sift_agg_pgexpr_item(spec, d, &it);
	if (it.restype != DATEOID || it.nin != 1 ||
		!match_month_expr((const Node *) it.expr, it.col, it.nin, true, &munit, &date_col, NULL, &iv_var, &iv) || iv_var != NULL)
		return false;
	if (unit_out != NULL)
		*unit_out = munit;
	if (date_col_out != NULL)
		*date_col_out = date_col;
	if (iv_pay_out != NULL)
		*iv_pay_out = -1;
	if (const_iv_out != NULL)
		*const_iv_out = iv;
	return true;
}

bool
sift_agg_month_expr_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim, bool check_iv_bound,
						  SiftMonthUnit *unit_out, int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out)
{
	const SiftAggExt *x = spec != NULL ? spec->ext : NULL;
	const Var  *v;
	int			date_rcol,
				iv_pay = -1;
	SiftMonthUnit munit;
	Interval	iv;

	if (x == NULL || jexpr_idx < 0 || jexpr_idx >= list_length(x->jexpr) ||
		!match_month_expr((const Node *) list_nth(x->jexpr, jexpr_idx), x->rcol, x->nrcol, check_iv_bound, &munit, NULL, &date_rcol, &v, &iv))
		return false;
	if (v != NULL)
	{
		const SiftAggCol *ic;

		if (rdim < 0 || rdim >= x->ndims || v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
			v->varattno < 1 || v->varattno > x->nrcol)
			return false;
		ic = &x->rcol[v->varattno - 1];
		if (ic->derive != 0 || ic->src != SAGG_SRC_DIM || ic->dim != rdim || ic->slot < 0 ||
			(ic->typid != INTERVALOID && ic->typid != INT4OID) ||
			(ic->scale != 0 && ic->scale != SIFT_AGG_SCALE_DATUM) ||
			x->dim[rdim].mode != SAGG_J_RANGE_SMALL || ic->slot >= x->dim[rdim].npay ||
			x->dim[rdim].ptype[ic->slot] != ic->typid)
			return false;
		iv_pay = ic->slot;
	}
	if (unit_out != NULL)
		*unit_out = munit;
	if (date_rcol_out != NULL)
		*date_rcol_out = date_rcol;
	if (iv_pay_out != NULL)
		*iv_pay_out = iv_pay;
	if (const_iv_out != NULL)
		*const_iv_out = iv;
	return true;
}

static bool
date_is_month_start(DateADT d)
{
	int			y,
				m,
				day;

	if (DATE_NOT_FINITE(d))
		return false;
	j2date(d + POSTGRES_EPOCH_JDATE, &y, &m, &day);
	return day == 1;
}

static bool
extract_unit_month_inv(const Node *unit_node)
{
	const Const *c;
	char	   *s;
	bool		ok;

	unit_node = sift_agg_cells_strip_relabel(unit_node);
	if (unit_node == NULL || !IsA(unit_node, Const))
		return false;
	c = (const Const *) unit_node;
	if (c->constisnull || c->consttype != TEXTOID)
		return false;
	s = TextDatumGetCString(c->constvalue);
	ok = pg_strcasecmp(s, "month") == 0 || pg_strcasecmp(s, "quarter") == 0 ||
		pg_strcasecmp(s, "year") == 0 || pg_strcasecmp(s, "decade") == 0 ||
		pg_strcasecmp(s, "century") == 0 || pg_strcasecmp(s, "millennium") == 0;
	pfree(s);
	return ok;
}

static bool
node_is_date_var(const Node *n, int date_attno, bool allow_ts_cast)
{
	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL)
		return false;
	if (allow_ts_cast && IsA(n, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) n;

		if ((f->funcid == F_TIMESTAMP_DATE || f->funcid == F_TIMESTAMPTZ_DATE) && list_length(f->args) == 1)
			n = sift_agg_cells_strip_relabel((const Node *) linitial(f->args));
	}
	if (n == NULL || !IsA(n, Var))
		return false;
	{
		const Var  *v = (const Var *) n;

		return v->varno == SIFT_AGG_PGX_RELID && v->varlevelsup == 0 && v->varattno == date_attno;
	}
}

static bool month_inv_node(const Node *n, const SiftAggCol *cols, int ncols, int date_attno);

static bool
month_inv_list(const List *args, const SiftAggCol *cols, int ncols, int date_attno)
{
	foreach_ptr(Node, arg, args)
		if (!month_inv_node(arg, cols, ncols, date_attno))
			return false;
	return true;
}

static bool
month_inv_node(const Node *n, const SiftAggCol *cols, int ncols, int date_attno)
{
	n = sift_agg_cells_strip_relabel(n);
	if (n == NULL || IsA(n, Const) || IsA(n, Param) || IsA(n, CaseTestExpr))
		return true;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == SIFT_AGG_PGX_RELID && v->varlevelsup == 0 && v->varattno == date_attno)
			return false;
		return true;
	}
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) n;
		int			cidx = -1;

		SiftMonthUnit munit = SIFT_MUNIT_MONTH;

		if (match_month_trunc(n, cols, ncols, &munit, NULL, &cidx) && cidx + 1 == date_attno &&
			munit != SIFT_MUNIT_DAY && munit != SIFT_MUNIT_WEEK)
			return true;
		if ((f->funcid == F_EXTRACT_TEXT_DATE || f->funcid == F_DATE_PART_TEXT_DATE ||
			 f->funcid == F_EXTRACT_TEXT_TIMESTAMP || f->funcid == F_DATE_PART_TEXT_TIMESTAMP ||
			 f->funcid == F_EXTRACT_TEXT_TIMESTAMPTZ || f->funcid == F_DATE_PART_TEXT_TIMESTAMPTZ) &&
			list_length(f->args) == 2 &&
			extract_unit_month_inv((const Node *) linitial(f->args)) &&
			node_is_date_var((const Node *) lsecond(f->args), date_attno,
							 f->funcid != F_EXTRACT_TEXT_DATE && f->funcid != F_DATE_PART_TEXT_DATE))
			return true;
		if ((f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP || f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ) &&
			list_length(f->args) == 2 &&
			extract_unit_month_inv((const Node *) linitial(f->args)) &&
			node_is_date_var((const Node *) lsecond(f->args), date_attno, true))
			return true;
		if (func_volatile(f->funcid) == PROVOLATILE_VOLATILE)
			return false;
		return month_inv_list(f->args, cols, ncols, date_attno);
	}
	if (IsA(n, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) n;
		const Oid	opfn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);

		if (list_length(op->args) == 2 &&
			(opfn == F_DATE_GE || opfn == F_DATE_LT || opfn == F_DATE_LE || opfn == F_DATE_GT))
		{
			const Node *a = sift_agg_cells_strip_relabel((const Node *) linitial(op->args));
			const Node *b = sift_agg_cells_strip_relabel((const Node *) lsecond(op->args));
			const Const *c = NULL;
			bool		add_one = false;

			if (node_is_date_var(a, date_attno, false) && b != NULL && IsA(b, Const))
			{
				c = (const Const *) b;
				add_one = (opfn == F_DATE_LE || opfn == F_DATE_GT);
			}
			else if (node_is_date_var(b, date_attno, false) && a != NULL && IsA(a, Const))
			{
				c = (const Const *) a;
				add_one = (opfn == F_DATE_GE || opfn == F_DATE_LT);
			}
			if (c != NULL && !c->constisnull && c->consttype == DATEOID)
			{
				DateADT		d = DatumGetDateADT(c->constvalue);

				if (!DATE_NOT_FINITE(d) && (!add_one || d < PG_INT32_MAX - 1))
					if (date_is_month_start(add_one ? d + 1 : d))
						return true;
			}
		}
		if (!OidIsValid(opfn) || func_volatile(opfn) == PROVOLATILE_VOLATILE)
			return false;
		return month_inv_list(op->args, cols, ncols, date_attno);
	}
	if (IsA(n, CaseExpr))
	{
		const CaseExpr *ce = (const CaseExpr *) n;

		if (!month_inv_node((const Node *) ce->arg, cols, ncols, date_attno) ||
			!month_inv_node((const Node *) ce->defresult, cols, ncols, date_attno))
			return false;
		foreach_node(CaseWhen, w, ce->args)
			if (!month_inv_node((const Node *) w->expr, cols, ncols, date_attno) ||
				!month_inv_node((const Node *) w->result, cols, ncols, date_attno))
				return false;
		return true;
	}
	if (IsA(n, BoolExpr))
		return month_inv_list(((const BoolExpr *) n)->args, cols, ncols, date_attno);
	if (IsA(n, ScalarArrayOpExpr))
		return month_inv_list(((const ScalarArrayOpExpr *) n)->args, cols, ncols, date_attno);
	if (IsA(n, NullTest))
	{
		const NullTest *nt = (const NullTest *) n;

		if (node_is_date_var((const Node *) nt->arg, date_attno, false))
			return true;
		return month_inv_node((const Node *) nt->arg, cols, ncols, date_attno);
	}
	if (IsA(n, CoalesceExpr))
		return month_inv_list(((const CoalesceExpr *) n)->args, cols, ncols, date_attno);
	if (IsA(n, ArrayExpr))
		return month_inv_list(((const ArrayExpr *) n)->elements, cols, ncols, date_attno);
	return false;
}

bool
sift_agg_month_invariant_derive(const SiftAggSpec *spec, int derive_idx)
{
	const SiftAggDerive *d;
	SiftAggPgItem it;
	int			date_attno = 0;

	if (spec == NULL || derive_idx < 0 || derive_idx >= spec->nderive)
		return false;
	d = &spec->derive[derive_idx];
	if (d->kind != SVD_PG_EXPR || d->aux < 0 || d->aux >= list_length(spec->pgexpr))
		return false;
	sift_agg_pgexpr_item(spec, d, &it);
	if (it.expr == NULL || it.nin < 1 || contain_volatile_functions((Node *) it.expr))
		return false;
	for (int c = 0; c < it.nin; c++)
	{
		const SiftAggCol *col = &it.col[c];

		if (col->derive == 0 && col->src == SAGG_SRC_ATTR && col->attno > 0 && col->scale == 0 &&
			col->jleaf == 0 && !col->jtype && !col->jsonb_cast && col->jmember == 0 && !col->jint &&
			col->typid == DATEOID)
		{
			if (date_attno != 0)
				return false;
			date_attno = c + 1;
		}
	}
	return date_attno != 0 && month_inv_node((const Node *) it.expr, it.col, it.nin, date_attno);
}

bool
sift_agg_ldim_keys_unique(const SiftStarDim *dim)
{
	if (dim->shape.nkeys == 0)
		return dim->nrows <= 1;
	if (dim->dense || dim->unique_keys)
		return true;
	for (uint32 slot = 0; slot < dim->ht_cap; slot++)
	{
		const uint32 head = dim->head[slot];

		if (head == 0 || dim->next[head - 1] == 0)
			continue;
		for (uint32 ra = head; ra != 0; ra = dim->next[ra - 1])
		{
			const uint32 a = ra - 1;

			if (dim->null[0][a])
				continue;
			for (uint32 rb = dim->next[a]; rb != 0; rb = dim->next[rb - 1])
				if (!dim->null[0][rb - 1] && dim->col[0][a] == dim->col[0][rb - 1])
					return false;
		}
	}
	return true;
}

bool
sift_agg_rdim_shift_interval(const SiftStarDim *dim, int pay, uint32 row, Interval *out)
{
	if (sift_star_pay_null(dim, pay, row))
		return false;
	if (dim->shape.pcls[pay] == SSC_INT)
		*out = (Interval) {.day = (int32) sift_star_pay_bits(dim, pay, row)};
	else
		memcpy(out, dim->arena + sift_star_pay_bits(dim, pay, row), sizeof(Interval));
	return true;
}
