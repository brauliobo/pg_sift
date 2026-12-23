/*
 * AVX-512 (F/BW/VL/VBMI2/VPOPCNTDQ) kernels.  Narrow groups (equal w of
 * 1/2/4/8 bytes) are processed 64/32/16/8 pages per instruction: the packed
 * offset bitmaps are expanded into page lanes with VPEXPAND using the page
 * bitmap as mask, combined, and compacted back with VPCOMPRESS.  Register
 * forms plus masked loads/stores are used (memory-form expand/compress are
 * microcoded on Zen 4).
 */
#if defined(__x86_64__)
#include "core/host.h"
#define SIFT_VEC_AVX512
#include "core/simd_isa.h"
SIFT_VEC_PUSH

#define KFN(x) x##_avx512
#include "bm25/bitmap/kern.h"

#define BZ(n) _bzhi_u64(~0ull, (uint32_t)(n))

SIFT_INLINE __m512i ldb(const uint8_t *p, uint32_t n) { return p ? _mm512_maskz_loadu_epi8(BZ(n), p) : _mm512_setzero_si512(); }

SIFT_INLINE int and_wide_avx512(uint8_t *d, const uint8_t *a, const uint8_t *b, uint32_t w)
{
	__mmask8 k = (__mmask8)BZ(w / 8);
	__m512i x = _mm512_and_si512(_mm512_maskz_loadu_epi64(k, a), _mm512_maskz_loadu_epi64(k, b));
	_mm512_mask_storeu_epi64(d, k, x);
	return _mm512_test_epi64_mask(x, x) != 0;
}

SIFT_INLINE void or_wide_avx512(uint8_t *d, const uint8_t *a, uint32_t wa, const uint8_t *b, uint32_t wb, uint32_t w)
{
	_mm512_mask_storeu_epi8(d, BZ(w), _mm512_or_si512(ldb(a, wa), ldb(b, wb)));
}

SIFT_INLINE int andnot_wide_avx512(uint8_t *d, const uint8_t *a, const uint8_t *b, uint32_t wb, uint32_t w)
{
	__m512i x = _mm512_andnot_si512(ldb(b, wb), ldb(a, w));
	_mm512_mask_storeu_epi8(d, BZ(w), x);
	return _mm512_test_epi64_mask(x, x) != 0;
}

SIFT_INLINE uint64_t cnt_wide_avx512(const uint8_t *a, const uint8_t *b, uint32_t w)
{
	uint64_t c = 0;
	for (uint32_t q = 0; q < w; q += 8) c += (uint64_t)_mm_popcnt_u64(sift_ld8(a + q) & sift_ld8(b + q));
	return c;
}

#define SIFT_KERN_CUSTOM_ENCODE
#define SIFT_KERN_CUSTOM_OM_SCAN
#define SIFT_KERN_TMPL
#include "bm25/bitmap/kern.h"

static uint64_t popcount_v(const uint8_t *p, size_t n)
{
	__m512i acc = _mm512_setzero_si512();
	size_t i = 0;
	for (; i + 64 <= n; i += 64) acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(_mm512_loadu_si512(p + i)));
	if (i < n) acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(_mm512_maskz_loadu_epi8(BZ(n - i), p + i)));
	return sift_hsum_u64x8(acc);
}

/* L: lane bits = 8 * w, MT: mask type, CH = 512 / L pages per vector */
#define EXPAND(L, MT, P, M) _mm512_maskz_expand_epi##L((MT)(M), _mm512_maskz_loadu_epi##L((MT)BZ(_mm_popcnt_u64(M)), P))
#define STORE(L, MT, D, KEEP, V) _mm512_mask_storeu_epi##L(D, (MT)BZ(_mm_popcnt_u64(KEEP)), _mm512_maskz_compress_epi##L((MT)(KEEP), V))

