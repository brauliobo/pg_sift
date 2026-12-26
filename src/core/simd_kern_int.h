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

/* bits_to_idx: a word with at most this many bits is walked bit by bit, the vector expansion costs more */

/* Words that hold n bits, and the mask of the bits of word w that are below n */
#define SIFT_COLK_WORDS(n)		(((uint32) (n) + 63) / 64)

/*
 * Fills the words of `bits` that hold n bits from word(p, ...), the 64 bits of the 64 elements of type T at p: full words straight from the
 * array, the last partial word from a zero padded copy of its elements (so no read goes past the array), bits past n zero
 */

/* ... and the words up to the padded size zero */

/* Zeroes the words of a bit vector of n bits from word `from` up to its padded size */

#endif							/* SIFT_COL_KERN_INT_H */
