/*
 * agg/pct.c - the two ranks and interpolation of a scalar float8 percentile.
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/osa/round.h"
#include "agg/pct.h"

static bool
pct_fraction_ok(const Aggref *a)
{
	const Const *c;
	double		fraction;

	if (list_length(a->aggdirectargs) != 1 || list_length(a->aggorder) != 1)
		return false;
	c = linitial(a->aggdirectargs);
	if (!IsA(c, Const) || c->constisnull)
		return false;
	fraction = DatumGetFloat8(c->constvalue);
	return fraction >= 0.0 && fraction <= 1.0;
}

bool
sift_agg_pct_cont_of(const Aggref *a, bool *desc)
{
	const SortGroupClause *sgc;
	bool		is_desc = false;
	Oid			eqop;

	if (a->aggfnoid != F_PERCENTILE_CONT_FLOAT8_FLOAT8 || !pct_fraction_ok(a))
		return false;
	sgc = linitial_node(SortGroupClause, a->aggorder);
	if (sgc->sortop == Float8LessOperator)
		is_desc = false;
	else if (!OidIsValid(eqop = get_equality_op_for_ordering_op(sgc->sortop, &is_desc)) || get_opcode(eqop) != F_FLOAT8EQ)
		return false;
	if (desc != NULL)
		*desc = is_desc;
	return true;
}

bool
sift_agg_pct_disc_of(const Aggref *a, bool *desc)
{
	const SortGroupClause *sgc;
	bool		is_desc = false;

	if (a->aggfnoid != F_PERCENTILE_DISC_FLOAT8_ANYELEMENT || !pct_fraction_ok(a))
		return false;
	sgc = linitial_node(SortGroupClause, a->aggorder);
	if (!OidIsValid(get_equality_op_for_ordering_op(sgc->sortop, &is_desc)))
		return false;
	if (desc != NULL)
		*desc = is_desc;
	return true;
}

void
sift_agg_pct_positions(double fraction, int64 n, int64 *lo, int64 *hi)
{
	const double at = fraction * (double) (n - 1);

	*lo = (int64) floor(at);
	*hi = (int64) ceil(at);
}

int64
sift_agg_pct_disc_pos(double fraction, int64 n)
{
	const int64 pos = (int64) ceil(fraction * (double) n);

	if (pos <= 1)
		return 0;
	return pos >= n ? n - 1 : pos - 1;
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
