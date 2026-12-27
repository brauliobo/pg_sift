#ifndef SIFT_COL_HLL_H
#define SIFT_COL_HLL_H
#include "col/col.h"
#define SIFT_HLL_P			14
#define SIFT_HLL_M			(1 << SIFT_HLL_P)
#define SIFT_HLL_HDR		8
typedef struct SiftHll
{
	MemoryContext cxt;
	uint32		n;				/* entries in e (unsorted, a register may repeat) while sparse */
	uint32		cap;
	uint32	   *e;				/* register << 6 | rank */
	uint8	   *r;				/* the register array once dense, else NULL */
} SiftHll;
extern void sift_hll_simd_init(void);
extern void sift_hll_init(SiftHll *h, MemoryContext cxt);
extern void sift_hll_add(SiftHll *h, uint64 hash);
extern void sift_hll_merge_blob(SiftHll *h, const uint8 *blob);
extern void sift_hll_merge(SiftHll *h, const SiftHll *o);
extern int64 sift_hll_estimate(SiftHll *h);
extern uint32 sift_hll_encode_buf(SiftHll *h, uint8 *out, uint32 cap);
static inline bool
sift_hll_encode(SiftHll *h, StringInfo out)
{
	uint32		cap = SIFT_HLL_HDR + SIFT_HLL_M * 6 / 8;
	uint32		n;
	enlargeStringInfo(out, (int) cap);
	n = sift_hll_encode_buf(h, (uint8 *) out->data + out->len, cap);
	if (n == 0)
		return false;
	out->len += (int) n;
	out->data[out->len] = '\0';
	return true;
}
extern bool sift_hll_check(const uint8 *blob, uint32 len);
extern uint64 sift_hll_hash_i64(int64 v);
extern bool sift_hll_leaf_ok(const SiftColSchema *s, const SiftColDef *d);
#endif							/* SIFT_COL_HLL_H */
