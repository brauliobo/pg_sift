/*
 * core/store/meas_mask.h - fixed-width 128-bit measure bitmask for sift_scope.
 * Portable (pure C99 + core/popcount.h).
 */
#ifndef SIFT_MEAS_MASK_H
#define SIFT_MEAS_MASK_H

#include <stdbool.h>
#include <stdint.h>

#include "core/popcount.h"

#define SIFT_SCOPE_MEAS_CAP		128
#define SIFT_SCOPE_MEAS_WORDS	(SIFT_SCOPE_MEAS_CAP / 64)

typedef struct SiftMeasMask
{
	uint64_t	w[SIFT_SCOPE_MEAS_WORDS];
} SiftMeasMask;

#define SIFT_MM_ZERO	((SiftMeasMask) {{0, 0}})

static inline bool
sift_mm_test(SiftMeasMask m, uint32_t i)
{
	return ((m.w[i >> 6] >> (i & 63U)) & 1U) != 0;
}

static inline void
sift_mm_set(SiftMeasMask *m, uint32_t i)
{
	m->w[i >> 6] |= UINT64_C(1) << (i & 63U);
}

static inline bool
sift_mm_any(SiftMeasMask m)
{
	return (m.w[0] | m.w[1]) != 0;
}

static inline bool
sift_mm_eq(SiftMeasMask a, SiftMeasMask b)
{
	return a.w[0] == b.w[0] && a.w[1] == b.w[1];
}

static inline SiftMeasMask
sift_mm_and(SiftMeasMask a, SiftMeasMask b)
{
	SiftMeasMask r = {{a.w[0] & b.w[0], a.w[1] & b.w[1]}};

	return r;
}

#endif
