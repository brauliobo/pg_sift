#ifndef SIFT_AGG_LATERAL_MEMO_H
#define SIFT_AGG_LATERAL_MEMO_H

#include "postgres.h"

#include "nodes/bitmapset.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"

#include "agg/lateral_plan.h"

typedef struct SiftAggLatLevels
{
	bool		local;
	bool		up1;
	bool		up2;
	bool		deeper;
} SiftAggLatLevels;

typedef struct SiftAggLatLift
{
	const Index *map;
	bool		ok;
} SiftAggLatLift;

typedef Query *(*SiftAggLatSupersetFn) (const Bitmapset *attrs, void *arg);

typedef struct SiftAggLatDimPlan
{
	PlannerInfo *sub;
	Path	   *subpath;
} SiftAggLatDimPlan;

typedef struct SiftAggLatKeyedPlan
{
	PlannerInfo *planned;
	Path	   *final_path;
	Path	   *outerjoinpath;
	Cost		run_cost;
} SiftAggLatKeyedPlan;

#endif							/* SIFT_AGG_LATERAL_MEMO_H */
