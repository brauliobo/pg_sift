/*
 * host_pg/plan_bridge.h - C-ABI declarations for Rust planner_ir_ffi + PG 17/18/19/20-dev
 * version-independent planner compatibility helpers.
 *
 * All #if PG_VERSION_NUM planner churn lives inside src/host_pg/.
 */
#ifndef SIFT_HOST_PG_PLAN_BRIDGE_H
#define SIFT_HOST_PG_PLAN_BRIDGE_H

#include "postgres.h"

#include "catalog/pg_constraint.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "optimizer/cost.h"
#include "utils/guc.h"

#include "core/compat.h"
#include "host_pg/ffi_pg.h"

/* Opaque Rust planner handles */
typedef struct SiftRsCatalog SiftRsCatalog;
typedef struct SiftRsRefusalTrace SiftRsRefusalTrace;

/* QueryFlags bit constants matching sift_plan_ir::QueryFlags */
#define SIFT_QFLAG_HAS_AGGS          (1U << 0)
#define SIFT_QFLAG_HAS_WINDOWS       (1U << 1)
#define SIFT_QFLAG_HAS_SRFS          (1U << 2)
#define SIFT_QFLAG_HAS_RLS           (1U << 3)
#define SIFT_QFLAG_HAS_ROW_MARKS     (1U << 4)
#define SIFT_QFLAG_HAS_MODIFYING_CTE (1U << 5)
#define SIFT_QFLAG_HAS_DISTINCT_ON   (1U << 6)
#define SIFT_QFLAG_HAS_SUBLINKS      (1U << 7)
#define SIFT_QFLAG_SERIALIZABLE      (1U << 8)
#define SIFT_QFLAG_FORCE_AGG         (1U << 9)
#define SIFT_QFLAG_IS_UTILITY        (1U << 12)

/* HookStage codes matching planner_ir_ffi::decode_hook_stage */
#define SIFT_HOOK_PLANNER_TOP        0U

typedef struct SiftRsPgCaps
{
	uint16		pg_major;
	bool		json_null_cast_raises;
	bool		supports_semi_unique_path;
	bool		rowcompare_index_quals;
	bool		tracks_disabled_nodes;
	bool		supports_not_enforced;
	bool		supports_explain_sift;
} SiftRsPgCaps;

typedef struct SiftRsPgCostParams
{
	double		seq_page_cost;
	double		random_page_cost;
	double		cpu_tuple_cost;
	double		cpu_index_tuple_cost;
	double		cpu_operator_cost;
	double		parallel_setup_cost;
	double		parallel_tuple_cost;
	uint64		work_mem_bytes;
	double		hash_mem_multiplier;
	double		effective_cache_pages;
	double		shared_buffers_pages;
	int32		max_parallel_workers_per_gather;
	uint32		granule_rows;
	bool		enable_hashagg;
	bool		enable_hashjoin;
	bool		enable_nestloop;
	bool		enable_indexscan;
	bool		enable_seqscan;
} SiftRsPgCostParams;

typedef struct SiftRsPlannerConfig
{
	bool		enable_agg;
	bool		enable_scope;
	bool		enable_star;
	bool		enable_unnest;
	bool		enable_hybrid;
	bool		enable_fuse;
	bool		enable_cte_rewrite;
	bool		enable_adaptive_keys;
	bool		force_agg;
} SiftRsPlannerConfig;

typedef struct SiftRsPathCost
{
	int32		disabled_nodes;
	double		startup;
	double		total;
} SiftRsPathCost;

typedef struct SiftRsRelDesc
{
	uint32		rti;
	uint8		rte_kind;
	bool		is_partitioned;
	bool		is_inh_parent;
	bool		has_sift_source;
	bool		sift_is_table;
	bool		has_security_barrier;
	bool		has_tablesample;
	uint8		adaptive_branch;
	uint32		rel_oid;
	uint32		sift_source_oid;
	uint32		sift_index_id;
	double		pg_rows;
	double		pg_tuples;
	double		pg_pages;
	double		allvis_frac;
	int32		reltarget_width;
	SiftRsPathCost cheapest_cost;
	uint32		cheapest_path_node;
	uint64		lateral_relid_mask;
	uint16		cte_levelsup;
	bool		has_func_expr;
	uint32		func_expr_id;
} SiftRsRelDesc;

