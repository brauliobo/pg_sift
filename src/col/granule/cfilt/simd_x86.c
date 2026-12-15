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

/* The state of the 8-value loads of a horizontally packed array: the shuffles of its width and the bytes it holds */
typedef struct HpackLoad
{
	__m256i		sh0,
				vsh0,
				sh1,
				vsh1,
				vmask;
	uint32		bits,
				b2,
				b4,
				b6,
				guard;
	size_t		total;
} HpackLoad;

SIFT_TARGET_AVX2 static pg_attribute_always_inline void
hpack_load_init(HpackLoad *l, uint32 bits, uint32 n)
{
	*l = (HpackLoad) {.bits = bits,.guard = hpack_guard_bytes(bits),.total = ((size_t) n * bits + 7) / 8};
	if (bits <= 25)
		hpack_prep25(bits, &l->sh0, &l->vsh0, &l->vmask, &l->b4);
	else if (bits != 32)
		hpack_prep64(bits, &l->sh0, &l->vsh0, &l->sh1, &l->vsh1, &l->vmask, &l->b2, &l->b4, &l->b6);
}

/* Word w (values 64w to 64w + 63) is read without a load past the packed bytes */
static inline bool
hpack_word_fits(const HpackLoad *l, uint32 w)
{
	size_t		off = (size_t) w * l->bits * 8;

	return off + (size_t) 7 * l->bits + l->guard <= l->total || (l->bits == 32 && off + 256 <= l->total);
}

