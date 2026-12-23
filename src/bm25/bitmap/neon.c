/*
 * AArch64 Advanced SIMD bitmap kernels: the generic template, and the population count of 64 bytes and more with CNT. tools/codec builds this file
 * without the server's headers: it tests the target as bitmap.c does and does not include core/neon.h.
 */
#if defined(__aarch64__) && defined(__ARM_NEON)
#include <arm_neon.h>

#define KFN(x) x##_neon
#define and_wide_neon sift_and_wide_gen
#define or_wide_neon sift_or_wide_gen
#define andnot_wide_neon sift_andnot_wide_gen
#define cnt_wide_neon sift_cnt_wide_gen
#include "bm25/bitmap/kern.h"

#define SIFT_KERN_CUSTOM_ENCODE
#define SIFT_KERN_TMPL
#include "bm25/bitmap/kern.h"

/* CNT per byte; four registers are added as bytes (at most 32 a lane) before they are widened, and the 16 bit lanes are flushed in time */
static uint64_t popcount_neon_cnt(const uint8_t *p, size_t n)
{
	uint64x2_t acc = vdupq_n_u64(0);
	size_t i = 0;

	while (i + 64 <= n) {
		uint16x8_t a16 = vdupq_n_u16(0);

		/* a 16 bit lane takes at most 2 * 32 a step: 1000 steps stay below 65536 */
		for (size_t e = i + 64 * 1000 < n ? i + 64 * 1000 : n; i + 64 <= e; i += 64) {
			uint8x16_t c = vaddq_u8(vaddq_u8(vcntq_u8(vld1q_u8(p + i)), vcntq_u8(vld1q_u8(p + i + 16))),
						vaddq_u8(vcntq_u8(vld1q_u8(p + i + 32)), vcntq_u8(vld1q_u8(p + i + 48))));

			a16 = vpadalq_u8(a16, c);
		}
		acc = vpadalq_u32(acc, vpaddlq_u16(a16));
	}
	return vaddvq_u64(acc) + popcount_neon(p + i, n - i);
}

static uint64_t popcount_neon_dispatch(const uint8_t *p, size_t n) { return n >= 64 ? popcount_neon_cnt(p, n) : popcount_neon(p, n); }

static uint32_t tids_below_v(const sift_tid *t, uint32_t n, uint64_t lim)
{
	const uint64x2_t vlim = vdupq_n_u64(lim);
	uint64x2_t acc = vdupq_n_u64(0);
	uint32_t j = 0;
	for (; j + 2 <= n; j += 2)
		acc = vsubq_u64(acc, vcltq_u64(vld1q_u64(t + j), vlim));
	uint32_t c = (uint32_t)vaddvq_u64(acc);
	for (; j < n; j++) c += t[j] < lim;
	return c;
}

static uint32_t max_off_v(const sift_tid *t, uint32_t n)
{
	const uint64x2_t mask = vdupq_n_u64(0xffff);
	uint32x4_t vmax = vdupq_n_u32(1);
	uint32_t i = 0;
	for (; i + 2 <= n; i += 2)
		vmax = vmaxq_u32(vmax, vreinterpretq_u32_u64(vandq_u64(vld1q_u64(t + i), mask)));
	uint32_t m = vmaxvq_u32(vmax);
	for (; i < n; i++) {
		uint32_t o = SIFT_OFF(t[i]);
		if (o > m) m = o;
	}
	return m;
}

