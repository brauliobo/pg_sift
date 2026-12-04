/*
 * col/granule/cfilt_simd.c - bit-for-bit SIMD vs scalar verification for horizontal bitpacked range, set, dict, delta and NULL-mask scatter across bit widths 1..32, tail lengths and signed/unsigned boundaries.
 */
#include "postgres.h"

#ifdef __linux__
#include <sys/mman.h>
#include <unistd.h>
#endif

#include "col/granule/cfilt/kern.h"
#include "col/granule/cfilt/simd.h"
#include "core/cpu.h"
#include "core/testrng.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static uint64 rng_state = 0x51F7C0DECAFEBABEULL;

static uint64
next_u64(void)
{
	return sift_splitmix_next(&rng_state);
}

static uint32
words_of(uint32 n)
{
	return (n + 63) / 64;
}

static uint64
width_mask(uint32 bits)
{
	return bits >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1;
}

typedef struct GuardedBuf
{
	void	   *base;
	size_t		len;
	void	   *ptr;
} GuardedBuf;

static GuardedBuf
guarded_alloc(size_t bytes)
{
	GuardedBuf	g = {0};

#ifdef __linux__
	size_t		ps = (size_t) sysconf(_SC_PAGESIZE);
	size_t		pages = (Max(bytes, 1) + ps - 1) / ps;
	uint8	   *base = mmap(NULL, (pages + 1) * ps, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);

	SIFT_CHECK(base != MAP_FAILED && mprotect(base + pages * ps, ps, PROT_NONE) == 0);
	g.base = base;
	g.len = (pages + 1) * ps;
	g.ptr = base + pages * ps - bytes;
#else
	g.ptr = palloc(Max(bytes, 1));
#endif
	return g;
}

static void
guarded_free(GuardedBuf *g)
{
#ifdef __linux__
	if (g->base != NULL)
		munmap(g->base, g->len);
#else
	if (g->ptr != NULL)
		pfree(g->ptr);
#endif
	*g = (GuardedBuf) {0};
}

static void
pack_bits(uint8 *dst, uint32 bits, uint32 n, const uint64 *vals)
{
	size_t		total = ((size_t) n * bits + 7) / 8;

	memset(dst, 0, total);
	for (uint32 i = 0; i < n; i++)
	{
		size_t		bp = (size_t) i * bits;
		uint64		v = vals[i] & width_mask(bits);

		for (uint32 b = 0; b < bits; b++)
			if ((v >> b) & 1)
				dst[(bp + b) >> 3] |= (uint8) (1U << ((bp + b) & 7));
	}
}

static int
i64_cmp(const void *a, const void *b)
{
	int64		x = *(const int64 *) a,
				y = *(const int64 *) b;

	return (x > y) - (x < y);
}

static uint32
sort_unique_i64(int64 *arr, uint32 n)
{
	uint32		m = 0;

	qsort(arr, n, sizeof(int64), i64_cmp);
	for (uint32 i = 0; i < n; i++)
		if (m == 0 || arr[m - 1] != arr[i])
			arr[m++] = arr[i];
	return m;
}

static void
assert_same_result(SiftCfResult r_sc, const uint64 *o_sc, SiftCfResult r_vec, const uint64 *o_vec, uint32 n)
{
	SIFT_CHECK(r_sc == r_vec);
	if (r_sc == SIFT_CF_BITS)
		for (uint32 w = 0; w < words_of(n); w++)
			SIFT_CHECK(o_sc[w] == o_vec[w]);
}

static const uint32 test_ns[] = {0, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 66, 127, 128, 129, 255, 256, 257, 513, 1024, 1025};

static void
check_for_case(const SiftCfFor *c, const SiftCfTest *t, const SiftSimdLevel simd_lvl)
{
	uint32		nw = Max(words_of(c->n), 1);
	GuardedBuf	g_sc = guarded_alloc(nw * sizeof(uint64));
	GuardedBuf	g_vec = guarded_alloc(nw * sizeof(uint64));
	SiftCfResult r_sc,
				r_vec;

	sift_cpu.active = SIFT_SIMD_SCALAR;
	r_sc = sift_cf_for(c, t, (uint64 *) g_sc.ptr);
	sift_cpu.active = simd_lvl;
	r_vec = sift_cf_for(c, t, (uint64 *) g_vec.ptr);
	assert_same_result(r_sc, (const uint64 *) g_sc.ptr, r_vec, (const uint64 *) g_vec.ptr, c->n);
	guarded_free(&g_sc);
	guarded_free(&g_vec);
}