typedef struct SiftRsDecisionSummary
{
	uint32		action_count;
	uint32		refusal_count;
	uint32		card_estimates;
	uint32		scope_checks;
	uint32		cte_variants_tried;
	uint32		paths_emitted;
} SiftRsDecisionSummary;

typedef struct SiftRsPlanActionView
{
	uint8		action_kind;
	uint8		sub_kind;
	bool		bool_flag0;
	bool		bool_flag1;
	uint32		rel_id;
	uint32		index_id;
	uint32		aux_u32;
	int32		workers;
	SiftRsPathCost cost;
	double		rows;
} SiftRsPlanActionView;

typedef struct SiftRsCteStep
{
	bool		done;
	uint8		variant;
	bool		pin_join_origins;
	bool		drop_redundant_lineage_quals;
	bool		scope_only_inline;
	bool		lateral_share;
	bool		union_buckets;
	bool		runs_agg_scan;
	uint32		variants_evaluated;
	SiftRsPathCost cost;
} SiftRsCteStep;

typedef struct SiftRsPlannedStmtSummary
{
	SiftRsPathCost cost;
	bool		has_equiv_plain_cost;
	double		equiv_plain_cost;
	bool		runs_agg_scan;
	bool		has_scope;
	bool		has_parallel_append;
	bool		repeated_lateral_work;
	bool		union_scans_safe;
	bool		full_join_order_needed;
} SiftRsPlannedStmtSummary;

typedef struct SiftRsCteEligibility
{
	bool		has_cte;
	bool		scannable;
	bool		lateral_share_eligible;
	bool		union_buckets_eligible;
	bool		pin_join_origins;
	uint32		n_dim_ctes;
	uint32		n_scope_ctes;
	uint32		n_inline_ctes;
	uint32		n_raising_ctes;
} SiftRsCteEligibility;

typedef struct SiftRsFuseArmDesc
{
	uint32		arm_id;
	uint32		index_oid;
	bool		is_table;
	bool		parallel;
	bool		ordered;
	bool		unnest;
	bool		param_exec;
	bool		cube_served;
	bool		dependency;
	bool		session_dep;
	uint32		nparts;
	uint64		parts_sig;
	uint64		snap_id;
	uint64		raise_mask;
	uint64		route_sig;
	uint64		jsonqual_sig;
} SiftRsFuseArmDesc;

typedef struct SiftRsPartLeafPrice
{
	double		fixed;
	double		open;
	double		run;
	double		emit;
	double		alone;
	double		rows;
	double		tuples;
} SiftRsPartLeafPrice;

typedef struct SiftRsStarDimPassIn
{
	double		reads;
	double		parts;
	double		bytes;
	double		reread_cost;
} SiftRsStarDimPassIn;

/* ---- Rust planner_ir_ffi extern declarations ---- */
extern SiftRsQueryIr *sift_rs_query_ir_new(uint8 hook_stage, uint8 upper_kind, uint16 query_level,
										   uint32 flags, const SiftRsPgCaps *caps,
										   const SiftRsPgCostParams *cost_params);
extern void sift_rs_query_ir_drop(SiftRsQueryIr *ir);
extern uint32 sift_rs_query_ir_add_rel(SiftRsQueryIr *ir, const SiftRsRelDesc *desc,
									   const char *name_ptr, size_t name_len,
									   const char *cte_name_ptr, size_t cte_name_len);
extern uint32 sift_rs_query_ir_add_var_expr(SiftRsQueryIr *ir, uint32 pg_node, uint32 typid,
											int32 typmod, uint32 collation, uint32 props,
											uint32 rti, int16 attno, uint16 levelsup);
extern uint32 sift_rs_query_ir_add_const_expr(SiftRsQueryIr *ir, uint32 pg_node, uint32 typid,
											  uint8 kind, int64 i64_val, double f64_val,
											  const char *text_ptr, size_t text_len);
extern uint32 sift_rs_query_ir_add_node_expr(SiftRsQueryIr *ir, uint32 pg_node, uint32 typid,
											 uint32 props, double eval_cost, uint8 node_tag,
											 uint8 code, uint32 aux_oid, const uint32 *args,
											 uint32 nargs, uint64 var_relids_mask);
extern uint32 sift_rs_query_ir_add_qual(SiftRsQueryIr *ir, uint32 pg_node, uint32 expr_id,
										uint64 required_relids_mask, bool is_join_clause,
										bool is_pushed_down, uint32 position);
