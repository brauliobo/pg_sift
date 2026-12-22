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

static inline void
bss_store2(double *dst, __m256i v)
{
	_mm_storeu_si128((__m128i *) dst, _mm256_castsi256_si128(v));
	_mm_storeu_si128((__m128i *) (dst + 16), _mm256_extracti128_si256(v, 1));
}

void
sift_cc_bss_decode_f8_avx2(const uint8 *planes, uint32 nvals, uint32 k0, uint32 n, double *out)
{
	const uint8 *p[8];
	uint32		i = 0;

	for (int b = 0; b < 8; b++)
		p[b] = planes + k0 + (size_t) b * nvals;

	for (; i + 32 <= n; i += 32)
	{
		const __m256i r0 = ld2(p[0] + i), r1 = ld2(p[1] + i), r2 = ld2(p[2] + i), r3 = ld2(p[3] + i);
		const __m256i r4 = ld2(p[4] + i), r5 = ld2(p[5] + i), r6 = ld2(p[6] + i), r7 = ld2(p[7] + i);
		const __m256i a0 = _mm256_unpacklo_epi8(r0, r1), a1 = _mm256_unpackhi_epi8(r0, r1);
		const __m256i a2 = _mm256_unpacklo_epi8(r2, r3), a3 = _mm256_unpackhi_epi8(r2, r3);
		const __m256i a4 = _mm256_unpacklo_epi8(r4, r5), a5 = _mm256_unpackhi_epi8(r4, r5);
		const __m256i a6 = _mm256_unpacklo_epi8(r6, r7), a7 = _mm256_unpackhi_epi8(r6, r7);
		const __m256i b0 = _mm256_unpacklo_epi16(a0, a2), b1 = _mm256_unpackhi_epi16(a0, a2);
		const __m256i b2 = _mm256_unpacklo_epi16(a4, a6), b3 = _mm256_unpackhi_epi16(a4, a6);
		const __m256i b4 = _mm256_unpacklo_epi16(a1, a3), b5 = _mm256_unpackhi_epi16(a1, a3);
		const __m256i b6 = _mm256_unpacklo_epi16(a5, a7), b7 = _mm256_unpackhi_epi16(a5, a7);

		bss_store2(out + i + 0, _mm256_unpacklo_epi32(b0, b2));
		bss_store2(out + i + 2, _mm256_unpackhi_epi32(b0, b2));
		bss_store2(out + i + 4, _mm256_unpacklo_epi32(b1, b3));
		bss_store2(out + i + 6, _mm256_unpackhi_epi32(b1, b3));
		bss_store2(out + i + 8, _mm256_unpacklo_epi32(b4, b6));
		bss_store2(out + i + 10, _mm256_unpackhi_epi32(b4, b6));
		bss_store2(out + i + 12, _mm256_unpacklo_epi32(b5, b7));
		bss_store2(out + i + 14, _mm256_unpackhi_epi32(b5, b7));
	}
	if (i < n)
		sift_cc_bss_decode_f8_scalar(planes, nvals, k0 + i, n - i, out + i);
}

static inline __m256i
bss_load2(const double *src)
{
	return _mm256_inserti128_si256(_mm256_castsi128_si256(_mm_loadu_si128((const __m128i *) src)),
								   _mm_loadu_si128((const __m128i *) (src + 16)), 1);
}