/* Values 64w + 8g to 64w + 8g + 7 */
SIFT_TARGET_AVX2 static pg_attribute_always_inline __m256i
hpack_load8(const HpackLoad *l, const uint8 *packed, uint32 w, uint32 g)
{
	return hpack_load8_wide(packed + (size_t) w * l->bits * 8 + (size_t) g * l->bits, l->bits, l->b2, l->b4, l->b6, l->sh0, l->vsh0, l->sh1, l->vsh1, l->vmask);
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
		uint8		tmp[64] pg_attribute_aligned(64);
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
	HpackLoad	l;
	const __m256i va = _mm256_set1_epi32((int) a),
				vs = _mm256_set1_epi32((int) span);
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	hpack_load_init(&l, bits, n);
	for (; (w + 1) * 64 <= n && hpack_word_fits(&l, w); w++)
	{
		uint64		m = 0;

		for (uint32 g = 0; g < 8; g++)
		{
			__m256i		u = hpack_load8(&l, packed, w, g);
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
	uint32		lim32 = lim > PG_UINT32_MAX ? PG_UINT32_MAX : (uint32) lim;
	HpackLoad	l;
	const __m256i vlim = _mm256_set1_epi32((int) lim32),
				v31 = _mm256_set1_epi32(31),
				v1 = _mm256_set1_epi32(1),
				vzero = _mm256_setzero_si256();
	const int  *bm32 = (const int *) bm;
	uint32		w = 0;

	if (bits < 1 || bits > 32)
		return 0;
	hpack_load_init(&l, bits, n);
	for (; (w + 1) * 64 <= n && hpack_word_fits(&l, w); w++)
	{
		uint64		m = 0;

		for (uint32 g = 0; g < 8; g++)
		{
			__m256i		u = hpack_load8(&l, packed, w, g);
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
	HpackLoad	l;
	__m256i		vkeys[16] pg_attribute_aligned(64);
	uint32		w = 0;

	if (bits < 1 || bits > 32 || nset == 0 || nset > 16)
		return 0;
	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = _mm256_set1_epi32((int) vals[k]);
	hpack_load_init(&l, bits, n);
	for (; (w + 1) * 64 <= n && hpack_word_fits(&l, w); w++)
	{
		uint64		m = 0;

		for (uint32 g = 0; g < 8; g++)
		{
			__m256i		u = hpack_load8(&l, packed, w, g);
			__m256i		acc = _mm256_cmpeq_epi32(u, vkeys[0]);

			for (uint32 k = 1; k < nset; k++)
				acc = _mm256_or_si256(acc, _mm256_cmpeq_epi32(u, vkeys[k]));
			m |= (uint64) (uint32) _mm256_movemask_ps(_mm256_castsi256_ps(acc)) << (g * 8);
		}
		out[w] = m;
	}
	return w * 64;
}

/* ---- fused vertical 32-lane bitpacked set and bitmap kernels ---- */

SIFT_TARGET_AVX2 static pg_attribute_always_inline __m256i
vblock_load8_avx2(const uint8 *a, const uint8 *b, uint32 g, bool cross, __m128i vsh, __m128i vrsh, __m256i vmask)
{
	__m256i		x = _mm256_loadu_si256((const __m256i *) (a + g * 32));

	x = _mm256_srl_epi32(x, vsh);
	if (cross)
	{
		__m256i		y = _mm256_loadu_si256((const __m256i *) (b + g * 32));

		x = _mm256_or_si256(x, _mm256_sll_epi32(y, vrsh));
	}
	return _mm256_and_si256(x, vmask);
}

SIFT_TARGET_AVX2 void
sift_cf_vblock_set_avx2(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out)
{
	__m256i		vkeys[16] pg_attribute_aligned(64);
	const __m256i vmask = _mm256_set1_epi32((int) (W >= 32 ? ~0u : (1u << W) - 1));

	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = _mm256_set1_epi32((int) vals[k]);
	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W;
		uint32		sh = bp & 31;
		bool		cross = sh + W > 32;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;
		const uint8 *b = a + 128;
		__m128i		vsh = _mm_cvtsi32_si128((int) sh);
		__m128i		vrsh = _mm_cvtsi32_si128((int) (32 - sh));
		uint32		rmask = 0;

		for (uint32 g = 0; g < 4; g++)
		{
			__m256i		u = vblock_load8_avx2(a, b, g, cross, vsh, vrsh, vmask);
			__m256i		acc = _mm256_cmpeq_epi32(u, vkeys[0]);

			for (uint32 k = 1; k < nset; k++)
				acc = _mm256_or_si256(acc, _mm256_cmpeq_epi32(u, vkeys[k]));
			rmask |= (uint32) _mm256_movemask_ps(_mm256_castsi256_ps(acc)) << (g * 8);
		}
		if ((r & 1) == 0)
			out[r >> 1] = (uint64) rmask;
		else
			out[r >> 1] |= (uint64) rmask << 32;
	}
}

SIFT_TARGET_AVX2 void
sift_cf_vblock_bitmap_avx2(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out)
{
	uint32		lim32 = lim > PG_UINT32_MAX ? PG_UINT32_MAX : (uint32) lim;
	const __m256i vmask = _mm256_set1_epi32((int) (W >= 32 ? ~0u : (1u << W) - 1));
	const __m256i vlim = _mm256_set1_epi32((int) lim32);
	const __m256i v31 = _mm256_set1_epi32(31);
	const __m256i v1 = _mm256_set1_epi32(1);
	const __m256i vzero = _mm256_setzero_si256();
	const int  *bm32 = (const int *) bm;
	const bool	small = lim32 < 32;
	const __m256i vbm0 = small ? _mm256_set1_epi32(bm32[0]) : vzero;

	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W;
		uint32		sh = bp & 31;
		bool		cross = sh + W > 32;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;
		const uint8 *b = a + 128;
		__m128i		vsh = _mm_cvtsi32_si128((int) sh);
		__m128i		vrsh = _mm_cvtsi32_si128((int) (32 - sh));
		uint32		rmask = 0;

		for (uint32 g = 0; g < 4; g++)
		{
			__m256i		u = vblock_load8_avx2(a, b, g, cross, vsh, vrsh, vmask);
			__m256i		in_rng = _mm256_cmpeq_epi32(_mm256_min_epu32(u, vlim), u);
			__m256i		safe_u = _mm256_and_si256(u, in_rng);
			__m256i		words = small ? vbm0 : _mm256_mask_i32gather_epi32(vzero, bm32, _mm256_srli_epi32(safe_u, 5), in_rng, 4);
			__m256i		bit = _mm256_and_si256(_mm256_srlv_epi32(words, _mm256_and_si256(safe_u, v31)), v1);
			__m256i		hit = _mm256_and_si256(in_rng, _mm256_cmpeq_epi32(bit, v1));

			rmask |= (uint32) _mm256_movemask_ps(_mm256_castsi256_ps(hit)) << (g * 8);
		}
		if ((r & 1) == 0)
			out[r >> 1] = (uint64) rmask;
		else
			out[r >> 1] |= (uint64) rmask << 32;
	}
}

SIFT_TARGET_AVX512 static pg_attribute_always_inline __m512i
vblock_load16_avx512(const uint8 *a, const uint8 *b, uint32 half, bool cross, __m128i vsh, __m128i vrsh, __m512i vmask)
{
	__m512i		x = _mm512_loadu_si512((const void *) (a + half * 64));

	x = _mm512_srl_epi32(x, vsh);
	if (cross)
	{
		__m512i		y = _mm512_loadu_si512((const void *) (b + half * 64));

		x = _mm512_or_si512(x, _mm512_sll_epi32(y, vrsh));
	}
	return _mm512_and_si512(x, vmask);
}

SIFT_TARGET_AVX512 void
sift_cf_vblock_set_avx512(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out)
{
	__m512i		vkeys[16] pg_attribute_aligned(64);
	const __m512i vmask = _mm512_set1_epi32((int) (W >= 32 ? ~0u : (1u << W) - 1));

	for (uint32 k = 0; k < nset; k++)
		vkeys[k] = _mm512_set1_epi32((int) vals[k]);
	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W;
		uint32		sh = bp & 31;
		bool		cross = sh + W > 32;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;
		const uint8 *b = a + 128;
		__m128i		vsh = _mm_cvtsi32_si128((int) sh);
		__m128i		vrsh = _mm_cvtsi32_si128((int) (32 - sh));
		__m512i		u0 = vblock_load16_avx512(a, b, 0, cross, vsh, vrsh, vmask);
		__m512i		u1 = vblock_load16_avx512(a, b, 1, cross, vsh, vrsh, vmask);
		__mmask16	m0 = _mm512_cmpeq_epi32_mask(u0, vkeys[0]);
		__mmask16	m1 = _mm512_cmpeq_epi32_mask(u1, vkeys[0]);
		uint32		rmask;

		for (uint32 k = 1; k < nset; k++)
		{
			m0 |= _mm512_cmpeq_epi32_mask(u0, vkeys[k]);
			m1 |= _mm512_cmpeq_epi32_mask(u1, vkeys[k]);
		}
		rmask = (uint32) m0 | ((uint32) m1 << 16);
		if ((r & 1) == 0)
			out[r >> 1] = (uint64) rmask;
		else
			out[r >> 1] |= (uint64) rmask << 32;
	}
}

SIFT_TARGET_AVX512 void
sift_cf_vblock_bitmap_avx512(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out)
{
	uint32		lim32 = lim > PG_UINT32_MAX ? PG_UINT32_MAX : (uint32) lim;
	const __m512i vmask = _mm512_set1_epi32((int) (W >= 32 ? ~0u : (1u << W) - 1));
	const __m512i vlim = _mm512_set1_epi32((int) lim32);
	const __m512i v31 = _mm512_set1_epi32(31);
	const __m512i v1 = _mm512_set1_epi32(1);
	const __m512i vzero = _mm512_setzero_si512();
	const int  *bm32 = (const int *) bm;
	const bool	small = lim32 < 32;
	const __m512i vbm0 = small ? _mm512_set1_epi32(bm32[0]) : vzero;

	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W;
		uint32		sh = bp & 31;
		bool		cross = sh + W > 32;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;
		const uint8 *b = a + 128;
		__m128i		vsh = _mm_cvtsi32_si128((int) sh);
		__m128i		vrsh = _mm_cvtsi32_si128((int) (32 - sh));
		__m512i		u0 = vblock_load16_avx512(a, b, 0, cross, vsh, vrsh, vmask);
		__m512i		u1 = vblock_load16_avx512(a, b, 1, cross, vsh, vrsh, vmask);
		__mmask16	in0 = _mm512_cmple_epu32_mask(u0, vlim);
		__mmask16	in1 = _mm512_cmple_epu32_mask(u1, vlim);
		__m512i		w0 = small ? vbm0 : _mm512_mask_i32gather_epi32(vzero, in0, _mm512_srli_epi32(u0, 5), bm32, 4);
		__m512i		w1 = small ? vbm0 : _mm512_mask_i32gather_epi32(vzero, in1, _mm512_srli_epi32(u1, 5), bm32, 4);
		__mmask16	m0 = _mm512_mask_test_epi32_mask(in0, _mm512_srlv_epi32(w0, _mm512_and_si512(u0, v31)), v1);
		__mmask16	m1 = _mm512_mask_test_epi32_mask(in1, _mm512_srlv_epi32(w1, _mm512_and_si512(u1, v31)), v1);
		uint32		rmask = (uint32) m0 | ((uint32) m1 << 16);

		if ((r & 1) == 0)
			out[r >> 1] = (uint64) rmask;
		else
			out[r >> 1] |= (uint64) rmask << 32;
	}
}

#endif
