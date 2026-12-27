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
