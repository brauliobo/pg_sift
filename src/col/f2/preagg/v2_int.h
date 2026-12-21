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

extern void sift_preagg_check_places(Relation rel, const SiftPart *part, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout, uint64 len);
extern void sift_preagg_check_cubes(Relation rel, const SiftPart *part, uint16 tag, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout,
									const SiftPreaggCubeDesc *cd, uint64 len, int nvirtual);
extern void sift_preagg_check_sketches(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches);
extern void sift_preagg_check_granule_dir(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
										  const uint32 *dir, uint32 ng, uint64 len);
extern bool sift_preagg_v2_cube_granule(const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches,
										 const SiftColIn *cols, int ncols, int nrows,
										 const SiftDictEnc *const *dicts, const bool *selected,
										 const SiftPreaggPlan *plan, SiftPreaggBudget *budget, SiftPartBuf *cells,
										 SiftPartBuf *dist, uint32 *ncells_out, uint8 *cflags_out);

/* the bytes of the cells of cube k, sealed or not */
static inline uint64
sift_preagg_build_cube_bytes(const SiftPreaggBuild *b, int k)
{
	return (uint64) b->ncells[k] * sift_pag_cell_size(&b->plan.cube[k]);
}

extern void sift_preagg_build_stage_run(int alg, SiftPartBuf *staged, SiftPartBuf *scratch, const char *cells, uint64 bytes);
extern char *sift_preagg_build_granule_cells(const SiftPreaggBuild *b, int k, uint32 g, SiftPartBuf *scratch);
extern void sift_preagg_build_seal(SiftPreaggBuild *b, uint32 ng);
/* sift_preagg_v2_bytes_fit for the cells of the build, extra bytes more in cube grown (-1: none) */
extern bool sift_preagg_build_fits(const SiftPreaggBuild *b, uint32 ng, const SiftPartBuf *dist, int grown, uint64 extra, uint64 ncells);

#endif
