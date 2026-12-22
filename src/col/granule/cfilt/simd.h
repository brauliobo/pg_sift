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

typedef struct SiftCfSimdOps
{
	void		(*range_w8) (const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out);
	uint32		(*range_hpack) (const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out);
	uint32		(*bitmap_hpack) (const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out);
	uint32		(*set_hpack) (const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out);
	void		(*vblock_set) (const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out);
	void		(*vblock_bitmap) (const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out);
} SiftCfSimdOps;

extern const SiftCfSimdOps *sift_cf_simd;
extern const SiftCfSimdOps *sift_cf_simd_for(SiftSimdLevel level);
extern void sift_cf_simd_init(void);

typedef struct SiftCfVblockRow
{
	const uint8 *a;
	const uint8 *b;
	uint32		sh;
	bool		cross;
} SiftCfVblockRow;

static inline SiftCfVblockRow
sift_cf_vblock_row(const uint8 *src, uint32 W, uint32 r)
{
	uint32		bp = r * W;
	uint32		sh = bp & 31;
	const uint8 *a = src + (size_t) (bp >> 5) * 128;

	return (SiftCfVblockRow) {.a = a, .b = a + 128, .sh = sh, .cross = sh + W > 32};
}

static inline void
sift_cf_vblock_row_store(uint64 *out, uint32 r, uint32 rmask)
{
	if ((r & 1) == 0)
		out[r >> 1] = (uint64) rmask;
	else
		out[r >> 1] |= (uint64) rmask << 32;
}

#endif							/* SIFT_CFILT_SIMD_H */
