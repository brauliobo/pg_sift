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

typedef struct ApJoinExec
{
	void * join;
	void * context;
	void * input;
	void * output;
	void * reserved_pointers[4];
	uint64 action;
	uint64 tag;
	uint64 timestamp;
	uint64 flags;
	uint64 reserved_values[4];
	int64 kind;
	int64 index;
	int64 reserved_indices[2];
	double rows;
	double cost;
	double startup;
	double total;
	double reserved_costs[2];
} ApJoinExec;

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

typedef struct ApScopeExec
{
	void * scope;
	void * state;
	void * context;
	void * reserved_pointers[5];
	uint64 action;
	uint64 mode;
	uint64 flags;
	uint64 count;
	uint64 reserved_values[4];
	int64 kind;
	int64 reserved_indices[3];
	double reserved_costs[6];
} ApScopeExec;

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

typedef struct ApUnnestPlan
{
	void * root;
	void * relation;
	void * input;
	void * output;
	void * reserved_pointers[4];
	uint64 action;
	uint64 expression;
	uint64 type_id;
	uint64 flags;
	uint64 reserved_values[4];
	int64 kind;
	int64 attribute;
	int64 reserved_indices[2];
	double rows;
	double startup;
	double total;
	double reserved_costs[3];
} ApUnnestPlan;

typedef struct ApCteColumns
{
	void * plan;
	void * column;
	void * expression;
	void * path;
	void * reserved_pointers[4];
	uint64 kind;
	uint64 numeric_paths;
	uint64 type_id;
	uint64 reserved_values[5];
	int64 reserved_indices[4];
	double reserved_costs[6];
} ApCteColumns;

typedef struct ApPlanHooks
{
	void * query;
	void * sql;
	void * statement;
	void * store;
	void * descriptor;
	void * context;
	void * parameters;
	void * environment;
	uint64 action;
	uint64 hook;
	uint64 flags;
	uint64 count;
	uint64 hash;
	uint64 reserved_values[3];
	int64 kind;
	int64 index;
	int64 reserved_indices[2];
	double cost;
	double rows;
	double reserved_costs[4];
} ApPlanHooks;

