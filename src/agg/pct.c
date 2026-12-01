/*
 * agg/pct.c - the two ranks and interpolation of a scalar float8 percentile.
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/fmgroids.h"

#include "agg/osa/round.h"
#include "agg/pct.h"

bool
sift_agg_pct_cont_of(const Aggref *a)
{
	const Const *c;
	const SortGroupClause *sgc;
	double		fraction;

	if (a->aggfnoid != F_PERCENTILE_CONT_FLOAT8_FLOAT8 || list_length(a->aggdirectargs) != 1)
		return false;
	c = linitial(a->aggdirectargs);
	sgc = linitial_node(SortGroupClause, a->aggorder);
	if (!IsA(c, Const) || c->constisnull || sgc->sortop != Float8LessOperator || sgc->nulls_first)
		return false;
	fraction = DatumGetFloat8(c->constvalue);
	return fraction >= 0.0 && fraction <= 1.0;
}

void
sift_agg_pct_positions(double fraction, int64 n, int64 *lo, int64 *hi)
{
	const double at = fraction * (double) (n - 1);

	*lo = (int64) floor(at);
	*hi = (int64) ceil(at);
}

double
sift_agg_pct_interpolate(double fraction, int64 n, int64 lo, int64 hi, double first, double second)
{
	const OsaRound *round;

	if (lo == hi)
		return first;
	round = osa_round(false);
	return osa_lerp(first, second, osa_prop(fraction, n, lo, round->prop), round->lerp);
}
