/* Plane-span validation and byte-plane transposition for Format 2 scope chunk streams. */
#include "postgres.h"

#include "col/f2/scope/chunk_tree.h"
#include "core/bounds.h"
#include "core/cpu.h"

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

bool
sift_scope_spans_valid(const ScopePlaneSpan *spans, uint32 nspans, uint64 rawlen)
{
	for (uint32 i = 0; i < nspans; i++)
		if (spans[i].width == 0 || !sift_range_within(spans[i].off, (uint64) spans[i].nrec * spans[i].width, rawlen))
			return false;
	return true;
}

static void
transpose_u8_scalar(uint8 *dst, const uint8 *src, uint64 rows, uint64 cols)
{
	for (uint64 r = 0; r < rows; r++)
	{
		const uint8 *srow = src + r * cols;

		for (uint64 c = 0; c < cols; c++)
			dst[c * rows + r] = srow[c];
	}
}

#if defined(__x86_64__)
static SIFT_TARGET_AVX2 void
transpose_16x8_avx2(uint8 *dst, const uint8 *src, uint64 rows, uint64 cols, uint64 r0, uint64 c0)
{
	__m256i		x[8];

	for (uint32 k = 0; k < 8; k++)
	{
		const __m128i lo = _mm_loadl_epi64((const __m128i *) (src + (r0 + k) * cols + c0));
		const __m128i hi = _mm_loadl_epi64((const __m128i *) (src + (r0 + k + 8) * cols + c0));

		x[k] = _mm256_inserti128_si256(_mm256_castsi128_si256(lo), hi, 1);
	}
	{
		const __m256i t0 = _mm256_unpacklo_epi8(x[0], x[1]);
		const __m256i t1 = _mm256_unpacklo_epi8(x[2], x[3]);
		const __m256i t2 = _mm256_unpacklo_epi8(x[4], x[5]);
		const __m256i t3 = _mm256_unpacklo_epi8(x[6], x[7]);
		const __m256i u0 = _mm256_unpacklo_epi16(t0, t1);
		const __m256i u1 = _mm256_unpackhi_epi16(t0, t1);
		const __m256i u2 = _mm256_unpacklo_epi16(t2, t3);
		const __m256i u3 = _mm256_unpackhi_epi16(t2, t3);
		const __m256i v0 = _mm256_permute4x64_epi64(_mm256_unpacklo_epi32(u0, u2), 0xD8);
		const __m256i v1 = _mm256_permute4x64_epi64(_mm256_unpackhi_epi32(u0, u2), 0xD8);
		const __m256i v2 = _mm256_permute4x64_epi64(_mm256_unpacklo_epi32(u1, u3), 0xD8);
		const __m256i v3 = _mm256_permute4x64_epi64(_mm256_unpackhi_epi32(u1, u3), 0xD8);

		_mm_storeu_si128((__m128i *) (dst + (c0 + 0) * rows + r0), _mm256_castsi256_si128(v0));
		_mm_storeu_si128((__m128i *) (dst + (c0 + 1) * rows + r0), _mm256_extracti128_si256(v0, 1));
		_mm_storeu_si128((__m128i *) (dst + (c0 + 2) * rows + r0), _mm256_castsi256_si128(v1));
		_mm_storeu_si128((__m128i *) (dst + (c0 + 3) * rows + r0), _mm256_extracti128_si256(v1, 1));
		_mm_storeu_si128((__m128i *) (dst + (c0 + 4) * rows + r0), _mm256_castsi256_si128(v2));
		_mm_storeu_si128((__m128i *) (dst + (c0 + 5) * rows + r0), _mm256_extracti128_si256(v2, 1));
		_mm_storeu_si128((__m128i *) (dst + (c0 + 6) * rows + r0), _mm256_castsi256_si128(v3));
		_mm_storeu_si128((__m128i *) (dst + (c0 + 7) * rows + r0), _mm256_extracti128_si256(v3, 1));
	}
}

