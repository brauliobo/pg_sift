/*
 * col/f2/agg/preagg_lattice.h - unified cube-lattice physical cost equation over persisted per-cube stats.
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_LATTICE_H
#define SIFT_COL_F2_AGG_PREAGG_LATTICE_H

#include <float.h>
#include <math.h>

#include "agg/ffi.h"
#include "col/api/schema.h"
#include "col/f2/preagg/ffi.h"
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

static inline SiftPreaggReads
sift_agg_preagg_reads_for_aggs(const SiftPreaggCubeDesc *cd, const SiftAggCall *aggs, int naggs,
							   const int *meas_idx, int nn_meas, bool has_bin, bool has_dist, bool per_fact)
{
	SiftPreaggReads reads = {.dist = has_dist ? ~UINT32_C(0) : 0,.per_fact = per_fact};

	for (int j = 0; j < naggs; j++)
	{
		const int	meas = meas_idx[j];
		const SiftAggCall *a = &aggs[j];

		if (meas >= 0 && meas < SIFT_PREAGG_MAX_MEAS)
		{
			const uint32 bit = UINT32_C(1) << meas;

			reads.meas |= bit;
			if (a->kind == SAGG_MIN || a->kind == SAGG_MAX || a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
				reads.minmax |= bit;
			if ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64)
				reads.float_sum |= bit;
		}
	}
	if (nn_meas >= 0 && nn_meas < SIFT_PREAGG_MAX_MEAS)
		reads.meas |= UINT32_C(1) << nn_meas;
	if (has_bin && cd->bin_meas > 0)
		reads.meas |= UINT32_C(1) << (cd->bin_meas - 1);
	return reads;
}

#endif
