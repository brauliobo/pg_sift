#ifndef SIFT_COL_F2_AGG_AGG_RS_FFI_H
#define SIFT_COL_F2_AGG_AGG_RS_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "core/sift_rs_ffi.h"

/* ---- topn.c ---- */

typedef struct F2RsTopNDevPartC
{
	uint64_t	part_gen;
	uint32_t	slot;
	uint32_t	idx;
} F2RsTopNDevPartC;

typedef struct F2RsTopNPartOrdC
{
	int64_t		best_val;
	uint32_t	idx;
	uint8_t		null_prio;
} F2RsTopNPartOrdC;

extern void sift_f2rs_topn_frontier_pages(uint32_t cap, uint32_t source_page_parts,
										 uint32_t *part_page_out, uint32_t *partition_page_out,
										 uint32_t *granules_out);
extern void sift_f2rs_topn_sort_dev_parts(F2RsTopNDevPartC *parts, int32_t n);
extern int32_t sift_f2rs_topn_find_dev_part(const F2RsTopNDevPartC *parts, int32_t n, uint64_t gen);
extern void sift_f2rs_topn_sort_dev_row_order(const uint64_t *part_gens, const uint32_t *granules,
											 uint32_t n, uint32_t *order_out);
extern void sift_f2rs_topn_part_ord_key(bool known, bool all_null, bool has_null,
									   int64_t min_v, int64_t max_v, bool desc, bool nulls_first,
									   int64_t *best_val_out, uint8_t *null_prio_out);
extern void sift_f2rs_topn_sort_part_ord(F2RsTopNPartOrdC *entries, uint32_t n, bool desc);
extern uint32_t sift_f2rs_topn_drop_theta_null(uint64_t *cand, const bool *isnull, int32_t n,
											  bool nulls_first, bool strict);
extern uint32_t sift_f2rs_topn_live_rows_collect(const uint64_t *live, int32_t n,
												uint16_t *rows_out, uint32_t point_rows_max);

/* ---- scan_filter.c ---- */

extern bool sift_f2rs_agg_clause_groups_all_true(const int32_t *groups, const bool *ok, int32_t n);

/* ---- card.c ---- */

typedef struct F2RsStratifiedPartPickC
{
	uint32_t	part_seq;
	uint32_t	parts_in_stratum;
	uint64_t	rows;
	uint64_t	min_granules;
} F2RsStratifiedPartPickC;

extern int32_t sift_f2rs_card_choose_parts(const uint64_t *part_nrows, uint32_t total,
										  int32_t max_samples, uint64_t granule_rows,
										  F2RsStratifiedPartPickC *out);
extern void sift_f2rs_card_scale_leaf(bool all_parts, uint64_t total_rows, double sample_rows,
									 double null_rows, double key_rows,
									 uint64_t *null_out, uint64_t *key_out);
extern size_t sift_f2rs_card_view_size(uint32_t ncols, uint32_t nparts, uint32_t nsample,
									  size_t view_sz, size_t colstat_sz, size_t part_sz,
									  size_t sample_sz, size_t ptr_sz);

/* ---- preagg_pred.c ---- */

typedef struct F2RsVqSpanC
{
	int64_t		lo;
	int64_t		hi;
} F2RsVqSpanC;

extern bool sift_f2rs_zone_all_float(uint32_t op, double c, double fmin, double fmax, uint32_t flags, uint32_t nnull);
extern bool sift_f2rs_zone_all_int(uint32_t op, const int64_t *vals, int32_t nvals, int64_t zmin, int64_t zmax, uint32_t flags, uint32_t nnull);
extern bool sift_f2rs_vq_span_apply_op(F2RsVqSpanC *span, uint32_t op, int64_t k);
extern int32_t sift_f2rs_vq_merge_spans(F2RsVqSpanC *spans, int32_t n);
extern int32_t sift_f2rs_vq_intersect_spans(const int64_t *a_lo, const int64_t *a_hi, int32_t na,
										   const F2RsVqSpanC *b, int32_t nb,
										   int64_t *out_lo, int64_t *out_hi, int32_t max_spans);
extern bool sift_f2rs_vq_ranges_implied(const int64_t *vq_lo, const int64_t *vq_hi, int32_t nsp,
									   const int64_t *rng_lo, const int64_t *rng_hi, uint32_t nr,
									   bool lo_inc, bool hi_inc);
extern uint32_t sift_f2rs_vq_interval_verdict(const int64_t *vq_lo, const int64_t *vq_hi, int32_t nsp,
											 int64_t lo, int64_t hi, bool nonnull);
extern uint32_t sift_f2rs_vq_absent_zone(bool has_zone, uint32_t flags);
extern uint32_t sift_f2rs_vq_eval_zone(bool always_true, bool key_absent,
									  const int64_t *vq_lo, const int64_t *vq_hi, int32_t nsp,
									  bool has_zone, bool exc, uint32_t z_flags,
									  int64_t z_min, int64_t z_max, uint32_t z_nnull, bool has_int_range);

/* ---- preagg_cost.c ---- */

typedef struct F2RsScaledCubeStatsC
{
	uint64_t	bytes;
	double		est_cells;
	uint32_t	cell_size;
	uint8_t		ndims;
} F2RsScaledCubeStatsC;

typedef struct F2RsPriceCubeBaseInC
{
	double		rows;
	uint64_t	linked_rows;
	uint64_t	base_rows;
	uint64_t	manifest_lag;
	uint64_t	granule_rows;
	double		selectivity;
	double		residual_frac;
	bool		hybrid_used;
	uint64_t	st_bytes;
	double		st_est_cells;
} F2RsPriceCubeBaseInC;

typedef struct F2RsPriceCubeBaseOutC
{
	double		stored_scale;
	double		uncovered;
	double		stale_boundary;
	double		boundary;
	double		est_bytes;
	double		est_cells;
	double		linked_ratio;
	double		coverage;
} F2RsPriceCubeBaseOutC;

typedef struct F2RsMapCostShareInC
{
	double		rows;
	uint64_t	base_rows;
	uint64_t	base_bytes;
	uint32_t	base_granules;
	uint64_t	linked_rows;
	uint64_t	derived_bytes;
	double		selectivity;
	double		key_share;
	bool		can_prune;
	bool		has_lookup;
	bool		can_prune_key2;
	bool		is_granule_grain;
	bool		has_cm;
	uint64_t	cm_cell_count;
	uint32_t	cm_avg_cells_per_gran;
	uint64_t	cm_stream_bytes;
	uint32_t	soa_blk_min;
	uint32_t	blcksz;
} F2RsMapCostShareInC;

