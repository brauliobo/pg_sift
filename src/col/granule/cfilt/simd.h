/*
 * col/granule/cfilt/simd.h - AVX2 and NEON kernels and dispatchers for horizontal bitpacked range, set and dict filters (col/granule/cfilt/kern.c).
 */
#ifndef SIFT_CFILT_SIMD_H
#define SIFT_CFILT_SIMD_H

#include "core/host.h"
#include "core/cpu.h"
#include "col/granule/cfilt/kern.h"

extern void sift_cf_range_w8_avx2(const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out);
extern void sift_cf_range_w8_neon(const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out);

extern uint32 sift_cf_range_hpack_avx2(const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out);
extern uint32 sift_cf_range_hpack_neon(const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out);

extern uint32 sift_cf_bitmap_hpack_avx2(const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out);
extern uint32 sift_cf_bitmap_hpack_neon(const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out);

extern uint32 sift_cf_set_hpack_avx2(const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out);
extern uint32 sift_cf_set_hpack_neon(const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out);

extern void sift_cf_vblock_set_avx2(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out);
extern void sift_cf_vblock_set_avx512(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out);
extern void sift_cf_vblock_set_neon(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out);

extern void sift_cf_vblock_bitmap_avx2(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out);
extern void sift_cf_vblock_bitmap_avx512(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out);
extern void sift_cf_vblock_bitmap_neon(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out);

static inline bool
sift_cf_simd_w8(const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out)
{
#if defined(__x86_64__)
	if (sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
	{
		sift_cf_range_w8_avx2(p, n, a, span, out);
		return true;
	}
#elif defined(SIFT_HAVE_NEON)
	if (sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		sift_cf_range_w8_neon(p, n, a, span, out);
		return true;
	}
#endif
	return false;
}

static inline uint32
sift_cf_simd_range_hpack(const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out)
{
#if defined(__x86_64__)
	if (bits >= 1 && bits <= 32 && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		return sift_cf_range_hpack_avx2(packed, bits, n, a, span, out);
#elif defined(SIFT_HAVE_NEON)
	if (bits >= 1 && bits <= 32 && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		return sift_cf_range_hpack_neon(packed, bits, n, a, span, out);
#endif
	return 0;
}

static inline uint32
sift_cf_simd_bitmap_hpack(const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out)
{
#if defined(__x86_64__)
	if (bits >= 1 && bits <= 32 && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		return sift_cf_bitmap_hpack_avx2(packed, bits, n, bm, lim, out);
#elif defined(SIFT_HAVE_NEON)
	if (bits >= 1 && bits <= 32 && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		return sift_cf_bitmap_hpack_neon(packed, bits, n, bm, lim, out);
#endif
	return 0;
}

static inline uint32
sift_cf_simd_set_hpack(const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out)
{
#if defined(__x86_64__)
	if (bits >= 1 && bits <= 32 && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		return sift_cf_set_hpack_avx2(packed, bits, n, vals, nset, out);
#elif defined(SIFT_HAVE_NEON)
	if (bits >= 1 && bits <= 32 && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		return sift_cf_set_hpack_neon(packed, bits, n, vals, nset, out);
#endif
	return 0;
}

static inline bool
sift_cf_simd_vblock_set(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out)
{
#if defined(__x86_64__)
	if (W >= 1 && W <= 32 && nset >= 1 && nset <= 16)
	{
		if (sift_cpu.active >= SIFT_SIMD_AVX512 && (sift_cpu.flags & SIFT_CPU_AVX512))
		{
			sift_cf_vblock_set_avx512(src, W, rows, vals, nset, out);
			return true;
		}
		if (sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		{
			sift_cf_vblock_set_avx2(src, W, rows, vals, nset, out);
			return true;
		}
	}
#elif defined(SIFT_HAVE_NEON)
	if (W >= 1 && W <= 32 && nset >= 1 && nset <= 16 && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		sift_cf_vblock_set_neon(src, W, rows, vals, nset, out);
		return true;
	}
#endif
	return false;
}

static inline bool
sift_cf_simd_vblock_bitmap(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out)
{
#if defined(__x86_64__)
	if (W >= 1 && W <= 32)
	{
		if (sift_cpu.active >= SIFT_SIMD_AVX512 && (sift_cpu.flags & SIFT_CPU_AVX512))
		{
			sift_cf_vblock_bitmap_avx512(src, W, rows, bm, lim, out);
			return true;
		}
		if (sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		{
			sift_cf_vblock_bitmap_avx2(src, W, rows, bm, lim, out);
			return true;
		}
	}
#elif defined(SIFT_HAVE_NEON)
	if (W >= 1 && W <= 32 && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		sift_cf_vblock_bitmap_neon(src, W, rows, bm, lim, out);
		return true;
	}
#endif
	return false;
}

#endif							/* SIFT_CFILT_SIMD_H */
