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
extern ApStoreFeatures sift_ap_features(const SiftStoreOps *p);
typedef struct ApInterval
{
	uint64 infinite, month, day, time;
} ApInterval;
extern ApInterval sift_ap_interval(const Const *p);
struct SiftAggRelSource;
extern uint64 sift_ap_source(const struct SiftAggRelSource *p, int64 idx);
extern uint64 sift_ap_tid(const Const *p);
extern uint64 sift_ap_group_path(const CustomPath *p);
extern uint64 sift_ap_agg_path(const CustomPath *p);
extern uint64 sift_ap_method_flags(const CustomScan *p);
extern uint64 sift_ap_scan_order(const CustomScan *p);
extern uint64 sift_ap_struct_size(uint64 id);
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
extern SiftStatus sift_ap_pgstat_count_index_scan(Relation rel, SiftErrBuf *err);
extern SiftStatus sift_ap_index_beginscan(Relation hp, Relation ix, Snapshot snap, int nkeys, IndexScanDesc *out, SiftErrBuf *err);
extern SiftStatus sift_ap_table_beginscan(Relation hp, Snapshot snap, int nkeys, ScanKey keys, TableScanDesc *out, SiftErrBuf *err);
extern void sift_ap_index_scan_set_instrument(IndexScanDesc sc, PlanState * ps);
extern SiftStatus sift_ap_tupdesc_finalize(TupleDesc td, SiftErrBuf *err);
extern SiftStatus sift_ap_rel_unique_bound(PlannerInfo *root, RelOptInfo * rel, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_collate_is_c(Oid coll, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ctype_is_c(Oid coll, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_btree_strategies(Oid opno, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_numeric_int8(Numeric num, bool *failed, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_att_notnull_validated(Oid relid, AttrNumber att, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_pg_catalog_opname(Oid opno, Oid opfuncid, char **out, SiftErrBuf *err);
extern SiftStatus sift_ap_budget_check(Size bytes, int limit_kb, const char * what, const char * setting, const char * hint, SiftErrBuf *err);
extern void sift_ap_stat_add(SiftStat stat, int64 n);
extern SiftStatus sift_ap_relid_is_sift_table(Oid relid, bool *out, SiftErrBuf *err);
extern uint64 sift_ap_merge_outer_presorted(const MergePath * m);
extern SiftStatus sift_ap_make_or_copy(uint64 kind, const void *src, void **out, SiftErrBuf *err);
typedef struct ApExpandedRte
{
	List *names;
	List *columns;
} ApExpandedRte;
extern SiftStatus sift_ap_ast_has_vars(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_volatile(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_mutable(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_agg(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_window(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_leaked_vars(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_implied(Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_refuted(Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_leader_only(Node *n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ast_ands_implicit(Node *n, void **out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_walk_expr_children(Node *node, List **out, SiftErrBuf *err);
typedef bool (*ApWalk) (void *, void *, SiftStatus *, SiftErrBuf *);
typedef void *(*ApMutate) (void *, void *, SiftStatus *, SiftErrBuf *);
extern SiftStatus sift_ap_walk_expr(Node *node, ApWalk callback, void *context, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_mutate_expr(Node *node, ApMutate callback, void *context, Node **out, SiftErrBuf *err);
extern SiftStatus sift_ap_deep_expr_children(Node *node, uint32 (*callback) (Node *, void *), void *context, bool skip, uint64 target, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_deep_mutate(Node *node, bool is_query, int flags, uint32 (*callback) (Node *, void *, Node **), void *context, Node **out, SiftErrBuf *err);
extern SiftStatus sift_ap_raw_walk_expr(Node *node, void *context, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_mutate_query_buffer(Query *node, uint64 *buffer, size_t capacity, bool apply, int flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_walk_query(Query *node, ApWalk callback, void *context, int flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_mutate_query(Query *node, ApMutate callback, void *context, int flags, Node **out, SiftErrBuf *err);
extern SiftStatus sift_pg_walk_query_tree(Query *node, uint32 (*callback) (Node *, void *), void *context, bool skip, uint64 target, int flags, uint64 *out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_copy_tail(List *list, int64 index, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_insert(List *list, int64 index, void *item, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_delete_ptr(List *list, void *item, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_difference(List *list, List *other, List **out, SiftErrBuf *err);
extern SiftStatus sift_ap_truncate(List *list, int64 index, List **out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_expression_info(const Node *node, ApExpressionInfo *out, SiftErrBuf *err);
typedef struct ApTypeLayout
{
	uint64 byval;
	uint64 align;
	uint64 collation;
	int64 len;
	int64 width;
} ApTypeLayout;
extern SiftStatus sift_ap_type_layout(Oid oid, ApTypeLayout *out, SiftErrBuf *err);
extern SiftStatus sift_ap_type_array(Oid oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_type_row(Oid oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_type_is_array(Oid oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_type_collatable(Oid oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_type_byval(Oid oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_equal_image(Oid oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_binary_coercible(Oid source, Oid target, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_btree_class(Oid oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_btree_family(Oid oid, uint64 *out, SiftErrBuf *err);
typedef struct ApSortOperators
{
	uint64 sort;
	uint64 eq;
	uint64 hashable;
} ApSortOperators;
extern SiftStatus sift_ap_sort_operators(uint64 ty, uint64 ordering, uint64 equality, ApSortOperators *out, SiftErrBuf *err);
typedef struct ApEqualityOperator
{
	uint64 eq;
	uint64 reverse;
} ApEqualityOperator;
extern SiftStatus sift_ap_equality_operator(uint64 ordering, ApEqualityOperator *out, SiftErrBuf *err);
typedef struct ApJoinSupport
{
	uint64 flags;
	uint64 lhs;
	uint64 rhs;
} ApJoinSupport;
extern SiftStatus sift_ap_join_support(uint64 op, uint64 ty, ApJoinSupport *out, SiftErrBuf *err);
typedef struct ApHashOperators
{
	uint64 compatible;
	uint64 lhs;
	uint64 rhs;
} ApHashOperators;
extern SiftStatus sift_ap_hash_operators(uint64 op, ApHashOperators *out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_operator_info(uint64 oid, ApOperatorInfo *out, SiftErrBuf *err);
typedef struct ApFunctionInfo
{
	char *name;
	uint64 namespace;
	uint64 result_type;
	uint64 strict;
	uint64 volatility;
	uint64 parallel;
} ApFunctionInfo;
extern SiftStatus sift_ap_function_info(uint64 oid, ApFunctionInfo *out, SiftErrBuf *err);
extern SiftStatus sift_ap_lookup_function(uint64 ty, char *name, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_lookup_operator(uint64 lhs, uint64 rhs, uint64 catalog, char *name, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_compatible_equality(uint64 left, uint64 right, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_family_member(uint64 family, uint64 lhs, uint64 rhs, int64 number, uint64 *out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_type_cache(uint64 oid, int64 flags, ApTypeCache *out, SiftErrBuf *err);
typedef struct ApConstraint
{
	uint64 ok;
	uint64 family;
	uint64 collation;
} ApConstraint;
extern SiftStatus sift_ap_constraint_info(int64 foreign_key, uint64 oid, int64 attno, uint64 ref_oid, int64 ref_attno, uint64 op, uint64 family, uint64 collation, ApConstraint *out, SiftErrBuf *err);
extern SiftStatus sift_ap_attribute_statistics(void *entry, void *data, int64 attno, SiftErrBuf *err);
extern SiftStatus sift_ap_has_subclass(uint64 oid, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_attribute_name(uint64 oid, int64 attno, uint64 missing_ok, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_inheritors(uint64 oid, int64 lock, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_relation_indexes(void *rel, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_index_predicate(void *rel, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_column_default(void *rel, int64 attno, void **out, SiftErrBuf *err);
typedef struct ApProcedure
{
	uint64 found;
	uint64 flags;
	uint64 namespace;
	uint64 json_builder;
	uint64 series;
} ApProcedure;
extern SiftStatus sift_ap_lookup_procedure(uint64 oid, ApProcedure *out, SiftErrBuf *err);
typedef struct ApAggregate
{
	uint64 found;
	uint64 transition;
	uint64 internal;
	double cost;
} ApAggregate;
extern SiftStatus sift_ap_lookup_aggregate(uint64 oid, void *root, ApAggregate *out, SiftErrBuf *err);
typedef struct ApClass
{
	uint64 found;
	uint64 am;
	uint64 tablespace;
	double pages;
	double tuples;
} ApClass;
extern SiftStatus sift_ap_lookup_class(uint64 oid, ApClass *out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_lookup_index(uint64 oid, int64 att, ApIndex *out, SiftErrBuf *err);
extern SiftStatus sift_ap_lookup_not_null(uint64 oid, int64 att, uint64 *out, SiftErrBuf *err);
typedef struct ApColumnStats
{
	uint64 found;
	uint64 nan;
	double distinct_count;
	double width;
} ApColumnStats;
extern SiftStatus sift_ap_lookup_column_stats(uint64 oid, int64 att, uint64 ty, ApColumnStats *out, SiftErrBuf *err);
extern SiftStatus sift_ap_index_am(void *name, uint64 len, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_qualified_name(uint64 oid, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_literal(void *value, uint64 len, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_namespace(void *name, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_average_width(uint64 oid, uint64 att, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_clause_selectivity(void *root, void *clauses, int64 rel, int64 join_type, void *join_info, double *out, SiftErrBuf *err);
typedef struct ApQualCost
{
	double startup;
	double per_tuple;
} ApQualCost;
extern SiftStatus sift_ap_qual_cost(void *qual, void *root, int64 is_list, ApQualCost *out, SiftErrBuf *err);
typedef struct ApPageCosts
{
	double random;
	double sequential;
} ApPageCosts;
extern SiftStatus sift_ap_page_costs(uint64 oid, ApPageCosts *out, SiftErrBuf *err);
extern SiftStatus sift_ap_free_stats_slot(void *slot, SiftErrBuf *err);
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
extern SiftStatus sift_ap_variable_stats(void *root, void *node, int64 kind, double initial, ApVariableStats *out, SiftErrBuf *err);
typedef struct ApRestrictionStats
{
	uint64 found;
	uint64 has_stats;
} ApRestrictionStats;
extern SiftStatus sift_ap_restriction_stats(void *root, void *node, int64 rel, ApRestrictionStats *out, SiftErrBuf *err);
extern SiftStatus sift_ap_mcv_hit(void *root, void *node, int64 rel, uint64 *out, SiftErrBuf *err);
typedef struct ApVariableRange
{
	uint64 found;
	uint64 default_estimate;
	int64 lo;
	int64 hi;
	double distinct_count;
} ApVariableRange;
extern SiftStatus sift_ap_variable_range(void *root, void *node, uint64 unique_only, ApVariableRange *out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_constant_value(void *node, int64 mode, ApConstant *out, SiftErrBuf *err);
extern SiftStatus sift_ap_copy_datum(uint64 value, int64 byval, int64 len, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_image_hash(uint64 value, int64 byval, int64 len, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_image_equal(uint64 lhs, uint64 rhs, int64 byval, int64 len, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_datum_hash(uint64 value, int64 byval, int64 len, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_packed_bytes(uint64 value, ApPacked *out, SiftErrBuf *err);
extern SiftStatus sift_ap_bytea_const(uint64 len, void *data, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_copy_interval(uint64 value, void *dest, SiftErrBuf *err);
extern SiftStatus sift_ap_text_datum(void *value, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_text_cstring(uint64 value, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_compare_range(void *cache, uint64 lhs, uint64 rhs, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_timezone(void *name, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_pages_fetched(double tuples, double pages, double index_pages, void *root, double *out, SiftErrBuf *err);
extern SiftStatus sift_ap_datum_size(uint64 value, uint64 byval, int64 len, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_expanded(uint64 value, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_numeric(int64 value, uint64 *out, SiftErrBuf *err);
typedef struct ApArrayInfo
{
	void *array;
	uint64 element;
	int64 dimensions;
	int64 count;
	int64 has_nulls;
} ApArrayInfo;
extern SiftStatus sift_ap_array_info(uint64 value, ApArrayInfo *out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_construct_array(void *values, void *nulls, uint64 ty, uint64 layout, int64 count, int64 len, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_exact_integer(void *value, ApInteger *out, SiftErrBuf *err);
extern SiftStatus sift_ap_finite_double(void *value, ApDouble *out, SiftErrBuf *err);
extern SiftStatus sift_ap_numeric_compare(uint64 lhs, uint64 rhs, int64 integer, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_numeric_out(uint64 value, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_truncate_date(uint64 unit, int64 date, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_timestamp_bounds(uint64 kind, void *unit, void *step, int64 start, int64 end, ApTimestampBounds *out, SiftErrBuf *err);
extern SiftStatus sift_ap_evaluate_node(int64 kind, void *node, ApEvaluation *out, SiftErrBuf *err);
extern SiftStatus sift_ap_evaluate_step(uint64 flags, int64 temporal, void *start, void *end, void *step, ApStep *out, SiftErrBuf *err);
extern SiftStatus sift_ap_numeric_key(uint64 value, uint64 nearest, int64 digits, ApNumericKey *out, SiftErrBuf *err);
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
extern SiftStatus sift_ap_range_empty(uint64 value, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_make_range(void *cache, uint64 lower, uint64 upper, uint64 flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_range_bounds(uint64 ty, uint64 value, ApRangeBounds *out, SiftErrBuf *err);
extern SiftStatus sift_ap_range_dates(void *node, ApRangeDates *out, SiftErrBuf *err);
extern SiftStatus sift_ap_range_value(uint64 value, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_transaction_info(uint64 oid, ApTransaction *out, SiftErrBuf *err);
extern SiftStatus sift_ap_range_compare(void *cache, void *lhs, void *rhs, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_range_overlap(void *cache, void *lhs, void *rhs, uint64 *out, SiftErrBuf *err);
typedef struct ApJsonRoot
{
	void *root;
	void *numeric;
	uint64 flags;
	int64 count;
	int64 kind;
} ApJsonRoot;
extern SiftStatus sift_ap_json_root(uint64 datum, void *scalar, ApJsonRoot *out, SiftErrBuf *err);
typedef struct ApJsonNext
{
	void *iterator;
	void *data;
	uint64 flags;
	int64 token;
	int64 kind;
	int64 len;
} ApJsonNext;
extern SiftStatus sift_ap_json_next(void *iterator, void *value, int64 skip, ApJsonNext *out, SiftErrBuf *err);
typedef struct ApJsonKey
{
	void *data;
	int64 kind;
	int64 len;
} ApJsonKey;
extern SiftStatus sift_ap_json_key(void *json, void *key, int64 len, ApJsonKey *out, SiftErrBuf *err);
typedef struct ApJsonPush
{
	void *value;
	int64 pairs;
} ApJsonPush;
extern SiftStatus sift_ap_json_push(void *build, int64 token, void *value, ApJsonPush *out, SiftErrBuf *err);
typedef struct ApJsonSizes
{
	uint64 value;
	uint64 build;
	uint64 item;
} ApJsonSizes;
extern SiftStatus sift_ap_json_sizes(ApJsonSizes *out, SiftErrBuf *err);
typedef struct ApJsonPath
{
	void *path;
	uint64 header;
} ApJsonPath;
extern SiftStatus sift_ap_json_path(uint64 datum, ApJsonPath *out, SiftErrBuf *err);
typedef struct ApJsonFind
{
	void *value;
	uint64 size;
} ApJsonFind;
extern SiftStatus sift_ap_json_find(void *json, void *name, ApJsonFind *out, SiftErrBuf *err);
extern SiftStatus sift_ap_json_iter(void *root, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_json_datum(void *value, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_json_literal(void *value, void *lit, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_path_init(void *path, void *item, int64 *out, SiftErrBuf *err);
typedef struct ApPathNext
{
	int64 current;
	uint64 found;
	int64 kind;
} ApPathNext;
extern SiftStatus sift_ap_path_next(void *item, void *next, ApPathNext *out, SiftErrBuf *err);
extern SiftStatus sift_ap_path_arg(void *item, void *arg, int64 *out, SiftErrBuf *err);
typedef struct ApPathArgs
{
	int64 lhs;
	int64 rhs;
} ApPathArgs;
extern SiftStatus sift_ap_path_args(void *item, void *lhs, void *rhs, ApPathArgs *out, SiftErrBuf *err);
typedef struct ApPathString
{
	void *data;
	int64 len;
} ApPathString;
extern SiftStatus sift_ap_path_string(void *item, ApPathString *out, SiftErrBuf *err);
extern SiftStatus sift_ap_path_key(void *item, void **out, SiftErrBuf *err);
typedef struct ApPathVars
{
	void *vars;
	uint64 ok;
} ApPathVars;
extern SiftStatus sift_ap_path_vars(void *node, ApPathVars *out, SiftErrBuf *err);
extern SiftStatus sift_ap_path_has_next(void *item, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_path_compare(void *item, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_path_literal(void *item, void *vars, void *lit, uint64 *out, SiftErrBuf *err);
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
#endif							/* SIFT_HOST_PG_AGG_PLAN_PG_H */
