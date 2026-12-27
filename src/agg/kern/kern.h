/*
 * agg/kern/kern.h - the vectorized operators of the 2048-row engine (agg/vec.h).
 *
 * One dispatch table per SIMD level, bound through sift_cpu_register() at run time from the CPU and sift.simd. The scalar
 * table (agg/kern/kern.c, agg/kern/cmp.c) is the specification: every other level returns bit-identical results, floats included (the order of
 * sum_f64_fast is fixed below, whatever the level), and every level implements every slot. sift_aggkern_for(level) returns the table of a
 * level for tests, never NULL (a level the CPU lacks falls back downwards).
 *
 * Row sets are bitmaps of uint64 words (bit i of word i / 64 = row i); a kernel that writes one writes ceil(n / 64) whole words
 * with the bits >= n zero, one that reads one expects them zero. mask == NULL reads as all n rows. n <= SIFT_VEC_LEN. NULLs
 * are the caller's: a validity bitmap is ANDed into the mask before a kernel runs. Input arrays are SIFT_VEC_ALIGN aligned with
 * SIFT_VEC_PAD readable bytes after the last element, but a kernel reads no row >= n that it does not mask out, and writes
 * exactly its outputs, but for mask_to_sel16, whose output buffer has SIFT_SEL_SLACK entries past the last index.
 *
 * Grouped slots: row r of the i-th active row is sel[i] (sel != NULL) or i; gid and v are indexed by r, the outputs by gid[r].
 * Integer sums wrap modulo 2^64 (2^128 for SiftI128) unless a slot says it is checked.
 *
 * Doubles compare in the order of PostgreSQL float8: NaN equals NaN and is above +Infinity, -0.0 equals +0.0.
 *
 * No allocation, no ereport, no state; only the dispatch pointer and const tables are global.
 */
#ifndef SIFT_AGGKERN_H
#define SIFT_AGGKERN_H

#include "agg/vec.h"
#include "core/cpu.h"
#include "core/host.h"

#define SIFT_SBBF_BLOCK_BYTES	32

typedef struct __attribute__((aligned(32))) SiftSbbfBlock
{
	uint32		w[8];
} SiftSbbfBlock;

_Static_assert(sizeof(SiftSbbfBlock) == SIFT_SBBF_BLOCK_BYTES, "a split block is 256 bits");

/* Odd multiplicative salts of the eight words (the ones of Parquet's split-block filter) */
static const uint32 SIFT_SBBF_SALT[8] __attribute__((aligned(32))) = {
	0x47b6137bU, 0x44974d91U, 0x8824ad5bU, 0xa2b7289dU,
	0x705495c7U, 0x2df1424bU, 0x9efc4947U, 0x5c6bfb31U
};

typedef struct SiftSbbfOps
{
	/* sets the eight bits of the hash in its block */
	void		(*insert) (void *blocks, uint32 nblocks, uint64 hash);
	/* the bits of mask whose hash (hashes[i] for bit i, 64 readable entries) is found in the filter: a subset of mask */
	uint64		(*probe_word) (const void *blocks, uint32 nblocks, const uint64 *hashes, uint64 mask);
} SiftSbbfOps;

extern const SiftSbbfOps sift_sbbf_ops_scalar;
extern const SiftSbbfOps *sift_sbbf_ops_for(SiftSimdLevel level);

/* The scalar insert and probe of one hash, the specification of every level */
extern void sift_sbbf_insert_scalar(void *blocks, uint32 nblocks, uint64 hash);
extern bool sift_sbbf_probe_scalar(const void *blocks, uint32 nblocks, uint64 hash);

/* The insert with an atomic OR of each word, for the builders of one filter that run at the same time */
extern void sift_sbbf_insert_atomic(void *blocks, uint32 nblocks, uint64 hash);
/* The insert at the active level of sift.simd */
extern void sift_sbbf_insert(void *blocks, uint32 nblocks, uint64 hash);
/* Whether a hash may be in the filter, at the active level */
extern bool sift_sbbf_probe(const void *blocks, uint32 nblocks, uint64 hash);

