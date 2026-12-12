/*
 * agg/kern/int.h - shared between the per-level implementations of the 2048-row operators.
 */
#ifndef SIFT_AGGKERN_INT_H
#define SIFT_AGGKERN_INT_H

#include "agg/kern/kern.h"
#include "agg/scalar.h"
#include "core/popcount.h"

extern const SiftAggKernels sift_aggkern_avx2;
extern const SiftAggKernels sift_aggkern_avx512;
/* the AVX-512 table with the grouped slots by VPCONFLICTD (agg/kern/avx512.h): not the table of the level, for tests and for a core whose scatter is fast */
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

/* The slots that the AVX2 and AVX-512 levels share with the scalar one: one body compiled for each ISA (agg/kern/kern.c, core/fmv.h) */
#define AK_FMV_SLOTS(X) X(lin_i64) X(mulw_i64)
#define AK_DECLARE_FMV(s)	extern __typeof__(*((SiftAggKernels *) 0)->s) ak_##s;
AK_FMV_SLOTS(AK_DECLARE_FMV)
#define AK_INIT_FMV(s)	.s = ak_##s,

/* The function of a slot of a level whose files other than the table's define it: ak_<slot>_<level> */
#define AK_DECLARE_AT(s, lvl)	extern __typeof__(*((SiftAggKernels *) 0)->s) ak_##s##_##lvl;
#define AK_INIT_AT(s, lvl)	.s = ak_##s##_##lvl,

/* The added slots of the vector levels, defined for all of them in agg/kern/sbbf.c */
#define AK_DECLARE_ADDED(s)	AK_DECLARE_AT(s, avx2) AK_DECLARE_AT(s, avx512) AK_DECLARE_AT(s, neon)
AK_ADDED_SLOTS(AK_DECLARE_ADDED)

typedef unsigned __int128 ak_u128;

#define AK_LOW(k)		((UINT64CONST(1) << (k)) - 1)
#define AK_NW(n)		(((n) + 63) >> 6)
/* The valid bits of the last word of an n-bit bitmap */
#define AK_TAIL(n)		(((n) & 63) ? AK_LOW((n) & 63) : ~UINT64CONST(0))
#define AK_ROWBIT(mask, i)	(((mask)[(i) >> 6] >> ((i) & 63)) & 1)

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

