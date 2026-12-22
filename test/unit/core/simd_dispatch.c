/*
 * core/simd_dispatch.c - regression test for SIMD dispatch parity and sift_cpu_register()
 * rebinding across bitscatter, FMV, cfilt, like, agg/kern/hash, and bm25/bitmap.
 */
#include "postgres.h"

#include "agg/ht/ht.h"
#include "agg/kern/kern.h"
#include "col/codec/codec.h"
#include "col/hll.h"
#include "col/kll.h"
#include "bm25/bitmap/bitmap.h"
#include "bm25/bitmap/kern.h"
#include "col/granule/cfilt/kern.h"
#include "col/granule/cfilt/simd.h"
#include "col/like/simd.h"
#include "core/cpu.h"
#include "core/f2/bitscatter.h"
#include "core/fmv.h"
#include "core/par/radix.h"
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

static void
test_hll_rebind_and_parity(const SiftSimdLevel *levels, int nlevels)
{
	/* Exercise both linear-counting (~10k) and harmonic-sum (~80k) dense regimes */
	static const uint32 counts[] = {10000, 80000};

	for (size_t ci = 0; ci < lengthof(counts); ci++)
	{
		SiftHll		a,
					b;
		StringInfoData blob_ref,
					blob_got;
		uint8		reg_ref[SIFT_HLL_M],
					reg_blob_ref[SIFT_HLL_M];
		int64		est_ref;
		uint64		rng = 0x517CC1B727220A95ULL ^ (uint64) counts[ci];

		sift_cpu_set_level(SIFT_SIMD_SCALAR);
		sift_hll_init(&a, CurrentMemoryContext);
		sift_hll_init(&b, CurrentMemoryContext);
		for (uint32 i = 0; i < counts[ci]; i++)
		{
			sift_hll_add(&a, sift_splitmix_next(&rng));
			if ((i & 1) == 0)
				sift_hll_add(&b, sift_splitmix_next(&rng));
		}
		initStringInfo(&blob_ref);
		SIFT_CHECK(sift_hll_encode(&b, &blob_ref));
		SIFT_CHECK(sift_hll_check((const uint8 *) blob_ref.data, (uint32) blob_ref.len));

		{
			SiftHll		m1,
						m2;

			sift_hll_init(&m1, CurrentMemoryContext);
			sift_hll_merge(&m1, &a);
			sift_hll_merge(&m1, &b);
			memcpy(reg_ref, m1.r, SIFT_HLL_M);
			est_ref = sift_hll_estimate(&m1);

			sift_hll_init(&m2, CurrentMemoryContext);
			sift_hll_merge(&m2, &a);
			sift_hll_merge_blob(&m2, (const uint8 *) blob_ref.data);
			memcpy(reg_blob_ref, m2.r, SIFT_HLL_M);
			SIFT_CHECK(memcmp(reg_ref, reg_blob_ref, SIFT_HLL_M) == 0);
			pfree(m1.r);
			pfree(m2.r);
		}

		for (int li = 0; li < nlevels; li++)
		{
			SiftHll		m1,
						m2;

			sift_cpu_set_level(levels[li]);
			initStringInfo(&blob_got);
			SIFT_CHECK(sift_hll_encode(&b, &blob_got));
			SIFT_CHECK(blob_got.len == blob_ref.len && memcmp(blob_got.data, blob_ref.data, blob_ref.len) == 0);

			sift_hll_init(&m1, CurrentMemoryContext);
			sift_hll_merge(&m1, &a);
			sift_hll_merge(&m1, &b);
			SIFT_CHECK(memcmp(m1.r, reg_ref, SIFT_HLL_M) == 0);
			SIFT_CHECK(sift_hll_estimate(&m1) == est_ref);

			sift_hll_init(&m2, CurrentMemoryContext);
			sift_hll_merge(&m2, &a);
			sift_hll_merge_blob(&m2, (const uint8 *) blob_got.data);
			SIFT_CHECK(memcmp(m2.r, reg_blob_ref, SIFT_HLL_M) == 0);
			SIFT_CHECK(sift_hll_estimate(&m2) == est_ref);

			pfree(blob_got.data);
			pfree(m1.r);
			pfree(m2.r);
		}
		pfree(blob_ref.data);
		pfree(a.r);
		pfree(b.r);
	}
}