/*
 * hashes[0..n) tested against the filter: bit i of io_mask (ceil(n / 64) words, the bits >= n zero) stays set when it was and the hash of row i is
 * in the filter, the others clear; a clear bit is not read. Returns the number of bits left. At the active level, or at the given one.
 */
extern uint16 sift_sbbf_probe_batch_at(const SiftSbbfOps *ops, const void *blocks, uint32 nblocks, const uint64 *hashes, uint64 *io_mask, uint16 n);

/* Some / every one of the hashes[0..n) is in the filter, at the active level */
extern bool sift_sbbf_probe_any(const void *blocks, uint32 nblocks, const uint64 *hashes, uint32 n);
extern bool sift_sbbf_probe_all(const void *blocks, uint32 nblocks, const uint64 *hashes, uint32 n);

extern uint32 sift_sbbf_blocks_for(uint64 n_keys, uint32 bits_per_key);
/* The expected false positive rate of a filter of nblocks blocks after n_keys distinct keys, in [0, 1] */
extern double sift_sbbf_fpr(uint64 n_keys, uint32 nblocks);

typedef enum SiftCmpOp
{
	SCMP_EQ = 0,
	SCMP_NE = 1,
	SCMP_LT = 2,
	SCMP_LE = 3,
	SCMP_GT = 4,
	SCMP_GE = 5
} SiftCmpOp;

/* the readable bytes after the last entry of a lut_u32 table */
#define SIFT_AK_LUT_PAD	4

