/*
 * agg/osa/round.c - how this server rounds the interpolation of percentile_cont
 * The final functions of PostgreSQL find the proportion `p * (n - 1) - first` and the result `lo + prop * (hi - lo)` in float8. A server built with contraction of
 * floating-point expressions (the default of gcc and clang on aarch64, or any build for a CPU with FMA) rounds each of them once, a build without it twice, and the
 * scalar function and the one for an array of fractions are compiled apart, so each may differ. The scan is built with -ffp-contract=off and cannot see the flags
 * of the server: it runs percentile_cont once on inputs where the two roundings give other bits and does what the server did. The same holds for `x * N - Sx` of the
 * update of float8_accum (the moments of variance and stddev): the server's own function is run once on such inputs.
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "catalog/pg_operator_d.h"
#include "executor/executor.h"
#include "executor/nodeAgg.h"
#include "nodes/makefuncs.h"
#include "utils/array.h"
#include "utils/fmgrprotos.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "core/host.h"
#include "agg/group/ext.h"
#include "agg/osa/round.h"

/* 34 values, the first 19 zero and the rest one: the result is the proportion, 0.5659... * 33 - 18 */
#define PROP_ROWS		34
#define PROP_ZEROS		19
#define PROP_FRAC		0.56593902927640549
/* two values and a fraction where lo + p * (hi - lo) is another float8 when p * (hi - lo) is rounded first */
#define LERP_FRAC		0.518606283111404
#define LERP_LO			118.1387346305022
#define LERP_HI			265.62691770481342

double
osa_prop(double frac, int64 n, int64 first, bool fused)
{
	return fused ? fma(frac, (double) (n - 1), -(double) first) : (frac * (double) (n - 1)) - (double) first;
}

double
osa_lerp(double lo, double hi, double prop, bool fused)
{
	return fused ? fma(prop, hi - lo, lo) : lo + (prop * (hi - lo));
}

static double
probe_column(bool array, double fraction, int n, int zeros, double lo, double hi)
{
	ExprContext *ec = CreateStandaloneExprContext();
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	SortGroupClause order = {.type = T_SortGroupClause,.tleSortGroupRef = 1,.sortop = Float8LessOperator,.eqop = get_equality_op_for_ordering_op(Float8LessOperator, NULL)};
	TargetEntry *input = makeTargetEntry((Expr *) makeConst(FLOAT8OID, -1, InvalidOid, sizeof(double), 0, true, FLOAT8PASSBYVAL), 1, NULL, false);
	Aggref		ref = {.xpr.type = T_Aggref,.args = list_make1(input),.aggorder = list_make1(&order)};
	AggStatePerTransData pertrans = {.aggref = &ref};
	AggStatePerAggData peragg = {.aggref = &ref};
	AggState	as = {.ss.ps.type = T_AggState,.curaggcontext = ec,.curpertrans = &pertrans};
	FmgrInfo	fn;
	LOCAL_FCINFO(fcinfo, 3);
	Datum		state = 0,
				frac = Float8GetDatum(fraction),
				result;
	double		value;

	input->ressortgroupref = 1;
	fmgr_info(F_ORDERED_SET_TRANSITION, &fn);
	InitFunctionCallInfoData(*fcinfo, &fn, 2, InvalidOid, (Node *) &as, NULL);
	for (int i = 0; i < n; i++)
	{
		fcinfo->args[0] = (NullableDatum) {state, i == 0};
		fcinfo->args[1] = (NullableDatum) {Float8GetDatum(i < zeros ? lo : hi), false};
		state = FunctionCallInvoke(fcinfo);
	}
	as.curpertrans = NULL;
	as.curperagg = &peragg;
	fmgr_info(array ? F_PERCENTILE_CONT_FLOAT8_MULTI_FINAL : F_PERCENTILE_CONT_FLOAT8_FINAL, &fn);
	InitFunctionCallInfoData(*fcinfo, &fn, 3, InvalidOid, (Node *) &as, NULL);
	fcinfo->args[0] = (NullableDatum) {state, false};
	fcinfo->args[1] = (NullableDatum) {array ? PointerGetDatum(sift_construct_float8_array(&frac, 1)) : frac, false};
	fcinfo->args[2] = (NullableDatum) {0, true};
	result = FunctionCallInvoke(fcinfo);
	Assert(!fcinfo->isnull);
	value = array ? ((const double *) ARR_DATA_PTR(DatumGetArrayTypeP(result)))[0] : DatumGetFloat8(result);
	MemoryContextSwitchTo(old);
	FreeExprContext(ec, true);
	return value;
}

static bool
fused_as(double got, double fused, double plain)
{
	SIFT_INVARIANT(got == fused || got == plain, "sift: the percentile interpolation of the server is neither fused nor plain");
	return got == fused && got != plain;
}

const OsaRound *
osa_round(bool array)
{
	static OsaRound known[2];
	static bool probed;

	if (!probed)
	{
		for (int a = 0; a < 2; a++)
		{
			const double prop = probe_column(a, PROP_FRAC, PROP_ROWS, PROP_ZEROS, 0.0, 1.0);
			const double lerp = probe_column(a, LERP_FRAC, 2, 1, LERP_LO, LERP_HI);

			known[a].prop = fused_as(prop, osa_prop(PROP_FRAC, PROP_ROWS, PROP_ZEROS - 1, true), osa_prop(PROP_FRAC, PROP_ROWS, PROP_ZEROS - 1, false));
			known[a].lerp = fused_as(lerp, osa_lerp(LERP_LO, LERP_HI, LERP_FRAC, true), osa_lerp(LERP_LO, LERP_HI, LERP_FRAC, false));
		}
		probed = true;
	}
	return &known[array];
}

/* a state of float8_accum and a value where `x * N - Sx` rounded once and rounded twice give other bits */
#define ACCUM_N			2.0
#define ACCUM_SX		2000000000.014
#define ACCUM_X			1000000000.001

bool
osa_accum_fused(void)
{
	static int	known = -1;

	if (known < 0)
	{
		Datum		state[3] = {Float8GetDatum(ACCUM_N), Float8GetDatum(ACCUM_SX), Float8GetDatum(0.0)};
		ArrayType  *out = DatumGetArrayTypeP(DirectFunctionCall2(float8_accum, PointerGetDatum(sift_construct_float8_array(state, 3)), Float8GetDatum(ACCUM_X)));
		const double sxx = ((const double *) ARR_DATA_PTR(out))[2],
					fused = sift_mom_tmp(ACCUM_X, ACCUM_N + 1.0, ACCUM_SX + ACCUM_X, true),
					plain = sift_mom_tmp(ACCUM_X, ACCUM_N + 1.0, ACCUM_SX + ACCUM_X, false);

		SIFT_INVARIANT(fused != plain, "sift: the probe of float8_accum rounds the same either way");
		known = fused_as(sxx, fused * fused / ((ACCUM_N + 1.0) * ACCUM_N), plain * plain / ((ACCUM_N + 1.0) * ACCUM_N));
	}
	return known;
}