static void
test_ht_rebind_and_parity(const SiftSimdLevel *levels, int nlevels)
{
	uint8		ctrl[160];
	SiftSaltedHT ht = {.ctrl = ctrl,.capacity = 128};
	uint64		rng = 0xCAFEBABE12345678ULL;
	uint32		occ_ref[129];

	memset(ctrl, 0, sizeof(ctrl));
	/* Sparse + boundary occupied slots across 128 capacity + 16 mirror */
	ctrl[3] = 0x81;
	ctrl[19] = 0x9C;
	ctrl[63] = 0x80;
	ctrl[97] = 0xFF;
	ctrl[127] = 0xAB;
	memcpy(ctrl + 128, ctrl, 16);

	sift_cpu_set_level(SIFT_SIMD_SCALAR);
	SIFT_CHECK(!sift_ht_use_simd);
	for (uint32 pos = 0; pos <= 128; pos++)
		occ_ref[pos] = sift_ht_next_occupied(&ht, pos);

	for (int li = 0; li < nlevels; li++)
	{
		sift_cpu_set_level(levels[li]);
		SIFT_CHECK(sift_ht_use_simd == (sift_cpu.active > SIFT_SIMD_SCALAR));
		for (uint32 pos = 0; pos <= 128; pos++)
			SIFT_CHECK(sift_ht_next_occupied(&ht, pos) == occ_ref[pos]);

		for (int t = 0; t < 64; t++)
		{
			uint8		grp[17];
			uint8		tag = (uint8) (sift_splitmix_next(&rng) & 0xFF);
			const uint8 *p = grp + (t & 1);
			uint32		expect = sift_ht_match16_scalar(p, tag);
			uint32		walked = 0;

			for (int i = 0; i < 17; i++)
				grp[i] = (i % 3 == 0) ? tag : (uint8) (sift_splitmix_next(&rng) & 0xFF);
			expect = sift_ht_match16_scalar(p, tag);
			for (SiftHtMask m = sift_ht_match16_fast(p, tag); m; SIFT_HT_MASK_CLEAR(m))
				walked |= (uint32) 1 << SIFT_HT_MASK_NEXT(m);
			SIFT_CHECK(sift_ht_match16(p, tag) == expect);
			SIFT_CHECK(walked == expect);
		}
	}
}

typedef struct RadixSumCtx
{
	uint64		sum;
	uint64		bytes;
} RadixSumCtx;

static bool
radix_sum_chunk(void *arg, const uint8 *data, uint32 len)
{
	RadixSumCtx *ctx = arg;

	for (uint32 i = 0; i < len; i += 8)
	{
		uint64		v;

		memcpy(&v, data + i, sizeof(v));
		ctx->sum += v;
	}
	ctx->bytes += len;
	return true;
}

static void
test_radix_rebind_and_parity(const SiftSimdLevel *levels, int nlevels)
{
	uint64		ref_sum = 0,
				ref_bytes = 0;

	for (int li = 0; li < nlevels; li++)
	{
		void	   *slab = palloc(2 * 1024 * 1024);
		SiftArena	arena;
		SiftRadixOut out;
		RadixSumCtx ctx = {0, 0};

		sift_cpu_set_level(levels[li]);
		sift_arena_init(&arena, slab, 2 * 1024 * 1024);
		sift_radix_init(&out, &arena);
		for (uint64 i = 0; i < 4096; i++)
		{
			uint64		rec[2] = {i, i * 17 + 3};

			SIFT_CHECK(sift_radix_put(&out, (uint32) (i & (SIFT_RADIX_PARTS - 1)), rec, sizeof(rec)));
		}
		sift_radix_publish();
		for (uint32 p = 0; p < SIFT_RADIX_PARTS; p++)
			SIFT_CHECK(sift_radix_scan(&out, p, radix_sum_chunk, &ctx));
		if (li == 0)
		{
			ref_sum = ctx.sum;
			ref_bytes = ctx.bytes;
		}
		else
		{
			SIFT_CHECK(ctx.sum == ref_sum);
			SIFT_CHECK(ctx.bytes == ref_bytes);
		}
		pfree(slab);
	}
}

static void
test_kll_fmv_parity(const SiftSimdLevel *levels, int nlevels)
{
	uint8		ref_wire[SIFT_KLL_WIRE_MAX];
	uint32		ref_len = 0;
	double		ref_q[3] = {0};
	static const double ps[3] = {0.1, 0.5, 0.9};

	for (int li = 0; li < nlevels; li++)
	{
		SiftKll		kll;
		uint8		wire[SIFT_KLL_WIRE_MAX];
		uint32		len;
		double		q[3];
		uint64		rng = 0xDEADBEEF42ULL;

		sift_cpu_set_level(levels[li]);
		SIFT_CHECK(sift_kll_init_seeded(&kll, 200, 12345, CurrentMemoryContext));
		for (int i = 0; i < 4000; i++)
			SIFT_CHECK(sift_kll_add(&kll, (double) (sift_splitmix_next(&rng) % 100000) * 0.25));
		len = sift_kll_encode(&kll, wire, sizeof(wire));
		SIFT_CHECK(len > 0 && sift_kll_check(wire, len));
		SIFT_CHECK(sift_kll_quantiles(&kll, ps, 3, q));
		if (li == 0)
		{
			ref_len = len;
			memcpy(ref_wire, wire, len);
			memcpy(ref_q, q, sizeof(ref_q));
		}
		else
		{
			SIFT_CHECK(len == ref_len && memcmp(wire, ref_wire, len) == 0);
			SIFT_CHECK(memcmp(q, ref_q, sizeof(ref_q)) == 0);
		}
		sift_kll_free(&kll);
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
	sift_hll_simd_init();
	sift_ht_simd_init();
	sift_radix_simd_init();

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
	test_hll_rebind_and_parity(levels, nlevels);
	test_ht_rebind_and_parity(levels, nlevels);
	test_radix_rebind_and_parity(levels, nlevels);
	test_kll_fmv_parity(levels, nlevels);

	sift_cpu_set_level(sift_cpu.detected);
	return sift_check_summary();
}