#define NARROW_KERNELS(L, MT, CH)                                                                                 \
	static void and2_e##L(const sift_grp *a, const sift_grp *b, const uint64_t *m, sift_grp *o, uint8_t *buf)     \
	{                                                                                                         \
		uint64_t pages[4] = { 0 };                                                                        \
		const uint8_t *pa = a->off, *pb = b->off;                                                         \
		uint8_t *d = buf;                                                                                 \
		for (int j = 0; j < 4; j++)                                                                       \
			for (int h = 0; h < 64; h += CH) {                                                        \
				MT ma = (MT)(a->pages[j] >> h), mb = (MT)(b->pages[j] >> h);                      \
				MT mm = (MT)(ma & mb & (m ? (MT)(m[j] >> h) : (MT)~(MT)0));                       \
				if (mm) {                                                                         \
					__m512i v = _mm512_and_si512(EXPAND(L, MT, pa, ma), EXPAND(L, MT, pb, mb)); \
					MT keep = _mm512_mask_test_epi##L##_mask(mm, v, v);                       \
					STORE(L, MT, d, keep, v);                                                 \
					d += _mm_popcnt_u64(keep) * (L / 8);                                      \
					pages[j] |= (uint64_t)keep << h;                                          \
				}                                                                                 \
				pa += _mm_popcnt_u64(ma) * (L / 8), pb += _mm_popcnt_u64(mb) * (L / 8);           \
			}                                                                                         \
		sift_grp_set(o, a->gid, L / 8, pages, buf);                                                       \
	}                                                                                                         \
	static void or2_e##L(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf)                     \
	{                                                                                                         \
		uint64_t pages[4];                                                                                \
		const uint8_t *pa = a->off, *pb = b->off;                                                         \
		uint8_t *d = buf;                                                                                 \
		for (int j = 0; j < 4; j++) {                                                                     \
			pages[j] = a->pages[j] | b->pages[j];                                                     \
			for (int h = 0; h < 64; h += CH) {                                                        \
				MT ma = (MT)(a->pages[j] >> h), mb = (MT)(b->pages[j] >> h), mu = (MT)(ma | mb);  \
				if (mu) {                                                                         \
					__m512i v = _mm512_or_si512(EXPAND(L, MT, pa, ma), EXPAND(L, MT, pb, mb)); \
					STORE(L, MT, d, mu, v);                                                   \
					d += _mm_popcnt_u64(mu) * (L / 8);                                        \
				}                                                                                 \
				pa += _mm_popcnt_u64(ma) * (L / 8), pb += _mm_popcnt_u64(mb) * (L / 8);           \
			}                                                                                         \
		}                                                                                                 \
		sift_grp_set(o, a->gid, L / 8, pages, buf);                                                       \
	}                                                                                                         \
	static void andnot_e##L(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf)                  \
	{                                                                                                         \
		uint64_t pages[4] = { 0 };                                                                        \
		const uint8_t *pa = a->off, *pb = b->off;                                                         \
		uint8_t *d = buf;                                                                                 \
		for (int j = 0; j < 4; j++)                                                                       \
			for (int h = 0; h < 64; h += CH) {                                                        \
				MT ma = (MT)(a->pages[j] >> h), mb = (MT)(b->pages[j] >> h);                      \
				if (ma) {                                                                         \
					__m512i va = EXPAND(L, MT, pa, ma);                                       \
					__m512i v = mb & ma ? _mm512_andnot_si512(EXPAND(L, MT, pb, mb), va) : va; \
					MT keep = _mm512_mask_test_epi##L##_mask(ma, v, v);                       \
					STORE(L, MT, d, keep, v);                                                 \
					d += _mm_popcnt_u64(keep) * (L / 8);                                      \
					pages[j] |= (uint64_t)keep << h;                                          \
				}                                                                                 \
				pa += _mm_popcnt_u64(ma) * (L / 8), pb += _mm_popcnt_u64(mb) * (L / 8);           \
			}                                                                                         \
		sift_grp_set(o, a->gid, L / 8, pages, buf);                                                       \
	}                                                                                                         \
	static uint64_t and_count_e##L(const sift_grp *a, const sift_grp *b)                                      \
	{                                                                                                         \
		__m512i acc = _mm512_setzero_si512();                                                             \
		const uint8_t *pa = a->off, *pb = b->off;                                                         \
		for (int j = 0; j < 4; j++)                                                                       \
			for (int h = 0; h < 64; h += CH) {                                                        \
				MT ma = (MT)(a->pages[j] >> h), mb = (MT)(b->pages[j] >> h);                      \
				if (ma & mb)                                                                      \
					acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(_mm512_and_si512(          \
						EXPAND(L, MT, pa, ma), EXPAND(L, MT, pb, mb))));                  \
				pa += _mm_popcnt_u64(ma) * (L / 8), pb += _mm_popcnt_u64(mb) * (L / 8);           \
			}                                                                                         \
		return sift_hsum_u64x8(acc);                                                    \
	}                                                                                                         \
	static uint64_t count_mask_e##L(const sift_grp *g, const uint64_t *m)                                     \
	{                                                                                                         \
		__m512i acc = _mm512_setzero_si512();                                                             \
		const uint8_t *p = g->off;                                                                        \
		for (int j = 0; j < 4; j++)                                                                       \
			for (int h = 0; h < 64; h += CH) {                                                        \
				MT mg = (MT)(g->pages[j] >> h), mk = (MT)(mg & (MT)(m[j] >> h));                  \
				if (mk)                                                                           \
					acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(                          \
						_mm512_maskz_mov_epi##L(mk, EXPAND(L, MT, p, mg))));              \
				p += _mm_popcnt_u64(mg) * (L / 8);                                                \
			}                                                                                         \
		return sift_hsum_u64x8(acc);                                                    \
	}

NARROW_KERNELS(8, __mmask64, 64)
NARROW_KERNELS(16, __mmask32, 32)
NARROW_KERNELS(32, __mmask16, 16)
NARROW_KERNELS(64, __mmask8, 8)

/*
 * Wide groups (w = 16..64 bytes, K = w / 8 qword lanes per page): the same
 * expand/compress scheme with each page bit replicated over its K lanes
 * (pdep), 8 / K pages per vector.
 */
SIFT_INLINE uint32_t lane_base(uint32_t k) { return k == 2 ? 0x55 : k <= 4 ? 1u | 1u << k : 1; }
SIFT_INLINE uint32_t lane_spread(uint32_t pm, uint32_t k) { return (uint32_t)_pdep_u32(pm, lane_base(k)) * ((1u << k) - 1); }
SIFT_INLINE uint32_t lane_pages(uint32_t lm, uint32_t k)
{
	uint32_t t = 0;
	for (uint32_t i = 0; i < k; i++) t |= lm >> i;
	return (uint32_t)_pext_u32(t, lane_base(k));
}

#define WIDE_KERNELS(K)                                                                                           \
	static void and2_w##K(const sift_grp *a, const sift_grp *b, const uint64_t *m, sift_grp *o, uint8_t *buf)     \
	{                                                                                                         \
		uint64_t pages[4] = { 0 };                                                                        \
		const uint8_t *pa = a->off, *pb = b->off;                                                         \
		uint8_t *d = buf;                                                                                 \
		for (int j = 0; j < 4; j++)                                                                       \
			for (int h = 0; h < 64; h += 8 / K) {                                                     \
				uint32_t ma = (uint32_t)(a->pages[j] >> h) & ((1u << (8 / K)) - 1);               \
				uint32_t mb = (uint32_t)(b->pages[j] >> h) & ((1u << (8 / K)) - 1);               \
				uint32_t mm = ma & mb & (m ? (uint32_t)(m[j] >> h) : ~0u);                        \
				if (mm) {                                                                         \
					uint32_t la = lane_spread(ma, K), lb = lane_spread(mb, K);                \
					__m512i v = _mm512_and_si512(EXPAND(64, __mmask8, pa, la), EXPAND(64, __mmask8, pb, lb)); \
					uint32_t keep = lane_pages(_mm512_mask_test_epi64_mask((__mmask8)lane_spread(mm, K), v, v), K); \
					STORE(64, __mmask8, d, lane_spread(keep, K), v);                          \
					d += _mm_popcnt_u32(keep) * K * 8;                                        \
					pages[j] |= (uint64_t)keep << h;                                          \
				}                                                                                 \
				pa += _mm_popcnt_u32(ma) * K * 8, pb += _mm_popcnt_u32(mb) * K * 8;               \
			}                                                                                         \
		sift_grp_set(o, a->gid, K * 8, pages, buf);                                                       \
	}                                                                                                         \
	static uint64_t and_count_w##K(const sift_grp *a, const sift_grp *b)                                      \
	{                                                                                                         \
		__m512i acc = _mm512_setzero_si512();                                                             \
		const uint8_t *pa = a->off, *pb = b->off;                                                         \
		for (int j = 0; j < 4; j++)                                                                       \
			for (int h = 0; h < 64; h += 8 / K) {                                                     \
				uint32_t ma = (uint32_t)(a->pages[j] >> h) & ((1u << (8 / K)) - 1);               \
				uint32_t mb = (uint32_t)(b->pages[j] >> h) & ((1u << (8 / K)) - 1);               \
				if (ma & mb)                                                                      \
					acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(_mm512_and_si512(          \
						EXPAND(64, __mmask8, pa, lane_spread(ma, K)), EXPAND(64, __mmask8, pb, lane_spread(mb, K))))); \
				pa += _mm_popcnt_u32(ma) * K * 8, pb += _mm_popcnt_u32(mb) * K * 8;               \
			}                                                                                         \
		return sift_hsum_u64x8(acc);                                                    \
	}

