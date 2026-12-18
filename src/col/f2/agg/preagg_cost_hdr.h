#ifndef SIFT_COL_F2_AGG_PREAGG_COST_HDR_H
#define SIFT_COL_F2_AGG_PREAGG_COST_HDR_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/cost_synopsis.h"
#include "col/f2/preagg/family_meta.h"
#include "col/f2/preagg/v2.h"

typedef struct PreaggCubeStatsCache
{
	int			ncubes;
	uint64		cube_bytes[SIFT_PREAGG_MAX_CUBES];
	double		cube_cells[SIFT_PREAGG_MAX_CUBES];
	uint32		soa_blocks[SIFT_PREAGG_MAX_CUBES];	/* sampled decode blocks, 0: unknown */
	uint32		lead_keys[SIFT_PREAGG_MAX_CUBES];	/* distinct leading keys per sampled block, summed */
	uint64		total_cube_bytes;
	uint64		sample_part_bytes;
	bool		valid;
} PreaggCubeStatsCache;

extern bool sift_agg_preagg_cached_header(Relation index, const SiftColMetaPageData *meta,
										  const SiftPreaggCostSynopsis *syn,
										  SiftDerivedLinkHeader *out, PreaggCubeStatsCache *stats_out);
extern bool sift_agg_preagg_cached_family_meta(Relation index, const SiftColMetaPageData *meta,
											   bool is_global, SiftPreaggFamilyMeta *out);

#endif
