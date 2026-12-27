/*
 * agg/win/x_var.h - VAR_POP, VAR_SAMP, STDDEV_POP and STDDEV_SAMP of a window as state that folds one row at a time, with the results of PostgreSQL's own aggregates.
 *
 * float8: the Youngs-Cramer update of float8_accum (n, the sum, the sum of squared deviations), the overflow rule and the NaN of an infinite input included; the result is the quotient of
 * float8_var_pop and float8_var_samp, and its square root for the deviations.
 * integers and numerics of at most 18 digits (the scaled integer of agg/vec.h): the sum in 128 bits and the sum of squares in 256, so nothing rounds while rows are folded; the result is
 * num / den with num = n * sum(x^2) - sum(x)^2 and den = n^2 (population) or n * (n - 1) (sample), as numeric_stddev_internal forms them, for the caller to divide as numeric_div does. num has
 * scale 2 * (the scale of x).
 */
#ifndef SIFT_AGG_WIN_X_VAR_H
#define SIFT_AGG_WIN_X_VAR_H

#include "core/host.h"

/* 128-bit members of structs that palloc gives: palloc aligns to 8, not to the 16 of the plain types, and the compiler moves the plain ones with aligned instructions */
typedef __int128 SiftWinI128 __attribute__((aligned(8)));
typedef unsigned __int128 SiftWinU128 __attribute__((aligned(8)));

#endif							/* SIFT_AGG_WIN_X_VAR_H */
