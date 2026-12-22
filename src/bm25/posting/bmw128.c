/*
 * bm25/posting/bmw128.c - SIMD upper-bound reduction over 128-doc BMW headers (bm25/posting/posting.c).
 */

#include "bm25/posting/int.h"

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

static float4
bmw128_ub_scalar(const SiftBmw128 *arr, uint32 n, float4 k1_1mb, float4 k1_b_inv, float4 w_scale)
{
	float4		best = 0.0f;

	for (uint32 i = 0; i < n; i++)
	{
		float4		tf = (float4) arr[i].max_tf,
					denom = tf + k1_1mb + k1_b_inv * (float4) arr[i].min_dl,
					s = denom > 0.0f ? (w_scale * tf / denom) : w_scale;

		if (s > best)
			best = s;
	}
	return best;
}

#if defined(__x86_64__)
SIFT_TARGET_AVX2 static float4
bmw128_ub_avx2(const SiftBmw128 *arr, uint32 n, float4 k1_1mb, float4 k1_b_inv, float4 w_scale)
{
	const __m256i vff = _mm256_set1_epi32(0xFF);
	const __m256 vk1_1mb = _mm256_set1_ps(k1_1mb),
				vk1_b_inv = _mm256_set1_ps(k1_b_inv),
				vw = _mm256_set1_ps(w_scale),
				vzero = _mm256_setzero_ps();
	__m256		vbest = vzero;
	uint32		i = 0;
	__m128		m4,
				m2;
	float4		best;

	for (; i + 8 <= n; i += 8)
	{
		const __m256i raw = _mm256_loadu_si256((const __m256i *) (arr + i));
		const __m256 tf = _mm256_cvtepi32_ps(_mm256_and_si256(raw, vff));
		const __m256 dl = _mm256_cvtepi32_ps(_mm256_srli_epi32(raw, 16));
		const __m256 denom = _mm256_add_ps(_mm256_add_ps(tf, vk1_1mb), _mm256_mul_ps(vk1_b_inv, dl));
		const __m256 s = _mm256_blendv_ps(vw, _mm256_div_ps(_mm256_mul_ps(vw, tf), denom),
										  _mm256_cmp_ps(denom, vzero, _CMP_GT_OQ));

		vbest = _mm256_max_ps(vbest, s);
	}
	m4 = _mm_max_ps(_mm256_castps256_ps128(vbest), _mm256_extractf128_ps(vbest, 1));
	m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));
	best = _mm_cvtss_f32(_mm_max_ss(m2, _mm_shuffle_ps(m2, m2, 1)));
	return Max(best, bmw128_ub_scalar(arr + i, n - i, k1_1mb, k1_b_inv, w_scale));
}
#elif defined(SIFT_HAVE_NEON)
static float4
bmw128_ub_neon(const SiftBmw128 *arr, uint32 n, float4 k1_1mb, float4 k1_b_inv, float4 w_scale)
{
	const uint32x4_t vff = vdupq_n_u32(0xFF);
	const float32x4_t vk1_1mb = vdupq_n_f32(k1_1mb),
				vk1_b_inv = vdupq_n_f32(k1_b_inv),
				vw = vdupq_n_f32(w_scale),
				vzero = vdupq_n_f32(0.0f);
	float32x4_t vbest = vzero;
	uint32		i = 0;

	for (; i + 4 <= n; i += 4)
	{
		const uint32x4_t raw = vld1q_u32((const uint32 *) (arr + i));
		const float32x4_t tf = vcvtq_f32_u32(vandq_u32(raw, vff));
		const float32x4_t dl = vcvtq_f32_u32(vshrq_n_u32(raw, 16));
		const float32x4_t denom = vaddq_f32(vaddq_f32(tf, vk1_1mb), vmulq_f32(vk1_b_inv, dl));
		const float32x4_t s = vbslq_f32(vcgtq_f32(denom, vzero), vdivq_f32(vmulq_f32(vw, tf), denom), vw);

		vbest = vmaxq_f32(vbest, s);
	}
	return Max(vmaxvq_f32(vbest), bmw128_ub_scalar(arr + i, n - i, k1_1mb, k1_b_inv, w_scale));
}
#endif

static float4 (*bmw128_ub_fn) (const SiftBmw128 *arr, uint32 n, float4 k1_1mb, float4 k1_b_inv, float4 w_scale) = bmw128_ub_scalar;

static void
posting_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	bmw128_ub_fn = cpu->active >= SIFT_SIMD_AVX2 ? bmw128_ub_avx2 : bmw128_ub_scalar;
#elif defined(SIFT_HAVE_NEON)
	bmw128_ub_fn = cpu->active >= SIFT_SIMD_NEON ? bmw128_ub_neon : bmw128_ub_scalar;
#else
	(void) cpu;
	bmw128_ub_fn = bmw128_ub_scalar;
#endif
}

void
sift_post_init(void)
{
	sift_cpu_register(posting_rebind);
}

float4
sift_post_bmw128_ub_scan(const SiftBmw128 *arr, uint32 n, float4 k1_1mb, float4 k1_b_inv, float4 w_scale)
{
	return bmw128_ub_fn(arr, n, k1_1mb, k1_b_inv, w_scale);
}