typedef struct SiftAggKernels
{
	/* ---- bitmaps ---- */
	/* dst &= ~del over n bits; returns popcount(dst) */
	uint16		(*mask_andn_del) (uint64 *dst, const uint64 *del, uint16 n);
	/* dst = a & b over n bits; returns popcount(dst); dst may be a or b */
	uint16		(*mask_and) (uint64 *dst, const uint64 *a, const uint64 *b, uint16 n);
	/* the set bits of mask as strictly increasing uint16 indexes; returns their number */
	uint16		(*mask_to_sel16) (uint16 *sel, const uint64 *mask, uint16 n);
	/* dst &= kp (negate = false) or dst &= (~kp & doc_valid) (negate = true: doc_valid is read only then) over n bits; returns popcount(dst) */
	uint16		(*key_present_apply) (uint64 *dst, const uint64 *kp, const uint64 *doc_valid, uint16 n, bool negate);

	/* ---- predicates: out = ceil(n / 64) words, the bit of row i set when v[i] op c holds, the bits >= n zero ---- */
	void		(*cmp_i32) (uint64 *out, const int32 *v, uint16 n, SiftCmpOp op, int32 c);
	void		(*cmp_i64) (uint64 *out, const int64 *v, uint16 n, SiftCmpOp op, int64 c);
	void		(*cmp_f64) (uint64 *out, const double *v, uint16 n, SiftCmpOp op, double c);
	void		(*cmp_i128) (uint64 *out, const SiftI128 *v, uint16 n, SiftCmpOp op, SiftI128 c);
	/* the same between two arrays: the bit of row i is a[i] op b[i] */
	void		(*cmp2_i32) (uint64 *out, const int32 *a, const int32 *b, uint16 n, SiftCmpOp op);
	void		(*cmp2_i64) (uint64 *out, const int64 *a, const int64 *b, uint16 n, SiftCmpOp op);
	void		(*cmp2_f64) (uint64 *out, const double *a, const double *b, uint16 n, SiftCmpOp op);
	/* bit i = (uint32) (v[i] - base) < nlut && lut[v[i] - base] != 0; lut has SIFT_AK_LUT_PAD readable bytes after its last entry */
	void		(*lut_u32) (uint64 *out, const uint32 *v, uint16 n, uint32 base, uint32 nlut, const uint8 *lut);
	/* bit i = v[i] equals one of set[0..nset); a short set is kept in registers, a longer one is still exact */
	void		(*in_set_i64) (uint64 *out, const int64 *v, uint16 n, const int64 *set, uint8 nset);
	/*
	 * bit i = row i is valid (a bitmap, NULL = all valid) and the string v[i] equals target: the same length and bytes (views of more than 12 bytes hold a pointer,
	 * which is compared by content, never for a NULL row: what its view holds is no string); the equality of a column of a deterministic collation only (sift_text_bytes_equal)
	 */
	void		(*cmp_strview_eq) (uint64 *out, const SiftStrView *v, const uint64 *valid, uint16 n, SiftStrView target);
	/*
	 * The run boundaries of a sorted column: bit i = i == 0 or v[i] differs from v[i - 1]; with valid (a bitmap, NULL = all valid) a NULL row differs from a
	 * valid one and equals another NULL row, whatever the values under the NULLs
	 */
	void		(*stream_run_ne_i64) (uint64 *out, const int64 *v, const uint64 *valid, uint16 n);

	/*
	 * ---- hashing: h[i] for the i-th active row (row sel[i], or i) ----
	 * hash = f(v); with mix, h[i] = f(rotl(h[i], 5) ^ v) so that the hash of a key of several columns is built column by column.
	 * hash_i32 hashes the sign-extended value: an int4 and an int8 key of one value agree. hash_i128 is the hash of the low half
	 * and then, mixed, of the high half; hash_strview of a view of at most 12 bytes the hash of its first and then, mixed, of its second
	 * 8 bytes, and of a longer one sift_aggk_hash_bytes of its whole string.
	 */
	void		(*hash_i32) (uint64 *h, const int32 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_i64) (uint64 *h, const int64 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_i128) (uint64 *h, const SiftI128 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_strview) (uint64 *h, const SiftStrView *v, const uint16 *sel, uint16 n, bool mix);

	/* ---- reductions over the rows of mask ---- */
	int64		(*sum_i32) (const int32 *v, const uint64 *mask, uint16 n);
	/* false (*out untouched) when the exact sum does not fit int64: the caller promotes to sum_i64_to_i128 */
	bool		(*sum_i64_checked) (const int64 *v, const uint64 *mask, uint16 n, int64 *out);
	/* init + the exact sum, wrapping modulo 2^128 */
	SiftI128	(*sum_i64_to_i128) (const int64 *v, const uint64 *mask, uint16 n, SiftI128 init);
	SiftI128	(*sum_i128) (const SiftI128 *v, const uint64 *mask, uint16 n, SiftI128 init);
	/*
	 * init + the sum of the rows, in a fixed order: eight accumulators, row i adding to accumulator i % 8 (a masked-out row adds +0.0), then
	 * init + (((a0 + a1) + (a2 + a3)) + ((a4 + a5) + (a6 + a7))). A NaN result is the canonical quiet NaN.
	 */
	double		(*sum_f64_fast) (const double *v, const uint64 *mask, uint16 n, double init);
	/* false (outputs untouched) when no row is selected; float8 extrema keep the last of equal values (sift_f8_takes) */
	bool		(*minmax_i32) (int32 *mn, int32 *mx, const int32 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_i64) (int64 *mn, int64 *mx, const int64 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_i128) (SiftI128 *mn, SiftI128 *mx, const SiftI128 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_f64) (double *mn, double *mx, const double *v, const uint64 *mask, uint16 n);

	/* ---- per group accumulation, in row order ---- */
	void		(*count_gid) (int64 *cnt, const uint32 *gid, const uint16 *sel, uint16 n);
	void		(*sum_gid_i32) (int64 *acc, const uint32 *gid, const int32 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i64) (int64 *acc, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i64_to_i128) (SiftI128 *acc, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i128) (SiftI128 *acc, const uint32 *gid, const SiftI128 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_f64_fast) (double *acc, const uint32 *gid, const double *v, const uint16 *sel, uint16 n);
	void		(*minmax_gid_i64) (int64 *mn, int64 *mx, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	/* Start a group at (+Infinity, -Infinity). A reversed interval is empty; float8 extrema keep the last of equal values (sift_f8_takes). */
	void		(*minmax_gid_f64) (double *mn, double *mx, const uint32 *gid, const double *v, const uint16 *sel, uint16 n);

	/* ---- numeric programs, modulo 2^64: dst[i] = a[i] * ka + b[i] * kb, dst[i] = a[i] * b[i]; dst may be an input ---- */
	void		(*lin_i64) (int64 *dst, const int64 *a, int32 ka, const int64 *b, int32 kb, uint16 n);
	void		(*mulw_i64) (int64 *dst, const int64 *a, const int64 *b, uint16 n);

	/* ---- the granule bitmap and the two key dictionary codes ---- */
	/* dst = a & b over n <= SIFT_GRAN_ROWS bits (a granule of 8192 rows, not a batch); returns popcount(dst); dst may be a or b */
	uint16		(*mask_and_gran) (uint64 *dst, const uint64 *a, const uint64 *b, uint16 n);
	/*
	 * gid[r] = code0 * dom1 + code1 (modulo 2^32) for the i-th active row r (sel[i], or i), where a code is c[r] or, when valid is not NULL and the bit
	 * of r is clear, the code of the NULL; gid is indexed by r like the grouped slots; dom1 is the size of the domain of the second key with its NULL
	 */
	void		(*dict_pair_gid) (uint32 *gid, const uint32 *c0, const uint64 *valid0, uint32 null0, const uint32 *c1, const uint64 *valid1,
								  uint32 null1, uint32 dom1, const uint16 *sel, uint16 n);

	/*
	 * ---- the split-block Bloom filter (agg/kern/kern.h), the one of the runtime join filter and the skipping indexes ----
	 * some / every one of the nhashes hashes is in the filter (none: false / true)
	 */
	bool		(*sbbf_probe_any) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint32 nhashes);
	bool		(*sbbf_probe_all) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint32 nhashes);
	/* io_mask &= the rows whose hash hashes[r] is in the filter (the bits >= n stay zero, a clear bit is not read); returns popcount(io_mask) */
	uint16		(*sbbf_probe_vec_hash) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint64 *io_mask, uint16 n);
	/* the same for the rows whose key is in [min_key, max_key] and whose hash, hash_i64 of the key (no mix), is in the filter: no key outside the range is hashed */
	uint16		(*sbbf_probe_vec_i64) (const SiftSbbfBlock *blocks, uint32 nblocks, int64 min_key, int64 max_key, const int64 *keys, uint64 *io_mask,
									   uint16 n);
} SiftAggKernels;

