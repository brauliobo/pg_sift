#ifndef SIFT_AGG_PLAN_PG_CALLS_H
#define SIFT_AGG_PLAN_PG_CALLS_H

/* === agg_plan_requests.h === */
#pragma once
typedef struct ApStarPlan
{
	void * plan;
	void * input;
	void * expression;
	void * target;
	void * relation;
	void * reserved_pointers[3];
	uint64 action;
	uint64 value;
	uint64 flags;
	uint64 serialize_fn;
	uint64 deserialize_fn;
	uint64 transition_type;
	uint64 reserved_values[2];
	int64 kind;
	int64 attribute;
	int64 reserved_indices[2];
	double reserved_costs[6];
} ApStarPlan;

typedef struct ApStarBuild
{
	void * aggregate;
	void * context;
	void * input;
	void * reserved_pointers[5];
	uint64 action;
	uint64 final_fn;
	uint64 combine_fn;
	uint64 serialize_fn;
	uint64 deserialize_fn;
	uint64 transition_type;
	uint64 final_extra;
	uint64 owner;
	int64 kind;
	int64 index;
	int64 object_aggregate;
	int64 object_function;
	double reserved_costs[6];
} ApStarBuild;

typedef struct ApStarExec
{
	void * state;
	void * input;
	void * context;
	void * output;
	void * slot;
	void * plan;
	void * keys;
	void * reserved_pointers[1];
	uint64 action;
	uint64 value;
	uint64 flags;
	uint64 count;
	uint64 size;
	uint64 limit;
	uint64 reserved_values[2];
	int64 kind;
	int64 index;
	int64 reserved_indices[2];
	double rows;
	double reserved_costs[5];
} ApStarExec;

typedef struct ApScopeCatalog
{
	void * object;
	void * descriptor;
	void * context;
	void * reserved_pointers[5];
	uint64 action;
	uint64 lookup;
	uint64 flags;
	uint64 type_id;
	uint64 reserved_values[4];
	int64 kind;
	int64 reserved_indices[3];
	double rows;
	double reserved_costs[5];
} ApScopeCatalog;

typedef struct ApCtePredicate
{
	void * node;
	void * context;
	void * argument;
	void * result;
	void * query;
	void * reserved_pointers[3];
	uint64 predicate;
	uint64 type_id;
	uint64 collation;
	uint64 reserved_values[5];
	int64 attribute;
	int64 reserved_indices[3];
	double reserved_costs[6];
} ApCtePredicate;


