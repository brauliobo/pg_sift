/*
 * col/f2/agg/preagg_lattice.h - unified cube-lattice physical cost equation over persisted per-cube stats.
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_LATTICE_H
#define SIFT_COL_F2_AGG_PREAGG_LATTICE_H

#include <float.h>

#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/v2_compat.h"

typedef struct SiftPreaggCubeStats
{
	uint64		bytes;			/* persisted on-disk cell bytes for this cube */
	double		est_cells;		/* estimated cell count for this cube */
	uint32		cell_size;		/* unpacked in-memory cell width */
	uint8		ndims;			/* cube dimensionality */
} SiftPreaggCubeStats;

static inline SiftPreaggCubeStats
sift_preagg_part_cube_stats(const SiftPreaggPart *pp, int k)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[k];
	const uint64 start = cd->cells_off;
	const uint64 end = (k + 1 < pp->hdr.ncubes)
		? (uint64) pp->cube[k + 1].gran_dir_off
		: (pp->hdr.dist_off > 0 ? pp->hdr.dist_off : pp->sec_len);
	const uint64 bytes = end > start ? end - start : 0;
	const uint32 mem_cell = (uint32) sift_pag_cell_size(cd);
	double		est_cells;

	if (sift_pag_layout_is_byte_dir(pp->wire_layout))
	{
		const double wire_est = Max((double) mem_cell * 0.5, 16.0);

		est_cells = bytes > 0 ? Max((double) bytes / wire_est, 1.0) : 0.0;
	}
	else
	{
		const uint32 wsize = sift_pag_layout_wire_cell_size(cd, pp->wire_layout);

		est_cells = wsize > 0 ? (double) bytes / (double) wsize : 0.0;
	}
	return (SiftPreaggCubeStats) {
		.bytes = bytes,
		.est_cells = est_cells,
		.cell_size = mem_cell,
		.ndims = cd->ndims
	};
}

typedef struct SiftPreaggCostInput
{
	double		cube_bytes;		/* persisted physical bytes of this cube (scaled by selectivity if granule) */
	double		est_cells;		/* estimated cells folded from this cube */
	double		uncovered_rows;	/* base rows not covered by this index (freshness / coverage gap) */
	double		boundary_rows;	/* hybrid range or stale-manifest boundary rows needing base scan / overlay */
	double		fallback_work;	/* physical granule/row-equivalent work for uncovered predicates or extra decodes */
	uint32		cell_size;		/* unpacked in-memory cell width (deterministic tie-break) */
	uint8		ndims;			/* cube dimensionality (deterministic tie-break) */
} SiftPreaggCostInput;

/*
 * Unified physical cost equation over persisted per-cube stats.
 * Lower is better. Units are row-scan equivalents:
 *   - base/uncovered/boundary/fallback work: 1.0 per base row scanned/overlaid
 *   - cube byte I/O: cube_bytes / sizeof(SiftPreaggGroupHdr)
 *   - cube cell fold work: est_cells
 *   - deterministic tie-break: lean dimensionality and cell width
 */
static inline double
sift_preagg_physical_cost(const SiftPreaggCostInput *in)
{
	const double io_work = in->cube_bytes / (double) sizeof(SiftPreaggGroupHdr);
	const double cell_work = in->est_cells;
	const double base_work = in->uncovered_rows + in->boundary_rows + in->fallback_work;
	const double tie_break = (double) in->ndims * 0.01 + (double) in->cell_size * 0.0001;

	const double empty_pen = in->cube_bytes <= 0.0 && in->est_cells <= 0.0 ? 1e12 : 0.0;

	return empty_pen + base_work + io_work + cell_work + tie_break;
}

static inline double
sift_preagg_fallback_work(int uncovered_nf_preds, bool elem_only, int extra_checks, double gran_rows)
{
	return (double) uncovered_nf_preds * (gran_rows * 0.25) +
		(elem_only ? gran_rows * 0.5 : 0.0) +
		(double) extra_checks * (gran_rows * 0.02);
}

#endif
