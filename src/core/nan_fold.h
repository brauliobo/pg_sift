/*
 * core/nan_fold.h - the NaN PostgreSQL's float sums and means give when they add NaNs, which the float sums and means of sift give as the heap's do. Of two NaNs the CPU keeps one by its
 * own rule (the first operand, or a signaling one before a quiet one) and the server's compiler chose the operand order of each addition: float8pl, float4pl and the running sums of
 * float8_accum and float4_accum may each keep a different NaN, so core/nan_probe.c reads the choice of each from the server at load.
 */
#ifndef SIFT_NAN_FOLD_H
#define SIFT_NAN_FOLD_H

#include "fmgr.h"
#include "utils/float.h"

#include "core/cmp.h"

/* the server's additions of floats: sum of float8 and float4 (float8pl, float4pl), and the running sum of avg of float8 and float4 (float8_accum, float4_accum) */
typedef enum SiftNanOp
{
	SIFT_NAN_PL8,
	SIFT_NAN_PL4,
	SIFT_NAN_ACC8,
	SIFT_NAN_ACC4
} SiftNanOp;

#define SIFT_NAN_NOPS 4

/* of each SiftNanOp, bit 2 * (prev is signaling) + (next is signaling): the server's addition prev + next of two NaNs gives next */
extern PGDLLIMPORT uint8 sift_nan_next[SIFT_NAN_NOPS];

/* reads the rule of each SiftNanOp from the server (core/nan_probe.c) */
extern void sift_nan_init(void);

/* the addition of sum(x) or of avg(x), x a float4 or a float8 */
static inline SiftNanOp
sift_nan_op(bool avg, bool float4)
{
	return (SiftNanOp) (2 * avg + float4);
}

static inline bool
sift_f8_signaling(double x)
{
	uint64		bits;

	memcpy(&bits, &x, sizeof(bits));
	return isnan(x) && !(bits & UINT64CONST(0x0008000000000000));
}

/* prev + next by op when either is a NaN: that NaN, of two the one the server's op keeps, quiet */
static inline double
sift_nan_fold(SiftNanOp op, double prev, double next)
{
	const bool	keep_prev = isnan(prev) && (!isnan(next) || !((sift_nan_next[op] >> (2 * sift_f8_signaling(prev) + sift_f8_signaling(next))) & 1));

	return sift_f8_quiet(keep_prev ? prev : next);
}

/* a + b as the server's op gives it: float.h's inline float8_pl adds in the operand order of sift's compiler, which may keep the other of two NaNs */
static inline double
sift_f8_add(SiftNanOp op, double a, double b)
{
	return isnan(a) || isnan(b) ? sift_nan_fold(op, a, b) : float8_pl(a, b);
}

#endif							/* SIFT_NAN_FOLD_H */