typedef struct ApEvalValue
{
	uint64 value;
	uint64 is_null;
	uint64 ty;
} ApEvalValue;
extern SiftStatus sift_ap_eval_switch(void *expr, void *context, ApEvalValue *out, SiftErrBuf *err);
extern SiftStatus sift_ap_eval_expr(void *expr, void *context, ApEvalValue *out, SiftErrBuf *err);
extern SiftStatus sift_ap_exec_qual(void *expr, void *context, void *slot, uint64 *out, SiftErrBuf *err);
typedef struct ApSlotInfo
{
	void *values;
	void *nulls;
	void *desc;
	uint64 is_null;
	uint64 natts;
} ApSlotInfo;
extern SiftStatus sift_ap_slot_info(void *slot, int64 all, ApSlotInfo *out, SiftErrBuf *err);
extern SiftStatus sift_ap_slot_attr(void *slot, int64 att, ApEvalValue *out, SiftErrBuf *err);
typedef struct ApMinimalTuple
{
	void *tuple;
	uint64 len;
} ApMinimalTuple;
extern SiftStatus sift_ap_minimal_tuple(void *slot, ApMinimalTuple *out, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_shell(void *shell, void *state, int64 write, void **out, SiftErrBuf *err);
extern void *sift_ap_union_memo_slot(int slot);
extern SiftStatus sift_ap_union_memo_publish(void *memo, void **published, void **context, SiftErrBuf *err);
extern SiftStatus sift_ap_member_pairs_visit(SiftErrBuf *err);
extern SiftStatus sift_ap_acc_combine(const void *call, void *into, const void *from, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_flags(const void *call, const void *vec, uint16 row, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_set_nan(void *acc, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_fsum_add(const void *call, void *acc, const void *vec, uint16 row, int64 *cols, int64 *top, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_fsum_set(void *acc, const int64 *cols, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_add_row(void *acc, const void *vec, uint16 row, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_combine(void *acc, const void *from, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_set_i128(void *acc, uint64 lo, int64 hi, SiftErrBuf *err);
extern SiftStatus sift_ap_cell_narrow_int(const void *vec, uint16 row, int64 *out, SiftErrBuf *err);
struct SiftAsofHit;
extern SiftStatus sift_ap_small_side_visit(SiftErrBuf *err);
extern SiftStatus sift_ap_join_explain(void *es, const void *stats, SiftErrBuf *err);
extern SiftStatus sift_ap_join_catalog(uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_star_build(ApStarBuild *a, SiftErrBuf *err);
extern SiftStatus sift_ap_star_exec(ApStarExec *a, SiftErrBuf *err);
typedef struct ApJsonScalar
{
	void *data;
	uint64 length;
	uint32 kind;
	bool scalar;
	bool boolean;
} ApJsonScalar;
extern SiftStatus sift_ap_json_scalar(void *data, uint64 length, bool render, ApJsonScalar *out, SiftErrBuf *err);
typedef struct ApRecordValue
{
	uint64 valid;
	uint64 value;
} ApRecordValue;
extern SiftStatus sift_ap_parse_input(PGFunction input, void *text, ApRecordValue *out, SiftErrBuf *err);
extern SiftStatus sift_ap_session_zone(void *name, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_window_run(void *context, void *spec, void *source, void *carry, void *emit, void *arg, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_datebin_check(uint64 status, SiftErrBuf *err);
extern SiftStatus sift_ap_bigint_overflow(SiftErrBuf *err);
extern SiftStatus sift_ap_pipe_sink(void *pipe, void *batch, void *keys, void *args, SiftErrBuf *err);
extern SiftStatus sift_ap_quals_keys(void *ops, void *quals, void *keys, void *count, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_zone_compile(void *ops, void *heap, void *index_quals, void *json_quals, void *context, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_zone_bind(void *ops, void *heap, void *quals, void *econtext, SiftErrBuf *err);
extern SiftStatus sift_ap_key_members(void *ops, void *heap, void *index_rel,
									  int ord, void *snap, uint32 key_type,
									  void *keys, int nkeys, uint32 member_type,
									  void *quals, int nquals, void *context,
									  bool by_key, void *members, void *router,
									  SiftErrBuf *err);
extern SiftStatus sift_ap_router_counts(void *ops, void *router, void *kept, void *total, SiftErrBuf *err);
extern SiftStatus sift_ap_range_prune(void *ops, uint32 index_oid, void *quals, double *out, SiftErrBuf *err);
extern SiftStatus sift_ap_preagg_answered(void *ops, uint32 relid, bool is_table, void *spec, void *quals, double *out, SiftErrBuf *err);
extern SiftStatus sift_ap_keeps_cubes(void *ops, uint32 relid, bool is_table, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_probe_members(void *ops, void *index_rel, void *summary, int ord, void *snap, void *keys, int nkeys, void *members, int nmembers, void *keep, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_ensure_col(void *ops, uint32 col, SiftErrBuf *err);
extern SiftStatus sift_ap_connection(void *ops, void *heap, void *index_rel, int16 fk, uint32 parent, int16 key, void *parent_index, int *out, SiftErrBuf *err);
extern SiftStatus sift_ap_connection_proof(void *ops, void *index_rel, int connection, void *stamp, void *clean, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_source_next(void *ops, void *batch, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_source_raise(void *ops, int col, uint64 tag, SiftErrBuf *err);
extern SiftStatus sift_ap_source_finish(void *ops, SiftErrBuf *err);
extern SiftStatus sift_ap_store_schema(void *ops, uint32 relid, bool is_table, void *schema, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_readable(void *ops, void *rel, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_count(void *ops, void *rel, int *out, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_topk(void *ops, void *root, void *input_rel, void *output_rel, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_upper(void *ops, void *root, void *input_rel, void *output_rel, void *extra, SiftErrBuf *err);
extern SiftStatus sift_ap_leading_attribute(void *ops, uint32 relid, bool is_table, int *out, SiftErrBuf *err);
extern SiftStatus sift_ap_resolve_column(void *ops, void *expr, bool numeric, void *column, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32(void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr(void * fn_ptr, void * x0, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_u32_bool(void * fn_ptr, uint32 x0, bool x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_bool(void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_source_open(uint32 x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_source_close(void * x0, bool x1, uint64 *out, SiftErrBuf *err);
typedef struct ApRegistration
{
	uint64 ok;
	uint64 id;
} ApRegistration;
extern SiftStatus sift_ap_base_plan(void *query, void *text, int options, void *params, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_plan_resolver(void *plan, void *out, SiftErrBuf *err);
extern SiftStatus sift_ap_register_qual(void * x0, void * x1, ApRegistration *out, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_layout(void * x0, void * x1, int x2, void * x3, bool *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_column_resolver(uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_hybrid_stats_flags(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_worker_count(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_u32(void * fn_ptr, void * x0, void * x1, uint32 x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_int_ptr(void * fn_ptr, void * x0, void * x1, int x2, int x3, void * x4, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_int(void * fn_ptr, void * x0, void * x1, int x2, int x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_index_attributes(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_hybrid_stats(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool_ptr(void * fn_ptr, uint32 x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_int_ptr(void * fn_ptr, uint32 x0, int x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_bool_int_ptr(void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, double x2, double x3, double x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_u64(void * fn_ptr, void * x0, uint64 x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i16_ptr_ptr_u32_i16(void * fn_ptr, void * x0, void * x1, uint32 x2, int16 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool_int_int(void * fn_ptr, uint32 x0, bool x1, int x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool_int_ptr(void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, int16 x4, int16 x5, void * x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(void *fn_ptr, void *x0, void *x1,
																				  void *x2, void *x3, void *x4,
																				  void *x5, int x6, void *x7,
																				  void *x8, void *x9, void *x10,
																				  uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
	void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, int x5, void *x6, void *x7, int x8, void *x9,
	void *x10, void *x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_i64_ptr_ptr(void * fn_ptr, void * x0, int64 x1, void * x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, void * x6, void * x7, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, int x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, void * x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern void *sift_ap_s1_cb(uint32 idx);
extern bool sift_ap_semi_planning(void);
struct S1Io;
extern void sift_ap_s1_call(uint32 entry, struct S1Io *io);
#endif
