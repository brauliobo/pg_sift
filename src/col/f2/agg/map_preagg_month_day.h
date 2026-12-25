#ifndef SIFT_COL_F2_AGG_MAP_PREAGG_MONTH_DAY_H
#define SIFT_COL_F2_AGG_MAP_PREAGG_MONTH_DAY_H

#include "agg/cost/derived_preagg.h"
#include "agg/star/star.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_source.h"

enum
{
	MAP_RANGE_MD_PERIODS = SIFT_PREAGG_VQUAL_MAX_SPANS / 2,
	MAP_RANGE_MD_BOUNDARY = SIFT_PREAGG_VQUAL_MAX_SPANS,
	MAP_RANGE_MD_TREE = SIFT_PREAGG_VQUAL_MAX_SPANS * 2
};

typedef struct MapRangeSubSpan
{
	int32		lo;
	int32		hi;
	uint32		row;			/* 0-based period row from rdim->rng_ord[] */
} MapRangeSubSpan;

typedef struct MapRangeMonthDaySplit
{
	MapRangeSubSpan interior[MAP_RANGE_MD_PERIODS];
	int			ninterior;
	MapRangeSubSpan boundary[MAP_RANGE_MD_BOUNDARY];
	int			nboundary;
} MapRangeMonthDaySplit;

/*
 * Shared month+day cover decision used by both plan-time un-veto and
 * bind-time map_try_combine_month_day().
 */
extern bool sift_agg_map_month_day_split_ok(const SiftPreaggMonthDaySplit *split);

/*
 * Split a disjoint non-month-aligned range_dim into interior full-month spans
 * and partial boundary-day spans across all periods. Returns true when full
 * interior calendar months strictly exceed boundary edge days.
 */
extern bool sift_agg_map_split_range_dim(const SiftStarDim *rdim, MapRangeMonthDaySplit *out);

/*
 * Build a shallow SiftStarDim view over a sorted subset of inclusive period
 * sub-spans using caller-provided buffers (safe with read-only DSM rdims).
 */
extern void sift_agg_map_build_sub_rdim(const SiftStarDim *orig, const MapRangeSubSpan *spans, int nspans,
										SiftStarDim *sub_out, uint32 *ord_buf,
										int64 *lo_buf, int64 *hi_buf, int64 *max_buf);

/*
 * Classify a granule's date zone against a split range_dim to choose between
 * direct month-grain preference, direct day-grain, or month+day combining.
 */
extern void sift_agg_map_classify_range_zone(const SiftStarDim *rdim, const MapRangeMonthDaySplit *rsplit,
											 const SiftZone *rz,
											 bool *skip_month, bool *prefer_month, bool *try_combine);

/*
 * Rewrite outer hull date bounds on range_leaf that are implied by
 * [hull_lo, hull_hi] so month-grain cubes see month-aligned predicates.
 * Returns true if preds[] was modified (caller restores *orig_preds_out).
 */
extern bool sift_agg_map_narrow_range_preds(MemoryContext cx, const SiftF2GranOffer *o,
											SiftColPred *preds, int npred, int range_leaf,
											int64 hull_lo, int64 hull_hi,
											SiftColValue *tmp_lo, SiftColValue *tmp_hi,
											SiftF2GranOffer *sub_o, SiftColPred **orig_preds_out);

/*
 * When a window has interior full calendar months plus partial edge days and
 * both a month-grain cube (vetoed as derived_shape) and a day-grain cube
 * (vetoed as cube_cost_exceeds_raw) exist, remove both from *veto_io and
 * return the month cube OID so bind-time stitching can combine them.
 */
extern Oid sift_agg_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel,
									   Relation heap, Relation base,
									   const SiftAggSpec *spec,
									   List *indexes,
									   double rows,
									   List **veto_io,
									   double *cover_share_out);

#endif
