/*
 * col/f2/agg/preagg_lattice.h - unified cube-lattice physical cost equation over persisted per-cube stats.
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_LATTICE_H
#define SIFT_COL_F2_AGG_PREAGG_LATTICE_H

#include <float.h>
#include <math.h>

#include "agg/datum.h"
#include "col/api/schema.h"
#include "col/f2/preagg/delta.h"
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

/*
 * Finest temporal bucket granularity present in cube cd (0 = no time dim,
 * larger = finer grain). Used to prefer a matching coarse cube over a denser
 * finer cube when coverage ties.
 */
static inline uint8
sift_preagg_cube_time_grain(const SiftPreaggCubeDesc *cd, const SiftColSchema *schema)
{
	uint8		finest = 0;

	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimKind kind = cd->dim_kind[d];
		uint8		g = 0;

		if (kind == SIFT_PDIM_MONTH)
			g = 3;
		else if (kind == SIFT_PDIM_INT64 && schema != NULL && cd->dim_leaf[d] < schema->ncols)
		{
			const SiftColType ct = schema->cols[cd->dim_leaf[d]].type;

			if (ct == SIFT_COLT_DATE)
				g = 5;
			else if (ct == SIFT_COLT_TIMESTAMP || ct == SIFT_COLT_TIMESTAMPTZ)
				g = 8;
		}
		else
			switch (sift_preagg_trunc_stride(kind))
			{
				case SIFT_DATEBIN_YEAR:
					g = 1;
					break;
				case SIFT_DATEBIN_QUARTER:
					g = 2;
					break;
				case SIFT_DATEBIN_MONTH:
					g = 3;
					break;
				case SIFT_DATEBIN_WEEK:
					g = 4;
					break;
				case SIFT_DATEBIN_DAY:
					g = 5;
					break;
				case SIFT_DATEBIN_HOUR:
					g = 6;
					break;
				case SIFT_DATEBIN_MINUTE:
					g = 7;
					break;
				default:
					break;
			}
		if (g > finest)
			finest = g;
	}
	return finest;
}

/*
 * Medians of scripts/bench/preagg-cell-cost.sh, in raw element work (SIFT_PREAGG_RAW_ELEM_WORK per member or row a raw
 * read aggregates): the decode work of a cell over the shape formula of sift_preagg_elem_cube_per_cell, that of a cell
 * a filtered read decodes over a whole read's, and the raw work of a row a filter drops. A matched row carries
 * SIFT_PREAGG_RAW_ROW_ELEMS elements until a scan measures its member density.
 */
#define SIFT_PREAGG_RAW_ELEM_WORK 1.6
#define SIFT_PREAGG_CELL_DECODE_SCALE 3.75
#define SIFT_PREAGG_FILTERED_CELL_SHARE 0.28
#define SIFT_PREAGG_RAW_ROW_WORK 2.45
#define SIFT_PREAGG_RAW_ROW_ELEMS 2.5

static inline double
sift_preagg_elem_cube_per_cell(const SiftPreaggCubeDesc *cd, bool has_dist)
{
	double		per_cell = 0.75 + 0.10 * Max((double) cd->ndims, 1.0);

	if (has_dist)
		per_cell += 0.10;
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 || cd->dim_kind[d] == SIFT_PDIM_IMAGE32)
			per_cell += 0.05;
	return per_cell * SIFT_PREAGG_CELL_DECODE_SCALE;
}

/*
 * The cells one arm decodes from a cube when a bound keeps a fraction of the cube's leading-dimension keys. Cells
 * sort by their dimensions, so a block holding k distinct leading keys decodes unless the bound drops all k.
 */
typedef struct SiftPreaggCubeRead
{
	double		cells;			/* cells of the cube */
	uint32		blocks;			/* sampled decode blocks, 0: unknown, every cell decodes */
	uint32		lead_keys;		/* distinct leading keys per sampled block, summed */
	double		lead_sel;		/* fraction of the leading keys the bound keeps */
} SiftPreaggCubeRead;

/* Work of reading and checking one summary page, in raw element work like sift_preagg_elem_cube_per_cell. */
#define SIFT_PREAGG_PAGE_READ_WORK 750.0

static inline double
sift_preagg_cube_read_cells(const SiftPreaggCubeRead *r)
{
	const double keys_per_block = r->blocks > 0 ? (double) r->lead_keys / (double) r->blocks : 0.0;

	if (keys_per_block <= 0.0 || r->lead_sel >= 1.0)
		return r->cells;
	return r->cells * (1.0 - pow(1.0 - Max(r->lead_sel, 0.0), keys_per_block));
}

/* PG cost per unit of sift_preagg_stored_read_work. */
#define SIFT_PREAGG_STORED_WORK_COST 0.000192

/* Work of a stored read: every page of the summaries it opens plus the cells its arms decode. */
static inline double
sift_preagg_stored_read_work(double pages, double decode_work)
{
	return pages * SIFT_PREAGG_PAGE_READ_WORK + decode_work;
}

/* Raw work of reading base_rows rows: the rows a filter drops, then the elements of the match_frac it keeps */
static inline double
sift_preagg_elem_raw_budget(uint64 base_rows, double match_frac, double row_elems)
{
	const double rows = (double) base_rows;
	const double frac = match_frac < 0.01 ? 0.01 : (match_frac > 1.0 ? 1.0 : match_frac);

	return rows * (1.0 - frac) * SIFT_PREAGG_RAW_ROW_WORK + rows * frac * row_elems * SIFT_PREAGG_RAW_ELEM_WORK;
}

