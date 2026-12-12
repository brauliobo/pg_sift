/*
 * core/float4.h - a float4 carried as a float8 and back with every bit: C's conversions quiet a signaling NaN, which the server keeps where it stores a float4, gives back the sum of a
 * group of one, or takes its min or max. A NaN keeps its sign and its payload, shifted by the 29 bits a float8 has more; any other value converts as C converts it.
 */
#ifndef SIFT_FLOAT4_H
#define SIFT_FLOAT4_H

#include "postgres.h"

#include <math.h>

#define SIFT_F4_PAYLOAD_SHIFT	29

static inline double
sift_f4_wide(float4 f)
{
	uint32		b;
	uint64		w;
	double		d;

	if (!isnan(f))
		return (double) f;
	memcpy(&b, &f, sizeof(b));
	w = (uint64) (b >> 31) << 63 | UINT64CONST(0x7FF0000000000000) | (uint64) (b & 0x7FFFFF) << SIFT_F4_PAYLOAD_SHIFT;
	memcpy(&d, &w, sizeof(d));
	return d;
}

/* a NaN whose payload is all below the 29 bits a float4 drops is quiet, as C makes it */
static inline float4
sift_f4_narrow(double d)
{
	uint64		w;
	uint32		b;
	float4		f;

	if (!isnan(d))
		return (float4) d;
	memcpy(&w, &d, sizeof(w));
	b = (uint32) (w >> 63) << 31 | 0x7F800000 | (uint32) ((w >> SIFT_F4_PAYLOAD_SHIFT) & 0x7FFFFF);
	if ((b & 0x7FFFFF) == 0)
		b |= 0x400000;
	memcpy(&f, &b, sizeof(f));
	return f;
}

static inline double
sift_f4_datum_wide(Datum d)
{
	return sift_f4_wide(DatumGetFloat4(d));
}

static inline Datum
sift_f4_datum(double d)
{
	return Float4GetDatum(sift_f4_narrow(d));
}

#endif							/* SIFT_FLOAT4_H */