extern void sift_rs_query_ir_add_target(SiftRsQueryIr *ir, int16 resno, uint32 expr_id,
										bool resjunk, uint32 sort_group_ref,
										const char *name_ptr, size_t name_len);
extern void sift_rs_query_ir_add_sort_group(SiftRsQueryIr *ir, uint8 clause_kind, uint32 tle_ref,
											bool has_expr, uint32 expr_id, uint32 eqop,
											uint32 sortop, bool desc, bool nulls_first,
											bool hashable);
extern void sift_rs_query_ir_add_cte(SiftRsQueryIr *ir, const char *name_ptr, size_t name_len,
									 bool recursive, uint8 materialize, uint32 ref_count,
									 bool is_dimension_like, bool is_scope_pairs,
									 bool has_sift_scan, bool has_raising_expr,
									 bool has_lateral_ref, double est_rows);
extern void sift_rs_query_ir_add_existing_path(SiftRsQueryIr *ir, uint32 pg_node,
											   bool is_sift_path, bool is_ordered,
											   bool is_native_index_lookup,
											   SiftRsPathCost cost, double rows);
extern void sift_rs_query_ir_set_union_all_arms(SiftRsQueryIr *ir, uint32 fact_oid,
												uint32 n_agg_arms);

extern SiftRsCatalog *sift_rs_catalog_new(void);
extern void sift_rs_catalog_drop(SiftRsCatalog *cat);
extern uint32 sift_rs_catalog_add_store(SiftRsCatalog *cat, uint32 index_oid, uint32 rel_oid,
										bool is_table, bool jsonb_raise_after_quals,
										bool supports_scope_summary, bool supports_scope_router,
										double live_rows, uint64 total_granules,
										const int16 *attnos, const uint32 *typids, uint32 natts);
extern bool sift_rs_catalog_add_scope(SiftRsCatalog *cat, uint32 index_id, uint32 ord,
									  uint32 summary_oid, uint8 readiness, int32 member_col,
									  int32 time_col, uint32 pairs_rel_oid, int16 pairs_member_att,
									  int16 pairs_key_att, bool pairs_multiset,
									  const char *key_name_ptr, size_t key_name_len);

extern SiftStatus sift_rs_plan_query(const SiftRsQueryIr *ir, const SiftRsCatalog *catalog,
									 const SiftRsPlannerConfig *cfg, SiftRsPlanDecision **out,
									 SiftErrBuf *err);
extern SiftStatus sift_rs_plan_scope(const SiftRsQueryIr *ir, const SiftRsCatalog *catalog,
									 SiftRsPlanDecision **out, SiftErrBuf *err);
extern void sift_rs_decision_drop(SiftRsPlanDecision *dec);
extern bool sift_rs_decision_summary(const SiftRsPlanDecision *dec, SiftRsDecisionSummary *out);
extern bool sift_rs_decision_get_action(const SiftRsPlanDecision *dec, uint32 idx,
										SiftRsPlanActionView *out);
extern bool sift_rs_decision_get_refusal(const SiftRsPlanDecision *dec, uint32 idx,
										 char *arm_buf, size_t arm_cap, char *slug_buf,
										 size_t slug_cap, char *detail_buf, size_t detail_cap);

extern SiftRsCteDriver *sift_rs_cte_driver_new(const SiftRsPlannerConfig *cfg);
extern void sift_rs_cte_driver_drop(SiftRsCteDriver *driver);
extern bool sift_rs_cte_driver_begin(SiftRsCteDriver *driver, const SiftRsQueryIr *ir,
									 const SiftRsCatalog *catalog, SiftRsCteStep *out);
extern bool sift_rs_cte_driver_feed(SiftRsCteDriver *driver,
									const SiftRsPlannedStmtSummary *summary, SiftRsCteStep *out);
extern bool sift_rs_cte_analyze_eligibility(const SiftRsQueryIr *ir, const SiftRsCatalog *catalog,
											SiftRsCteEligibility *out);
extern bool sift_rs_plan_no_costlier(int32 a_disabled, double a_total, int32 b_disabled,
									 double b_total, double fuzz);
extern bool sift_rs_plan_no_costlier_plain(int32 rew_disabled, double rew_total,
										   int32 plain_disabled, double plain_total,
										   bool has_equiv, double equiv_plain, double fuzz,
										   double *eff_plain_out);
extern double sift_rs_plan_equiv_cost(double plain_total, double plain_own, double child_scaled,
									  double row_scale);
