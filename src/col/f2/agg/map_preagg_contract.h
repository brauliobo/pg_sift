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

/* Preferred stored preagg OID for a map/element unnest spec (derived_preagg takes precedence over derived_list_preagg). */
static inline Oid
sift_agg_map_preagg_preferred(const SiftAggSpec *spec)
{
	if (spec == NULL)
		return InvalidOid;
	return OidIsValid(spec->derived_preagg) ? spec->derived_preagg : spec->derived_list_preagg;
}

#endif							/* SIFT_COL_F2_AGG_MAP_PREAGG_CONTRACT_H */
