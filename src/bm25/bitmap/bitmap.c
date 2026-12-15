/* sift_bitmap: posting formats, cursors and operator trees.  See bm25/bitmap/bitmap.h. */
#include <stdlib.h>
#include "core/bounds.h"
#include "bm25/bitmap/kern.h"
#include "bm25/bitmap/int.h"
#include "core/fmv.h"
#include "core/varint.h"

const sift_kernels *sift_k = &sift_kern_scalar;
static int cur_isa;

#if defined(__aarch64__) && defined(__ARM_NEON)
static const sift_kernels *const kern_by_isa[SIFT_NISA] = { &sift_kern_scalar, &sift_kern_neon, &sift_kern_scalar };
#else
static const sift_kernels *const kern_by_isa[SIFT_NISA] = { &sift_kern_scalar, &sift_kern_avx2, &sift_kern_avx512 };
#endif

static int isa_ok(int isa)
{
#if defined(__x86_64__)
	__builtin_cpu_init();
	int v3 = __builtin_cpu_supports("avx2") && __builtin_cpu_supports("bmi") && __builtin_cpu_supports("bmi2") &&
		 __builtin_cpu_supports("popcnt");
	switch (isa) {
	case SIFT_ISA_SCALAR: return 1;
	case SIFT_ISA_AVX2: return v3;
	case SIFT_ISA_AVX512:
		return v3 && __builtin_cpu_supports("avx512f") && __builtin_cpu_supports("avx512bw") &&
		       __builtin_cpu_supports("avx512vl") && __builtin_cpu_supports("avx512vbmi2") &&
		       __builtin_cpu_supports("avx512vpopcntdq");
	}
	return 0;
#elif defined(__aarch64__) && defined(__ARM_NEON)
	return isa == SIFT_ISA_SCALAR || isa == SIFT_ISA_NEON;
#else
	return isa == SIFT_ISA_SCALAR;
#endif
}

int sift_set_isa(int isa)
{
	if (isa < 0 || isa >= SIFT_NISA || !isa_ok(isa)) return 0;
	sift_k = kern_by_isa[isa];
	cur_isa = isa;
	return 1;
}

int sift_init(void)
{
	for (int isa = SIFT_NISA - 1; isa > 0; isa--)
		if (sift_set_isa(isa)) return isa;
	sift_set_isa(SIFT_ISA_SCALAR);
	return SIFT_ISA_SCALAR;
}

int sift_isa(void) { return cur_isa; }

const char *sift_isa_name(int isa)
{
#if defined(__aarch64__) && defined(__ARM_NEON)
	static const char *n[SIFT_NISA] = { "scalar", "neon", "?" };
#else
	static const char *n[SIFT_NISA] = { "scalar", "avx2", "avx512" };
#endif
	return isa >= 0 && isa < SIFT_NISA ? n[isa] : "?";
}

uint64_t sift_popcount(const uint8_t *p, size_t n) { return sift_k->popcount(p, n); }
uint64_t sift_grp_count(const sift_grp *g) { return g->n ? g->n : sift_k->count_mask(g, NULL); }
uint64_t sift_grp_count_mask(const sift_grp *g, const uint64_t mask[4]) { return sift_k->count_mask(g, mask); }
uint32_t sift_grp_tids(const sift_grp *g, const uint64_t *mask, sift_tid *out) { return sift_k->tids(g, mask, out); }
uint64_t sift_grp_and_count(const sift_grp *a, const sift_grp *b) { return sift_k->and_count(a, b); }
uint32_t sift_grp_ranks(const sift_grp *src, const sift_grp *sub, uint32_t *rank) { return sift_k->ranks(src, sub, rank); }

static inline uint64_t ld64(const uint8_t *p) { uint64_t x; memcpy(&x, p, 8); return x; }
static inline uint32_t pages_pc(const uint64_t *p)
{
	return sift_pc64(p[0]) + sift_pc64(p[1]) + sift_pc64(p[2]) + sift_pc64(p[3]);
}

uint32_t sift_w_for(uint32_t maxoff)
{
	uint32_t b = (maxoff + 7) / 8;
	return b <= 1 ? 1 : b <= 2 ? 2 : b <= 4 ? 4 : (b + 7) & ~7u;
}

/* varint at p of at most 56 bits (a key or a count has 41 at most, so a sum of three cannot wrap); a blob is followed by SIFT_KERN_PAD zero bytes, which end a run that the blob does not */
static const uint8_t *get_varint(const uint8_t *p, uint64_t *x)
{
	*x = 0;
	for (int s = 0; s < 56; s += 7) {
		*x |= (uint64_t)(*p & 0x7f) << s;
		if (!(*p++ & 0x80)) return p;
	}
	sift_codec_corrupt("varint longer than 56 bits");
}

uint32_t sift_tf_quant(uint32_t tf) { return tf > 15 ? 15 : tf ? tf : 1; }
int sift_blob_kind(const uint8_t *blob) { return blob[0] & 0xf; }

uint32_t sift_blob_n(const uint8_t *blob)
{
	uint64_t n;
	if (sift_blob_kind(blob) == SIFT_GROUPED) return ld32(blob + 4);
	get_varint(blob + 2, &n);
	return (uint32_t)n;
}

/* ---- source cursors ---- */

/* How many of the n sorted keys are below v: a branch-free count, which the vector clones take 8 or 16 keys at a time */
SIFT_FMV_DEFINE(static, uint32_t, keys_below, (const uint32_t *SIFT_RESTRICT key, uint32_t n, uint32_t v), (key, n, v),
{
	uint32_t c = 0;
	for (uint32_t j = 0; j < n; j++)
		c += key[j] < v;
	return c;
})

/* a window this small is cheaper to bisect than to hand to the clones */
#define GALLOP_SCAN_MIN 8
#define GALLOP_SCAN_MAX 64

/* first index >= i with key[idx] >= v (galloping, the last window of at most 64 keys counted at once) */
static uint32_t
gallop32(const uint32_t *key, uint32_t n, uint32_t i, uint64_t v)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, gallop32_visits, count));
	uint32_t step = 1, lo = i, hi = i, t;
	if (v > UINT32_MAX) return n;
	t = (uint32_t)v;
	while (hi < n && key[hi] < t) lo = hi + 1, hi += step, step <<= 1;
	if (hi > n) hi = n;
	while (hi - lo > GALLOP_SCAN_MAX) {
		uint32_t mid = lo + (hi - lo) / 2;
		if (key[mid] < t) lo = mid + 1; else hi = mid;
	}
	if (hi - lo > GALLOP_SCAN_MIN) return lo + keys_below(key + lo, hi - lo, t);
	SIFT_BISECT(uint32_t, mid, lo, hi, key[mid] < t);
	return lo;
}