static void
test_for_all_widths(SiftSimdLevel simd_lvl)
{
	for (uint32 bits = 1; bits <= 32; bits++)
	{
		uint64		wmask = width_mask(bits);

		for (size_t ni = 0; ni < lengthof(test_ns); ni++)
		{
			uint32		n = test_ns[ni];
			uint64	   *vals = palloc(Max(n, 1) * sizeof(uint64));
			size_t		nbytes = ((size_t) n * bits + 7) / 8;
			GuardedBuf	g_in = guarded_alloc(nbytes);
			int64		bases[] = {0, -1000, INT64_MIN, INT64_MAX - (int64) Min(wmask, 5000)};

			for (uint32 i = 0; i < n; i++)
				vals[i] = (i % 7 == 0) ? 0 : (i % 7 == 1) ? wmask : (next_u64() & wmask);
			pack_bits((uint8 *) g_in.ptr, bits, n, vals);

			for (size_t bi = 0; bi < lengthof(bases); bi++)
			{
				int64		base = bases[bi];
				SiftCfFor	c = {.base = base,.bits = (uint8) bits,.n = n,.packed = (const uint8 *) g_in.ptr};
				int64		lo = (int64) ((uint64) base + (wmask / 4));
				int64		hi = (int64) ((uint64) base + ((wmask / 4) * 3));
				int64		set_small[9];
				int64		set_large[24];
				uint32		ns,
							nl;

				if (base > 0 && (uint64) (INT64_MAX - base) < wmask / 4)
					lo = INT64_MAX;
				if (base > 0 && (uint64) (INT64_MAX - base) < (wmask / 4) * 3)
					hi = INT64_MAX;
				if (lo > hi)
					lo = hi;
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_RANGE,.lo = lo,.hi = hi}, simd_lvl);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_NRANGE,.lo = lo,.hi = hi}, simd_lvl);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_RANGE,.lo = base,.hi = base}, simd_lvl);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_RANGE,.lo = INT64_MIN,.hi = INT64_MAX}, simd_lvl);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_RANGE,.lo = 100,.hi = 10}, simd_lvl);

				for (uint32 k = 0; k < 9; k++)
					set_small[k] = (int64) ((uint64) base + (n > 0 ? vals[k % n] : (k & wmask)));
				ns = sort_unique_i64(set_small, 9);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_SET,.set = set_small,.nset = ns}, simd_lvl);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_NSET,.set = set_small,.nset = ns}, simd_lvl);

				/* Test bm == NULL path for > 16 bits with both <= 16 and > 16 set keys */
				for (uint32 k = 0; k < 24; k++)
					set_large[k] = (int64) ((uint64) base + (n > 0 ? vals[(k * 3) % n] : (k & wmask)));
				nl = sort_unique_i64(set_large, 24);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_SET,.set = set_large,.nset = nl}, simd_lvl);
				check_for_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_NSET,.set = set_large,.nset = nl}, simd_lvl);
			}
			guarded_free(&g_in);
			pfree(vals);
		}
	}
}

static void
test_dict_all_widths(SiftSimdLevel simd_lvl)
{
	for (uint32 bits = 1; bits <= 32; bits++)
	{
		uint64		wmask = width_mask(bits);
		uint32		dict_n = bits <= 12 ? (uint32) Min(wmask + 1, 2000) : 4097;

		for (size_t ni = 0; ni < lengthof(test_ns); ni++)
		{
			uint32		n = test_ns[ni];
			uint64	   *vals = palloc(Max(n, 1) * sizeof(uint64));
			size_t		nbytes = ((size_t) n * bits + 7) / 8;
			GuardedBuf	g_in = guarded_alloc(nbytes);
			uint32		mw = Max(words_of(dict_n), 1);
			GuardedBuf	g_match = guarded_alloc(mw * sizeof(uint64));
			uint64	   *match = (uint64 *) g_match.ptr;
			uint32		nw = Max(words_of(n), 1);
			GuardedBuf	g_sc = guarded_alloc(nw * sizeof(uint64));
			GuardedBuf	g_vec = guarded_alloc(nw * sizeof(uint64));

			for (uint32 i = 0; i < n; i++)
				vals[i] = next_u64() % dict_n;
			pack_bits((uint8 *) g_in.ptr, bits, n, vals);

			/* Non-contiguous match pattern */
			memset(match, 0, mw * sizeof(uint64));
			for (uint32 d = 0; d < dict_n; d++)
				if ((d % 3 == 0) || (d % 11 == 1))
					match[d >> 6] |= UINT64CONST(1) << (d & 63);

			{
				SiftCfDict	c = {.dict_n = dict_n,.bits = (uint8) bits,.n = n,.packed = (const uint8 *) g_in.ptr,.match = match};
				SiftCfResult r_sc,
							r_vec;

				sift_cpu.active = SIFT_SIMD_SCALAR;
				r_sc = sift_cf_dict(&c, (uint64 *) g_sc.ptr);
				sift_cpu.active = simd_lvl;
				r_vec = sift_cf_dict(&c, (uint64 *) g_vec.ptr);
				assert_same_result(r_sc, (const uint64 *) g_sc.ptr, r_vec, (const uint64 *) g_vec.ptr, n);
			}
			guarded_free(&g_in);
			guarded_free(&g_match);
			guarded_free(&g_sc);
			guarded_free(&g_vec);
			pfree(vals);
		}
	}
}

