/*
 * host_pg/plan_bridge.h - C-ABI declarations for Rust agg::plan + PG 17/18/19/20-dev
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

/* HookStage codes matching agg::plan::abi::ir::decode_hook_stage */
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

/* ---- PG 17/18/19/20-dev version-abstracted helpers (implemented in host_pg/plan_extract.c) ---- */
extern SiftRsPgCaps sift_pg_plan_caps(void);
extern SiftRsPgCostParams sift_pg_cost_params(void);
extern SiftRsPlannerConfig sift_pg_planner_config(void);
extern int32 sift_pg_path_disabled_nodes(const Path *p);
extern void sift_pg_path_set_disabled_nodes(Path *p, int32 n);
extern bool sift_pg_path_more_disabled(const Path *a, const Path *b);
extern bool sift_pg_path_less_disabled(const Path *a, const Path *b);
extern bool sift_pg_constraint_enforced(Form_pg_constraint con);
extern Node *sift_pg_append_part_prune(const PlannedStmt *stmt, const Plan *plan);

#endif							/* SIFT_HOST_PG_PLAN_BRIDGE_H */
