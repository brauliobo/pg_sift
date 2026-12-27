#include "postgres.h"
#include <math.h>

#include "bm25/kernels/kernels.h"
#include "test/common/check.h"

static void
check_scores(void)
{
	static const struct
	{
		float4		k1, b, avgdl, w;
	} params[] = {
		{1.2f,  0.75f,  180.5f,   3.5f},
		{0,     0.75f,  10,       1},
		{2,     1,      0.5f,     7.25f},
		{1000,  0,      1,        0.001f},
		{0.5f,  0.25f,  65535,    12},
		{1.2f,  1e-6f,  3.6e-15f, 2},
	};
	const uint64 mask[SIFT_OFFMASK_WORDS] = {1};
	uint16		dl[SIFT_KERN_SLOTS] = {0};
	const uint16 *row = dl;
	uint8		tf[SIFT_KERN_SLOTS + SIFT_KERN_PAD] = {0};
	float4		kn[SIFT_KERN_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN);
	float4		sc[SIFT_KERN_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN) = {0};

	for (size_t i = 0; i < lengthof(params); i++)
	{
		float4		k1 = params[i].k1, b = params[i].b, avgdl = params[i].avgdl, w = params[i].w;
		SiftBm25	bm;

		sift_kern_bm25_init(&bm, k1, b, avgdl);
		for (int len = 0; len <= 65535; len += 131)
		{
			dl[0] = len;
			sift_kern->knorm(kn, &row, mask, 1, &bm);
			for (int term = 1; term <= 255; term += 6)
			{
				float4		want = w * (term / (term + ((k1 * (1 - b)) + ((k1 * b) / avgdl) * len)));

				tf[0] = term;
				sc[0] = 0;
				sift_kern->bm25_accum(sc, mask, 1, tf, kn, w);
				SIFT_CHECK(isfinite(sc[0]) && sc[0] == want);
			}
		}
	}
}

int
main(void)
{
	static const struct { int tf, dl, bound; } cases[] = {
		{1,     0, 197}, {1,   100, 116}, {1, 65535, 1},
		{2,   100, 160}, {255,   0, 255}, {255, 65535, 77},
	};
	SiftBm25	bm;

	sift_cpu_init();
	sift_kernels_init();
	sift_cpu_set_level(SIFT_SIMD_SCALAR);
	check_scores();
	sift_cpu_set_level(SIFT_SIMD_TOP);
	check_scores();
	sift_kern_bm25_init(&bm, 1.2f, 0.75f, 100);
	for (size_t i = 0; i < lengthof(cases); i++)
		SIFT_CHECK(sift_kern_bound_u8(&bm, cases[i].tf, cases[i].dl) == cases[i].bound);
	sift_kern_bm25_init(&bm, 0, 0.75f, 100);
	SIFT_CHECK(sift_kern_bound_u8(&bm, 7, 50) == 255);
	return 0;
}
