#include "postgres.h"

#include "test/common/check.h"
#include "test/unit/agg/kern_int.h"

#define AKC_ALLOC(n) MemoryContextAllocAligned(CurrentMemoryContext, n, SIFT_VEC_ALIGN, 0)
#define AKC_FREE(p) pfree(p)
#include "test/unit/agg/kern_cases.h"

int
main(void)
{
	sift_cpu_init();
	for (int seed = 1; seed <= 62; seed++)
	{
		for (SiftSimdLevel level = SIFT_SIMD_AVX2; level <= SIFT_SIMD_TOP; level++)
			if (sift_aggkern_for(level) != sift_aggkern_for(level - 1))
				SIFT_CHECK(akc_equiv(&sift_aggkern_scalar, sift_aggkern_for(level), seed, -1) == 0);
#if defined(__x86_64__)
		if (sift_aggkern_for(SIFT_SIMD_AVX512) == &sift_aggkern_avx512)
			SIFT_CHECK(akc_equiv(&sift_aggkern_scalar, &sift_aggkern_avx512_conflict, seed, -1) == 0);
#elif defined(SIFT_HAVE_NEON)
		if (sift_aggkern_for(SIFT_SIMD_NEON) == &sift_aggkern_neon)
			SIFT_CHECK(akc_equiv(&sift_aggkern_scalar, &sift_aggkern_neon_vector, seed, -1) == 0);
#endif
	}
#if defined(__x86_64__)
#define AKC_LOOP_SLOT(s) SIFT_CHECKF(sift_aggkern_avx512.s != sift_aggkern_avx512_conflict.s, "the AVX-512 table binds the loop of gid.h for " #s);
	AK_CONFLICT_AVX512(AKC_LOOP_SLOT)
#endif
	return sift_check_summary();
}
