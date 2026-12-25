/*
 * core/simd_kern_int.h - shared between the per-level column kernel files.
 */
#ifndef SIFT_COL_KERN_INT_H
#define SIFT_COL_KERN_INT_H

#include "col/codec/int.h"
#include "core/simd_kern.h"
#include "bm25/bitmap/kern.h"
#include "bm25/kernels/int.h"

extern const SiftColKernels sift_col_kernels_scalar;
extern const SiftColKernels sift_col_kernels_avx2;
extern const SiftColKernels sift_col_kernels_avx512;
extern const SiftColKernels sift_col_kernels_neon;

#if defined(SIFT_HAVE_NEON)
/* The NEON kernels (kern_neon.c); the NEON table is in kern.c, next to the scalar kernels it keeps for the other slots */
extern uint32 sift_colk_bits_to_idx_neon(const uint64 *bits, uint32 nwords, uint32 base, uint32 *idx);
extern void sift_colk_unpack_neon(const uint8 *src, uint32 bits, uint32 n, uint32 *dst);
extern void sift_colk_lut_u8_neon(const void *a, uint32 n, const uint64 *lutbits, uint64 *bits);
extern void sift_colk_zone_range_neon(const int64 *mn, const int64 *mx, uint32 n, int64 lo, int64 hi, uint64 *keep);
extern void sift_colk_zone_notnull_neon(const uint32 *nnull, const uint32 *nvals, uint32 n, uint64 *keep);
extern void sift_colk_bits_to_flags_neon(const uint64 *bits, uint32 n, uint8 *flags);
extern uint64 sift_colk_bits_and_count_neon(const uint64 *a, const uint64 *b, uint32 nwords);
extern void sift_colk_zone_set_neon(const uint64 (*set)[4], uint32 n, const uint64 *probe, uint64 *keep);
extern void sift_colk_expand_parents_neon(const uint32 *end, uint32 np, uint32 *parent);
extern void sift_colk_anc_match32_neon(const uint32 *a, uint32 n, uint32 base, uint32 c, uint32 bmin, uint32 bmax, uint64 *bits);
extern void sift_colk_anc_match_neon(const int64 *a, uint32 n, uint64 c, uint64 flip, uint64 bmin, uint64 bmax, uint64 *bits);
extern void sift_colk_str_contains_neon(uint64 *out, const char *bytes, const uint32 *off, uint32 n, const char *needle, uint32 m, bool fold);
extern void sift_colk_int_stats_neon(const int64 *a, uint32 n, int64 *mn, int64 *mx, int64 *sum, uint64 *sq);
extern void sift_colk_gather_stats_neon(const int64 *a, const uint32 *idx, uint32 n, int64 *sum, int64 *mn, int64 *mx);
#endif

/* Fully unrolled loop of a constant trip count (a vector step per iteration), whichever compiler builds the file */
#if defined(__clang__)
#else
#endif

/* bits_to_idx: a word with at most this many bits is walked bit by bit, the vector expansion costs more */

/* Words that hold n bits, and the mask of the bits of word w that are below n */
#define SIFT_COLK_WORDS(n)		(((uint32) (n) + 63) / 64)


/*
 * Fills the words of `bits` that hold n bits from word(p, ...), the 64 bits of the 64 elements of type T at p: full words straight from the
 * array, the last partial word from a zero padded copy of its elements (so no read goes past the array), bits past n zero
 */

/* ... and the words up to the padded size zero */

/* Zeroes the words of a bit vector of n bits from word `from` up to its padded size */

/*
 * bits_count of a level is the popcount kernel of the bitmap module's table of the same level (bm25/bitmap/kern.h; AVX2 and AVX-512
 * have vector ones), the scalar bits_and / bits_or / bits_andnot its vop: static wrappers for the table initializers
 */


/* The positions of the set bits of a byte, lane j of row b (0 past the last): the AVX2 and NEON expansion of bits_to_idx */
extern const uint8 sift_colk_lut_pos[256][8];

/* The scalar kernels the AVX2 kernels finish with (the tail of an array) */
extern void sift_colk_unpack_scalar(const uint8 *src, uint32 bits, uint32 n, uint32 *dst);
extern void sift_colk_int_stats_avx2(const int64 *a, uint32 n, int64 *mn, int64 *mx, int64 *sum, uint64 *sq);
extern void sift_colk_int_stats_scalar(const int64 *a, uint32 n, int64 *mn, int64 *mx, int64 *sum, uint64 *sq);
extern void sift_colk_gather_stats_avx2(const int64 *a, const uint32 *idx, uint32 n, int64 *sum, int64 *mn, int64 *mx);
extern void sift_colk_gather_stats_scalar(const int64 *a, const uint32 *idx, uint32 n, int64 *sum, int64 *mn, int64 *mx);
extern void sift_colk_bits_to_flags_scalar(const uint64 *bits, uint32 n, uint8 *flags);
extern void sift_colk_anc_match32_scalar(const uint32 *a, uint32 n, uint32 base, uint32 c, uint32 bmin, uint32 bmax, uint64 *bits);
extern void sift_colk_anc_match_scalar(const int64 *a, uint32 n, uint64 c, uint64 flip, uint64 bmin, uint64 bmax, uint64 *bits);

/* anc_match32 for one offset */

/* anc_match for one key: the specification, and the tail of the vector kernels */

extern void sift_colk_int_stats_tail(const int64 *a, uint32 i, uint32 n, int64 *mn, int64 *mx, int64 *sum, uint64 *sq);
extern void sift_colk_gather_stats_tail(const int64 *a, const uint32 *idx, uint32 k, uint32 n, int64 *sum, int64 *mn, int64 *mx);

#endif							/* SIFT_COL_KERN_INT_H */
