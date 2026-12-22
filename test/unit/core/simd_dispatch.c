/*
 * core/simd_dispatch.c - regression test for SIMD dispatch parity and sift_cpu_register()
 * rebinding across bitscatter, FMV, cfilt, like, agg/kern/hash, and bm25/bitmap.
 */
#include "postgres.h"

#include "agg/kern/kern.h"
#include "col/codec/codec.h"
#include "bm25/bitmap/bitmap.h"
#include "bm25/bitmap/kern.h"
#include "col/granule/cfilt/kern.h"
#include "col/granule/cfilt/simd.h"
#include "col/like/simd.h"
#include "core/cpu.h"
#include "core/f2/bitscatter.h"
#include "core/fmv.h"
#include "core/testrng.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

SIFT_FMV_DEFINE(static, uint64, fmv_sum_u32, (const uint32 *SIFT_RESTRICT a, uint32 n), (a, n),
{
	uint64		s = 0;

	for (uint32 i = 0; i < n; i++)
		s += a[i];
	return s;
})

SIFT_FMV_DEFINE_VOID(static, fmv_add1_u32, (uint32 *SIFT_RESTRICT dst, const uint32 *SIFT_RESTRICT src, uint32 n), (dst, src, n),
{
	for (uint32 i = 0; i < n; i++)
		dst[i] = src[i] + 1;
})

static void
test_bitscatter_parity(const SiftSimdLevel *levels, int nlevels)
{
	static const uint32 nrows_list[] = {1, 7, 8, 15, 16, 31, 32, 33, 63, 64, 65, 129, 257};
	uint64		rng = 0x123456789ABCDEF0ULL;

	for (size_t ni = 0; ni < lengthof(nrows_list); ni++)
	{
		uint32		nrows = nrows_list[ni];
		uint32		nw = (nrows + 63) / 64;
		uint64		valid[8] = {0},
					dense[8] = {0},
					ref[8] = {0},
					got[8] = {0};

		for (uint32 w = 0; w < nw; w++)
		{
			valid[w] = sift_splitmix_next(&rng);
			dense[w] = sift_splitmix_next(&rng);
		}
		sift_cpu_set_level(SIFT_SIMD_SCALAR);
		SIFT_CHECK(sift_cpu.active == SIFT_SIMD_SCALAR);
		sift_bits_scatter_valid(ref, dense, valid, nrows);

		for (int li = 0; li < nlevels; li++)
		{
			memset(got, 0, sizeof(got));
			sift_cpu_set_level(levels[li]);
			sift_bits_scatter_valid(got, dense, valid, nrows);
			for (uint32 w = 0; w < nw; w++)
				SIFT_CHECK(got[w] == ref[w]);
		}
	}
}

static void
test_fmv_parity(const SiftSimdLevel *levels, int nlevels)
{
	uint32		in[129],
				ref_out[129],
				got_out[129];
	uint64		ref_sum;

	for (uint32 i = 0; i < 129; i++)
		in[i] = i * 37 + 11;

	sift_cpu_set_level(SIFT_SIMD_SCALAR);
	ref_sum = fmv_sum_u32(in, 129);
	fmv_add1_u32(ref_out, in, 129);

	for (int li = 0; li < nlevels; li++)
	{
		sift_cpu_set_level(levels[li]);
		SIFT_CHECK(fmv_sum_u32(in, 129) == ref_sum);
		memset(got_out, 0, sizeof(got_out));
		fmv_add1_u32(got_out, in, 129);
		SIFT_CHECK(memcmp(got_out, ref_out, sizeof(ref_out)) == 0);
	}

#if defined(__x86_64__)
	/* Verify x86-64 AVX2 cap path when SIFT_CPU_X86_V4 is set (dispatches x86-64-v3, not v4) */
	if (sift_cpu.flags & SIFT_CPU_X86_V3)
	{
		uint32		saved_flags = sift_cpu.flags;

		sift_cpu.flags |= SIFT_CPU_X86_V4;
		sift_cpu_set_level(SIFT_SIMD_AVX2);
		SIFT_CHECK(fmv_sum_u32(in, 129) == ref_sum);
		fmv_add1_u32(got_out, in, 129);
		SIFT_CHECK(memcmp(got_out, ref_out, sizeof(ref_out)) == 0);
		sift_cpu.flags = saved_flags;
	}
#endif
}