static uint32_t
gallop_tid(const sift_tid *t, uint32_t n, uint32_t i, uint32_t gid)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, gallop_tid_visits, count));
	uint32_t step = 1, lo = i, hi = i;
	while (hi < n && SIFT_GID(t[hi]) < gid) lo = hi + 1, hi += step, step <<= 1;
	if (hi > n) hi = n;
	SIFT_BISECT(uint32_t, mid, lo, hi, SIFT_GID(t[mid]) < gid);
	return lo;
}

/* a group's offset bitmap is 1, 2, 4, 8, 16, ..., 64 bytes per page */
static inline int group_width_ok(uint32_t w) { return w && ((w <= 8 && !(w & (w - 1))) || (w <= SIFT_MAX_W && !(w & 7))); }

/* incremental builder of a decoded group in c->buf; narrow bitmaps accumulate in cur */
typedef struct { uint64_t pages[4], cur; uint32_t r, last, w; uint8_t *off; } builder;

static inline void build_flush(builder *b)
{
	if (b->w <= 8 && b->last != UINT32_MAX) sift_stn(b->off + (b->r - 1) * b->w, b->w, b->cur);
}

static inline void build_add(builder *b, uint32_t pg, uint32_t o)
{
	if (pg != b->last) {
		if (b->last != UINT32_MAX && pg < b->last) sift_codec_corrupt("postings of a group are not in page order");
		build_flush(b);
		b->cur = 0, b->r++, b->last = pg, b->pages[pg >> 6] |= 1ull << (pg & 63);
		if (b->w > 8) memset(b->off + (b->r - 1) * b->w, 0, b->w);
	}
	if (b->w <= 8) b->cur |= 1ull << o;
	else b->off[(b->r - 1) * b->w + (o >> 3)] |= (uint8_t)(1u << (o & 7));
}

static const sift_grp *found(sift_cur *c, uint32_t gid, uint32_t w, const uint64_t *pages, const uint8_t *off, uint32_t base, uint32_t n)
{
	sift_grp_set(&c->g, gid, w, pages, off);
	c->g.base = base, c->g.n = n;
	c->state = 1;
	return &c->g;
}

static const sift_grp *ended(sift_cur *c)
{
	c->state = 2;
	return NULL;
}

/* the first index >= from of a set bit in the n bits at bits, n if there is none (the blob is followed by SIFT_KERN_PAD zero bytes) */
static uint32_t next_set(const uint8_t *bits, uint32_t from, uint32_t n)
{
	while (from < n) {
		uint64_t x = ld64(bits + (from >> 3)) >> (from & 7);
		if (x) return from + (uint32_t)__builtin_ctzll(x) < n ? from + (uint32_t)__builtin_ctzll(x) : n;
		from += 64 - (from & 7);
	}
	return n;
}

/*
 * A PACKED group (see grp_info): each page of the mask in turn takes its postings, up to the next set bit of the page-end bits, and their
 * offsets are read ob bits at a time from a 64-bit window into the page's bitmap row. The group is checked as it is read (sizes, the
 * page ends, offsets inside the width), so a damaged group raises before it indexes outside the rows.
 */
static const sift_grp *packed_seek(sift_cur *c, uint32_t gid, uint32_t w, const uint8_t *p, uint32_t len, uint32_t base, uint32_t n)
{
	uint32_t ob = len ? p[0] : 0, k = 0, bad = 0, olim = 8 * w;
	uint64_t pages[4], bit = 0, omask;
	if (len < 33 || ob == 0 || ob > 8 * w || ob > 16 || len != packed_bytes(n, ob)) sift_codec_corrupt("GROUPED packed group has the wrong size");
	const uint8_t *offs = p + 33, *last = offs + (((uint64_t)n * ob + 7) >> 3);
	uint8_t *row = c->buf;
	memcpy(pages, p + 1, 32);
	omask = (1ull << ob) - 1;
	for (uint32_t wi = 0; wi < 4; wi++)
		for (uint64_t m = pages[wi]; m; m &= m - 1, row += w) {
			uint32_t e = next_set(last, k, n);
			if (k >= n) sift_codec_corrupt("GROUPED packed group has more pages than postings");
			if (w <= 8) {
				uint64_t cur = 0;
				for (; k <= e && k < n; k++, bit += ob) {
					uint32_t o = (uint32_t)(ld64(offs + (bit >> 3)) >> (bit & 7) & omask);
					bad |= o >= olim;
					cur |= 1ull << (o & 63);
				}
				sift_stn(row, w, cur);
			} else {
				memset(row, 0, w);
				for (; k <= e && k < n; k++, bit += ob) {
					uint32_t o = (uint32_t)(ld64(offs + (bit >> 3)) >> (bit & 7) & omask);
					bad |= o >= olim;
					row[(o & 511) >> 3] |= (uint8_t)(1u << (o & 7));
				}
			}
		}
	if (bad || k != n) sift_codec_corrupt("GROUPED packed group does not match its page mask");
	return found(c, gid, w, pages, c->buf, base, n);
}

static inline uint64_t gr_poff(const sift_cur *c, uint32_t i)
{
	return c->gr.poff_is_64 ? ld64u(c->gr.poff64 + (uint64_t) i * 8) : (uint64_t) c->gr.poff[i];
}

static inline uint32_t gr_locate(sift_cur *c, uint32_t target)
{
	uint32_t start = c->state ? c->gr.i + 1 : 0;
	return c->gr.locate ? c->gr.locate(c, start, target) : gallop32(c->gr.key, c->gr.ng, start, (uint64_t)target << 8);
}