WIDE_KERNELS(2)
WIDE_KERNELS(3)
WIDE_KERNELS(4)
WIDE_KERNELS(5)
WIDE_KERNELS(6)
WIDE_KERNELS(7)
WIDE_KERNELS(8)

#define WIDE_SWITCH(W, CALL)                                                                                    \
	switch (W) {                                                                                            \
	case 16: CALL(2); case 24: CALL(3); case 32: CALL(4); case 40: CALL(5);                                 \
	case 48: CALL(6); case 56: CALL(7); case 64: CALL(8);                                                   \
	}

#define NARROW_SWITCH(W, CALL)                                                                                  \
	switch (W) {                                                                                            \
	case 1: CALL(8); case 2: CALL(16); case 4: CALL(32); case 8: CALL(64);                                  \
	}

static void and2_v(const sift_grp *a, const sift_grp *b, const uint64_t *m, sift_grp *o, uint8_t *buf)
{
#define C(L) return and2_e##L(a, b, m, o, buf)
	if (a->w == b->w) NARROW_SWITCH(a->w, C)
#undef C
#define C(K) return and2_w##K(a, b, m, o, buf)
	if (a->w == b->w) WIDE_SWITCH(a->w, C)
#undef C
	and2_avx512(a, b, m, o, buf);
}