typedef struct F2RsMapCostShareOutC
{
	double		prune_share;
	double		cell_prune_share;
	double		eff_cell_share;
	double		linked_ratio;
	double		min_blk_cells;
	double		summary_pages;
	double		raw_scan_pages;
	double		matched_rows;
	double		match_frac;
} F2RsMapCostShareOutC;

extern void sift_f2rs_scale_preagg_cube_stats(bool have_stats, uint64_t total_bytes, uint64_t sample_part_bytes,
											 uint64_t total_cube_bytes, const uint64_t *cube_bytes,
											 const double *cube_cells, const uint32_t *cell_sizes,
											 const uint8_t *ndims, int32_t ncubes, double selectivity,
											 bool can_prune, F2RsScaledCubeStatsC *out);
extern double sift_f2rs_stored_equiv_rows(double cells, double bytes, double uncovered, double boundary,
										 double per_cell_work, double row_work, double blcksz);
extern void sift_f2rs_price_matched_cube_base(const F2RsPriceCubeBaseInC *inp, F2RsPriceCubeBaseOutC *out);
extern void sift_f2rs_compute_map_cost_shares(const F2RsMapCostShareInC *inp, F2RsMapCostShareOutC *out);

/* ---- two_preagg.c / two_preagg_par.c ---- */

extern bool sift_f2rs_two_month_in_plan(const int32_t *months, int32_t nmonths, int32_t m);
extern void sift_f2rs_two_fill_dense_sel(uint32_t n, uint64_t *mask_out, int32_t nwords);
extern uint64_t sift_f2rs_two_gran_bytes(uint64_t span, uint64_t ncells, uint64_t nacc, uint64_t nsets,
										uint64_t nvalues, bool has_lookup, uint64_t lookup_entry_sz,
										uint64_t nmonth, uint64_t nkeys, bool has_unshared_comp,
										uint32_t comp_mask, uint64_t nmatch, uint64_t acc_sz,
										uint64_t dist_set_sz, uint64_t fold_gran_sz, uint64_t key_val_sz,
										uint64_t init_block_sz);
extern bool sift_f2rs_two_can_reduce_keys(const uint32_t *key_types, const uint32_t *collids, int32_t nkeys,
										 uint32_t default_coll, uint32_t c_coll);

/* ---- preagg_plan.c / preagg_live.c / two_preagg_comp.c ---- */

typedef struct F2RsLookupPlanCacheHandle F2RsLookupPlanCacheHandle;

extern F2RsLookupPlanCacheHandle *sift_f2rs_lookup_plan_cache_new(void);
extern void sift_f2rs_lookup_plan_cache_free(F2RsLookupPlanCacheHandle *h);
extern bool sift_f2rs_lookup_plan_level_is_fresh(const F2RsLookupPlanCacheHandle *h, size_t level, size_t parse, int32_t rtable_len);
extern void sift_f2rs_lookup_plan_level_reset(F2RsLookupPlanCacheHandle *h, size_t level, size_t parse, int32_t rtable_len);
extern void sift_f2rs_lookup_plan_level_add_relid(F2RsLookupPlanCacheHandle *h, size_t level, uint32_t relid);
extern bool sift_f2rs_lookup_plan_level_has_relid(const F2RsLookupPlanCacheHandle *h, size_t level, uint32_t relid);
extern void sift_f2rs_lookup_plan_mark_covered(F2RsLookupPlanCacheHandle *h, size_t query, int32_t rtable_len);
extern bool sift_f2rs_lookup_plan_is_covered(const F2RsLookupPlanCacheHandle *h, size_t query, int32_t rtable_len);
extern bool sift_f2rs_lookup_elem_leaf_covered(int32_t leaf, int32_t raw0, int32_t raw1, uint8_t out_mask,
											  bool has_cube, uint16_t enum_leaf, const uint16_t *dim_leaves, int32_t ndims);
extern int32_t sift_f2rs_find_dict_str_code(const uint32_t *offs, uint32_t ndict, const uint8_t *bytes,
										   const uint8_t *needle, uint32_t nlen);
extern int32_t sift_f2rs_two_find_unused_dim(const uint16_t *leaves, const uint8_t *kinds, int32_t ndims,
											uint32_t used, int32_t leaf, uint8_t kind);
extern int32_t sift_f2rs_two_match_companion_dims(uint8_t base_flags, const uint16_t *base_leaves, const uint8_t *base_kinds, int32_t base_ndims,
												 uint8_t cand_flags, const uint16_t *cand_leaves, const uint8_t *cand_kinds, int32_t cand_ndims,
												 uint8_t pcube_kind_mask, int32_t filter_phys, uint8_t filter_kind, int32_t *dim_map_out);

/* ---- two_preagg_cohort.c / two_preagg_shared.c / two_preagg_par.c ---- */

typedef struct F2RsRollupIdxHandle F2RsRollupIdxHandle;
typedef struct F2RsWholeGenSetHandle F2RsWholeGenSetHandle;
typedef struct F2RsTwoParPoolHandle F2RsTwoParPoolHandle;

extern double sift_f2rs_whole_month_days(double lo_day, double hi_day);
extern bool sift_f2rs_plan_kinds_month_only(const uint8_t *dim_kinds, int32_t n);
extern bool sift_f2rs_eval_stored_arm_cubes(double total_derived_bytes, double sample_part_bytes,
										   double total_blocks, double meta_slab_end, double blcksz,
										   double star_sel, double cov_share,
										   const double *cube_cells, const uint32_t *soa_blocks,
										   const uint32_t *lead_keys, int32_t ncubes,
										   double *arm_best, double *arm_work, double *arm_pages);
extern bool sift_f2rs_cohort_worth_stored(double base_rows, double stream_blocks, double star_sel,
										 double range_share, double dead_probe_cost, double pages,
										 double decode_work, double window_days, double full_days,
										 int32_t n_unserved, int32_t n_month_only);
