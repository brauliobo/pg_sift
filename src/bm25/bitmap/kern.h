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

SIFT_INLINE uint64_t
sift_ld8(const uint8_t *p)
{
	uint64_t x;
	memcpy(&x, p, 8);
	return x;
}
/* up to 8 bytes below end, the rest zero */
SIFT_INLINE uint64_t ld_upto8(const uint8_t *p, const uint8_t *end)
{
	uint64_t x = 0;
	if (end - p >= 8)
		return sift_ld8(p);
	memcpy(&x, p, (size_t)(end - p));
	return x;
}

SIFT_INLINE void sift_st8(uint8_t *p, uint64_t x) { memcpy(p, &x, 8); }

/* load/store a narrow (1, 2, 4, 8 byte) offset bitmap */

SIFT_INLINE void sift_stn(uint8_t *p, uint32_t w, uint64_t x)
{
	uint16_t h = (uint16_t)x;
	uint32_t s = (uint32_t)x;
	switch (w) {
		case 1:
			*p = (uint8_t) x;
			break;
		case 2:
			memcpy(p, &h, 2);
			break;
		case 4:
			memcpy(p, &s, 4);
			break;
		default:
			sift_st8(p, x);
	}
}

/* 64-bit word q of a bitmap of w bytes, zero past its end or when p is NULL */

/* portable wide-bitmap primitives (w >= 16, multiple of 8) */


/* pack cnt low bits (each l bits, l <= 40) from lo_buf into lows using a 64-bit accumulator */


#endif

#ifdef SIFT_KERN_TMPL


#ifndef SIFT_KERN_CUSTOM_ENCODE


#endif

#ifndef SIFT_KERN_CUSTOM_OM_SCAN
#endif


#endif
