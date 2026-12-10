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
	SiftPartBuf dist;
	uint32		flags;
	uint8		cube_flags[SIFT_PREAGG_MAX_CUBES];
};

#endif
