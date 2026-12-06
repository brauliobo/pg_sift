/*
 * col/granule/cfilt/simd_x86.c - AVX2 kernels for horizontal bitpacked range, set and dict filters (col/granule/cfilt/simd.h).
 */
#include "core/host.h"
#include "core/cpu.h"
#include "col/granule/cfilt/simd.h"

#if defined(__x86_64__)
#include <immintrin.h>

static inline uint32
hpack_guard_bytes(uint32 bits)
{
	if (bits == 32)
		return 32;
	if (bits <= 25)
		return 7 * bits + ((4 * bits) >> 3) + 16;
	return 7 * bits + ((6 * bits) >> 3) + 16;
}

SIFT_TARGET_AVX2 static inline void
hpack_prep25(uint32 bits, __m256i *shuf, __m256i *vsh, __m256i *vmask, uint32 *b4)
{
	uint8		s[32];
	uint32		sh[8];
	uint32		b4_off = (4 * bits) >> 3;

	for (uint32 k = 0; k < 8; k++)
	{
		uint32		bp = k * bits;
		uint32		bo = (bp >> 3) - (k >= 4 ? b4_off : 0);

		sh[k] = bp & 7;
		s[k * 4 + 0] = (uint8) (bo + 0);
		s[k * 4 + 1] = (uint8) (bo + 1);
		s[k * 4 + 2] = (uint8) (bo + 2);
		s[k * 4 + 3] = (uint8) (bo + 3);
	}
	*shuf = _mm256_loadu_si256((const __m256i *) s);
	*vsh = _mm256_loadu_si256((const __m256i *) sh);
	*vmask = _mm256_set1_epi32((int) ((UINT64CONST(1) << bits) - 1));
	*b4 = b4_off;
}

SIFT_TARGET_AVX2 static inline __m256i
hpack_load25(const uint8 *p, uint32 b4, __m256i shuf, __m256i vsh, __m256i vmask)
{
	__m128i		lo = _mm_loadu_si128((const __m128i *) p);
	__m128i		hi = _mm_loadu_si128((const __m128i *) (p + b4));
	__m256i		v = _mm256_inserti128_si256(_mm256_castsi128_si256(lo), hi, 1);

	v = _mm256_shuffle_epi8(v, shuf);
	v = _mm256_srlv_epi32(v, vsh);
	return _mm256_and_si256(v, vmask);
}

SIFT_TARGET_AVX2 static inline void
hpack_prep64(uint32 bits, __m256i *shuf_lo, __m256i *vsh_lo, __m256i *shuf_hi, __m256i *vsh_hi, __m256i *vmask, uint32 *b2, uint32 *b4, uint32 *b6)
{
	uint8		s0[32],
				s1[32];
	uint64		sh0[4],
				sh1[4];
	uint32		b2_off = (2 * bits) >> 3,
				b4_off = (4 * bits) >> 3,
				b6_off = (6 * bits) >> 3;

	for (uint32 k = 0; k < 4; k++)
	{
		uint32		bp0 = k * bits;
		uint32		bo0 = (bp0 >> 3) - (k >= 2 ? b2_off : 0);
		uint32		bp1 = (k + 4) * bits;
		uint32		bo1 = (bp1 >> 3) - (k >= 2 ? b6_off : b4_off);

		sh0[k] = bp0 & 7;
		sh1[k] = bp1 & 7;
		for (uint32 j = 0; j < 8; j++)
		{
			s0[k * 8 + j] = (uint8) (bo0 + j);
			s1[k * 8 + j] = (uint8) (bo1 + j);
		}
	}
	*shuf_lo = _mm256_loadu_si256((const __m256i *) s0);
	*vsh_lo = _mm256_loadu_si256((const __m256i *) sh0);
	*shuf_hi = _mm256_loadu_si256((const __m256i *) s1);
	*vsh_hi = _mm256_loadu_si256((const __m256i *) sh1);
	*vmask = _mm256_set1_epi64x((int64) (bits >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1));
	*b2 = b2_off;
	*b4 = b4_off;
	*b6 = b6_off;
}