typedef struct ApCteHost
{
	void * plan;
	void * input;
	void * context;
	void * target;
	void * expression;
	void * reserved_pointers[3];
	uint64 action;
	uint64 mode;
	uint64 flags;
	uint64 reserved_values[5];
	int64 kind;
	int64 attribute;
	int64 reserved_indices[2];
	double reserved_costs[6];
} ApCteHost;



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
extern SiftStatus sift_ap_result_count(void *state, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_shell(void *shell, void *state, int64 write, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_scope_exec(ApScopeExec *a, SiftErrBuf *err);
extern SiftStatus sift_ap_join_exec(ApJoinExec *a, SiftErrBuf *err);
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
extern SiftStatus sift_ap_parse_input(void *input, void *text, ApRecordValue *out, SiftErrBuf *err);
extern SiftStatus sift_ap_session_zone(void *name, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_window_run(void *context, void *spec, void *source, void *carry, void *emit, void *arg, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_datebin_check(uint64 status, SiftErrBuf *err);
extern SiftStatus sift_ap_bigint_overflow(SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_bool(void * fn_ptr, void * x0, void * x1, bool x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_bool_ptr(void * fn_ptr, void * x0, void * x1, bool x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32(void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32(void * fn_ptr, uint32 x0, uint32 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool(void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_int(void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32(void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_f64(void * fn_ptr, void * x0, double x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_f64(void * fn_ptr, void * x0, void * x1, double x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_bool(void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_bool(void * fn_ptr, uint32 x0, uint32 x1, bool x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_ptr_ptr_ptr(void * fn_ptr, uint32 x0, uint32 x1, void * x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool_ptr_int(void * fn_ptr, uint32 x0, bool x1, void * x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32_ptr_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_int_ptr_bool(void * fn_ptr, uint32 x0, int x1, void * x2, bool x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr(void * fn_ptr, void * x0, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_bool(void * fn_ptr, void * x0, bool x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_bool(void * fn_ptr, void * x0, void * x1, bool x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_int(void * fn_ptr, void * x0, int x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_u32_bool(void * fn_ptr, uint32 x0, bool x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_i32_bool(void * fn_ptr, void * x0, int32 x1, bool x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_u32_bool_ptr_ptr(void * fn_ptr, void * x0, uint32 x1, bool x2, void * x3, void * x4, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_ptr_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_u32_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint32 x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_f64_ptr_ptr(void * fn_ptr, void * x0, double x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32(void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_f64(void * fn_ptr, void * x0, double x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_f64(void * fn_ptr, void * x0, void * x1, double x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_int(void * fn_ptr, void * x0, void * x1, int x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_i16(void * fn_ptr, void * x0, void * x1, int16 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_f64_bool(void * fn_ptr, void * x0, void * x1, double x2, bool x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_f64_ptr(void * fn_ptr, void * x0, void * x1, double x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_f64_f64_ptr(void * fn_ptr, void * x0, double x1, double x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_f64(void * fn_ptr, double x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_u32(void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_f64_f64_f64(void * fn_ptr, double x0, double x1, double x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_u32_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_ptr_u32_bool(void * fn_ptr, void * x0, void * x1, void * x2, uint32 x3, bool x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_int(void * fn_ptr, void * x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_u32(void * fn_ptr, uint32 x0, uint32 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_u32(void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr_int(void * fn_ptr, void * x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i64_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_ptr_ptr(void * fn_ptr, void * x0, int x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr_bool_ptr(void * fn_ptr, void * x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_u32(void * fn_ptr, uint32 x0, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool(void * fn_ptr, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr(void * fn_ptr, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_int_ptr(void * fn_ptr, int x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_bool(void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_i16_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, int16 x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_i16_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, int16 x3, void * x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_int_int_ptr(void * fn_ptr, uint32 x0, uint32 x1, int x2, int x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_int_ptr_ptr(void * fn_ptr, uint32 x0, uint32 x1, int x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_u32_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_ptr_f64(void * fn_ptr, void * x0, uint32 x1, void * x2, double x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_ptr_f64_f64(void * fn_ptr, void * x0, uint32 x1, void * x2, double x3, double x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_f64_f64(void * fn_ptr, void * x0, void * x1, double x2, double x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_f64_f64_f64_f64_ptr(void * fn_ptr, void * x0, double x1, double x2, double x3, double x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64_f64_ptr_f64_bool(
	void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, void *x7, double x8,
	double x9, double x10, void *x11, double x12, bool x13, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, double x6, double x7, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_u32_ptr_ptr_f64_f64_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, void * x4, double x5, double x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, double x4, double x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_i64_bool_bool(void * fn_ptr, void * x0, void * x1, int64 x2, bool x3, bool x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_u32_datum_ptr_ptr(void * fn_ptr, uint32 x0, uint32 x1, Datum x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_source_open(uint32 x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_source_close(void * x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_compile_snapshot(void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_date_shift_key(void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_mutate_expression(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_clause_stage(void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_plan_stage(void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_stable_vector(void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_plan_ok(void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
typedef struct ApRegistration
{
	uint64 ok;
	uint64 id;
} ApRegistration;
extern SiftStatus sift_ap_invoke_register_qual(void * x0, void * x1, ApRegistration *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_scope_layout(void * x0, void * x1, int x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_column_resolver(uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_new_registry(uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_u32_u32_ptr_int_f64_f64_f64_u64(void * fn_ptr, uint32 x0, uint32 x1, void * x2, int x3, double x4, double x5, double x6, uint64 x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_u32_int_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint32 x3, int x4, void * x5, void * x6, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_u32_ptr_int(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint32 x4, void * x5, int x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_bool_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, int x1, bool x2, void * x3, void * x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_u32_int_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, int x3, void * x4, void * x5, void * x6, void * x7, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr_ptr_ptr_ptr_u32_bool_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint32 x4, bool x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_f64_f64_f64_ptr_f64_f64(void * fn_ptr, void * x0, uint32 x1, double x2, double x3, double x4, void * x5, double x6, double x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64_f64(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, double x4, double x5, double x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_u32_bool_ptr_u32(void * fn_ptr, void * x0, void * x1, uint32 x2, bool x3, void * x4, uint32 x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_u32_bool_ptr_u32(void * fn_ptr, void * x0, void * x1, uint32 x2, bool x3, void * x4, uint32 x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_u64(void * fn_ptr, void * x0, void * x1, void * x2, uint64 x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_u32_u64_u64(void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u32_ptr_u16_u64(void * fn_ptr, uint32 x0, void * x1, uint16 x2, uint64 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_ptr_ptr_int_f64(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, int x4, double x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_bool(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, bool x4, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_i16_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, int16 x2, void * x3, void * x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_u32_ptr_f64_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, double x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_i16_ptr(void * fn_ptr, void * x0, void * x1, int16 x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_bool(void * fn_ptr, void * x0, void * x1, void * x2, bool x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_u64_int(void * fn_ptr, uint64 x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u64_int(void * fn_ptr, void * x0, uint64 x1, int x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_int(void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64(void * fn_ptr, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_u32_u64(void * fn_ptr, uint32 x0, uint64 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_i64(void * fn_ptr, void * x0, void * x1, int64 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_bool(void * fn_ptr, void * x0, void * x1, bool x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_bool(void * fn_ptr, void * x0, uint32 x1, bool x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32_ptr_u32_u32(void * fn_ptr, void * x0, uint32 x1, void * x2, uint32 x3, uint32 x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_u32(void * fn_ptr, uint32 x0, uint32 x1, uint32 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_f64(void * fn_ptr, void * x0, double x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, double x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int(void * fn_ptr, void * x0, void * x1, int x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_i16_ptr(void * fn_ptr, void * x0, void * x1, int16 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_int_ptr_ptr(void * fn_ptr, void * x0, int x1, void * x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_bool(void * fn_ptr, void * x0, void * x1, void * x2, bool x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_u32_ptr(void * fn_ptr, void * x0, uint32 x1, uint32 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_bool_ptr(void * fn_ptr, void * x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_ptr_ptr_ptr(void * fn_ptr, void * x0, int x1, void * x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_bool_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, bool x2, void * x3, void * x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i16_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i16_u32_bool_ptr(void * fn_ptr, uint32 x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i64_ptr_u32_ptr_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_u32_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, int x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_ptr_ptr_ptr_f64_f64_f64(void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, void * x4, double x5, double x6, double x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_int_int_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, int x4, int x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_u32_int_ptr_u32_u64_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, int x3, void * x4, uint32 x5, uint64 x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_f64_f64_f64_ptr(void * fn_ptr, void * x0, void * x1, double x2, double x3, double x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_u16(void * fn_ptr, void * x0, void * x1, void * x2, uint16 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32_u64(void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_u32(void * fn_ptr, void * x0, void * x1, void * x2, uint32 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_int_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, int x1, int x2, void * x3, void * x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_ptr_u32_ptr_ptr(void * fn_ptr, void * x0, int x1, void * x2, uint32 x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_int_ptr_int(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, int x4, void * x5, int x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_u64_ptr(void * fn_ptr, void * x0, int x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_ptr_ptr_bool_ptr(void * fn_ptr, void * x0, int x1, void * x2, void * x3, bool x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, uint32 x1, bool x2, void * x3, void * x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_bool(void * fn_ptr, void * x0, void * x1, void * x2, bool x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32_ptr_ptr_u32_bool_ptr_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, uint32 x4, bool x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32_ptr_ptr_bool_bool_bool_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, void * x3, bool x4, bool x5, bool x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, int x2, void * x3, void * x4, void * x5, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_found_column(void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u64_ptr(void * fn_ptr, void * x0, uint64 x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_bool_u32_u32_u32(void * fn_ptr, void * x0, void * x1, void * x2, bool x3, uint32 x4, uint32 x5, uint32 x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void(void * fn_ptr, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u64(void * fn_ptr, uint64 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u64(void * fn_ptr, void * x0, uint64 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u64_ptr_u32(void * fn_ptr, void * x0, uint64 x1, void * x2, uint32 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_i64(void * fn_ptr, void * x0, int64 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_bool_ptr(void * fn_ptr, void * x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i16_u32(void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_u32_ptr_i16(void * fn_ptr, void * x0, uint32 x1, void * x2, int16 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_bool_bool_i64_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, bool x2, bool x3, int64 x4, void * x5, void * x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_int_bool_bool(void * fn_ptr, int x0, bool x1, bool x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_int(void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_bool_bool(void * fn_ptr, void * x0, bool x1, bool x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_hybrid_stats_flags(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_worker_count(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_u32(void * fn_ptr, void * x0, void * x1, uint32 x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_int_ptr(void * fn_ptr, void * x0, void * x1, int x2, int x3, void * x4, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_int(void * fn_ptr, void * x0, void * x1, int x2, int x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_u32(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint32 x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_index_attributes(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_u32_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_u32_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_hybrid_stats(void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_u32(void * fn_ptr, void * x0, void * x1, uint32 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u32_int(void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_f64_f64_int(void * fn_ptr, void * x0, double x1, double x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_i32_i32_bool_ptr_ptr(void * fn_ptr, void * x0, int32 x1, int32 x2, bool x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_u32_u32(void * fn_ptr, uint32 x0, uint32 x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_u32(void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_ptr_f64(void * fn_ptr, void * x0, void * x1, void * x2, double x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_int_bool_ptr(void * fn_ptr, void * x0, void * x1, int x2, bool x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_bool_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, bool x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_u32_int_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr(
	void *fn_ptr, void *x0, void *x1, void *x2, void *x3, uint32 x4, int x5, void *x6, void *x7, bool x8, void *x9,
	void *x10, void *x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_bool_bool(void * fn_ptr, void * x0, void * x1, bool x2, bool x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u32_ptr_i64_ptr(void * fn_ptr, uint32 x0, void * x1, int64 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_u32_bool_int_ptr(void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_bool_int(void * fn_ptr, void * x0, bool x1, int x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_u32_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool_ptr(void * fn_ptr, uint32 x0, bool x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, bool x3, void * x4, void * x5, void * x6, void * x7, void * x8, void * x9, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_int_ptr(void * fn_ptr, uint32 x0, int x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_bool_int_ptr(void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_i32_ptr(void * fn_ptr, uint32 x0, int32 x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i64_ptr_bool(void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_f64_f64_f64_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, double x2, double x3, double x4, void * x5, void * x6, void * x7, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, double x4, double x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, double x2, double x3, double x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_f64_f64_f64_int_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, double x2, double x3, double x4, int x5, void * x6, void * x7, void * x8, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, void * x2, int x3, void * x4, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_hybrid_plan(void * fn_ptr, void * x0, void * x1, int x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_u64(void * fn_ptr, void * x0, uint64 x1, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u64(void * fn_ptr, uint64 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_bool(void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_bool_ptr_ptr(void * fn_ptr, void * x0, bool x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_bool_ptr(void * fn_ptr, void * x0, bool x1, void * x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_int_ptr_ptr_ptr(void * fn_ptr, int x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_f64_ptr_ptr_f64(void * fn_ptr, double x0, void * x1, void * x2, double x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_ptr_int_ptr(void * fn_ptr, void * x0, int x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_u32_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_int(void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_bool(void * fn_ptr, void * x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_ptr(void * fn_ptr, void * x0, int x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int(void * fn_ptr, void * x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, int x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_size_size(void * fn_ptr, void * x0, size_t x1, size_t x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_u32_bool(void * fn_ptr, uint32 x0, bool x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_u32_u64(void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_u32_u64_u64(void * fn_ptr, void * x0, uint32 x1, uint64 x2, uint64 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i16_ptr_ptr_u32_i16(void * fn_ptr, void * x0, void * x1, uint32 x2, int16 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_i16_i16(void * fn_ptr, void * x0, void * x1, int16 x2, int16 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_ptr_ptr_f64(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, double x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_int_ptr(void * fn_ptr, void * x0, int x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_u32(void * fn_ptr, void * x0, uint32 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool_int_int(void * fn_ptr, uint32 x0, bool x1, int x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_bool_int_ptr(void * fn_ptr, uint32 x0, bool x1, int x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_u32_i16_bool(void * fn_ptr, uint32 x0, int16 x1, bool x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_char_u32(void * fn_ptr, uint32 x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_u32_u32(void * fn_ptr, uint32 x0, uint32 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_int_int(void * fn_ptr, void * x0, void * x1, int x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_bool_ptr_ptr(void * fn_ptr, void * x0, void * x1, bool x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_u32_ptr_bool_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, bool x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_u32_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint32 x2, void * x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, int x4, void * x5, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_u32_int_ptr(void * fn_ptr, void * x0, uint32 x1, int x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u32_int_ptr(void * fn_ptr, void * x0, uint32 x1, int x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_bool_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, bool x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_i16_ptr_u32_i32_int(void * fn_ptr, void * x0, int16 x1, void * x2, uint32 x3, int32 x4, int x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_i16_u32(void * fn_ptr, void * x0, int16 x1, uint32 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_bool_bool_ptr(void * fn_ptr, void * x0, bool x1, bool x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_int(void * fn_ptr, void * x0, void * x1, int x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_int(void * fn_ptr, int x0, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_ptr_bool_ptr(void * fn_ptr, void * x0, int x1, void * x2, bool x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_i16_u16_u32_u64(void * fn_ptr, void * x0, int16 x1, uint16 x2, uint32 x3, uint64 x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_int_ptr_int(void * fn_ptr, void * x0, void * x1, int x2, void * x3, int x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, int x6, void * x7, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr_int_ptr_ptr(void * fn_ptr, void * x0, int x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, int x4, void * x5, void * x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, int x2, void * x3, void * x4, int x5, void * x6, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_int_ptr_int_ptr(void * fn_ptr, uint32 x0, uint32 x1, int x2, void * x3, int x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_int_ptr_int_ptr(void * fn_ptr, uint32 x0, int x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, int16 x4, int16 x5, void * x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_int_i64_ptr_int(void * fn_ptr, uint32 x0, uint32 x1, int x2, int64 x3, void * x4, int x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_int_ptr_int_i64_int(void * fn_ptr, uint32 x0, uint32 x1, int x2, void * x3, int x4, int64 x5, int x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_u32_u32_int_ptr_int_ptr_ptr_ptr(void * fn_ptr, uint32 x0, uint32 x1, int x2, void * x3, int x4, void * x5, void * x6, void * x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(void *fn_ptr, void *x0, void *x1,
																				  void *x2, void *x3, void *x4,
																				  void *x5, int x6, void *x7,
																				  void *x8, void *x9, void *x10,
																				  uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, int x5, void * x6, void * x7, void * x8, void * x9, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_int_ptr_u32_ptr_int_u32_ptr_int_ptr_bool_ptr_ptr(
	void *fn_ptr, void *x0, void *x1, int x2, void *x3, uint32 x4, void *x5, int x6, uint32 x7, void *x8, int x9,
	void *x10, bool x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_int_ptr_ptr_ptr_ptr_int_ptr_int(void * fn_ptr, void * x0, int x1, void * x2, void * x3, void * x4, void * x5, int x6, void * x7, int x8, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_bool_bool_ptr_ptr(void * fn_ptr, void * x0, bool x1, bool x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_i64_ptr(void * fn_ptr, void * x0, void * x1, int64 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_u64_ptr(void * fn_ptr, void * x0, void * x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_ptr_i16_u32_i16_ptr(void * fn_ptr, void * x0, void * x1, int16 x2, uint32 x3, int16 x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
	void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, int x5, void *x6, void *x7, int x8, void *x9,
	void *x10, void *x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_u64(void * fn_ptr, void * x0, int x1, uint64 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_bool(void * fn_ptr, bool x0, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_int_offset_int(void * fn_ptr, void * x0, int x1, off_t x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_size(void * fn_ptr, void * x0, void * x1, size_t x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u32_ptr_ptr(void * fn_ptr, uint32 x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool(void * fn_ptr, void * x0, void * x1, int x2, void * x3, void * x4, void * x5, void * x6, uint64 x7, int64 x8, bool x9, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_u64_i64_bool_bool_ptr_ptr(void * fn_ptr, void * x0, uint64 x1, int64 x2, bool x3, bool x4, void * x5, void * x6, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u32_u64_i64(void * fn_ptr, void * x0, uint32 x1, uint64 x2, int64 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_int_ptr_ptr_int_ptr_int_ptr(void * fn_ptr, void * x0, void * x1, int x2, void * x3, void * x4, int x5, void * x6, int x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_u64_ptr_int_ptr(void * fn_ptr, uint32 x0, uint64 x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_ptr_int_i64_ptr(void * fn_ptr, void * x0, void * x1, int x2, int64 x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_int_u32(void * fn_ptr, void * x0, void * x1, int x2, uint32 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_u32(void * fn_ptr, void * x0, int x1, uint32 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_size(void * fn_ptr, void * x0, void * x1, void * x2, size_t x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_i64_ptr_ptr(void * fn_ptr, void * x0, int64 x1, void * x2, void * x3, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_u32_ptr_size_ptr_ptr(void * fn_ptr, void * x0, uint32 x1, void * x2, size_t x3, void * x4, void * x5, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u64_u64_i64(void * fn_ptr, void * x0, uint64 x1, uint64 x2, int64 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_ptr_ptr_bool_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, bool x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, void * x6, void * x7, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, int x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_u32_int_int_size_int_int_f64_u64(void * fn_ptr, void * x0, void * x1, uint32 x2, int x3, int x4, size_t x5, int x6, int x7, double x8, uint64 x9, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_bool_bool_int(void * fn_ptr, bool x0, bool x1, int x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_i16_ptr_i16(void * fn_ptr, void * x0, int16 x1, void * x2, int16 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_u32_int(void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_i16_u16_u32_u32_u32_u64(void * fn_ptr, void * x0, int x1, int16 x2, uint16 x3, uint32 x4, uint32 x5, uint32 x6, uint64 x7, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_f64_f64_ptr(void * fn_ptr, double x0, double x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_size_size_int(void * fn_ptr, size_t x0, size_t x1, int x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_u32_ptr(void * fn_ptr, uint32 x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_u32_bool_ptr_ptr(void * fn_ptr, uint32 x0, bool x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_i64_i64(void * fn_ptr, void * x0, int64 x1, int64 x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i64_ptr_i64(void * fn_ptr, void * x0, int64 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_i16_ptr(void * fn_ptr, void * x0, int16 x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_ptr_ptr_i16_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, int16 x3, void * x4, void * x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_int(void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_size_int(void * fn_ptr, void * x0, size_t x1, int x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_u32_u32_u32(void * fn_ptr, uint32 x0, uint32 x1, uint32 x2, uint32 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_int_int_ptr(void * fn_ptr, int x0, int x1, void * x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_u32_u32_ptr_int(void * fn_ptr, uint32 x0, uint32 x1, void * x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_int_bool_u32_u32_u32_u32_ptr_ptr(void * fn_ptr, void * x0, int x1, int x2, bool x3, uint32 x4, uint32 x5, uint32 x6, uint32 x7, void * x8, void * x9, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_int_u32_u32_u32_u32_ptr(void * fn_ptr, void * x0, int x1, uint32 x2, uint32 x3, uint32 x4, uint32 x5, void * x6, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u32_ptr(void * fn_ptr, uint32 x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_u32_ptr_u32_i32(void * fn_ptr, uint32 x0, void * x1, uint32 x2, int32 x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_size_u64_bool_bool_int(void * fn_ptr, uint64 x0, bool x1, bool x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u64_bool_bool_int_ptr(void * fn_ptr, uint64 x0, bool x1, bool x2, int x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32_u32_bool_ptr_u32_ptr_ptr(void * fn_ptr, uint32 x0, bool x1, void * x2, uint32 x3, void * x4, void * x5, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_wide_int(void * fn_ptr, uint64 x0, int64 x1, int x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_u16(void * fn_ptr, void * x0, uint16 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_u32_i32_u64_ptr(void * fn_ptr, uint32 x0, int32 x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u64_ptr_int_bool_int(void * fn_ptr, void * x0, int x1, bool x2, int x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_u64_bool_bool_bool_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, uint64 x1, bool x2, bool x3, bool x4, void * x5, void * x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_u32_u32_bool(void * fn_ptr, uint32 x0, uint32 x1, bool x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_int_u64(void * fn_ptr, int x0, uint64 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, void * x4, void * x5, void * x6, void * x7, void * x8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_ptr_ptr_int_ptr(void * fn_ptr, void * x0, int x1, void * x2, void **out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_f64_ptr_ptr_int_int_ptr(void * fn_ptr, void * x0, void * x1, int x2, int x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_cut_ptr(void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_u8(void * fn_ptr, void * x0, uint8 x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_int_int(void * fn_ptr, void * x0, int x1, int x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_i16_ptr_ptr(void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_f64_f64(void * fn_ptr, void * x0, double x1, double x2, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_u32(void * fn_ptr, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_int_ptr_ptr_ptr_ptr(void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_void_ptr_ptr_int_ptr_ptr(void * fn_ptr, void * x0, void * x1, int x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_ap_invoke_bool_ptr_i16(void * fn_ptr, void * x0, int16 x1, uint64 *out, SiftErrBuf *err);
extern void *sift_ap_s1_cb(uint32 idx);
extern bool sift_ap_semi_planning(void);
struct S1Io;
extern void sift_ap_s1_call(uint32 entry, struct S1Io *io);
extern void *sift_ap_pb_cb(uint32 idx);
#endif