extern bool sift_f2rs_match_pair_rollup_dims(uint8_t cd_flags, uint8_t cd_bin_meas,
											double cd_bin_cut0, double cd_bin_cut1,
											const uint16_t *cd_leaves, const uint8_t *cd_kinds, int32_t cd_ndims,
											uint8_t rcd_flags, uint8_t rcd_bin_meas,
											double rcd_bin_cut0, double rcd_bin_cut1,
											const uint16_t *rcd_leaves, const uint8_t *rcd_kinds, int32_t rcd_ndims,
											uint8_t kind_mask, int32_t sub_dim,
											int32_t *dim_map_out, int32_t *parent_dim_out);
extern F2RsRollupIdxHandle *sift_f2rs_rollup_idx_new(int32_t ndims, uint32_t nrcells);
extern void sift_f2rs_rollup_idx_free(F2RsRollupIdxHandle *h);
extern void sift_f2rs_rollup_idx_insert(F2RsRollupIdxHandle *h, uint32_t rc, uint16_t nm,
									   const int64_t *keys, int32_t ndims);
extern void sift_f2rs_rollup_idx_add_fcnt(F2RsRollupIdxHandle *h, int32_t cd_ndims, uint16_t grp_nm,
										 const int64_t *grp_keys, int32_t sub_dim,
										 const int32_t *dim_map, uint64_t fcnt);
extern int32_t sift_f2rs_rollup_idx_lookup(const F2RsRollupIdxHandle *h, int32_t cd_ndims, uint16_t grp_nm,
										  const int64_t *grp_keys, int32_t sub_dim,
										  const int32_t *dim_map, uint64_t *sum_fcnt_out);

extern uint32_t sift_f2rs_two_dist_capacity(uint8_t mode, uint16_t len, uint8_t count);
extern F2RsWholeGenSetHandle *sift_f2rs_whole_gens_new(void);
extern void sift_f2rs_whole_gens_free(F2RsWholeGenSetHandle *h);
extern bool sift_f2rs_whole_gens_has(const F2RsWholeGenSetHandle *h, uint64_t gen_id);
extern void sift_f2rs_whole_gens_add(F2RsWholeGenSetHandle *h, uint64_t gen_id);
extern const uint64_t *sift_f2rs_whole_gens_slice(const F2RsWholeGenSetHandle *h, int32_t *len_out);

extern uint32_t sift_f2rs_two_native_keys_mask(bool has_ext, bool month_shifted, int32_t month_iv_pay,
											  uint32_t lookup_expand, int32_t month_key_idx,
											  const int32_t *key_ecol, const uint8_t *ext_kinds,
											  const int32_t *ext_dims, int32_t nkeys);
extern F2RsTwoParPoolHandle *sift_f2rs_two_par_pool_new(void);
extern void sift_f2rs_two_par_pool_free(F2RsTwoParPoolHandle *h);
extern void sift_f2rs_two_par_pool_prepare(F2RsTwoParPoolHandle *h, int32_t nw);
typedef void (*F2RsCombineAccFn) (int32_t agg_idx, uint8_t *dst_acc, const uint8_t *src_acc, const uint8_t *ctx);
extern bool sift_f2rs_two_par_worker_reduce_gran(F2RsTwoParPoolHandle *h, int32_t worker_idx,
												const uint8_t *key_types, int32_t nkeys, int32_t naggs,
												const uint32_t *sel, uint32_t nsel, const bool *pass,
												const bool *acc_ok, const bool *key_ok,
												const uint32_t *key_valid, const uint8_t *keys_raw,
												const uint8_t *accs_raw, uint32_t ncells,
												F2RsCombineAccFn combine_fn, const uint8_t *combine_ctx);
extern uint32_t sift_f2rs_two_par_worker_groups(const F2RsTwoParPoolHandle *h, int32_t worker_idx,
											   const uint8_t **keys_out, const uint32_t **valid_out,
											   const uint8_t **acc_out, uint64_t *reduced_cells_out);

/* ---- map_preagg_kmap.c / map_preagg_dim.c / map_preagg_contract.c / source.c ---- */
extern bool sift_f2rs_enum_hash_collision_free(const uint32_t *offs, uint32_t ndict, const uint8_t *bytes,
											  const uint8_t *val, uint32_t vlen, uint64_t *hash_out);

extern int32_t sift_f2rs_source_key_cmp(const uint8_t *sort_flags, const bool *a_null, const int64_t *a_val,
									   const bool *b_null, const int64_t *b_val, int32_t nkey);
extern void sift_f2rs_source_cover_zone(const uint64_t *valid, const int64_t *data, int32_t n,
									   int64_t *lo_io, int64_t *hi_io);
extern bool sift_f2rs_source_slice_bits(const uint64_t *src, int32_t p0, int32_t n, uint64_t *dst);

/* ---- two_preagg_comp.c / two_preagg_shared.c / two_preagg_shared_run.c ---- */

struct SiftPreaggCubeDesc;
typedef struct F2RsGranSetHandle F2RsGranSetHandle;
typedef struct F2RsSharedCacheHandle F2RsSharedCacheHandle;

typedef struct F2RsSharedGranKeyC
{
	uint32_t	relid;
	uint64_t	part_gen;
	uint16_t	sec_tag;
	int32_t		cube;
	uint32_t	slot;
	uint64_t	spec_key;
} F2RsSharedGranKeyC;

typedef struct F2RsSharedStepOutC
{
	uint8_t		action;
	bool		new_lead_ok;
	int32_t		new_lead_idx;
	int32_t		first_ok;
	uint64_t	ok_mask;
} F2RsSharedStepOutC;

enum
{
	F2RS_SHARED_ACT_NORMAL = 0,
	F2RS_SHARED_ACT_RECORD_COV = 1,
	F2RS_SHARED_ACT_ALL_UNCOVERED = 2,
	F2RS_SHARED_ACT_PARTIAL_ARM_COV = 3,
	F2RS_SHARED_ACT_DISABLE_DEFERRED = 4,
	F2RS_SHARED_ACT_BAIL_ALL = 5
};

extern F2RsGranSetHandle *sift_f2rs_two_gran_set_new(void);
extern void sift_f2rs_two_gran_set_free(F2RsGranSetHandle *h);
extern void sift_f2rs_two_gran_set_add(F2RsGranSetHandle *h, uint32_t relid, uint64_t part_gen, uint32_t granule);
extern bool sift_f2rs_two_gran_set_contains(const F2RsGranSetHandle *h, uint32_t relid, uint64_t part_gen,
											bool is_whole_part, uint32_t granule);

