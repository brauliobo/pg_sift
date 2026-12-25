/*
 * agg/scalar.h - scalar comparators shared across agg/ (NaN-aware float8 in PostgreSQL's order, signed/unsigned integers, 128-bit sums, and qsort/bsearch comparators via core/cmp.h).
 */
#ifndef SIFT_AGG_SCALAR_H
#define SIFT_AGG_SCALAR_H

#include <stdbool.h>
#include <stdint.h>

#include "agg/vec.h"
#include "core/cmp.h"

static inline bool
sift_f8_eq(double a, double b)
{
	return sift_f8_cmp(a, b) == 0;
}

#endif							/* SIFT_AGG_SCALAR_H */
