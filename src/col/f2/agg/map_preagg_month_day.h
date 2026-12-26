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
