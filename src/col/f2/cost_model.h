/*
 * col/f2/cost_model.h - the arithmetic of what a scan of an index of format major 2 costs, in the cost parameters of PostgreSQL itself (seq_page_cost, cpu_operator_cost, cpu_index_tuple_cost) and
 * nothing fitted to a machine: the share of the index the key marks and the time window leave, the bytes a scan reads when the columns of its filters are decoded first and the others only for the
 * rows that survive them (PREWHERE), the operators it spends on them, and what a star join adds. The scan of the index (f2_cost.c) and the aggregate path (agg/cost/cost.c) both price through here.
 *
 * Portable: only core/host.h.
 */
#ifndef SIFT_COL_F2_COST_MODEL_H
#define SIFT_COL_F2_COST_MODEL_H

#include "core/host.h"

#define SIFT_COST_GRANULE_ROWS	8192.0

typedef struct SiftScanCostIn
{
	double		seq_page_cost;
	double		random_page_cost;	/* 0: same as seq_page_cost */
	double		shared_buffers;		/* pages; 0: no buffer-pool spillover pricing */
	double		cpu_operator_cost;
	double		cpu_index_tuple_cost;
	double		block_size;
	double		total_rows;		/* the live rows of the index */
	double		total_bytes;	/* what the parts of the index take */
	double		total_granules;
	double		parts_surv;		/* the parts the time window leaves */
	double		f_prune;		/* the share of the granules the marks and the window leave */
	double		sel;			/* the share of the rows that pass every qual */
	double		filt_ops;		/* operators per row on the filter columns */
	int			n_rest;			/* the columns read for the rows that pass them */
	double		filt_share;		/* of the bytes of a row: those of the filter columns, and of the others read */
	double		rest_share;
	double		sel_lead;		/* what the most selective filter on a chunk leaves of the rows it is run on */
	double		io_reuse;		/* (0, 1]: the share of the page reads the pages of an earlier loop do not save (1 for one loop) */
	bool		index_only;
	bool		rescan;			/* a probe of a nested loop: the index is open and its plan read, only the parts are opened again */
} SiftScanCostIn;

typedef struct SiftScanCost
{
	double		startup;
	double		total;
	double		bytes_read;
	double		rows_read;
} SiftScanCost;

static inline double
sift_cost_clamp(double v, double lo, double hi)
{
	return v < lo ? lo : v > hi ? hi : v;
}

/* sift_f2_wire::scan_cost: the probability a granule hits a scattered IN list of row selectivity sel, the share of the granules left, and the price */
extern double sift_scattered_in_hit(double sel);
extern void sift_scan_cost_of(const SiftScanCostIn *in, SiftScanCost *out);

static inline SiftScanCost
sift_scan_cost(const SiftScanCostIn *in)
{
	SiftScanCost out;

	sift_scan_cost_of(in, &out);
	return out;
}

#endif							/* SIFT_COL_F2_COST_MODEL_H */
