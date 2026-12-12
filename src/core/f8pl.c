/*
 * core/f8pl.c - which of two NaNs the server's float8pl keeps (core/f8pl.h), read once at load by adding NaNs of distinct payloads
 */
#include "postgres.h"

#include "fmgr.h"

#include "core/f8pl.h"

uint8		sift_f8_pl_next;

static double
f8_of_bits(uint64 bits)
{
	double		f;

	memcpy(&f, &bits, sizeof(f));
	return f;
}

static double
call_pl(PGFunction pl, double a, double b)
{
	LOCAL_FCINFO(fcinfo, 2);

	InitFunctionCallInfoData(*fcinfo, NULL, 2, InvalidOid, NULL, NULL);
	fcinfo->args[0] = (NullableDatum) {.value = Float8GetDatum(a)};
	fcinfo->args[1] = (NullableDatum) {.value = Float8GetDatum(b)};
	return DatumGetFloat8(pl(fcinfo));
}

void
sift_f8_pl_init(PGFunction pl)
{
	sift_f8_pl_next = 0;
	for (int k = 0; k < 4; k++)
	{
		const double prev = f8_of_bits(k & 2 ? UINT64CONST(0x7ff0000000000001) : UINT64CONST(0x7ff8000000000001)),
					next = f8_of_bits(k & 1 ? UINT64CONST(0x7ff0000000000002) : UINT64CONST(0x7ff8000000000002)),
					sum = call_pl(pl, prev, next),
					want = sift_f8_quiet(next);

		if (memcmp(&sum, &want, sizeof(sum)) == 0)
			sift_f8_pl_next |= 1 << k;
	}
}
