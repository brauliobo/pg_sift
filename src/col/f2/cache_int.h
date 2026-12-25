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

extern uint64 sift_rs_plan_cache_register(void *snap_cx);
extern bool sift_rs_plan_cache_pin(uint64 snap_id, SiftPlanViewState *state_out);
extern size_t sift_rs_plan_cache_unpin(uint64 snap_id, bool *deleted_out, bool *became_unpinned_live_out,
									   SiftPlanViewState *state_out, SiftPlanCtxAction *acts, size_t cap, bool *more_out);
extern bool sift_rs_plan_cache_mark_live(uint64 snap_id, SiftPlanViewState *state_out);
extern bool sift_rs_plan_cache_unlink_for_refresh(uint64 snap_id, SiftPlanViewState *state_out);
extern bool sift_rs_plan_cache_mark_private(uint64 snap_id, bool drop_temp_pin, SiftPlanViewState *state_out);
extern size_t sift_rs_plan_cache_retire(uint64 snap_id, bool *deleted_out, bool *still_pinned_out,
										SiftPlanViewState *state_out, SiftPlanCtxAction *acts, size_t cap, bool *more_out);
extern size_t sift_rs_plan_cache_replace_card(uint64 snap_id, void *new_card_cx,
											  SiftPlanViewState *state_out, SiftPlanCtxAction *acts, size_t cap, bool *more_out);
extern size_t sift_rs_plan_cache_share_card(uint64 from_snap_id, uint64 to_snap_id, void *shared_parent,
											SiftPlanViewState *to_state_out, SiftPlanCtxAction *acts, size_t cap, bool *more_out);
extern size_t sift_rs_plan_cache_on_context_deleted(uint64 snap_id, SiftPlanCtxAction *acts, size_t cap, bool *more_out);
extern size_t sift_rs_plan_cache_drain_actions(SiftPlanCtxAction *acts, size_t cap, bool *more_out);
extern bool sift_rs_plan_cache_is_pinned(uint64 snap_id);
extern bool sift_rs_plan_cache_is_retired(uint64 snap_id);

extern void sift_plan_snapshot_account(SiftPlanSnapshot *s);
extern void sift_plan_card_replace(SiftPlanSnapshot *s, MemoryContext card_cx);

#endif