static const sift_grp *gr_seek(sift_cur *c, uint32_t target)
{
	if (c->state == 2) return NULL;
	if (c->state == 1 && c->g.gid >= target) return &c->g;
	c->gr.i = gr_locate(c, target);
	if (c->gr.i == c->gr.ng) return ended(c);
	uint32_t i = c->gr.i - c->gr.first;
	uint32_t key = c->gr.key[i], packed = (key & 0xff) >= PACKED_TYPE, w = packed ? packed_w_of(key) : key & 0x7f;
	uint32_t base = c->gr.base[i], n = c->gr.base[i + 1] - base;
	uint64_t lo = gr_poff(c, i), hi = gr_poff(c, i + 1), plen = c->gr.plen;
	const uint8_t *p;
	/* the group lies inside the payload and its width and posting count are possible: what follows reads only [p, p + hi - lo) */
	if (!group_width_ok(w) || lo >= hi || hi > plen || hi - lo > UINT32_MAX || c->gr.base[i + 1] <= base ||
	    c->gr.base[i + 1] > c->gr.total)
		sift_codec_corrupt("GROUPED group extents are out of order");
	p = c->group_read ? c->group_read(c, lo, (uint32_t)(hi - lo)) : c->gr.payload + lo;
	/* software prefetch 4 groups ahead: groups are small and visited in order */
	if (!c->group_read && i + 4 < c->gr.ng)
		for (uint64_t q = gr_poff(c, i + 4), e = gr_poff(c, i + 5) < plen ? gr_poff(c, i + 5) : plen; q < e; q += 64) __builtin_prefetch(c->gr.payload + q);
	if (packed) return packed_seek(c, key >> 8, w, p, (uint32_t)(hi - lo), base, n);
	if (!(key & 0x80)) {
		uint64_t pages[4];
		if (hi - lo < 32) sift_codec_corrupt("GROUPED bitmap group is shorter than its page mask");
		memcpy(pages, p, 32);
		if (hi - lo - 32 != sift_popcount((const uint8_t *)pages, 32) * w) sift_codec_corrupt("GROUPED bitmap group does not match its page mask");
		return found(c, key >> 8, w, pages, p + 32, base, n);
	}
	if (hi - lo != (uint64_t)n * (w <= 32 ? 2 : 4)) sift_codec_corrupt("GROUPED array group has the wrong size");
	/* the entries are page << 8 | offset (u16) or page << 16 | offset (u32): they are masked into the builder's arrays and range checked
	 * once for the group, so a damaged entry raises after the loop and never indexes outside them */
	builder b = { { 0 }, 0, 0, UINT32_MAX, w, c->buf };
	uint32_t bad = 0, olim = 8 * w, omask = w <= 8 ? 63 : 511;
	for (uint32_t k = 0; k < n; k++) {
		uint32_t e = w <= 32 ? (uint32_t)p[2 * k] | (uint32_t)p[2 * k + 1] << 8 : ld32(p + 4 * k);
		uint32_t pg = w <= 32 ? e >> 8 : e >> 16, o = w <= 32 ? e & 0xff : e & 0xffff;
		bad |= (pg >= SIFT_GROUP_PAGES) | (o >= olim);
		build_add(&b, pg & (SIFT_GROUP_PAGES - 1), o & omask);
	}
	if (bad) sift_codec_corrupt("GROUPED array entry lies outside its page bitmap");
	build_flush(&b);
	return found(c, key >> 8, w, b.pages, c->buf, base, n);
}

/*
 * The header of the block of cnt postings at p, whose keys are below lim (a power of two: a key's group number then fits 24 bits, and
 * sift_next never wraps). chk: the block lies inside the blob that ends at end and its keys are below lim. A cursor checks a block
 * once: when it opens a blob that has a tf stream, it walks every header to find the stream and later reads without chk; otherwise
 * each block is checked as it is read. A varint of at most 9 bytes that starts before end stays inside the zero bytes after the blob.
 */
static inline void ef_hdr(const uint8_t *p, const uint8_t *end, uint64_t lim, uint64_t prev, uint32_t cnt, int chk, ef_blk *b)
{
	uint64_t d, u1;
	p = get_varint(get_varint(p, &d), &u1);
	if (chk && (p > end || u1 + 1 < cnt || prev + d + u1 >= lim)) sift_codec_corrupt("LIST block header is out of bounds");
	b->x0 = prev + d, b->u = u1 + 1, b->cnt = cnt, b->l = ef_l(b->u, cnt);
	size_t lows = ef_lows(cnt, b->l), highs = ef_highs(b->u, cnt, b->l);
	if (chk && (size_t)(end - p) < lows + highs) sift_codec_corrupt("LIST block overruns the blob");
	b->lows = p, b->highs = p + lows, b->end = b->highs + highs;
}

/* up to m postings of the block from the k-th one, whose high bit is at bit pos of the high bits, into out; *next is the bit after the last one read */
static uint32_t ef_slice(const ef_blk *b, uint32_t ob, uint32_t k, uint64_t pos, uint32_t m, sift_tid *out, uint64_t *next)
{
	uint32_t l = b->l, n = 0; uint64_t mask = (1ull << l) - 1, omask = (1ull << ob) - 1;
	size_t nw = (size_t)(b->end - b->highs + 7) / 8;
	/* the high bits are the block's own bytes: a block whose bits run out before cnt postings is damaged */
	for (size_t wi = pos / 64; wi < nw && n < m && k < b->cnt; wi++) {
		uint64_t w = ld_upto8(b->highs + 8 * wi, b->end);
		if (wi == pos / 64) w &= ~0ull << (pos % 64);
		for (; w && n < m && k < b->cnt; w &= w - 1, k++, n++) {
			uint64_t bit = 64 * wi + (uint32_t)__builtin_ctzll(w), lp = (uint64_t)k * l;
			uint64_t x = b->x0 + ((bit - k) << l | ((ld_upto8(b->lows + (lp >> 3), b->highs) >> (lp & 7)) & mask));
			out[n] = SIFT_TID(x >> ob, (x & omask) + 1);
			*next = bit + 1;
		}
	}
	return n;
}

static void ef_decode(const ef_blk *b, uint32_t ob, sift_tid *out)
{
	uint64_t next;
	if (ef_slice(b, ob, 0, 0, b->cnt, out, &next) != b->cnt) sift_codec_corrupt("LIST block high bits do not count its postings");
}

/* the postings of the block whose high part is below h (h >= 1: those before its h-th zero bit) and the bit where the h-th zero is */
static void ef_rank(const ef_blk *b, uint64_t h, uint32_t *k, uint64_t *pos)
{
	uint64_t ones = sift_k->ef_rank(b->highs, b->end, h, pos);
	/* no h-th zero in the bytes of the block: it is damaged, or h is past its last group */
	*k = *pos == 64 * ((uint64_t)(b->end - b->highs + 7) / 8) || ones > b->cnt ? b->cnt : (uint32_t)ones;
}

/* the postings of a LIST block are decoded as far as the cursor reads them: a slice from the first one that can be at or after the target group, the slice growing with each read of the block */
static void ls_slice(sift_cur *c, uint32_t target)
{
	ef_blk *b = &c->ls.cb;
	uint32_t k = c->ls.ck;
	uint64_t pos = c->ls.cpos, tk = (uint64_t) target << SIFT_GROUP_SHIFT << c->ls.ob;
	if (tk > b->x0 + (1ull << b->l) && (k == 0 || SIFT_GID(c->ls.blk[c->ls.bn - 1]) < target)) {
		uint32_t rk; uint64_t rp;
		ef_rank(b, (tk - b->x0) >> b->l, &rk, &rp);
		if (rk > k) k = rk, pos = rp;
	}
	c->ls.bi = c->ls.cstart + k;
	c->ls.bn = ef_slice(b, c->ls.ob, k, pos, c->ls.cw < b->cnt - k ? c->ls.cw : b->cnt - k, c->ls.blk, &c->ls.cpos);
	if (c->ls.bn == 0 && k < b->cnt) sift_codec_corrupt("LIST block high bits do not count its postings");
	c->ls.ck = k + c->ls.bn;
	if (c->ls.cw < SIFT_LIST_BLOCK) c->ls.cw *= 2;
}

