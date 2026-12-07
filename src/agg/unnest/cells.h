/*
 * agg/unnest/cells.h - the statements of a LATERAL unnest the cells of a cube of the elements answer, whatever the format that keeps the cube: a cell stands for the elements of a granule
 * that share the values of its dimensions, so it answers what the statement computes of those values alone. The keys, the derivations of them (left, CASE, coalesce, an arithmetic), the
 * clauses of the FILTER aggregates and the quals of the element read dimensions only; an aggregate counts the elements, counts a dimension, or reads a measure of the cube. The cells then go
 * through the derivations, the quals and the groups as the pairs of (row, element) do (sift_agg_pipe_cells).
 */
#ifndef SIFT_AGG_UNNEST_CELLS_H
#define SIFT_AGG_UNNEST_CELLS_H

#include "postgres.h"

#include "datatype/timestamp.h"

#include "agg/engine.h"
#include "agg/unnest/test.h"

struct SiftAggElemEval;

/*
 * ee: the quals of the element (NULL: none). True when the cells of a cube answer the spec; *dims, bit c: the element column c is one the cube must have as a dimension. The dimensions of a star
 * join may only keep the fact rows by one column of the table and give the statement nothing: the cells answer a granule whose rows the caller proves all join once
 */
extern bool sift_agg_elem_cells_ok(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims);
extern bool sift_agg_elem_cells_ok_f2(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims,
									  bool allow_vqual, bool allow_month);
/*
 * Of the element columns sift_agg_elem_cells_ok found, bit c: column c is read by FILTER clauses as it is and by nothing else of the statement (a key, a derivation, a qual of the element), so
 * that cells whose values of it are known to fall in classes the clauses cannot tell apart answer it with one value of each class
 */
extern uint64 sift_agg_elem_filter_only(const SiftAggSpec *spec, const SiftAggElemEval *ee);
extern int sift_agg_cells_vqual_absent_leaf(const SiftAggSpec *spec);

typedef enum SiftMonthUnit
{
	SIFT_MUNIT_MONTH = 0,
	SIFT_MUNIT_QUARTER = 1,
	SIFT_MUNIT_YEAR = 2
} SiftMonthUnit;

/* ---- two-level post-cube re-aggregation over per-fact element cubes ---- */

#define SIFT_TWO_CELLS_MAX_AGGS	64
#define SIFT_TWO_BIN_MAX_CLAUSES 4

typedef enum SiftTwoAggSrc
{
	STWO_AGG_NONE = 0,
	STWO_AGG_FACT_COUNT,		/* COUNT(*) or COUNT(non-null inner agg/id) -> fact_count */
	STWO_AGG_DIM_COUNT,			/* COUNT(elem_dim) -> dim nonnull ? fact_count : 0 */
	STWO_AGG_FACT_NONNULL,		/* COUNT(inner_avg/sum/min/max(ecol)) -> fact_meas.count_nonnull */
	STWO_AGG_FACT_AVG,			/* outer AVG/SUM/MIN/MAX of inner AVG(ecol) -> fact_meas */
	STWO_AGG_ELEM_SUM,			/* outer SUM(inner_sum(ecol)) -> elem meas */
	STWO_AGG_ELEM_SUM_AVG,		/* outer AVG(inner_sum(ecol)) -> sum from elem meas, n from fact_nonnull */
	STWO_AGG_ELEM_MINMAX,		/* outer MIN(inner_min(ecol)) or MAX(inner_max(ecol)) -> elem meas */
	STWO_AGG_ELEM_CNT_STAR,		/* outer SUM/AVG(inner_count_star) -> sum=row_count, n=fact_count */
	STWO_AGG_ELEM_CNT_COL,		/* outer SUM/AVG(inner_count(ecol)) -> sum=meas.count_nonnull, n=fact_count */
	STWO_AGG_BIN_COUNT,			/* outer COUNT(*)/COUNT(col) FILTER (WHERE bin_pred) -> bins / fact_bins */
	STWO_AGG_DIST_ATTR,			/* outer COUNT(DISTINCT row_attr) [FILTER (WHERE bin_pred)] -> dist_leaf */
	STWO_AGG_GROUPING			/* GROUPING(keys): metadata computed by SiftAggGroup */
} SiftTwoAggSrc;

