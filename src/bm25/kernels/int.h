/*
 * bm25/kernels/int.h - shared between the per-level kernel files.
 */
#ifndef SIFT_KERNELS_INT_H
#define SIFT_KERNELS_INT_H

#include "bm25/kernels/kernels.h"

extern const SiftKernels sift_kernels_scalar;
extern const SiftKernels sift_kernels_avx2;
extern const SiftKernels sift_kernels_avx2_nopdep;	/* microcoded PDEP/PEXT */
extern const SiftKernels sift_kernels_avx512;
extern const SiftKernels sift_kernels_neon;

/* Row k: for each set bit of k, its rank among the set bits; 0x80 (PSHUFB and TBL zero) if clear */
extern const uint8 sift_kern_lut_expand[256][8];

/* The scalar kernels the NEON table keeps for the slots it has no kernel for (expand and vm_allvisible are above) */
extern void sift_kern_ub_accum(float4 *ub, const uint8 *bounds, float4 w, int n);

/* 256 rows of a table of 8 bytes, row m from F(m, lane) */
#define R4(F, m)	F(m), F(m + 1), F(m + 2), F(m + 3)
#define BELOW(m, j)	__builtin_popcount((m) & ((1 << (j)) - 1))

#define SIFT_KERN_WORDS(npages)	((npages) * SIFT_OFFMASK_WORDS)

/* tf of an escape byte, saturating so corrupt bytes never yield tf 0 */

static inline uint64
sift_kern_ld64(const void *p)
{
	uint64		x;

	memcpy(&x, p, sizeof(x));
	return x;
}

/* 64 bits of a bit stream starting at bit pos; reads 9 bytes */

/* Bits [pos, pos + n) of a word array, n <= 64; reads the next word only if needed */

#endif							/* SIFT_KERNELS_INT_H */
