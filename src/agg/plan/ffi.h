#ifndef SIFT_AGG_PLAN_FFI_H
#define SIFT_AGG_PLAN_FFI_H

#include "postgres.h"
#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"
#include "nodes/bitmapset.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#include "core/ffi.h"
#include "core/compat.h"
#include "core/sift_rs_ffi.h"
#include "host_pg/ffi_pg.h"
#include "core/host.h"
#include "agg/vec.h"
#include "agg/join/ffi.h"
#include "agg/win/datebin.h"
#include "agg/filter/ffi.h"
#include "agg/engine.h"
#include "agg/ext.h"

typedef struct SiftJoinOrigins SiftJoinOrigins;

extern SiftJoinOrigins *sift_cte_mark_join_origins(Query *query);
extern void sift_cte_restore_join_origins(PlannedStmt *stmt, const SiftJoinOrigins *origins);

struct HTAB;

#define SIFT_CTE_READ_MAX_STEPS	4096

typedef enum SiftCteReaders
{
	SIFT_CTE_READERS_TAKE,
	SIFT_CTE_READERS_TAKE_OR_EVALUATE,
	SIFT_CTE_READERS_UNION,
	SIFT_CTE_READERS_DIMENSION
} SiftCteReaders;

/* top is the statement, owner holds cte, and max_copies caps the expanded reader count (0 omits the cap). On success copies_out receives the expanded count when capped.
 * True when the body raises nowhere but in its output columns (covered by readers) or WHERE (covered by an unconditional reader). */
extern bool sift_cte_readers_raise_alike(Query *top, const Query *owner, const CommonTableExpr *cte, struct HTAB *folded_cache, SiftCteReaders proof, int max_copies, int *copies_out, const List *safe_queries, bool force_where_raises, bool *serial_append_needed, bool *full_join_order_needed, List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out);

/* in place, at every level: collapse contiguous runs of homogeneous same-key constant OR equalities into = ANY(...) (agg/plan/prednorm.c) */
extern void sift_agg_normalize_or_membership(Query *q);

/* in place, at every level of a SELECT: the LEFT JOIN LATERAL (.. LIMIT 1) that nothing reads is its left side */
extern void sift_agg_drop_unused_laterals(Query *q);

/* in place, at every level: GROUP BY GROUPING SETS of one non-empty set that no GROUPING() reads is that GROUP BY (agg/plan/gsets.c) */
extern void sift_agg_plain_grouping_sets(Query *q);
/* in place, across CTEs and subqueries: prune grouping sets whose omitted grouping key is strictly demanded non-NULL by every consumer (agg/plan/gsets.c) */
extern bool sift_agg_prune_grouping_sets(Query *q);

/* flat_rewrite.c, for agg/plan/invert.c: a query of one table whose rows only its WHERE and GROUP BY pick, whose WHERE cannot raise */
extern bool sift_agg_one_table(const Query *s);

#define SIFT_LATERAL_UNION_MAX_ARMS		64
#define SIFT_LATERAL_UNION_MAX_DISTINCT	512

/* walk n via expression_tree_mutator / fn while maintaining short-circuiting depth *in_short (skipping lateral_union arm-dispatch CASE) */
extern Node *sift_agg_short_mutator(Node *n, Node *(*fn) (Node *, void *), void *ctx, const PlannerInfo *root, int *in_short);

struct AggPlan;
struct SiftAggAggPrice;

/* What a planner does with a plan bound to one source of a fact: seeds the join of the statement in it and compiles the statement; for a partitioned fact it does so for a source of every partition */
typedef bool (*SiftAggCompileFn) (struct AggPlan *p, const void *stmt);
/* Adds the path of a plan that compiled: for a partitioned fact the one plan of all its partitions */
typedef void (*SiftAggAddFn) (struct AggPlan *p, const void *stmt);

extern bool sift_agg_compile_fact_source(struct AggPlan *p, GroupPathExtraData *extra, Relation rel);
extern AttrNumber sift_agg_top_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);