static void or2_v(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf)
{
#define C(L) return or2_e##L(a, b, o, buf)
	if (a->w == b->w) NARROW_SWITCH(a->w, C)
#undef C
	or2_avx512(a, b, o, buf);
}

static void andnot_v(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf)
{
#define C(L) return andnot_e##L(a, b, o, buf)
	if (a->w == b->w) NARROW_SWITCH(a->w, C)
#undef C
	andnot_avx512(a, b, o, buf);
}

static uint64_t and_count_v(const sift_grp *a, const sift_grp *b)
{
#define C(L) return and_count_e##L(a, b)
	if (a->w == b->w) NARROW_SWITCH(a->w, C)
#undef C
#define C(K) return and_count_w##K(a, b)
	if (a->w == b->w) WIDE_SWITCH(a->w, C)
#undef C
	return and_count_avx512(a, b);
}

static uint64_t count_mask_v(const sift_grp *g, const uint64_t *m)
{
	if (!m) return popcount_v(g->off, (size_t)(_mm_popcnt_u64(g->pages[0]) + _mm_popcnt_u64(g->pages[1]) + _mm_popcnt_u64(g->pages[2]) + _mm_popcnt_u64(g->pages[3])) * g->w);
#define C(L) return count_mask_e##L(g, m)
	NARROW_SWITCH(g->w, C)
#undef C
	return count_mask_avx512(g, m);
}

static uint32_t tids_below_v(const sift_tid *t, uint32_t n, uint64_t lim)
{
	const __m512i vlim = _mm512_set1_epi64((long long)lim);
	uint32_t c = 0, j = 0;
	for (; j + 8 <= n; j += 8)
		c += (uint32_t)_mm_popcnt_u32((uint32_t)_mm512_cmplt_epu64_mask(_mm512_loadu_si512(t + j), vlim));
	for (; j < n; j++) c += t[j] < lim;
	return c;
}