void
sift_cc_bss_encode_f8_avx2(const double *vals, uint32 n, uint8 *planes)
{
	uint8	   *p0 = planes,
			   *p1 = p0 + n,
			   *p2 = p1 + n,
			   *p3 = p2 + n,
			   *p4 = p3 + n,
			   *p5 = p4 + n,
			   *p6 = p5 + n,
			   *p7 = p6 + n;
	uint32		i = 0;

	for (; i + 32 <= n; i += 32)
	{
		const __m256i w0 = bss_load2(vals + i + 0), w1 = bss_load2(vals + i + 2);
		const __m256i w2 = bss_load2(vals + i + 4), w3 = bss_load2(vals + i + 6);
		const __m256i w4 = bss_load2(vals + i + 8), w5 = bss_load2(vals + i + 10);
		const __m256i w6 = bss_load2(vals + i + 12), w7 = bss_load2(vals + i + 14);
		const __m256i a0 = _mm256_unpacklo_epi8(w0, w1), a1 = _mm256_unpackhi_epi8(w0, w1);
		const __m256i a2 = _mm256_unpacklo_epi8(w2, w3), a3 = _mm256_unpackhi_epi8(w2, w3);
		const __m256i a4 = _mm256_unpacklo_epi8(w4, w5), a5 = _mm256_unpackhi_epi8(w4, w5);
		const __m256i a6 = _mm256_unpacklo_epi8(w6, w7), a7 = _mm256_unpackhi_epi8(w6, w7);
		const __m256i t0 = _mm256_unpacklo_epi8(a0, a1), t1 = _mm256_unpackhi_epi8(a0, a1);
		const __m256i t2 = _mm256_unpacklo_epi8(a2, a3), t3 = _mm256_unpackhi_epi8(a2, a3);
		const __m256i t4 = _mm256_unpacklo_epi8(a4, a5), t5 = _mm256_unpackhi_epi8(a4, a5);
		const __m256i t6 = _mm256_unpacklo_epi8(a6, a7), t7 = _mm256_unpackhi_epi8(a6, a7);
		const __m256i u0 = _mm256_unpacklo_epi32(t0, t2), u1 = _mm256_unpackhi_epi32(t0, t2);
		const __m256i u2 = _mm256_unpacklo_epi32(t4, t6), u3 = _mm256_unpackhi_epi32(t4, t6);
		const __m256i u4 = _mm256_unpacklo_epi32(t1, t3), u5 = _mm256_unpackhi_epi32(t1, t3);
		const __m256i u6 = _mm256_unpacklo_epi32(t5, t7), u7 = _mm256_unpackhi_epi32(t5, t7);

		st2(p0 + i, _mm256_unpacklo_epi64(u0, u2));
		st2(p1 + i, _mm256_unpackhi_epi64(u0, u2));
		st2(p2 + i, _mm256_unpacklo_epi64(u1, u3));
		st2(p3 + i, _mm256_unpackhi_epi64(u1, u3));
		st2(p4 + i, _mm256_unpacklo_epi64(u4, u6));
		st2(p5 + i, _mm256_unpackhi_epi64(u4, u6));
		st2(p6 + i, _mm256_unpacklo_epi64(u5, u7));
		st2(p7 + i, _mm256_unpackhi_epi64(u5, u7));
	}
	for (; i < n; i++)
		for (uint32 b = 0; b < 8; b++)
			planes[(uint64) b * n + i] = ((const uint8 *) &vals[i])[b];
}

void
sift_cc_bytes_to_bits_avx2(const uint8 *flags, uint32 n, bool invert, uint8 *out)
{
	const __m256i z = _mm256_setzero_si256();
	uint32		i = 0;

	for (; i + 32 <= n; i += 32)
	{
		uint32		m = (uint32) _mm256_movemask_epi8(_mm256_cmpeq_epi8(ld2(flags + i), z));

		if (!invert)
			m = ~m;
		memcpy(out + (i >> 3), &m, 4);
	}
	if (i < n)
		sift_cc_bytes_to_bits_scalar(flags + i, n - i, invert, out + (i >> 3));
}

uint32
sift_cc_count_nonzero_u8_avx2(const uint8 *a, uint32 n)
{
	const __m256i z = _mm256_setzero_si256();
	uint32		c = 0;
	uint32		i = 0;

	for (; i + 32 <= n; i += 32)
		c += (uint32) __builtin_popcount(~(uint32) _mm256_movemask_epi8(_mm256_cmpeq_epi8(ld2(a + i), z)));
	return c + sift_cc_count_nonzero_u8_scalar(a + i, n - i);
}

