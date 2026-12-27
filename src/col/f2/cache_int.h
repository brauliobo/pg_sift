#ifndef SIFT_COL_F2_CACHE_INT_H
#define SIFT_COL_F2_CACHE_INT_H

#include "col/f2/cache.h"
#include "col/f2/cube/map_meas.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/scope.h"

typedef struct SiftPlanScopeMap
{
	uint16		scope_ord;
	bool		loaded;
	bool		has_entity_month;
	bool		has_em_day_masks;
	bool		has_dsets;
	uint64		meta_gen;
	uint32		schema_hash;
	SiftScopeMapMeasures maps;
	bool		has_base_bins;
	SiftScopeBaseBins base_bins;
	int			nrings;
	int			ring_cols[SIFT_SCOPE_TOPK_RINGS_CAP];
	int			ndims;
	SiftScopeLayoutDim dims[SIFT_SCOPE_LAYOUT_DIMS];
	int			nrollups;
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint8		nlist_cubes;
	SiftScopeLayoutListCube list_cubes[SIFT_SCOPE_LAYOUT_LIST_CUBES];
} SiftPlanScopeMap;

typedef struct SiftPlanPreagg
{
	uint64		part_gen;
	BlockNumber header_blk;
	uint32		schema_hash;
	int			ncubes;
	uint64		cov_loaded;
	int			nphys;
	int16	   *phys;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	double		cov[SIFT_PREAGG_MAX_CUBES];
} SiftPlanPreagg;

#define SIFT_PLAN_ACT_ADOPT_IN	1
#define SIFT_PLAN_ACT_DELETE_CX 2
#define SIFT_PLAN_ACT_BATCH		16

typedef struct SiftPlanCtxAction
{
	uint8		kind;
	void	   *child;
	void	   *parent;
} SiftPlanCtxAction;

typedef struct SiftPlanViewState
{
	uint32		pins;
	bool		retired;
	void	   *card_cx;
	void	   *first_retired_card;
} SiftPlanViewState;

#endif