extern uint32_t sift_f2rs_two_comp_table_size(uint32_t ncells);
extern void sift_f2rs_two_comp_index_build(const struct SiftPreaggCubeDesc *ccd, const uint8_t *cells, uint32_t ncells,
										   int32_t ndims, int32_t comp_filter_dim, const int32_t *comp_dim_map,
										   int32_t *slots, uint32_t nslots);
extern uint64_t sift_f2rs_two_comp_index_lookup(const struct SiftPreaggCubeDesc *ccd, const uint8_t *cells,
												const int32_t *slots, uint32_t nslots, int32_t ndims,
												int32_t comp_filter_dim, int32_t comp_nn_meas, const int32_t *comp_dim_map,
												uint16_t grp_null_mask, const int64_t *grp_keys, int64_t fval);
extern uint64_t sift_f2rs_two_enum_slot_count(const uint64_t *hashes, const uint32_t *cnts,
											  const uint32_t *nn_cnts, uint64_t target);

typedef bool (*F2RsPayEqFn) (const void *dim, uint32_t left, uint32_t right, uint32_t pay_mask);
extern bool sift_f2rs_two_lookup_common_distinct(bool unique_keys, uint32_t group_pay, uint32_t common_pay,
												 const uint32_t *head, uint32_t ht_cap,
												 const uint32_t *next, uint32_t nrows,
												 const void *dim, F2RsPayEqFn pay_eq);
extern uint32_t sift_f2rs_two_lookup_row_mult(bool unique_keys, const uint32_t *next, uint32_t nrows,
											  uint32_t r, uint32_t pay_mask, const void *dim, F2RsPayEqFn pay_eq);

typedef uint32_t (*F2RsDimNextFn) (const void *ctx, int32_t d, uint32_t row1);
typedef bool (*F2RsDimEqFn) (const void *ctx, int32_t d, uint32_t a, uint32_t b);
typedef uint32_t (*F2RsDimMultFn) (const void *ctx, int32_t d, uint32_t row1);
extern bool sift_f2rs_two_lookup_next(uint32_t lookup_expand, const uint32_t *first,
									  uint32_t *lookup_row, uint32_t *lookup_dim_mult, int32_t max_dims,
									  const void *ctx, F2RsDimNextFn next_cb, F2RsDimEqFn eq_cb,
									  F2RsDimMultFn mult_cb, uint64_t *mult_out);

extern bool sift_f2rs_two_need_nn_elems(const uint8_t *agg_src, const bool *agg_has_bin, const int32_t *agg_fclause,
										const int32_t *pb_meas, const uint8_t *pb_dist_mode, int32_t naggs,
										int32_t nn_meas, uint8_t bin_meas, bool enum_used, bool has_nn_enum);
extern int32_t sift_f2rs_two_init_dist_slots(int32_t naggs, int32_t nbins, bool has_bin_meas,
											 const uint8_t *dist_mode, const int32_t *dist_idx,
											 const uint8_t *bin_mask, const uint32_t *dist_cap,
											 int8_t *set_slot, int32_t set_slot_len,
											 uint8_t *out_dim, uint8_t *out_bin, uint32_t *out_cap, int32_t max_sets);
extern uint64_t sift_f2rs_two_dist_span_ok(uint64_t lo, uint64_t hi, uint64_t used,
										   uint64_t budget, uint64_t blcksz, uint64_t max_alloc);
extern bool sift_f2rs_two_ctx_needs_hybrid_month(bool allow_partial_month, bool range_month_aligned,
												 uint64_t rejected_mask, const bool *is_granule_grain,
												 const bool *has_monthly_dim, int32_t n);
extern bool sift_f2rs_two_plan_mult_invariant(const uint8_t *agg_src, int32_t naggs);
extern bool sift_f2rs_two_join_zero_key_ok(uint32_t mode, bool has_on, uint32_t nrows, int32_t npay);

typedef void (*F2RsUnrefFn) (void *p);
extern F2RsSharedCacheHandle *sift_f2rs_two_shared_cache_new(void);
extern void sift_f2rs_two_shared_cache_free(F2RsSharedCacheHandle *h, F2RsUnrefFn on_derived);
extern bool sift_f2rs_two_shared_part_get(const F2RsSharedCacheHandle *h, uint32_t relid, uint64_t derived_gen,
										  uint16_t sec_tag, const void **part_out, void **derived_out, const void **pp_out);
extern void sift_f2rs_two_shared_part_put(F2RsSharedCacheHandle *h, uint32_t relid, uint64_t derived_gen,
										  uint16_t sec_tag, const void *part, void *derived, const void *pp);
extern void *sift_f2rs_two_shared_payload_get(const F2RsSharedCacheHandle *h, const F2RsSharedGranKeyC *key);
extern bool sift_f2rs_two_shared_payload_has_room(const F2RsSharedCacheHandle *h);
extern void sift_f2rs_two_shared_payload_put(F2RsSharedCacheHandle *h, const F2RsSharedGranKeyC *key, void *ptr_val);
extern void *sift_f2rs_two_shared_sel_get(const F2RsSharedCacheHandle *h, const F2RsSharedGranKeyC *key,
										  int32_t nn_meas, bool is_list, bool use_vq_cells, bool partial,
										  int32_t nmonths, uint64_t mapped_notnull);
extern void sift_f2rs_two_shared_sel_put(F2RsSharedCacheHandle *h, const F2RsSharedGranKeyC *key,
										 int32_t nn_meas, bool is_list, bool use_vq_cells, bool partial,
										 int32_t nmonths, uint64_t mapped_notnull, void *sel_ptr);
extern void *sift_f2rs_two_shared_comp_get(const F2RsSharedCacheHandle *h, uint32_t relid, uint64_t part_gen,
										   int32_t comp_cube, uint32_t slot, int32_t filter_dim,
										   int32_t ndims, const int32_t *dim_map);
extern void sift_f2rs_two_shared_comp_put(F2RsSharedCacheHandle *h, uint32_t relid, uint64_t part_gen,
										  int32_t comp_cube, uint32_t slot, int32_t filter_dim,
										  int32_t ndims, const int32_t *dim_map, void *comp_ptr);
