/*
 * Internal kernel table and the generic group kernels.  Each ISA file sets a
 * target pragma, defines KFN(name) plus the wide-bitmap primitives
 * (w >= 16, multiple of 8 bytes) and includes this file with SIFT_KERN_TMPL
 * defined; it may then override table entries with hand-written kernels.
 */
#ifndef SIFT_BITMAP_KERN_H
#define SIFT_BITMAP_KERN_H

#include <string.h>
#include "bm25/bitmap/bitmap.h"

typedef struct {
	uint64_t (*popcount)(const uint8_t *p, size_t n);
	void (*and2)(const sift_grp *a, const sift_grp *b, const uint64_t *mask, sift_grp *o, uint8_t *buf);
	void (*or2)(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf);
	void (*andnot)(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf);
	uint64_t (*and_count)(const sift_grp *a, const sift_grp *b);
	uint64_t (*count_mask)(const sift_grp *g, const uint64_t *mask);
	uint32_t (*tids)(const sift_grp *g, const uint64_t *mask, sift_tid *out);
	uint32_t (*ranks)(const sift_grp *src, const sift_grp *sub, uint32_t *rank);
	void (*vop)(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t nwords, int op);
	/* the bit of the high bits (the bytes up to end) where the h-th zero is, and the ones before it (h >= 1; no h-th zero: the bit after the last byte and all the ones) */
	uint64_t (*ef_rank)(const uint8_t *highs, const uint8_t *end, uint64_t h, uint64_t *pos);
	uint32_t (*tids_below)(const sift_tid *t, uint32_t n, uint64_t lim);
	uint32_t (*max_off)(const sift_tid *t, uint32_t n);
	void (*grp_scan)(const sift_tid *t, uint32_t n, uint32_t gid, uint32_t *cnt, uint32_t *npages, uint32_t *maxoff);
	void (*ef_pack)(const sift_tid *t, uint32_t cnt, uint32_t ob, uint64_t x0, uint32_t l, uint8_t *lows, uint8_t *highs);
	void (*om_scan)(const uint64_t *om, uint32_t nwords, uint32_t *count, uint32_t *maxbit);
	void (*postw_stats)(const uint8_t *bound, const uint8_t *tf, uint32_t n, uint8_t *max_bound, uint32_t *nnib, uint32_t *nesc);
	void (*bmw_minmax)(const uint8_t *tf, const uint16_t *dl, uint32_t n, int dl_unknown, uint8_t *max_tf, uint16_t *min_dl);
} sift_kernels;

enum { SIFT_VOP_AND, SIFT_VOP_OR, SIFT_VOP_ANDNOT };

extern const sift_kernels sift_kern_scalar, sift_kern_avx2, sift_kern_avx512, sift_kern_neon;
extern const sift_kernels *sift_k;

#define SIFT_INLINE static inline __attribute__((always_inline))

/* an ISA file without the popcnt target defines SIFT_PC64 as sift_pc64 before including this */
#ifndef SIFT_PC64
#define SIFT_PC64 __builtin_popcountll
#endif

SIFT_INLINE uint64_t sift_ld8(const uint8_t *p) { uint64_t x; memcpy(&x, p, 8); return x; }
/* up to 8 bytes below end, the rest zero */
SIFT_INLINE uint64_t ld_upto8(const uint8_t *p, const uint8_t *end)
{
	uint64_t x = 0;
	if (end - p >= 8) return sift_ld8(p);
	memcpy(&x, p, (size_t)(end - p));
	return x;
}
SIFT_INLINE void sift_st8(uint8_t *p, uint64_t x) { memcpy(p, &x, 8); }

/* load/store a narrow (1, 2, 4, 8 byte) offset bitmap */
SIFT_INLINE uint64_t sift_ldn(const uint8_t *p, uint32_t w)
{
	uint16_t h;
	uint32_t s;
	switch (w) {
	case 1: return *p;
	case 2: memcpy(&h, p, 2); return h;
	case 4: memcpy(&s, p, 4); return s;
	default: return sift_ld8(p);
	}
}

SIFT_INLINE void sift_stn(uint8_t *p, uint32_t w, uint64_t x)
{
	uint16_t h = (uint16_t)x;
	uint32_t s = (uint32_t)x;
	switch (w) {
	case 1: *p = (uint8_t)x; break;
	case 2: memcpy(p, &h, 2); break;
	case 4: memcpy(p, &s, 4); break;
	default: sift_st8(p, x);
	}
}

