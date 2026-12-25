/*
 * col/f2/agg/map_preagg_contract.h - shared map/element sift_preagg eligibility and cube-matching contract
 * used by planner (preagg_plan.c / preagg_cost.c), ordinary unnest (map_preagg.c / map_preagg_bind.c),
 * and fused UNION ALL arms (unnest/arms.c).
 */
#ifndef SIFT_COL_F2_AGG_MAP_PREAGG_CONTRACT_H
#define SIFT_COL_F2_AGG_MAP_PREAGG_CONTRACT_H

#include "agg/engine.h"
#include "agg/refuse.h"
#include "agg/unnest/cells.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/preagg/am.h"

/* Dimension and calendar coverage properties of a matched map/element preagg cube. */
typedef struct SiftMapCubeCoverage
{
	bool		dim_direct;		/* every required fact dim is directly in the cube (no zone-const fallback) */
	bool		cal_aligned;	/* cube calendar grain matches query date range bounds */
	AggRefusal	refuse;			/* planner refusal reason when no cube matches */
} SiftMapCubeCoverage;

/* Spec-level eligibility for ordinary map/element preagg (without list_lookup). */
extern bool sift_agg_map_preagg_spec_ok(const SiftAggSpec *spec, const SiftAggElemEval *eev, uint64 *dims_out);

/* Preferred stored preagg OID for a map/element unnest spec (derived_preagg takes precedence over derived_list_preagg). */
static inline Oid
sift_agg_map_preagg_preferred(const SiftAggSpec *spec)
{
	if (spec == NULL)
		return InvalidOid;
	return OidIsValid(spec->derived_preagg) ? spec->derived_preagg : spec->derived_list_preagg;
}

/*
 * Cheap required-dimension check shared between planner and execution before opening summary storage:
 * rejects cubes missing required non-zone-const fact dimensions (such as absent text grouping dimensions)
 * while retaining integer constant-zone fallback candidates.
 */
extern bool sift_agg_map_cube_req_dims_ok(const SiftAggSpec *spec, Relation base,
										  const SiftColSchema *schema, const int *first,
										  const SiftPreaggCubeDesc *cd, bool *dim_direct_out);
extern bool sift_agg_map_layout_req_dims_ok(const SiftAggSpec *spec, Relation base,
											const SiftColSchema *schema,
											const SiftPreaggBindLayout *layout);

/*
 * Planner-side cube matching against a SiftPreaggIndexSpec (ordinary map/element preagg, definition->lookup.decl == NULL).
 * Returns true and sets *matched_cube to the best matching cube ordinal when at least one cube satisfies the spec.
 */
extern bool sift_agg_map_preagg_plan_match(const SiftAggSpec *spec, Relation base,
										   const SiftPreaggIndexSpec *definition,
										   const SiftPreaggCubeStats *cube_stats,
										   int *matched_cube,
										   SiftMapCubeCoverage *cov_out);

#endif							/* SIFT_COL_F2_AGG_MAP_PREAGG_CONTRACT_H */