static SIFT_TARGET_AVX2 void
transpose_8x8_avx2(uint8 *dst, const uint8 *src, uint64 rows, uint64 cols, uint64 r0, uint64 c0)
{
	__m128i		x[8];

	for (uint32 k = 0; k < 8; k++)
		x[k] = _mm_loadl_epi64((const __m128i *) (src + (r0 + k) * cols + c0));
	{
		const __m128i t0 = _mm_unpacklo_epi8(x[0], x[1]);
		const __m128i t1 = _mm_unpacklo_epi8(x[2], x[3]);
		const __m128i t2 = _mm_unpacklo_epi8(x[4], x[5]);
		const __m128i t3 = _mm_unpacklo_epi8(x[6], x[7]);
		const __m128i u0 = _mm_unpacklo_epi16(t0, t1);
		const __m128i u1 = _mm_unpackhi_epi16(t0, t1);
		const __m128i u2 = _mm_unpacklo_epi16(t2, t3);
		const __m128i u3 = _mm_unpackhi_epi16(t2, t3);
		const __m128i v0 = _mm_unpacklo_epi32(u0, u2);
		const __m128i v1 = _mm_unpackhi_epi32(u0, u2);
		const __m128i v2 = _mm_unpacklo_epi32(u1, u3);
		const __m128i v3 = _mm_unpackhi_epi32(u1, u3);

		_mm_storel_epi64((__m128i *) (dst + (c0 + 0) * rows + r0), v0);
		_mm_storel_epi64((__m128i *) (dst + (c0 + 1) * rows + r0), _mm_srli_si128(v0, 8));
		_mm_storel_epi64((__m128i *) (dst + (c0 + 2) * rows + r0), v1);
		_mm_storel_epi64((__m128i *) (dst + (c0 + 3) * rows + r0), _mm_srli_si128(v1, 8));
		_mm_storel_epi64((__m128i *) (dst + (c0 + 4) * rows + r0), v2);
		_mm_storel_epi64((__m128i *) (dst + (c0 + 5) * rows + r0), _mm_srli_si128(v2, 8));
		_mm_storel_epi64((__m128i *) (dst + (c0 + 6) * rows + r0), v3);
		_mm_storel_epi64((__m128i *) (dst + (c0 + 7) * rows + r0), _mm_srli_si128(v3, 8));
	}
}

