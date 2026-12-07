/*
 * agg/unnest/cells_two.h - extended two-level post-cube re-aggregation plan shared by agg/unnest/cells_two.c, agg/two/exec.c, and col/f2/agg/two_preagg*.
 */
#ifndef SIFT_AGG_UNNEST_CELLS_TWO_H
#define SIFT_AGG_UNNEST_CELLS_TWO_H

#include "postgres.h"

#include "access/tupdesc.h"
#include "datatype/timestamp.h"

#include "agg/unnest/cells.h"

struct TwoHash;

#define SIFT_TWO_EXT_MAGIC UINT32_C(0x54574F32)

typedef enum SiftTwoKeyKind
{
	STWO_KEY_NONE = 0,
	STWO_KEY_ELEM,				/* element column slot (idx = elem col) */
	STWO_KEY_RDIM_PAY,			/* range dim payload (idx = pay slot) */
	STWO_KEY_MONTH,				/* bare date_trunc('month', date_col)::date */
	STWO_KEY_SHIFTED_MONTH,		/* shifted month derive (date_col + iv) */
	STWO_KEY_ATTR,				/* inner SAGG_SRC_ATTR key (idx = inner key index) */
	STWO_KEY_DIM,				/* inner SAGG_SRC_DIM lookup key (dim, pay) */
	STWO_KEY_JEXPR,				/* inner x->jexpr[idx] */
	STWO_KEY_DERIVE,			/* inner SVD_PG_EXPR inner->derive[idx] */
	STWO_KEY_CONST,				/* resolved Const (NULL or constant value) */
	STWO_KEY_SPINE				/* outer key reading OUTER_VAR spine tuple */
} SiftTwoKeyKind;

typedef struct SiftTwoKeyPlan
{
	uint8		kind;
	int			idx;
	int			dim;
	int			pay;
	AttrNumber	attno;			/* 1-based arm output column (spine_keys) */
} SiftTwoKeyPlan;

typedef struct SiftTwoExtPlan
{
	SiftTwoCellsPlan base;
	uint32		magic;
	SiftTwoKeyPlan keys[SIFT_AGG_MAX_KEYS];
	int			n_spine_keys;
	SiftTwoKeyPlan spine_keys[SIFT_STAR_MAX_KEYS];
	bool		has_month;
	bool		month_shifted;
	SiftMonthUnit month_unit;
	SiftAggCol	month_date_col;
	int			month_date_rcol; /* >= 0: x->rcol slot for shifted jexpr; -1: pgexpr derive */
	int			month_iv_pay;	/* >= 0: rdim payload col; -1: month_const_iv */
	Interval	month_const_iv;
	uint64		elem_where_cols;	/* elem_where columns required as cube dims */
	uint64		elem_notnull_cols;	/* <= 1 measure col tested solely by IS NOT NULL */
	int			filter_ecol;	/* companion filter element column (-1: none) */
	int			agg_fclause[SIFT_TWO_CELLS_MAX_AGGS]; /* >0: inner filter idx */
	int			lookup_dim;		/* inner SAGG_J_INNER_EQUI lookup dim (-1: none) */
	uint32		lookup_pay_mask;
	uint32		common_lookup_pay_mask;
	bool		has_lookup_jexpr;
	uint32		jexpr_mask;
	uint32		derive_mask;
	struct TwoHash *spine_hash;
	TupleDesc	arm_desc;
	const List *outer_inputs;
	const List *spine_cell_keys;
	int			nconsts;
	const struct Const *consts[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS];
} SiftTwoExtPlan;

extern bool sift_agg_two_ext_plan_f2(const SiftAggSpec *outer, const List *outer_inputs,
									 const SiftAggSpec *inner, const List *sub_tlist,
									 const List *inner_tlist, int id_attno,
									 bool allow_vqual, bool allow_month,
									 const List *spine_cell_keys, const List *spine_join_keys,
									 SiftTwoExtPlan *out);

#endif							/* SIFT_AGG_UNNEST_CELLS_TWO_H */