/* The rows of a granule (col/granule.h), the most a mask_and_gran takes */
#define SIFT_GRAN_ROWS		8192

extern PGDLLIMPORT const SiftAggKernels *sift_aggk;

extern const SiftAggKernels sift_aggkern_scalar;
extern const SiftAggKernels *sift_aggkern_for(SiftSimdLevel level);

/* Registers the dispatch rebind (sift_cpu_register); idempotent */
extern void sift_aggkern_init(void);
extern void sift_aggk_hash_init(void);

/* The hash of one value, the specification of hash_i64 */
static inline uint64
sift_aggk_hash1(uint64 x)
{
	x = (x ^ (x >> 32)) * UINT64CONST(0x9E3779B97F4A7C15);
	x = (x ^ (x >> 29)) * UINT64CONST(0xBF58476D1CE4E5B9);
	return x ^ (x >> 32);
}

/*
 * The hash of len bytes (a wide key, a string): CRC32C lanes of 8-byte words mixed by sift_aggk_hash1 (agg/kern/hash.c), the same bytes giving the same hash at every level and on every host,
 * whether the CPU has the CRC instruction or not. sift_aggk_hash_lenpfx(p, len) is the hash of the len bytes of p behind their length as 4 bytes (the bytes of a string key of a group table), taken
 * from p, which is not copied. The batches: h[k] of the key k of a buffer (sift_aggk_hash1 of its hash and its null flags), and h[k] the sift_aggk_hash1 of the sift_aggk_hash_lenpfx of the view v[sel[k]], the hash of a string key with no nulls (a row whose bit of valid is clear, when valid is not NULL, is not read and its h[k] is left as it is).
 */
extern uint64 sift_aggk_hash_bytes(const void *p, uint32 len);
extern uint64 sift_aggk_hash_lenpfx(const void *p, uint32 len);

#define SIFT_HASH_RADIX(h, bits)	((uint32) ((h) >> (64 - (bits))))

#endif							/* SIFT_AGGKERN_H */
