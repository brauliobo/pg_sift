/*
 * core/f8pl.h - the NaN PostgreSQL's float8pl gives when it adds a NaN, which the float sums of sift give as the heap's do. Of two NaNs the CPU keeps one by its own rule (the first
 * operand, or a signaling one before a quiet one) and the compiler of the server chose which operand of float8pl comes first, so core/f8pl.c reads the choice from the server at load.
 */
#ifndef SIFT_F8PL_H
#define SIFT_F8PL_H

#include "fmgr.h"
#include "utils/float.h"

#include "core/cmp.h"

/* bit 2 * (prev is signaling) + (next is signaling): the server's float8pl(prev, next) of two NaNs gives next */
extern PGDLLIMPORT uint8 sift_f8_pl_next;

/* reads the rule from pl, the server's float8pl */
extern void sift_f8_pl_init(PGFunction pl);

static inline bool
sift_f8_signaling(double x)
{
	uint64		bits;

	memcpy(&bits, &x, sizeof(bits));
	return isnan(x) && !(bits & UINT64CONST(0x0008000000000000));
}

/* float8pl(prev, next) when either is a NaN: that NaN, of two the one the server's float8pl keeps, quiet */
static inline double
sift_f8_pl_nan(double prev, double next)
{
	const bool	keep_prev = isnan(prev) && (!isnan(next) || !((sift_f8_pl_next >> (2 * sift_f8_signaling(prev) + sift_f8_signaling(next))) & 1));

	return sift_f8_quiet(keep_prev ? prev : next);
}

/* float8pl(a, b) as the server gives it: float.h's inline float8_pl adds in the operand order of sift's compiler, which may keep the other of two NaNs */
static inline double
sift_f8_pl(double a, double b)
{
	return isnan(a) || isnan(b) ? sift_f8_pl_nan(a, b) : float8_pl(a, b);
}

#endif							/* SIFT_F8PL_H */
