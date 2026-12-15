/*
 * col/granule/enc_alp.c - the NaNs an ALP chunk (put_alp of col/granule/enc.c) holds apart from its keys, read by col/granule/dec_alp.c: sift_col_f8_key folds every NaN to one,
 * so a NaN of another sign or payload is put after the blob, its position and its bits, and their count in the second word of the blob's header.
 */
#include "core/host.h"

#include <math.h>

#include "lib/stringinfo.h"

#include "col/granule/int.h"
#include "core/cmp.h"
#include "core/par/sbuf.h"

static bool
alp_patched(double v, int64 key)
{
	const double back = sift_col_f8_from_key(key);

	return v != v && memcmp(&v, &back, sizeof(v)) != 0;
}

uint32
sift_alp_npatch(const double *vals, const int64 *keys, int nn)
{
	uint32		n = 0;

	for (int i = 0; i < nn; i++)
		n += alp_patched(vals[i], keys[i]);
	return n;
}

/* The positions of the patched values ascending and padded to 8, then their bits */
void
sift_alp_put(StringInfo s, const StringInfoData *blob, const double *vals, const int64 *keys, int nn, uint32 npatch)
{
	const uint32 start = s->len;

	sift_cc_blob_put(s, blob);
	memcpy(s->data + start + 4, &npatch, sizeof(npatch));
	if (npatch == 0)
		return;
	for (uint32 i = 0; i < (uint32) nn; i++)
		if (alp_patched(vals[i], keys[i]))
			sift_sb_append(s, (const char *) &i, sizeof(i));
	sift_sb_pad8(s);
	for (int i = 0; i < nn; i++)
		if (alp_patched(vals[i], keys[i]))
			sift_sb_append(s, (const char *) &vals[i], sizeof(double));
}

static const double f8_p10[16] = {1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15};
static const float f4_p10[11] = {1e0f, 1e1f, 1e2f, 1e3f, 1e4f, 1e5f, 1e6f, 1e7f, 1e8f, 1e9f, 1e10f};
static const int64 f8_p10i[16] = {1, 10, 100, 1000, 10000, 100000, 1000000, 10000000, 100000000, 1000000000, INT64CONST(10000000000), INT64CONST(100000000000),
								  INT64CONST(1000000000000), INT64CONST(10000000000000), INT64CONST(100000000000000), INT64CONST(1000000000000000)};

#define SIFT_ALP_SWEET			6755399441055744.0
#define SIFT_ALP_FAST_MAX		2.0e15

/* The nearest integer of x (ties to even) for |x| < SIFT_ALP_FAST_MAX: the sum with 2^51 + 2^52 leaves the integer in the low bits of the double */
static inline int64
alp_fast_round(double x)
{
	volatile double d = x + SIFT_ALP_SWEET;
	uint64		u;

	memcpy(&u, (const void *) &d, 8);
	return (int64) (u - UINT64CONST(0x4338000000000000));
}

static inline bool
alp_sample_digit(double v, int e, bool is_f4, int64 *d)
{
	uint64		a,
				b;
	double		rt;

	if (is_f4)
	{
		float		x = (float) v,
					t;

		if (!isfinite(v) || (double) x != v)
			return false;
		t = x * f4_p10[e];
		if (fabsf(t) >= 16777216.0f)
			return false;
		*d = (int64) nearbyintf(t);
		rt = (double) ((float) (int32) *d / f4_p10[e]);
	}
	else
	{
		double		t = v * f8_p10[e];

		if (!isfinite(t) || fabs(t) >= SIFT_ALP_FAST_MAX)
			return false;
		*d = alp_fast_round(t);
		rt = (double) *d / f8_p10[e];
	}
	memcpy(&a, &rt, 8);
	memcpy(&b, &v, 8);
	return a == b;
}

uint64
sift_f8_est_alp(const double *samp, uint32 sn, uint32 nn, bool is_f4)
{
	uint32		best = 0;
	int			best_e = 0,
				emax = is_f4 ? 11 : 16;
	int64		lo = INT64_MAX,
				hi = INT64_MIN;
	int			f = 0,
				bw;
	uint64		span;

	for (int e = 0; e < emax; e++)
	{
		uint32		cnt = 0;

		for (uint32 i = 0; i < sn; i++)
		{
			int64		d;

			cnt += alp_sample_digit(samp[i], e, is_f4, &d);
		}
		if (cnt > best)
		{
			best = cnt;
			best_e = e;
		}
	}
	/* STOR[STOR-CODEC-03]: the ALP estimate takes the 90% exact floor of alp_build, not 85% (no false ALP pick that falls back to raw) */
	if ((uint64) best * 100 < (uint64) sn * 90)
		return UINT64_MAX;
	for (uint32 i = 0; i < sn; i++)
	{
		int64		r;

		if (alp_sample_digit(samp[i], best_e, is_f4, &r))
		{
			lo = Min(lo, r);
			hi = Max(hi, r);
		}
	}
	while (f < best_e)
	{
		bool		all = true;

		for (uint32 i = 0; i < sn && all; i++)
		{
			int64		r;

			all = !alp_sample_digit(samp[i], best_e, is_f4, &r) || r % f8_p10i[f + 1] == 0;
		}
		if (!all)
			break;
		f++;
	}
	span = (uint64) (hi - lo) / (uint64) f8_p10i[f];
	bw = span == 0 ? 0 : 64 - __builtin_clzll(span);
	return 24 + ((uint64) nn * bw + 7) / 8 + ((uint64) nn * (sn - best) / sn) * 12;
}
