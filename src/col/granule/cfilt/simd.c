/*
 * col/granule/cfilt/simd.c - SIMD dispatch table and scalar baselines for cfilt kernels (col/granule/cfilt/simd.h).
 */
#include "core/host.h"
#include "core/cpu.h"
#include "col/granule/cfilt/simd.h"

static void
cf_range_w8_scalar(const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out)
{
	uint32		nw = (n + 63) / 64;

	for (uint32 w = 0; w < nw; w++)
	{
		uint64		m = 0;
		uint32		cnt = Min(64, n - w * 64);

		for (uint32 j = 0; j < cnt; j++)
			m |= (uint64) ((uint8) (p[(size_t) w * 64 + j] - a) <= span) << j;
		out[w] = m;
	}
}

static uint32
cf_hpack_range_scalar(const uint8 *p, uint32 b, uint32 n, uint32 a, uint32 s, uint64 *o)
{
	return 0;
}

static uint32
cf_hpack_bitmap_scalar(const uint8 *p, uint32 b, uint32 n, const uint64 *bm, uint64 lim, uint64 *o)
{
	return 0;
}

static uint32
cf_hpack_set_scalar(const uint8 *p, uint32 b, uint32 n, const uint32 *v, uint32 ns, uint64 *o)
{
	return 0;
}

static inline uint32
vblock_lane(const uint8 *a, uint32 l, uint32 sh, bool cross, uint32 mask)
{
	uint32		x,
				y;

	memcpy(&x, a + 4 * l, 4);
	if (!cross)
		return (x >> sh) & mask;
	memcpy(&y, a + 128 + 4 * l, 4);
	return ((x >> sh) | (y << (32 - sh))) & mask;
}

static inline void
vblock_decode_row(const uint8 *src, uint32 W, uint32 r, uint32 mask, uint32 lanes[32])
{
	uint32		bp = r * W,
				sh = bp & 31;
	const uint8 *a = src + (size_t) (bp >> 5) * 128;

	for (uint32 l = 0; l < 32; l++)
		lanes[l] = vblock_lane(a, l, sh, sh + W > 32, mask);
}

static inline bool
vblock_in_set(uint32 v, const uint32 *vals, uint32 nset)
{
	for (uint32 k = 0; k < nset; k++)
		if (v == vals[k])
			return true;
	return false;
}

static uint32
vblock_match_row(const uint32 lanes[32], const uint32 *vals, uint32 nset, const uint64 *bm, uint64 lim)
{
	uint32		rmask = 0;

	if (vals != NULL)
	{
		for (uint32 l = 0; l < 32; l++)
			if (vblock_in_set(lanes[l], vals, nset))
				rmask |= 1u << l;
	}
	else
	{
		for (uint32 l = 0; l < 32; l++)
			if (lanes[l] <= lim && ((bm[lanes[l] >> 6] >> (lanes[l] & 63)) & 1))
				rmask |= 1u << l;
	}
	return rmask;
}

static void
vblock_scan_scalar(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset,
				   const uint64 *bm, uint64 lim, uint64 *out)
{
	const uint32 mask = W >= 32 ? ~0u : (1u << W) - 1;

	for (uint32 r = 0; r < rows; r++)
	{
		uint32		lanes[32];

		vblock_decode_row(src, W, r, mask, lanes);
		sift_cf_vblock_row_store(out, r, vblock_match_row(lanes, vals, nset, bm, lim));
	}
}

static void
vblock_set_scalar(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out)
{
	vblock_scan_scalar(src, W, rows, vals, nset, NULL, 0, out);
}

static void
vblock_bitmap_scalar(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out)
{
	vblock_scan_scalar(src, W, rows, NULL, 0, bm, lim, out);
}

static const SiftCfSimdOps cf_simd_scalar = {
	.range_w8 = cf_range_w8_scalar,
	.range_hpack = cf_hpack_range_scalar,
	.bitmap_hpack = cf_hpack_bitmap_scalar,
	.set_hpack = cf_hpack_set_scalar,
	.vblock_set = vblock_set_scalar,
	.vblock_bitmap = vblock_bitmap_scalar,
};

#if defined(__x86_64__)
static const SiftCfSimdOps cf_simd_avx2 = {
	.range_w8 = sift_cf_range_w8_avx2,
	.range_hpack = sift_cf_range_hpack_avx2,
	.bitmap_hpack = sift_cf_bitmap_hpack_avx2,
	.set_hpack = sift_cf_set_hpack_avx2,
	.vblock_set = sift_cf_vblock_set_avx2,
	.vblock_bitmap = sift_cf_vblock_bitmap_avx2,
};

static const SiftCfSimdOps cf_simd_avx512 = {
	.range_w8 = sift_cf_range_w8_avx2,
	.range_hpack = sift_cf_range_hpack_avx2,
	.bitmap_hpack = sift_cf_bitmap_hpack_avx2,
	.set_hpack = sift_cf_set_hpack_avx2,
	.vblock_set = sift_cf_vblock_set_avx512,
	.vblock_bitmap = sift_cf_vblock_bitmap_avx512,
};
#elif defined(SIFT_HAVE_NEON)
static const SiftCfSimdOps cf_simd_neon = {
	.range_w8 = sift_cf_range_w8_neon,
	.range_hpack = sift_cf_range_hpack_neon,
	.bitmap_hpack = sift_cf_bitmap_hpack_neon,
	.set_hpack = sift_cf_set_hpack_neon,
	.vblock_set = sift_cf_vblock_set_neon,
	.vblock_bitmap = sift_cf_vblock_bitmap_neon,
};
#endif

const SiftCfSimdOps *sift_cf_simd = &cf_simd_scalar;

const SiftCfSimdOps *
sift_cf_simd_for(SiftSimdLevel level)
{
	level = Min(level, sift_cpu.detected);
#if defined(__x86_64__)
	if (level >= SIFT_SIMD_AVX512 && (sift_cpu.flags & SIFT_CPU_AVX512))
		return &cf_simd_avx512;
	if (level >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
		return &cf_simd_avx2;
#elif defined(SIFT_HAVE_NEON)
	if (level >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
		return &cf_simd_neon;
#endif
	return &cf_simd_scalar;
}

static void
cfilt_rebind(const SiftCpu *cpu)
{
	sift_cf_simd = sift_cf_simd_for(cpu->active);
}

void
sift_cf_simd_init(void)
{
	static bool done;

	if (done)
		return;
	done = true;
	sift_cpu_register(cfilt_rebind);
}