static void grp_scan_v(const sift_tid *t, uint32_t n, uint32_t gid, uint32_t *cnt, uint32_t *npages, uint32_t *maxoff)
{
	const uint64x2_t vgid = vdupq_n_u64(gid);
	const uint64x2_t m_off = vdupq_n_u64(0xffff);
	const uint64x2_t m_pg = vdupq_n_u64(SIFT_GROUP_PAGES - 1);
	uint32x4_t vmax = vdupq_n_u32(0);
	uint64x2_t prev_pg = vdupq_n_u64(~0ull);
	uint32_t j = 0, np = 0;
	for (; j + 2 <= n; j += 2) {
		uint64x2_t v = vld1q_u64(t + j);
		uint64x2_t eqg = vceqq_u64(vshrq_n_u64(v, 16 + SIFT_GROUP_SHIFT), vgid);
		if (vminvq_u32(vreinterpretq_u32_u64(eqg)) == 0) break;
		vmax = vmaxq_u32(vmax, vreinterpretq_u32_u64(vandq_u64(v, m_off)));
		uint64x2_t pg = vandq_u64(vshrq_n_u64(v, 16), m_pg);
		uint64x2_t shifted = vextq_u64(prev_pg, pg, 1);
		uint64x2_t eqp = vceqq_u64(pg, shifted);
		np += (uint32_t)(2 - (uint64_t)(-(int64_t)vaddvq_u64(eqp)));
		prev_pg = pg;
	}
	uint32_t mo = vmaxvq_u32(vmax);
	uint32_t last = j > 0 ? (uint32_t)vgetq_lane_u64(prev_pg, 1) : UINT32_MAX;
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
	const uint64x2_t m_off = vdupq_n_u64(0xffff);
	const uint64x2_t one = vdupq_n_u64(1);
	const uint64x2_t vx0 = vdupq_n_u64(x0);
	const uint64x2_t vmask = vdupq_n_u64((1ull << l) - 1);
	const int64x2_t vob = vdupq_n_s64((int64_t)ob);
	const int64x2_t vneg_l = vdupq_n_s64(-(int64_t)l);
	const uint64_t k01[2] = { 0, 1 };
	uint64x2_t vk = vld1q_u64(k01);
	const uint64x2_t v2 = vdupq_n_u64(2);
	uint32_t k = 0;
	for (; k + 2 <= cnt; k += 2) {
		uint64x2_t tv = vld1q_u64(t + k);
		uint64x2_t blk = vshlq_u64(vshrq_n_u64(tv, 16), vob);
		uint64x2_t off = vsubq_u64(vandq_u64(tv, m_off), one);
		uint64x2_t v = vsubq_u64(vorrq_u64(blk, off), vx0);
		if (l) vst1q_u64(lo_buf + k, vandq_u64(v, vmask));
		vst1q_u64(hi_buf + k, vaddq_u64(vshlq_u64(v, vneg_l), vk));
		vk = vaddq_u64(vk, v2);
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

static void postw_stats_v(const uint8_t *bound, const uint8_t *tf, uint32_t n, uint8_t *max_bound, uint32_t *nnib, uint32_t *nesc)
{
	const uint8x16_t v1 = vdupq_n_u8(1), v17 = vdupq_n_u8(17);
	uint8x16_t vmax = vdupq_n_u8(*max_bound);
	uint32_t nb = 0, ne = 0, i = 0;
	for (; i + 16 <= n; i += 16) {
		uint8x16_t vt = vld1q_u8(tf + i);
		vmax = vmaxq_u8(vmax, vld1q_u8(bound + i));
		nb += (uint32_t)vaddvq_u8(vshrq_n_u8(vcgtq_u8(vt, v1), 7));
		ne += (uint32_t)vaddvq_u8(vshrq_n_u8(vcgeq_u8(vt, v17), 7));
	}
	*max_bound = vmaxvq_u8(vmax);
	*nnib += nb;
	*nesc += ne;
	if (i < n) sift_postw_stats_tail(bound + i, tf + i, n - i, max_bound, nnib, nesc);
}

static void bmw_minmax_v(const uint8_t *tf, const uint16_t *dl, uint32_t n, int dl_unknown, uint8_t *max_tf, uint16_t *min_dl)
{
	uint8x16_t vmtf = vdupq_n_u8(0);
	uint32_t i = 0;
	for (; i + 16 <= n; i += 16) vmtf = vmaxq_u8(vmtf, vld1q_u8(tf + i));
	uint8_t mtf = vmaxvq_u8(vmtf);
	for (; i < n; i++) if (tf[i] > mtf) mtf = tf[i];
	*max_tf = mtf;
	if (dl_unknown) { *min_dl = 0; return; }
	uint16x8_t vmdl = vdupq_n_u16(UINT16_MAX);
	for (i = 0; i + 8 <= n; i += 8) vmdl = vminq_u16(vmdl, vld1q_u16(dl + i));
	uint16_t mdl = vminvq_u16(vmdl);
	for (; i < n; i++) if (dl[i] < mdl) mdl = dl[i];
	*min_dl = mdl;
}

const sift_kernels sift_kern_neon = { popcount_neon_dispatch, and2_neon, or2_neon, andnot_neon, and_count_neon,
				      count_mask_neon, tids_neon, ranks_neon, vop_neon, ef_rank_neon,
				      tids_below_v, max_off_v, grp_scan_v, ef_pack_v, om_scan_neon,
				      postw_stats_v, bmw_minmax_v };
#endif
