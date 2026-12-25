/*
 * agg/plan/pg_hooks.h - FFI prototypes for Rust `r3_apc_ffi::plan_core`.
 */
#ifndef SIFT_AGG_PLAN_PG_HOOKS_H
#define SIFT_AGG_PLAN_PG_HOOKS_H

#include "postgres.h"

extern double sift_rs_part_prune_start_share(bool has_start, int nparts, bool all_equal, bool has_array,
											 double est_arr_len, double default_ineq_sel);
extern void sift_rs_part_prune_outcome(int kept_count, int nparts, bool preserves_dims,
									   bool *parts_none_out, int *kept_out, int *removed_out);
extern uint32 sift_rs_topk_limit_plus_offset(int64 limit, int64 offset, int64 max_k);
extern bool sift_rs_topk_path_force_skip(bool force, bool is_custom, double total_cost, double cheapest_custom);
extern uint8 sift_rs_rows_served_asks(int naggs, int nderive, bool has_ext, bool has_text);
extern double sift_rs_rows_index_walk_cost(double walked, double tuples, double rel_rows, double open_cost,
										   double base_scan_cost, double heap_fetch_cost, bool can_walk,
										   double open_part_ops, double cpu_op_cost, double *scan_out, bool *walks_out);
extern bool sift_rs_rows_limit_skip_check(uint32 k, uint32 rows_all, uint32 topk_limit, double limit_minus_offset,
										  double rel_rows, bool has_window_funcs);
extern uint32 sift_rs_adaptive_branch_from_alias(const char *alias);
extern bool sift_rs_is_pg_count_agg(uint32 agglevelsup, bool is_normal_kind, bool has_directargs,
									bool aggvariadic, Oid namespace_oid, const char *func_name);
extern const char *sift_rs_single_format_lacks(bool has_ops, bool has_zone, bool open_scan_ok, bool batch_fits,
											   bool is_table, bool has_text_index, bool zone_table_text,
											   bool ext_piped, bool zone_table_star, bool is_rows,
											   bool has_order_scan_rows, bool is_unnest, bool has_jsonb,
											   bool has_par_strategy, bool has_par_ops);
extern int sift_rs_single_prune_share_ppm(double range_prune);
extern void sift_rs_single_adjust_dead_dim_cost(double uncovered_share, double dead_startup, double dead_total,
												double *extra_startup, double *extra_total);

#endif