/* tid at index i (monotonic access), or all ones past the last posting; LIST blocks, and the postings of a block, before the first group >= target are not decoded */
static inline sift_tid ls_at(sift_cur *c, uint32_t *i, uint32_t target)
{
	if (c->ls.t) return c->ls.t[*i];
	while (*i >= c->ls.bi + c->ls.bn) {
		uint32_t start = c->ls.bi + c->ls.bn;
		if (c->ls.ck < c->ls.cb.cnt) start = c->ls.cstart + c->ls.ck;
		else if (start >= c->ls.n) return ~(sift_tid) 0;
		else {
			ef_hdr(c->ls.p, c->ls.end, c->ls.lim, c->ls.prev, blk_cnt(c->ls.n, start), !c->tf, &c->ls.cb);
			c->ls.p = c->ls.cb.end, c->ls.prev = c->ls.cb.x0 + c->ls.cb.u - 1;
			c->ls.cstart = start, c->ls.ck = 0, c->ls.cpos = 0, c->ls.cw = SIFT_LIST_SLICE;
		}
		if (*i <= start && ((c->ls.cb.x0 + c->ls.cb.u - 1) >> c->ls.ob >> SIFT_GROUP_SHIFT) < target) {
			c->ls.ck = c->ls.cb.cnt, c->ls.bi = c->ls.cstart + c->ls.cb.cnt, c->ls.bn = 0, *i = c->ls.bi;
			if (*i >= c->ls.n) return ~(sift_tid) 0;
			continue;
		}
		ls_slice(c, target);
		if (*i < c->ls.bi) *i = c->ls.bi;
	}
	return c->ls.blk[*i - c->ls.bi];
}

static const sift_grp *ls_seek(sift_cur *c, uint32_t target)
{
	if (c->state == 2) return NULL;
	if (c->state == 1 && c->g.gid >= target) return &c->g;
	uint32_t i = c->ls.i, n = c->ls.n;
	if (c->ls.t) i = gallop_tid(c->ls.t, n, i, target);
	while (i < n && SIFT_GID(ls_at(c, &i, target)) < target) i++;
	if (i >= n) return ended(c);
	builder b = { { 0 }, 0, 0, UINT32_MAX, c->ls.w, c->buf };
	uint32_t base = i, gid = SIFT_GID(ls_at(c, &i, target));
	for (;;) {
		/* tight loop over the decoded window (or the raw array) */
		const sift_tid *t = c->ls.t ? c->ls.t : c->ls.blk;
		uint32_t o = c->ls.t ? 0 : c->ls.bi, end = c->ls.t ? n : c->ls.bi + c->ls.bn;
		if (b.w <= 8)
			for (; i < end && SIFT_GID(t[i - o]) == gid; i++) {
				uint32_t pg = SIFT_BLK(t[i - o]) & (SIFT_GROUP_PAGES - 1);
				if (pg != b.last) {
					if (b.last != UINT32_MAX && pg < b.last) sift_codec_corrupt("postings of a group are not in page order");
					build_flush(&b);
					b.cur = 0, b.r++, b.last = pg, b.pages[pg >> 6] |= 1ull << (pg & 63);
				}
				b.cur |= 1ull << (SIFT_OFF(t[i - o]) - 1);
			}
		else
			for (; i < end && SIFT_GID(t[i - o]) == gid; i++) build_add(&b, SIFT_BLK(t[i - o]) & (SIFT_GROUP_PAGES - 1), SIFT_OFF(t[i - o]) - 1);
		if (i < end || i == n || SIFT_GID(ls_at(c, &i, target)) != gid) break;
	}
	build_flush(&b);
	c->ls.i = i;
	return found(c, gid, b.w, b.pages, c->buf, base, i - base);
}

/* the distinct gids of an unpositioned LIST cursor, ascending: blocks are decoded, no group bitmaps are built */
uint32_t sift_cur_gids(sift_cur *c, uint32_t *out)
{
	uint32_t ng = 0, n = c->ls.n, last = UINT32_MAX;
	sift_tid blk[SIFT_LIST_BLOCK];
	const sift_tid *t = c->ls.t;
	for (uint32_t i = 0; i < n; i += SIFT_LIST_BLOCK) {
		uint32_t cnt = blk_cnt(n, i);
		if (!t) {
			ef_blk b;
			ef_hdr(c->ls.p, c->ls.end, c->ls.lim, c->ls.prev, cnt, !c->tf, &b);
			c->ls.p = b.end, c->ls.prev = b.x0 + b.u - 1;
			ef_decode(&b, c->ls.ob, blk);
		}
		for (uint32_t k = 0; k < cnt; k++) {
			uint32_t gid = SIFT_GID((t ? t + i : blk)[k]);
			if (gid != last) out[ng++] = last = gid;
		}
	}
	return ng;
}

/* the first and last gid of an unpositioned, non-empty LIST cursor: only the block headers are read */
void sift_cur_gid_span(const sift_cur *c, uint32_t *lo, uint32_t *hi)
{
	uint32_t n = c->ls.n;
	if (c->ls.t) {
		*lo = SIFT_GID(c->ls.t[0]), *hi = SIFT_GID(c->ls.t[n - 1]);
		return;
	}
	const uint8_t *p = c->ls.p; uint64_t prev = c->ls.prev, first = 0;
	for (uint32_t i = 0; i < n; i += SIFT_LIST_BLOCK) {
		ef_blk b;
		ef_hdr(p, c->ls.end, c->ls.lim, prev, blk_cnt(n, i), !c->tf, &b);
		if (i == 0) first = b.x0;
		p = b.end, prev = b.x0 + b.u - 1;
	}
	*lo = (uint32_t)(first >> c->ls.ob >> SIFT_GROUP_SHIFT), *hi = (uint32_t)(prev >> c->ls.ob >> SIFT_GROUP_SHIFT);
}

static void cur_init(sift_cur *c, const sift_grp *(*seek)(sift_cur *, uint32_t), uint8_t *buf)
{
	memset(c, 0, offsetof(sift_cur, gr));
	c->seek = seek, c->buf = buf, c->ub1 = 255;
}

void sift_cur_tids(sift_cur *c, const sift_tid *t, uint32_t n, uint8_t *buf)
{
	uint32_t maxoff = 1;
	cur_init(c, ls_seek, buf);
	for (uint32_t i = 0; i < n; i++)
		if (SIFT_OFF(t[i]) > maxoff) maxoff = SIFT_OFF(t[i]);
	c->ls.t = t, c->ls.n = n, c->ls.i = c->ls.bi = c->ls.bn = c->ls.ck = c->ls.cb.cnt = 0, c->ls.w = sift_w_for(maxoff);
}

void sift_cur_window(sift_cur *c, uint32_t ng, uint32_t total, uint64_t plen, uint8_t *buf,
					 uint32_t (*locate)(sift_cur *, uint32_t, uint32_t),
					 const uint8_t *(*read)(sift_cur *, uint64_t, uint32_t))
{
	cur_init(c, gr_seek, buf);
	c->group_read = read, c->cur_kind = 1;
	c->gr.ng = ng, c->gr.total = total, c->gr.plen = plen, c->gr.locate = locate;
	c->gr.i = c->gr.first = 0;
}

