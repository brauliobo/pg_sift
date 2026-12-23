/* AVX2 + BMI1/2 + POPCNT kernels (x86-64-v3); function-level target, safe to link on any x86-64. */
#if defined(__x86_64__)
#include "core/host.h"
#define SIFT_VEC_AVX2
#include "core/simd_isa.h"
SIFT_VEC_PUSH

#define KFN(x) x##_avx2
#define or_wide_avx2 sift_or_wide_gen
#define andnot_wide_avx2 sift_andnot_wide_gen
#include "bm25/bitmap/kern.h"

/* w >= 16, multiple of 8: one 32-byte, 16-byte and 8-byte step as needed */
SIFT_INLINE int and_wide_avx2(uint8_t *d, const uint8_t *a, const uint8_t *b, uint32_t w)
{
	__m256i acc = _mm256_setzero_si256();
	uint32_t q = 0;
	for (; q + 32 <= w; q += 32) {
		__m256i x = _mm256_and_si256(_mm256_loadu_si256((const __m256i *)(a + q)), _mm256_loadu_si256((const __m256i *)(b + q)));
		_mm256_storeu_si256((__m256i *)(d + q), x);
		acc = _mm256_or_si256(acc, x);
	}
	if (q + 16 <= w) {
		__m128i x = _mm_and_si128(_mm_loadu_si128((const __m128i *)(a + q)), _mm_loadu_si128((const __m128i *)(b + q)));
		_mm_storeu_si128((__m128i *)(d + q), x);
		acc = _mm256_or_si256(acc, _mm256_castsi128_si256(x));
		q += 16;
	}
	uint64_t t = 0;
	if (q < w) sift_st8(d + q, t = sift_ld8(a + q) & sift_ld8(b + q));
	return !_mm256_testz_si256(acc, acc) || t;
}

SIFT_INLINE uint64_t cnt_wide_avx2(const uint8_t *a, const uint8_t *b, uint32_t w)
{
	uint64_t c = 0;
	for (uint32_t q = 0; q < w; q += 8) c += (uint64_t)_mm_popcnt_u64(sift_ld8(a + q) & sift_ld8(b + q));
	return c;
}

#define SIFT_KERN_CUSTOM_ENCODE
#define SIFT_KERN_CUSTOM_OM_SCAN
#define SIFT_KERN_TMPL
#include "bm25/bitmap/kern.h"

/* Mula's nibble-LUT popcount for regions of 64+ bytes */
static uint64_t popcount_avx2_lut(const uint8_t *p, size_t n)
{
	const __m256i lut = _mm256_setr_epi8(0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4);
	const __m256i low = _mm256_set1_epi8(0x0f);
	__m256i acc = _mm256_setzero_si256();
	size_t i = 0;
	for (; i + 32 <= n; i += 32) {
		__m256i v = _mm256_loadu_si256((const __m256i *)(p + i));
		__m256i c = _mm256_add_epi8(_mm256_shuffle_epi8(lut, _mm256_and_si256(v, low)),
					    _mm256_shuffle_epi8(lut, _mm256_and_si256(_mm256_srli_epi16(v, 4), low)));
		acc = _mm256_add_epi64(acc, _mm256_sad_epu8(c, _mm256_setzero_si256()));
	}
	uint64_t c = (uint64_t)(_mm256_extract_epi64(acc, 0) + _mm256_extract_epi64(acc, 1) + _mm256_extract_epi64(acc, 2) + _mm256_extract_epi64(acc, 3));
	return c + popcount_avx2(p + i, n - i);
}

static uint64_t popcount_avx2_dispatch(const uint8_t *p, size_t n) { return n >= 64 ? popcount_avx2_lut(p, n) : popcount_avx2(p, n); }

static uint32_t tids_below_v(const sift_tid *t, uint32_t n, uint64_t lim)
{
	const __m256i bias = _mm256_set1_epi64x((long long)0x8000000000000000ULL);
	const __m256i vlim = _mm256_xor_si256(_mm256_set1_epi64x((long long)lim), bias);
	__m256i acc = _mm256_setzero_si256();
	uint32_t j = 0;
	for (; j + 4 <= n; j += 4) {
		__m256i v = _mm256_xor_si256(_mm256_loadu_si256((const __m256i *)(t + j)), bias);
		acc = _mm256_sub_epi64(acc, _mm256_cmpgt_epi64(vlim, v));
	}
	uint32_t c = (uint32_t)(_mm256_extract_epi64(acc, 0) + _mm256_extract_epi64(acc, 1) +
				_mm256_extract_epi64(acc, 2) + _mm256_extract_epi64(acc, 3));
	for (; j < n; j++) c += t[j] < lim;
	return c;
}