/* 64-bit word q of a bitmap of w bytes, zero past its end or when p is NULL */
SIFT_INLINE uint64_t sift_ldq(const uint8_t *p, uint32_t w, uint32_t q)
{
	return !p || q >= w ? 0 : w < 8 ? sift_ldn(p, w) : sift_ld8(p + q);
}

/* portable wide-bitmap primitives (w >= 16, multiple of 8) */
SIFT_INLINE int sift_and_wide_gen(uint8_t *d, const uint8_t *a, const uint8_t *b, uint32_t w)
{
	uint64_t acc = 0;
	for (uint32_t q = 0; q < w; q += 8) {
		uint64_t x = sift_ld8(a + q) & sift_ld8(b + q);
		sift_st8(d + q, x);
		acc |= x;
	}
	return acc != 0;
}

SIFT_INLINE void sift_or_wide_gen(uint8_t *d, const uint8_t *a, uint32_t wa, const uint8_t *b, uint32_t wb, uint32_t w)
{
	for (uint32_t q = 0; q < w; q += 8) sift_st8(d + q, sift_ldq(a, wa, q) | sift_ldq(b, wb, q));
}

SIFT_INLINE int sift_andnot_wide_gen(uint8_t *d, const uint8_t *a, const uint8_t *b, uint32_t wb, uint32_t w)
{
	uint64_t acc = 0;
	for (uint32_t q = 0; q < w; q += 8) {
		uint64_t x = sift_ld8(a + q) & ~sift_ldq(b, wb, q);
		sift_st8(d + q, x);
		acc |= x;
	}
	return acc != 0;
}

SIFT_INLINE uint64_t sift_cnt_wide_gen(const uint8_t *a, const uint8_t *b, uint32_t w)
{
	uint64_t c = 0;
	for (uint32_t q = 0; q < w; q += 8) c += (uint64_t)SIFT_PC64(sift_ld8(a + q) & sift_ld8(b + q));
	return c;
}

SIFT_INLINE void sift_grp_set(sift_grp *o, uint32_t gid, uint32_t w, const uint64_t *pages, const uint8_t *off)
{
	o->gid = gid, o->w = w, o->base = 0, o->n = 0, o->off = off;
	memcpy(o->pages, pages, 32);
}

SIFT_INLINE uint32_t sift_nbits64(uint64_t x) { return x ? 64 - (uint32_t)__builtin_clzll(x) : 0; }

/* pack cnt low bits (each l bits, l <= 40) from lo_buf into lows using a 64-bit accumulator */
SIFT_INLINE void sift_ef_flush_lows(const uint64_t *lo_buf, uint32_t cnt, uint32_t l, uint8_t *lows)
{
	uint64_t acc = 0;
	uint32_t nb = 0;
	uint8_t *p = lows;
	for (uint32_t k = 0; k < cnt; k++) {
		uint64_t v = lo_buf[k];
		if (nb + l >= 64) {
			acc |= v << nb;
			sift_st8(p, acc);
			p += 8;
			acc = v >> (64 - nb);
			nb = nb + l - 64;
		} else {
			acc |= v << nb;
			nb += l;
		}
	}
	while (nb >= 8) {
		*p++ = (uint8_t)acc;
		acc >>= 8;
		nb -= 8;
	}
	if (nb) *p = (uint8_t)acc;
}

SIFT_INLINE void sift_grp_scan_tail(const sift_tid *t, uint32_t j, uint32_t n, uint32_t gid,
				    uint32_t np, uint32_t mo, uint32_t last,
				    uint32_t *cnt, uint32_t *npages, uint32_t *maxoff)
{
	for (; j < n && SIFT_GID(t[j]) == gid; j++) {
		uint32_t pg = SIFT_BLK(t[j]) & (SIFT_GROUP_PAGES - 1);
		uint32_t o = SIFT_OFF(t[j]);
		if (pg != last) {
			np++;
			last = pg;
		}
		if (o > mo)
			mo = o;
	}
	*cnt = j;
	*npages = np;
	*maxoff = mo;
}

SIFT_INLINE void sift_ef_pack_tail(const sift_tid *t, uint32_t k, uint32_t cnt, uint32_t ob, uint64_t x0,
				   uint32_t l, uint64_t *lo_buf, uint64_t *hi_buf, uint8_t *lows, uint8_t *highs)
{
	uint64_t mask = (1ull << l) - 1;
	for (; k < cnt; k++) {
		uint64_t v = ((uint64_t)SIFT_BLK(t[k]) << ob | (SIFT_OFF(t[k]) - 1)) - x0;
		lo_buf[k] = v & mask;
		hi_buf[k] = (v >> l) + k;
	}
	if (l)
		sift_ef_flush_lows(lo_buf, cnt, l, lows);
	for (k = 0; k < cnt; k++) {
		uint64_t h = hi_buf[k];
		highs[h >> 3] |= (uint8_t)(1u << (h & 7));
	}
}