/* The exact sum of the lanes of the carry-free split of int64 values (agk6 sum_i64_to_i128): a = the sum of the low 32 bits, b = of the high 32 bits (unsigned), c = the number of negative values */
static inline ak_u128
ak_split_total(uint64 a, uint64 b, uint64 c)
{
	return (ak_u128) a + ((ak_u128) b << 32) - ((ak_u128) c << 64);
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

/* The checked int64 sum from the exact one */
static inline bool
ak_fits_i64(SiftI128 s, int64 *out)
{
	if (s.hi != ((int64) s.lo >> 63))
		return false;
	*out = (int64) s.lo;
	return true;
}

/* The row of the i-th active row */
#define ROW_OF_SEL(sel, i)	((sel) ? (sel)[i] : (i))

#define AK_THREE(a, b)		((a) < (b) ? -1 : (a) > (b))

/* The words of n bits: BITS the bits of the W rows from row j, ROW the bit of row j of the tail */
#define AK_PRED_BITS(out, n, W, BITS, ROW) \
	do { \
		const int nw_ = AK_NW(n); \
		for (int w_ = 0; w_ < nw_; w_++) \
		{ \
			const int base_ = w_ * 64, end_ = Min(base_ + 64, (int) (n)); \
			uint64 word_ = 0; \
			int j = base_; \
			for (; j + (W) <= end_; j += (W)) \
				word_ |= (uint64) (BITS) << (j - base_); \
			for (; j < end_; j++) \
				word_ |= (uint64) (ROW) << (j - base_); \
			(out)[w_] = word_; \
		} \
	} while (0)

#define AK_CMP_ARGS(o)		out, v, n, o, c
#define AK_CMP2_ARGS(o)		out, a, b, n, o
#define AK_DEF_CMP(attr, name, suffix, ARGS, CALLARGS) \
attr void \
ak_##name##_##suffix ARGS \
{ \
	switch (op) \
	{ \
		case SCMP_EQ: name##_k(CALLARGS(SCMP_EQ)); return; \
		case SCMP_NE: name##_k(CALLARGS(SCMP_NE)); return; \
		case SCMP_LT: name##_k(CALLARGS(SCMP_LT)); return; \
		case SCMP_LE: name##_k(CALLARGS(SCMP_LE)); return; \
		case SCMP_GT: name##_k(CALLARGS(SCMP_GT)); return; \
		case SCMP_GE: name##_k(CALLARGS(SCMP_GE)); return; \
	} \
}

#define AK_HASH_STEP(h, x, mix)	sift_aggk_hash1((mix) ? (((h) << 5) | ((h) >> 59)) ^ (x) : (x))

/* The hash of rows from .. n-1 of 128-bit keys, the low half then the high: the rows after the vector lanes, or all of them */
static inline void
ak_hash_i128_rows(uint64 *h, const SiftI128 *v, const uint16 *sel, int from, uint16 n, bool mix)
{
	for (int i = from; i < n; i++)
	{
		const SiftI128 *x = &v[ROW_OF_SEL(sel, i)];

		h[i] = AK_HASH_STEP(AK_HASH_STEP(h[i], x->lo, mix), (uint64) x->hi, true);
	}
}

/* The indexes of the set bits of a byte, 8 bytes a row, for the selection vector of the vector levels */
extern const uint8 ak_byte_idx[256][8];

/* ---- the float8 order: an int64 key whose signed order is it (-0.0 is +0.0, every NaN the canonical quiet NaN, which is above +Infinity) ---- */

#define AK_F8_NAN_BITS		UINT64CONST(0x7FF8000000000000)
#define AK_F8_FLIP			INT64_MAX

static inline int64
ak_f8_key(double x)
{
	uint64		b;

	if (x != x)
		b = AK_F8_NAN_BITS;
	else if (x == 0)
		b = 0;
	else
		memcpy(&b, &x, 8);
	return (int64) b ^ (((int64) b >> 63) & AK_F8_FLIP);
}

static inline double
ak_f8_of_key(int64 k)
{
	uint64		b = (uint64) (k ^ ((k >> 63) & AK_F8_FLIP));
	double		d;

	memcpy(&d, &b, 8);
	return d;
}

/* ---- predicates ---- */

static inline bool
ak_op_holds(SiftCmpOp op, int c)
{
	switch (op)
	{
		case SCMP_EQ:
			return c == 0;
		case SCMP_NE:
			return c != 0;
		case SCMP_LT:
			return c < 0;
		case SCMP_LE:
			return c <= 0;
		case SCMP_GT:
			return c > 0;
		default:
			return c >= 0;
	}
}

/* The bits where op holds from the bits where a < b and a == b (full: the bits that exist) */
static inline uint64
ak_cmp_sel(SiftCmpOp op, uint64 lt, uint64 eq, uint64 full)
{
	switch (op)
	{
		case SCMP_EQ:
			return eq;
		case SCMP_NE:
			return ~eq & full;
		case SCMP_LT:
			return lt;
		case SCMP_LE:
			return lt | eq;
		case SCMP_GT:
			return ~(lt | eq) & full;
		default:
			return ~lt & full;
	}
}

/* Row i of the bitmap valid (NULL: every row) */
static inline bool
ak_valid_at(const uint64 *valid, int i)
{
	return valid == NULL || ((valid[i >> 6] >> (i & 63)) & 1);
}

/* The bits of the four rows from j (a multiple of 4) of the bitmap valid (NULL: every row) */
static inline uint32
valid4(const uint64 *valid, int j)
{
	return valid == NULL ? 15 : (uint32) (valid[j >> 6] >> (j & 63)) & 15;
}

/* The views are equal: the same length and bytes. Their first 8 bytes (length, prefix) tell most pairs apart without a dereference */
static inline bool
ak_sv_eq(const SiftStrView *a, const SiftStrView *b)
{
	uint64		ha,
				hb;

	memcpy(&ha, a, 8);
	memcpy(&hb, b, 8);
	if (ha != hb)
		return false;
	if (a->len <= 12)
		return a->u.offset == b->u.offset;
	return memcmp(a->u.ptr + 4, b->u.ptr + 4, a->len - 4) == 0;
}

static inline void
ak_sv_halves(const SiftStrView *v, uint64 *hdr, uint64 *tail)
{
	memcpy(hdr, v, 8);
	memcpy(tail, (const char *) v + 8, 8);
}

/* The hash of a view, the specification of hash_strview */
static inline uint64
ak_sv_hash(uint64 h, const SiftStrView *v, bool mix)
{
	uint64		hdr,
				tail;

	ak_sv_halves(v, &hdr, &tail);
	if (v->len > 12)
		return AK_HASH_STEP(h, sift_aggk_hash_bytes(v->u.ptr, v->len), mix);
	return AK_HASH_STEP(AK_HASH_STEP(h, hdr, mix), tail, true);
}

/* Four views from an 8x64-bit equality mask e (2 lanes per view): equal halves say it, only >12B views compare bytes */
static inline uint64
ak_sv_mask4(uint32 e, const SiftStrView *v, bool tlong, const SiftStrView *target, uint32 vb)
{
	if (!tlong)
	{
		const uint32 both = e & (e >> 1);

		return ((both & 1) | ((both >> 1) & 2) | ((both >> 2) & 4) | ((both >> 3) & 8)) & vb;
	}
	return ((e & 1) && (vb & 1) && ak_sv_eq(&v[0], target)) | ((uint64) ((e & 4) && (vb & 2) && ak_sv_eq(&v[1], target)) << 1) |
		((uint64) ((e & 16) && (vb & 4) && ak_sv_eq(&v[2], target)) << 2) | ((uint64) ((e & 64) && (vb & 8) && ak_sv_eq(&v[3], target)) << 3);
}

static inline void
ak_stream_run_finish(uint64 *out, const uint64 *valid, uint16 n)
{
	const int	nw = AK_NW(n);

	if (valid)
		for (int w = 0; w < nw; w++)
		{
			const uint64 vw = valid[w],
						prev = (vw << 1) | (w ? valid[w - 1] >> 63 : 0);

			out[w] = ((vw ^ prev) | (vw & out[w])) & (w == nw - 1 ? AK_TAIL(n) : ~UINT64CONST(0));
		}
	if (nw)
		out[0] |= 1;
}

/* The rows [lo, n) of the bitmap with any bit set (a reduction found nothing when none) */
static inline bool
ak_any_row(const uint64 *mask, uint16 n)
{
	const int	nw = AK_NW(n);

	if (!mask)
		return n > 0;
	for (int w = 0; w < nw; w++)
		if (mask[w] & (w == nw - 1 ? AK_TAIL(n) : ~UINT64CONST(0)))
			return true;
	return false;
}

/* dst = a & b (a & ~b when andn), and c when not NULL, over the words [w, AK_NW(n)) of n bits (after the vector lanes): pc plus the bits set */
static inline uint32
ak_mask_rest(uint64 *dst, const uint64 *a, const uint64 *b, const uint64 *c, int w, uint16 n, bool andn, uint32 pc)
{
	const int	nw = AK_NW(n);

	for (; w < nw; w++)
	{
		dst[w] = a[w] & (andn ? ~b[w] : b[w]) & (c ? c[w] : ~UINT64CONST(0)) & (w == nw - 1 ? AK_TAIL(n) : ~UINT64CONST(0));
		pc += sift_pc64(dst[w]);
	}
	return pc;
}

/* The rows [i, n) of v (after the vector lanes, which found a and b) folded into the minimum *mn and the maximum *mx */
static inline bool
ak_minmax_rest_i32(int32 *mn, int32 *mx, int32 a, int32 b, const int32 *v, const uint64 *mask, int i, uint16 n)
{
	for (; i < n; i++)
		if (!mask || AK_ROWBIT(mask, i))
		{
			a = Min(a, v[i]);
			b = Max(b, v[i]);
		}
	*mn = a;
	*mx = b;
	return true;
}

/* As ak_minmax_rest_i32 for the int64 values, or the float8 keys of the doubles (f8) */
static inline bool
ak_minmax_rest_64(int64 *mn, int64 *mx, int64 a, int64 b, const void *v, const uint64 *mask, int i, uint16 n, bool f8)
{
	for (; i < n; i++)
		if (!mask || AK_ROWBIT(mask, i))
		{
			const int64 x = f8 ? ak_f8_key(((const double *) v)[i]) : ((const int64 *) v)[i];

			a = Min(a, x);
			b = Max(b, x);
		}
	*mn = a;
	*mx = b;
	return true;
}

/* The high halves of the rows [i, n) of v (after the vector lanes, which found *mn and *mx) folded into the minimum *mn and the maximum *mx */
static inline void
ak_minmax_rest_i128_hi(int64 *mn, int64 *mx, const SiftI128 *v, const uint64 *mask, int i, uint16 n)
{
	for (; i < n; i++)
		if (!mask || AK_ROWBIT(mask, i))
		{
			*mn = Min(*mn, v[i].hi);
			*mx = Max(*mx, v[i].hi);
		}
}

/* As ak_minmax_rest_i32 for the low halves of the rows [i, n) of v whose high half is the minimum hlo or the maximum hhi */
static inline bool
ak_minmax_rest_i128_lo(SiftI128 *mn, SiftI128 *mx, uint64 a, uint64 b, int64 hlo, int64 hhi, const SiftI128 *v, const uint64 *mask, int i,
					   uint16 n)
{
	for (; i < n; i++)
		if (!mask || AK_ROWBIT(mask, i))
		{
			if (v[i].hi == hlo)
				a = Min(a, v[i].lo);
			if (v[i].hi == hhi)
				b = Max(b, v[i].lo);
		}
	mn->lo = a;
	mn->hi = hlo;
	mx->lo = b;
	mx->hi = hhi;
	return true;
}

/* ---- the update of one group by one row, the specification of the grouped slots (the vector levels use it for the rows they do not vectorize) ---- */

static inline void
ak_upd_sum_i32(int64 *acc, uint32 g, int32 v)
{
	acc[g] = (int64) ((uint64) acc[g] + (uint64) (int64) v);
}

static inline void
ak_upd_sum_i64(int64 *acc, uint32 g, int64 v)
{
	acc[g] = (int64) ((uint64) acc[g] + (uint64) v);
}

static inline void
ak_upd_sum_i64_i128(SiftI128 *acc, uint32 g, int64 v)
{
	acc[g] = ak_i128_of(ak_u128_of(acc[g]) + (ak_u128) (__int128) v);
}

static inline void
ak_upd_sum_i128(SiftI128 *acc, uint32 g, SiftI128 v)
{
	acc[g] = ak_i128_of(ak_u128_of(acc[g]) + ak_u128_of(v));
}

static inline void
ak_upd_minmax_i64(int64 *mn, int64 *mx, uint32 g, int64 v)
{
	mn[g] = Min(mn[g], v);
	mx[g] = Max(mx[g], v);
}

static inline void
ak_upd_minmax_i64_pair(int64 *mn, int64 *mx, uint32 g, int64 lo, int64 hi)
{
	mn[g] = Min(mn[g], lo);
	mx[g] = Max(mx[g], hi);
}

/* a + b, a NaN as the canonical quiet NaN: the payload of the sum of two NaNs depends on the order the code adds in, which a compiler may swap */
static inline double
ak_add_f64(double a, double b)
{
	const double s = a + b;

	return __builtin_expect(s != s, 0) ? __builtin_nan("") : s;
}

/* The keys collapse zeros and NaNs: an extreme key of several values is the last selected one, as float8smaller and float8larger keep (sift_f8_takes) */
static inline void
ak_f8_extrema(double *mn, double *mx, int64 lo, int64 hi, const double *v, const uint64 *mask, uint16 n)
{
	bool		find_lo = lo == 0 || lo == (int64) AK_F8_NAN_BITS,
				find_hi = hi == 0 || hi == (int64) AK_F8_NAN_BITS;

	*mn = ak_f8_of_key(lo);
	*mx = ak_f8_of_key(hi);
	for (int i = n - 1; i >= 0 && (find_lo || find_hi); i--)
		if (ak_valid_at(mask, (uint16) i))
		{
			const int64 key = ak_f8_key(v[i]);

			if (find_lo && key == lo)
			{
				*mn = v[i];
				find_lo = false;
			}
			if (find_hi && key == hi)
			{
				*mx = v[i];
				find_hi = false;
			}
		}
}

/* mn[g] and mx[g] with v in the float8 order, the later of equal values kept (sift_f8_takes); a group starts empty at (+Infinity, -Infinity) */
static inline void
ak_upd_minmax_f64(double *mn, double *mx, uint32 g, double v)
{
	const double a = mn[g],
				b = mx[g];
	const bool	nan = isnan(v),
				lt = !(a < v || (nan && !isnan(a))) || (nan && a > b),
				gt = !(v < b || (isnan(b) && !nan));

	mn[g] = lt ? v : a;
	mx[g] = gt ? v : b;
}

#endif							/* SIFT_AGGKERN_INT_H */
