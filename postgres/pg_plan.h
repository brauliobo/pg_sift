#ifndef SIFT_HOST_PG_AGG_PLAN_PG_H
#define SIFT_HOST_PG_AGG_PLAN_PG_H
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
#include "postgres/ffi.h"
#include "agg/ffi.h"
#include "utils/selfuncs.h"
#ifndef SIFT_U64_PTR
#define SIFT_U64_PTR(p) ((uint64) (uintptr_t) (p))
#endif
static inline uint64
ap_f64_u64(double v)
{
	uint64		u = 0;
	memcpy(&u, &v, sizeof(u));
	return u;
}
static inline double
ap_u64_f64(uint64 u)
{
	double		v = 0.0;
	memcpy(&v, &u, sizeof(v));
	return v;
}

typedef struct S1Io
{
	uint64		subject;
	uint64		input;
	uint64		context;
	uint64		target;
	uint64		data;
	uint64		callback;
	int64		mode;
	int64		detail;
	int64		option;
	int64		auxiliary;
	double		estimate;
	double		rows;
	double		cost;
	double		fraction;
	uint64		out[4];
} S1Io;
#include "postgres/requests.h"
#define sift_rs_s1_call ((SiftStatus (*)(uint32 entry, S1Io *io, SiftErrBuf *err)) sift_vtbl_agg_plan_host_pg[358])
typedef struct ApPlannerSettings
{
	void *current_context;
	void *transaction_context;
	uint64 flags;
	uint64 work_budget;
	uint64 cache_bytes;
	uint64 parallel_cost_bits;
	uint64 block_size;
	uint64 version;
	int64 work_mem;
	int64 max_workers;
	int64 cache_pages;
	int64 min_rows;
	double operator_cost;
	double tuple_cost;
	double index_cost;
	double seq_cost;
	double random_cost;
	double setup_cost;
} ApPlannerSettings;
extern void sift_ap_planner_settings(ApPlannerSettings *out);
extern uint64 sift_ap_plan_gen;
extern void sift_ap_plan_cache_begin(void);
extern void sift_ap_plan_cache_end(void);
typedef struct ApExpressionLimits
{
	uint64 case_conds;
	uint64 arith_tokens;
	uint64 arith_stack;
	uint64 topk_items;
	uint64 topk_k;
	uint64 lock_k;
	uint64 union_arms;
	uint64 union_distinct;
} ApExpressionLimits;
extern void sift_ap_expression_limits(ApExpressionLimits *out);
typedef struct ApPlanLimits
{
	uint64 cte_steps;
	uint64 derived;
	uint64 in_elems;
	uint64 memo_entries;
	uint64 scope_members;
	uint64 first_oid;
	uint64 join_vars;
	uint64 index_vars;
} ApPlanLimits;
extern void sift_ap_plan_limits(ApPlanLimits *out);
typedef struct ApPlannerConstants
{
	uint64 group_agg;
	uint64 distinct;
	uint64 ordered;
	uint64 final_stage;
	uint64 encoding;
	uint64 plan_sizes;
	uint64 store_sizes;
} ApPlannerConstants;
extern void sift_ap_planner_constants(ApPlannerConstants *out);
typedef struct ApPlanMethods
{
	void *group;
	void *scan;
	void *ordered;
	void *push;
} ApPlanMethods;
extern void sift_ap_plan_methods(ApPlanMethods *out);
typedef struct ApPathSettings
{
	uint64 distinct_expr;
	uint64 custom_scan;
	uint64 null_if;
	uint64 seq_scan;
	uint64 values_scan;
	uint64 index_only;
	uint64 flags;
	double disable_cost;
	double parallel_cost;
	double granule_rows;
} ApPathSettings;
extern void sift_ap_path_settings(ApPathSettings *out);
typedef struct ApStoreSettings
{
	uint64 block_limits;
	uint64 slot_sizes;
	uint64 match_op;
	uint64 match_func;
	uint64 match_index;
	uint64 format_version;
	uint64 semi_planning;
	uint64 array_size;
} ApStoreSettings;
extern void sift_ap_store_settings(ApStoreSettings *out);
typedef struct ApScanSettings
{
	uint64 col_am;
	uint64 scope_am;
	uint64 table_am;
	uint64 preagg_am;
	uint64 proj_am;
	uint64 score;
	uint64 max_score;
	uint64 flags;
	int64 buffers;
	double hash_multiplier;
} ApScanSettings;
extern void sift_ap_scan_settings(ApScanSettings *out);
extern void sift_ap_set_without_agg(bool value);
extern SiftStatus sift_ap_parent_members(const EquivalenceClass *ec, uint64 *out, SiftErrBuf *err);
extern uint64 sift_ap_rel_flags(const RelOptInfo *p);
extern uint64 sift_ap_row_kind(const RowCompareExpr *p);
extern uint64 sift_ap_disabled(const Path *p);
extern uint64 sift_ap_descending(const PathKey *p);
extern uint64 sift_ap_scan_flags(const CustomScan *p);
extern uint64 sift_ap_part_count(const RelOptInfo *p);
typedef struct ApPartKey
{
	uint64 exprs, family, collation;
} ApPartKey;
extern ApPartKey sift_ap_part_key(const RelOptInfo *p, int64 idx);
typedef struct ApRelation
{
	uint64 natts, generated, options, size, oid;
} ApRelation;
typedef struct ApIndexRelation
{
	uint32 oid, am, index_relid;
	int16 first_key;
	bool has_index, valid_lead;
} ApIndexRelation;
extern ApIndexRelation sift_ap_index_metadata(const RelationData *rel);
extern ApRelation sift_ap_relation_info(const RelationData *p);
typedef struct ApStoreFeatures
{
	uint64 zone, order, json, scope;
} ApStoreFeatures;
typedef struct ApInterval
{
	uint64 infinite, month, day, time;
} ApInterval;
extern ApInterval sift_ap_interval(const Const *p);
extern uint64 sift_ap_tid(const Const *p);
extern uint64 sift_ap_group_path(const CustomPath *p);
extern uint64 sift_ap_agg_path(const CustomPath *p);
extern uint64 sift_ap_method_flags(const CustomScan *p);
extern uint64 sift_ap_scan_order(const CustomScan *p);
extern uint64 sift_ap_struct_size(uint64 id);
extern SiftStatus sift_ap_lookup_proc_row(Oid fn, uint64 *flags, uint64 *ns, uint64 *is_gs, bool *found, SiftErrBuf *err);
extern uint64 sift_ap_opaque_node_layout(uint64 kind, uint32 *tag);
extern void sift_ap_set_explain_refusals(bool value);
extern void sift_ap_set_hashjoin(bool value);
extern void sift_ap_count_specs(void);
extern void sift_ap_count_legs(void);
#define AP_PG_CALL(name, params, ...) \
	SiftStatus name params \
 { \
  SiftStatus st = SIFT_STATUS_OK; \
  SIFT_HOST_TRY(err, st) { __VA_ARGS__; } \
  SIFT_HOST_CATCH(); \
  return st; \
 }
