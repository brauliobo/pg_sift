/*
 * col/f2/agg/card_mstats.h - folds Format 2.4 SEC_MERGEABLE_STATS across chosen parts into
 * SiftColCardStats (NDV sketch union, MCV merge, equi-depth histogram merge) and joint NDV pairs.
 */
#ifndef SIFT_F2_AGG_CARD_MSTATS_H
#define SIFT_F2_AGG_CARD_MSTATS_H

#include "agg/cost/card_est.h"
#include "col/f2/mstats.h"
#include "col/f2/stats.h"

typedef struct F2CardMStatsSrc
{
	SiftColStats cs;
	bool		has_cs;
	SiftMStats	ms;
	bool		has_ms;
	double		weight;			/* stratum_rows / Max(part_rows, 1) */
	uint64		part_rows;
	const int16 *phys;			/* NULL when part columns == relation leaves */
} F2CardMStatsSrc;

/* Fold per-column NDV sketch, MCVs, equi-depth histogram, bytes, and nulls into cs. */
extern void sift_f2_card_fill_col_stats(SiftColCardStats *cs, const F2CardMStatsSrc *srcs, int nparts,
										int leaf, uint64 read_rows, uint64 represented_rows, uint64 total_rows);

/* Fold column-pair joint NDV sketches across chosen parts into out[0..SIFT_CARD_JOINT_MAX-1]. */
extern uint32 sift_f2_card_fold_mstats_joints(const F2CardMStatsSrc *srcs, int nparts, int ncols,
											  uint64 read_rows, uint64 total_rows, SiftCardJoint *out);

#endif							/* SIFT_F2_AGG_CARD_MSTATS_H */