static inline uint64
alprd_ld64(const uint8 *p)
{
	uint64		v;

	memcpy(&v, p, sizeof(v));
	return v;
}

bool
sift_cc_alprd_decode_f8_avx2(const uint8 *codes, uint64 clen, const uint8 *rights, uint64 rlen,
							 const uint16 *dict, uint8 nd, uint8 rb, uint8 tz,
							 uint32 k0, uint32 n, double *out)
{
	uint32		i = 0;

	if (rb <= 56 && n >= 8)
	{
		uint32		d32[8];
		__m256i		vdict;
		const __m256i vsh3 = _mm256_setr_epi32(0, 3, 6, 9, 12, 15, 18, 21);
		const __m256i vmask3 = _mm256_set1_epi32(7);
		const __m256i vnd_m1 = _mm256_set1_epi32((int) nd - 1);
		const __m256i vrmask = _mm256_set1_epi64x((long long) ((UINT64CONST(1) << rb) - 1));
		const __m128i vrb = _mm_cvtsi32_si128((int) rb);
		const __m128i vtz = _mm_cvtsi32_si128((int) tz);

		for (int k = 0; k < 8; k++)
			d32[k] = dict[k];
		vdict = ld2(d32);
		for (; i + 8 <= n; i += 8)
		{
			const uint32 row = k0 + i;
			const uint64 cbit = (uint64) row * 3;
			const uint64 rbit_last = (uint64) (row + 7) * rb;
			uint64		cw;
			__m256i		vcodes,
						vleft32;

			if ((cbit >> 3) + 8 > clen || (rbit_last >> 3) + 8 > rlen)
				break;
			cw = alprd_ld64(codes + (cbit >> 3)) >> (cbit & 7);
			vcodes = _mm256_and_si256(_mm256_srlv_epi32(_mm256_set1_epi32((int) (uint32) cw), vsh3), vmask3);
			if (nd < 8 && _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(vcodes, vnd_m1))) != 0)
				return false;
			vleft32 = _mm256_permutevar8x32_epi32(vdict, vcodes);
			for (uint32 g = 0; g < 2; g++)
			{
				const uint64 b0 = (uint64) (row + g * 4 + 0) * rb;
				const uint64 b1 = (uint64) (row + g * 4 + 1) * rb;
				const uint64 b2 = (uint64) (row + g * 4 + 2) * rb;
				const uint64 b3 = (uint64) (row + g * 4 + 3) * rb;
				const __m256i vraw = _mm256_set_epi64x((long long) alprd_ld64(rights + (b3 >> 3)),
													   (long long) alprd_ld64(rights + (b2 >> 3)),
													   (long long) alprd_ld64(rights + (b1 >> 3)),
													   (long long) alprd_ld64(rights + (b0 >> 3)));
				const __m256i vsh = _mm256_set_epi64x((long long) (b3 & 7), (long long) (b2 & 7),
													  (long long) (b1 & 7), (long long) (b0 & 7));
				const __m256i vr = _mm256_and_si256(_mm256_srlv_epi64(vraw, vsh), vrmask);
				const __m128i vl4 = g == 0 ? _mm256_castsi256_si128(vleft32) : _mm256_extracti128_si256(vleft32, 1);
				const __m256i vl = _mm256_sll_epi64(_mm256_cvtepu32_epi64(vl4), vrb);

				st2(out + i + g * 4, _mm256_sll_epi64(_mm256_or_si256(vl, vr), vtz));
			}
		}
	}
	if (i < n)
		return sift_cc_alprd_decode_f8_scalar(codes, clen, rights, rlen, dict, nd, rb, tz, k0 + i, n - i, out + i);
	return true;
}

#include "col/codec/vec.h"

CC_TABLE(avx2, sift_cc_for_sel_u64_avx2);

SIFT_VEC_POP
#endif							/* __x86_64__ */