static void
check_delta_case(const SiftCfDelta *c, const SiftCfTest *t, SiftSimdLevel simd_lvl)
{
	uint32		nw = Max(words_of(c->n), 1);
	GuardedBuf	g_sc = guarded_alloc(nw * sizeof(uint64));
	GuardedBuf	g_vec = guarded_alloc(nw * sizeof(uint64));
	SiftCfResult r_sc,
				r_vec;

	sift_cpu.active = SIFT_SIMD_SCALAR;
	r_sc = sift_cf_delta(c, t, (uint64 *) g_sc.ptr);
	sift_cpu.active = simd_lvl;
	r_vec = sift_cf_delta(c, t, (uint64 *) g_vec.ptr);
	assert_same_result(r_sc, (const uint64 *) g_sc.ptr, r_vec, (const uint64 *) g_vec.ptr, c->n);
	guarded_free(&g_sc);
	guarded_free(&g_vec);
}

static void
test_delta_all_widths(SiftSimdLevel simd_lvl)
{
	for (uint32 bits = 1; bits <= 32; bits++)
	{
		uint64		wmask = width_mask(bits);

		for (size_t ni = 0; ni < lengthof(test_ns); ni++)
		{
			uint32		n = test_ns[ni];
			uint32		nd = n > 0 ? n - 1 : 0;
			uint64	   *diffs = palloc(Max(nd, 1) * sizeof(uint64));
			size_t		nbytes = ((size_t) nd * bits + 7) / 8;
			GuardedBuf	g_in = guarded_alloc(nbytes);

			for (uint32 i = 0; i < nd; i++)
				diffs[i] = (next_u64() & Min(wmask, 31));
			pack_bits((uint8 *) g_in.ptr, bits, nd, diffs);

			for (int mono = 0; mono <= 1; mono++)
			{
				int64		firsts[] = {0, -500, INT64_MIN + 1000, INT64_MAX - 50000};

				for (size_t fi = 0; fi < lengthof(firsts); fi++)
				{
					int64		f = firsts[fi];
					SiftCfDelta c = {.first = f,.bits = (uint8) bits,.monotone = mono != 0,.n = n,.packed = (const uint8 *) g_in.ptr};
					int64		lo = f - 50;
					int64		hi = f + 300;
					int64		set_vals[8];
					uint32		ns;

					if (f == INT64_MIN + 1000)
					{
						lo = INT64_MIN;
						hi = INT64_MIN + 1500;
					}
					else if (f == INT64_MAX - 50000)
					{
						lo = f - 200;
						hi = INT64_MAX;
					}
					check_delta_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_RANGE,.lo = lo,.hi = hi}, simd_lvl);
					check_delta_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_NRANGE,.lo = lo,.hi = hi}, simd_lvl);
					check_delta_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_RANGE,.lo = f + 5,.hi = f + 2}, simd_lvl);

					for (uint32 k = 0; k < 8; k++)
						set_vals[k] = f + (int64) k * 7;
					ns = sort_unique_i64(set_vals, 8);
					check_delta_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_SET,.set = set_vals,.nset = ns}, simd_lvl);
					check_delta_case(&c, &(SiftCfTest) {.kind = SIFT_CFT_NSET,.set = set_vals,.nset = ns}, simd_lvl);
				}
			}
			guarded_free(&g_in);
			pfree(diffs);
		}
	}
}