extern bool sift_rs_compute_adaptive_breakeven(double per_key_probe_cost, double one_pass_scan_cost,
											   uint32 *threshold_out);
extern bool sift_rs_rank_sort_eligible(bool bound, bool parallel, double plan_rows, double min_rows,
									   int32 num_cols, int32 max_keys, bool all_keys_ok,
									   bool single_int_cmp);
extern int32 sift_rs_cte_copy_cap(int32 copies, const int32 *body_copies,
								  const int32 *body_expanded, uint32 n_body, int32 max_copies,
								  int32 max_nested);
extern uint32 sift_rs_prune_partitions(bool has_lo, int64 lo, bool has_hi, int64 hi,
									   const uint32 *rel_ids, const int64 *part_los,
									   const int64 *part_his, uint32 nparts, uint32 *keep_out);

extern bool sift_rs_fuse_union_keys(const int64 *a_lo, const int64 *a_hi, uint32 na,
									const int64 *b_lo, const int64 *b_hi, uint32 nb,
									uint32 max_spans, int64 *out_lo, int64 *out_hi, uint32 *out_n);
extern bool sift_rs_fuse_union_time(const bool *a_use, const int64 *a_lo, const int64 *a_hi,
									const bool *b_use, const int64 *b_lo, const int64 *b_hi,
									uint32 ncols, bool *out_use, int64 *out_lo, int64 *out_hi);
extern bool sift_rs_fuse_arm_excluded(bool param_exec, bool cube_served, bool dependency,
									  bool session_dep, bool cursor_exec, uint64 raise_mask);
extern bool sift_rs_fuse_arms_may_fuse(const SiftRsFuseArmDesc *lead, const SiftRsFuseArmDesc *cand,
									   bool cursor_exec);
extern uint32 sift_rs_fuse_plan_cohorts(const SiftRsFuseArmDesc *arms, uint32 narms,
										bool cursor_exec, int32 *cohort_of_arm);

extern bool sift_rs_price_partitioned_scan(const SiftRsPartLeafPrice *leaves, uint32 nleaves,
										   bool all_alike, bool has_start_prune,
										   double start_prune_share, double cpu_operator_cost,
										   double *startup_out, double *total_out,
										   double *rows_out);
extern double sift_rs_star_str_bytes(const uint8 *kcls, uint32 nkeys, const uint8 *pcls,
									 uint32 npay, double row_width, double align_bytes);
extern uint32 sift_rs_star_spill_passes(uint8 mode, bool has_residual_on, uint32 nkeys, uint32 npay,
										double rows, double str_bytes, double bytes,
										uint64 budget_bytes, uint32 max_parts);
extern bool sift_rs_star_pass_cost(const SiftRsStarDimPassIn *dims, uint32 ndims,
								   double fact_scan_cost, double seq_page_cost, double *passes_out,
								   double *cost_out);
extern uint32 sift_rs_scope_readiness_refusal(uint8 readiness);
extern const char *sift_rs_scope_repair_reason(bool distinct, bool minmax, bool updated);
extern bool sift_rs_scope_dim_set_elem_ok(uint8 dim_kind, uint32 elem_typid, bool coll_valid,
										  bool coll_det);
extern uint32 sift_rs_refusal_arm_why(bool used, double scan, double normal, double spill,
									  bool placed, double why_rows, double scan_rows,
									  uint32 raw_why);
extern bool sift_rs_refusal_slug_meta(uint32 code, char *slug_buf, size_t slug_cap,
									  char *sentence_buf, size_t sentence_cap, char *action_buf,
									  size_t action_cap, bool *is_limit_out, bool *by_design_out);
extern SiftRsRefusalTrace *sift_rs_refusal_trace_new(void);
extern void sift_rs_refusal_trace_drop(SiftRsRefusalTrace *trace);
extern bool sift_rs_refusal_trace_record(SiftRsRefusalTrace *trace, const char *arm_ptr,
										 size_t arm_len, uint32 slug_code, const char *detail_ptr,
										 size_t detail_len, bool of_shape, double refused_rows,
										 bool has_costs, double scan_cost, double normal_cost,
										 uint32 candidate_oid);
extern void sift_rs_refusal_trace_mark_used(SiftRsRefusalTrace *trace, const char *arm_ptr,
											size_t arm_len);
extern size_t sift_rs_refusal_trace_render(SiftRsRefusalTrace *trace, char *buf, size_t cap);