void sift_cur_grouped(sift_cur *c, const uint8_t *blob, size_t len, uint8_t *buf,
					  const uint8_t *(*read)(sift_cur *, uint64_t, uint32_t))
{
	int wtf = blob[0] >> 4 & SIFT_F_TF, p64 = (blob[0] >> 4 & SIFT_F_POFF64) != 0;
	uint64_t n = ld32(blob + 4), ng = ld32(blob + 8), tables = p64 ? SIFT_GROUPED64_TABLE_BYTES(ng) : SIFT_GROUPED_TABLE_BYTES(ng), plen;
	if (ng > n) sift_codec_corrupt("GROUPED group count is out of range");
	if (tables > len) sift_codec_corrupt("GROUPED tables overrun the blob");
	sift_cur_window(c, ng, n, 0, buf, NULL, read);
	c->gr.poff_is_64 = (uint8_t)p64;
	c->gr.key = (const uint32_t *)(blob + 12);
	if (p64) {
		c->gr.base = c->gr.key + ng;
		c->gr.poff64 = (const uint8_t *)(c->gr.base + ng + 1);
	} else {
		c->gr.poff = c->gr.key + ng;
		c->gr.base = c->gr.poff + ng + 1;
	}
	c->gr.payload = read ? NULL : blob + tables;
	plen = gr_poff(c, (uint32_t)ng);
	if (plen > len - tables || (wtf && len - tables - plen < 9 * ng + (n + 1) / 2)) sift_codec_corrupt("GROUPED payload overruns the blob");
	if (gr_poff(c, 0) != 0 || c->gr.base[0] != 0 || c->gr.base[ng] != n) sift_codec_corrupt("GROUPED offsets do not start at zero and end at the count");
	c->gr.plen = plen;
	if (wtf) c->ub = c->gr.payload + plen, c->blk = c->ub + ng, c->tf = c->blk + 8 * ng;
}

void sift_cur_blob(sift_cur *c, const uint8_t *blob, size_t len, uint8_t *buf)
{
	const uint8_t *end = blob + len;
	if (len < 3 || (blob[0] >> 4 & ~(SIFT_F_TF | SIFT_F_POFF64))) sift_codec_corrupt("blob header is invalid");
	int wtf = blob[0] >> 4 & SIFT_F_TF;
	if (sift_blob_kind(blob) == SIFT_LIST) {
		uint64_t nn; const uint8_t *p;
		if (blob[0] >> 4 & SIFT_F_POFF64) sift_codec_corrupt("blob header is invalid");
		if (blob[1] > SIFT_LIST_OB_MAX) sift_codec_corrupt("LIST offset bits out of range");
		if (!(p = sift_get_varint_n(blob + 2, end, &nn)) || nn > UINT32_MAX || (wtf && p >= end)) sift_codec_corrupt("LIST header overruns the blob");
		uint32_t n = (uint32_t)nn;
		cur_init(c, ls_seek, buf);
		c->ls.t = NULL, c->ls.n = n, c->ls.i = c->ls.bi = c->ls.bn = c->ls.ck = c->ls.cb.cnt = 0;
		if (wtf) c->ub1 = *p++;
		c->ls.p = p, c->ls.end = end, c->ls.lim = 1ull << (32 + blob[1]);
		c->ls.ob = blob[1], c->ls.w = sift_w_for(1u << blob[1]), c->ls.prev = 0;
		if (wtf) {
			uint64_t prev = 0;
			for (uint32_t i = 0; i < n; i += SIFT_LIST_BLOCK) {
				ef_blk b;
				ef_hdr(p, end, c->ls.lim, prev, blk_cnt(n, i), 1, &b);
				p = b.end, prev = b.x0 + b.u - 1;
			}
			if ((size_t)(end - p) < ((size_t)n + 1) / 2) sift_codec_corrupt("LIST tf stream overruns the blob");
			c->tf = p;
		}
		return;
	}
	if (sift_blob_kind(blob) != SIFT_GROUPED) sift_codec_corrupt("blob kind is unknown");
	if (len < 12) sift_codec_corrupt("GROUPED header overruns the blob");
	sift_cur_grouped(c, blob, len, buf, NULL);
}

/* ---- operator cursors ---- */

/* A seek that stops at its limit holds no group: c->g may be the empty group of a gid it gave up on, which no parent may read */
static const sift_grp *op_stopped(sift_cur *c) { c->state = 0; return NULL; }

static const sift_grp *and_seek_lim(sift_cur *c, uint32_t target, uint32_t limit);
static const sift_grp *or_seek_lim(sift_cur *c, uint32_t target, uint32_t limit);
static const sift_grp *andnot_seek_lim(sift_cur *c, uint32_t target, uint32_t limit);
static const sift_grp *and_seek(sift_cur *c, uint32_t target);
static const sift_grp *or_seek(sift_cur *c, uint32_t target);
static const sift_grp *andnot_seek(sift_cur *c, uint32_t target);

/* Seeks c to target without looking past limit: operators stop above limit and stay usable */
static const sift_grp *cur_seek_lim(sift_cur *c, uint32_t target, uint32_t limit)
{
	if (c->seek == and_seek) return and_seek_lim(c, target, limit);
	if (c->seek == or_seek) return or_seek_lim(c, target, limit);
	if (c->seek == andnot_seek) return andnot_seek_lim(c, target, limit);
	return c->seek(c, target);
}

static uint32_t peek_gid_lim(sift_cur *c, uint32_t target, uint32_t limit)
{
	if (c->seek != gr_seek) {
		const sift_grp *g = cur_seek_lim(c, target, limit);
		return g ? g->gid : UINT32_MAX;
	}
	if (c->state == 2) return UINT32_MAX;
	if (c->state == 1 && c->g.gid >= target) return c->gr.pi = c->gr.i, c->g.gid;
	uint32_t i = gr_locate(c, target);
	if (i == c->gr.ng) return ended(c), UINT32_MAX;
	c->gr.pi = i;
	return c->gr.key[i - c->gr.first] >> 8;
}

uint32_t sift_cur_peek_gid(sift_cur *c, uint32_t target) { return peek_gid_lim(c, target, UINT32_MAX); }

int sift_cur_peek_pages(const sift_cur *c, uint64_t pages_out[4])
{
	if (c->seek != gr_seek || (c->group_read && !c->group_peek)) return 0;
	uint32_t i = c->gr.pi - c->gr.first, key = c->gr.key[i], skip;
	uint64_t lo = gr_poff(c, i), hi = gr_poff(c, i + 1);
	if ((key & 0xff) >= PACKED_TYPE) skip = 1;
	else if (!(key & 0x80)) skip = 0;
	else return 0;
	if (lo > hi || hi > c->gr.plen || hi - lo < skip + 32) return 0;
	if (c->group_peek) c->group_peek(c, lo + skip, (uint8_t *)pages_out); else memcpy(pages_out, c->gr.payload + lo + skip, 32);
	return 1;
}