static SIFT_TARGET_AVX2 void
transpose_u8_avx2(uint8 *dst, const uint8 *src, uint64 rows, uint64 cols)
{
	uint64		r = 0;
	const uint64 cols8 = cols & ~UINT64CONST(7);

	for (; r + 16 <= rows; r += 16)
		for (uint64 c = 0; c < cols8; c += 8)
			transpose_16x8_avx2(dst, src, rows, cols, r, c);
	for (; r + 8 <= rows; r += 8)
		for (uint64 c = 0; c < cols8; c += 8)
			transpose_8x8_avx2(dst, src, rows, cols, r, c);
	if (cols8 < cols)
		for (uint64 rr = 0; rr < r; rr++)
		{
			const uint8 *srow = src + rr * cols;

			for (uint64 c = cols8; c < cols; c++)
				dst[c * rows + rr] = srow[c];
		}
	for (; r < rows; r++)
	{
		const uint8 *srow = src + r * cols;

		for (uint64 c = 0; c < cols; c++)
			dst[c * rows + r] = srow[c];
	}
}
#elif defined(SIFT_HAVE_NEON)
static void
transpose_8x8_neon(uint8 *dst, const uint8 *src, uint64 rows, uint64 cols, uint64 r0, uint64 c0)
{
	const uint8x8_t x0 = vld1_u8(src + (r0 + 0) * cols + c0);
	const uint8x8_t x1 = vld1_u8(src + (r0 + 1) * cols + c0);
	const uint8x8_t x2 = vld1_u8(src + (r0 + 2) * cols + c0);
	const uint8x8_t x3 = vld1_u8(src + (r0 + 3) * cols + c0);
	const uint8x8_t x4 = vld1_u8(src + (r0 + 4) * cols + c0);
	const uint8x8_t x5 = vld1_u8(src + (r0 + 5) * cols + c0);
	const uint8x8_t x6 = vld1_u8(src + (r0 + 6) * cols + c0);
	const uint8x8_t x7 = vld1_u8(src + (r0 + 7) * cols + c0);
	const uint16x4_t t0l = vreinterpret_u16_u8(vzip1_u8(x0, x1));
	const uint16x4_t t0h = vreinterpret_u16_u8(vzip2_u8(x0, x1));
	const uint16x4_t t1l = vreinterpret_u16_u8(vzip1_u8(x2, x3));
	const uint16x4_t t1h = vreinterpret_u16_u8(vzip2_u8(x2, x3));
	const uint16x4_t t2l = vreinterpret_u16_u8(vzip1_u8(x4, x5));
	const uint16x4_t t2h = vreinterpret_u16_u8(vzip2_u8(x4, x5));
	const uint16x4_t t3l = vreinterpret_u16_u8(vzip1_u8(x6, x7));
	const uint16x4_t t3h = vreinterpret_u16_u8(vzip2_u8(x6, x7));
	const uint32x2_t u0 = vreinterpret_u32_u16(vzip1_u16(t0l, t1l));
	const uint32x2_t u1 = vreinterpret_u32_u16(vzip2_u16(t0l, t1l));
	const uint32x2_t u2 = vreinterpret_u32_u16(vzip1_u16(t0h, t1h));
	const uint32x2_t u3 = vreinterpret_u32_u16(vzip2_u16(t0h, t1h));
	const uint32x2_t u4 = vreinterpret_u32_u16(vzip1_u16(t2l, t3l));
	const uint32x2_t u5 = vreinterpret_u32_u16(vzip2_u16(t2l, t3l));
	const uint32x2_t u6 = vreinterpret_u32_u16(vzip1_u16(t2h, t3h));
	const uint32x2_t u7 = vreinterpret_u32_u16(vzip2_u16(t2h, t3h));

	vst1_u8(dst + (c0 + 0) * rows + r0, vreinterpret_u8_u32(vzip1_u32(u0, u4)));
	vst1_u8(dst + (c0 + 1) * rows + r0, vreinterpret_u8_u32(vzip2_u32(u0, u4)));
	vst1_u8(dst + (c0 + 2) * rows + r0, vreinterpret_u8_u32(vzip1_u32(u1, u5)));
	vst1_u8(dst + (c0 + 3) * rows + r0, vreinterpret_u8_u32(vzip2_u32(u1, u5)));
	vst1_u8(dst + (c0 + 4) * rows + r0, vreinterpret_u8_u32(vzip1_u32(u2, u6)));
	vst1_u8(dst + (c0 + 5) * rows + r0, vreinterpret_u8_u32(vzip2_u32(u2, u6)));
	vst1_u8(dst + (c0 + 6) * rows + r0, vreinterpret_u8_u32(vzip1_u32(u3, u7)));
	vst1_u8(dst + (c0 + 7) * rows + r0, vreinterpret_u8_u32(vzip2_u32(u3, u7)));
}

static void
transpose_u8_neon(uint8 *dst, const uint8 *src, uint64 rows, uint64 cols)
{
	uint64		r = 0;
	const uint64 cols8 = cols & ~UINT64CONST(7);

	for (; r + 8 <= rows; r += 8)
		for (uint64 c = 0; c < cols8; c += 8)
			transpose_8x8_neon(dst, src, rows, cols, r, c);
	if (cols8 < cols)
		for (uint64 rr = 0; rr < r; rr++)
		{
			const uint8 *srow = src + rr * cols;

			for (uint64 c = cols8; c < cols; c++)
				dst[c * rows + rr] = srow[c];
		}
	for (; r < rows; r++)
	{
		const uint8 *srow = src + r * cols;

		for (uint64 c = 0; c < cols; c++)
			dst[c * rows + r] = srow[c];
	}
}
#endif

void
sift_scope_planes_move(char *to, const char *from, uint64 nrec, uint32 width, bool put)
{
	const uint64 rows = put ? nrec : (uint64) width;
	const uint64 cols = put ? (uint64) width : nrec;

	if (rows == 0 || cols == 0)
		return;
	if (rows == 1 || cols == 1)
	{
		memcpy(to, from, (Size) (rows * cols));
		return;
	}
#if defined(__x86_64__)
	if (rows >= 8 && cols >= 8 && sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
	{
		transpose_u8_avx2((uint8 *) to, (const uint8 *) from, rows, cols);
		return;
	}
#elif defined(SIFT_HAVE_NEON)
	if (rows >= 8 && cols >= 8 && sift_cpu.active >= SIFT_SIMD_NEON && (sift_cpu.flags & SIFT_CPU_NEON))
	{
		transpose_u8_neon((uint8 *) to, (const uint8 *) from, rows, cols);
		return;
	}
#endif
	transpose_u8_scalar((uint8 *) to, (const uint8 *) from, rows, cols);
}