SIFT_TARGET_AVX2 static inline void
hpack_load8_64(const uint8 *p, uint32 b2, uint32 b4, uint32 b6, __m256i shuf_lo, __m256i vsh_lo, __m256i shuf_hi, __m256i vsh_hi, __m256i vmask, __m256i *out_lo, __m256i *out_hi)
{
	__m128i		a0 = _mm_loadu_si128((const __m128i *) p);
	__m128i		a1 = _mm_loadu_si128((const __m128i *) (p + b2));
	__m256i		va = _mm256_inserti128_si256(_mm256_castsi128_si256(a0), a1, 1);
	__m128i		c0 = _mm_loadu_si128((const __m128i *) (p + b4));
	__m128i		c1 = _mm_loadu_si128((const __m128i *) (p + b6));
	__m256i		vc = _mm256_inserti128_si256(_mm256_castsi128_si256(c0), c1, 1);

	va = _mm256_and_si256(_mm256_srlv_epi64(_mm256_shuffle_epi8(va, shuf_lo), vsh_lo), vmask);
	vc = _mm256_and_si256(_mm256_srlv_epi64(_mm256_shuffle_epi8(vc, shuf_hi), vsh_hi), vmask);
	*out_lo = va;
	*out_hi = vc;
}

SIFT_TARGET_AVX2 static inline __m256i
hpack_load8_wide(const uint8 *p, uint32 bits, uint32 b2, uint32 b4, uint32 b6, __m256i shuf_lo, __m256i vsh_lo, __m256i shuf_hi, __m256i vsh_hi, __m256i vmask)
{
	__m256i		a,
				b;
	const __m256i perm_lo = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);

	if (bits == 32)
		return _mm256_loadu_si256((const __m256i *) p);
	if (bits <= 25)
		return hpack_load25(p, b4, shuf_lo, vsh_lo, vmask);
	hpack_load8_64(p, b2, b4, b6, shuf_lo, vsh_lo, shuf_hi, vsh_hi, vmask, &a, &b);
	a = _mm256_permutevar8x32_epi32(a, perm_lo);
	b = _mm256_permutevar8x32_epi32(b, perm_lo);
	return _mm256_blend_epi32(a, b, 0xF0);
}

SIFT_TARGET_AVX2 void
sift_cf_range_w8_avx2(const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out)
{
	const __m256i va = _mm256_set1_epi8((char) a),
				vs = _mm256_set1_epi8((char) span);
	uint32		full = n / 64;

	for (uint32 w = 0; w < full; w++)
	{
		uint64		m[2];

		for (int h = 0; h < 2; h++)
		{
			__m256i		d = _mm256_sub_epi8(_mm256_loadu_si256((const __m256i *) (p + (size_t) w * 64 + h * 32)), va);

			m[h] = (uint32) _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_min_epu8(d, vs), d));
		}
		out[w] = m[0] | m[1] << 32;
	}
	if (n % 64)
	{
		uint8		tmp[64];
		uint64		m = 0;

		memset(tmp, 0, sizeof(tmp));
		memcpy(tmp, p + (size_t) full * 64, n % 64);
		for (uint32 j = 0; j < n % 64; j++)
			m |= (uint64) ((uint8) (tmp[j] - a) <= span) << j;
		out[full] = m;
	}
}

SIFT_TARGET_AVX2 uint32
sift_cf_range_hpack_avx2(const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out)
{
	size_t		total = ((size_t) n * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	__m256i		sh0 = _mm256_setzero_si256(),
				vsh0 = _mm256_setzero_si256(),
				sh1 = _mm256_setzero_si256(),
				vsh1 = _mm256_setzero_si256(),
				vmask = _mm256_setzero_si256();
	uint32		b2 = 0,
				b4 = 0,
				b6 = 0;
	const __m256i va = _mm256_set1_epi32((int) a),
				vs = _mm256_set1_epi32((int) span);
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	if (bits <= 25)
		hpack_prep25(bits, &sh0, &vsh0, &vmask, &b4);
	else if (bits != 32)
		hpack_prep64(bits, &sh0, &vsh0, &sh1, &vsh1, &vmask, &b2, &b4, &b6);
	for (; (w + 1) * 64 <= n; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint64		m = 0;

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 g = 0; g < 8; g++)
		{
			__m256i		u = hpack_load8_wide(packed + off + (size_t) g * bits, bits, b2, b4, b6, sh0, vsh0, sh1, vsh1, vmask);
			__m256i		d = _mm256_sub_epi32(u, va);
			__m256i		cmp = _mm256_cmpeq_epi32(_mm256_min_epu32(d, vs), d);
			uint32		m8 = (uint32) _mm256_movemask_ps(_mm256_castsi256_ps(cmp));

			m |= (uint64) m8 << (g * 8);
		}
		out[w] = m;
	}
	return w * 64;
}