extern void *sift_f2rs_two_shared_dim_get(const F2RsSharedCacheHandle *h, const F2RsSharedGranKeyC *key,
										  int32_t dim, uint8_t vec_type, bool is_month, uint8_t month_unit,
										  bool month_shifted, int64_t cal_stride, uint32_t cal_typid,
										  bool cal_date_source, int32_t shift_month, int32_t shift_day,
										  int64_t shift_time, const void *ssel_ptr);
extern void sift_f2rs_two_shared_dim_put(F2RsSharedCacheHandle *h, const F2RsSharedGranKeyC *key,
										 int32_t dim, uint8_t vec_type, bool is_month, uint8_t month_unit,
										 bool month_shifted, int64_t cal_stride, uint32_t cal_typid,
										 bool cal_date_source, int32_t shift_month, int32_t shift_day,
										 int64_t shift_time, const void *ssel_ptr, void *dim_ptr);
extern void *sift_f2rs_two_shared_dist_get(const F2RsSharedCacheHandle *h, uint32_t relid, uint64_t part_gen,
										   int32_t cube, uint32_t slot, uint64_t spec_key,
										   uint8_t dim, uint8_t bin, uint32_t cap, const void *ssel_ptr);
extern void sift_f2rs_two_shared_dist_put(F2RsSharedCacheHandle *h, uint32_t relid, uint64_t part_gen,
										  int32_t cube, uint32_t slot, uint64_t spec_key,
										  uint8_t dim, uint8_t bin, uint32_t cap, const void *ssel_ptr, void *dist_ptr);
extern void sift_f2rs_two_shared_cache_reset(F2RsSharedCacheHandle *h, F2RsUnrefFn on_payload, F2RsUnrefFn on_sel,
											 F2RsUnrefFn on_comp, F2RsUnrefFn on_dim, F2RsUnrefFn on_dist);

extern uint32_t sift_f2rs_two_cov_ht_cap(int32_t nentries);
extern void sift_f2rs_two_cov_rehash(const uint64_t *part_gens, const uint32_t *granules, int32_t nentries,
									 uint32_t *ht, uint32_t hcap);
extern void sift_f2rs_two_cov_insert_one(uint32_t *ht, uint32_t hcap, uint64_t part_gen, uint32_t granule,
										 uint32_t entry_idx1);
extern void sift_f2rs_two_months_to_day_bounds(const int32_t *months, int32_t nmonths,
											   int32_t *day_lo, int32_t *day_hi);
extern bool sift_f2rs_two_month_plans_equal(bool a_partial, int32_t a_date_leaf, const int32_t *a_months, int32_t a_n,
											bool b_partial, int32_t b_date_leaf, const int32_t *b_months, int32_t b_n);
extern void sift_f2rs_two_bail_paired(bool *bailed, bool *active, const size_t *pair_ok, const size_t *pair_check,
									  int32_t narms);
extern void sift_f2rs_two_decide_granule_step(bool deferred_stream, bool has_cov, bool cov_any_covered,
											  bool allow_bail_all, bool any_partial, bool any_data_rej, bool same_cov,
											  int32_t n_active, int32_t n_ok, int32_t first_ok, uint64_t ok_mask,
											  int32_t lead_idx, bool lead_ok, int32_t narms,
											  bool *active, bool *arm_bailed, bool *missed,
											  const bool *data_rejected, const size_t *pair_ok, const size_t *pair_check,
											  F2RsSharedStepOutC *out);
extern void sift_f2rs_two_decide_whole_part_step(bool deferred_stream, bool has_cov, bool cov_any_covered,
												 bool allow_bail_all, bool all_ok, bool same_cov, bool any_partial,
												 bool any_data_rej, int32_t first_ok, uint64_t ok_mask, int32_t lead_idx,
												 int32_t narms, bool *active, bool *arm_bailed,
												 const bool *data_rejected, const bool *arm_whole_done,
												 const size_t *pair_ok, const size_t *pair_check,
												 F2RsSharedStepOutC *out);

/* ---- two_preagg.c / two_preagg_par.c fold & acc engine ---- */

struct SiftPreaggGroupHdr;
struct SiftPreaggMeasure;
struct AggAcc;

typedef struct F2RsTwoAggDescC
{
	uint8_t		src;
	uint8_t		bin_mask;
	bool		rewrite_dist_id;
	uint8_t		pad;
	uint32_t	outer_kind;
	uint32_t	arg_cls;
	int32_t		ecol;
	int32_t		meas;
	int32_t		fclause;
} F2RsTwoAggDescC;

typedef struct F2RsTwoFoldOpsC
{
	void		(*batch_reset) (void *, SiftErrBuf *);
	void		(*emit_cells) (void *, uint32_t, SiftErrBuf *);
	void		(*emit_dist_batch) (void *, const int32_t *, int32_t, uint32_t, SiftErrBuf *);
	void		(*clear_period_row) (void *);
	void		(*copy_reduced_group) (void *, uint32_t, uint32_t);
	bool		(*match_cell) (void *, uint32_t, uint32_t *, SiftErrBuf *);
	bool		(*spine_probe_cached) (void *, uint32_t, uint32_t *, SiftErrBuf *);
	void		(*spine_probe_begin) (void *, uint32_t, SiftErrBuf *);
	bool		(*spine_probe_next) (void *, SiftErrBuf *);
	void		(*set_period_idx) (void *, uint32_t);
	bool		(*lookup_next) (void *);
	void		(*push_cell_row) (void *, uint32_t, uint32_t, uint32_t, SiftErrBuf *);
	void		(*push_dist_chunk) (void *, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, SiftErrBuf *);
	void		(*dist_set_vtype) (void *, uint32_t);
	bool		(*dist_zone_const) (void *, int32_t, int64_t *);
	uint32_t	(*dist_prepare_list) (void *, int32_t, SiftErrBuf *);
	bool		(*dist_prep_scalar_cell) (void *, uint32_t, uint8_t, int32_t, bool, uint8_t, int64_t);
	uint32_t	(*dist_prep_list_cell) (void *, uint32_t, int32_t, int32_t, bool, uint32_t, SiftErrBuf *);
} F2RsTwoFoldOpsC;

typedef bool (*F2RsTryMeasAccFn) (const void *ctx, int32_t j, const struct SiftPreaggMeasure *pm, struct AggAcc *out);
typedef uint64_t (*F2RsCompCountFn) (const void *ctx, int32_t j);