/* The page mask of kid's group at gid (which peek_gid_lim returned): read from the blob when the group is not decoded and has a mask there, else decoded */
static const uint64_t *kid_pages(sift_cur *kid, uint32_t gid, uint64_t buf[4], uint32_t limit)
{
	if (kid->state == 1 && kid->g.gid == gid) return kid->g.pages;
	if (sift_cur_peek_pages(kid, buf)) return buf;
	return cur_seek_lim(kid, gid, limit)->pages;
}

/*
 * Leapfrogs the kids on the gids alone (a GROUPED term is only located), then intersects the page masks the groups carry in their headers: the
 * offsets of a group are decoded, in every kid, only once the masks meet. Misses decode nothing.
 */
static int and_align_lim(sift_cur **kid, int k, uint32_t *target, uint64_t m[4], uint32_t limit)
{
	for (;;) {
		if (*target > limit) return -1;
		uint64_t buf[4];
		uint32_t gid = peek_gid_lim(kid[0], *target, limit);
		if (gid == UINT32_MAX) return kid[0]->state == 2 ? 0 : -1;
		if (gid > limit) return -1;
		*target = gid;
		memcpy(m, kid_pages(kid[0], gid, buf, limit), 32);
		int i = 1;
		for (; i < k; i++) {
			gid = peek_gid_lim(kid[i], *target, limit);
			if (gid == UINT32_MAX) return kid[i]->state == 2 ? 0 : -1;
			if (gid > limit) return -1;
			if (gid != *target) break;
			const uint64_t *pg = kid_pages(kid[i], gid, buf, limit);
			for (int j = 0; j < 4; j++) m[j] &= pg[j];
			if (pages_empty(m)) break;
		}
		if (i == k) {
			for (i = 0; i < k; i++) cur_seek_lim(kid[i], *target, limit);
			return 1;
		}
		*target = gid > *target ? gid : *target + 1;
	}
}

int and_align(sift_cur **kid, int k, uint32_t *target, uint64_t m[4]) { return and_align_lim(kid, k, target, m, UINT32_MAX); }

static const sift_grp *and_seek_lim(sift_cur *c, uint32_t target, uint32_t limit)
{
	if (c->state == 2) return NULL;
	if (c->state == 1 && c->g.gid >= target) return &c->g;
	sift_cur **kid = c->op.kid;
	uint64_t m[4]; int found;
	while ((found = and_align_lim(kid, c->op.k, &target, m, limit)) > 0) {
		sift_k->and2(&kid[0]->g, &kid[1]->g, m, &c->g, c->buf);
		for (int i = 2; i < c->op.k && !pages_empty(c->g.pages); i++) sift_k->and2(&c->g, &kid[i]->g, c->g.pages, &c->g, c->buf);
		if (!pages_empty(c->g.pages)) {
			c->state = 1;
			return &c->g;
		}
		target++;
	}
	return found < 0 ? op_stopped(c) : ended(c);
}

static const sift_grp *and_seek(sift_cur *c, uint32_t target) { return and_seek_lim(c, target, UINT32_MAX); }

/* ORs the groups of the kids at the group mg (all kids of the heap are at or after it): the kids at mg are a subtree from the root */
static void or_merge_at(sift_cur *c, uint32_t mg, int hlen)
{
	sift_cur **kid = c->op.hp;
	const sift_grp *acc = NULL;
	int nb = 0, nstk = 0, stk[40], i = 0;
	for (;;) {
		if (i < hlen && kid[i]->state == 1 && kid[i]->g.gid == mg) {
			sift_cur *k = kid[i];
			if (!acc) acc = &k->g;
			else sift_k->or2(acc, &k->g, &c->g, c->buf + (nb++ & 1) * SIFT_GRP_BYTES), acc = &c->g;
			if (2 * i + 2 < hlen) stk[nstk++] = 2 * i + 2;
			i = 2 * i + 1;
		} else if (nstk) i = stk[--nstk];
		else break;
	}
	if (acc != &c->g) c->g = *acc;
	c->state = 1;
}

static const sift_grp *or_seek_heap_lim(sift_cur *c, uint32_t target, uint32_t limit)
{
	sift_cur **kid = c->op.hp;
	int hlen, parked = 0;
	if (!c->op.heapified || c->state == 0) c->op.hlen = or_heap_build(kid, c->op.kid, c->op.k);
	hlen = c->op.hlen;
	while (hlen > 0 && or_cur_gid(kid[0]) < (int64_t)target) {
		sift_cur *k = kid[0];
		if (cur_seek_lim(k, target, limit)) {
			or_sift_down(kid, hlen, 0);
			continue;
		}
		/* a kid with no group for this seek that is not exhausted (an operator under sift_seek_eq) is left out until the heap is rebuilt */
		parked += k->state != 2;
		kid[0] = kid[--hlen];
		kid[hlen] = k;
		or_sift_down(kid, hlen, 0);
	}
	c->op.hlen = hlen;
	c->op.heapified = !parked;
	if (hlen == 0) return limit == UINT32_MAX ? ended(c) : NULL;
	if (kid[0]->g.gid > limit) return NULL;
	or_merge_at(c, kid[0]->g.gid, hlen);
	return &c->g;
}

static const sift_grp *or_seek_lim(sift_cur *c, uint32_t target, uint32_t limit)
{
	if (c->state == 2) return NULL;
	if (c->state == 1 && c->g.gid >= target) return &c->g;
	if (c->op.hp && c->op.k > SIFT_OR_HEAP_MIN) return or_seek_heap_lim(c, target, limit);
	uint32_t mg = UINT32_MAX;
	for (int i = 0; i < c->op.k; i++) {
		const sift_grp *g = cur_seek_lim(c->op.kid[i], target, limit);
		if (g && g->gid < mg) mg = g->gid;
	}
	if (mg == UINT32_MAX) return limit == UINT32_MAX ? ended(c) : NULL;
	if (mg > limit) return NULL;
	const sift_grp *acc = NULL;
	int nb = 0;
	for (int i = 0; i < c->op.k; i++) {
		sift_cur *k = c->op.kid[i];
		if (k->state != 1 || k->g.gid != mg) continue;
		if (!acc) acc = &k->g;
		else sift_k->or2(acc, &k->g, &c->g, c->buf + (nb++ & 1) * SIFT_GRP_BYTES), acc = &c->g;
	}
	if (acc != &c->g) c->g = *acc;
	c->state = 1;
	return &c->g;
}

static const sift_grp *or_seek(sift_cur *c, uint32_t target) { return or_seek_lim(c, target, UINT32_MAX); }

static const sift_grp *andnot_seek_lim(sift_cur *c, uint32_t target, uint32_t limit)
{
	if (c->state == 2) return NULL;
	if (c->state == 1 && c->g.gid >= target) return &c->g;
	for (const sift_grp *a; (a = cur_seek_lim(c->op.kid[0], target, limit)); target = a->gid + 1) {
		if (a->gid > limit) return op_stopped(c);
		const sift_grp *b = cur_seek_lim(c->op.kid[1], a->gid, limit);
		if (!b || b->gid != a->gid) {
			c->g = *a;
			c->state = 1;
			return &c->g;
		}
		sift_k->andnot(a, b, &c->g, c->buf);
		if (!pages_empty(c->g.pages)) {
			c->state = 1;
			return &c->g;
		}
	}
	return limit == UINT32_MAX ? ended(c) : op_stopped(c);
}