typedef struct ApExpandedRte
{
	List *names;
	List *columns;
} ApExpandedRte;
extern SiftStatus sift_ap_ast_has_vars(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_agg(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_window(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_leaked_vars(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_implied(Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_refuted(Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_set_op(Node *n, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_varattnos(Node *n, uint64 first, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_combine_tables(Query *query, const Query *source, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_map_attnos(Node *n, void *other, uint64 first, int64 index, int64 level, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_expand_rte(Node *n, int64 index, ApExpandedRte *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_and_qual(Node *n, void *other, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_strip_coercions(Node *n, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_varnos(Node *n, void *other, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_varnos_at_level(Node *n, void *other, int64 index, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_vars_of_level(Node *n, int64 index, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_nonnullable(Node *n, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_jointree_relids(Node *n, uint64 first, uint64 second, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_add_nulling(Node *n, void *other, void *parent, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_permissions(Node *n, void *other, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_attrmap(int64 index, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_coerce(Node *n, uint64 first, uint64 second, int64 index, uint64 explicit_cast, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_actual_clauses(Node *n, uint64 first, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_adjust_appendrel(Node *n, void *other, void *parent, void *child, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_quote_name(const char *name, char **out, SiftErrBuf *err);
extern SiftStatus sift_ap_format_string(const char *fmt, const char *value, char **out, SiftErrBuf *err);
extern SiftStatus sift_ap_report_error(int code, const char *msg, SiftErrBuf *err);
extern SiftStatus sift_ap_mutate_expr_buffer(Node *node, uint64 *buffer, size_t capacity, bool apply, uint64 *out, SiftErrBuf *err);
typedef bool (*ApWalk) (void *, void *, SiftStatus *, SiftErrBuf *);
typedef void *(*ApMutate) (void *, void *, SiftStatus *, SiftErrBuf *);
extern SiftStatus sift_ap_walk_expr(Node *node, ApWalk callback, void *context, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_mutate_expr(Node *node, ApMutate callback, void *context, Node **out, SiftErrBuf *err);
extern SiftStatus sift_ap_raw_walk_expr(Node *node, void *context, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_mutate_query_buffer(Query *node, uint64 *buffer, size_t capacity, bool apply, int flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_walk_query(Query *node, ApWalk callback, void *context, int flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_mutate_query(Query *node, ApMutate callback, void *context, int flags, Node **out, SiftErrBuf *err);
extern SiftStatus sift_ap_raw_walk_query(Query *node, void *context, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_short_mutate(Node *node, ApMutate callback, void *context, PlannerInfo *root, int *count, Node **out, SiftErrBuf *err);
extern SiftStatus sift_ap_raw_mutate_expr(Node *node, Node *(*callback)(Node *, void *), void *context, Node **out, SiftErrBuf *err);
extern SiftStatus sift_ap_make_var(uint64 varno, int64 attno, uint64 type, int64 typmod, uint64 coll, uint64 level, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_make_op(uint64 op, uint64 type, uint64 returns_set, void *left, void *right, uint64 coll, uint64 input_coll, int64 resolve, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_bool_const(uint64 value, uint64 is_null, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_null_const(uint64 type, int64 typmod, uint64 coll, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_var_from_entry(uint64 varno, void *entry, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_from_expr(void *from_list, void *quals, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_make_string(void *value, uint64 duplicate, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_make_integer(int64 value, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_make_alias(void *name, uint64 duplicate, void *columns, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_grouping_set(int64 kind, void *content, int64 location, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_copy_entry(void *entry, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_insert(List *list, int64 index, void *item, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_difference(List *list, List *other, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_sort_paths(List *list, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_append_unique(List *list, void *item, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_bms_add_range(Bitmapset *set, int64 member, int64 last, Bitmapset **out, SiftErrBuf *err);
extern SiftStatus sift_ap_resize(void *value, uint64 bytes, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_create_context(MemoryContext context, const char *label, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_own(MemoryContext context, void *value, void *dropper, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_on_reset(MemoryContext context, void *callback, void *arg, void **out, SiftErrBuf *err);
typedef struct ApExpressionInfo
{
	uint64 ty;
	uint64 collation;
	uint64 input_collation;
	int64 typmod;
} ApExpressionInfo;
typedef struct ApTypeLayout
{
	uint64 byval;
	uint64 align;
	uint64 collation;
	int64 len;
	int64 width;
} ApTypeLayout;
typedef struct ApSortOperators
{
	uint64 sort;
	uint64 eq;
	uint64 hashable;
} ApSortOperators;
typedef struct ApEqualityOperator
{
	uint64 eq;
	uint64 reverse;
} ApEqualityOperator;
typedef struct ApJoinSupport
{
	uint64 flags;
	uint64 lhs;
	uint64 rhs;
} ApJoinSupport;
typedef struct ApHashOperators
{
	uint64 compatible;
	uint64 lhs;
	uint64 rhs;
} ApHashOperators;
typedef struct ApOperatorInfo
{
	char *name;
	uint64 function;
	uint64 strict;
	uint64 commutator;
	uint64 negator;
	uint64 restriction;
	uint64 volatility;
} ApOperatorInfo;
typedef struct ApFunctionInfo
{
	char *name;
	uint64 namespace;
	uint64 result_type;
	uint64 strict;
	uint64 volatility;
	uint64 parallel;
} ApFunctionInfo;
typedef struct ApAttrType
{
	uint64 ty;
	uint64 collation;
	int64 typmod;
} ApAttrType;
typedef struct ApTypeCache
{
	void *cache;
	void *element;
	uint64 eq;
	uint64 lt;
	uint64 gt;
	uint64 btree_family;
	uint64 hash_proc;
	uint64 collation;
	uint64 element_type;
	uint64 input_type;
} ApTypeCache;
typedef struct ApConstraint
{
	uint64 ok;
	uint64 family;
	uint64 collation;
} ApConstraint;
typedef struct ApProcedure
{
	uint64 found;
	uint64 flags;
	uint64 namespace;
	uint64 json_builder;
	uint64 series;
} ApProcedure;
typedef struct ApAggregate
{
	uint64 found;
	uint64 transition;
	uint64 internal;
	double cost;
} ApAggregate;
typedef struct ApClass
{
	uint64 found;
	uint64 am;
	uint64 tablespace;
	double pages;
	double tuples;
} ApClass;
typedef struct ApIndex
{
	uint64 found;
	uint64 flags;
	uint64 relation;
	int64 keys;
	int64 attributes;
	int64 first;
	int64 key;
} ApIndex;
typedef struct ApColumnStats
{
	uint64 found;
	uint64 nan;
	double distinct_count;
	double width;
} ApColumnStats;
typedef struct ApQualCost
{
	double startup;
	double per_tuple;
} ApQualCost;
typedef struct ApPageCosts
{
	double random;
	double sequential;
} ApPageCosts;
typedef struct ApVariableStats
{
	void *numbers;
	void *slot;
	int64 count;
	uint64 found;
	uint64 default_estimate;
	uint64 unique;
	double distinct_count;
	double value;
} ApVariableStats;
typedef struct ApRestrictionStats
{
	uint64 found;
	uint64 has_stats;
} ApRestrictionStats;
typedef struct ApVariableRange
{
	uint64 found;
	uint64 default_estimate;
	int64 lo;
	int64 hi;
	double distinct_count;
} ApVariableRange;
typedef struct ApConstant
{
	uint64 is_null;
	uint64 ty;
	uint64 value;
	uint64 finite;
	uint64 date_or_sign;
	uint64 months_days;
	uint64 time;
} ApConstant;
typedef struct ApPacked
{
	void *data;
	void *packed;
	uint64 len;
} ApPacked;
typedef struct ApArrayInfo
{
	void *array;
	uint64 element;
	int64 dimensions;
	int64 count;
	int64 has_nulls;
} ApArrayInfo;
typedef struct ApInteger
{
	uint64 exact;
	int64 integer;
} ApInteger;
typedef struct ApDouble
{
	uint64 finite;
	double value;
} ApDouble;
typedef struct ApTimestampBounds
{
	uint64 lo;
	uint64 hi;
	uint64 next;
} ApTimestampBounds;
typedef struct ApEvaluation
{
	uint64 ok;
	void *node;
} ApEvaluation;
typedef struct ApStep
{
	uint64 ok;
	uint64 comparison;
	void *node;
	uint64 next;
} ApStep;
typedef struct ApNumericKey
{
	uint64 key;
	int64 lo;
} ApNumericKey;
typedef struct ApRangeBounds
{
	uint64 flags;
	uint64 lo;
	uint64 hi;
} ApRangeBounds;
typedef struct ApRangeDates
{
	uint64 valid;
	double lo;
	double hi;
} ApRangeDates;
typedef struct ApTransaction
{
	uint64 subclass;
	uint64 user_id;
	uint64 finite;
	uint64 timestamp;
} ApTransaction;
typedef struct ApJsonRoot
{
	void *root;
	void *numeric;
	uint64 flags;
	int64 count;
	int64 kind;
} ApJsonRoot;
typedef struct ApJsonNext
{
	void *iterator;
	void *data;
	uint64 flags;
	int64 token;
	int64 kind;
	int64 len;
} ApJsonNext;
typedef struct ApJsonKey
{
	void *data;
	int64 kind;
	int64 len;
} ApJsonKey;
typedef struct ApJsonPush
{
	void *value;
	int64 pairs;
} ApJsonPush;
typedef struct ApJsonSizes
{
	uint64 value;
	uint64 build;
	uint64 item;
} ApJsonSizes;
typedef struct ApJsonPath
{
	void *path;
	uint64 header;
} ApJsonPath;
typedef struct ApJsonFind
{
	void *value;
	uint64 size;
} ApJsonFind;
typedef struct ApPathNext
{
	int64 current;
	uint64 found;
	int64 kind;
} ApPathNext;
typedef struct ApPathArgs
{
	int64 lhs;
	int64 rhs;
} ApPathArgs;
typedef struct ApPathString
{
	void *data;
	int64 len;
} ApPathString;
typedef struct ApPathVars
{
	void *vars;
	uint64 ok;
} ApPathVars;
extern SiftStatus sift_ap_add_path(void *rel, void *path, SiftErrBuf *err);
extern SiftStatus sift_ap_add_partial_path(void *rel, void *path, SiftErrBuf *err);
extern SiftStatus sift_ap_cheapest(void *rel, SiftErrBuf *err);
extern SiftStatus sift_ap_sort_path(void *root, void *rel, void *path, void *keys, double limit, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_incremental_sort(void *root, void *rel, void *path, void *keys, int64 presorted, double limit, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_project_path(void *root, void *rel, void *path, void *target, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_subquery_path(void *root, void *rel, void *path, uint64 trivial, void *keys, void *outer, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_aggregate_path(void *root, void *rel, void *path, void *target, uint64 strategy, void *group, void *qual, double groups, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_grouping_path(void *root, void *rel, void *path, void *having, uint64 strategy, void *rollups, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_adjust_disabled(void *path, void *lhs, void *rhs, SiftErrBuf *err);
extern SiftStatus sift_ap_sort_operator(void *key, uint64 ty, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_outer_nulling(void *root, void *var, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_copy_custom(void *path, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_hashjoin_path(void *root, void *rel, uint64 kind, void *outer, void *inner, void *extra, void *clauses, int64 parallel, uint64 aware, void *restricts, void *required, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_postgres_path(void *root, void *rel, void *input, void *target, void *keys, double rows, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_copy_path(void *path, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_sort_tle(void *clause, void *targets, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_restrict_info(void *root, void *expr, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_join_clause(void *root, void *lhs, void *rhs, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_index_operand(void *index, void *expr, int64 column, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_parallel_inner(void *paths, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_compare_total(void *lhs, void *rhs, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_compare_startup(void *lhs, void *rhs, uint64 fractional, double fraction, int64 *out, SiftErrBuf *err);
typedef struct ApSortCost
{
	double startup;
	double total;
} ApSortCost;
extern SiftStatus sift_ap_sort_cost(void *root, double input, double rows, int64 width, double comparison, int64 memory, double limit, ApSortCost *out, SiftErrBuf *err);
extern SiftStatus sift_ap_disabled_sort_cost(double *out, SiftErrBuf *err);
extern SiftStatus sift_ap_unique_path(void *root, void *rel, void *path, void *info, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_boolean_node(uint64 value, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_placeholder_eval(void *root, void *var, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_pathkeys_contained(void *keys, void *other, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_sort_pathkeys(void *root, void *clauses, void *targets, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_group_hashable(void *group, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_parallel_safe(void *root, void *node, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_sort_expressions(void *clauses, void *targets, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_assign_group_ref(void *entry, void *targets, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_target_member(void *expr, void *targets, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_group_sets(void *sets, uint64 distinct, int64 limit, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_group_clause(uint64 refno, void *clauses, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_deparse(void *expr, uint64 oid, uint64 prefix, uint64 implicit, void **out, SiftErrBuf *err);
typedef struct ApPathPrefix
{
	uint64 contained;
	int64 prefix;
} ApPathPrefix;
extern SiftStatus sift_ap_pathkeys_prefix(void *keys, void *other, ApPathPrefix *out, SiftErrBuf *err);
extern SiftStatus sift_ap_equivalent_members(void *group, int64 relid, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_walk_lookup_reads(PlanState *ps, void *reads, bool *out, SiftErrBuf *err);
extern bool ap_j_expr_walk(Node *n, void *ctx);
extern void ap_pb_forget_arms_xact(XactEvent ev, void *arg);
extern void ap_pb_forget_arms_subxact(SubXactEvent ev, SubTransactionId s, SubTransactionId p, void *arg);
extern void ap_pb_assign_notice(bool v, void *e);
extern void ap_pb_assign_count(bool v, void *e);
struct CteRead;
struct CteWalk;
extern void ap_pb_mark_cte_cb(Query *q, CommonTableExpr *c, struct CteRead *r, struct CteWalk *w);
struct SiftAggFuseArm;
extern void sift_ap_fuse_union(struct SiftAggFuseArm *arm);
extern SiftStatus sift_ap_join_callback(uint64 index, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_left_join_paths(void *planner, void *left_rel, void *right_rel, void *info, void *ids, SiftErrBuf *err);
extern SiftStatus sift_ap_materialize_paths(void *planner, void *join_rel, void *inner_rel, void *extra, uint64 kind, void *paths, int64 count, SiftErrBuf *err);
typedef struct ApDisabled
{
	uint64 more;
	uint64 less;
} ApDisabled;
extern SiftStatus sift_ap_count_join(SiftErrBuf *err);
extern SiftStatus sift_ap_disabled_nodes(void *path, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_compare_disabled(void *lhs, void *rhs, ApDisabled *out, SiftErrBuf *err);
extern SiftStatus sift_ap_set_disabled(void *path, int64 count, SiftErrBuf *err);
extern SiftStatus sift_ap_allow_materialize(void *extra, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_unique_subpath(void *path, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_join_type(uint64 kind, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_pushed_down(void *info, void *ids, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_index_relation(ApCtePredicate *a, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_runs_agg(ApCtePredicate *a, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_column_scale(ApCtePredicate *a, SiftErrBuf *err);
typedef struct ApCteRead
{
	void	   *read;
	bool		found;
} ApCteRead;
extern SiftStatus sift_ap_cte_plan(void *ac, void *query, void *plain, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_plan_context(void *ac, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_memo_tables(void *memo, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_read_enter(void *memo, void *owner, void *cte, ApCteRead *out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_mark(void *walk, void *owner, void *cte, void *read, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_swap_relation_stats_hook(get_relation_stats_hook_type hook, get_relation_stats_hook_type *out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_member_col(void *plan, int32 attno, void *column, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_datum_resolver(void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_unnest_elems(void *plan, void *node, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_copy_att(void *dst, int64 index, void *src, int64 attribute, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_test_inval(uint32 relid, void *index, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_catalog(ApScopeCatalog *a, SiftErrBuf *err);
extern SiftStatus sift_ap_star_plan(ApStarPlan *a, SiftErrBuf *err);
extern void *sift_ap_specs_memo(void);
extern void sift_ap_specs_memo_register(void);
extern SiftStatus sift_ap_specs_memo_next(int *slot, SiftErrBuf *err);
extern void *sift_ap_legs_memo(void);
extern SiftStatus sift_ap_legs_memo_begin(uint64 *generation, SiftErrBuf *err);
extern SiftStatus sift_ap_legs_memo_valid(uint64 generation, bool *valid, SiftErrBuf *err);
extern SiftStatus sift_ap_legs_memo_next(int *slot, SiftErrBuf *err);
extern void sift_ap_card_zone(const void *stats, uint32 leaf, uint32 column, uint64 *out);
extern SiftStatus sift_ap_replan(void *raw, void *sql, void *types, int ntypes, void *params, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_explain_parse(void *fcinfo, void **raw, void **sql, SiftErrBuf *err);
extern SiftStatus sift_ap_explain_prepared(const void *execute, const void *sql, void **out, int64 *nparams, SiftErrBuf *err);
extern SiftStatus sift_ap_release_plan(void *cached, void *estate, SiftErrBuf *err);
extern SiftStatus sift_ap_refusal_notice(const char *slug, const char *reason, int reason_len, const char *arm, int arm_len, const char *action, SiftErrBuf *err);
extern SiftStatus sift_ap_define_refusal_gucs(SiftErrBuf *err);
extern SiftStatus sift_ap_scope_option_error(const char *option, const char *problem, SiftErrBuf *err);
extern SiftStatus sift_ap_planner_hook(void *parse, const void *sql, int cursor_options, void *params, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_cte_mark_scannable(void *query, void *walk, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_adaptive_plan(void *parse, const void *sql, int cursor_options, void *params, void *store, void *descriptor, void *context, void *parameters, void *environment, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_qual_sel(const void *stmt, void *qual, uint32 relid, uint32 rti, double *selectivity, double *tuples, SiftErrBuf *err);
extern SiftStatus sift_ap_card_ensure_col(void *stats, uint32 column, SiftErrBuf *err);
extern SiftStatus sift_ap_record_open(void *record, uint64 value, void *context, int64 ordinal, void *error, SiftErrBuf *err);
extern SiftStatus sift_ap_record_check(void *record, uint64 value, void *context, void **out, SiftErrBuf *err);
typedef struct ApRecordInput
{
	void *error;
	uint64 ok;
	uint64 value;
} ApRecordInput;
extern SiftStatus sift_ap_record_input(void *record, void *text, int64 index, ApRecordInput *out, SiftErrBuf *err);
extern SiftStatus sift_ap_record_value(void *record, uint64 value, ApRecordValue *out, SiftErrBuf *err);
extern SiftStatus sift_ap_pipe_filter(void *pipe, int (*callback)(void *, int), void *context, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_raise_error(void *error, SiftErrBuf *err);
extern SiftStatus sift_ap_extra_slot(void *estate, void *desc, void **out, SiftErrBuf *err);
extern void *sift_ap_raise_reader(void);
extern SiftStatus sift_ap_init_node(void *plan, void *estate, int64 flags, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_init_expr(void *expr, void *state, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_init_qual(void *qual, void *state, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_store_virtual(void *slot, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_copy_slot(void *dest, void *src, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_project(void *projection, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_single_slot(void *desc, int64 minimal, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_null_tuple(void *slot, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_result_desc(void *state, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_route_callback(void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_rescan(void *state, SiftErrBuf *err);
extern SiftStatus sift_ap_runtime_keys(void *context, void *keys, int64 count, SiftErrBuf *err);
extern SiftStatus sift_ap_custom_rescan(void *state, SiftErrBuf *err);
extern SiftStatus sift_ap_clear_tuple(void *slot, SiftErrBuf *err);
extern SiftStatus sift_ap_store_minimal(void *tuple, void *slot, SiftErrBuf *err);
typedef struct ApProcNode
{
	void *slot;
	uint64 is_null;
} ApProcNode;
extern SiftStatus sift_ap_proc_node(void *state, ApProcNode *out, SiftErrBuf *err);
#include "postgres/pg_plan_calls.h"
extern bool sift_expr_visit_children(Node *node, bool flatten_lists, bool (*cb)(Node *, void *), void *ctx, bool *stopped);
#endif							/* SIFT_HOST_PG_AGG_PLAN_PG_H */