static uint32_t max_off_v(const sift_tid *t, uint32_t n)
{
	const __m512i mask = _mm512_set1_epi64(0xffff);
	__m512i vmax = _mm512_set1_epi32(1);
	uint32_t i = 0;
	for (; i + 8 <= n; i += 8)
		vmax = _mm512_max_epu32(vmax, _mm512_and_si512(_mm512_loadu_si512(t + i), mask));
	uint32_t m = _mm512_reduce_max_epu32(vmax);
	for (; i < n; i++) {
		uint32_t o = SIFT_OFF(t[i]);
		if (o > m) m = o;
	}
	return m;
}

static void grp_scan_v(const sift_tid *t, uint32_t n, uint32_t gid, uint32_t *cnt, uint32_t *npages, uint32_t *maxoff)
{
	const __m512i vgid = _mm512_set1_epi64((long long)gid);
	const __m512i m_off = _mm512_set1_epi64(0xffff);
	const __m512i m_pg = _mm512_set1_epi64(SIFT_GROUP_PAGES - 1);
	__m512i vmax = _mm512_setzero_si512();
	__m512i prev_pg = _mm512_set1_epi64(-1);
	uint32_t j = 0, np = 0;
	for (; j + 8 <= n; j += 8) {
		__m512i v = _mm512_loadu_si512(t + j);
		if (_mm512_cmpeq_epu64_mask(_mm512_srli_epi64(v, 16 + SIFT_GROUP_SHIFT), vgid) != 0xff) break;
		vmax = _mm512_max_epu32(vmax, _mm512_and_si512(v, m_off));
		__m512i pg = _mm512_and_si512(_mm512_srli_epi64(v, 16), m_pg);
		__m512i shifted = _mm512_alignr_epi64(pg, prev_pg, 7);
		np += (uint32_t)_mm_popcnt_u32((uint32_t)_mm512_cmpneq_epu64_mask(pg, shifted));
		prev_pg = pg;
	}
	uint32_t mo = _mm512_reduce_max_epu32(vmax);
	uint32_t last = j > 0 ? (SIFT_BLK(t[j - 1]) & (SIFT_GROUP_PAGES - 1)) : UINT32_MAX;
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
	const __m512i m_off = _mm512_set1_epi64(0xffff);
	const __m512i one = _mm512_set1_epi64(1);
	const __m512i vx0 = _mm512_set1_epi64((long long)x0);
	const __m512i vmask = _mm512_set1_epi64((long long)((1ull << l) - 1));
	const __m128i vob = _mm_cvtsi32_si128((int)ob);
	const __m128i vl = _mm_cvtsi32_si128((int)l);
	__m512i vk = _mm512_setr_epi64(0, 1, 2, 3, 4, 5, 6, 7);
	const __m512i v8 = _mm512_set1_epi64(8);
	uint32_t k = 0;
	for (; k + 8 <= cnt; k += 8) {
		__m512i tv = _mm512_loadu_si512(t + k);
		__m512i blk = _mm512_sll_epi64(_mm512_srli_epi64(tv, 16), vob);
		__m512i off = _mm512_sub_epi64(_mm512_and_si512(tv, m_off), one);
		__m512i v = _mm512_sub_epi64(_mm512_or_si512(blk, off), vx0);
		if (l) _mm512_storeu_si512(lo_buf + k, _mm512_and_si512(v, vmask));
		_mm512_storeu_si512(hi_buf + k, _mm512_add_epi64(_mm512_srl_epi64(v, vl), vk));
		vk = _mm512_add_epi64(vk, v8);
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
	__m512i acc = _mm512_setzero_si512();
	uint32_t hi = 1, k = 0;
	for (; k + 8 <= nwords; k += 8) {
		__m512i v = _mm512_loadu_si512(om + k);
		__mmask8 nz = _mm512_test_epi64_mask(v, v);
		if (!nz) continue;
		acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(v));
		uint32_t top_w = 31u - (uint32_t)__builtin_clz((uint32_t)nz);
		uint32_t top = top_w * 64 + sift_nbits64(om[k + top_w]);
		if (top > hi) hi = top;
	}
	uint32_t c = (uint32_t)sift_hsum_u64x8(acc);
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

SIFT_INLINE uint8_t hmax_u8_512(__m512i v)
{
	__m256i m2 = _mm256_max_epu8(_mm512_castsi512_si256(v), _mm512_extracti64x4_epi64(v, 1));
	__m128i m = _mm_max_epu8(_mm256_castsi256_si128(m2), _mm256_extracti128_si256(m2, 1));
	m = _mm_max_epu8(m, _mm_srli_si128(m, 8));
	m = _mm_max_epu8(m, _mm_srli_si128(m, 4));
	m = _mm_max_epu8(m, _mm_srli_si128(m, 2));
	return (uint8_t)_mm_cvtsi128_si32(_mm_max_epu8(m, _mm_srli_si128(m, 1)));
}

SIFT_INLINE uint16_t hmin_u16_512(__m512i v)
{
	__m256i m2 = _mm256_min_epu16(_mm512_castsi512_si256(v), _mm512_extracti64x4_epi64(v, 1));
	__m128i m = _mm_min_epu16(_mm256_castsi256_si128(m2), _mm256_extracti128_si256(m2, 1));
	m = _mm_min_epu16(m, _mm_srli_si128(m, 8));
	m = _mm_min_epu16(m, _mm_srli_si128(m, 4));
	return (uint16_t)_mm_cvtsi128_si32(_mm_min_epu16(m, _mm_srli_si128(m, 2)));
}

static void postw_stats_v(const uint8_t *bound, const uint8_t *tf, uint32_t n, uint8_t *max_bound, uint32_t *nnib, uint32_t *nesc)
{
	const __m512i v1 = _mm512_set1_epi8(1), v17 = _mm512_set1_epi8(17);
	__m512i vmax = _mm512_set1_epi8((char)*max_bound);
	uint32_t nb = 0, ne = 0, i = 0;
	for (; i + 64 <= n; i += 64) {
		__m512i vt = _mm512_loadu_si512(tf + i);
		vmax = _mm512_max_epu8(vmax, _mm512_loadu_si512(bound + i));
		nb += (uint32_t)_mm_popcnt_u64((uint64_t)_mm512_cmpgt_epu8_mask(vt, v1));
		ne += (uint32_t)_mm_popcnt_u64((uint64_t)_mm512_cmpge_epu8_mask(vt, v17));
	}
	*max_bound = hmax_u8_512(vmax);
	*nnib += nb;
	*nesc += ne;
	if (i < n) sift_postw_stats_tail(bound + i, tf + i, n - i, max_bound, nnib, nesc);
}

static void bmw_minmax_v(const uint8_t *tf, const uint16_t *dl, uint32_t n, int dl_unknown, uint8_t *max_tf, uint16_t *min_dl)
{
	__m512i vmtf = _mm512_setzero_si512();
	uint32_t i = 0;
	for (; i + 64 <= n; i += 64)
		vmtf = _mm512_max_epu8(vmtf, _mm512_loadu_si512(tf + i));
	uint8_t mtf = hmax_u8_512(vmtf);
	for (; i < n; i++) if (tf[i] > mtf) mtf = tf[i];
	*max_tf = mtf;
	if (dl_unknown) { *min_dl = 0; return; }
	__m512i vmdl = _mm512_set1_epi16((short)UINT16_MAX);
	for (i = 0; i + 32 <= n; i += 32)
		vmdl = _mm512_min_epu16(vmdl, _mm512_loadu_si512(dl + i));
	uint16_t mdl = hmin_u16_512(vmdl);
	for (; i < n; i++) if (dl[i] < mdl) mdl = dl[i];
	*min_dl = mdl;
}

const sift_kernels sift_kern_avx512 = { popcount_v, and2_v, or2_v, andnot_v, and_count_v, count_mask_v, tids_avx512, ranks_avx512,
					vop_avx512, ef_rank_avx512, tids_below_v, max_off_v, grp_scan_v, ef_pack_v, om_scan_v,
					postw_stats_v, bmw_minmax_v };

SIFT_VEC_POP
#else
#include "bm25/bitmap/kern.h"
const sift_kernels sift_kern_avx512 = { 0 };
#endif
