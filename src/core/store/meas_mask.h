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
#define SIFT_MM_ALL		((SiftMeasMask) {{UINT64_MAX, UINT64_MAX}})

static inline SiftMeasMask
sift_mm_from_u32(uint32_t v)
{
	SiftMeasMask m = {{(uint64_t) v, 0}};

	return m;
}

static inline SiftMeasMask
sift_mm_bit(uint32_t i)
{
	SiftMeasMask m = SIFT_MM_ZERO;

	if (i < SIFT_SCOPE_MEAS_CAP)
		m.w[i >> 6] = UINT64_C(1) << (i & 63U);
	return m;
}

static inline SiftMeasMask
sift_mm_low_bits(uint32_t n)
{
	SiftMeasMask m = SIFT_MM_ZERO;

	if (n >= SIFT_SCOPE_MEAS_CAP)
		return SIFT_MM_ALL;
	if (n >= 64U)
	{
		m.w[0] = UINT64_MAX;
		if (n > 64U)
			m.w[1] = (UINT64_C(1) << (n - 64U)) - 1U;
	}
	else if (n > 0U)
		m.w[0] = (UINT64_C(1) << n) - 1U;
	return m;
}

static inline uint32_t
sift_mm_low32(SiftMeasMask m)
{
	return (uint32_t) m.w[0];
}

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

static inline void
sift_mm_clear(SiftMeasMask *m, uint32_t i)
{
	m->w[i >> 6] &= ~(UINT64_C(1) << (i & 63U));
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
sift_mm_or(SiftMeasMask a, SiftMeasMask b)
{
	SiftMeasMask r = {{a.w[0] | b.w[0], a.w[1] | b.w[1]}};

	return r;
}

static inline SiftMeasMask
sift_mm_and(SiftMeasMask a, SiftMeasMask b)
{
	SiftMeasMask r = {{a.w[0] & b.w[0], a.w[1] & b.w[1]}};

	return r;
}

static inline SiftMeasMask
sift_mm_andnot(SiftMeasMask a, SiftMeasMask b)
{
	SiftMeasMask r = {{a.w[0] & ~b.w[0], a.w[1] & ~b.w[1]}};

	return r;
}

static inline uint32_t
sift_mm_popcount(SiftMeasMask m)
{
	return sift_pc64(m.w[0]) + sift_pc64(m.w[1]);
}

static inline uint32_t
sift_mm_popcount_below(SiftMeasMask m, uint32_t bit)
{
	if (bit == 0)
		return 0;
	if (bit < 64U)
		return sift_pc64(m.w[0] & ((UINT64_C(1) << bit) - 1U));
	if (bit == 64U)
		return sift_pc64(m.w[0]);
	if (bit < SIFT_SCOPE_MEAS_CAP)
		return sift_pc64(m.w[0]) + sift_pc64(m.w[1] & ((UINT64_C(1) << (bit - 64U)) - 1U));
	return sift_mm_popcount(m);
}

static inline bool
sift_mm_has_high32(SiftMeasMask m)
{
	return (m.w[0] >> 32) != 0 || m.w[1] != 0;
}

static inline int
sift_mm_next(SiftMeasMask *m)
{
	if (m->w[0] != 0)
	{
		int			bit = __builtin_ctzll(m->w[0]);

		m->w[0] &= m->w[0] - 1;
		return bit;
	}
	if (m->w[1] != 0)
	{
		int			bit = 64 + __builtin_ctzll(m->w[1]);

		m->w[1] &= m->w[1] - 1;
		return bit;
	}
	return -1;
}

#endif