static uint32_t max_off_v(const sift_tid *t, uint32_t n)
{
	const __m256i mask = _mm256_set1_epi64x(0xffff);
	__m256i vmax = _mm256_set1_epi32(1);
	uint32_t i = 0;
	for (; i + 4 <= n; i += 4) {
		__m256i v = _mm256_and_si256(_mm256_loadu_si256((const __m256i *)(t + i)), mask);
		vmax = _mm256_max_epu32(vmax, v);
	}
	__m128i m128 = _mm_max_epu32(_mm256_castsi256_si128(vmax), _mm256_extracti128_si256(vmax, 1));
	m128 = _mm_max_epu32(m128, _mm_srli_si128(m128, 8));
	uint32_t m = (uint32_t)_mm_cvtsi128_si32(m128);
	for (; i < n; i++) {
		uint32_t o = SIFT_OFF(t[i]);
		if (o > m) m = o;
	}
	return m;
}

static void grp_scan_v(const sift_tid *t, uint32_t n, uint32_t gid, uint32_t *cnt, uint32_t *npages, uint32_t *maxoff)
{
	const __m256i vgid = _mm256_set1_epi64x((long long)gid);
	const __m256i m_off = _mm256_set1_epi64x(0xffff);
	const __m256i m_pg = _mm256_set1_epi64x(SIFT_GROUP_PAGES - 1);
	__m256i vmax = _mm256_setzero_si256();
	__m256i prev_pg = _mm256_set1_epi64x(-1);
	uint32_t j = 0, np = 0;
	for (; j + 4 <= n; j += 4) {
		__m256i v = _mm256_loadu_si256((const __m256i *)(t + j));
		__m256i g = _mm256_srli_epi64(v, 16 + SIFT_GROUP_SHIFT);
		if (_mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpeq_epi64(g, vgid))) != 0xf) break;
		vmax = _mm256_max_epu32(vmax, _mm256_and_si256(v, m_off));
		__m256i pg = _mm256_and_si256(_mm256_srli_epi64(v, 16), m_pg);
		__m256i shifted = _mm256_blend_epi32(_mm256_permute4x64_epi64(pg, 0x93),
						     _mm256_permute4x64_epi64(prev_pg, 0xff), 0x03);
		uint32_t eq = (uint32_t)_mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpeq_epi64(pg, shifted)));
		np += (uint32_t)_mm_popcnt_u32((~eq) & 0xf);
		prev_pg = pg;
	}
	__m128i m128 = _mm_max_epu32(_mm256_castsi256_si128(vmax), _mm256_extracti128_si256(vmax, 1));
	m128 = _mm_max_epu32(m128, _mm_srli_si128(m128, 8));
	uint32_t mo = (uint32_t)_mm_cvtsi128_si32(m128);
	uint32_t last = j > 0 ? (uint32_t)_mm256_extract_epi64(prev_pg, 3) : UINT32_MAX;
	for (; j < n && SIFT_GID(t[j]) == gid; j++) {
		uint32_t pg = SIFT_BLK(t[j]) & (SIFT_GROUP_PAGES - 1);
		uint32_t o = SIFT_OFF(t[j]);
		if (pg != last) np++, last = pg;
		if (o > mo) mo = o;
	}
	*cnt = j;
	*npages = np;
	*maxoff = mo;
}

static void ef_pack_v(const sift_tid *t, uint32_t cnt, uint32_t ob, uint64_t x0, uint32_t l, uint8_t *lows, uint8_t *highs)
{
	uint64_t lo_buf[SIFT_LIST_BLOCK], hi_buf[SIFT_LIST_BLOCK];
	const __m256i m_off = _mm256_set1_epi64x(0xffff);
	const __m256i one = _mm256_set1_epi64x(1);
	const __m256i vx0 = _mm256_set1_epi64x((long long)x0);
	const __m256i vmask = _mm256_set1_epi64x((long long)((1ull << l) - 1));
	const __m128i vob = _mm_cvtsi32_si128((int)ob);
	const __m128i vl = _mm_cvtsi32_si128((int)l);
	__m256i vk = _mm256_setr_epi64x(0, 1, 2, 3);
	const __m256i v4 = _mm256_set1_epi64x(4);
	uint32_t k = 0;
	for (; k + 4 <= cnt; k += 4) {
		__m256i tv = _mm256_loadu_si256((const __m256i *)(t + k));
		__m256i blk = _mm256_sll_epi64(_mm256_srli_epi64(tv, 16), vob);
		__m256i off = _mm256_sub_epi64(_mm256_and_si256(tv, m_off), one);
		__m256i v = _mm256_sub_epi64(_mm256_or_si256(blk, off), vx0);
		if (l) _mm256_storeu_si256((__m256i *)(lo_buf + k), _mm256_and_si256(v, vmask));
		_mm256_storeu_si256((__m256i *)(hi_buf + k), _mm256_add_epi64(_mm256_srl_epi64(v, vl), vk));
		vk = _mm256_add_epi64(vk, v4);
	}
	uint64_t mask = (1ull << l) - 1;
	for (; k < cnt; k++) {
		uint64_t v = ((uint64_t)SIFT_BLK(t[k]) << ob | (SIFT_OFF(t[k]) - 1)) - x0;
		lo_buf[k] = v & mask;
		hi_buf[k] = (v >> l) + k;
	}
	if (l) sift_ef_flush_lows(lo_buf, cnt, l, lows);
	for (k = 0; k < cnt; k++) {
		uint64_t h = hi_buf[k];
		highs[h >> 3] |= (uint8_t)(1u << (h & 7));
	}
}

