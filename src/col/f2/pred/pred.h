/*
 * col/f2/pred/pred.h - the test of a predicate on a stored value (col/f2/pred/pred.c).
 */
#ifndef SIFT_F2_PRED_H
#define SIFT_F2_PRED_H

#include "miscadmin.h"
#include "col/am.h"
#include "core/scan_types.h"
#include "col/like/simd.h"

typedef enum Verdict
{
	V_NO,
	V_YES,
	V_MAYBE
} Verdict;

/* The constants of an IN or NOT IN predicate with many of them, hashed on the first row that is tested (one probe instead of a walk of the list); lists of fewer than SIFT_PRED_SET_MIN_VALS are walked */
#define SIFT_PRED_SET_MIN_VALS	9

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

/* The leaves from p->col on whose views sift_f2_pred_row reads: a test of a range or a network (SIFT_COLOP_SHAPE) reads its lanes, which follow its head */
static inline int
sift_f2_pred_nleaves(const SiftColDef *defs, const SiftColPred *p)
{
	return p->op == SIFT_COLOP_SHAPE ? defs[p->col].lanes : 1;
}

extern const int64 *sift_f2_pred_i64_set(SiftPredSet *ps, const SiftColPred *p, uint32 *n);
extern bool sift_f2_in_i64(SiftPredSet *ps, const SiftColPred *p, int64 v);

/* The tests take no set (NULL) where the caller keeps none: the list is walked */
/* One set for each of the n predicates, kept in cx */
extern SiftPredSet *sift_f2_pred_sets_alloc(MemoryContext cx, int n, Size budget);

extern SiftPredSet *sift_f2_pred_sets_new(MemoryContext cx, int n);

/* Whether a comparison that gave c satisfies op */

/* The leaf of cardinality(x) of an array that keeps its lengths: a plain integer leaf, exact for the predicates on it */

/* After the n predicates, the lane predicates every row a network's containment or equality test (SIFT_COLOP_SHAPE, col/shape.c) passes passes too, which the zones, the skipping indexes
 * and the rows decide as integers: room for SIFT_COL_SHAPE_PREDS more for each; the predicates in all. The test stays for the rows the lanes leave. A range is not: a bound that does not fit leaves its lanes NULL */
extern int	sift_f2_net_lane_preds(const SiftColDef *defs, SiftColPred *preds, int n);

#endif							/* SIFT_F2_PRED_H */
