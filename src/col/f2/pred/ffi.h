#ifndef SIFT_COL_F2_PRED_FFI_H
#define SIFT_COL_F2_PRED_FFI_H

#include "core/host.h"
#include "col/col.h"
#include "col/like/simd.h"
#include "miscadmin.h"
#include "col/ffi.h"
#include "core/scan_types.h"

/* ---- lower(col) IN ('a', 'b', ...): ASCII case-folded set with non-ASCII fallback ---- */

typedef struct SiftIinSet SiftIinSet;

extern SiftIinSet *sift_f2_iin_set_new(const SiftColPred *p);
extern void sift_f2_iin_set_free(SiftIinSet *set);
extern SiftLikeVerdict sift_f2_iin_test(const SiftIinSet *set, const char *s, uint32 len);
extern uint32 sift_f2_iin_dict(const SiftColPred *p, uint32 n, const uint32 *off, const uint8 *bytes, uint64 *yes, uint64 *maybe);

/* ---- && and @> over the stored image of an array ---- */

typedef enum Verdict
{
	V_NO,
	V_YES,
	V_MAYBE
} Verdict;

typedef struct SiftPredSet
{
	MemoryContext cx;
	Size	   *remaining;
	bool		sorted;
	bool		built;
	bool		has_nan;
	bool		needle_built;
	uint32		mask;
	int64	   *ivals;
	uint32		nivals;
	uint32	   *slots;			/* the place in vals plus one, 0: empty */
	struct SiftIinSet *iin;
	SiftLikeNeedle needle;		/* compiled once for CONTAINS / NOTCONTAINS / ICONTAINS */
} SiftPredSet;

extern const int64 *sift_f2_pred_i64_set(SiftPredSet *ps, const SiftColPred *p, uint32 *n);
extern bool sift_f2_in_i64(SiftPredSet *ps, const SiftColPred *p, int64 v);

/* The tests take no set (NULL) where the caller keeps none: the list is walked */
/* One set for each of the n predicates, kept in cx */
extern SiftPredSet *sift_f2_pred_sets_alloc(MemoryContext cx, int n, Size budget);

extern SiftPredSet *sift_f2_pred_sets_new(MemoryContext cx, int n);

/* After the n predicates, the lane predicates every row a network's containment or equality test (SIFT_COLOP_SHAPE, col/shape.c) passes passes too, which the zones, the skipping indexes
 * and the rows decide as integers: room for SIFT_COL_SHAPE_PREDS more for each; the predicates in all. The test stays for the rows the lanes leave. A range is not: a bound that does not fit leaves its lanes NULL */
extern int	sift_f2_net_lane_preds(const SiftColDef *defs, SiftColPred *preds, int n);

#endif