static void om_scan_v(const uint64_t *om, uint32_t nwords, uint32_t *count, uint32_t *maxbit)
{
	uint32_t c = 0, hi = 1, k = 0;
	for (; k + 4 <= nwords; k += 4) {
		__m256i v = _mm256_loadu_si256((const __m256i *)(om + k));
		if (_mm256_testz_si256(v, v)) continue;
		for (uint32_t j = 0; j < 4; j++) {
			uint64_t w = om[k + j];
			if (!w) continue;
			uint32_t top = ((k + j) & 7u) * 64 + sift_nbits64(w);
			c += (uint32_t)_mm_popcnt_u64(w);
			if (top > hi) hi = top;
		}
	}
	for (; k < nwords; k++) {
		uint64_t w = om[k];
		if (!w) continue;
		uint32_t top = (k & 7u) * 64 + sift_nbits64(w);
		c += (uint32_t)_mm_popcnt_u64(w);
		if (top > hi) hi = top;
	}
	*count = c;
	*maxbit = hi;
}

SIFT_INLINE uint8_t hmax_u8_256(__m256i v)
{
	__m128i m = _mm_max_epu8(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
	m = _mm_max_epu8(m, _mm_srli_si128(m, 8));
	m = _mm_max_epu8(m, _mm_srli_si128(m, 4));
	m = _mm_max_epu8(m, _mm_srli_si128(m, 2));
	return (uint8_t)_mm_cvtsi128_si32(_mm_max_epu8(m, _mm_srli_si128(m, 1)));
}

SIFT_INLINE uint16_t hmin_u16_256(__m256i v)
{
	__m128i m = _mm_min_epu16(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
	m = _mm_min_epu16(m, _mm_srli_si128(m, 8));
	m = _mm_min_epu16(m, _mm_srli_si128(m, 4));
	return (uint16_t)_mm_cvtsi128_si32(_mm_min_epu16(m, _mm_srli_si128(m, 2)));
}

static void postw_stats_v(const uint8_t *bound, const uint8_t *tf, uint32_t n, uint8_t *max_bound, uint32_t *nnib, uint32_t *nesc)
{
	const __m256i v1 = _mm256_set1_epi8(1), v16 = _mm256_set1_epi8(16), zero = _mm256_setzero_si256();
	__m256i vmax = _mm256_set1_epi8((char)*max_bound);
	uint32_t nb = 0, ne = 0, i = 0;
	for (; i + 32 <= n; i += 32) {
		__m256i vt = _mm256_loadu_si256((const __m256i *)(tf + i));
		vmax = _mm256_max_epu8(vmax, _mm256_loadu_si256((const __m256i *)(bound + i)));
		nb += (uint32_t)_mm_popcnt_u32((uint32_t)~_mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_subs_epu8(vt, v1), zero)));
		ne += (uint32_t)_mm_popcnt_u32((uint32_t)~_mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_subs_epu8(vt, v16), zero)));
	}
	*max_bound = hmax_u8_256(vmax);
	*nnib += nb;
	*nesc += ne;
	if (i < n) sift_postw_stats_tail(bound + i, tf + i, n - i, max_bound, nnib, nesc);
}

static void bmw_minmax_v(const uint8_t *tf, const uint16_t *dl, uint32_t n, int dl_unknown, uint8_t *max_tf, uint16_t *min_dl)
{
	__m256i vmtf = _mm256_setzero_si256();
	uint32_t i = 0;
	for (; i + 32 <= n; i += 32)
		vmtf = _mm256_max_epu8(vmtf, _mm256_loadu_si256((const __m256i *)(tf + i)));
	uint8_t mtf = hmax_u8_256(vmtf);
	for (; i < n; i++) if (tf[i] > mtf) mtf = tf[i];
	*max_tf = mtf;
	if (dl_unknown) { *min_dl = 0; return; }
	__m256i vmdl = _mm256_set1_epi16((short)UINT16_MAX);
	for (i = 0; i + 16 <= n; i += 16)
		vmdl = _mm256_min_epu16(vmdl, _mm256_loadu_si256((const __m256i *)(dl + i)));
	uint16_t mdl = hmin_u16_256(vmdl);
	for (; i < n; i++) if (dl[i] < mdl) mdl = dl[i];
	*min_dl = mdl;
}

const sift_kernels sift_kern_avx2 = { popcount_avx2_dispatch, and2_avx2, or2_avx2, andnot_avx2, and_count_avx2,
				      count_mask_avx2, tids_avx2, ranks_avx2, vop_avx2, ef_rank_avx2,
				      tids_below_v, max_off_v, grp_scan_v, ef_pack_v, om_scan_v,
				      postw_stats_v, bmw_minmax_v };

SIFT_VEC_POP
#else
#include "bm25/bitmap/kern.h"
const sift_kernels sift_kern_avx2 = { 0 };
#endif