static const sift_grp *andnot_seek(sift_cur *c, uint32_t target) { return andnot_seek_lim(c, target, UINT32_MAX); }

sift_cur **sift_cur_or_kids(const sift_cur *c, int *k)
{
	if (c->seek != or_seek) return NULL;
	*k = c->op.k;
	return c->op.kid;
}

const sift_grp *sift_seek_eq(sift_cur *c, uint32_t gid)
{
	const sift_grp *g = cur_seek_lim(c, gid, gid);
	return g && g->gid == gid ? g : NULL;
}

static void op_init(sift_cur *c, const sift_grp *(*seek)(sift_cur *, uint32_t), sift_cur **kid, int k, uint8_t *buf)
{
	cur_init(c, seek, buf);
	c->op.kid = kid, c->op.k = k, c->op.hp = NULL, c->op.hlen = 0, c->op.heapified = 0, c->op.est = 0;
}

/* postings an unpositioned cursor can yield at most, to put the rarest kid of an AND first: the operators know it when they are made */
static uint64_t cur_est(const sift_cur *c)
{
	if (c->seek == gr_seek) return c->gr.total;
	if (c->seek == ls_seek) return c->ls.n;
	return c->op.est || c->op.k != 1 ? c->op.est : cur_est(c->op.kid[0]);
}

void sift_cur_and(sift_cur *c, sift_cur **kid, int k, uint8_t *buf)
{
	op_init(c, and_seek, kid, k, buf);
	c->op.est = UINT64_MAX, c->cur_kind = 2;
	for (int i = 0; i < k; i++) {
		uint64_t e = cur_est(kid[i]);
		if (e < c->op.est) c->op.est = e;
	}
	for (int i = 1; i < k; i++) {
		sift_cur *x = kid[i];
		uint64_t e = cur_est(x);
		int lo = 0, hi = i;
		while (lo < hi) {
			int mid = lo + (hi - lo) / 2;
			if (cur_est(kid[mid]) > e) hi = mid;
			else lo = mid + 1;
		}
		memmove(kid + lo + 1, kid + lo, (size_t)(i - lo) * sizeof *kid);
		kid[lo] = x;
	}
}
void sift_cur_or(sift_cur *c, sift_cur **kid, int k, uint8_t *buf)
{
	op_init(c, or_seek, kid, k, buf);
	for (int i = 0; i < k; i++) c->op.est += cur_est(kid[i]);
}
void sift_cur_or_heap(sift_cur *c, sift_cur **hp) { c->op.hp = hp; }
void sift_cur_andnot(sift_cur *c, sift_cur **kid, uint8_t *buf)
{
	op_init(c, andnot_seek, kid, 2, buf);
	c->op.est = cur_est(kid[0]);
}

static uint64_t and_count2(sift_cur **kid)
{
	uint64_t m[4], total = 0;
	for (uint32_t t = 0; and_align(kid, 2, &t, m); t++) total += sift_k->and_count(&kid[0]->g, &kid[1]->g);
	return total;
}

/* exact posting count of an unpositioned cursor: O(1) for sources */
static uint64_t cur_total(sift_cur *c)
{
	if (c->state == 0 && c->seek == gr_seek) return c->gr.total;
	if (c->state == 0 && c->seek == ls_seek) return c->ls.n;
	return UINT64_MAX;
}

uint64_t sift_cur_count(sift_cur *c)
{
	uint64_t total = 0;
	if ((c->seek == and_seek || c->seek == or_seek || c->seek == andnot_seek) && c->op.k == 2) {
		sift_cur **kid = c->op.kid;
		uint64_t na = cur_total(kid[0]), nb = cur_total(kid[1]);
		if (c->seek == and_seek) return and_count2(kid);
		/* |a| + |b| - |a & b| and |a| - |a & b| from stored counts */
		if (na != UINT64_MAX && nb != UINT64_MAX) return (c->seek == or_seek ? na + nb : na) - and_count2(kid);
	}
	for (const sift_grp *g; (g = sift_next(c));) total += sift_grp_count(g);
	return total;
}

size_t sift_tids(sift_cur *c, sift_tid *out)
{
	size_t n = 0;
	for (const sift_grp *g; (g = sift_next(c));) n += sift_k->tids(g, NULL, out + n);
	return n;
}

/* ---- chunk API ---- */

size_t sift_chunk_bound(uint32_t npages) { return 4 + 32 + (size_t)npages * SIFT_MAX_W; }
uint32_t sift_chunk_count(const uint8_t *chunk) { return ld32(chunk) >> 8; }
uint32_t sift_chunk_width(const uint8_t *chunk) { return ld32(chunk) & 0x7f; }

/*
 * NULL when the chunk of len bytes is what its header says, so that the readers below stay inside it and inside their outputs, else what is
 * wrong: a width a page row can hold, the pages and offsets the length covers, pages below 256 and offsets below the width, entries in
 * ascending order. A dense chunk's rows are not counted here (a load per superblock): index_sb ties their bits to the docs of the superblock
 */
const char *sift_chunk_check(const uint8_t *chunk, uint32_t len)
{
	if (len < 4) return "shorter than its header";
	uint32_t h = ld32(chunk), n = h >> 8, w = h & 0x7f;
	if (w < 1 || w > SIFT_MAX_W) return "offset width out of range";
	if (!(h & 0x80)) {
		uint64_t np = 0;
		if (len < 36) return "shorter than its page mask";
		for (int j = 0; j < 4; j++) np += sift_pc64(ld64(chunk + 4 + 8 * j));
		return len < 36 + np * w ? "shorter than the offsets of its pages" : NULL;
	}
	uint32_t es = w <= 32 ? 2 : 4, last_pg = 0, last_o = 0;
	if (4 + (uint64_t)n * es > len) return "shorter than its entries";
	for (uint32_t k = 0; k < n; k++) {
		uint32_t e = es == 2 ? (uint32_t)chunk[4 + 2 * k] | (uint32_t)chunk[4 + 2 * k + 1] << 8 : ld32(chunk + 4 + 4 * k);
		uint32_t pg = es == 2 ? e >> 8 : e >> 16, o = es == 2 ? e & 0xff : e & 0xffff;
		if (pg >= 64 * SIFT_PAGEMASK_WORDS || o >= 8 * w) return "an entry is outside the pages or the offset width";
		if (k && (pg < last_pg || (pg == last_pg && o <= last_o))) return "entries are not ascending";
		last_pg = pg, last_o = o;
	}
	return NULL;
}