#define SIFT_EF_PACK_BODY(VTYPE, STEP, LOAD, STORE, SET1, INIT_VK, SHL, SHR, SR16, AND, OR, SUB, ADD, VOB, VL) \
	do { \
		uint64_t lo_buf[SIFT_LIST_BLOCK], hi_buf[SIFT_LIST_BLOCK]; \
		const VTYPE m_off = SET1(0xffff), one = SET1(1), vx0 = SET1(x0), vmask = SET1((1ull << l) - 1); \
		const VTYPE vstep = SET1(STEP); \
		VTYPE vk = INIT_VK; \
		uint32_t k = 0; \
		for (; k + (STEP) <= cnt; k += (STEP)) { \
			VTYPE tv = LOAD(t + k); \
			VTYPE v = SUB(OR(SHL(SR16(tv), VOB), SUB(AND(tv, m_off), one)), vx0); \
			if (l) STORE(lo_buf + k, AND(v, vmask)); \
			STORE(hi_buf + k, ADD(SHR(v, VL), vk)); \
			vk = ADD(vk, vstep); \
		} \
		sift_ef_pack_tail(t, k, cnt, ob, x0, l, lo_buf, hi_buf, lows, highs); \
	} while (0)

SIFT_INLINE void sift_om_scan_tail(const uint64_t *om, uint32_t k, uint32_t nwords, uint32_t c, uint32_t hi,
				   uint32_t *count, uint32_t *maxbit)
{
	for (; k < nwords; k++) {
		uint64_t w = om[k];
		if (!w)
			continue;
		uint32_t top = (k & 7u) * 64 + sift_nbits64(w);
		c += sift_pc64(w);
		if (top > hi)
			hi = top;
	}
	*count = c;
	*maxbit = hi;
}

SIFT_INLINE void sift_bmw_minmax_tail(const uint8_t *tf, const uint16_t *dl, uint32_t i_tf, uint32_t i_dl,
				      uint32_t n, int dl_unknown, uint8_t mtf, uint16_t mdl,
				      uint8_t *max_tf, uint16_t *min_dl)
{
	for (uint32_t i = i_tf; i < n; i++)
		if (tf[i] > mtf)
			mtf = tf[i];
	*max_tf = mtf;
	if (dl_unknown) {
		*min_dl = 0;
		return;
	}
	for (uint32_t i = i_dl; i < n; i++)
		if (dl[i] < mdl)
			mdl = dl[i];
	*min_dl = mdl;
}

SIFT_INLINE void sift_postw_stats_tail(const uint8_t *bound, const uint8_t *tf, uint32_t n, uint8_t *max_bound, uint32_t *nnib, uint32_t *nesc)
{
	uint8_t mb = *max_bound;
	uint32_t nb = 0, ne = 0;
	for (uint32_t i = 0; i < n; i++) {
		if (bound[i] > mb) mb = bound[i];
		nb += tf[i] > 1;
		ne += tf[i] >= 17;
	}
	*max_bound = mb;
	*nnib += nb;
	*nesc += ne;
}

#endif

#ifdef SIFT_KERN_TMPL

SIFT_INLINE uint32_t KFN(pc)(uint64_t x) { return (uint32_t)SIFT_PC64(x); }

static uint64_t KFN(popcount)(const uint8_t *p, size_t n)
{
	uint64_t c = 0;
	size_t i = 0;
	for (; i + 8 <= n; i += 8) c += KFN(pc)(sift_ld8(p + i));
	for (; i < n; i++) c += KFN(pc)(p[i]);
	return c;
}

static uint64_t KFN(ef_rank)(const uint8_t *highs, const uint8_t *end, uint64_t h, uint64_t *pos)
{
	size_t nw = (size_t)(end - highs + 7) / 8;
	uint64_t zeros = 0, ones = 0;
	for (size_t wi = 0; wi < nw; wi++) {
		uint64_t w = ld_upto8(highs + 8 * wi, end), z = ~w;
		uint32_t nz = KFN(pc)(z);
		if (zeros + nz >= h) {
			for (uint64_t r = h - zeros; r > 1; r--) z &= z - 1;
			uint32_t bit = (uint32_t)__builtin_ctzll(z);
			*pos = 64 * wi + bit;
			return ones + KFN(pc)(w & ((1ull << bit) - 1));
		}
		zeros += nz, ones += 64 - nz;
	}
	*pos = 64 * nw;
	return ones;
}