/* The paths of the fact of a join: for each source of a plain table, the one plan over the partitions of a partitioned table */
extern void sift_agg_fact_paths(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, SiftAggCompileFn compile, SiftAggAddFn add, const void *stmt);

/* the price of the scan of the index of the plan, bound once its pruning and route are fixed, which every arm of the candidate reads; NULL for a table or partitions */
extern const struct SiftAggAggPrice *sift_agg_plan_bound_scan(struct AggPlan *p);
/* the share of the granules a scan reads: those the key the parts are sorted by first keeps of a join of join_rows rows (spec.key_share), and those the scope route keeps */
extern double sift_agg_plan_read_share(const struct AggPlan *p, double join_rows);
extern void sift_agg_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

struct AggPlan;

extern Expr *sift_agg_guarded_qual(PlannerInfo *root, const RelOptInfo *rel, const RestrictInfo *ri);

/* JSON vars & tests */
extern Expr *sift_agg_plan_json_vars(struct AggPlan *p, const Expr *e, bool values);
/* agg/jsonb_order.c */
extern bool sift_agg_json_cast_order_ok(struct AggPlan *p);

extern struct HTAB *sift_cte_folded_cache(void);
extern bool sift_cte_float_agg_ok(const Aggref *a, Query *q, bool quiet_args);

/*
 * When a multi-arm aggregate over a materialized key CTE was collapsed to a one-pass
 * Sift Aggregate alternative that lost to the original probe plan on estimated cost,
 * build and plan a Query that evaluates the key CTE once and routes at runtime based on
 * actual key cardinality vs expected probe cost. Returns NULL if adaptive routing does
 * not apply or does not retain a Sift Aggregate scan.
 */
extern PlannedStmt *sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS,
												   const Query *alt_snap,
												   MemoryContext cx,
												   MemoryContext caller,
												   const PlannedStmt *plain,
												   const PlannedStmt *rewritten,
												   bool (*runs_agg) (const PlannedStmt *));

/* tail passes (sift_cost::plan_tail) */
#define SIFT_PT_CB_PARAMS void *ctx, uint32 op, uint64 a, uint64 b, uint64 c, int d, const uint64 *in_u64, int n_u64
#define SIFT_PT_EXT_PARAMS SIFT_PT_CB_PARAMS, const int32 *in_i32, int n_i32, uint64 *out
#define SIFT_PT_EXT_ARGS ctx, op, a, b, c, d, in_u64, n_u64, in_i32, n_i32, out

/* AST passes (plan rewrites, CTE and join engines) */
#define SIFT_AST_CB_PARAMS void *ctx, uint32 op, uint64 a, uint64 b, int c

typedef SiftStatus (*SiftPtPgCb) (SIFT_PT_CB_PARAMS, uint64 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftPtExtCb) (SIFT_PT_EXT_PARAMS, SiftErrBuf *err);