extern SiftStatus sift_f2rs_two_emit_reduced(void *ctx, const F2RsTwoFoldOpsC *ops, uint32_t ngroups, SiftErrBuf *err);
extern SiftStatus sift_f2rs_two_fold_cells(void *ctx, const F2RsTwoFoldOpsC *ops, const uint32_t *sel, uint32_t nsel,
									 bool has_spine, bool spine_depends_expand, bool has_period, SiftErrBuf *err);
extern SiftStatus sift_f2rs_two_fold_dist(void *ctx, const F2RsTwoFoldOpsC *ops, const uint32_t *sel, uint32_t nsel,
									bool has_spine, bool spine_depends_expand, bool has_period, int32_t nbins,
									uint8_t bin_meas, int32_t naggs, const uint8_t *dist_mode, const int32_t *dist_idx,
									const bool *dist_str, const uint32_t *vtypes, const bool *has_bins,
									const uint8_t *bin_mask, SiftErrBuf *err);
extern bool sift_f2rs_two_scale_accs(const F2RsTwoAggDescC *descs, int32_t naggs, struct AggAcc *accs,
									 bool exact_float, uint64_t mult);
extern bool sift_f2rs_two_compute_cell_accs(const struct SiftPreaggCubeDesc *cd, const struct SiftPreaggGroupHdr *grp,
											bool is_list, int32_t nn_meas, uint64_t fcnt, bool exact_float,
											uint64_t zero_mask, const int32_t *cdim, int32_t ncdim,
											const F2RsTwoAggDescC *descs, int32_t naggs, const void *cb_ctx,
											F2RsTryMeasAccFn try_meas_cb, F2RsCompCountFn comp_cnt_cb,
											struct AggAcc *out);

/* ---- bridge.c, member.c, zones.c: batch, zone, row order and map key kernels ---- */

struct ColView;
struct SiftZone;
struct SiftAggBound;
struct SiftColPred;
struct SiftColValue;
struct SiftGranuleDict;

extern bool sift_rs_agg_source_fill_col(const struct ColView *v, int r0, int n, int k0, uint32_t type, bool numeric, void *data,
										uint64_t *valid, uint64_t *nan, bool *has_nan);
extern void sift_rs_agg_source_fill_mask(const struct ColView *v, int r0, int n, int k0, bool key, uint64_t *bits, uint64_t *valid);
extern bool sift_rs_agg_source_ruled_out(const struct SiftAggBound *bounds, int nbounds, const struct SiftZone *const *zones, uint32_t g, uint32_t nrows);
extern void sift_rs_agg_source_cover(const int64_t *data, const uint64_t *valid, int n, int64_t *lo, int64_t *hi);
extern int	sift_rs_agg_source_cmp_rows(const struct ColView *a, int ra, const struct ColView *b, int rb, const uint16_t *key_cols, int nkey);
extern int	sift_rs_bound_preds(const struct SiftAggBound *bounds, const int *cols, int nbounds, struct SiftColPred *preds, struct SiftColValue *vals);
extern uint32_t sift_rs_dict_code(const struct SiftGranuleDict *dict, const uint8_t *name, uint32_t len);
extern int	sift_rs_agg_member_match(const bool *parent_null, const uint32_t *offsets, int nparents, const struct ColView *keys, uint32_t nelems,
									 int off, int n, const uint64_t *mask, const uint8_t *name, uint32_t len, uint32_t code, bool collect,
									 uint32_t *elem, bool *lost, uint16_t *elems, bool *any);

/* ---- two_preagg_derived_keys.c / two_preagg_derived.c ---- */

typedef struct F2RsDerivedKeySlotC
{
	int16_t		att;
	uint8_t		src;
	uint8_t		pad;
	uint32_t	typid;
	int32_t		phys_leaf;
} F2RsDerivedKeySlotC;

typedef struct F2RsConstEqPredC
{
	uint32_t	op;
	int32_t		nvals;
	int32_t		phys_leaf;
	bool		isnull;
	bool		overflow;
	uint8_t		pad[2];
	int64_t		val_i64;
} F2RsConstEqPredC;

typedef struct F2RsJoinEqVarPairC
{
	uint32_t	a_varno;
	uint32_t	b_varno;
	int16_t		a_attno;
	int16_t		b_attno;
} F2RsJoinEqVarPairC;

typedef struct F2RsBindDimsOutC
{
	int32_t		key_dim;
	int32_t		nf_dim;
	int32_t		nn_check_cube;
	uint16_t	nn_check_dim_mask;
	bool		elem_only;
	bool		is_list;
	bool		reads_lookup;
	uint8_t		pad[3];
	uint64_t	gran_nn_mask;
} F2RsBindDimsOutC;

typedef struct F2RsBindAggInC
{
	uint8_t		src;
	bool		has_bin;
	bool		map_only_bin;
	bool		compiled_bin_ok;
	uint8_t		compiled_bin_mask;
	uint8_t		pad[3];
	uint32_t	outer_kind;
	uint32_t	arg_cls;
	int32_t		ecol;
	int32_t		agg_fclause;
	int32_t		meas_phys_leaf;
	int32_t		bin_phys_leaf;
} F2RsBindAggInC;

typedef struct F2RsMonthDaySpanC
{
	int32_t		lo;
	int32_t		hi;
	bool		want_month;
	uint8_t		pad[3];
} F2RsMonthDaySpanC;

extern int32_t sift_f2rs_derived_match_key_slots(uint32_t dim_null_safe, int16_t lk_attr_attnum,
												 const int16_t *lk_key_attnum, const int32_t *raw_key_leaf,
												 const F2RsDerivedKeySlotC *keys, int32_t nkeys);
extern uint8_t sift_f2rs_derived_plan_entity_key(int32_t mapping_entity_dim, uint32_t lookup_dims,
												 uint8_t key_src, int32_t key_dim, uint32_t dim_mode,
												 uint32_t dim_null_safe, int32_t dim_nkeys, int32_t fk_raw_leaf,
												 int32_t fk_phys_leaf, int32_t hdr_fk_leaf);
extern bool sift_f2rs_derived_const_entity_matches(const F2RsConstEqPredC *preds, int32_t npred,
												   int32_t fk_leaf, int64_t pk_val);
extern bool sift_f2rs_derived_join_equiv_slot(const F2RsJoinEqVarPairC *pairs, int32_t npairs,
											  uint32_t kvarno, int16_t kattno, uint32_t pvarno,
											  int16_t *eq_slot_out);