/* The bits set in the offset words of a chunk and the highest bit of a page row (at least 1): a pass over the words of every page of a superblock */
SIFT_FMV_DEFINE_VOID(static, om_scan, (const uint64_t *SIFT_RESTRICT om, uint32_t nwords, uint32_t *SIFT_RESTRICT count, uint32_t *SIFT_RESTRICT maxbit),
		(om, nwords, count, maxbit),
{
	uint32_t c = 0, hi = 1;
	for (uint32_t k = 0; k < nwords; k++) {
		uint32_t top = nbits(om[k]) ? (k % 8) * 64 + nbits(om[k]) : 0;
		c += sift_pc64(om[k]);
		hi = hi > top ? hi : top;
	}
	*count = c;
	*maxbit = hi;
})

size_t sift_chunk_encode(const uint64_t pm[4], const uint64_t *om, int ctype, uint8_t *out)
{
	uint32_t np = pages_pc(pm), count, maxbit;
	om_scan(om, np * SIFT_OFFMASK_WORDS, &count, &maxbit);
	uint32_t w = sift_w_for(maxbit), es = w <= 32 ? 2 : 4;
	int array = ctype == SIFT_CT_ARRAY || (ctype == SIFT_CT_AUTO && (size_t)count * es < 32 + (size_t)np * w);
	size_t size = 4 + (array ? (size_t)count * es : 32 + (size_t)np * w);
	if (!out) return size;
	st32(out, count << 8 | w | (array ? 0x80 : 0));
	uint8_t *p = out + 4;
	if (!array) memcpy(p, pm, 32), p += 32;
	for (uint32_t k = 0, j = 0; j < 4; j++)
		for (uint64_t m = pm[j]; m; m &= m - 1, k++) {
			uint32_t pg = j * 64 + (uint32_t)__builtin_ctzll(m);
			if (!array) {
				memcpy(p, om + k * SIFT_OFFMASK_WORDS, w), p += w;
				continue;
			}
			for (uint32_t q = 0; q < SIFT_OFFMASK_WORDS; q++)
				for (uint64_t v = om[k * SIFT_OFFMASK_WORDS + q]; v; v &= v - 1) {
					uint32_t o = q * 64 + (uint32_t)__builtin_ctzll(v);
					if (es == 2) p[0] = (uint8_t)o, p[1] = (uint8_t)pg, p += 2;
					else st32(p, pg << 16 | o), p += 4;
				}
		}
	return size;
}

void sift_chunk_grp(const uint8_t *chunk, uint32_t gid, sift_grp *g, uint8_t *buf)
{
	uint32_t h = ld32(chunk), w = h & 0x7f, n = h >> 8;
	const uint8_t *p = chunk + 4;
	if (!(h & 0x80)) {
		uint64_t pages[4];
		memcpy(pages, p, 32);
		sift_grp_set(g, gid, w, pages, p + 32);
	} else {
		builder b = { { 0 }, 0, 0, UINT32_MAX, w, buf };
		for (uint32_t k = 0; k < n; k++) {
			uint32_t e = w <= 32 ? (uint32_t)p[2 * k] | (uint32_t)p[2 * k + 1] << 8 : ld32(p + 4 * k);
			build_add(&b, w <= 32 ? e >> 8 : e >> 16, w <= 32 ? e & 0xff : e & 0xffff);
		}
		build_flush(&b);
		sift_grp_set(g, gid, w, b.pages, buf);
	}
	g->n = n;
}

void sift_chunk_pagemask(const uint8_t *chunk, uint64_t pm[4])
{
	uint32_t h = ld32(chunk), n = h >> 8, w = h & 0x7f;
	if (!(h & 0x80)) {
		memcpy(pm, chunk + 4, 32);
		return;
	}
	memset(pm, 0, 32);
	for (uint32_t k = 0; k < n; k++) {
		uint32_t pg = w <= 32 ? chunk[4 + 2 * k + 1] : ld32(chunk + 4 + 4 * k) >> 16;
		pm[pg >> 6] |= 1ull << (pg & 63);
	}
}

uint32_t sift_chunk_offsets(const uint8_t *chunk, const uint64_t sel[4], uint64_t *om)
{
	uint32_t h = ld32(chunk), w = h & 0x7f, n = h >> 8, np = 0, last = UINT32_MAX;
	const uint8_t *p = chunk + 4;
	if (!(h & 0x80)) {
		const uint8_t *off = p + 32;
		for (uint32_t r = 0, j = 0; j < 4; j++)
			for (uint64_t m = ld64(p + 8 * j); m; m &= m - 1, r++)
				if (sel[j] & m & -m) {
					memset(om + np * SIFT_OFFMASK_WORDS, 0, SIFT_OFFMASK_WORDS * 8);
					memcpy(om + np++ * SIFT_OFFMASK_WORDS, off + r * w, w);
				}
		return np;
	}
	for (uint32_t k = 0; k < n; k++) {
		uint32_t e = w <= 32 ? (uint32_t)p[2 * k] | (uint32_t)p[2 * k + 1] << 8 : ld32(p + 4 * k);
		uint32_t pg = w <= 32 ? e >> 8 : e >> 16, o = w <= 32 ? e & 0xff : e & 0xffff;
		if (!(sel[pg >> 6] >> (pg & 63) & 1)) continue;
		if (pg != last) memset(om + np++ * SIFT_OFFMASK_WORDS, 0, SIFT_OFFMASK_WORDS * 8), last = pg;
		om[(np - 1) * SIFT_OFFMASK_WORDS + o / 64] |= 1ull << (o & 63);
	}
	return np;
}

uint32_t sift_keylist_decode(const uint8_t *blob, size_t len, sift_tid *out)
{
	const uint8_t *end = blob + len, *p;
	uint64_t n, prev = 0, lim;
	if (len < 3 || sift_blob_kind(blob) != SIFT_LIST || blob[1] > SIFT_LIST_OB_MAX) sift_codec_corrupt("blob header is invalid");
	lim = 1ull << (32 + blob[1]);
	if (!(p = sift_get_varint_n(blob + 2, end, &n)) || n > UINT32_MAX || ((blob[0] >> 4 & SIFT_F_TF) && p++ >= end)) sift_codec_corrupt("LIST header overruns the blob");
	for (uint32_t i = 0; i < n; i += SIFT_LIST_BLOCK) {
		ef_blk b;
		ef_hdr(p, end, lim, prev, blk_cnt((uint32_t)n, i), 1, &b);
		ef_decode(&b, blob[1], out + i);
		p = b.end, prev = b.x0 + b.u - 1;
	}
	return (uint32_t)n;
}

void sift_offmask_and(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t np) { sift_k->vop(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VOP_AND); }
void sift_offmask_or(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t np) { sift_k->vop(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VOP_OR); }
void sift_offmask_andnot(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t np) { sift_k->vop(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VOP_ANDNOT); }
uint64_t sift_offmask_popcount(const uint64_t *a, size_t np) { return sift_k->popcount((const uint8_t *)a, np * SIFT_OFFMASK_WORDS * 8); }