SIFT_INLINE uint64_t KFN(pcw)(const uint8_t *p, uint32_t w)
{
	return w <= 8 ? KFN(pc)(sift_ldn(p, w)) : KFN(popcount)(p, w);
}

SIFT_INLINE void KFN(and2_n)(const sift_grp *a, const sift_grp *b, const uint64_t *m, sift_grp *o, uint8_t *buf, const uint32_t w)
{
	uint64_t pages[4] = { 0 };
	uint32_t ra = 0, rb = 0, k = 0, wa = a->w, wb = b->w;
	for (int j = 0; j < 4; j++) {
		uint64_t pa = a->pages[j], pb = b->pages[j];
		for (uint64_t mm = pa & pb & (m ? m[j] : ~0ull); mm; mm &= mm - 1) {
			uint64_t bit = mm & -mm;
			const uint8_t *xa = a->off + (ra + KFN(pc)(pa & (bit - 1))) * wa;
			const uint8_t *xb = b->off + (rb + KFN(pc)(pb & (bit - 1))) * wb;
			if (w <= 8) {
				uint64_t x = sift_ldn(xa, w) & sift_ldn(xb, w);
				if (x) sift_stn(buf + k++ * w, w, x), pages[j] |= bit;
			} else if (KFN(and_wide)(buf + k * w, xa, xb, w))
				k++, pages[j] |= bit;
		}
		ra += KFN(pc)(pa), rb += KFN(pc)(pb);
	}
	sift_grp_set(o, a->gid, w, pages, buf);
}

static void KFN(and2)(const sift_grp *a, const sift_grp *b, const uint64_t *m, sift_grp *o, uint8_t *buf)
{
	switch (a->w < b->w ? a->w : b->w) {
	case 1: KFN(and2_n)(a, b, m, o, buf, 1); break;
	case 2: KFN(and2_n)(a, b, m, o, buf, 2); break;
	case 4: KFN(and2_n)(a, b, m, o, buf, 4); break;
	case 8: KFN(and2_n)(a, b, m, o, buf, 8); break;
	default: KFN(and2_n)(a, b, m, o, buf, a->w < b->w ? a->w : b->w);
	}
}

static uint64_t KFN(and_count)(const sift_grp *a, const sift_grp *b)
{
	uint64_t c = 0;
	uint32_t ra = 0, rb = 0, wa = a->w, wb = b->w, w = wa < wb ? wa : wb;
	for (int j = 0; j < 4; j++) {
		uint64_t pa = a->pages[j], pb = b->pages[j];
		for (uint64_t mm = pa & pb; mm; mm &= mm - 1) {
			uint64_t below = (mm & -mm) - 1;
			const uint8_t *xa = a->off + (ra + KFN(pc)(pa & below)) * wa;
			const uint8_t *xb = b->off + (rb + KFN(pc)(pb & below)) * wb;
			c += w <= 8 ? KFN(pc)(sift_ldn(xa, w) & sift_ldn(xb, w)) : KFN(cnt_wide)(xa, xb, w);
		}
		ra += KFN(pc)(pa), rb += KFN(pc)(pb);
	}
	return c;
}

static void KFN(or2)(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf)
{
	uint64_t pages[4];
	uint32_t ia = 0, ib = 0, k = 0, wa = a->w, wb = b->w, w = wa > wb ? wa : wb;
	for (int j = 0; j < 4; j++) {
		uint64_t pa = a->pages[j], pb = b->pages[j];
		pages[j] = pa | pb;
		for (uint64_t mm = pa | pb; mm; mm &= mm - 1, k++) {
			uint64_t bit = mm & -mm;
			const uint8_t *xa = pa & bit ? a->off + ia++ * wa : NULL;
			const uint8_t *xb = pb & bit ? b->off + ib++ * wb : NULL;
			if (w <= 8)
				sift_stn(buf + k * w, w, (xa ? sift_ldn(xa, wa) : 0) | (xb ? sift_ldn(xb, wb) : 0));
			else
				KFN(or_wide)(buf + k * w, xa, wa, xb, wb, w);
		}
	}
	sift_grp_set(o, a->gid, w, pages, buf);
}

