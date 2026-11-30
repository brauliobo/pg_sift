/*
 * col/f1_engine/store_ops_preagg_ext.h - the states the pre-aggregates of a Format 1 unit give beyond those of plain columns (col/f1_engine/store_ops_preagg.c): the sum of a line of a
 * measure and the distinct values of the dimension of a histogram.
 */
#ifndef SIFT_F1_STORE_OPS_PREAGG_EXT_H
#define SIFT_F1_STORE_OPS_PREAGG_EXT_H

#include "agg/cube.h"
#include "agg/group/int.h"
#include "col/f1/reader.h"
#include "col/f1/src_exec.h"

/* The state of the sum of lin over n values of [lo, hi] whose sum is sum; false when the line may leave its type on one of them, or its sum 128 bits */
extern bool sift_f1_line_acc(const SiftAggLinear *lin, int64 n, SiftSrcI128 sum, int64 lo, int64 hi, AggAcc *out);

/* The state of a sum or average of n values whose sum is isum (an integer) or fsum (a float), and of the least (min) or the greatest of n values */
extern void sift_f1_sum_acc(bool is_float, int64 n, SiftSrcI128 isum, double fsum, AggAcc *out);
extern void sift_f1_extreme_acc(bool is_float, bool min, int64 n, int64 imin, int64 imax, double fmin, double fmax, AggAcc *out);

/* Whether group r of h is one the tests of the statement keep */
typedef bool (*SiftF1HistKeep) (const void *arg, const SiftSrcHist *h, uint32 r);

/*
 * The dimension values of the groups of h with rows, not NULL, that keep passes (NULL: every group), folded into COUNT(DISTINCT) aggregate agg, under no key or under
 * the key that is the dimension itself (the values are the keys too). buf holds SIFT_VEC_LEN string views.
 */
extern void sift_f1_hist_merge_dist(SiftAggGroup *g, int agg, const SiftSrcHist *h, bool text, void *buf, SiftF1HistKeep keep, const void *arg);

/* The keys of the key presence p of a unit folded into COUNT(DISTINCT) aggregate agg under no key; buf holds SIFT_VEC_LEN int64 */
extern void sift_f1_presence_merge_dist(SiftAggGroup *g, int agg, const SiftSrcPresence *p, int64 *buf);

#endif							/* SIFT_F1_STORE_OPS_PREAGG_EXT_H */
