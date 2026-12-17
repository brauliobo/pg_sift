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

extern bool sift_agg_lat_levels_walker(Node *n, SiftAggLatLevels *r);
extern SiftAggLatLevels sift_agg_lat_levels_of(Node *n);
extern Node *sift_agg_lat_lift_columns(Node *n, SiftAggLatLift *l);

extern bool sift_agg_lateral_memo_find_dim(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
										   Index relid, const Index *map, int map_len, const Bitmapset *attrs,
										   bool unread, SiftAggLateralDim *out, bool *ok_out);
extern void sift_agg_lateral_memo_put_dim(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
										  Index relid, const Index *map, int map_len, const Bitmapset *attrs,
										  bool unread, bool ok, const SiftAggLateralDim *dim);
extern bool sift_agg_lateral_memo_find_keyed(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
											 Index relid, const Index *map, int map_len, const Bitmapset *attrs,
											 const RelOptInfo *fact, bool has_elem, const List *rels,
											 const List *kquals, SiftAggLateralDim *out, bool *ok_out);
extern void sift_agg_lateral_memo_put_keyed(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
											Index relid, const Index *map, int map_len, const Bitmapset *attrs,
											const RelOptInfo *fact, bool has_elem, const List *rels,
											List *kquals, bool ok, const SiftAggLateralDim *dim);

#ifdef SIFT_TESTING
extern void sift_agg_lateral_memo_note_dim_plan(void);
extern void sift_agg_lateral_memo_note_keyed_plan(void);
#endif

#endif							/* SIFT_AGG_LATERAL_MEMO_H */