static void
test_scatter_null_masks(SiftSimdLevel simd_lvl)
{
	uint32		nrows = 1029;
	uint32		nbytes = (nrows + 7) / 8;
	uint8	   *validity = palloc0(nbytes);
	uint32		nn = 0;
	uint64	   *vals;
	uint8	   *packed;
	uint64	   *dense_sc,
			   *dense_vec,
			   *out_sc,
			   *out_vec;

	for (uint32 r = 0; r < nrows; r++)
		if (r % 3 != 0)
		{
			validity[r >> 3] |= (uint8) (1U << (r & 7));
			nn++;
		}
	vals = palloc(nn * sizeof(uint64));
	for (uint32 i = 0; i < nn; i++)
		vals[i] = next_u64() & 0x7FFF;
	packed = palloc(((size_t) nn * 15 + 7) / 8);
	pack_bits(packed, 15, nn, vals);

	dense_sc = palloc0(words_of(nn) * sizeof(uint64));
	dense_vec = palloc0(words_of(nn) * sizeof(uint64));
	out_sc = palloc0(words_of(nrows) * sizeof(uint64));
	out_vec = palloc0(words_of(nrows) * sizeof(uint64));

	{
		SiftCfFor	c = {.base = 100,.bits = 15,.n = nn,.packed = packed};
		SiftCfTest	t = {.kind = SIFT_CFT_RANGE,.lo = 5000,.hi = 15000};
		SiftCfResult r_sc,
					r_vec;

		sift_cpu.active = SIFT_SIMD_SCALAR;
		r_sc = sift_cf_for(&c, &t, dense_sc);
		sift_cf_scatter(dense_sc, validity, nrows, out_sc);

		sift_cpu.active = simd_lvl;
		r_vec = sift_cf_for(&c, &t, dense_vec);
		sift_cf_scatter(dense_vec, validity, nrows, out_vec);

		assert_same_result(r_sc, dense_sc, r_vec, dense_vec, nn);
		for (uint32 w = 0; w < words_of(nrows); w++)
			SIFT_CHECK(out_sc[w] == out_vec[w]);
	}
	pfree(validity);
	pfree(vals);
	pfree(packed);
	pfree(dense_sc);
	pfree(dense_vec);
	pfree(out_sc);
	pfree(out_vec);
}

/* A monotone run that climbs from negative values through the bound: the vector range reads the negative ones as under it (a signed compare) and stops at the group of 8 that passes it */
static void
test_delta_signed_stop(SiftSimdLevel simd_lvl)
{
	enum { ND = 1024, START = -100, HI = 200, STOP = (HI - START) / 8 * 8 };
	uint8	   *packed = palloc0(ND / 8 + 64);
	uint64	   *out = palloc0((ND / 64 + 2) * sizeof(uint64));
	uint64		v = (uint64) (int64) START;
	bool		stopped;
	uint32		done;

	if (simd_lvl < SIFT_SIMD_AVX2)
		return;
	memset(packed, 0xFF, ND / 8);
	sift_cpu.active = simd_lvl;
	done = sift_cf_simd_delta_range(packed, 1, ND, true, false, -150, HI + 150, &v, out, &stopped);
	SIFT_CHECKF(done == STOP && (int64) v == START + STOP, "the range stopped after %u of %d deltas at %lld", done, ND, (long long) (int64) v);
	for (uint32 i = 0; i < ND + 64; i++)
		SIFT_CHECKF(((out[i / 64] >> (i % 64)) & 1) == (i >= 1 && i <= STOP), "bit %u", i);
	pfree(packed);
	pfree(out);
}

/* a vertical delta wider than the kernel takes is refused before its step range is computed (a shift by 64 is undefined) */
static void
test_delta_vert_wide_refused(void)
{
	const SiftCfDeltaVert c = {.bits = 64,.n = 1};
	const SiftCfTest t = {.kind = SIFT_CFT_RANGE,.lo = 0,.hi = 1};
	uint64		out[1] = {0};

	SIFT_CHECK(sift_cf_delta_vert(&c, &t, out) == SIFT_CF_UNSUPPORTED);
}

int
main(void)
{
	SiftSimdLevel simd_lvl;

	sift_cpu_init();
	simd_lvl = sift_cpu.detected;
	SIFT_CHECK(simd_lvl >= SIFT_SIMD_AVX2 || simd_lvl == SIFT_SIMD_SCALAR);

	test_for_all_widths(simd_lvl);
	test_dict_all_widths(simd_lvl);
	test_delta_all_widths(simd_lvl);
	test_scatter_null_masks(simd_lvl);
	test_delta_signed_stop(simd_lvl);
	test_delta_vert_wide_refused();
	sift_cpu.active = simd_lvl;
	return sift_check_summary();
}
