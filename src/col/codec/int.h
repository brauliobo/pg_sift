/*
 * col/codec/int.h - what the tests and kernel harnesses of the codec read besides col/codec/codec.h: the vertical bit-packing layout and the scalar table.
 */
#ifndef SIFT_COLCODEC_INT_H
#define SIFT_COLCODEC_INT_H

#include "col/codec/codec.h"
#include "core/par/arena.h"
#include "core/par/sbuf.h"

extern const SiftCcKernels sift_cc_kernels_scalar;

/* Rows of 32 values for n values */
#define SIFT_CC_ROWS(n)		(((uint64) (n) + 31) >> 5)

/* u32 words of n values bit-packed at width W in the vertical layout: full blocks of 32 rows take 32 * W, a tail of R rows 32 * ceil(R * W / 32) */
static inline uint64
sift_cc_words(uint32 n, uint32 W)
{
	uint64		rows = SIFT_CC_ROWS(n),
				w = (rows / 32) * 32 * W;

	if (rows % 32)
		w += 32 * (((rows % 32) * W + 31) / 32);
	return w;
}

/* The decimal exponents of the ALP node: 10^e exactly as double and float (e <= 18, resp. 10) */
extern const double sift_cc_p10[19];
extern const float sift_cc_p10f[11];
#define SIFT_CC_ALP_EMAX_F8	18
#define SIFT_CC_ALP_EMAX_F4	10

static inline uint32
get32(const uint8 *p)
{
	uint32		x;

	memcpy(&x, p, 4);
	return x;
}

static inline void
clear_tail(uint64 *bits, uint32 n)
{
	if (n % 64)
		bits[n / 64] &= (UINT64CONST(1) << (n % 64)) - 1;
}

#endif							/* SIFT_COLCODEC_INT_H */