extern bool sift_f2rs_derived_outputs_match(const int8_t *jexpr_elem_slot, const int8_t *jexpr_dead_pay,
											int32_t njexpr, const int8_t *resid_dead_pay, int32_t nresid,
											const int16_t *plan_out_attnum, int32_t nplan_out,
											const int16_t *hdr_out_attnum, const int32_t *hdr_raw_key_leaf,
											int32_t nhdr_out, uint64_t raw_elem_cols, const int32_t *elem_raw_leaf,
											const int32_t *elem_phys_leaf, int32_t nelem);
extern int32_t sift_f2rs_derived_list_elem_leaf(bool mapped, int32_t raw_leaf, int32_t phys_leaf,
												const int8_t *jexpr_elem_slot, const int8_t *jexpr_dead_pay,
												int32_t njexpr, const int8_t *resid_dead_pay, int32_t nresid,
												const int16_t *plan_out_attnum, int32_t nplan_out,
												const int16_t *hdr_out_attnum, int32_t nhdr_out, int32_t col);
extern bool sift_f2rs_derived_bind_dims(bool is_map, const struct SiftPreaggCubeDesc *cd,
										const bool *dim_is_row_leaf, uint32_t part_flags,
										const struct SiftPreaggCubeDesc *cubes, const bool *cube_has_bytes,
										int32_t ncubes, uint64_t inner_elem_dims, uint64_t elem_where_cols,
										uint64_t mapped_elem_where_cols, uint64_t mapped_notnull_elem_mask,
										uint64_t mapped_null_elem_mask, uint64_t elem_where_multi_cols,
										uint64_t mapped_elem_multi_in_cols, uint64_t eev_cols,
										const int32_t *elem_leaves, const uint32_t *elem_vtypes, int32_t nel,
										int32_t *cdim_out, F2RsBindDimsOutC *out);
extern bool sift_f2rs_derived_bind_agg_item(const struct SiftPreaggCubeDesc *cd, const F2RsBindAggInC *item,
											bool fact_agg_blocked, bool elem_only, bool is_list, int32_t comp_cube,
											bool enum_used, int32_t nn_meas, const int32_t *cdim, int32_t ncdim,
											int32_t *meas_out, uint8_t *bin_mask_out);
extern bool sift_f2rs_derived_cal_grain_unusable(const struct SiftPreaggCubeDesc *cd, int month_leaf,
												 int month_phys, int month_key_dim, bool has_gd);
extern int32_t sift_f2rs_derived_month_day_spans(int32_t interior_lo, int32_t interior_hi,
												 const int32_t *boundary_lo, const int32_t *boundary_hi,
												 int32_t nboundary, F2RsMonthDaySpanC *spans_out);
extern bool sift_f2rs_derived_schema_incompat(uint64_t outer_dims, const int32_t *elem_raw_leaf,
											  const int32_t *elem_phys_leaf, int32_t nel);

/* ---- late_stats.c / preagg_source.c / preagg_stored.c / preagg_plan.c ---- */

typedef struct F2RsVisiblePartCandC
{
	uint64_t	part_gen;
	uint64_t	cd_bloom;
	uint32_t	vis;
	uint8_t		level;
	bool		meets_pend;
	bool		seg_has_pdel_and_cd;
	uint8_t		pad;
} F2RsVisiblePartCandC;

typedef struct F2RsStoredRankKeyC
{
	uint32_t	orig_idx;
	uint32_t	oid;
	int32_t		cov_miss;
	uint32_t	nblocks;
	uint32_t	cell_size;
	uint8_t		time_grain;
	uint8_t		ndims;
	uint8_t		pad[2];
	uint64_t	derived_bytes;
} F2RsStoredRankKeyC;

typedef struct F2RsLivePartCheckC
{
	uint64_t	part_gen;
	uint32_t	ngranules;
	uint32_t	rec_flags;
	bool		has_tail;
	bool		has_col_delta;
	bool		has_pending;
	bool		dv_current;
} F2RsLivePartCheckC;

extern void sift_f2rs_late_stats_init(uint64_t *shared);
extern void sift_f2rs_late_stats_add(uint64_t *shared, int32_t id, uint64_t n);
extern void sift_f2rs_late_stats_read(uint64_t *shared, bool reset, uint64_t *out);

extern bool sift_f2rs_preagg_cube_has_req_leaf(const struct SiftPreaggCubeDesc *cd, const uint8_t *col_types,
											   int32_t ncols, int32_t leaf, bool is_str, bool month_inv);
extern uint8_t sift_f2rs_preagg_cube_time_grain(const struct SiftPreaggCubeDesc *cd, const uint8_t *col_types,
												int32_t ncols);
extern void sift_f2rs_preagg_rank_stored(F2RsStoredRankKeyC *entries, int32_t n, uint32_t preferred,
										 uint64_t blcksz);
extern int32_t sift_f2rs_preagg_select_visible_parts(const F2RsVisiblePartCandC *cands, int32_t n,
													 uint64_t att_bloom, bool is_index_host,
													 uint32_t *out_indices);
extern bool sift_f2rs_preagg_live_part_eligible(uint8_t level, uint32_t nrows, uint32_t granule_rows,
												uint32_t part_flags, uint32_t vis, bool stored_live,
												bool deletes_heard, uint64_t cd_bloom, uint64_t att_bloom,
												bool meets_pend, bool has_pdel_and_cd);
extern bool sift_f2rs_preagg_whole_part_record_ok(bool has_lookup, uint8_t link_mode, bool is_slice,
												  uint32_t rec_granule, uint32_t rec_gran_span,
												  uint32_t desc_ngranules, uint32_t rec_flags);
extern bool sift_f2rs_preagg_dv_masks_equal(uint32_t bn, const uint64_t *bm, uint32_t dn,
											const uint64_t *dm, int32_t nwords);
extern uint8_t sift_f2rs_preagg_partbind_slot_action(bool cur_bound_derived, uint64_t cur_gen,
													 uint64_t cur_part_gen, uint16_t cur_sec_tag,
													 bool cur_has_pp, uint32_t cur_ngranules,
													 bool alt_bound_derived, uint64_t alt_gen,
													 uint64_t alt_part_gen, uint16_t alt_sec_tag,
													 bool alt_has_pp, uint32_t alt_ngranules,
													 uint64_t offer_gen, uint64_t derived_gen,
													 uint16_t want_tag);
