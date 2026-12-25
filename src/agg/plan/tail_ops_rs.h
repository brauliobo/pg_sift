/*
 * agg/plan/tail_ops_rs.h - C-ABI declarations for safe-Rust planner tail and
 * join pair/period helpers (`sift-planner::{plan_tail_ops,join_pair_period}`).
 */
#ifndef SIFT_AGG_PLAN_TAIL_OPS_RS_H
#define SIFT_AGG_PLAN_TAIL_OPS_RS_H

#include "postgres.h"

#include "agg/engine.h"
#include "agg/ext.h"

typedef struct SiftAvgOuterPlan
{
	uint8		num_cast;
	bool		den_to_float8;
	bool		zero_is_float8;
} SiftAvgOuterPlan;

typedef struct SiftBoundsRangePlan
{
	int32		date_last_finite_day;
	int32		cmp_strategy;
	char		flags[3];
	uint8		int_max_nullif_width;
	char		date_hi_flags[3];
	bool		need_date_lo_arm;
	bool		date_lo_unbounded;
	bool		need_date_hi_arm;
} SiftBoundsRangePlan;

extern uint64 sift_rs_pt_func_name_code(const char *nm);
extern uint64 sift_rs_pt_date_op_kind(Oid fnoid);
extern bool sift_rs_pt_is_plain_count_agg(uint32 agglevelsup, char aggkind, Oid aggfnoid, Oid aggtype);
extern bool sift_rs_pt_notnull_relkind_ok(char relkind, int16 catt);
extern bool sift_rs_pt_date_shift_place_keys(SiftAggSpec *spec, const SiftAggCol *base_col, bool has_base,
											 const SiftAggCol *shift_col, bool has_shift_var,
											 bool *append_base_out, bool *append_shift_out);
extern bool sift_rs_pt_filter_presence_ok(bool has_xseed, bool unnest_keys, bool has_booltest,
										  int booltesttype, bool *has_out);
extern int sift_rs_pt_filter_upsert_fcol(SiftAggSpec *spec, const SiftAggCol *col);
extern bool sift_rs_pt_filter_is_xflag(bool is_index_var, int attno);
extern bool sift_rs_pt_filter_commit_slot(int id, int nfilters, bool *append_new_out, int *fclause_out);
extern int sift_rs_pt_rows_upsert_dim_key(SiftAggSpec *spec, const SiftAggCol *col);
extern int sift_rs_pt_rows_upsert_col_key(SiftAggSpec *spec, const SiftAggCol *col, bool allow_insert);
extern int sift_rs_pt_rows_dim_wide_ref_slot(SiftAggXDim *xd, int16 varattno, int16 typlen, bool *is_new_out);
extern Oid sift_rs_pt_sr_copies_cast_oid(Oid val_type);
extern void sift_rs_pt_sr_avg_outer_plan(Oid num_aggtype, Oid out_type, SiftAvgOuterPlan *out);
extern bool sift_rs_join_pair_flag_ok(int attno, int ntests);
extern int sift_rs_join_pair_resid_slot(int nrcol, int found_idx, bool *is_new_out);
extern bool sift_rs_join_pair_need_block(bool has_limit, double tuple_fraction, bool has_window,
										 bool has_srf, bool sorts_raise, bool having_raises,
										 bool tlist_raises);
extern void sift_rs_join_period_bounds_plan(Oid typid, bool lo_inc, bool hi_inc, SiftBoundsRangePlan *out);

#endif							/* SIFT_AGG_PLAN_TAIL_OPS_RS_H */
