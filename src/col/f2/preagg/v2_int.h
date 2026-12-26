#ifndef SIFT_PREAGG_V2_INT_H
#define SIFT_PREAGG_V2_INT_H

#include "col/f2/preagg/v2.h"

struct SiftPreaggBuild
{
	MemoryContext cx;
	MemoryContext gcx;
	SiftPreaggPlan plan;
	uint32		ng;
	SiftPreaggBudget own;
	SiftPreaggBudget *budget;
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES];
	uint32	   *first[SIFT_PREAGG_MAX_CUBES];
	uint32		ncells[SIFT_PREAGG_MAX_CUBES];
	uint64		cube_elems[SIFT_PREAGG_MAX_CUBES];
	uint64		member_rows;
	SiftPartBuf dist;
	uint32		flags;
	uint8		cube_flags[SIFT_PREAGG_MAX_CUBES];
	int			stage_alg;		/* SIFT_CC_ALG_NONE: the cells stay as they are built */
	uint32		sealed;			/* the cells of granules [0, sealed) are staged; cells[k] holds those from first[k][sealed] on */
	SiftPartBuf staged[SIFT_PREAGG_MAX_CUBES];	/* the cells of each sealed granule, compressed one granule at a time */
	uint64	   *staged_at[SIFT_PREAGG_MAX_CUBES];	/* granule g is staged[k] bytes [staged_at[k][g], staged_at[k][g + 1]) */
	uint32	   *const *rank;	/* at finish, the dimension leaves rank_base + i map their codes through rank[i] (sift_preagg_v2_rank_leaves) */
	uint32		rank_n[2];
	int			rank_base;
	int8		rank_dim[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_DIMS];
#ifdef SIFT_TESTING
	bool		reverse_dims;
#endif
};

#endif
