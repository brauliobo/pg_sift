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
	uint64		(*probe_word) (const void *blocks, uint32 nblocks, const uint64 *hashes, uint64 mask);
} SiftSbbfOps;
extern const SiftSbbfOps sift_sbbf_ops_scalar;
extern const SiftSbbfOps *sift_sbbf_ops_for(SiftSimdLevel level);
extern void sift_sbbf_insert_scalar(void *blocks, uint32 nblocks, uint64 hash);
extern bool sift_sbbf_probe_scalar(const void *blocks, uint32 nblocks, uint64 hash);
extern void sift_sbbf_insert_atomic(void *blocks, uint32 nblocks, uint64 hash);
extern void sift_sbbf_insert(void *blocks, uint32 nblocks, uint64 hash);
extern bool sift_sbbf_probe(const void *blocks, uint32 nblocks, uint64 hash);
extern uint16 sift_sbbf_probe_batch_at(const SiftSbbfOps *ops, const void *blocks, uint32 nblocks, const uint64 *hashes, uint64 *io_mask, uint16 n);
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
#define SIFT_AK_LUT_PAD	4
typedef struct SiftAggKernels
{
	uint16		(*mask_andn_del) (uint64 *dst, const uint64 *del, uint16 n);
	uint16		(*mask_and) (uint64 *dst, const uint64 *a, const uint64 *b, uint16 n);
	uint16		(*mask_to_sel16) (uint16 *sel, const uint64 *mask, uint16 n);
	uint16		(*key_present_apply) (uint64 *dst, const uint64 *kp, const uint64 *doc_valid, uint16 n, bool negate);
	void		(*cmp_i32) (uint64 *out, const int32 *v, uint16 n, SiftCmpOp op, int32 c);
	void		(*cmp_i64) (uint64 *out, const int64 *v, uint16 n, SiftCmpOp op, int64 c);
	void		(*cmp_f64) (uint64 *out, const double *v, uint16 n, SiftCmpOp op, double c);
	void		(*cmp_i128) (uint64 *out, const SiftI128 *v, uint16 n, SiftCmpOp op, SiftI128 c);
	void		(*cmp2_i32) (uint64 *out, const int32 *a, const int32 *b, uint16 n, SiftCmpOp op);
	void		(*cmp2_i64) (uint64 *out, const int64 *a, const int64 *b, uint16 n, SiftCmpOp op);
	void		(*cmp2_f64) (uint64 *out, const double *a, const double *b, uint16 n, SiftCmpOp op);
	void		(*lut_u32) (uint64 *out, const uint32 *v, uint16 n, uint32 base, uint32 nlut, const uint8 *lut);
	void		(*in_set_i64) (uint64 *out, const int64 *v, uint16 n, const int64 *set, uint8 nset);
	void		(*cmp_strview_eq) (uint64 *out, const SiftStrView *v, const uint64 *valid, uint16 n, SiftStrView target);
	void		(*stream_run_ne_i64) (uint64 *out, const int64 *v, const uint64 *valid, uint16 n);
	void		(*hash_i32) (uint64 *h, const int32 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_i64) (uint64 *h, const int64 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_i128) (uint64 *h, const SiftI128 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_strview) (uint64 *h, const SiftStrView *v, const uint16 *sel, uint16 n, bool mix);
	int64		(*sum_i32) (const int32 *v, const uint64 *mask, uint16 n);
	bool		(*sum_i64_checked) (const int64 *v, const uint64 *mask, uint16 n, int64 *out);
	SiftI128	(*sum_i64_to_i128) (const int64 *v, const uint64 *mask, uint16 n, SiftI128 init);
	SiftI128	(*sum_i128) (const SiftI128 *v, const uint64 *mask, uint16 n, SiftI128 init);
	double		(*sum_f64_fast) (const double *v, const uint64 *mask, uint16 n, double init);
	bool		(*minmax_i32) (int32 *mn, int32 *mx, const int32 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_i64) (int64 *mn, int64 *mx, const int64 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_i128) (SiftI128 *mn, SiftI128 *mx, const SiftI128 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_f64) (double *mn, double *mx, const double *v, const uint64 *mask, uint16 n);
	void		(*count_gid) (int64 *cnt, const uint32 *gid, const uint16 *sel, uint16 n);
	void		(*sum_gid_i32) (int64 *acc, const uint32 *gid, const int32 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i64) (int64 *acc, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i64_to_i128) (SiftI128 *acc, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i128) (SiftI128 *acc, const uint32 *gid, const SiftI128 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_f64_fast) (double *acc, const uint32 *gid, const double *v, const uint16 *sel, uint16 n);
	void		(*minmax_gid_i64) (int64 *mn, int64 *mx, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*minmax_gid_f64) (double *mn, double *mx, const uint32 *gid, const double *v, const uint16 *sel, uint16 n);
	void		(*lin_i64) (int64 *dst, const int64 *a, int32 ka, const int64 *b, int32 kb, uint16 n);
	void		(*mulw_i64) (int64 *dst, const int64 *a, const int64 *b, uint16 n);
	uint16		(*mask_and_gran) (uint64 *dst, const uint64 *a, const uint64 *b, uint16 n);
	void		(*dict_pair_gid) (uint32 *gid, const uint32 *c0, const uint64 *valid0, uint32 null0, const uint32 *c1, const uint64 *valid1,
								  uint32 null1, uint32 dom1, const uint16 *sel, uint16 n);
	/*
	 * ---- the split-block Bloom filter (agg/kern/kern.h), the one of the runtime join filter and the skipping indexes ----
	 * some / every one of the nhashes hashes is in the filter (none: false / true)
	 */
	bool		(*sbbf_probe_any) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint32 nhashes);
	bool		(*sbbf_probe_all) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint32 nhashes);
	uint16		(*sbbf_probe_vec_hash) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint64 *io_mask, uint16 n);
	uint16		(*sbbf_probe_vec_i64) (const SiftSbbfBlock *blocks, uint32 nblocks, int64 min_key, int64 max_key, const int64 *keys, uint64 *io_mask,
									   uint16 n);
} SiftAggKernels;
#define SIFT_GRAN_ROWS		8192
extern PGDLLIMPORT const SiftAggKernels *sift_aggk;
extern const SiftAggKernels sift_aggkern_scalar;
extern const SiftAggKernels *sift_aggkern_for(SiftSimdLevel level);
extern void sift_aggkern_init(void);
extern void sift_aggk_hash_init(void);
static inline uint64
sift_aggk_hash1(uint64 x)
{
	x = (x ^ (x >> 32)) * UINT64CONST(0x9E3779B97F4A7C15);
	x = (x ^ (x >> 29)) * UINT64CONST(0xBF58476D1CE4E5B9);
	return x ^ (x >> 32);
}
extern uint64 sift_aggk_hash_bytes(const void *p, uint32 len);
extern uint64 sift_aggk_hash_lenpfx(const void *p, uint32 len);
#define SIFT_HASH_RADIX(h, bits)	((uint32) ((h) >> (64 - (bits))))
#endif							/* SIFT_AGGKERN_H */
