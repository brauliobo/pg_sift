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

/* The scalar kernels the NEON table keeps for the slots it has no kernel for (expand and vm_allvisible are above) */
extern void sift_kern_ub_accum(float4 *ub, const uint8 *bounds, float4 w, int n);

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

#endif							/* SIFT_KERNELS_INT_H */
