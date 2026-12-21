#ifndef SIFT_COL_F2_AGG_MAP_PREAGG_MONTH_DAY_H
#define SIFT_COL_F2_AGG_MAP_PREAGG_MONTH_DAY_H

#include "agg/cost/derived_preagg.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_source.h"

/*
 * Shared month+day cover decision used by both plan-time un-veto and
 * bind-time map_try_combine_month_day().
 */
extern bool sift_agg_map_month_day_split_ok(const SiftPreaggMonthDaySplit *split);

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
