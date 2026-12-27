/*
 * host_pg/f2_agg_pg_primitives.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf
 * primitives, test SQL functions, and unit-test collation/varlena shims.
 */
/* check-memory: allow-allocs leaf primitives follow caller MemoryContext */
#include "host_pg/f2_agg_pg.h"
#include "utils/typcache.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_statistic.h"
#include "commands/defrem.h"
#include "nodes/makefuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "utils/datum.h"
#include "utils/formatting.h"
#include "utils/syscache.h"
#include "agg/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/engine.h"
#include "agg/unnest/ffi.h"
#include "col/am/ffi.h"
#include "col/dict_stats.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/scope/int.h"
#include "col/f2/ffi.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/store/store.h"
#include "core/runtime.h"
#include "core/ffi.h"
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
extern void sift_store_deconstruct_array(ArrayType *arr, Oid elemtype, Datum **el, bool **nl, int *n);
extern void sift_exec_late_stats_read_all(bool reset, int64 *out);
extern int sift_agg_shift_ts_safe(int64 ts, Interval iv, int64 *out);
extern bool sift_text_bytes_equal(Oid collid);
#ifdef SIFT_TESTING
SiftExecDictStats sift_exec_dict_stats;
PreaggLookupPlanStats sift_preagg_lookup_plan_stats;
static uint64 preagg_cost_header_reads;
PG_FUNCTION_INFO_V1(sift_test_exec_dict_stats);
Datum
sift_test_exec_dict_stats(PG_FUNCTION_ARGS)
{
	const SiftExecDictStats s = sift_exec_dict_stats;
	const int64 v[6] = {(int64) s.code_u32_decodes, (int64) s.code_i64_temps, (int64) s.str_view_allocs, (int64) s.group_batches, (int64) s.dist_batches, (int64) s.shared_batches};
	return (PG_GETARG_BOOL(0) ? (void) memset(&sift_exec_dict_stats, 0, sizeof(sift_exec_dict_stats)) : (void) 0), sift_test_return_i64_row(fcinfo, v, 6);
}
PG_FUNCTION_INFO_V1(sift_test_f2_exec_late_stats);
Datum
sift_test_f2_exec_late_stats(PG_FUNCTION_ARGS)
{
	int64		v[SIFT_EL_COUNT];
	return (sift_exec_late_stats_read_all(PG_GETARG_BOOL(0), v), sift_test_return_i64_row(fcinfo, v, SIFT_EL_COUNT));
}
PG_FUNCTION_INFO_V1(sift_test_preagg_lookup_plan_stats);
Datum
sift_test_preagg_lookup_plan_stats(PG_FUNCTION_ARGS)
{
	const int64 v[5] = {sift_preagg_lookup_plan_stats.lookup_rel_walks, sift_preagg_lookup_plan_stats.lookup_rel_nodes, sift_preagg_lookup_plan_stats.lookup_rel_hits, sift_preagg_lookup_plan_stats.cand_loads, sift_preagg_lookup_plan_stats.cand_hits};
	return (PG_GETARG_BOOL(0) ? (void) memset(&sift_preagg_lookup_plan_stats, 0, sizeof(sift_preagg_lookup_plan_stats)) : (void) 0), sift_test_return_i64_row(fcinfo, v, 5);
}
PG_FUNCTION_INFO_V1(sift_test_derived_cost_header_reads);
Datum sift_test_derived_cost_header_reads(PG_FUNCTION_ARGS) { PG_RETURN_INT64(preagg_cost_header_reads); }
#endif
static void
leaf_a_phase_visit(int which)
{
#ifdef SIFT_TESTING
	static const struct
	{
		int			id;
		SiftResourceId res;
	} tbl[] = {
		{1, sift_resource_id(col_agg_totals, totals_begin_visits, count)}, {2, sift_resource_id(col_agg_totals, spec_eligible_visits, count)}, {3, sift_resource_id(col_agg_totals, bind_part_visits, count)}, {4, sift_resource_id(col_agg_totals, try_granule_visits, count)}, {10, sift_resource_id(col_pred_membership, pred_hash_fill_visits, count)}, {11, sift_resource_id(col_pred_membership, pred_set_build_visits, count)},
		{12, sift_resource_id(col_pred_membership, pred_i64_set_visits, count)}, {13, sift_resource_id(col_pred_membership, pred_sets_alloc_visits, count)}, {14, sift_resource_id(col_pred_membership, unique_ints_visits, count)}, {20, sift_resource_id(agg_hybrid_arrays, query_insert_visits, count)}, {21, sift_resource_id(agg_hybrid_arrays, query_grow_visits, count)}, {22, sift_resource_id(agg_projection_merge, proj_merge_new_visits, count)},
		{23, sift_resource_id(agg_projection_merge, proj_merge_add_visits, count)}, {24, sift_resource_id(agg_projection_merge, proj_topk_add_visits, count)}, {25, sift_resource_id(agg_projection_merge, kept_copy_visits, count)}, {30, sift_resource_id(col_preagg_overlay, adjust_part_visits, count)}, {31, sift_resource_id(col_preagg_overlay, append_row_visits, count)}, {32, sift_resource_id(col_preagg_overlay, changed_rows_visits, count)},
		{33, sift_resource_id(col_preagg_overlay, correction_view_visits, count)}, {34, sift_resource_id(col_preagg_overlay, fold_global_visits, count)}, {35, sift_resource_id(col_preagg_overlay, live_parts_visits, count)}, {36, sift_resource_id(col_preagg_overlay, part_baseline_visits, count)}, {37, sift_resource_id(col_preagg_overlay, preagg_live_visits, count)}, {38, sift_resource_id(col_preagg_overlay, predicate_rows_visits, count)},
		{39, sift_resource_id(col_preagg_overlay, prepare_live_visits, count)}, {40, sift_resource_id(col_preagg_overlay, live_apply_visits, count)}, {50, sift_resource_id(agg_scope_map, scope_map_dim_emit_visits, count)}, {51, sift_resource_id(agg_scope_buffer, merge_sort_begin_visits, count)}, {52, sift_resource_id(agg_summary_stage, agg_two_scope_level_visits, count)}, {53, sift_resource_id(agg_summary_stage, two_scope_collect_period_visits, count)},
		{54, sift_resource_id(agg_summary_stage, collect_span_cube_visits, count)}, {55, sift_resource_id(agg_summary_stage, collect_dim_groups_visits, count)}, {56, sift_resource_id(agg_summary_stage, collect_flat_group_visits, count)}, {57, sift_resource_id(agg_summary_stage, stage_members_visits, count)}, {58, sift_resource_id(agg_summary_stage, two_scope_emit_groups_visits, count)}, {59, sift_resource_id(agg_summary_stage, emit_one_target_visits, count)},
		{60, sift_resource_id(col_unnest_schedule, par_plan_stream_visits, count)}, {61, sift_resource_id(col_unnest_schedule, par_morsel_stream_visits, count)}, {62, sift_resource_id(agg_two_stream_specs, stream_specs_visits, count)}, {63, sift_resource_id(agg_two_stream_specs, stream_spec_ok_visits, count)}, {64, sift_resource_id(agg_two_stream_specs, stream_arm_visits, count)}, {65, sift_resource_id(agg_topn_frontier, part_of_visits, count)},
		{66, sift_resource_id(agg_topn_frontier, expand_partition_visits, count)}, {67, sift_resource_id(agg_topn_frontier, f2_agg_topn_open_visits, count)}, {68, sift_resource_id(col_journal_lookup_mvcc, preagg_read_zones_visits, count)}, {69, sift_resource_id(col_lookup_raw_copy, source_view_visits, count)}, {70, sift_resource_id(col_lookup_validation, validation_cache_visits, count)},
	};
	for (size_t i = 0; i < lengthof(tbl); i++)
	{
		if (tbl[i].id == which)
			return sift_phase_visit(tbl[i].res);
	}
#else
	(void) which;
#endif
}
static const Node *
leaf_a_strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}
MemoryContext
sift_f2agg_context_parent(MemoryContext cx)
{
	return cx ? cx->parent : CurrentMemoryContext;
}