static void KFN(andnot)(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf)
{
	uint64_t pages[4] = { 0 };
	uint32_t ia = 0, rb = 0, k = 0, w = a->w, wb = b->w, wm = w < wb ? w : wb;
	for (int j = 0; j < 4; j++) {
		uint64_t pa = a->pages[j], pb = b->pages[j];
		for (uint64_t mm = pa; mm; mm &= mm - 1, ia++) {
			uint64_t bit = mm & -mm;
			const uint8_t *xa = a->off + ia * w;
			const uint8_t *xb = pb & bit ? b->off + (rb + KFN(pc)(pb & (bit - 1))) * wb : NULL;
			if (w <= 8) {
				uint64_t x = sift_ldn(xa, w) & ~(xb ? sift_ldn(xb, wm) : 0);
				if (x) sift_stn(buf + k++ * w, w, x), pages[j] |= bit;
			} else if (KFN(andnot_wide)(buf + k * w, xa, xb, wm, w))
				k++, pages[j] |= bit;
		}
		rb += KFN(pc)(pb);
	}
	sift_grp_set(o, a->gid, w, pages, buf);
}

static uint64_t KFN(count_mask)(const sift_grp *g, const uint64_t *m)
{
	uint64_t c = 0;
	uint32_t r = 0, w = g->w;
	for (int j = 0; j < 4; j++) {
		uint64_t p = g->pages[j], mm = m ? p & m[j] : p;
		if (mm == p)
			c += sift_k->popcount(g->off + r * w, (size_t)KFN(pc)(p) * w);
		else
			for (; mm; mm &= mm - 1)
				c += KFN(pcw)(g->off + (r + KFN(pc)(p & ((mm & -mm) - 1))) * w, w);
		r += KFN(pc)(p);
	}
	return c;
}

SIFT_INLINE uint32_t KFN(emit)(const uint8_t *x, uint32_t w, uint64_t blk, sift_tid *out)
{
	uint32_t n = 0;
	for (uint32_t q = 0; q < w; q += 8)
		for (uint64_t v = w < 8 ? sift_ldn(x, w) : sift_ld8(x + q); v; v &= v - 1)
			out[n++] = blk | (q * 8 + (uint32_t)__builtin_ctzll(v) + 1);
	return n;
}

SIFT_INLINE uint32_t KFN(tids_w)(const sift_grp *g, const uint64_t *m, sift_tid *out, const uint32_t w)
{
	uint32_t r = 0, n = 0;
	uint64_t gbase = (uint64_t)g->gid << (SIFT_GROUP_SHIFT + 16);
	for (int j = 0; j < 4; j++) {
		uint64_t p = g->pages[j], mm = m ? p & m[j] : p;
		if (mm == p)
			for (; mm; mm &= mm - 1, r++)
				n += KFN(emit)(g->off + r * w, w, gbase | (uint64_t)(j * 64 + __builtin_ctzll(mm)) << 16, out + n);
		else {
			for (; mm; mm &= mm - 1)
				n += KFN(emit)(g->off + (r + KFN(pc)(p & ((mm & -mm) - 1))) * w, w,
					       gbase | (uint64_t)(j * 64 + __builtin_ctzll(mm)) << 16, out + n);
			r += KFN(pc)(p);
		}
	}
	return n;
}

static uint32_t KFN(tids)(const sift_grp *g, const uint64_t *m, sift_tid *out)
{
	switch (g->w) {
	case 1: return KFN(tids_w)(g, m, out, 1);
	case 2: return KFN(tids_w)(g, m, out, 2);
	case 4: return KFN(tids_w)(g, m, out, 4);
	case 8: return KFN(tids_w)(g, m, out, 8);
	default: return KFN(tids_w)(g, m, out, g->w);
	}
}

