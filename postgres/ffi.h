#ifndef SIFT_HOST_PG_FFI_H
#define SIFT_HOST_PG_FFI_H
#include "postgres.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"
#include "utils/resowner.h"
#include "varatt.h"
#include "core/sift.h"
#include "core/pg.h"
#include "core/span.h"
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_bm25_host[])(void);
extern void (*const sift_vtbl_bm25_host_pg[])(void);
extern void (*const sift_vtbl_bm25_host_pg_testing[])(void);
extern void (*const sift_vtbl_col_host_pg[])(void);
extern void (*const sift_vtbl_core_host_pg[])(void);
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_f1_host_pg_testing[])(void);
extern void (*const sift_vtbl_f2_agg_host[])(void);
extern void (*const sift_vtbl_f2_agg_host_testing[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg_testing[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg_testing[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
extern void (*const sift_vtbl_table_host_pg[])(void);
extern void (*const sift_vtbl_table_host_pg_testing[])(void);
typedef struct SiftFfiFrame
{
	struct SiftFfiFrame *prev;
	MemoryContext caller_cx;
	ErrorData  *saved_err;		/* CopyErrorData() from caught host callback */
	Relation	rel;			/* active Relation for SIFT_DAMAGE_*, or NULL */
} SiftFfiFrame;
/* Only the backend thread enters a frame or SIFT_HOST_TRY: PG_exception_stack is process-global. Test builds abort when a worker thread does. */
#if defined(SIFT_TESTING) || defined(SIFT_RS_SHIM_HOST_PG)
extern _Thread_local SiftFfiFrame *sift_ffi_top;
#else
extern SiftFfiFrame *sift_ffi_top;
#endif
#if defined(SIFT_TESTING) && !defined(SIFT_RS_SHIM_HOST_PG)
extern void sift_ffi_bind_backend(void);
extern void sift_ffi_check_backend(void);
#else
#define sift_ffi_bind_backend() ((void) 0)
#define sift_ffi_check_backend() ((void) 0)
#endif
extern void sift_ffi_frame_push(SiftFfiFrame *f, Relation rel);
extern void sift_ffi_frame_pop(SiftFfiFrame *f);
extern SiftStatus sift_pg_capture_error(SiftErrBuf *err);
extern void __attribute__((noreturn)) sift_pg_raise_status(SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *err);
typedef struct SiftRsOwned
{
	MemoryContextCallback cb;
	void	   *ptr;
	void		(*drop_fn) (void *ptr);
} SiftRsOwned;
extern SiftRsOwned *sift_rs_own(MemoryContext cx, void *ptr, void (*drop_fn) (void *));
extern void sift_rs_owned_drop(SiftRsOwned *slot);
extern SiftStatus sift_host_mcxt_register_cb(MemoryContext cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err);
extern SysScanDesc sift_host_oid_scan_begin(Oid relid, Oid idxid, AttrNumber attnum, Oid key_oid, Relation *cat_out);
extern SiftStatus sift_host_pg_mcxt_reset(MemoryContext cx, SiftErrBuf *err);
extern SiftStatus sift_host_pg_mcxt_delete(MemoryContext cx, SiftErrBuf *err);
extern SiftStatus sift_host_pg_mcxt_create_small(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err);
extern SiftStatus sift_host_pg_blk_read_copy(Relation rel, BlockNumber blk, BufferAccessStrategy bas, void *dst, SiftErrBuf *err);
extern bool sift_pg_xid_precedes(TransactionId a, TransactionId b);
extern bool sift_pg_xid_follows(TransactionId a, TransactionId b);
extern bool sift_pg_xid_precedes_or_equals(TransactionId a, TransactionId b);
extern bool sift_pg_mxid_precedes(MultiXactId a, MultiXactId b);
extern void sift_pg_lock_buffer(Buffer buffer, int mode);
extern int sift_pg_tranche_new(const char *name);
extern void sift_pg_tranche_register(int tranche, const char *name);
extern void sift_r3_pg_explain_init(void (*per_plan)(void *), void (*per_node)(void *, void *));
extern void sift_r3_pg_rel_info_hook_sync(bool end);
typedef struct SiftRsResSlot
{
	ResourceOwner owner;
	void	   *ptr;
	void		(*release_fn) (void *ptr, bool is_commit);
} SiftRsResSlot;
extern SiftRsResSlot *sift_rs_res_own(ResourceOwner owner, MemoryContext cx, void *ptr, void (*release_fn) (void *, bool));
extern void sift_rs_res_drop(SiftRsResSlot *slot, bool is_commit);
#define SIFT_HOST_TRY(err_out, st_var)									\
	do {																\
		SiftStatus *const _sift_st_p = &(st_var);						\
		SiftErrBuf *const _sift_eb_p = (err_out);						\
		SiftFfiFrame *const _sift_saved_top = (sift_ffi_check_backend(), sift_ffi_top); \
		*_sift_st_p = SIFT_STATUS_OK;									\
		SIFT_PG_TRY_QUIET();											\
		{
#define SIFT_HOST_CATCH()												\
		}																\
		SIFT_PG_CATCH_QUIET();											\
		{																\
			sift_ffi_top = _sift_saved_top;								\
			*_sift_st_p = sift_pg_capture_error(_sift_eb_p);			\
		}																\
		SIFT_PG_END_TRY_QUIET();										\
	} while (0)
/* The varlena itself when pg_detoast_datum_packed would return it unchanged, which cannot throw; else NULL. */
static inline struct varlena *sift_varlena_packed(uint64 d) {
	struct varlena *t = (struct varlena *) DatumGetPointer((Datum) d);
	return VARATT_IS_COMPRESSED(t) || VARATT_IS_EXTERNAL(t) ? NULL : t;
}
#define SIFT_PG_ACCESSOR(name, args) extern void name args; void name args
#define SIFT_PG_LEAF(name, args) \
	extern SiftStatus name args; \
	SiftStatus name args { SiftStatus status; SIFT_HOST_TRY(err, status)
#define SIFT_PG_END SIFT_HOST_CATCH(); return status; }
#define SIFT_LEAF_TRY_ERR(eb, ...) do { \
	SiftStatus _sift_leaf_st; \
	SIFT_HOST_TRY(eb, _sift_leaf_st) { __VA_ARGS__; } \
	SIFT_HOST_CATCH(); \
	return _sift_leaf_st; \
} while (0)
#define SIFT_LEAF_TRY(...) SIFT_LEAF_TRY_ERR(err, __VA_ARGS__)
#define SIFT_RS_CALL(rel, call_expr)									\
	do {																\
		SiftFfiFrame _sift_frame;										\
		SiftErrBuf	_sift_eb;											\
		SiftStatus	_sift_st;											\
		_sift_eb.status = SIFT_STATUS_OK;								\
		_sift_eb.arg0 = 0;												\
		_sift_eb.arg1 = 0;												\
		_sift_eb.msg_len = 0;											\
		_sift_eb.detail_len = 0;										\
		_sift_eb.hint_len = 0;											\
		_sift_eb.msg[0] = '\0';											\
		_sift_eb.detail[0] = '\0';										\
		_sift_eb.hint[0] = '\0';										\
		sift_ffi_frame_push(&_sift_frame, (rel));						\
		_sift_st = (call_expr);											\
		sift_ffi_frame_pop(&_sift_frame);								\
		if (unlikely(_sift_st != SIFT_STATUS_OK))						\
			sift_pg_raise_status(&_sift_frame, _sift_st, &_sift_eb);	\
	} while (0)

#define BM25_REQUEST_BEGIN(name, type) \
 SiftStatus name(type *a, SiftErrBuf *err) { SiftStatus st; SIFT_HOST_TRY(err, st) {
#define BM25_REQUEST_END } SIFT_HOST_CATCH(); return st; }

/* === bm25_query_requests.h === */
#pragma once

typedef struct
{
	void *scan;
	void *state;
} Bm25PgRescan;
extern SiftStatus bm25_pg_rescan(Bm25PgRescan *a, SiftErrBuf *err);
typedef struct
{
	bool verbose;
	bool analyze;
	bool costs;
	bool buffers;
	int64 kind;
	int64 count;
	int64 limit;
	int64 keys;
	int64 rows;
	int64 mode;
	void *node;
	void *scan;
	void *state;
	void *explain;
	void *info;
	uint64 value;
} Bm25PgExplainScan;
extern SiftStatus bm25_pg_explain_scan(Bm25PgExplainScan *a, SiftErrBuf *err);
typedef struct
{
	double score;
	double max_score;
	void *scan;
	void *slot;
} Bm25PgFillSlot;
extern SiftStatus bm25_pg_fill_slot(Bm25PgFillSlot *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	bool matched;
	double score;
	double max_score;
	int64 action;
	void *scan;
	void *result;
} Bm25PgScanExpression;
extern SiftStatus bm25_pg_scan_expression(Bm25PgScanExpression *a, SiftErrBuf *err);
typedef struct
{
	bool found;
	int64 index;
	int64 count;
	void *scan;
	void *counts;
	void *slot;
} Bm25PgCountSlot;
extern SiftStatus bm25_pg_count_slot(Bm25PgCountSlot *a, SiftErrBuf *err);
typedef struct
{
	int64 count;
	void *scan;
} Bm25PgCountTuples;
extern SiftStatus bm25_pg_count_tuples(Bm25PgCountTuples *a, SiftErrBuf *err);
typedef struct
{
	bool found;
	void *scan;
} Bm25PgFetchEpq;
extern SiftStatus bm25_pg_fetch_epq(Bm25PgFetchEpq *a, SiftErrBuf *err);
typedef struct
{
	bool is_null;
	bool is_array;
	int64 action;
	int64 index;
	int64 count;
	void *scan;
	void *state;
	void *data;
	void *result;
	uint64 value;
	uint64 size;
} Bm25PgScanAction;
extern SiftStatus bm25_pg_scan_action(Bm25PgScanAction *a, SiftErrBuf *err);
typedef struct
{
	int64 index;
	int64 column;
	int64 attribute;
	void *scan;
	void *estate;
	void *snapshot;
	void *context;
	void *quals;
	void *key;
	uint64 relid;
} Bm25PgSemiInfo;
extern SiftStatus bm25_pg_semi_info(Bm25PgSemiInfo *a, SiftErrBuf *err);
typedef struct
{
	int64 column;
	void *heap;
	void *quals;
	void *estate;
	void *snapshot;
	void *scan;
	void *qual;
	uint64 type_id;
} Bm25PgSemiBegin;
extern SiftStatus bm25_pg_semi_begin(Bm25PgSemiBegin *a, SiftErrBuf *err);
typedef struct
{
	bool found;
	bool valid;
	int64 column;
	int64 index;
	void *scan;
	void *slot;
	void *context;
	void *qual;
	uint64 value;
} Bm25PgSemiNext;
extern SiftStatus bm25_pg_semi_next(Bm25PgSemiNext *a, SiftErrBuf *err);
typedef struct
{
	void *scan;
} Bm25PgSemiEnd;
extern SiftStatus bm25_pg_semi_end(Bm25PgSemiEnd *a, SiftErrBuf *err);
typedef struct
{
	int64 column;
	int64 kind;
	void *scan;
	void *data;
} Bm25PgAppendAttribute;
extern SiftStatus bm25_pg_append_attribute(Bm25PgAppendAttribute *a, SiftErrBuf *err);
typedef struct
{
	bool flag;
	double score;
	int64 action;
	int64 index;
	void *scan;
	void *slot;
	void *key;
	void *data;
	void *output;
	void *context;
	uint64 value;
	uint64 size;
} Bm25PgKeyAction;
extern SiftStatus bm25_pg_key_action(Bm25PgKeyAction *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	int64 action;
	int64 count;
	void *scan;
	void *heap_slot;
	void *load_slot;
	void *row_slot;
	void *context;
	void *node;
} Bm25PgFallbackInit;
extern SiftStatus bm25_pg_fallback_init(Bm25PgFallbackInit *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	bool flag;
	double k1;
	double b;
	int64 action;
	int64 index;
	void *scan;
	void *clause;
	void *data;
	uint64 value;
	uint64 type_id;
} Bm25PgBindClause;
extern SiftStatus bm25_pg_bind_clause(Bm25PgBindClause *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	bool matched;
	double score;
	double max_score;
	int64 action;
	int64 count;
	void *scan;
	void *slot;
	void *context;
	void *data;
	uint64 value;
} Bm25PgFallbackScan;
extern SiftStatus bm25_pg_fallback_scan(Bm25PgFallbackScan *a, SiftErrBuf *err);
typedef struct
{
	int64 capacity;
	int64 count;
	void *root;
	void *relation;
	void *clauses;
	void *security_levels;
	void *pseudo;
	void *reads_score;
	uint64 security_level;
} Bm25PgPlanClauses;
extern SiftStatus bm25_pg_plan_clauses(Bm25PgPlanClauses *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	bool flag;
	int64 index;
	int64 kind;
	void *relation;
	void *clauses;
	void *document;
	void *query;
	void *expression;
	void *args;
	void *output;
	uint64 oid;
} Bm25PgInspectClause;
extern SiftStatus bm25_pg_inspect_clause(Bm25PgInspectClause *a, SiftErrBuf *err);
typedef struct
{
	int64 count;
	void *root;
	void *relation;
	void *target;
	void *expressions;
	void *refs;
	void *output;
	void *node;
} Bm25PgScoreReferences;
extern SiftStatus bm25_pg_score_references(Bm25PgScoreReferences *a, SiftErrBuf *err);
typedef struct
{
	void *root;
	void *relation;
	void *target;
	void *clauses;
	void *expressions;
	void *scan;
	void *output;
} Bm25PgMakeScan;
extern SiftStatus bm25_pg_make_scan(Bm25PgMakeScan *a, SiftErrBuf *err);
typedef struct
{
	void *scan;
	void *keys;
	void *queries;
	void *weights;
	void *filters;
	void *scores;
} Bm25PgSetExpressions;
extern SiftStatus bm25_pg_set_expressions(Bm25PgSetExpressions *a, SiftErrBuf *err);
typedef struct
{
	double total_cost;
	double tuples;
	double rows;
	double operator_cost;
	void *root;
	void *relation;
	uint64 tuple_cost_bits;
} Bm25PgCostScan;
extern SiftStatus bm25_pg_cost_scan(Bm25PgCostScan *a, SiftErrBuf *err);
typedef struct
{
	double startup;
	double total;
	void *relation;
} Bm25PgPublishPath;
extern SiftStatus bm25_pg_publish_path(Bm25PgPublishPath *a, SiftErrBuf *err);
typedef struct
{
	bool copy_slot;
	void *heap;
	void *index;
	void *info;
	void *estate;
	void *slot;
	void *fetch;
	void *keys;
} Bm25PgProbeBegin;
extern SiftStatus bm25_pg_probe_begin(Bm25PgProbeBegin *a, SiftErrBuf *err);
typedef struct
{
	void *fetch;
} Bm25PgProbeEnd;
extern SiftStatus bm25_pg_probe_end(Bm25PgProbeEnd *a, SiftErrBuf *err);
typedef struct
{
	void *heap;
	void *fetch;
} Bm25PgProbeFetch;
extern SiftStatus bm25_pg_probe_fetch(Bm25PgProbeFetch *a, SiftErrBuf *err);
typedef struct
{
	void *slot;
	void *fetch;
} Bm25PgProbeClear;
extern SiftStatus bm25_pg_probe_clear(Bm25PgProbeClear *a, SiftErrBuf *err);
typedef struct
{
	bool found;
	int64 count;
	void *heap;
	void *index;
	void *info;
	void *estate;
	void *slot;
	void *fetch;
	void *keys;
	void *output;
	uint64 block;
	uint64 offset;
	uint64 xid;
	uint64 token;
	bool check_existing;
} Bm25PgProbeRow;
extern SiftStatus bm25_pg_probe_row(Bm25PgProbeRow *a, SiftErrBuf *err);
typedef struct
{
	bool building;
	void *heap;
	void *index;
	void *detail;
} Bm25PgUniqueError;
extern SiftStatus bm25_pg_unique_error(Bm25PgUniqueError *a, SiftErrBuf *err);
typedef struct
{
	void *index;
	void *meta;
	void *directory;
	uint64 flags;
} Bm25PgDirectory;
extern SiftStatus bm25_pg_directory(Bm25PgDirectory *a, SiftErrBuf *err);
typedef struct
{
	int64 column;
	void *index;
	void *name;
	uint64 type_id;
} Bm25PgColumnInfo;
extern SiftStatus bm25_pg_column_info(Bm25PgColumnInfo *a, SiftErrBuf *err);
typedef struct
{
	int64 kind;
	uint64 count;
} Bm25PgFacetStat;
extern SiftStatus bm25_pg_facet_stat(Bm25PgFacetStat *a, SiftErrBuf *err);
typedef struct
{
	void *heap;
	void *snapshot;
	void *context;
	void *state;
} Bm25PgRlsOpen;
extern SiftStatus bm25_pg_rls_open(Bm25PgRlsOpen *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	uint64 block;
	uint64 offset;
	uint64 version;
} Bm25PgRlsVersion;
extern SiftStatus bm25_pg_rls_version(Bm25PgRlsVersion *a, SiftErrBuf *err);
typedef struct
{
	int64 action;
	void *state;
	void *query;
	uint64 count;
} Bm25PgRlsQuery;
extern SiftStatus bm25_pg_rls_query(Bm25PgRlsQuery *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	void *visibility;
	void *slot;
	void *query;
} Bm25PgRlsClose;
extern SiftStatus bm25_pg_rls_close(Bm25PgRlsClose *a, SiftErrBuf *err);
typedef struct
{
	int64 action;
	int64 count;
	void *heap;
	void *index;
	void *context;
	void *recheck;
	void *visibility;
	void *slot;
	void *query;
	void *state;
	uint64 value;
} Bm25PgFacetRecheck;
extern SiftStatus bm25_pg_facet_recheck(Bm25PgFacetRecheck *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	int64 action;
	int64 column;
	int64 count;
	int64 kind;
	void *descriptor;
	void *ops;
	void *slot;
	void *sort;
	void *data;
	uint64 value;
	uint64 size;
	uint64 oid;
} Bm25PgFacetSort;
extern SiftStatus bm25_pg_facet_sort(Bm25PgFacetSort *a, SiftErrBuf *err);
typedef struct
{
	bool found;
	int64 leaf;
	int64 column;
	void *heap;
	void *index;
	void *store;
	void *ops;
	void *context;
	void *relation;
	void *data;
} Bm25PgFindStore;
extern SiftStatus bm25_pg_find_store(Bm25PgFindStore *a, SiftErrBuf *err);
typedef struct
{
	bool found;
	int64 column;
	void *recheck;
	void *tag;
	uint64 tid;
} Bm25PgFetchTag;
extern SiftStatus bm25_pg_fetch_tag(Bm25PgFetchTag *a, SiftErrBuf *err);
typedef struct
{
	void *call;
	void *args;
} Bm25PgFunctionArgs;
extern SiftStatus bm25_pg_function_args(Bm25PgFunctionArgs *a, SiftErrBuf *err);
typedef struct
{
	void *call;
	void *extra;
} Bm25PgFunctionExtra;
extern SiftStatus bm25_pg_function_extra(Bm25PgFunctionExtra *a, SiftErrBuf *err);
typedef struct
{
	bool equal;
	uint64 type_id;
	uint64 collation;
	uint64 left;
	uint64 right;
} Bm25PgKeyEqual;
extern SiftStatus bm25_pg_key_equal(Bm25PgKeyEqual *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	bool flag;
	int64 kind;
	int64 count;
	void *args;
	void *query;
	void *result;
	uint64 function;
	uint64 oid;
	uint64 value;
} Bm25PgQuietCheck;
extern SiftStatus bm25_pg_quiet_check(Bm25PgQuietCheck *a, SiftErrBuf *err);
typedef struct
{
	int64 kind;
	int64 count;
	void *node;
	void *args;
	uint64 oid;
} Bm25PgConjunction;
extern SiftStatus bm25_pg_conjunction(Bm25PgConjunction *a, SiftErrBuf *err);
typedef struct
{
	int64 index;
	void *list;
	uint64 oid;
} Bm25PgListOid;
extern SiftStatus bm25_pg_list_oid(Bm25PgListOid *a, SiftErrBuf *err);
typedef struct
{
	double tuples;
	int64 capacity;
	int64 count;
	void *root;
	void *relation;
	void *indexes;
	void *output;
} Bm25PgSelectivity;
extern SiftStatus bm25_pg_selectivity(Bm25PgSelectivity *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	int64 relid;
	void *root;
	void *args;
	void *rel;
	void *expr;
	void *query;
	void *vardata;
} Bm25PgRestriction;
extern SiftStatus bm25_pg_restriction(Bm25PgRestriction *a, SiftErrBuf *err);
typedef struct
{
	void *stats;
} Bm25PgReleaseStats;
extern SiftStatus bm25_pg_release_stats(Bm25PgReleaseStats *a, SiftErrBuf *err);
typedef struct
{
	void *request;
	void *info;
} Bm25PgInspectSupport;
extern SiftStatus bm25_pg_inspect_support(Bm25PgInspectSupport *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	int64 relid;
	void *root;
	void *expression;
	uint64 oid;
	uint64 type_id;
} Bm25PgKeyedRelation;
extern SiftStatus bm25_pg_keyed_relation(Bm25PgKeyedRelation *a, SiftErrBuf *err);
typedef struct
{
	void *request;
	void *args;
	uint64 function;
	uint64 collation;
} Bm25PgSimplify;
extern SiftStatus bm25_pg_simplify(Bm25PgSimplify *a, SiftErrBuf *err);
typedef struct
{
	void *request;
	void *args;
	void *query;
	uint64 operator;
	uint64 collation;
} Bm25PgIndexCondition;
extern SiftStatus bm25_pg_index_condition(Bm25PgIndexCondition *a, SiftErrBuf *err);
typedef struct
{
	void *request;
	void *rel;
	void *expr;
	void *query;
	void *vardata;
} Bm25PgSupportStats;
extern SiftStatus bm25_pg_support_stats(Bm25PgSupportStats *a, SiftErrBuf *err);
typedef struct
{
	double selectivity;
	void *request;
} Bm25PgSetSelectivity;
extern SiftStatus bm25_pg_set_selectivity(Bm25PgSetSelectivity *a, SiftErrBuf *err);
typedef struct
{
	void *call;
	void *store;
	void *descriptor;
	void *context;
	void *values;
	void *nulls;
	void *data;
	void *result;
} Bm25PgBuildInfoRows;
extern SiftStatus bm25_pg_build_info_rows(Bm25PgBuildInfoRows *a, SiftErrBuf *err);
typedef struct
{
	int64 capacity;
	int64 count;
	void *relation;
	void *indexes;
} Bm25PgListIndexes;
extern SiftStatus bm25_pg_list_indexes(Bm25PgListIndexes *a, SiftErrBuf *err);
typedef struct
{
	void *index;
	void *keys;
	void *descriptor;
} Bm25PgIndexKeys;
extern SiftStatus bm25_pg_index_keys(Bm25PgIndexKeys *a, SiftErrBuf *err);



/* === bm25_pg_a.h (part 2) === */
typedef struct
{
	bool unread, has_key;
	void *state;
	void *text;
	uint64 position, key, size;
} Bm25PgStoreText;
extern SiftStatus bm25_pg_store_text(Bm25PgStoreText *a, SiftErrBuf *err);
typedef struct
{
	void *info;
	uint64 datum;
} Bm25PgInspectDatum;
extern SiftStatus bm25_pg_inspect_datum(Bm25PgInspectDatum *a, SiftErrBuf *err);
typedef struct
{
	int64 size, offset, length;
	void *relation;
	void *buffer;
	void *output;
	uint64 value_id;
} Bm25PgToastSlice;
extern SiftStatus bm25_pg_toast_slice(Bm25PgToastSlice *a, SiftErrBuf *err);
typedef struct
{
	int64 column, kind;
	void *keys;
} Bm25PgOutputKind;
extern SiftStatus bm25_pg_output_kind(Bm25PgOutputKind *a, SiftErrBuf *err);
typedef struct
{
	int64 length;
	void *data;
	void *text;
} Bm25PgNumericText;
extern SiftStatus bm25_pg_numeric_text(Bm25PgNumericText *a, SiftErrBuf *err);
typedef struct
{
	void *pointer;
	uint64 size;
} Bm25PgChunkSpace;
extern SiftStatus bm25_pg_chunk_space(Bm25PgChunkSpace *a, SiftErrBuf *err);
typedef struct
{
	void *sort;
	void *data;
	uint64 length;
} Bm25PgSortPut;
extern SiftStatus bm25_pg_sort_put(Bm25PgSortPut *a, SiftErrBuf *err);
typedef struct
{
	bool found, cursor;
	void *sort;
	void *data;
	uint64 length;
} Bm25PgSortGet;
extern SiftStatus bm25_pg_sort_get(Bm25PgSortGet *a, SiftErrBuf *err);
typedef struct
{
	void *heap;
} Bm25PgCheckHeap;
extern SiftStatus bm25_pg_check_heap(Bm25PgCheckHeap *a, SiftErrBuf *err);
typedef struct
{
	double tuples;
	void *heap;
} Bm25PgHeapTuples;
extern SiftStatus bm25_pg_heap_tuples(Bm25PgHeapTuples *a, SiftErrBuf *err);
typedef struct
{
	bool concurrent;
	int64 workers;
	void *info;
} Bm25PgBuildInfo;
extern SiftStatus bm25_pg_build_info(Bm25PgBuildInfo *a, SiftErrBuf *err);
typedef struct
{
	int64 phase;
} Bm25PgBuildProgress;
extern SiftStatus bm25_pg_build_progress(Bm25PgBuildProgress *a, SiftErrBuf *err);
typedef struct
{
	void *message;
} Bm25PgBuildNotice;
extern SiftStatus bm25_pg_build_notice(Bm25PgBuildNotice *a, SiftErrBuf *err);
typedef struct
{
	void *index;
	uint64 bytes;
} Bm25PgKeySpace;
extern SiftStatus bm25_pg_key_space(Bm25PgKeySpace *a, SiftErrBuf *err);
typedef struct
{
	bool external;
	int64 count;
	void *index;
	void *keys;
	void *values;
	void *nulls;
	void *sizes;
	void *columns;
	void *output;
} Bm25PgDocumentSizes;
extern SiftStatus bm25_pg_document_sizes(Bm25PgDocumentSizes *a, SiftErrBuf *err);
typedef struct
{
	void *index;
	void *options;
} Bm25PgBuildOptions;
extern SiftStatus bm25_pg_build_options(Bm25PgBuildOptions *a, SiftErrBuf *err);
typedef struct
{
	int64 count;
	void *index;
	void *segments;
} Bm25PgPublishDirectory;
extern SiftStatus bm25_pg_publish_directory(Bm25PgPublishDirectory *a, SiftErrBuf *err);
typedef struct
{
	double heap_tuples, index_tuples;
	void *result;
} Bm25PgBuildResult;
extern SiftStatus bm25_pg_build_result(Bm25PgBuildResult *a, SiftErrBuf *err);
typedef struct
{
	int64 worker;
	void *context;
	void *fileset;
	void *home;
	void *shared;
	uint64 budget;
} Bm25PgRunHome;
extern SiftStatus bm25_pg_run_home(Bm25PgRunHome *a, SiftErrBuf *err);
typedef struct
{
	bool concurrent, leader_participates;
	void *heap;
	void *index;
	void *leader;
	void *layout;
	void *shared;
	void *scan;
	void *fileset;
	uint64 budget;
} Bm25PgInitParallel;
extern SiftStatus bm25_pg_init_parallel(Bm25PgInitParallel *a, SiftErrBuf *err);
typedef struct
{
	void *heap;
	void *leader;
	uint64 size, offset;
} Bm25PgParallelSize;
extern SiftStatus bm25_pg_parallel_size(Bm25PgParallelSize *a, SiftErrBuf *err);
typedef struct
{
	uint64 size;
} Bm25PgPartitionSize;
extern SiftStatus bm25_pg_partition_size(Bm25PgPartitionSize *a, SiftErrBuf *err);
typedef struct
{
	void *heap;
	void *scan;
} Bm25PgParallelScan;
extern SiftStatus bm25_pg_parallel_scan(Bm25PgParallelScan *a, SiftErrBuf *err);
typedef struct
{
	int64 workers;
	void *leader;
	void *home;
	void *runs;
} Bm25PgAdoptRuns;
extern SiftStatus bm25_pg_adopt_runs(Bm25PgAdoptRuns *a, SiftErrBuf *err);
typedef struct
{
	void *shared;
	void *leader;
	void *info;
} Bm25PgSharedInfo;
extern SiftStatus bm25_pg_shared_info(Bm25PgSharedInfo *a, SiftErrBuf *err);
typedef struct
{
	double tuples, indexed;
	void *shared;
	bool count_worker;
} Bm25PgAddCounts;
extern SiftStatus bm25_pg_add_counts(Bm25PgAddCounts *a, SiftErrBuf *err);
typedef struct
{
	void *leader;
} Bm25PgFinishParallel;
extern SiftStatus bm25_pg_finish_parallel(Bm25PgFinishParallel *a, SiftErrBuf *err);
typedef struct
{
	int64 worker_id;
	void *segment;
	void *toc;
	void *worker;
	void *shared;
	void *part;
	void *heap;
	void *index;
	void *info;
} Bm25PgBeginWorker;
extern SiftStatus bm25_pg_begin_worker(Bm25PgBeginWorker *a, SiftErrBuf *err);
typedef struct
{
	void *shared;
	void *info;
} Bm25PgRangesInfo;
extern SiftStatus bm25_pg_ranges_info(Bm25PgRangesInfo *a, SiftErrBuf *err);
typedef struct
{
	int64 kind, argument;
	void *shared;
} Bm25PgWaitRanges;
extern SiftStatus bm25_pg_wait_ranges(Bm25PgWaitRanges *a, SiftErrBuf *err);
#endif							/* SIFT_HOST_PG_FFI_H */