extern SiftStatus sift_pt_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, uint64 c, int d,
								const uint64 *in_u64, int n_u64, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_cte_pg_cb(SIFT_AST_CB_PARAMS, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_pt_run(uint32 entry, void *ctx, SiftPtPgCb pg_cb, SiftPtExtCb ext_cb,
								 const uint64 *args, int n_args, uint64 *out, int out_cap, SiftErrBuf *err);

/* The body that follows runs inside SIFT_HOST_TRY and may return early. */
#define SIFT_HOST_EXT_CB(name, params, args, ...) \
	static void name##_body(params); \
	static SiftStatus \
	name(params, SiftErrBuf *err) \
	{ \
		SiftStatus	st = SIFT_STATUS_OK; \
		__VA_ARGS__; \
		SIFT_HOST_TRY(err, st) \
		{ \
			name##_body(args); \
		} \
		SIFT_HOST_CATCH(); \
		return st; \
	} \
	static void name##_body(params)

#define SIFT_PT_EXT_CB(name) SIFT_HOST_EXT_CB(name, SIFT_PT_EXT_PARAMS, SIFT_PT_EXT_ARGS, )

#define SIFT_U64(x) ((uint64) (uintptr_t) (x))
#define SIFT_U64S(...) (const uint64[]) {__VA_ARGS__}, lengthof(((const uint64[]) {__VA_ARGS__}))

static inline uint64
sift_pt_run(uint32 entry, void *ctx, SiftPtExtCb ext_cb, const uint64 *args, int n_args)
{
	uint64		out[2] = {0};

	SIFT_RS_CALL(NULL, sift_rs_pt_run(entry, ctx, sift_pt_pg_cb, ext_cb, args, n_args, out, 2, &_sift_eb));
	return out[0];
}

typedef struct SiftFilterReg SiftFilterReg;

extern SiftFilterReg *sift_freg_create(MemoryContext cx);
/* The number of the clause whose canonical bytes are given (the same bytes: the same number), -1 when it would be the 65th distinct clause */
extern int	sift_freg_add(SiftFilterReg *r, const void *canon, uint32 len);

extern char *sift_agg_index_advice(Relation base, const SiftAggSpec *spec);

struct SiftAggAggPrice;

/* the price of reading the spec from a summary of base: scan, the price of the scan of base (agg/cost/card.h; NULL for a table or partitions) */
extern double sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec, const struct SiftAggAggPrice *scan,
									 double groups, double input_rows, Path *path, double *scale_out);
extern bool sift_agg_preagg_has_elem_distinct(RelOptInfo *rel);
extern double sift_agg_preagg_base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
											 const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);
extern double sift_agg_preagg_choose(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
									 SiftAggSpec *spec, double groups, double rows, Cost normal, Cost emit);

struct SiftAggRelSource;

/* the rows of the one table of the statement, all of them in the order of its ORDER BY, from the columns of its store: the input of a node above that reads every row (Sift Distinct On); NULL when the store cannot give them */
extern Path *sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel);
extern void sift_agg_rows_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const struct SiftAggRelSource *s, const SiftAggSpec *spec, Cost *open, Cost *total);
extern double sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks);

struct AggPlan;

extern bool sift_agg_unnest_column(struct AggPlan *p, const Expr *e, SiftAggCol *out);
/* the quals of a relation (RestrictInfo) as the executor of the statement runs them */
extern List *sift_agg_quals_in_order(PlannerInfo *root, List *infos);
extern bool sift_agg_unnest_test_ri(const struct AggPlan *p, const RestrictInfo *ri);

struct AggPlan;

/* The base relations of a join relation: its relids without the joins of the query */
extern Relids sift_agg_plan_base_relids(PlannerInfo *root, RelOptInfo *rel);

typedef struct SiftAggCompileSnap
{
	int			nderive;
	bool		derive_raises;
	int			nfcols;
	int			nfilters;
	int			nfreg;
	int			npgexpr;
	int			njmembers;
	int			njexpr;
	bool		jexpr_row;
	int			nrcol;
	SiftAggXElem elem;
	int			elem_nnames;
	int			nstreams;
	SiftAggXElem streams[SIFT_AGG_XSTREAMS - 1];
	int			stream_nnames[SIFT_AGG_XSTREAMS - 1];
	int			npay[SIFT_STAR_MAX_DIMS];
	int			jexpr_last_order;
	bool		jexpr_unordered;
	bool		heap_rows;
} SiftAggCompileSnap;

extern SiftAggCompileSnap sift_agg_compile_snap(const struct AggPlan *p);
/* the class equates expressions of the query: a sort key (GROUP BY, ORDER BY) is a class of its one expression, which joins nothing */
extern bool sift_agg_ec_equates(const EquivalenceClass *ec);
extern bool sift_agg_std_ec_ops(const EquivalenceClass *ec);
/* The pieces of the planner of a star join that the planner of the other joins (agg/join/plan.h) reuses */
extern bool sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid);
extern bool sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims);
extern bool sift_agg_join_for_clauses(PlannerInfo *root, Relids base, bool (*fn) (RestrictInfo *ri, void *arg), void *arg);
extern const OpExpr *sift_agg_join_key_op(const RestrictInfo *ri, bool *null_safe);

#endif