void *
sift_f2agg_context_alloc(MemoryContext cx, Size size, Size align, bool zero, SiftErrBuf *err)
{
	MemoryContext context = cx ? cx : CurrentMemoryContext;

	F2AGG_TRY_RET(err, void *, NULL,
				 align ? MemoryContextAllocAligned(context, size, align, zero ? MCXT_ALLOC_ZERO : 0) :
				 zero ? MemoryContextAllocZero(context, size) : MemoryContextAlloc(context, size));
}

void *
sift_f2agg_context_huge(MemoryContext cx, Size size, SiftErrBuf *err)
{
	F2AGG_TRY_RET(err, void *, NULL, MemoryContextAllocHuge(cx ? cx : CurrentMemoryContext, size));
}

void *
sift_f2agg_resize(void *ptr, Size size, SiftErrBuf *err)
{
	F2AGG_TRY_RET(err, void *, NULL, repalloc(ptr, size));
}

void *
sift_f2agg_resize_zero(void *ptr, Size old, Size size, SiftErrBuf *err)
{
	F2AGG_TRY_RET(err, void *, NULL, repalloc0(ptr, old, size));
}

void
sift_f2agg_free(void *ptr)
{
	if (ptr)
		pfree(ptr);
}

void
sift_f2agg_register_reset(MemoryContext cx, MemoryContextCallback *callback)
{
	MemoryContextRegisterResetCallback(cx ? cx : CurrentMemoryContext, callback);
}

#include "host_pg/f2_typed_leaves.h"
typedef struct F2NodeView
{
	void * args;
	void * first;
	void * second;
	uint64 value;
	uint32 type_id;
	uint32 collation;
	uint32 operator_id;
	uint32 function_id;
	int32 kind;
	int32 varno;
	int32 attno;
	int32 levels_up;
	int32 param_kind;
	int32 param_id;
	int32 typmod;
	int32 test_kind;
	int32 bool_op;
	int32 count;
	int32 const_len;
	bool unextended;
	bool is_null;
	bool by_value;
	bool row_test;
	bool use_or;
} F2NodeView;

