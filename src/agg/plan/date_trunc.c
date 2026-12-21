#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"

#include "agg/plan/rewrite.h"

static bool
text_is(const Node *node, const char *expected)
{
	const Const *c = IsA(node, Const) ? (const Const *) node : NULL;

	return c != NULL && !c->constisnull && c->consttype == TEXTOID &&
		pg_strcasecmp(TextDatumGetCString(c->constvalue), expected) == 0;
}

bool
sift_agg_date_trunc_unit(const Node *node, int64 *stride_us)
{
	static const struct
	{
		const char *unit;
		int64		us;
	} units[] = {
		{"microseconds", 1}, {"milliseconds", 1000}, {"second", 1000000},
		{"minute", SIFT_DATEBIN_MINUTE}, {"hour", SIFT_DATEBIN_HOUR}, {"day", SIFT_DATEBIN_DAY},
		{"week", SIFT_DATEBIN_WEEK}, {"month", SIFT_DATEBIN_MONTH},
		{"quarter", SIFT_DATEBIN_QUARTER}, {"year", SIFT_DATEBIN_YEAR}
	};

	for (int i = 0; i < lengthof(units); i++)
		if (text_is(node, units[i].unit))
		{
			*stride_us = units[i].us;
			return true;
		}
	return false;
}

const Expr *
sift_agg_date_trunc_source(const Expr *expr, int64 *stride_us)
{
	const FuncExpr *f = IsA(expr, FuncExpr) ? (const FuncExpr *) expr : NULL;
	const Expr *src;

	if (f == NULL)
		return NULL;
	if (f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT && list_length(f->args) == 3 &&
		text_is(lthird(f->args), "Etc/UTC"))
		src = lsecond(f->args);
	else if (f->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP && list_length(f->args) == 2)
		src = lsecond(f->args);
	else
		return NULL;
	if (IsA(src, FuncExpr))
	{
		const FuncExpr *cast = (const FuncExpr *) src;

		if (cast->funcid == F_TIMESTAMP_DATE)
			src = linitial(cast->args);
		/* A bare UTC abbreviation can be shadowed by the session time zone. */
		else if (cast->funcid == F_TIMEZONE_TEXT_TIMESTAMPTZ && text_is(linitial(cast->args), "Etc/UTC"))
			src = lsecond(cast->args);
	}
	return sift_agg_date_trunc_unit(linitial(f->args), stride_us) ? src : NULL;
}