SIFT_TARGET_AVX2 uint32
sift_cf_bitmap_hpack_avx2(const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out)
{
	size_t		total = ((size_t) n * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	uint32		lim32 = lim > PG_UINT32_MAX ? PG_UINT32_MAX : (uint32) lim;
	__m256i		sh0 = _mm256_setzero_si256(),
				vsh0 = _mm256_setzero_si256(),
				sh1 = _mm256_setzero_si256(),
				vsh1 = _mm256_setzero_si256(),
				vmask = _mm256_setzero_si256();
	uint32		b2 = 0,
				b4 = 0,
				b6 = 0;
	const __m256i vlim = _mm256_set1_epi32((int) lim32),
				v31 = _mm256_set1_epi32(31),
				v1 = _mm256_set1_epi32(1),
				vzero = _mm256_setzero_si256();
	const int  *bm32 = (const int *) bm;
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	if (bits <= 25)
		hpack_prep25(bits, &sh0, &vsh0, &vmask, &b4);
	else if (bits != 32)
		hpack_prep64(bits, &sh0, &vsh0, &sh1, &vsh1, &vmask, &b2, &b4, &b6);
	for (; (w + 1) * 64 <= n; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint64		m = 0;

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 g = 0; g < 8; g++)
		{
			__m256i		u = hpack_load8_wide(packed + off + (size_t) g * bits, bits, b2, b4, b6, sh0, vsh0, sh1, vsh1, vmask);
			__m256i		in_rng = _mm256_cmpeq_epi32(_mm256_min_epu32(u, vlim), u);
			__m256i		safe_u = _mm256_and_si256(u, in_rng);
			__m256i		widx = _mm256_srli_epi32(safe_u, 5);
			__m256i		words = _mm256_mask_i32gather_epi32(vzero, bm32, widx, in_rng, 4);
			__m256i		bit = _mm256_and_si256(_mm256_srlv_epi32(words, _mm256_and_si256(safe_u, v31)), v1);
			__m256i		hit = _mm256_and_si256(in_rng, _mm256_cmpeq_epi32(bit, v1));
			uint32		m8 = (uint32) _mm256_movemask_ps(_mm256_castsi256_ps(hit));

			m |= (uint64) m8 << (g * 8);
		}
		out[w] = m;
	}
	return w * 64;
}

SIFT_TARGET_AVX2 uint32
sift_cf_set_hpack_avx2(const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out)
{
	size_t		total = ((size_t) n * bits + 7) / 8;
	uint32		guard = hpack_guard_bytes(bits);
	__m256i		sh0 = _mm256_setzero_si256(),
				vsh0 = _mm256_setzero_si256(),
				sh1 = _mm256_setzero_si256(),
				vsh1 = _mm256_setzero_si256(),
				vmask = _mm256_setzero_si256(),
				vkeys[16];
	uint32		b2 = 0,
				b4 = 0,
				b6 = 0,
				w = 0;

	if (bits < 1 || bits > 32 || nset == 0 || nset > 16)
		return 0;
	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = _mm256_set1_epi32((int) vals[k]);
	if (bits <= 25)
		hpack_prep25(bits, &sh0, &vsh0, &vmask, &b4);
	else if (bits != 32)
		hpack_prep64(bits, &sh0, &vsh0, &sh1, &vsh1, &vmask, &b2, &b4, &b6);
	for (; (w + 1) * 64 <= n; w++)
	{
		size_t		off = (size_t) w * bits * 8;
		uint64		m = 0;

		if (off + (size_t) 7 * bits + guard > total && !(bits == 32 && off + 256 <= total))
			break;
		for (uint32 g = 0; g < 8; g++)
		{
			__m256i		u = hpack_load8_wide(packed + off + (size_t) g * bits, bits, b2, b4, b6, sh0, vsh0, sh1, vsh1, vmask);
			__m256i		acc = _mm256_cmpeq_epi32(u, vkeys[0]);

			for (uint32 k = 1; k < nset; k++)
				acc = _mm256_or_si256(acc, _mm256_cmpeq_epi32(u, vkeys[k]));
			m |= (uint64) (uint32) _mm256_movemask_ps(_mm256_castsi256_ps(acc)) << (g * 8);
		}
		out[w] = m;
	}
	return w * 64;
}

#endif
