/*
 * test/unit/agg/kern_edges.c - the aggregate kernels of every instruction set at the sizes around a vector and a bitmap word, on what a NULL row leaves:
 * cmp_strview_eq never reads the string of a NULL row (a view whose first half equals a long target and whose pointer is poisoned), and the hash of no bytes
 * takes no pointer arithmetic on a NULL pointer.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "agg/kern/avx512.h"
#include "agg/vexpr/str.h"

static const uint16 sizes[] = {0, 1, 3, 4, 5, 7, 8, 63, 64, 65, 127, 128, 129, 2047, 2048};

/* the rows of n that are valid: every third is NULL */
static void
valid_rows(uint64 *valid, uint16 n)
{
	memset(valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int i = 0; i < n; i++)
		if (i % 3 != 1)
			valid[i >> 6] |= UINT64CONST(1) << (i & 63);
}

/* a NULL row: the length and prefix of the target, a pointer no string is at */
static SiftStrView
poisoned(const SiftStrView *target)
{
	SiftStrView v = *target;

	v.u.ptr = (const char *) (uintptr_t) 0x10;
	return v;
}

static void
check_strview_eq(const SiftAggKernels *k, const char *level)
{
	static const char long_s[] = "a string longer than twelve bytes";
	static const char other_s[] = "a string longer than twelve bytez";
	const SiftStrView target = sift_vstr_make(long_s, sizeof(long_s) - 1),
				other = sift_vstr_make(other_s, sizeof(other_s) - 1),
				shorts = sift_vstr_make("short", 5);
	SiftStrView *v = MemoryContextAllocAligned(CurrentMemoryContext, (SIFT_VEC_LEN + 8) * sizeof(SiftStrView), SIFT_VEC_ALIGN, 0);
	uint64		valid[SIFT_VEC_WORDS],
				out[SIFT_VEC_WORDS];

	for (size_t s = 0; s < lengthof(sizes); s++)
	{
		const uint16 n = sizes[s];

		valid_rows(valid, n);
		for (int i = 0; i < n; i++)
			v[i] = i % 3 == 1 ? poisoned(&target) : i % 3 == 0 ? target : i % 2 ? other : shorts;
		memset(out, 0xA5, sizeof(out));
		k->cmp_strview_eq(out, v, valid, n, target);
		for (int i = 0; i < n; i++)
			SIFT_CHECKF(((out[i >> 6] >> (i & 63)) & 1) == (i % 3 == 0), "%s n=%u row %d", level, n, i);
		for (int i = 0; i < n; i++)
			if (i % 3 == 1)
				v[i] = shorts;
		k->cmp_strview_eq(out, v, NULL, n, shorts);
		for (int i = 0; i < n; i++)
			SIFT_CHECKF(((out[i >> 6] >> (i & 63)) & 1) == (i % 3 == 1 || (i % 3 == 2 && i % 2 == 0)), "%s all valid n=%u row %d", level, n, i);
	}
	pfree(v);
}

static void
check_hash_empty(void)
{
	static const char none[1] = "";

	SIFT_CHECK(sift_aggk_hash_bytes(NULL, 0) == sift_aggk_hash_bytes(none, 0));
	for (uint32 len = 0; len <= 40; len++)
	{
		char	   *p = palloc(Max(len, 1));

		memset(p, 'x', len);
		SIFT_CHECK(sift_aggk_hash_bytes(p, len) == sift_aggk_hash_bytes(p, len));
		pfree(p);
	}
}

int
main(void)
{
	sift_cpu_init();
	check_strview_eq(&sift_aggkern_scalar, "scalar");
	for (SiftSimdLevel level = SIFT_SIMD_AVX2; level <= SIFT_SIMD_TOP; level++)
		if (sift_aggkern_for(level) != sift_aggkern_for(level - 1))
			check_strview_eq(sift_aggkern_for(level), "simd");
#if defined(__x86_64__)
	if (sift_aggkern_for(SIFT_SIMD_AVX512) == &sift_aggkern_avx512)
		check_strview_eq(&sift_aggkern_avx512_conflict, "avx512_conflict");
#elif defined(SIFT_HAVE_NEON)
	check_strview_eq(&sift_aggkern_neon_vector, "neon_vector");
#endif
	check_hash_empty();
	return sift_check_summary();
}
