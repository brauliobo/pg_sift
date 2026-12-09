#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/fmgroids.h"

#include "agg/int_bounds.h"
#include "agg/pipe.h"
#include "agg/safety.h"
#include "agg/star/dense.h"
#include "agg/win/datebin.h"
#include "col/f2/agg/unnest/two_stream.h"

static const FuncExpr *
as_call(const Node *n, Oid funcid, int nargs)
{
	if (n == NULL || !IsA(n, FuncExpr))
		return NULL;
	const FuncExpr *f = (const FuncExpr *) n;

	return f->funcid == funcid && list_length(f->args) == nargs ? f : NULL;
}

static const Node *
date_base(const Node *n, const Node **shift)
{
	const FuncExpr *date = as_call(n, F_DATE_TIMESTAMP, 1);
	const Node *arg = date != NULL ? linitial(date->args) : NULL;

	if (arg != NULL && IsA(arg, OpExpr) && list_length(((const OpExpr *) arg)->args) == 2)
	{
		const OpExpr *op = (const OpExpr *) arg;

		if (op->opfuncid == F_DATE_PL_INTERVAL || op->opfuncid == F_INTERVAL_PL_DATE)
		{
			const bool date_first = op->opfuncid == F_DATE_PL_INTERVAL;

			*shift = date_first ? lsecond(op->args) : linitial(op->args);
			return date_first ? linitial(op->args) : lsecond(op->args);
		}
	}
	return n;
}

static bool
date_range_safe(const SiftStarDim *dim, const Node *base, const Interval *iv)
{
	if (INTERVAL_NOT_FINITE(iv))
		return false;
	const int64 days = llabs(iv->month) * 31 + llabs(iv->day) + llabs(iv->time / USECS_PER_DAY) + 35;

	const int64 lo = SIFT_DATEBIN_MONTH_DAY_MIN + days;
	const int64 hi = SIFT_DATEBIN_MONTH_DAY_MAX - days;

	if (base != NULL)
		return lo <= hi && agg_date_in_range(unconstify(Node *, base), lo, hi, false, NULL, NIL);
	return dim->hull_min >= lo && dim->hull_max <= hi;
}

static bool
bounded_shift(const SiftAggExt *x, int d, const SiftStarDim *dim, const Node *base, const Node *shift)
{
	if (!date_range_safe(dim, base, &(Interval) {0}))
		return false;
	if (shift == NULL)
		return true;
	if (IsA(shift, Const))
	{
		const Const *k = (const Const *) shift;

		return k->consttype == INTERVALOID && (k->constisnull || date_range_safe(dim, base, DatumGetIntervalP(k->constvalue)));
	}
	if (!IsA(shift, Var) || ((const Var *) shift)->varattno <= 0 || ((const Var *) shift)->varattno > x->nrcol)
		return false;
	const SiftAggCol *c = &x->rcol[((const Var *) shift)->varattno - 1];

	if (c->src != SAGG_SRC_DIM || c->dim != d || c->typid != INTERVALOID)
		return false;
	for (uint32 i = 0; i < dim->nrows; i++)
		if (!sift_star_pay_null(dim, c->slot, i))
		{
			Interval iv;

			memcpy(&iv, dim->arena + sift_star_pay_bits(dim, c->slot, i), sizeof(iv));
			if (!date_range_safe(dim, base, &iv))
				return false;
		}
	return true;
}

bool
sift_two_stream_date_key(const SiftAggExt *x, const Node *n, const SiftAggPipe *dims)
{
	const Node *shift = NULL;
	const Node *base = date_base(n, &shift);

	if (shift != NULL && agg_node_quiet(unconstify(Node *, base)))
	{
		if (IsA(shift, Const) && bounded_shift(x, -1, NULL, base, shift))
			return true;
		for (int d = 0; d < x->ndims; d++)
			if (x->dim[d].mode == SAGG_J_RANGE_SMALL && bounded_shift(x, d, dims->dim[d], base, shift))
				return true;
	}
	const FuncExpr *date = as_call(base, F_DATE_TIMESTAMPTZ, 1);
	const bool tz = date != NULL;

	if (!tz)
		date = as_call(base, F_DATE_TIMESTAMP, 1);
	const Oid trunc_fn = tz ? F_DATE_TRUNC_TEXT_TIMESTAMPTZ : F_DATE_TRUNC_TEXT_TIMESTAMP;
	const FuncExpr *trunc = date != NULL ? as_call(linitial(date->args), trunc_fn, 2) : NULL;
	const FuncExpr *ts = trunc != NULL ? as_call(lsecond(trunc->args), tz ? F_TIMESTAMPTZ_DATE : F_TIMESTAMP_DATE, 1) : NULL;

	if (ts == NULL || !IsA(linitial(trunc->args), Const) || !IsA(linitial(ts->args), Var))
		return false;
	const Const *unit = linitial_node(Const, trunc->args);
	const Var *v = linitial_node(Var, ts->args);

	if (unit->constisnull || v->varattno <= 0 || v->varattno > x->nrcol)
		return false;
	char *name = TextDatumGetCString(unit->constvalue);
	const bool supported = pg_strcasecmp(name, "day") == 0 || pg_strcasecmp(name, "week") == 0 ||
		pg_strcasecmp(name, "month") == 0 || pg_strcasecmp(name, "quarter") == 0 || pg_strcasecmp(name, "year") == 0;

	pfree(name);
	if (!supported)
		return false;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		const SiftStarDim *dim = dims->dim[d];

		if (xd->mode != SAGG_J_RANGE_SMALL || xd->kx[0] != 0 || xd->ftype[0] != DATEOID)
			continue;
		const SiftAggCol c = sift_agg_xdim_key_col(xd, 0);

		if (sift_agg_col_same(&x->rcol[v->varattno - 1], &c) && bounded_shift(x, d, dim, NULL, shift))
			return true;
	}
	return false;
}
