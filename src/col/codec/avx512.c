/*
 * col/codec/avx512.c - AVX-512 kernels of the chunk codec (F, BW, VL, DQ + the options of SIFT_TARGET_AVX512), the width and the compare-to-bits primitive of col/codec/vec.h.
 */
#if defined(__x86_64__)

#include "col/codec/int.h"

#define SIFT_VEC_AVX512
#include "core/simd_isa.h"
SIFT_VEC_PUSH

#define CC_VB 64
#define CC_FN(x) cc_##x##_avx512
#define CC_SHARED(x) sift_cc_##x##_avx512
#define CC_NO_FOR_I64
#define CC_NO_F8_FROM_KEYS
/* a compare into a mask register directly: the extensions give a vector, which GCC turns back into a mask */
#define CC_ROWMASK(v, span) \
	((uint32) _mm512_cmple_epu32_mask((__m512i) (v)[0], (__m512i) (span)) | (uint32) _mm512_cmple_epu32_mask((__m512i) (v)[1], (__m512i) (span)) << 16)

#define CC_LANES5(n, i, L) _bzhi_u64(~UINT64CONST(0), Min((n) - (i), (L)))

#define CC_BITS512(L, n, bits, vec, ...) \
	do { \
		uint32		i_ = 0; \
		for (; i_ + 64 <= (n); i_ += 64) \
		{ \
			uint64		m_ = 0; \
			SIFT_CC_UNROLL(64) \
			for (uint32 j_ = 0; j_ < 64; j_ += (L)) \
				m_ |= (uint64) vec(i_ + j_, ~UINT64CONST(0), __VA_ARGS__) << j_; \
			(bits)[i_ / 64] = m_; \
		} \
		if (i_ < (n)) \
		{ \
			uint64		m_ = 0; \
			for (uint32 j_ = 0; i_ + j_ < (n); j_ += (L)) \
				m_ |= (uint64) vec(i_ + j_, CC_LANES5(n, i_ + j_, L), __VA_ARGS__) << j_; \
			(bits)[i_ / 64] = m_; \
		} \
		sift_cc_zero_pad(bits, SIFT_CC_BIT_WORDS(n), n); \
	} while (0)

static inline uint64
range8v(uint32 i, uint64 k, const uint8 *p, __m512i lo, __m512i span)
{
	return _mm512_mask_cmple_epu8_mask(k, _mm512_sub_epi8(_mm512_maskz_loadu_epi8(k, p + i), lo), span);
}

static inline uint64
range16v(uint32 i, uint64 k, const uint16 *p, __m512i lo, __m512i span)
{
	return _mm512_mask_cmple_epu16_mask(k, _mm512_sub_epi16(_mm512_maskz_loadu_epi16(k, p + i), lo), span);
}

static inline uint64
range32v(uint32 i, uint64 k, const uint32 *p, __m512i lo, __m512i span)
{
	return _mm512_mask_cmple_epu32_mask(k, _mm512_sub_epi32(_mm512_maskz_loadu_epi32(k, p + i), lo), span);
}

static inline uint64
range64v(uint32 i, uint64 k, const uint64 *p, __m512i lo, __m512i span)
{
	return _mm512_mask_cmple_epu64_mask(k, _mm512_sub_epi64(_mm512_maskz_loadu_epi64(k, p + i), lo), span);
}

void
sift_cc_range_u8_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits)
{
	CC_BITS512(64, n, bits, range8v, a, _mm512_set1_epi8((char) lo), _mm512_set1_epi8((char) span));
}

void
sift_cc_range_u16_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits)
{
	CC_BITS512(32, n, bits, range16v, a, _mm512_set1_epi16((short) lo), _mm512_set1_epi16((short) span));
}

void
sift_cc_range_u32_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits)
{
	CC_BITS512(16, n, bits, range32v, a, _mm512_set1_epi32((int) lo), _mm512_set1_epi32((int) span));
}

void
sift_cc_range_u64_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits)
{
	CC_BITS512(8, n, bits, range64v, a, _mm512_set1_epi64((long long) lo), _mm512_set1_epi64((long long) span));
}