void
sift_f2_node_view(const Node *node, bool strip, F2NodeView *out)
{
	const Node *n = strip ? leaf_a_strip_relabel(node) : node;
	List *args = NIL;

	*out = (F2NodeView) {0};
	if (!n)
		return;
	if (IsA(n, Var))
	{
		const Var *v = (const Var *) n;
		*out = (F2NodeView) {.kind = 1, .varno = (int32) v->varno, .attno = v->varattno,
			.levels_up = (int32) v->varlevelsup, .type_id = v->vartype, .collation = v->varcollid,
			.unextended = bms_is_empty(v->varnullingrels)};
	}
	else if (IsA(n, Const))
	{
		const Const *v = (const Const *) n;
		*out = (F2NodeView) {.kind = 2, .value = v->constvalue, .type_id = v->consttype,
			.const_len = v->constlen, .is_null = v->constisnull, .by_value = v->constbyval};
	}
	else if (IsA(n, OpExpr))
	{
		const OpExpr *v = (const OpExpr *) n;
		*out = (F2NodeView) {.kind = 3, .operator_id = v->opno, .function_id = v->opfuncid, .collation = v->inputcollid};
		args = v->args;
	}
	else if (IsA(n, FuncExpr))
	{
		const FuncExpr *v = (const FuncExpr *) n;
		*out = (F2NodeView) {.kind = 4, .function_id = v->funcid, .collation = v->inputcollid};
		args = v->args;
	}
	else if (IsA(n, NullTest))
	{
		const NullTest *v = (const NullTest *) n;
		*out = (F2NodeView) {.kind = 5, .args = v->arg, .test_kind = v->nulltesttype, .row_test = v->argisrow};
	}
	else if (IsA(n, BoolExpr))
	{
		const BoolExpr *v = (const BoolExpr *) n;
		*out = (F2NodeView) {.kind = 6, .bool_op = v->boolop};
		args = v->args;
	}
	else if (IsA(n, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *v = (const ScalarArrayOpExpr *) n;
		*out = (F2NodeView) {.kind = 7, .operator_id = v->opno, .collation = v->inputcollid, .use_or = v->useOr};
		args = v->args;
	}
	else if (IsA(n, List))
	{
		out->kind = 8;
		args = (List *) n;
	}
	else if (IsA(n, Param))
	{
		const Param *v = (const Param *) n;
		*out = (F2NodeView) {.kind = 9, .type_id = v->paramtype, .collation = v->paramcollid,
			.param_kind = v->paramkind, .param_id = v->paramid, .typmod = v->paramtypmod};
	}
	if (args)
	{
		out->args = args;
		out->count = list_length(args);
		out->first = linitial(args);
		if (out->count >= 2)
			out->second = lsecond(args);
	}
}

void
sift_pg_pp_note_stat_impl(int which)
{
#ifdef SIFT_TESTING
			int64	   *pst[] = {&sift_preagg_lookup_plan_stats.lookup_rel_nodes, &sift_preagg_lookup_plan_stats.lookup_rel_hits, &sift_preagg_lookup_plan_stats.lookup_rel_walks, &sift_preagg_lookup_plan_stats.cand_loads, &sift_preagg_lookup_plan_stats.cand_hits};
			which == 0 ? (void) (preagg_cost_header_reads++) : (which >= 1 && which <= 5) ? (void) ((*pst[which - 1])++) : (void) 0;
#endif
}
MemoryContext sift_f2agg_mcxt_create(MemoryContext p, const char *n, SiftErrBuf *e) { F2AGG_TRY_RET(e, MemoryContext, NULL, sift_mem_allocset_create(p ? p : CurrentMemoryContext, n)); }
void sift_f2e_pg_totals_phase_visit(int which) { leaf_a_phase_visit(which); }
Size sift_f2e_pg_pred_budget_default(void) { return (Size) work_mem * 1024 / 2; }
const char *sift_f2e_pg_varlena_bytes(const char *p, uint32 *len_out) { return (*len_out = (uint32) VARSIZE_ANY_EXHDR(p)), VARDATA_ANY(p); }
bool sift_f2e_pg_collate_is_c(Oid c) { return c == C_COLLATION_OID || sift_collate_is_c(c); }
bool sift_f2e_pg_collation_deterministic(Oid c, SiftErrBuf *e) { F2AGG_TRY_RET(e, bool, false, c == C_COLLATION_OID || sift_collation_deterministic(c)); }
bool sift_f2e_pg_ctype_is_c(Oid c, SiftErrBuf *e) { F2AGG_TRY_RET(e, bool, false, c == C_COLLATION_OID || sift_ctype_is_c(c)); }
bool sift_f2e_pg_collation_ascii_lower(Oid c, SiftErrBuf *e) { F2AGG_TRY_RET(e, bool, false, sift_collation_ascii_lower(c)); }
bool
sift_f2e_pg_icontains_utf8(Oid c, const uint8 *nd, uint32 nl, const char *s, uint32 l, SiftErrBuf *e)
{
 bool found = false;
 SiftStatus st;
 SIFT_HOST_TRY(e, st) {
  char *low = str_tolower(s, l, c);
  found = strlen(low) >= nl && memmem(low, strlen(low), nd, nl) != NULL;
  pfree(low);
 }
 SIFT_HOST_CATCH();
 return st == SIFT_STATUS_OK && found;
}
SiftStatus sift_pg_f2agg_mem_allocset_create(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = sift_mem_allocset_create((*p_0) ? (MemoryContext) (*p_0) : CurrentMemoryContext, (const char *) p_1)); }
SiftStatus sift_pg_f2agg_mem_allocset_exact_create(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = sift_mem_allocset_exact_create((*p_0) ? (MemoryContext) (*p_0) : CurrentMemoryContext, (const char *) p_1)); }
SiftStatus sift_pg_f2agg_alloc_set_context_create_internal(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = AllocSetContextCreateInternal((*p_0) ? (MemoryContext) (*p_0) : CurrentMemoryContext, (const char *) p_1, ALLOCSET_SMALL_SIZES)); }
SiftStatus sift_pg_f2agg_cache_create_context(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = sift_cache_create_context((const char *) p_1)); }
SiftStatus sift_pg_f2agg_cache_create_context_in(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = sift_cache_create_context_in((*p_0) ? (MemoryContext) (*p_0) : CurrentMemoryContext, (const char *) p_1)); }
SiftStatus sift_pg_f2agg_mem_init(void *p_0, void *p_1, void *p_2, int32 s_0, int32 s_1, int32 s_2, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_init((SiftMemTracker *) p_0, (const char *) p_1, p_2 ? (MemoryContext) p_2 : CurrentMemoryContext, b_0, (SiftBudgetClass) s_0, s_1, s_2)); }
SiftStatus sift_pg_f2agg_mem_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_end((SiftMemTracker *) p_0)); }
SiftStatus sift_pg_f2agg_mem_would_exceed(void *p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_mem_would_exceed((SiftMemTracker *) p_0, (Size) u_0))); }
SiftStatus sift_pg_f2agg_mem_alloc(void **p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_mem_alloc((SiftMemTracker *) (*p_0), ((SiftMemTracker *) (*p_0))->root_cx, (Size) u_0))); }
SiftStatus sift_pg_f2agg_mem_pressure(void *p_0, uint32 *w_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_mem_pressure((SiftMemTracker *) p_0, b_0))); }
SiftStatus sift_pg_f2agg_mem_used(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_mem_used((SiftMemTracker *) p_0))); }
SiftStatus sift_pg_f2agg_mem_budget_bytes(uint64 *u_0, int32 s_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_mem_budget_bytes((SiftBudgetClass) s_0, s_1, s_2))); }
SiftStatus sift_pg_f2agg_mem_init_sub(void *p_0, void *p_1, void *p_2, uint64 u_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_init_sub((SiftMemTracker *) p_0, (const char *) p_1, (MemoryContext) p_2, b_0, (Size) u_0)); }
SiftStatus sift_pg_f2agg_mem_init_3_8(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = palloc0(sizeof(SiftMemTracker)), sift_mem_init((SiftMemTracker *) (*p_0), "proj_sort_rest", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 2)); }
SiftStatus sift_pg_f2agg_mem_end_3_9(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_end((SiftMemTracker *) p_0), pfree(p_0)); }
SiftStatus sift_pg_f2agg_mem_init_sub_3_10(void *p_0, void *p_1, void *p_2, uint64 u_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_init_sub((SiftMemTracker *) p_0, (const char *) p_1, (MemoryContext) p_2, b_0, (Size) u_0)); }
SiftStatus sift_pg_f2agg_list_length(void *p_0, int32 *s_0, SiftErrBuf *err) { (void) ((*s_0) = list_length((List *) p_0)); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_list_nth(void **p_0, int32 s_0, SiftErrBuf *err) { (void) ((*p_0) = list_nth((List *) (*p_0), s_0)); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_list_nth_int(void *p_0, int32 *s_0, SiftErrBuf *err) { (void) ((*s_0) = list_nth_int((List *) p_0, (*s_0))); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_list_nth_oid(void *p_0, uint32 *w_0, int32 s_0, SiftErrBuf *err) { (void) ((*w_0) = list_nth_oid((List *) p_0, s_0)); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_list_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(list_free((List *) p_0)); }
SiftStatus sift_pg_f2agg_lappend(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = lappend((List *) (*p_0), p_1))); }
SiftStatus sift_pg_f2agg_lappend_oid(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = lappend_oid((List *) (*p_0), (Oid) w_1))); }
SiftStatus sift_pg_f2agg_lappend_int(void **p_0, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = lappend_int((List *) (*p_0), s_0))); }
SiftStatus sift_pg_f2agg_list_append_unique_ptr(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = list_append_unique_ptr((List *) (*p_0), p_1))); }
SiftStatus sift_pg_f2agg_list_append_unique_oid(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = list_append_unique_oid((List *) (*p_0), (Oid) w_1))); }
SiftStatus sift_pg_f2agg_list_concat_copy(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = list_concat_copy((List *) (*p_0), (const List *) p_1))); }
SiftStatus sift_pg_f2agg_list_member(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = list_member((List *) p_0, p_1))); }
SiftStatus sift_pg_f2agg_oid_is_valid(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (OidIsValid((Oid) w_1) && list_member_oid((List *) (*p_0), (Oid) w_1)) ? lcons_oid((Oid) w_1, list_delete_oid((List *) (*p_0), (Oid) w_1)) : (*p_0))); }
SiftStatus sift_pg_f2agg_list_make1(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = s_0 == 1 ? list_make1((*p_0)) : s_0 == 2 ? list_make2((*p_0), p_1) : list_make5((*p_0), p_1, p_2, p_3, p_4))); }
SiftStatus sift_pg_f2agg_lappend_int_10_14(void **p_0, int64 i_0, int64 i_1, int32 s_0, int32 s_1, int32 s_2, int32 s_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = lappend_int(list_make5_int(s_0, s_1, s_2, s_3, (int) i_0), (int) i_1))); }
SiftStatus sift_pg_f2agg_bms_is_member(void *p_0, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = bms_is_member(s_0, (Bitmapset *) p_0))); }
SiftStatus sift_pg_f2agg_bms_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(bms_free((Bitmapset *) p_0)); }
SiftStatus sift_pg_f2agg_bms_copy(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = bms_copy((Bitmapset *) (*p_0)))); }
SiftStatus sift_pg_f2agg_bms_del_member(void **p_0, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = bms_del_member((Bitmapset *) (*p_0), s_0))); }
SiftStatus sift_pg_f2agg_bms_equal(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { (void) ((*b_0) = bms_equal((Bitmapset *) p_0, (const Bitmapset *) p_1)); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_bms_next_member(void *p_0, int32 *s_0, SiftErrBuf *err) { (void) ((*s_0) = bms_next_member((Bitmapset *) p_0, (*s_0))); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_bms_is_empty(void *p_0, bool *b_0, SiftErrBuf *err) { (void) ((*b_0) = bms_is_empty((Bitmapset *) p_0)); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_bms_singleton_member(void *p_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_0) = bms_singleton_member((Bitmapset *) p_0))); }
SiftStatus sift_pg_f2agg_pull_varattnos(void **p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(pull_varattnos((Node *) p_1, (Index) w_1, (Bitmapset **) p_0), (void) 0); }
SiftStatus sift_pg_f2agg_pull_var_clause(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = pull_var_clause((Node *) (*p_0), PVC_RECURSE_PLACEHOLDERS))); }
SiftStatus sift_pg_f2agg_str_val(void **p_0, SiftErrBuf *err) { (void) ((*p_0) = strVal((Node *) (*p_0))); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_int_val(void *p_0, int32 *s_0, SiftErrBuf *err) { (void) ((*s_0) = intVal((Node *) p_0)); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_pstrdup(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = pstrdup((const char *) (*p_0)))); }
SiftStatus sift_pg_f2agg_make_string(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = makeString(b_0 ? pstrdup((const char *) (*p_0)) : (char *) (*p_0)))); }
SiftStatus sift_pg_f2agg_copy_object(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = copyObject((*p_0)))); }
SiftStatus sift_pg_f2agg_equal(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = equal(p_0, p_1))); }
SiftStatus sift_pg_f2agg_pg_strcasecmp(void *p_0, void *p_1, int32 *s_0, SiftErrBuf *err) { (void) ((*s_0) = pg_strcasecmp((const char *) p_0, (const char *) p_1)); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_make_bool_const(void **p_0, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = makeBoolConst(b_0, b_1))); }
SiftStatus sift_pg_f2agg_make_null_const(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = makeNullConst((Oid) w_1, -1, InvalidOid))); }
SiftStatus sift_pg_f2agg_make_const(void **p_0, uint64 u_0, uint32 w_1, uint32 w_2, int32 s_0, int32 s_1, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = makeConst((Oid) w_1, s_0, (Oid) w_2, (int) s_1, (Datum) u_0, b_0, b_1))); }
SiftStatus sift_pg_f2agg_make_func_expr(void **p_0, uint32 w_1, uint32 w_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = makeFuncExpr((Oid) w_1, (Oid) w_2, (List *) (*p_0), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL))); }
SiftStatus sift_pg_f2agg_make_relabel_type(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = makeRelabelType((Expr *) (*p_0), ((const RelabelType *) p_1)->resulttype, ((const RelabelType *) p_1)->resulttypmod, ((const RelabelType *) p_1)->resultcollid, ((const RelabelType *) p_1)->relabelformat))); }
SiftStatus sift_pg_f2agg_table_open(void **p_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = table_open((Oid) w_1, (LOCKMODE) s_0))); }
SiftStatus sift_pg_f2agg_index_open(void **p_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = index_open((Oid) w_1, (LOCKMODE) s_0))); }
SiftStatus sift_pg_f2agg_relation_open(void **p_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = relation_open((Oid) w_1, (LOCKMODE) s_0))); }
SiftStatus sift_pg_f2agg_try_relation_open(void **p_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = try_relation_open((Oid) w_1, (LOCKMODE) s_0))); }
SiftStatus sift_pg_f2agg_try_index_open(void **p_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = try_index_open((Oid) w_1, (LOCKMODE) s_0))); }
SiftStatus sift_pg_f2agg_try_index_open_nowait(void **p_0, uint32 w_1, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_try_index_open_nowait((Oid) w_1, (LOCKMODE) s_0, b_0))); }
SiftStatus sift_pg_f2agg_table_close(void *p_0, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(table_close((Relation) p_0, (LOCKMODE) s_0)); }
SiftStatus sift_pg_f2agg_index_close(void *p_0, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(index_close((Relation) p_0, (LOCKMODE) s_0)); }
SiftStatus sift_pg_f2agg_relation_close(void *p_0, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(relation_close((Relation) p_0, (LOCKMODE) s_0)); }
SiftStatus sift_pg_f2agg_try_index_open_nowait_20_9(void **p_0, uint32 w_1, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_try_index_open_nowait((Oid) w_1, (LOCKMODE) s_0, b_0))); }
SiftStatus sift_pg_f2agg_relation_get_descr(void **p_0, void **p_1, void **p_2, void **p_3, uint64 *u_0, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, uint32 *w_5, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, bool *b_1, bool *b_2, bool *b_3, bool *b_4, double *f_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = (Relation) (*p_0);
		({ void * result_p0 = r; void * result_p1 = RelationGetDescr(r); void * result_p2 = RelationGetRelationName(r); void * result_p3 = r->rd_index ? r->rd_index->indkey.values : NULL; uint64 result_u0 = (*b_0) ? (uint64) RelationGetNumberOfBlocks(r) : 0; uint32 result_w0 = RelationGetRelid(r); uint32 result_w1 = r->rd_rel->relam; uint32 result_w2 = r->rd_index ? r->rd_index->indrelid : InvalidOid; uint32 result_w3 = r->rd_locator.spcOid; uint32 result_w4 = r->rd_locator.dbOid; uint32 result_w5 = r->rd_locator.relNumber; int32 result_s0 = RelationGetNumberOfAttributes(r); int32 result_s1 = (int32) r->rd_rel->relkind; int32 result_s2 = r->rd_index ? IndexRelationGetNumberOfKeyAttributes(r) : RelationGetNumberOfAttributes(r); double result_f0 = (double) r->rd_rel->reltuples; bool result_b0 = (*b_0); bool result_b1 = r->rd_index != NULL; bool result_b2 = r->rd_index && r->rd_index->indisvalid; bool result_b3 = r->rd_index && r->rd_index->indisready; bool result_b4 = RelationUsesLocalBuffers(r); (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*b_3) = result_b3; (*b_4) = result_b4; (*f_0) = result_f0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*u_0) = result_u0; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (*w_4) = result_w4; (*w_5) = result_w5; (void) 0; });
	);
}
SiftStatus sift_pg_f2agg_catalog(void **p_0, void **p_1, void **p_2, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = (Relation) (*p_0);
		{
			const SiftPreaggIndexOptions *opts = (r->rd_index && r->rd_rel->relam == sift_catalog()->preagg_am) ? (const SiftPreaggIndexOptions *) r->rd_options : NULL;
			const char *un = opts ? GET_STRING_RELOPTION(opts, unnest) : NULL;
			List	   *ip = r->rd_index ? RelationGetIndexPredicate(r) : NIL;
			({ void * result_p0 = r; void * result_p1 = ip; void * result_p2 = (void *) un; bool result_b0 = ip != NIL; bool result_b1 = opts && GET_STRING_RELOPTION(opts, list_lookup) != NULL; bool result_b2 = un && pg_strcasecmp(un, "none") != 0; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2agg_relation_get_descr_21_2(void *p_0, int32 s_0, int32 *s_1, SiftErrBuf *err) {
	Relation	r = (Relation) p_0;
	{
		(*s_1) = (!r->rd_index && s_0 <= RelationGetDescr(r)->natts) ? s_0 : -1;
		for (int i = 0; r->rd_index && i < r->rd_index->indnatts; i++)
			(*s_1) = r->rd_index->indkey.values[i] == s_0 ? i + 1 : (*s_1);
	} return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_rd_index(void *p_0, int32 s_0, int32 *s_1, SiftErrBuf *err) {
	Relation	r = (Relation) p_0;
	(void) ((*s_1) = r->rd_index ? r->rd_index->indkey.values[s_0 - 1] : s_0); return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_get_rel_name(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = get_rel_name((Oid) w_1))); }
SiftStatus sift_pg_f2agg_relid_relam(uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_relid_relam((Oid) w_1))); }
SiftStatus sift_pg_f2agg_oid_is_valid_21_6(void *p_0, void *p_1, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = p_0 ? (OidIsValid(get_namespace_oid((const char *) p_0, true)) ? get_relname_relid((const char *) p_1, get_namespace_oid((const char *) p_0, true)) : InvalidOid) : RelnameGetRelid((const char *) p_1))); }
SiftStatus sift_pg_f2agg_get_atttype(uint32 *w_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = get_atttype((Oid) w_1, (AttrNumber) s_0))); }
SiftStatus sift_pg_f2agg_pgstat_count_index_scan(void *p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = (Relation) p_0;
		pgstat_count_index_scan(r);
	);
}
SiftStatus sift_pg_f2agg_tuple_desc_attr(void **p_0, uint32 *w_0, int32 *s_0, int32 *s_1, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) { (void) (({ uint32 result_w0 = TupleDescAttr((TupleDesc) (*p_0), (*s_0) - 1)->atttypid; int32 result_s0 = (*s_0); int32 result_s1 = TupleDescAttr((TupleDesc) (*p_0), (*s_0) - 1)->attlen; bool result_b0 = TupleDescAttr((TupleDesc) (*p_0), (*s_0) - 1)->attbyval; bool result_b1 = TupleDescAttr((TupleDesc) (*p_0), (*s_0) - 1)->attnotnull; bool result_b2 = TupleDescAttr((TupleDesc) (*p_0), (*s_0) - 1)->attisdropped; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*p_0) = 0; (*s_0) = result_s0; (*s_1) = result_s1; (*w_0) = result_w0; (void) 0; })); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_relation_get_index_list(void **p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = (Relation) (*p_0);
		(void) ((*p_0) = RelationGetIndexList(r));
	);
}
SiftStatus sift_pg_f2agg_f2_store_open(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, uint32 *w_0, int32 *s_0, int32 *s_1, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = (Relation) (*p_0);
		if ((*b_0))
		{
			SiftF2Store *st = sift_f2_store_open(r);
			({ void * result_p0 = r; void * result_p1 = (void *) st->schema; void * result_p2 = (void *) st->att_first; void * result_p3 = st; void * result_p4 = (void *) sift_f2_path_key_leaves(st); uint32 result_w0 = st->schema->hash; int32 result_s0 = st->ncols; bool result_b0 = true; bool result_b1 = st->spec.time_cols[0] > 0; bool result_b2 = st->headerless; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = 0; (*p_6) = 0; (*s_0) = result_s0; (*s_1) = 0; (*w_0) = result_w0; (void) 0; });
		}
		else {
			const SiftColRel *cr = (*b_1) ? sift_col_rel_private(r, CurrentMemoryContext) : sift_col_rel(r);
			const SiftF2Rel *fr = sift_f2_rel(r);
			({ void * result_p0 = r; void * result_p1 = (void *) cr->schema; void * result_p2 = (void *) cr->first; void * result_p3 = (void *) fr; void * result_p4 = (void *) fr->key_leaf; void * result_p5 = (void *) fr->key_cols; void * result_p6 = (void *) cr; uint32 result_w0 = cr->schema->hash; int32 result_s0 = fr->ncols; int32 result_s1 = (int) fr->nkey; bool result_b0 = false; bool result_b1 = fr->spec.time_cols[0] > 0; bool result_b2 = cr->stale; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*s_0) = result_s0; (*s_1) = result_s1; (*w_0) = result_w0; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2agg_f2_rel_has_embedded_preagg(void *p_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = (Relation) p_0;
		(void) ((*b_0) = sift_f2_rel_has_embedded_preagg(r));
	);
}
SiftStatus sift_pg_f2agg_f2_store_attr_leaves(void *p_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_0) = sift_f2_store_attr_leaves((const SiftF2Store *) p_0, (AttrNumber) (*s_0)))); }
SiftStatus sift_pg_f2agg_f2_store_open_22_3(void **p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	r = (Relation) (*p_0);
		(void) ((*p_0) = sift_f2_store_open(r));
	);
}
SiftStatus sift_pg_f2agg_catalog_23_0(uint64 *u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, uint64 *u_4, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, uint32 *w_5, int32 *s_0, bool *b_0, bool *b_1, bool *b_2, bool *b_3, bool *b_4, bool *b_5, SiftErrBuf *err) { SIFT_LEAF_TRY(({ uint64 result_u0 = SharedInvalidMessageCounter; uint64 result_u1 = (uint64) work_mem * 1024; uint64 result_u2 = (uint64) get_hash_memory_limit(); uint64 result_u3 = (uint64) MaxAllocSize; uint64 result_u4 = am_leaf_plan; uint32 result_w0 = GetCurrentCommandId(false); uint32 result_w1 = MyDatabaseId; uint32 result_w2 = sift_catalog()->preagg_am; uint32 result_w3 = sift_f2_granule_rows(); uint32 result_w4 = (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES); uint32 result_w5 = (uint32) MyProcPid; int32 result_s0 = work_mem; bool result_b0 = sift_enable_scan; bool result_b1 = sift_agg_force; bool result_b2 = sift_agg_arms_noted(); bool result_b3 = IsolationIsSerializable(); bool result_b4 = RecoveryInProgress(); bool result_b5 = sift_agg_exact_float; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*b_3) = result_b3; (*b_4) = result_b4; (*b_5) = result_b5; (*s_0) = result_s0; (*u_0) = result_u0; (*u_1) = result_u1; (*u_2) = result_u2; (*u_3) = result_u3; (*u_4) = result_u4; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (*w_4) = result_w4; (*w_5) = result_w5; (void) 0; })); }
SiftStatus sift_pg_f2agg_catalog_23_1(uint32 *w_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(({ uint32 result_w0 = sift_catalog()->proj_am; bool result_b0 = zone_is_utc(session_timezone); bool result_b1 = IsolationUsesXactSnapshot(); (*b_0) = result_b0; (*b_1) = result_b1; (*w_0) = result_w0; (void) 0; })); }
SiftStatus sift_pg_f2agg_leaf_a_phase_visit(int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(leaf_a_phase_visit(s_0)); }
SiftStatus sift_pg_f2agg_sift_el_add(uint64 u_0, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_EL_ADD((SiftExecLateStatId) s_0, u_0)); }
SiftStatus sift_pg_f2agg_sift_testing(int32 s_0, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
#ifdef SIFT_TESTING
		sift_exec_dict_stats.group_batches += (s_0 & 1) != 0, sift_exec_dict_stats.dist_batches += (s_0 & 2) != 0, sift_exec_dict_stats.shared_batches += (s_0 & 4) != 0;
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f2agg_stat_add(uint64 u_0, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_stat_add((SiftStat) s_0, (int64) u_0)); }
SiftStatus sift_pg_f2agg_lengthof(uint64 u_0, int32 s_0, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
#ifdef SIFT_TESTING
		static uint64 *const rptrs[] = {&sift_preagg_read_stats.lookup_qual_hits, &sift_preagg_read_stats.lookup_qual_parses, &sift_preagg_read_stats.rollup_priced, &sift_preagg_read_stats.rollup_priced_pages, &sift_preagg_read_stats.cell_pass_evals, &sift_preagg_read_stats.fold_scratch_allocs, &sift_preagg_read_stats.worker_reduced_cells, &sift_preagg_read_stats.worker_reduced_groups, &sift_preagg_read_stats.cell_allocs, &sift_preagg_read_stats.payload_cache_hits, &sift_preagg_read_stats.shared_pass_hits, &sift_preagg_read_stats.shared_comp_hits, &sift_preagg_read_stats.shared_dim_hits, &sift_preagg_read_stats.shared_dist_hits, &sift_preagg_read_stats.source_traversals, &sift_preagg_read_stats.spine_probe_hits, &sift_preagg_read_stats.spine_probe_misses, &sift_preagg_read_stats.stored_opens};
		if (s_0 >= 1 && s_0 <= (int) lengthof(rptrs))
			*rptrs[s_0 - 1] += u_0;
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f2agg_sift_preagg_stat_add(uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_PREAGG_STAT_ADD(svec_dict32_batches, u_0)); }
SiftStatus sift_pg_f2agg_phase_inputs(uint32 *w_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftPhaseInputs inputs = sift_phase_inputs();
		(*w_0) = sift_resource_bound(SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens, &inputs).value;
	);
}
SiftStatus sift_pg_f2agg_value(uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*w_0) = (uint32) SIFT_PHASE_agg_topn_f2_expand); }
SiftStatus sift_pg_f2agg_pg_pp_note_stat_impl(int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pg_pp_note_stat_impl(s_0)); }
SiftStatus sift_pg_f2agg_pg_pp_note_stat_impl_24_7(int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pg_pp_note_stat_impl(s_0)); }
SiftStatus sift_pg_f2agg_check_for_interrupts(SiftErrBuf *err) { SIFT_LEAF_TRY(CHECK_FOR_INTERRUPTS()); }
SiftStatus sift_pg_f2agg_float_overflow_error(SiftErrBuf *err) { SIFT_LEAF_TRY(float_overflow_error()); }
SiftStatus sift_pg_f2agg_sift_fail_corrupt(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_FAIL_CORRUPT("%s", (const char *) p_0)); }
SiftStatus sift_pg_f2agg_err_rethrow(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_err_rethrow((Relation) p_0, (const SiftErr *) p_1)); }
SiftStatus sift_pg_f2agg_ereport(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("column \"%s\" holds a value the stored form cannot hold", (const char *) p_0), errhint("Run the statement with sift.enable_agg = off.")))); }
SiftStatus sift_pg_f2agg_ereport_25_5(SiftErrBuf *err) { SIFT_LEAF_TRY(ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")))); }
SiftStatus sift_pg_f2agg_sift_invariant(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_INVARIANT(false, "%s", (const char *) p_0)); }
SiftStatus sift_pg_f2agg_get_base_type(uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = getBaseType(o0);
	);
}
SiftStatus sift_pg_f2agg_get_element_type(uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = get_element_type(o0);
	);
}
SiftStatus sift_pg_f2agg_get_array_type(uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = get_array_type(o0);
	);
}
SiftStatus sift_pg_f2agg_get_typlenbyval(uint32 *w_1, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) (*w_1);

		{
			int16		tl = 0;
			bool		bv = false;
			char		al = 0;
			get_typlenbyval(o0, &tl, &bv);
			({ int32 result_s0 = tl; int32 result_s1 = (int32) al; bool result_b0 = bv; (*b_0) = result_b0; (*s_0) = result_s0; (*s_1) = result_s1; (*w_1) = 0; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2agg_get_typlenbyvalalign(uint32 *w_1, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) (*w_1);

		{
			int16		tl = 0;
			bool		bv = false;
			char		al = 0;
			get_typlenbyvalalign(o0, &tl, &bv, &al);
			({ int32 result_s0 = tl; int32 result_s1 = (int32) al; bool result_b0 = bv; (*b_0) = result_b0; (*s_0) = result_s0; (*s_1) = result_s1; (*w_1) = 0; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2agg_lookup_type_cache(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) (*w_1);

		{
			TypeCacheEntry *tc = lookup_type_cache(o0, (TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO | TYPECACHE_EQ_OPR));
			({ void * result_p0 = &tc->eq_opr_finfo; void * result_p1 = &tc->hash_proc_finfo; uint32 result_w0 = tc->eq_opr; bool result_b0 = OidIsValid(tc->eq_opr_finfo.fn_oid) && OidIsValid(tc->hash_proc_finfo.fn_oid); (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*w_0) = result_w0; (*w_1) = 0; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2agg_lookup_type_cache_30_6(void **p_0, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) (*w_1);

		{
			TypeCacheEntry *tc = lookup_type_cache(o0, (TYPECACHE_CMP_PROC_FINFO | TYPECACHE_LT_OPR));
			({ void * result_p0 = &tc->cmp_proc_finfo; uint32 result_w0 = tc->lt_opr; (*p_0) = result_p0; (*w_0) = result_w0; (*w_1) = 0; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2agg_default_btree_opfamily(uint32 *w_0, uint32 w_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = (b_0 ? sift_default_btree_opfamily(o0) : lookup_type_cache(o0, TYPECACHE_BTREE_OPFAMILY)->btree_opf);
	);
}
SiftStatus sift_pg_f2agg_get_commutator(uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = get_commutator(o0);
	);
}
SiftStatus sift_pg_f2agg_get_opcode(uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = get_opcode(o0);
	);
}
SiftStatus sift_pg_f2agg_agg_qual_private_strategy(uint32 *w_0, uint32 w_1, uint32 w_2, int32 *s_0, bool b_0, bool b_1, bool b_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;
		Oid o1 = (Oid) w_2;
		{
			Oid			fam = (b_0) ? get_opclass_family(GetDefaultOpClass(o0, BTREE_AM_OID)) : o0;
			int			st = 0;

			st = (!b_2 && OidIsValid(fam)) ? get_op_opfamily_strategy(o1, fam) : 0, (*s_0) = (st == 0 && b_1 && OidIsValid(fam)) ? sift_agg_qual_private_strategy(o1, fam) : st, (*w_0) = fam;
		}
	);
}
SiftStatus sift_pg_f2agg_agg_qual_private_strategy_30_11(uint32 *w_0, uint32 *w_1, uint32 w_2, int32 *s_0, bool *b_0, bool b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) (*w_1);
		Oid o1 = (Oid) w_2;
		{
			Oid			fam = get_opclass_family(GetDefaultOpClass(o0, BTREE_AM_OID));
			int			st = 0;
			Oid			lt = o0, rt = o0;
			(*b_0) = op_in_opfamily(o1, fam) ? (get_op_opfamily_properties(o1, fam, false, &st, &lt, &rt), true) : b_1 ? ((st = sift_agg_qual_private_strategy(o1, fam)) != 0) : false, (*s_0) = st, (*w_0) = lt, (*w_1) = rt;
		}
	);
}
SiftStatus sift_pg_f2agg_op_strategies(void **p_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*p_0) = sift_op_strategies(o0);
	);
}
SiftStatus sift_pg_f2agg_oid_is_valid_30_13(void *p_0, void *p_1, uint32 *w_0, uint32 w_1, int32 s_0, int32 *s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		((*w_0) = p_1 ? ((const SiftF2Store *) p_1)->opfamily[s_0] : ((Relation) p_0)->rd_opfamily[s_0 - 1], (void) ((*s_1) = OidIsValid((Oid) (*w_0)) ? get_op_opfamily_strategy(o0, (Oid) (*w_0)) : 0));
	);
}
SiftStatus sift_pg_f2agg_get_opcode_30_14(void *p_0, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*w_0) = ((Relation) p_0)->rd_opcintype[0], (void) ((*w_1) = get_opcode(get_opfamily_member(((Relation) p_0)->rd_opfamily[0], (Oid) (*w_0), (Oid) (*w_0), BTEqualStrategyNumber)))); }
SiftStatus sift_pg_f2agg_get_opcode_30_15(uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = get_opcode(o0);
	);
}
SiftStatus sift_pg_f2agg_datum_get_size(uint64 *u_0, uint64 *u_1, int32 s_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = b_0 ? 0 : (uint64) datumGetSize((Datum) (*u_0), false, (int16) s_0) + MAXIMUM_ALIGNOF, (void) ((*u_0) = (uint64) datumCopy((Datum) (*u_0), b_0, (int16) s_0))); }
SiftStatus sift_pg_f2agg_datum_image_eq(uint64 u_0, uint64 u_1, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = datum_image_eq((Datum) u_0, (Datum) u_1, (*b_0), (int16) s_0))); }
SiftStatus sift_pg_f2agg_cstring_to_text(void *p_0, uint64 *u_0, int32 s_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) PointerGetDatum(b_0 ? cstring_to_text((const char *) p_0) : cstring_to_text_with_len((const char *) p_0, s_0)))); }
SiftStatus sift_pg_f2agg_pg_detoast_datum_packed(void **p_0, uint64 *u_0, uint32 *w_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) (*u_0)));

		({ void * result_p0 = VARDATA_ANY(t); uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR(t); (*p_0) = result_p0; (*u_0) = 0; (*w_0) = result_w0; (void) 0; });
	);
}
SiftStatus sift_pg_f2agg_agg_json_text_unambiguous(void **p_0, uint64 *u_0, uint32 *w_0, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		struct varlena *t = (struct varlena *) DatumGetTextPP((Datum) (*u_0));
		char	   *cs = ((*b_0)) ? text_to_cstring((text *) t) : NULL;

		({ void * result_p0 = cs ? (void *) cs : (void *) VARDATA_ANY(t); uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR(t); bool result_b0 = (*b_0); bool result_b1 = cs && sift_agg_json_text_unambiguous(cs); (*b_0) = result_b0; (*b_1) = result_b1; (*p_0) = result_p0; (*u_0) = 0; (*w_0) = result_w0; (void) 0; });
	);
}
SiftStatus sift_pg_f2agg_datum_get_interval_p(int64 *i_0, uint64 *u_0, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	const Interval *iv = DatumGetIntervalP((Datum) (*u_0));

	({ int64 result_i0 = iv->time; int32 result_s0 = iv->month; int32 result_s1 = iv->day; bool result_b0 = !INTERVAL_NOT_FINITE(iv); (*b_0) = result_b0; (*i_0) = result_i0; (*s_0) = result_s0; (*s_1) = result_s1; (*u_0) = 0; (void) 0; }); return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_vardata_any(void **p_0, uint32 *w_0, SiftErrBuf *err) { (void) (({ void * result_p0 = (void *) VARDATA_ANY((const char *) (*p_0)); uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR((const char *) (*p_0)); (*p_0) = result_p0; (*w_0) = result_w0; (void) 0; })); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_datum_get_jsonb_p(void **p_0, uint64 *u_0, uint32 *w_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Jsonb	   *jb = DatumGetJsonbP((Datum) (*u_0));
		({ void * result_p0 = jb; uint32 result_w0 = (uint32) VARSIZE(jb); (*p_0) = result_p0; (*u_0) = 0; (*w_0) = result_w0; (void) 0; });
	);
}
SiftStatus sift_pg_f2agg_vardata_any_31_8(void **p_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) VARDATA_ANY((const char *) (*p_0)); uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR((const char *) (*p_0)); (*p_0) = result_p0; (*w_0) = result_w0; (void) 0; }))); }
SiftStatus sift_pg_f2agg_datum_get_array_type_p(void **p_0, void **p_1, uint64 u_0, uint32 *w_0, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		ArrayType  *ar = DatumGetArrayTypeP((Datum) u_0);
		Oid			et = ARR_ELEMTYPE(ar);
		int16		tl;
		bool		bv;
		char		al;
		get_typlenbyvalalign(et, &tl, &bv, &al);
		(deconstruct_array(ar, et, tl, bv, al, (Datum **) p_0, (bool **) p_1, s_0), (void) ((*w_0) = et));
	);
}
SiftStatus sift_pg_f2agg_store_deconstruct_array(void **p_0, void **p_1, uint64 u_0, uint32 w_1, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_store_deconstruct_array(DatumGetArrayTypeP((Datum) u_0), (Oid) w_1, (Datum **) p_0, (bool **) p_1, s_0)); }
SiftStatus sift_pg_f2agg_get_typlenbyvalalign_32_2(void *p_0, uint64 *u_0, uint32 w_1, int32 s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			et = (Oid) w_1;
		int16		tl;
		bool		bv;
		char		al;
		get_typlenbyvalalign(et, &tl, &bv, &al);
		(void) ((*u_0) = (uint64) PointerGetDatum(construct_array((Datum *) p_0, s_0, et, tl, bv, al)));
	);
}
SiftStatus sift_pg_f2agg_array_get_nitems(uint64 u_0, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*s_0) = ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP((Datum) u_0)), ARR_DIMS(DatumGetArrayTypeP((Datum) u_0))), (void) ((*b_0) = array_contains_nulls(DatumGetArrayTypeP((Datum) u_0)))); }
SiftStatus sift_pg_f2agg_array_create_iterator(void **p_0, uint64 u_0, uint32 w_1, int32 s_0, int32 s_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		ArrayMetaState m = {.element_type = (Oid) w_1, .typlen = (int16) s_0, .typbyval = b_0, .typalign = (char) s_1};

		(void) ((*p_0) = array_create_iterator(DatumGetArrayTypeP((Datum) u_0), 0, &m));
	);
}
SiftStatus sift_pg_f2agg_array_iterate(void *p_0, uint64 *u_0, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Datum		d = 0;
		((*b_0) = array_iterate((ArrayIterator) p_0, &d, b_1), (void) ((*u_0) = (uint64) d));
	);
}
SiftStatus sift_pg_f2agg_store_deconstruct_array_32_6(void **p_0, void **p_1, uint64 u_0, uint32 w_1, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_store_deconstruct_array(DatumGetArrayTypeP((Datum) u_0), (Oid) w_1, (Datum **) p_0, (bool **) p_1, s_0)); }
SiftStatus sift_pg_f2agg_datum_get_uint32(void *p_0, uint64 u_0, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = DatumGetUInt32(FunctionCall1Coll((FmgrInfo *) p_0, OidIsValid((Oid) w_1) ? (Oid) w_1 : DEFAULT_COLLATION_OID, (Datum) u_0)))); }
SiftStatus sift_pg_f2agg_datum_get_bool(void *p_0, uint64 u_0, uint64 u_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = DatumGetBool(FunctionCall2Coll((FmgrInfo *) p_0, OidIsValid((Oid) w_1) ? (Oid) w_1 : DEFAULT_COLLATION_OID, (Datum) u_0, (Datum) u_1)))); }
SiftStatus sift_pg_f2agg_datum_get_int32(void *p_0, uint64 u_0, uint64 u_1, uint32 w_1, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_0) = DatumGetInt32(FunctionCall2Coll((FmgrInfo *) p_0, OidIsValid((Oid) w_1) ? (Oid) w_1 : C_COLLATION_OID, (Datum) u_0, (Datum) u_1)))); }
SiftStatus sift_pg_f2agg_cstring_to_text_with_len(void **p_0, uint64 *u_0, uint32 w_1, uint32 w_2, int32 s_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		FmgrInfo	fl;
		text	   *arg_t = cstring_to_text_with_len((const char *) (*p_0), s_0);
		LOCAL_FCINFO(fcinfo, 1);
		Datum		res;
		fmgr_info_cxt((Oid) w_1, &fl, CurrentMemoryContext);
		InitFunctionCallInfoData(*fcinfo, &fl, 1, (Oid) w_2, NULL, NULL);
		fcinfo->args[0].value = PointerGetDatum(arg_t), fcinfo->args[0].isnull = false, res = FunctionCallInvoke(fcinfo), pfree(arg_t), (*b_0) = fcinfo->isnull;
		!fcinfo->isnull ? ((*p_0) = VARDATA_ANY(DatumGetTextPP(res)), (void) ((*u_0) = (uint64) VARSIZE_ANY_EXHDR(DatumGetTextPP(res)))) : (void) 0;
	);
}
SiftStatus sift_pg_f2agg_direct_function_call1(uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(dtof, Float8GetDatum(f_0)))); }
SiftStatus sift_pg_f2agg_f4_datum(uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (sift_f4_datum(f_0))); }
SiftStatus sift_pg_f2agg_direct_function_call1_33_4(uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(float8_numeric, Float8GetDatum(f_0)))); }
SiftStatus sift_pg_f2agg_direct_function_call2(int64 i_1, uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall2(numeric_div, DirectFunctionCall1(float8_numeric, Float8GetDatum(f_0)), NumericGetDatum(int64_to_numeric(i_1))))); }
SiftStatus sift_pg_f2agg_agg_scaled_numeric(int64 i_0, uint64 *u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (sift_agg_scaled_numeric((SiftI128) {.lo = (*u_0), .hi = i_0}, s_1))); }
SiftStatus sift_pg_f2agg_agg_scaled_numeric_33_4(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric((SiftI128) {.lo = (*u_0), .hi = i_0}, s_1), NumericGetDatum(int64_to_numeric(i_1))))); }
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_2(int64 i_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) i_0)))); }
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_3(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(i_0), IntervalPGetDatum(&iv))));
	);
}
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_4(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall1(timestamp_date, DirectFunctionCall2(date_pl_interval, DateADTGetDatum((DateADT) i_0), IntervalPGetDatum(&iv))));
	);
}
SiftStatus sift_pg_f2agg_direct_function_call2_33_4(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(i_0), IntervalPGetDatum(&iv)));
	);
}
SiftStatus sift_pg_f2agg_direct_function_call2_33_4_2(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall2(timestamptz_pl_interval, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) i_0)), IntervalPGetDatum(&iv)));
	);
}
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_5(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(int4_numeric, Int32GetDatum(0)))); }
SiftStatus sift_pg_f2agg_direct_function_call2_33_4_3(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum(i_0), IntervalPGetDatum(&iv)));
	);
}
SiftStatus sift_pg_f2agg_date_to_tz(int64 *i_0, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = sift_date_to_tz((DateADT) (*i_0), &ovf), (*s_0) = ovf;
	);
}
SiftStatus sift_pg_f2agg_date_to_ts(int64 *i_0, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = sift_date_to_ts((DateADT) (*i_0), &ovf), (*s_0) = ovf;
	);
}
SiftStatus sift_pg_f2agg_ts_to_tz(int64 *i_0, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = sift_ts_to_tz((*i_0), &ovf), (*s_0) = ovf;
	);
}
SiftStatus sift_pg_f2agg_datum_get_date_adt(int64 *i_0, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = (int64) DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum((*i_0)))), (*s_0) = ovf;
	);
}
SiftStatus sift_pg_f2agg_zone_open(int64 *i_0, int64 *i_1, int64 *i_2, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		{
			ZoneOff    *z = zone_open(CurrentMemoryContext, session_timezone);
			zone_cover(z, (*i_0) - 2 * USECS_PER_DAY, (*i_0) + 2 * USECS_PER_DAY);
			({ int64 result_i0 = z->n > 1 ? z->from[1] : 0; int64 result_i1 = z->off[0]; int64 result_i2 = z->n > 1 ? z->off[1] : z->off[0]; int32 result_s0 = ((*i_0) >= z->reach || z->n > 2) ? -1 : z->n; (*i_0) = result_i0; (*i_1) = result_i1; (*i_2) = result_i2; (*s_0) = result_s0; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2agg_agg_shift_ts_safe(int64 *i_0, int64 i_1, int64 *i_2, int32 *s_0, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = (ovf = sift_agg_shift_ts_safe(i_1, (Interval) {.time = (*i_0), .day = s_1, .month = s_2}, i_2) ? 1 : 0, (*i_0)), (*s_0) = ovf;
	);
}
SiftStatus sift_pg_f2agg_calendar_unit_name(int64 i_0, int32 s_0, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		if (!zone_is_utc(session_timezone))
		{
			const Datum unit = CStringGetTextDatum(sift_calendar_unit_name(i_0));
			(*b_0) = (DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) s_0))))) == (DateADT) s_0 && DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) s_1))))) == (DateADT) s_0), pfree(DatumGetPointer(unit));
		}
		else (void) ((*b_0) = true);
	);
}
SiftStatus sift_pg_f2agg_datum_get_jsonb_p_33_7(void **p_0, uint32 *w_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = DatumGetJsonbP(DirectFunctionCall1(jsonb_in, CStringGetDatum(b_0 ? "{}" : "null"))), (void) ((*w_0) = (uint32) VARSIZE((Jsonb *) (*p_0)))); }
SiftStatus sift_pg_f2agg_numeric_int8(void *p_0, void *p_1, int64 *i_0, uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		JsonbValue	val;
		bool		nerr = false;
		(*b_0) = JB_ROOT_IS_OBJECT((Jsonb *) p_0) && getKeyJsonValueFromContainer(&((Jsonb *) p_0)->root, (const char *) p_1, w_1, &val) != NULL && val.type == jbvNumeric && DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(val.val.numeric))) == 0 && ((*i_0) = sift_numeric_int8(val.val.numeric, &nerr), !nerr);
	);
}
SiftStatus sift_pg_f2agg_datum_get_bool_33_7(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = DatumGetBool(DirectFunctionCall2(jsonb_exists, JsonbPGetDatum((Jsonb *) p_0), PointerGetDatum(p_1))))); }
SiftStatus sift_pg_f2agg_datum_get_bool_33_8(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = DatumGetBool(DirectFunctionCall2(jsonb_exists, JsonbPGetDatum((Jsonb *) p_0), PointerGetDatum(p_1))))); }
SiftStatus sift_pg_f2agg_collation_deterministic(uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = (cid == C_COLLATION_OID || sift_collation_deterministic(cid));
	);
}
SiftStatus sift_pg_f2agg_collate_is_c(uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = (cid == C_COLLATION_OID || sift_collate_is_c(cid));
	);
}
SiftStatus sift_pg_f2agg_ctype_is_c(uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = (cid == C_COLLATION_OID || sift_ctype_is_c(cid));
	);
}
SiftStatus sift_pg_f2agg_collation_ascii_lower(uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = sift_collation_ascii_lower(cid);
	);
}
SiftStatus sift_pg_f2agg_str_tolower(void *p_0, void *p_1, uint32 w_1, uint32 w_2, uint32 w_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		{
			char	   *low = str_tolower((const char *) p_1, w_3, cid);
			(*b_0) = strlen(low) >= w_2 && memmem(low, strlen(low), p_0, w_2) != NULL, pfree(low);
		}
	);
}
SiftStatus sift_pg_f2agg_text_bytes_equal(uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = sift_text_bytes_equal(cid);
	);
}
SiftStatus sift_pg_f2agg_is_orclause(void **p_0, bool *b_0, SiftErrBuf *err) {
	const Node *n = (const Node *) (*p_0);
	(void) ((void) ((*b_0) = is_orclause(n), (*p_0) = (*b_0) ? ((const BoolExpr *) n)->args : NULL)); return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_is_orclause_40_1(void **p_0, bool *b_0, SiftErrBuf *err) {
	const Node *n = (const Node *) (*p_0);
	(void) ((void) ((*b_0) = is_orclause(n), (*p_0) = (*b_0) ? ((const BoolExpr *) n)->args : NULL)); return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_leaf_a_strip_relabel(void **p_0, SiftErrBuf *err) {
	const Node *n = (const Node *) (*p_0);
	(void) ((void) ((*p_0) = (void *) leaf_a_strip_relabel(n))); return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_expr_type(void *p_0, uint32 *w_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const Node *n = (const Node *) p_0;
		(void) ((void) ((*w_0) = exprType(n)));
	);
}
SiftStatus sift_pg_f2agg_is_orclause_40_4(void **p_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const Node *n = (const Node *) (*p_0);
		(void) ((void) ((*b_0) = is_orclause(n), (*p_0) = (*b_0) ? ((const BoolExpr *) n)->args : NULL));
	);
}
SiftStatus sift_pg_f2agg_predicate_implied_by(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = predicate_implied_by((*b_0) ? list_make1(p_0) : (List *) p_0, (List *) p_1, false))); }
SiftStatus sift_pg_f2agg_eval_const_expressions(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = b_0 ? eval_const_expressions(NULL, (Node *) make_ands_explicit((List *) (*p_0))) : (Node *) make_ands_implicit(canonicalize_qual((Expr *) eval_const_expressions(NULL, (Node *) make_ands_explicit((List *) (*p_0))), true)))); }
SiftStatus sift_pg_f2agg_fix_opfuncids(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(fix_opfuncids((Node *) p_0)); }
SiftStatus sift_pg_f2agg_equal_41_3(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = equal(p_0, p_1))); }
SiftStatus sift_pg_f2agg_agg_node_quiet(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_quiet((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_node_may_raise(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_may_raise((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_node_has_exec_param(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_has_exec_param((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_node_alone(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_alone((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_cells_pgexpr_ok(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_cells_pgexpr_ok((const Node *) p_0))); }
SiftStatus sift_pg_f2agg_contain_subplans(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = contain_subplans((Node *) p_0))); }
SiftStatus sift_pg_f2agg_contain_volatile_functions(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = contain_volatile_functions((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_coll_det(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_coll_det((Oid) w_1))); }
SiftStatus sift_pg_f2agg_contain_var_clause(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = contain_var_clause((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_date_in_range(void *p_0, int64 i_0, int64 i_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_date_in_range((Node *) p_0, i_0, i_1, false, NULL, NIL))); }
SiftStatus sift_pg_f2agg_get_tle_by_resno(void **p_0, int32 s_0, bool b_0, SiftErrBuf *err) { (void) ((*p_0) = get_tle_by_resno((List *) (*p_0), s_0) ? (void *) (b_0 ? leaf_a_strip_relabel((const Node *) get_tle_by_resno((List *) (*p_0), s_0)->expr) : (const Node *) get_tle_by_resno((List *) (*p_0), s_0)->expr) : NULL); return SIFT_STATUS_OK; }
SiftStatus sift_pg_f2agg_make_ands_implicit(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = make_ands_implicit(canonicalize_qual((Expr *) (*p_0), true)))); }
SiftStatus sift_pg_f2agg_search_sys_cache3(uint32 w_1, int32 s_0, double *f_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AttStatsSlot slot;
		double		days = 0.0;
		HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum((Oid) w_1), Int16GetDatum(s_0), BoolGetDatum(false));
		if (HeapTupleIsValid(tp))
		{
			if (get_attstatsslot(&slot, tp, STATISTIC_KIND_HISTOGRAM, InvalidOid, ATTSTATSSLOT_VALUES))
				days = (slot.nvalues >= 2 && slot.valuetype == DATEOID) ? (double) DatumGetDateADT(slot.values[slot.nvalues - 1]) - (double) DatumGetDateADT(slot.values[0]) + 1.0 : (slot.nvalues >= 2 && (slot.valuetype == TIMESTAMPOID || slot.valuetype == TIMESTAMPTZOID)) ? floor((double) DatumGetTimestamp(slot.values[slot.nvalues - 1]) / (double) USECS_PER_DAY) - floor((double) DatumGetTimestamp(slot.values[0]) / (double) USECS_PER_DAY) + 1.0 : 0.0, free_attstatsslot(&slot);
			ReleaseSysCache(tp);
		}
		(*f_0) = days;
	);
}
SiftStatus sift_pg_f2agg_tuple_desc_attr_42_1(void *p_0, void *p_1, int32 s_0, bool *b_0, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (TupleDescAttr(RelationGetDescr((Relation) p_0), s_0 - 1)->attnotnull)
				{
					Oid			hoid = RelationGetRelid((Relation) p_0);
					HeapTuple	tup;
#if PG_VERSION_NUM >= 180000
					tup = findNotNullConstraintAttnum(hoid, (AttrNumber) s_0);
					HeapTupleIsValid(tup) ? ((*b_0) = ((Form_pg_constraint) GETSTRUCT(tup))->convalidated && TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), ((Snapshot) p_1)->xmin), heap_freetuple(tup)) : (void) 0;
#else
					tup = SearchSysCache2(ATTNUM, ObjectIdGetDatum(hoid), Int16GetDatum(s_0));
					(*b_0) = TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), ((Snapshot) p_1)->xmin), ReleaseSysCache(tup);
#endif
				}
	}
	SIFT_HOST_CATCH();
	return status;
}
