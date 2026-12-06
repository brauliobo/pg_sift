/*
 * col/codec/avx2.c - AVX2 kernels of the chunk codec (x86-64-v3 function-level target, safe to link on any x86-64), the width and the compare-to-bits primitive of col/codec/vec.h.
 */
#if defined(__x86_64__)

#include "col/codec/int.h"

#define SIFT_VEC_AVX2
#include "core/simd_isa.h"
SIFT_VEC_PUSH

#define CC_VB 32
#define CC_FN(x) cc_##x##_avx2
#define CC_SHARED(x) sift_cc_##x##_avx2
#define CC_MOVEMASK(m) (uint32) _mm256_movemask_ps((__m256) (m))

static inline __m256i
ld2(const void *p)
{
	return _mm256_loadu_si256((const __m256i *) p);
}

static inline void
st2(void *p, __m256i v)
{
	_mm256_storeu_si256((__m256i *) p, v);
}

void
sift_cc_gather_u32_avx2(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst)
{
	uint32		i = 0;

	for (; i + 8 <= n; i += 8)
		st2(dst + i, _mm256_i32gather_epi32((const int *) a, ld2(idx + i), 4));
	for (; i < n; i++)
		dst[i] = a[idx[i]];
}

void
sift_cc_for_sel_u64_avx2(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst)
{
	const __m256i b = _mm256_set1_epi64x(base);
	uint32		i = 0;

	for (; i + 4 <= n; i += 4)
		st2(dst + i, _mm256_add_epi64(_mm256_i32gather_epi64((const long long *) a, _mm_loadu_si128((const __m128i *) (idx + i)), 8), b));
	for (; i < n; i++)
		dst[i] = (int64) ((uint64) base + ((const uint64 *) a)[idx[i]]);
}

static inline uint64
range8w(const uint8 *p, __m256i lo, __m256i span)
{
	uint32		a = ~_mm256_movemask_epi8(_mm256_cmpgt_epi8(_mm256_sub_epi8(ld2(p), lo), span)),
				b = ~_mm256_movemask_epi8(_mm256_cmpgt_epi8(_mm256_sub_epi8(ld2(p + 32), lo), span));

	return (uint64) b << 32 | a;
}

static inline uint32
range16x32(const uint16 *p, __m256i lo, __m256i span)
{
	__m256i		c0 = _mm256_cmpgt_epi16(_mm256_sub_epi16(ld2(p), lo), span),
				c1 = _mm256_cmpgt_epi16(_mm256_sub_epi16(ld2(p + 16), lo), span);

	return ~_mm256_movemask_epi8(_mm256_permute4x64_epi64(_mm256_packs_epi16(c0, c1), 0xD8));
}

static inline uint64
range16w(const uint16 *p, __m256i lo, __m256i span)
{
	return (uint64) range16x32(p + 32, lo, span) << 32 | range16x32(p, lo, span);
}

static inline uint32
range32x32(const uint32 *p, __m256i lo, __m256i span)
{
	__m256i		c0 = _mm256_cmpgt_epi32(_mm256_sub_epi32(ld2(p), lo), span),
				c1 = _mm256_cmpgt_epi32(_mm256_sub_epi32(ld2(p + 8), lo), span),
				c2 = _mm256_cmpgt_epi32(_mm256_sub_epi32(ld2(p + 16), lo), span),
				c3 = _mm256_cmpgt_epi32(_mm256_sub_epi32(ld2(p + 24), lo), span);
	__m256i		b = _mm256_packs_epi16(_mm256_packs_epi32(c0, c1), _mm256_packs_epi32(c2, c3));

	return ~_mm256_movemask_epi8(_mm256_permutevar8x32_epi32(b, _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7)));
}

static inline uint64
range32w(const uint32 *p, __m256i lo, __m256i span)
{
	return (uint64) range32x32(p + 32, lo, span) << 32 | range32x32(p, lo, span);
}

static inline uint64
range64w(const uint64 *p, __m256i lo, __m256i span)
{
	uint64		m = 0;

	SIFT_CC_UNROLL(16)
	for (int k = 0; k < 16; k++)
		m |= (uint64) _mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpgt_epi64(_mm256_sub_epi64(ld2(p + 4 * k), lo), span))) << (4 * k);
	return ~m;
}

static inline __m256i set8(uint64 v) { return _mm256_set1_epi8((char) v); }
static inline __m256i set16(uint64 v) { return _mm256_set1_epi16((short) v); }
static inline __m256i set32(uint64 v) { return _mm256_set1_epi32((int) v); }
static inline __m256i set64(uint64 v) { return _mm256_set1_epi64x((long long) v); }

#define CC_SIGN(T) ((T) ((T) 1 << (sizeof(T) * 8 - 1)))

#define CC_RANGE_AVX2(name, T, set, word) \
void \
name(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits) \
{ \
	const __m256i l = set((T) (lo + CC_SIGN(T))), s = set((T) (span ^ CC_SIGN(T))); \
	SIFT_CC_BITS_OF(T, a, n, bits, word, l, s); \
}

CC_RANGE_AVX2(sift_cc_range_u8_avx2, uint8, set8, range8w)
CC_RANGE_AVX2(sift_cc_range_u16_avx2, uint16, set16, range16w)
CC_RANGE_AVX2(sift_cc_range_u32_avx2, uint32, set32, range32w)
CC_RANGE_AVX2(sift_cc_range_u64_avx2, uint64, set64, range64w)

#include "col/codec/vec.h"

CC_TABLE(avx2, sift_cc_for_sel_u64_avx2);

SIFT_VEC_POP
#endif							/* __x86_64__ */