extern bool sift_f2rs_preagg_live_parts_need_overlay(const F2RsLivePartCheckC *parts, int32_t n,
													 bool is_global_record);
extern bool sift_f2rs_preagg_collect_global_skips(const F2RsLivePartCheckC *parts, int32_t n,
												  int32_t members, uint64_t *skip_out, int32_t *nskip_out,
												  uint64_t *ng_out);
extern uint32_t sift_f2rs_preagg_stored_try_precheck(bool vis_per_row, bool is_granule_grain,
													 bool has_dv_blk, bool dv_unsettled,
													 bool granule_visible, bool live_inserts_visible);
extern double sift_f2rs_preagg_base_scan_rows(bool is_table, double rel_rows, double rel_tuples,
											  double prune, double granule_rows, bool has_scan,
											  double rows_in_units);
extern int32_t sift_f2rs_preagg_find_lookup_raw_leaf(const char *group_path, const char *name,
													 const bool *eligible, const char *const *paths,
													 int32_t ncols);
extern bool sift_f2rs_preagg_cand_matches_query(bool is_list_lookup, bool has_unnest,
												int32_t cand_group_leaf, bool elem_unnest,
												int32_t query_group_leaf);
extern void sift_f2rs_preagg_analyze_lookup_cubes(int32_t lookup_ncols, int32_t raw0, int32_t raw1,
												  const struct SiftPreaggCubeDesc *cubes, int32_t ncubes,
												  uint8_t *out_mask_out, bool *overall_rollup_out);
extern bool sift_f2rs_preagg_cand_beats_best(double base_rows, double cand_rows, double cand_coverage,
											 double cand_rank, uint32_t cand_oid, double best_rows,
											 double best_coverage, double best_rank, uint32_t best_oid);

/* ---- scan.c / topn.c / proj/sort_plan.c / unnest/pg_*.c ---- */

struct UnDictPairSlot;

extern uint8_t sift_f2rs_scan_leaf_json_tag(uint8_t col_type);
extern uint8_t sift_f2rs_scan_vec_dict_cap(bool has_ext, int32_t v, int32_t fvec, int32_t naggs,
										   uint32_t agg_kind);
extern uint32_t sift_f2rs_scan_shortcuts(bool has_emit, bool has_gate, bool has_scope_member,
										 bool has_pipe, bool has_rows, bool has_group, bool has_bq,
										 bool has_ext, bool star_ok, bool part_whole, bool tid_range,
										 bool has_cpu_rows, int32_t nkeys, bool chunked,
										 bool can_part_dict);
extern void sift_f2rs_scan_copy_vet_mask(const uint64_t *live, int32_t off, int32_t n,
										 uint64_t *dst, int32_t dst_words);

extern uint32_t sift_f2rs_topn_drop_theta_i64(uint64_t *cand, const int64_t *vals, const bool *isnull,
											  int32_t n, int64_t th, bool desc, bool nulls_first,
											  bool strict);
extern uint32_t sift_f2rs_topn_drop_theta_f64(uint64_t *cand, const double *vals, const bool *isnull,
											  int32_t n, int64_t th, bool desc, bool nulls_first,
											  bool strict);

extern bool sift_f2rs_sort_plan_residual_rows(int32_t limit, double rel_rows, bool has_residual,
											  double residual_sel, double sel_min, double max_rows,
											  double *read_rows_out);
extern void sift_f2rs_sort_plan_path_costs(bool is_table, bool is_ios, double base_rows, double read_rows,
										   double cpu_operator_cost, double cpu_tuple_cost,
										   double table_fetch_cost_per_row, double index_fetched_pages,
										   double allvisfrac, double spc_random,
										   double *startup_out, double *total_out);
extern int32_t sift_f2rs_sort_plan_store_att(bool is_table, int32_t store_natts, const int32_t *indexkeys,
											 int32_t ncolumns, int16_t attno);

extern bool sift_f2rs_unnest_dict_pair_lookup(const uint32_t *pidx, const uint32_t *codes_out, uint32_t m,
											  uint32_t dict_n, bool has_kexpr, const uint64_t *kexpr_valid,
											  uint32_t attr_type, bool attr_all_valid,
											  const uint64_t *attr_valid, const void *attr_data,
											  uint32_t attr_len, struct UnDictPairSlot *pair_ht,
											  uint32_t *pair_used, uint32_t *match_out, int64_t *uniq_attr,
											  uint32_t *uniq_code, uint32_t *uniq_slot, uint16_t *miss_row,
											  uint16_t *miss_uid, uint32_t *nuniq_out, uint32_t *nmiss_out);
extern bool sift_f2rs_unnest_dict_pair_finish(const uint32_t *mmatch, uint32_t nuniq, bool unique_keys,
											  const uint32_t *dim_next, uint32_t dim_nrows,
											  const uint32_t *uniq_slot, const uint16_t *miss_row,
											  const uint16_t *miss_uid, uint32_t nmiss,
											  struct UnDictPairSlot *pair_ht, uint32_t *match_out,
											  uint32_t m);
extern void sift_f2rs_unnest_gather_u32(const uint32_t *src, uint32_t src_len, const uint32_t *pidx,
										uint32_t m, uint32_t *dst);
extern bool sift_f2rs_unnest_gather_1key(const uint32_t *dim_row, const uint8_t *dim_multi,
										 uint32_t dict_cap, const uint32_t *codes_out, uint32_t m,
										 uint32_t *match_out);
extern bool sift_f2rs_unnest_dict_map_needs(int32_t ncols, bool eused0, bool force_all_fact,
											bool has_rslot_elem_use, const bool *nan_refused,
											const int32_t *direct_slots, int32_t ndirect,
											const int32_t *non_dict_dim_fslots, int32_t nfslots,
											const int32_t *on_dim_rslots, int32_t non_rslots,
											const int32_t *all_rslots, int32_t nall_rslots,
											bool *fact_need_out);
extern uint64_t sift_f2rs_unnest_dict_use_budget(uint32_t dict_n, uint64_t strview_sz, uint64_t vec_pad,
												 uint64_t pair_slot_sz, const uint64_t *drv_widths,
												 int32_t ndrv, const uint64_t *dim_kexpr_widths,
												 const bool *dim_1key_flags, int32_t ndims);

#endif
