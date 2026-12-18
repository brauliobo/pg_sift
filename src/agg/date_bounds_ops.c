/*
 * agg/date_bounds_ops.c - date extraction and date/interval operator safety checks (agg/int_bounds.h)
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"

#include "agg/int_bounds.h"

bool
agg_extract_date_range(List *args, Node *quals, List *rtable, int64 *lo, int64 *hi)
{
	static const struct
	{
		const char *name;
		int64		lo;
		int64		hi;
		bool		null_on_inf;
	} fields[] = {
		{"month", 1, 12, true}, {"day", 1, 31, true}, {"doy", 1, 366, true}, {"dow", 0, 6, true},
		{"isodow", 1, 7, true}, {"quarter", 1, 4, true}, {"week", 1, 53, true},
		{"year", -4713, 5874897, false}, {"isoyear", -4713, 5874897, false},
		{"decade", -472, 587489, false}, {"century", -48, 58749, false}, {"millennium", -5, 5875, false},
	};
	const Node *arg = list_length(args) == 1 ? linitial(args) : NULL;
	const FuncExpr *f;
	const Const *u;
	char	   *s;
	bool		ok = false;

	while (arg != NULL && IsA(arg, RelabelType))
		arg = (const Node *) ((const RelabelType *) arg)->arg;
	if (arg == NULL || !IsA(arg, FuncExpr))
		return false;
	f = (const FuncExpr *) arg;
	if (f->funcid != F_EXTRACT_TEXT_DATE || list_length(f->args) != 2)
		return false;
	u = linitial(f->args);
	if (!IsA(u, Const) || u->constisnull || u->consttype != TEXTOID)
		return false;
	s = TextDatumGetCString(u->constvalue);
	for (int i = 0; i < lengthof(fields) && !ok; i++)
		if (pg_strcasecmp(s, fields[i].name) == 0)
		{
			if (!fields[i].null_on_inf &&
				!agg_date_in_range(lsecond(f->args), DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
								   DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1, false, quals, rtable))
				break;
			if (lo != NULL)
				*lo = fields[i].lo;
			if (hi != NULL)
				*hi = fields[i].hi;
			ok = true;
		}
	pfree(s);
	return ok;
}

bool
agg_date_op_safe(const char *name, List *args, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)
{
	if ((strcmp(name, "date_timestamp") == 0 || strcmp(name, "date_timestamptz") == 0) && list_length(args) == 1)
	{
		const int32 margin = strcmp(name, "date_timestamptz") == 0 ? 1 : 0;
		const int32 min_d = (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + margin;
		const int32 max_d = (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - margin;
		int32		dlo,
					dhi;

		return ignore_bc_trunc ||
			agg_date_in_range(linitial(args), min_d, max_d, true, quals, rtable) ||
			(agg_date_arg_bounds(linitial(args), quals, rtable, queries, &dlo, &dhi) && dlo >= min_d && dhi <= max_d) ||
			agg_ts_arg_safe_in_quals(linitial(args), quals, rtable, queries, true);
	}
	if ((strcmp(name, "date_pli") == 0 || strcmp(name, "date_mii") == 0 || strcmp(name, "integer_pl_date") == 0) && list_length(args) == 2)
	{
		const bool	int_first = strcmp(name, "integer_pl_date") == 0;
		const Const *k = int_first ? linitial(args) : lsecond(args);
		Node	   *d = int_first ? lsecond(args) : linitial(args);
		int64		delta;
		const int32 min_d = DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
					max_d = DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
		int64		lo,
					hi;

		if (!IsA(k, Const))
			return exprType((const Node *) k) == INT4OID && agg_int_expr_in((Node *) k, 0, 0, NULL, rtable);
		if (k->consttype != INT4OID)
			return false;
		if (k->constisnull)
			return true;
		delta = strcmp(name, "date_mii") == 0 ? -(int64) DatumGetInt32(k->constvalue) : (int64) DatumGetInt32(k->constvalue);
		lo = Max((int64) min_d, (int64) min_d - delta);
		hi = Min((int64) max_d, (int64) max_d - delta);
		return lo <= hi && agg_date_in_range(d, (int32) lo, (int32) hi, true, quals, rtable);
	}
	if ((strcmp(name, "date_pl_interval") == 0 || strcmp(name, "date_mi_interval") == 0 || strcmp(name, "interval_pl_date") == 0) &&
		list_length(args) == 2)
	{
		const bool	iv_first = strcmp(name, "interval_pl_date") == 0;
		Node	   *iv = iv_first ? linitial(args) : lsecond(args);
		Node	   *d = iv_first ? lsecond(args) : linitial(args);
		const int32 min_d = (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + 2,
					max_d = (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - 2;
		int64		iv_lo,
					iv_hi,
					dlo,
					dhi;
		int32		alo,
					ahi;

		if (!agg_interval_day_bounds(iv, rtable, queries, &iv_lo, &iv_hi))
			return false;
		if (strcmp(name, "date_mi_interval") == 0)
		{
			const int64 t = -iv_hi;

			iv_hi = -iv_lo;
			iv_lo = t;
		}
		if (agg_date_arg_bounds(d, quals, rtable, queries, &alo, &ahi))
		{
			const int64 slo = (int64) alo + iv_lo,
						shi = (int64) ahi + iv_hi;

			if (slo >= min_d && shi <= max_d)
				return true;
		}
		dlo = Max((int64) min_d, (int64) min_d - iv_lo);
		dhi = Min((int64) max_d, (int64) max_d - iv_hi);
		return (dlo <= dhi && agg_date_in_range(d, (int32) dlo, (int32) dhi, true, quals, rtable)) ||
			(iv_lo >= -200000 && iv_hi <= 200000 && agg_ts_arg_safe_in_quals(d, quals, rtable, queries, true));
	}
	return false;
}
