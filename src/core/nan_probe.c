/*
 * core/nan_probe.c - which of two NaNs each addition of the server keeps (core/nan_fold.h), read once at load by adding NaNs of distinct payloads
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "fmgr.h"
#include "utils/array.h"
#include "utils/fmgrprotos.h"

#include "core/nan_fold.h"

static double
f8_of_bits(uint64 bits)
{
	double		f;

	memcpy(&f, &bits, sizeof(f));
	return f;
}

static float4
f4_of_bits(uint32 bits)
{
	float4		f;

	memcpy(&f, &bits, sizeof(f));
	return f;
}

static Datum
call2(PGFunction fn, Datum a, Datum b)
{
	LOCAL_FCINFO(fcinfo, 2);

	InitFunctionCallInfoData(*fcinfo, NULL, 2, InvalidOid, NULL, NULL);
	fcinfo->args[0] = (NullableDatum) {.value = a};
	fcinfo->args[1] = (NullableDatum) {.value = b};
	return fn(fcinfo);
}

/* the running sum float8_accum or float4_accum leaves after adding next to a state of one row whose sum is prev */
static double
call_accum(PGFunction accum, double prev, Datum next)
{
	Datum		st[3] = {Float8GetDatum(1.0), Float8GetDatum(prev), Float8GetDatum(0.0)};
	ArrayType  *out = DatumGetArrayTypeP(call2(accum, PointerGetDatum(construct_array(st, 3, FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE)), next));

	return ((const float8 *) ARR_DATA_PTR(out))[1];
}

/* prev + next by op: prev of payload 1, next of payload 2, either signaling */
static double
add_nans(SiftNanOp op, bool prev_sig, bool next_sig, double *want)
{
	const double prev = f8_of_bits(prev_sig ? UINT64CONST(0x7ff0000000000001) : UINT64CONST(0x7ff8000000000001)),
				next8 = f8_of_bits(next_sig ? UINT64CONST(0x7ff0000000000002) : UINT64CONST(0x7ff8000000000002));
	const float4 prev4 = f4_of_bits(prev_sig ? 0x7f800001 : 0x7fc00001),
				next4 = f4_of_bits(next_sig ? 0x7f800002 : 0x7fc00002);

	switch (op)
	{
		case SIFT_NAN_PL8:
			*want = sift_f8_quiet(next8);
			return DatumGetFloat8(call2(float8pl, Float8GetDatum(prev), Float8GetDatum(next8)));
		case SIFT_NAN_PL4:
			*want = sift_f8_quiet((double) next4);
			return (double) DatumGetFloat4(call2(float4pl, Float4GetDatum(prev4), Float4GetDatum(next4)));
		case SIFT_NAN_ACC8:
			*want = sift_f8_quiet(next8);
			return call_accum(float8_accum, prev, Float8GetDatum(next8));
		case SIFT_NAN_ACC4:
			*want = sift_f8_quiet((double) next4);
			return call_accum(float4_accum, prev, Float4GetDatum(next4));
	}
	pg_unreachable();
}

/* the running sum of avg starts from +0.0, so it is never a signaling NaN: a signaling first value is added as a quiet one */
void
sift_nan_init(void)
{
	for (int op = 0; op < SIFT_NAN_NOPS; op++)
	{
		const bool	accum = op == SIFT_NAN_ACC8 || op == SIFT_NAN_ACC4;

		sift_nan_next[op] = 0;
		for (int k = 0; k < (accum ? 2 : 4); k++)
		{
			double		want;
			const double sum = add_nans((SiftNanOp) op, k & 2, k & 1, &want);

			if (memcmp(&sum, &want, sizeof(sum)) == 0)
				sift_nan_next[op] |= 1 << k;
		}
		if (accum)
			sift_nan_next[op] |= sift_nan_next[op] << 2;
	}
}