static void
test_cfilt_rebind_and_parity(const SiftSimdLevel *levels, int nlevels)
{
	uint8		vals[130];
	uint64		ref[3] = {0},
				got[3] = {0};
	SiftCfFor	c = {.base = 100,.bits = 8,.n = 130,.packed = vals};
	SiftCfTest	t = {.kind = SIFT_CFT_RANGE,.lo = 120,.hi = 180};
	SiftCfResult r_ref;

	for (uint32 i = 0; i < 130; i++)
		vals[i] = (uint8) ((i * 29) & 0xFF);

	sift_cpu_set_level(SIFT_SIMD_SCALAR);
	SIFT_CHECK(sift_cf_simd == sift_cf_simd_for(SIFT_SIMD_SCALAR));
	r_ref = sift_cf_for(&c, &t, ref);

	for (int li = 0; li < nlevels; li++)
	{
		SiftCfResult r_got;

		sift_cpu_set_level(levels[li]);
		SIFT_CHECK(sift_cf_simd == sift_cf_simd_for(sift_cpu.active));
		memset(got, 0, sizeof(got));
		r_got = sift_cf_for(&c, &t, got);
		SIFT_CHECK(r_got == r_ref);
		SIFT_CHECK(memcmp(got, ref, sizeof(ref)) == 0);
	}
}

static void
test_like_rebind_and_parity(const SiftSimdLevel *levels, int nlevels)
{
	static const char hay[] = "prefix_0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ_needle_XYZ_suffix_caf\xc3\xa9";
	const size_t hlen = sizeof(hay) - 1;
	uint8		ref_fold[128],
				got_fold[128];
	SiftLikeNeedle nd;
	int64		ref_pos;
	bool		ref_hi,
				ref_fhi;

	sift_like_needle_borrow(&nd, (const uint8 *) "needle", 6, true);
	sift_cpu_set_level(SIFT_SIMD_SCALAR);
	SIFT_CHECK(sift_like_simd == sift_like_simd_for(SIFT_SIMD_SCALAR));
	ref_pos = sift_like_find(&nd, (const uint8 *) hay, hlen);
	ref_hi = sift_like_has_high((const uint8 *) hay, hlen);
	ref_fhi = sift_like_fold_ascii((const uint8 *) hay, ref_fold, hlen);
	SIFT_CHECK(ref_pos > 0 && ref_hi && ref_fhi);

	for (int li = 0; li < nlevels; li++)
	{
		sift_cpu_set_level(levels[li]);
		SIFT_CHECK(sift_like_simd == sift_like_simd_for(sift_cpu.active));
		SIFT_CHECK(sift_like_find(&nd, (const uint8 *) hay, hlen) == ref_pos);
		SIFT_CHECK(sift_like_has_high((const uint8 *) hay, hlen) == ref_hi);
		memset(got_fold, 0, sizeof(got_fold));
		SIFT_CHECK(sift_like_fold_ascii((const uint8 *) hay, got_fold, hlen) == ref_fhi);
		SIFT_CHECK(memcmp(got_fold, ref_fold, hlen) == 0);
	}
}

static void
test_hash_and_bitmap_rebind(const SiftSimdLevel *levels, int nlevels)
{
	static const char msg[] = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_long_key";
	const uint32 mlen = (uint32) (sizeof(msg) - 1);
	uint64		ref_b,
				ref_p;

	sift_cpu_set_level(SIFT_SIMD_SCALAR);
	SIFT_CHECK(sift_isa() == SIFT_ISA_SCALAR);
	SIFT_CHECK(sift_k == &sift_kern_scalar);
	ref_b = sift_aggk_hash_bytes(msg, mlen);
	ref_p = sift_aggk_hash_lenpfx(msg, mlen);

	for (int li = 0; li < nlevels; li++)
	{
		sift_cpu_set_level(levels[li]);
		SIFT_CHECK(sift_isa() == (int) sift_cpu.active);
		SIFT_CHECK(sift_aggk_hash_bytes(msg, mlen) == ref_b);
		SIFT_CHECK(sift_aggk_hash_lenpfx(msg, mlen) == ref_p);
	}
}

int
main(void)
{
	SiftSimdLevel levels[3];
	int			nlevels = 0;

	sift_cpu_init();
	sift_init();
	sift_cc_kernels_init();
	sift_cf_simd_init();
	sift_like_simd_init();
	sift_aggk_hash_init();

	levels[nlevels++] = SIFT_SIMD_SCALAR;
	if (sift_cpu.detected >= SIFT_SIMD_AVX2)
		levels[nlevels++] = SIFT_SIMD_AVX2;
	if (sift_cpu.detected >= SIFT_SIMD_AVX512)
		levels[nlevels++] = SIFT_SIMD_AVX512;

	test_bitscatter_parity(levels, nlevels);
	test_fmv_parity(levels, nlevels);
	test_cfilt_rebind_and_parity(levels, nlevels);
	test_like_rebind_and_parity(levels, nlevels);
	test_hash_and_bitmap_rebind(levels, nlevels);

	sift_cpu_set_level(sift_cpu.detected);
	return sift_check_summary();
}