static inline double
sift_preagg_elem_live_probe_work(uint64 base_rows, bool has_live_rows)
{
	return has_live_rows ? (double) base_rows * 0.25 : 0.0;
}

typedef struct SiftMapPreaggWorkEst
{
	double		visited_rows;
	double		kept_cells;
	double		cell_work;
	double		raw_budget;
	bool		exceeds_raw;
} SiftMapPreaggWorkEst;

/*
 * Pruned cube cell estimate shared between plan-time costing and runtime
 * pre-open budgeting so both stages scale stored cells by the same pruned-row
 * share that sized the raw budget.
 */
static inline double
sift_preagg_pruned_cells(double total_cells, double pruned_share, double min_cells)
{
	const double share = pruned_share > 0.0 && pruned_share < 1.0 ? pruned_share : 1.0;
	const double est = total_cells * share;

	return est < min_cells ? min_cells : est;
}

static inline SiftMapPreaggWorkEst
sift_preagg_elem_work_est(const SiftPreaggCubeDesc *cd, uint64 base_rows,
						  double match_frac, double row_elems, double kept_cells, bool has_dist)
{
	SiftMapPreaggWorkEst est;

	est.visited_rows = (double) base_rows;
	est.kept_cells = kept_cells;
	est.cell_work = kept_cells * sift_preagg_elem_cube_per_cell(cd, has_dist);
	est.raw_budget = sift_preagg_elem_raw_budget(base_rows, match_frac, row_elems);
	est.exceeds_raw = kept_cells >= 64.0 && est.raw_budget > 0.0 && est.cell_work >= est.raw_budget;
	return est;
}

/* Filtered SoA read: matched cells decode fully; non-matching cells in kept blocks pay SIFT_PREAGG_FILTERED_CELL_SHARE. */
static inline SiftMapPreaggWorkEst
sift_preagg_elem_filtered_work_est(const SiftPreaggCubeDesc *cd, uint64 base_rows,
								   double match_frac, double row_elems, double kept_cells,
								   double matched_cells, bool has_dist)
{
	SiftMapPreaggWorkEst est = sift_preagg_elem_work_est(cd, base_rows, match_frac, row_elems, kept_cells, has_dist);
	const double per_cell = sift_preagg_elem_cube_per_cell(cd, has_dist);
	const double matched = kept_cells < matched_cells ? kept_cells : matched_cells;

	est.cell_work = matched * per_cell + (kept_cells - matched) * per_cell * SIFT_PREAGG_FILTERED_CELL_SHARE;
	est.exceeds_raw = kept_cells >= 64.0 && est.raw_budget > 0.0 && est.cell_work >= est.raw_budget;
	return est;
}

/*
 * Return true when decoding ncells of element cube cd (aggregating total_elems
 * raw elements, or base_rows if unavailable) is cheaper than scanning raw.
 */
static inline bool
sift_preagg_elem_cube_beats_raw(const SiftPreaggCubeDesc *cd, uint32 ncells,
								uint64 total_elems, uint64 base_rows, bool has_dist)
{
	const double elems = (double) (total_elems > 0 ? total_elems : base_rows);

	if (ncells < 64 || elems <= 0.0)
		return true;
	return (double) ncells * sift_preagg_elem_cube_per_cell(cd, has_dist) < elems * SIFT_PREAGG_RAW_ELEM_WORK;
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

static inline bool
sift_preagg_is_month_dim(SiftPreaggDimKind kind)
{
	return kind == SIFT_PDIM_MONTH ||
		kind == SIFT_PDIM_DATE_MONTH ||
		kind == SIFT_PDIM_TS_MONTH;
}

static inline bool
sift_preagg_is_month_dim_for_col(SiftPreaggDimKind kind, SiftColType ct)
{
	if (ct == SIFT_COLT_DATE)
		return kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH;
	if (ct == SIFT_COLT_TIMESTAMP || ct == SIFT_COLT_TIMESTAMPTZ)
		return kind == SIFT_PDIM_TS_MONTH;
	return sift_preagg_is_month_dim(kind);
}

static inline SiftPreaggDimKind
sift_preagg_day_dim_for_col(SiftColType ct)
{
	if (ct == SIFT_COLT_DATE)
		return SIFT_PDIM_DATE_DAY;
	if (ct == SIFT_COLT_TIMESTAMP || ct == SIFT_COLT_TIMESTAMPTZ)
		return SIFT_PDIM_TS_DAY;
	return (SiftPreaggDimKind) 0;
}

static inline bool
sift_preagg_cube_has_day_or_month_dim(const SiftPreaggCubeDesc *cd,
									  const SiftColSchema *schema,
									  int leaf, bool day_ok, bool month_ok)
{
	const SiftColType		ct = schema->cols[leaf].type;
	const SiftPreaggDimKind day_kind = day_ok ? sift_preagg_day_dim_for_col(ct) : (SiftPreaggDimKind) 0;

	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimKind k = cd->dim_kind[d];

		if (cd->dim_leaf[d] != leaf)
			continue;
		if (day_kind != 0 && k == day_kind)
			return true;
		if (month_ok && sift_preagg_is_month_dim_for_col(k, ct))
			return true;
	}
	return false;
}

#endif
