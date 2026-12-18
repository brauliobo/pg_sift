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

extern bool sift_agg_lat_levels_walker(Node *n, SiftAggLatLevels *r);
extern SiftAggLatLevels sift_agg_lat_levels_of(Node *n);
extern Node *sift_agg_lat_lift_columns(Node *n, SiftAggLatLift *l);

extern bool sift_agg_lateral_memo_find_dim(PlannerInfo *root, const Query *dq, Oid ix_oid,
										   const Bitmapset *attrs, bool unread, bool ranked,
										   SiftAggLatSupersetFn build_sup, void *sup_arg,
										   SiftAggLatDimPlan *out, bool *ok_out);
extern void sift_agg_lateral_memo_put_dim(PlannerInfo *root, const Query *dq, Oid ix_oid,
										  const Bitmapset *attrs, bool unread, bool ranked,
										  bool ok, const SiftAggLatDimPlan *plan);
extern bool sift_agg_lateral_memo_plan_keyed(PlannerInfo *root, Query *kq, const Query *keys,
											 const Bitmapset *attrs, const char *aliasname,
											 SiftAggLatSupersetFn build_sup, void *sup_arg,
											 SiftAggLatKeyedPlan *out);

#ifdef SIFT_TESTING
extern void sift_agg_lateral_memo_note_dim_plan(void);
#endif

#endif							/* SIFT_AGG_LATERAL_MEMO_H */
