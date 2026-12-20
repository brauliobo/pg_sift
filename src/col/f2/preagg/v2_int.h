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

extern void sift_preagg_check_places(Relation rel, const SiftPart *part, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout, uint64 len);
extern void sift_preagg_check_cubes(Relation rel, const SiftPart *part, uint16 tag, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout,
									const SiftPreaggCubeDesc *cd, uint64 len, int nvirtual);
extern void sift_preagg_check_sketches(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches);
extern void sift_preagg_check_granule_dir(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
										  const uint32 *dir, uint32 ng, uint64 len);
extern bool sift_preagg_v2_cube_granule(const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches,
										 const SiftColIn *cols, int ncols, int nrows,
										 const SiftDictEnc *const *dicts, const bool *selected,
										 const SiftPreaggPlan *plan, SiftPartBuf *cells,
										 SiftPartBuf *dist, uint32 *ncells_out, uint8 *cflags_out);

#endif
