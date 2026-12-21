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
extern int sift_agg_dist_notnull_elem(const SiftAggSpec *spec, int fclause);
extern int sift_agg_cells_vqual_absent_leaf(const Node *clause);
extern const Var *sift_agg_cells_vqual_dict_var(const Node *clause);

typedef enum SiftMonthUnit
{
	SIFT_MUNIT_MONTH = 0,
	SIFT_MUNIT_QUARTER = 1,
	SIFT_MUNIT_YEAR = 2,
	SIFT_MUNIT_DAY = 3,
	SIFT_MUNIT_WEEK = 4
} SiftMonthUnit;

extern int64 sift_agg_month_unit_stride(SiftMonthUnit unit);
extern bool sift_agg_shift_interval_ok(const Interval *iv);
extern bool sift_agg_shift_date(int32 d0, const Interval *iv, int32 *out);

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

extern bool sift_agg_month_expr_derive(const SiftAggSpec *spec, int derive_idx, int rdim,
									   SiftMonthUnit *unit_out, SiftAggCol *date_col_out,
									   int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_month_invariant_derive(const SiftAggSpec *spec, int derive_idx);

#endif							/* SIFT_AGG_UNNEST_CELLS_H */