extern bool sift_rs_check_jsonb_safety(const SiftRsQueryIr *ir, const SiftRsCatalog *catalog,
									   uint32 fact_rti, uint32 index_id, uint32 *slug_code_out,
									   char *detail_buf, size_t detail_cap);
extern bool sift_rs_normalize_quals(const SiftRsQueryIr *ir, uint32 *n_terms_out,
									uint32 *n_jsonb_out, uint32 *n_time_out,
									bool *contradiction_out);
extern bool sift_rs_extract_time_bounds(const SiftRsQueryIr *ir, uint32 rti, int16 attno,
										bool *has_lo_out, int64 *lo_out, bool *has_hi_out,
										int64 *hi_out, bool *empty_out);
extern bool sift_rs_date_trunc_unit(const char *name_ptr, size_t name_len, int64 *stride_out);
extern bool sift_rs_calendar_grain_unit(bool is_field, const char *name_ptr, size_t name_len,
										int32 *keep_out, int32 *stays_out);
extern bool sift_rs_calendar_grain_step(uint8 in_clock, uint8 own_clock, int32 own_keep,
										int32 own_stays, uint8 arg_clock, int32 arg_keep,
										int32 arg_stays, uint8 *out_clock, int32 *out_keep,
										int32 *out_stays);
extern bool sift_rs_json_len_int4_const(uint32 typid, int64 val, int32 *out_i32);

/* ---- PG 17/18/19/20-dev version-abstracted helpers (implemented in host_pg/plan_extract.c) ---- */
extern SiftRsPgCaps sift_pg_plan_caps(void);
extern SiftRsPgCostParams sift_pg_cost_params(void);
extern SiftRsPlannerConfig sift_pg_planner_config(void);
extern int32 sift_pg_path_disabled_nodes(const Path *p);
extern void sift_pg_path_set_disabled_nodes(Path *p, int32 n);
extern bool sift_pg_path_more_disabled(const Path *a, const Path *b);
extern bool sift_pg_path_less_disabled(const Path *a, const Path *b);
extern bool sift_pg_rte_is_group(const RangeTblEntry *rte);
extern List *sift_pg_rte_groupexprs(const RangeTblEntry *rte);
extern List **sift_pg_rte_groupexprs_mut(RangeTblEntry *rte);
extern bool sift_pg_constraint_enforced(Form_pg_constraint con);
extern bool sift_pg_is_right_semi_join(JoinType jt);
extern Node *sift_pg_append_part_prune(const PlannedStmt *stmt, const Plan *plan);
extern bool sift_pg_supports_semi_unique_path(void);

/* Single-pass PG PlannerInfo / Query -> Rust QueryIr + StoreCatalogSnapshot extractor */
extern SiftRsQueryIr *sift_pg_extract_query_ir(const PlannerInfo *root, const Query *parse,
											   const RelOptInfo *rel, uint8 hook_stage,
											   uint8 upper_kind, SiftRsCatalog **catalog_out);

/* Convenience helper to run sift_rs_plan_query on an extracted QueryIr */
extern SiftRsPlanDecision *sift_pg_run_plan_ir(const PlannerInfo *root, const Query *parse,
											   const RelOptInfo *rel, uint8 hook_stage,
											   uint8 upper_kind);


/* Snapshot & bridge helpers (src/host_pg/plan_bridge.c) */
extern void sift_pg_snapshot_cost_params(SiftRsPbCostParams *out);
extern void sift_pg_snapshot_planner_config(SiftRsPbPlannerConfig *out);
extern SiftRsPlanDecision *sift_pg_plan_bridge_run(PlannerInfo *root,
												   uint32_t hook_stage,
												   uint32_t upper_kind,
												   const SiftRsPbPlannerConfig *cfg);
extern SiftRsCteDriver *sift_pg_cte_driver_open(MemoryContext cx,
												const SiftRsPbPlannerConfig *cfg);
extern void sift_pg_cte_driver_begin(SiftRsCteDriver *drv,
									 const SiftRsQueryIr *ir,
									 const SiftRsStoreCatalog *cat,
									 SiftRsPbCteStep *step_out);
extern void sift_pg_cte_driver_feed(SiftRsCteDriver *drv,
									const SiftRsPbStmtSummary *summary,
									SiftRsPbCteStep *step_out);

#endif							/* SIFT_HOST_PG_PLAN_BRIDGE_H */
