/*
 * agg/kern/avx512.h - what the AVX-512 files of the 2048-row operators share (agg/kern/avx512*.c): the load and store shorthands, the
 * hash step with VPMULLQ, the loads of eight rows through a selection vector (a gather), the float8 key of eight doubles, and the
 * 128-bit order on mask registers. The grouped accumulation is a gather, an add and a scatter of eight cells, which is exact only when
 * the eight groups differ: VPCONFLICTD says so, and a window with a repeated group runs its rows in order (agg/kern/avx512_fold.c).
 */
#ifndef SIFT_AGGKERN_AVX512_H
#define SIFT_AGGKERN_AVX512_H

#include "agg/kern/int.h"
#include "core/simd_isa.h"

#if defined(__x86_64__)

#include <immintrin.h>

#define F5 static SIFT_TARGET_AVX512

/* The indexes sel[i..i+8) as 32-bit lanes */

/* Four int64 of the active rows s[0..4) (a gather is slower than loads on the cores that have it microcoded) */

/* Eight int64 of the active rows i..i+8 */

/* Eight int32 of the active rows i..i+8, widened */

/* Four 16 byte values of the active rows s[0..4) as one register */

/* The low and the high halves of eight 16 byte values of the active rows i..i+8 */

/* The float8 key (ak_f8_key) of eight doubles: -0.0 as 0, every NaN the quiet NaN, then the low 63 bits flipped for a negative number */

/* Eight doubles with every NaN the quiet NaN (ak_canon_nan) */

/* The slots of the level that its other files define (declared for them and for the table) */
#define AK_OTHER_AVX512(X) \
	X(cmp_i32) X(cmp_i64) X(cmp_f64) X(cmp_i128) X(cmp2_i32) X(cmp2_i64) X(cmp2_f64) X(lut_u32) X(in_set_i64) X(cmp_strview_eq) \
	X(stream_run_ne_i64) X(minmax_i32) X(minmax_i64) X(minmax_i128) X(minmax_f64)
/*
 * The grouped slots by VPCONFLICTD, gather and scatter (agg/kern/avx512_fold.c). They are exact, and not the slots of the table of the level: on the
 * AMD cores measured (Zen 5) a gather and a scatter of eight cells cost more than eight loop iterations, 1.5 to 3 times, so the table of the level has
 * the loop of agg/kern/gid.h and these are the table sift_aggkern_avx512_conflict, for a core whose scatter is fast.
 */
#define AK_CONFLICT_AVX512(X) \
	X(count_gid) X(sum_gid_i32) X(sum_gid_i64) X(sum_gid_i64_to_i128) X(sum_gid_i128) X(sum_gid_f64_fast) X(minmax_gid_i64) X(minmax_gid_f64)
#define AK_DECL5(s)	AK_DECLARE_AT(s, avx512)
AK_OTHER_AVX512(AK_DECL5)
AK_CONFLICT_AVX512(AK_DECL5)

#endif							/* __x86_64__ */

#endif							/* SIFT_AGGKERN_AVX512_H */