static uint32_t KFN(ranks)(const sift_grp *src, const sift_grp *sub, uint32_t *rank)
{
	uint32_t rs = 0, done = 0, n = 0, w = src->w, ws = sub->w, ks = 0;
	uint64_t cnt = src->base;
	for (int j = 0; j < 4; j++) {
		uint64_t p = src->pages[j];
		for (uint64_t mm = sub->pages[j]; mm; mm &= mm - 1, ks++) {
			uint32_t is = rs + KFN(pc)(p & ((mm & -mm) - 1));
			const uint8_t *xs = src->off + is * w, *xu = sub->off + ks * ws;
			if (w <= 8)
				for (uint32_t r = done; r < is; r++) cnt += KFN(pc)(sift_ldn(src->off + r * w, w));
			else
				cnt += KFN(popcount)(src->off + done * w, (size_t)(is - done) * w);
			done = is;
			uint32_t before = 0;
			for (uint32_t q = 0; q < ws; q += 8) {
				uint64_t vs = ws < 8 ? sift_ldn(xs, ws) : sift_ld8(xs + q);
				for (uint64_t v = ws < 8 ? sift_ldn(xu, ws) : sift_ld8(xu + q); v; v &= v - 1)
					rank[n++] = (uint32_t)(cnt + before + KFN(pc)(vs & ((v & -v) - 1)));
				before += KFN(pc)(vs);
			}
		}
		rs += KFN(pc)(p);
	}
	return n;
}

static void KFN(vop)(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t n, int op)
{
	switch (op) {
	case SIFT_VOP_AND: for (size_t i = 0; i < n; i++) o[i] = a[i] & b[i]; break;
	case SIFT_VOP_OR: for (size_t i = 0; i < n; i++) o[i] = a[i] | b[i]; break;
	default: for (size_t i = 0; i < n; i++) o[i] = a[i] & ~b[i];
	}
}

#ifndef SIFT_KERN_CUSTOM_ENCODE
static uint32_t KFN(tids_below)(const sift_tid *t, uint32_t n, uint64_t lim)
{
	uint32_t c = 0;
	for (uint32_t j = 0; j < n; j++) c += t[j] < lim;
	return c;
}

static uint32_t KFN(max_off)(const sift_tid *t, uint32_t n)
{
	uint32_t m = 1;
	for (uint32_t i = 0; i < n; i++) {
		uint32_t o = SIFT_OFF(t[i]);
		if (o > m) m = o;
	}
	return m;
}

static void KFN(grp_scan)(const sift_tid *t, uint32_t n, uint32_t gid, uint32_t *cnt, uint32_t *npages, uint32_t *maxoff)
{
	sift_grp_scan_tail(t, 0, n, gid, 0, 0, UINT32_MAX, cnt, npages, maxoff);
}

static void KFN(ef_pack)(const sift_tid *t, uint32_t cnt, uint32_t ob, uint64_t x0, uint32_t l, uint8_t *lows, uint8_t *highs)
{
	uint64_t lo_buf[SIFT_LIST_BLOCK], hi_buf[SIFT_LIST_BLOCK];
	sift_ef_pack_tail(t, 0, cnt, ob, x0, l, lo_buf, hi_buf, lows, highs);
}

static void KFN(postw_stats)(const uint8_t *bound, const uint8_t *tf, uint32_t n, uint8_t *max_bound, uint32_t *nnib, uint32_t *nesc)
{
	sift_postw_stats_tail(bound, tf, n, max_bound, nnib, nesc);
}

static void KFN(bmw_minmax)(const uint8_t *tf, const uint16_t *dl, uint32_t n, int dl_unknown, uint8_t *max_tf, uint16_t *min_dl)
{
	uint8_t mtf = 0;
	uint16_t mdl = dl_unknown ? 0 : UINT16_MAX;
	for (uint32_t i = 0; i < n; i++) {
		if (tf[i] > mtf) mtf = tf[i];
		if (!dl_unknown && dl[i] < mdl) mdl = dl[i];
	}
	*max_tf = mtf;
	*min_dl = mdl;
}
#endif

#ifndef SIFT_KERN_CUSTOM_OM_SCAN
static void KFN(om_scan)(const uint64_t *om, uint32_t nwords, uint32_t *count, uint32_t *maxbit)
{
	uint32_t c = 0, hi = 1;
	for (uint32_t k = 0; k < nwords; k++) {
		uint64_t w = om[k];
		if (!w) continue;
		uint32_t top = (k & 7u) * 64 + sift_nbits64(w);
		c += KFN(pc)(w);
		if (top > hi) hi = top;
	}
	*count = c;
	*maxbit = hi;
}
#endif

#define SIFT_KERN_TABLE                                                                                       \
	{ KFN(popcount), KFN(and2), KFN(or2), KFN(andnot), KFN(and_count), KFN(count_mask), KFN(tids), KFN(ranks), \
	  KFN(vop), KFN(ef_rank), KFN(tids_below), KFN(max_off), KFN(grp_scan), KFN(ef_pack), KFN(om_scan),       \
	  KFN(postw_stats), KFN(bmw_minmax) }

#endif
