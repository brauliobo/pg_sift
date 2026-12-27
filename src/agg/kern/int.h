/*
 * agg/kern/int.h - shared between the per-level implementations of the 2048-row operators.
 */
#ifndef SIFT_AGGKERN_INT_H
#define SIFT_AGGKERN_INT_H

#include "agg/kern/kern.h"
#include "core/popcount.h"

extern const SiftAggKernels sift_aggkern_avx512;
/* the AVX-512 table with the grouped slots by VPCONFLICTD (agg/kern/int.h): not the table of the level, for tests and for a core whose scatter is fast */
extern const SiftAggKernels sift_aggkern_avx512_conflict;
extern const SiftAggKernels sift_aggkern_neon;
/* the NEON table with the vector kernels of the slots that the table of the level leaves scalar (agg/kern/neon.h): for tests and for a core where they win */
extern const SiftAggKernels sift_aggkern_neon_vector;

/* The slots of the granule bitmap, the dictionary pair and the Bloom filter: one file defines them for every level (agg/kern/sbbf.c) */
#define AK_ADDED_SLOTS(X) \
	X(mask_and_gran) X(dict_pair_gid) X(sbbf_probe_any) X(sbbf_probe_all) X(sbbf_probe_vec_hash) X(sbbf_probe_vec_i64)

/* Every slot of the table, in the order of the header */
#define AK_SLOTS(X) \
	X(mask_andn_del) X(mask_and) X(mask_to_sel16) X(key_present_apply) \
	X(cmp_i32) X(cmp_i64) X(cmp_f64) X(cmp_i128) X(cmp2_i32) X(cmp2_i64) X(cmp2_f64) X(lut_u32) X(in_set_i64) X(cmp_strview_eq) \
	X(stream_run_ne_i64) \
	X(hash_i32) X(hash_i64) X(hash_i128) X(hash_strview) \
	X(sum_i32) X(sum_i64_checked) X(sum_i64_to_i128) X(sum_i128) X(sum_f64_fast) \
	X(minmax_i32) X(minmax_i64) X(minmax_i128) X(minmax_f64) \
	X(count_gid) X(sum_gid_i32) X(sum_gid_i64) X(sum_gid_i64_to_i128) X(sum_gid_i128) X(sum_gid_f64_fast) X(minmax_gid_i64) \
	X(minmax_gid_f64) X(lin_i64) X(mulw_i64) \
	AK_ADDED_SLOTS(X)

/* The scalar function of every slot (agg/kern/kern.c, agg/kern/cmp.c) */
#define AK_DECLARE(s)	extern __typeof__(*((SiftAggKernels *) 0)->s) ak_##s##_scalar;
AK_SLOTS(AK_DECLARE)

/* The slots that the AVX2 and AVX-512 levels share with the scalar one: one body compiled for each ISA (agg/kern/kern.c, test/unit/core/simd_dispatch.c) */
#define AK_FMV_SLOTS(X) X(lin_i64) X(mulw_i64)
#define AK_DECLARE_FMV(s)	extern __typeof__(*((SiftAggKernels *) 0)->s) ak_##s;
AK_FMV_SLOTS(AK_DECLARE_FMV)

/* The function of a slot of a level whose files other than the table's define it: ak_<slot>_<level> */
#define AK_DECLARE_AT(s, lvl)	extern __typeof__(*((SiftAggKernels *) 0)->s) ak_##s##_##lvl;

/* The added slots of the vector levels, defined for all of them in agg/kern/sbbf.c */
#define AK_DECLARE_ADDED(s)	AK_DECLARE_AT(s, avx2) AK_DECLARE_AT(s, avx512) AK_DECLARE_AT(s, neon)
AK_ADDED_SLOTS(AK_DECLARE_ADDED)

typedef unsigned __int128 ak_u128;

#define AK_LOW(k)		((UINT64CONST(1) << (k)) - 1)
#define AK_NW(n)		(((n) + 63) >> 6)
/* The valid bits of the last word of an n-bit bitmap */
#define AK_TAIL(n)		(((n) & 63) ? AK_LOW((n) & 63) : ~UINT64CONST(0))

static inline ak_u128
ak_u128_of(SiftI128 x)
{
	return ((ak_u128) (uint64) x.hi << 64) | x.lo;
}

static inline SiftI128
ak_i128_of(ak_u128 x)
{
	SiftI128	r = {(uint64) x, (int64) (uint64) (x >> 64)};

	return r;
}

static inline double
ak_canon_nan(double x)
{
	return x != x ? __builtin_nan("") : x;
}

/* The fixed reduction tree of the eight accumulators of sum_f64_fast */
static inline double
ak_f64_tree(const double a[8], double init)
{
	return ak_canon_nan(init + (((a[0] + a[1]) + (a[2] + a[3])) + ((a[4] + a[5]) + (a[6] + a[7]))));
}

#if defined(__x86_64__)

#include <immintrin.h>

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

#endif							/* SIFT_AGGKERN_INT_H */
