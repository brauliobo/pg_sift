#ifndef SIFT_COL_KERN_H
#define SIFT_COL_KERN_H
#include "core/sift.h"
#include "core/cpu.h"
#define SIFT_COL_PAD			64
#define SIFT_COL_SELWORDS		8	/* bit vectors are padded to 512 bits */
#define SIFT_COL_IDXPAD			16	/* entries of room bits_to_idx needs after the last position it returns */
#define SIFT_COL_NWORDS(n)		((((uint64) (n) + 511) / 512) * SIFT_COL_SELWORDS)
static inline bool
sift_col_bit_test(const uint64 *bits, uint32 i)
{
	return bits != NULL && ((bits[i >> 6] >> (i & 63)) & 1) != 0;
}
static inline void
sift_col_bit_clear(uint64 *bits, uint32 i)
{
	bits[i >> 6] &= ~(UINT64CONST(1) << (i & 63));
}
#define SIFT_COLW_8				0
#define SIFT_COLW_16			1
#define SIFT_COLW_32			2
#define SIFT_COLW_64			3
typedef struct SiftColKernels
{
	void		(*range[4]) (const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
	void		(*lut[3]) (const void *a, uint32 n, const uint64 *lutbits, uint64 *bits);
	void		(*bits_and) (uint64 *dst, const uint64 *src, uint32 nwords);
	void		(*bits_or) (uint64 *dst, const uint64 *src, uint32 nwords);
	void		(*bits_andnot) (uint64 *dst, const uint64 *src, uint32 nwords);
	uint64		(*bits_count) (const uint64 *a, uint32 nwords);
	uint64		(*bits_and_count) (const uint64 *a, const uint64 *b, uint32 nwords);
	uint32		(*bits_to_idx) (const uint64 *bits, uint32 nwords, uint32 base, uint32 *idx);
	void		(*zone_range) (const int64 *mn, const int64 *mx, uint32 n, int64 lo, int64 hi, uint64 *keep);
	void		(*zone_set) (const uint64 (*set)[4], uint32 n, const uint64 *probe, uint64 *keep);
	void		(*zone_notnull) (const uint32 *nnull, const uint32 *nvals, uint32 n, uint64 *keep);
	void		(*unpack) (const uint8 *src, uint32 bits, uint32 n, uint32 *dst);
	void		(*for_i64[4]) (const void *a, uint32 n, int64 base, int64 *dst);
	void		(*for_i64_sel[4]) (const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
	void		(*gather_u32) (const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst);
	void		(*int_stats) (const int64 *a, uint32 n, int64 *mn, int64 *mx, int64 *sum, uint64 *sq);
	void		(*gather_stats) (const int64 *a, const uint32 *idx, uint32 n, int64 *sum, int64 *mn, int64 *mx);
	void		(*f8_from_keys) (int64 *a, uint32 n);
	void		(*bits_to_flags) (const uint64 *bits, uint32 n, uint8 *flags);
	void		(*expand_parents) (const uint32 *end, uint32 np, uint32 *parent);
	void		(*str_contains) (uint64 *out, const char *bytes, const uint32 *off, uint32 n, const char *needle, uint32 m, bool fold);
	/*
	 * The nodes on the way to a network (col/shape.c): bit i of bits (SIFT_COLK_WORDS(n) words written, the bits past n zero) = a[i] is a node of that chain. With
	 * x = a[i] ^ flip and b = x & -x (the lowest set bit, the size of the block), a[i] is in the chain when bmin <= b <= bmax and x == 2 * (c & -b) + b, that is
	 * the node of the block of size b that holds the address c.
	 */
	void		(*anc_match) (const int64 *a, uint32 n, uint64 c, uint64 flip, uint64 bmin, uint64 bmax, uint64 *bits);
	void		(*anc_match32) (const uint32 *a, uint32 n, uint32 base, uint32 c, uint32 bmin, uint32 bmax, uint64 *bits);
} SiftColKernels;
extern PGDLLIMPORT const SiftColKernels *sift_colk;
extern const SiftColKernels *sift_col_kernels_for(SiftSimdLevel level);
extern void sift_col_kernels_init(void);
#endif							/* SIFT_COL_KERN_H */