typedef enum SiftTwoBinOp
{
	STWO_BOP_IS_NULL = 0,
	STWO_BOP_NOT_NULL,
	STWO_BOP_LT,
	STWO_BOP_LE,
	STWO_BOP_EQ,
	STWO_BOP_GE,
	STWO_BOP_GT,
	STWO_BOP_NE
} SiftTwoBinOp;

typedef struct SiftTwoBinPred
{
	int			ecol;			/* element column slot in inner_spec->ext->elem */
	int			nclauses;
	bool		is_or;
	bool		want_nonnull;	/* true for COUNT(col) / COUNT(DISTINCT col), false for COUNT(*) */
	uint8		op[SIFT_TWO_BIN_MAX_CLAUSES];
	double		val[SIFT_TWO_BIN_MAX_CLAUSES];
} SiftTwoBinPred;

typedef struct SiftTwoAggMap
{
	SiftTwoAggSrc src;
	int			ecol;			/* element column slot (for measure, dim, or bin) */
	int			inner_key;		/* inner_spec->key index (for STWO_AGG_DIST_ATTR) */
	bool		has_bin;
	bool		map_only_bin;	/* true when bin predicate came from inner SUM/MIN/MAX (exact on map cubes only) */
	SiftTwoBinPred bin;
} SiftTwoAggMap;

typedef struct SiftTwoCellsPlan
{
	uint64		inner_elem_dims;	/* bit c: element column c is in inner GROUP BY (must match cube dims exactly) */
	uint64		outer_dims;			/* bit c: element column c is read by outer keys or inner elem_where */
	int			key_ecol[SIFT_AGG_MAX_KEYS];
	int			month_key_idx;		/* outer key index for date_trunc('month', ...)::date, -1: none */
	uint64		rewrite_dist_id;	/* bit j: outer agg j is COUNT(DISTINCT id) rewritten to COUNT(*)/COUNT(case) */
	int			naggs;
	SiftTwoAggMap agg[SIFT_TWO_CELLS_MAX_AGGS];
} SiftTwoCellsPlan;

/*
 * True when an outer two-level aggregate over a single unnest arm can be answered granule-by-granule from per-fact element cubes (into outer's groups), falling back only for dirty/L0 granules.
 * id_attno: 1-based output column of the arm's subquery that is a single non-null unique row id (0: none).
 */
extern bool sift_agg_two_cells_plan(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
									const List *sub_tlist, const List *inner_tlist, int id_attno, SiftTwoCellsPlan *out);
extern bool sift_agg_two_cells_plan_f2(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
									   const List *sub_tlist, const List *inner_tlist, int id_attno,
									   bool allow_vqual, bool allow_month, int *month_key_idx_out,
									   SiftTwoCellsPlan *out);

/*
 * True when derive_idx in spec->derive is an SVD_PG_EXPR representing a shifted month key:
 *   (date_trunc('month', date_col::timestamptz)::date + rdim.iv)::date    (*iv_pay_out >= 0), or
 *   (date_trunc('month', date_col::timestamptz)::date + CONST_INTERVAL)::date (*iv_pay_out = -1, *const_iv_out set).
 */
extern bool sift_agg_shifted_month_derive(const SiftAggSpec *spec, int derive_idx, int rdim,
										  SiftAggCol *date_col_out, int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_month_expr_derive(const SiftAggSpec *spec, int derive_idx, int rdim,
									   SiftMonthUnit *unit_out, SiftAggCol *date_col_out,
									   int *iv_pay_out, Interval *const_iv_out);

#endif							/* SIFT_AGG_UNNEST_CELLS_H */