void
sift_cc_gather_u32_avx512(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst)
{
	uint32		i = 0;

	for (; i + 16 <= n; i += 16)
		_mm512_storeu_si512(dst + i, _mm512_i32gather_epi32(_mm512_loadu_si512(idx + i), a, 4));
	if (i < n)
	{
		__mmask16	k = CC_LANES5(n, i, 16);

		_mm512_mask_storeu_epi32(dst + i, k, _mm512_mask_i32gather_epi32(_mm512_setzero_si512(), k, _mm512_maskz_loadu_epi32(k, idx + i), a, 4));
	}
}

#define FOR_I64_AVX512(name, T, load) \
void \
name(const void *a, uint32 n, int64 base, int64 *dst) \
{ \
	const T    *p = a; \
	const __m512i b = _mm512_set1_epi64(base); \
	uint32		i = 0; \
	for (; i + 8 <= n; i += 8) \
		_mm512_storeu_si512(dst + i, _mm512_add_epi64(load(0xFF, p + i), b)); \
	if (i < n) \
	{ \
		__mmask8	k = CC_LANES5(n, i, 8); \
		_mm512_mask_storeu_epi64(dst + i, k, _mm512_add_epi64(load(k, p + i), b)); \
	} \
}

#define CC_LD8(k, p)	_mm512_cvtepu8_epi64(_mm_maskz_loadu_epi8(k, p))
#define CC_LD16(k, p)	_mm512_cvtepu16_epi64(_mm_maskz_loadu_epi16(k, p))
#define CC_LD32(k, p)	_mm512_cvtepu32_epi64(_mm256_maskz_loadu_epi32(k, p))
#define CC_LD64(k, p)	_mm512_maskz_loadu_epi64(k, p)

FOR_I64_AVX512(sift_cc_for_i64_u8_avx512, uint8, CC_LD8)
FOR_I64_AVX512(sift_cc_for_i64_u16_avx512, uint16, CC_LD16)
FOR_I64_AVX512(sift_cc_for_i64_u32_avx512, uint32, CC_LD32)
FOR_I64_AVX512(sift_cc_for_i64_u64_avx512, uint64, CC_LD64)

void
sift_cc_f8_from_keys_avx512(int64 *a, uint32 n)
{
	for (uint32 i = 0; i < n; i += 8)
	{
		__mmask8	k = CC_LANES5(n, i, 8);
		__m512i		v = _mm512_maskz_loadu_epi64(k, a + i);

		_mm512_mask_storeu_epi64(a + i, k, _mm512_xor_si512(v, _mm512_srli_epi64(_mm512_srai_epi64(v, 63), 1)));
	}
}

void
sift_cc_bytes_to_bits_avx512(const uint8 *flags, uint32 n, bool invert, uint8 *out)
{
	const __m512i z = _mm512_setzero_si512();
	uint32		i = 0;

	for (; i + 64 <= n; i += 64)
	{
		const __m512i v = _mm512_loadu_si512(flags + i);
		const uint64 m = invert ? _mm512_cmpeq_epi8_mask(v, z) : _mm512_cmpneq_epi8_mask(v, z);

		memcpy(out + (i >> 3), &m, 8);
	}
	if (i < n)
	{
		const __mmask64 k = CC_LANES5(n, i, 64);
		const __m512i v = _mm512_maskz_loadu_epi8(k, flags + i);
		const uint64 m = invert ? _mm512_mask_cmpeq_epi8_mask(k, v, z) : _mm512_mask_cmpneq_epi8_mask(k, v, z);

		memcpy(out + (i >> 3), &m, (n - i + 7) / 8);
	}
}

uint32
sift_cc_count_nonzero_u8_avx512(const uint8 *a, uint32 n)
{
	const __m512i z = _mm512_setzero_si512();
	uint32		c = 0;
	uint32		i = 0;

	for (; i + 64 <= n; i += 64)
		c += (uint32) __builtin_popcountll(_mm512_cmpneq_epi8_mask(_mm512_loadu_si512(a + i), z));
	if (i < n)
	{
		const __mmask64 k = CC_LANES5(n, i, 64);

		c += (uint32) __builtin_popcountll(_mm512_mask_cmpneq_epi8_mask(k, _mm512_maskz_loadu_epi8(k, a + i), z));
	}
	return c;
}

#include "col/codec/vec.h"

CC_TABLE(avx512, sift_cc_for_sel_u64_avx2);

SIFT_VEC_POP
#endif							/* __x86_64__ */
