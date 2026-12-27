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
#include "agg/int_bounds.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/stats.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/jsonb.h"
#include "col/am/int.h"
#include "col/dict_stats.h"
#include "col/f2/agg/late_stats.h"
#include "col/f2/agg/preagg_plan_stats.h"
#include "col/f2/agg/scope/acc.h"
#include "col/f2/point_dir.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/store/schema.h"
#include "core/catalog.h"
#include "core/collation.h"
#include "core/inspect.h"
#include "core/opclass.h"
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
extern void sift_store_deconstruct_array(ArrayType *arr, Oid elemtype, Datum **el, bool **nl, int *n);
extern void sift_exec_late_stats_read_all(bool reset, int64 *out);
extern bool sift_agg_shift_ts_safe(int64 ts, Interval iv, int64 *out);
extern bool sift_text_bytes_equal(Oid collid);
typedef struct F2AggLeafArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
	uint32		w[6];
	int32		s[4];
	double		f[4];
	bool		b[6];
} F2AggLeafArgs;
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
static void
leaf_a_mem_list(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	if (op == 0)
		w == 4 ? (void) (a->u[0] = (uint64) MemoryContextMemAllocated((MemoryContext) a->p[0], true)) :
			(void) (a->p[0] = w == 0 ? CurrentMemoryContext : w == 1 ? (a->p[0] ? MemoryContextSwitchTo((MemoryContext) a->p[0]) : CurrentMemoryContext) : w == 2 ? (a->p[0] ? ((MemoryContext) a->p[0])->parent : CurrentMemoryContext) : GetMemoryChunkContext(a->p[0]));
	else if (op == 1)
		a->p[0] = w == 0 ? sift_mem_allocset_create(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (const char *) a->p[1]) : w == 1 ? sift_mem_allocset_exact_create(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (const char *) a->p[1]) : w == 2 ? AllocSetContextCreateInternal(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (const char *) a->p[1], ALLOCSET_SMALL_SIZES) : w == 3 ? sift_cache_create_context((const char *) a->p[1]) : sift_cache_create_context_in(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (const char *) a->p[1]);
	else if (op == 2)
		w == 4 ? pfree(a->p[0]) : w == 5 ? MemoryContextRegisterResetCallback(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (MemoryContextCallback *) a->p[1]) :
			(void) (a->p[0] = w == 1 ? MemoryContextAllocHuge(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (Size) a->u[0]) : w == 2 ? repalloc(a->p[0], (Size) a->u[0]) : w == 3 ? repalloc0(a->p[0], (Size) a->u[0], (Size) a->u[1]) :
					a->u[1] > 0 ? MemoryContextAllocAligned(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (Size) a->u[0], (Size) a->u[1], a->b[0] ? MCXT_ALLOC_ZERO : 0) : a->b[0] ? MemoryContextAllocZero(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (Size) a->u[0]) : MemoryContextAlloc(a->p[0] ? (MemoryContext) a->p[0] : CurrentMemoryContext, (Size) a->u[0]));
	else if (op == 3)
		w == 8 ? (a->p[0] = palloc0(sizeof(SiftMemTracker)), sift_mem_init((SiftMemTracker *) a->p[0], "proj_sort_rest", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 2)) :
			w == 9 ? (sift_mem_end((SiftMemTracker *) a->p[0]), pfree(a->p[0])) :
			w == 0 ? sift_mem_init((SiftMemTracker *) a->p[0], (const char *) a->p[1], a->p[2] ? (MemoryContext) a->p[2] : CurrentMemoryContext, a->b[0], (SiftBudgetClass) a->s[0], a->s[1], a->s[2]) :
			w == 1 ? sift_mem_end((SiftMemTracker *) a->p[0]) : w == 2 ? (void) (a->b[0] = sift_mem_would_exceed((SiftMemTracker *) a->p[0], (Size) a->u[0])) :
			w == 3 ? (void) (a->p[0] = sift_mem_alloc((SiftMemTracker *) a->p[0], ((SiftMemTracker *) a->p[0])->root_cx, (Size) a->u[0])) :
			w == 4 ? (void) (a->w[0] = (uint32) sift_mem_pressure((SiftMemTracker *) a->p[0], a->b[0])) :
			w == 5 ? (void) (a->u[0] = (uint64) sift_mem_used((SiftMemTracker *) a->p[0])) :
			w == 6 ? (void) (a->u[0] = (uint64) sift_mem_budget_bytes((SiftBudgetClass) a->s[0], a->s[1], a->s[2])) :
			sift_mem_init_sub((SiftMemTracker *) a->p[0], (const char *) a->p[1], (MemoryContext) a->p[2], a->b[0], (Size) a->u[0]);
	else if (op == 10)
		w == 0 ? (void) (a->s[0] = list_length((List *) a->p[0])) : w == 1 ? (void) (a->p[0] = list_nth((List *) a->p[0], a->s[0])) :
			w == 2 ? (void) (a->s[0] = list_nth_int((List *) a->p[0], a->s[0])) : w == 3 ? (void) (a->w[0] = list_nth_oid((List *) a->p[0], a->s[0])) :
			w == 4 ? list_free((List *) a->p[0]) : w == 5 ? (void) (a->p[0] = lappend((List *) a->p[0], a->p[1])) :
			w == 6 ? (void) (a->p[0] = lappend_oid((List *) a->p[0], (Oid) a->w[1])) : w == 7 ? (void) (a->p[0] = lappend_int((List *) a->p[0], a->s[0])) :
			w == 8 ? (void) (a->p[0] = list_append_unique_ptr((List *) a->p[0], a->p[1])) : w == 9 ? (void) (a->p[0] = list_append_unique_oid((List *) a->p[0], (Oid) a->w[1])) :
			w == 10 ? (void) (a->p[0] = list_concat_copy((List *) a->p[0], (const List *) a->p[1])) : w == 11 ? (void) (a->b[0] = list_member((List *) a->p[0], a->p[1])) :
			w == 12 ? (void) (a->p[0] = (OidIsValid((Oid) a->w[1]) && list_member_oid((List *) a->p[0], (Oid) a->w[1])) ? lcons_oid((Oid) a->w[1], list_delete_oid((List *) a->p[0], (Oid) a->w[1])) : a->p[0]) :
			w == 13 ? (void) (a->p[0] = a->s[0] == 1 ? list_make1(a->p[0]) : a->s[0] == 2 ? list_make2(a->p[0], a->p[1]) : list_make5(a->p[0], a->p[1], a->p[2], a->p[3], a->p[4])) :
			(void) (a->p[0] = lappend_int(list_make5_int(a->s[0], a->s[1], a->s[2], a->s[3], (int) a->i[0]), (int) a->i[1]));
	else if (op == 11)
		w == 8 ? (pull_varattnos((Node *) a->p[1], (Index) a->w[1], (Bitmapset **) &a->p[0]), (void) 0) :
			w == 0 ? (void) (a->b[0] = bms_is_member(a->s[0], (Bitmapset *) a->p[0])) : w == 1 ? bms_free((Bitmapset *) a->p[0]) :
			w == 2 ? (void) (a->p[0] = bms_copy((Bitmapset *) a->p[0])) : w == 3 ? (void) (a->p[0] = bms_del_member((Bitmapset *) a->p[0], a->s[0])) :
			w == 4 ? (void) (a->b[0] = bms_equal((Bitmapset *) a->p[0], (const Bitmapset *) a->p[1])) :
			w == 5 ? (void) (a->s[0] = bms_next_member((Bitmapset *) a->p[0], a->s[0])) :
			w == 6 ? (void) (a->b[0] = bms_is_empty((Bitmapset *) a->p[0])) : w == 7 ? (void) (a->s[0] = bms_singleton_member((Bitmapset *) a->p[0])) :
			(void) (a->p[0] = pull_var_clause((Node *) a->p[0], PVC_RECURSE_PLACEHOLDERS));
	else if (op == 12)
		w == 0 ? (void) (a->p[0] = strVal((Node *) a->p[0])) : w == 1 ? (void) (a->s[0] = intVal((Node *) a->p[0])) :
			w == 2 ? (void) (a->p[0] = pstrdup((const char *) a->p[0])) :
			w == 3 ? (void) (a->p[0] = makeString(a->b[0] ? pstrdup((const char *) a->p[0]) : (char *) a->p[0])) :
			w == 4 ? (void) (a->p[0] = copyObject(a->p[0])) : w == 5 ? (void) (a->b[0] = equal(a->p[0], a->p[1])) :
			w == 6 ? (void) (a->s[0] = pg_strcasecmp((const char *) a->p[0], (const char *) a->p[1])) :
			w == 7 ? (void) (a->p[0] = makeBoolConst(a->b[0], a->b[1])) :
			w == 8 ? (void) (a->p[0] = makeNullConst((Oid) a->w[1], -1, InvalidOid)) :
			w == 9 ? (void) (a->p[0] = makeConst((Oid) a->w[1], a->s[0], (Oid) a->w[2], (int) a->s[1], (Datum) a->u[0], a->b[0], a->b[1])) :
			w == 10 ? (void) (a->p[0] = makeFuncExpr((Oid) a->w[1], (Oid) a->w[2], (List *) a->p[0], InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL)) :
			(void) (a->p[0] = makeRelabelType((Expr *) a->p[0], ((const RelabelType *) a->p[1])->resulttype, ((const RelabelType *) a->p[1])->resulttypmod, ((const RelabelType *) a->p[1])->resultcollid, ((const RelabelType *) a->p[1])->relabelformat));
}
static void
leaf_a_rel_env(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	if (op == 20)
		w == 6 ? table_close((Relation) a->p[0], (LOCKMODE) a->s[0]) : w == 7 ? index_close((Relation) a->p[0], (LOCKMODE) a->s[0]) : w == 8 ? relation_close((Relation) a->p[0], (LOCKMODE) a->s[0]) :
			(void) (a->p[0] = w == 0 ? table_open((Oid) a->w[1], (LOCKMODE) a->s[0]) : w == 1 ? index_open((Oid) a->w[1], (LOCKMODE) a->s[0]) : w == 2 ? relation_open((Oid) a->w[1], (LOCKMODE) a->s[0]) : w == 3 ? try_relation_open((Oid) a->w[1], (LOCKMODE) a->s[0]) : w == 4 ? try_index_open((Oid) a->w[1], (LOCKMODE) a->s[0]) : sift_try_index_open_nowait((Oid) a->w[1], (LOCKMODE) a->s[0], &a->b[0]));
	else if (op == 21)
	{
		Relation	r = (Relation) a->p[0];
		if (w == 0)
			*a = (F2AggLeafArgs) {.p = {r, RelationGetDescr(r), RelationGetRelationName(r), r->rd_index ? r->rd_index->indkey.values : NULL}, .u = {a->b[0] ? (uint64) RelationGetNumberOfBlocks(r) : 0}, .w = {RelationGetRelid(r), r->rd_rel->relam, r->rd_index ? r->rd_index->indrelid : InvalidOid, r->rd_locator.spcOid, r->rd_locator.dbOid, r->rd_locator.relNumber}, .s = {RelationGetNumberOfAttributes(r), (int32) r->rd_rel->relkind, r->rd_index ? IndexRelationGetNumberOfKeyAttributes(r) : RelationGetNumberOfAttributes(r)}, .f = {(double) r->rd_rel->reltuples}, .b = {a->b[0], r->rd_index != NULL, r->rd_index && r->rd_index->indisvalid, r->rd_index && r->rd_index->indisready, RelationUsesLocalBuffers(r)}};
		else if (w == 1)
		{
			const SiftPreaggIndexOptions *opts = (r->rd_index && r->rd_rel->relam == sift_catalog()->preagg_am) ? (const SiftPreaggIndexOptions *) r->rd_options : NULL;
			const char *un = opts ? GET_STRING_RELOPTION(opts, unnest) : NULL;
			List	   *ip = r->rd_index ? RelationGetIndexPredicate(r) : NIL;
			*a = (F2AggLeafArgs) {.p = {r, ip, (void *) un}, .b = {ip != NIL, opts && GET_STRING_RELOPTION(opts, list_lookup) != NULL, un && pg_strcasecmp(un, "none") != 0}};
		}
		else if (w == 2)
		{
			a->s[1] = (!r->rd_index && a->s[0] <= RelationGetDescr(r)->natts) ? a->s[0] : -1;
			for (int i = 0; r->rd_index && i < r->rd_index->indnatts; i++)
				a->s[1] = r->rd_index->indkey.values[i] == a->s[0] ? i + 1 : a->s[1];
		}
		else if (w == 8)
			pgstat_count_index_scan(r);
		else
			w == 6 ? (void) (a->w[0] = a->p[0] ? (OidIsValid(get_namespace_oid((const char *) a->p[0], true)) ? get_relname_relid((const char *) a->p[1], get_namespace_oid((const char *) a->p[0], true)) : InvalidOid) : RelnameGetRelid((const char *) a->p[1])) :
				w == 9 ? (void) (*a = (F2AggLeafArgs) {.w = {TupleDescAttr((TupleDesc) a->p[0], a->s[0] - 1)->atttypid}, .s = {a->s[0], TupleDescAttr((TupleDesc) a->p[0], a->s[0] - 1)->attlen}, .b = {TupleDescAttr((TupleDesc) a->p[0], a->s[0] - 1)->attbyval, TupleDescAttr((TupleDesc) a->p[0], a->s[0] - 1)->attnotnull, TupleDescAttr((TupleDesc) a->p[0], a->s[0] - 1)->attisdropped}}) :
				w == 3 ? (void) (a->s[1] = r->rd_index ? r->rd_index->indkey.values[a->s[0] - 1] : a->s[0]) :
				w == 4 ? (void) (a->p[0] = get_rel_name((Oid) a->w[1])) : w == 5 ? (void) (a->w[0] = sift_relid_relam((Oid) a->w[1])) :
				w == 7 ? (void) (a->w[0] = get_atttype((Oid) a->w[1], (AttrNumber) a->s[0])) :
				(void) (a->p[0] = RelationGetIndexList(r));
	}
	else if (op == 22)
	{
		Relation	r = (Relation) a->p[0];
		if (w == 0 && a->b[0])
		{
			SiftF2Store *st = sift_f2_store_open(r);
			*a = (F2AggLeafArgs) {.p = {r, (void *) st->schema, (void *) st->att_first, st, (void *) sift_f2_path_key_leaves(st)}, .w = {st->schema->hash}, .s = {st->ncols}, .b = {true, st->spec.time_cols[0] > 0, st->headerless}};
		}
		else if (w == 0)
		{
			const SiftColRel *cr = a->b[1] ? sift_col_rel_private(r, CurrentMemoryContext) : sift_col_rel(r);
			const SiftF2Rel *fr = sift_f2_rel(r);
			*a = (F2AggLeafArgs) {.p = {r, (void *) cr->schema, (void *) cr->first, (void *) fr, (void *) fr->key_leaf, (void *) fr->key_cols, (void *) cr}, .w = {cr->schema->hash}, .s = {fr->ncols, (int) fr->nkey}, .b = {false, fr->spec.time_cols[0] > 0, cr->stale}};
		}
		else
			w == 1 ? (void) (a->b[0] = sift_f2_rel_has_embedded_preagg(r)) : w == 2 ? (void) (a->s[0] = sift_f2_store_attr_leaves((const SiftF2Store *) a->p[0], (AttrNumber) a->s[0])) : (void) (a->p[0] = sift_f2_store_open(r));
	}
	else if (op == 23)
		*a = w == 0 ? (F2AggLeafArgs) {.u = {SharedInvalidMessageCounter, (uint64) work_mem * 1024, (uint64) get_hash_memory_limit(), (uint64) MaxAllocSize, am_leaf_plan}, .w = {GetCurrentCommandId(false), MyDatabaseId, sift_catalog()->preagg_am, sift_f2_granule_rows(), (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES), (uint32) MyProcPid}, .s = {work_mem}, .b = {sift_enable_scan, sift_agg_force, sift_agg_arms_noted(), IsolationIsSerializable(), RecoveryInProgress(), sift_agg_exact_float}} : (F2AggLeafArgs) {.w = {sift_catalog()->proj_am}, .b = {zone_is_utc(session_timezone), IsolationUsesXactSnapshot()}};
	else if (op == 24)
	{
		if (w == 0)
			leaf_a_phase_visit(a->s[0]);
		else if (w == 1)
			SIFT_EL_ADD((SiftExecLateStatId) a->s[0], a->u[0]);
#ifdef SIFT_TESTING
		else if (w == 2)
			sift_exec_dict_stats.group_batches += (a->s[0] & 1) != 0, sift_exec_dict_stats.dist_batches += (a->s[0] & 2) != 0, sift_exec_dict_stats.shared_batches += (a->s[0] & 4) != 0;
#endif
		else if (w == 3)
			sift_stat_add((SiftStat) a->s[0], (int64) a->u[0]);
		else if (w == 5)
			SIFT_PREAGG_STAT_ADD(svec_dict32_batches, a->u[0]);
		else if (w == 6)
		{
			const SiftPhaseInputs inputs = sift_phase_inputs();
			a->w[0] = a->s[0] == 0 ? sift_resource_bound(SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens, &inputs).value : (uint32) SIFT_PHASE_agg_topn_f2_expand;
		}
#ifdef SIFT_TESTING
		else if (w == 4)
		{
			static uint64 *const rptrs[] = {&sift_preagg_read_stats.lookup_qual_hits, &sift_preagg_read_stats.lookup_qual_parses, &sift_preagg_read_stats.rollup_priced, &sift_preagg_read_stats.rollup_priced_pages, &sift_preagg_read_stats.cell_pass_evals, &sift_preagg_read_stats.fold_scratch_allocs, &sift_preagg_read_stats.worker_reduced_cells, &sift_preagg_read_stats.worker_reduced_groups, &sift_preagg_read_stats.cell_allocs, &sift_preagg_read_stats.payload_cache_hits, &sift_preagg_read_stats.shared_pass_hits, &sift_preagg_read_stats.shared_comp_hits, &sift_preagg_read_stats.shared_dim_hits, &sift_preagg_read_stats.shared_dist_hits, &sift_preagg_read_stats.source_traversals, &sift_preagg_read_stats.spine_probe_hits, &sift_preagg_read_stats.spine_probe_misses, &sift_preagg_read_stats.stored_opens};
			if (a->s[0] >= 1 && a->s[0] <= (int) lengthof(rptrs))
				*rptrs[a->s[0] - 1] += a->u[0];
		}
		else if (w == 7)
		{
			int64	   *pst[] = {&sift_preagg_lookup_plan_stats.lookup_rel_nodes, &sift_preagg_lookup_plan_stats.lookup_rel_hits, &sift_preagg_lookup_plan_stats.lookup_rel_walks, &sift_preagg_lookup_plan_stats.cand_loads, &sift_preagg_lookup_plan_stats.cand_hits};
			a->s[0] == 0 ? (void) (preagg_cost_header_reads++) : (a->s[0] >= 1 && a->s[0] <= 5) ? (void) ((*pst[a->s[0] - 1])++) : (void) 0;
		}
#endif
	}
	else if (op == 25)
	{
		if (w == 0)
			CHECK_FOR_INTERRUPTS();
		else if (w == 1)
			float_overflow_error();
		else if (w == 2)
			SIFT_FAIL_CORRUPT("%s", (const char *) a->p[0]);
		else if (w == 3)
			sift_err_rethrow((Relation) a->p[0], (const SiftErr *) a->p[1]);
		else if (w == 4)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("column \"%s\" holds a value the stored form cannot hold", (const char *) a->p[0]), errhint("Run the statement with sift.enable_agg = off.")));
		else if (w == 5)
			ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
		else
			SIFT_INVARIANT(false, "%s", (const char *) a->p[0]);
	}
}
static void
leaf_a_type_datum(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	if (op == 30)
	{
		Oid			o0 = (Oid) a->w[1], o1 = (Oid) a->w[2];
		if (w == 3 || w == 4)
		{
			int16		tl = 0;
			bool		bv = false;
			char		al = 0;
			w == 3 ? get_typlenbyval(o0, &tl, &bv) : get_typlenbyvalalign(o0, &tl, &bv, &al);
			*a = (F2AggLeafArgs) {.s = {tl, (int32) al}, .b = {bv}};
		}
		else if (w == 5 || w == 6)
		{
			TypeCacheEntry *tc = lookup_type_cache(o0, w == 5 ? (TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO | TYPECACHE_EQ_OPR) : (TYPECACHE_CMP_PROC_FINFO | TYPECACHE_LT_OPR));
			*a = w == 5 ? (F2AggLeafArgs) {.p = {&tc->eq_opr_finfo, &tc->hash_proc_finfo}, .w = {tc->eq_opr}, .b = {OidIsValid(tc->eq_opr_finfo.fn_oid) && OidIsValid(tc->hash_proc_finfo.fn_oid)}} : (F2AggLeafArgs) {.p = {&tc->cmp_proc_finfo}, .w = {tc->lt_opr}};
		}
		else if (w == 10 || w == 11)
		{
			Oid			fam = (w == 11 || a->b[0]) ? get_opclass_family(GetDefaultOpClass(o0, BTREE_AM_OID)) : o0;
			int			st = 0;
			Oid			lt = o0, rt = o0;
			if (w == 10)
				st = (!a->b[2] && OidIsValid(fam)) ? get_op_opfamily_strategy(o1, fam) : 0, a->s[0] = (st == 0 && a->b[1] && OidIsValid(fam)) ? sift_agg_qual_private_strategy(o1, fam) : st, a->w[0] = fam;
			else
				a->b[0] = op_in_opfamily(o1, fam) ? (get_op_opfamily_properties(o1, fam, false, &st, &lt, &rt), true) : a->b[1] ? ((st = sift_agg_qual_private_strategy(o1, fam)) != 0) : false, a->s[0] = st, a->w[0] = lt, a->w[1] = rt;
		}
		else if (w == 12)
			a->p[0] = sift_op_strategies(o0);
		else if (w == 13 || w == 14)
			w == 13 ? (a->w[0] = a->p[1] ? ((const SiftF2Store *) a->p[1])->opfamily[a->s[0]] : ((Relation) a->p[0])->rd_opfamily[a->s[0] - 1], (void) (a->s[1] = OidIsValid((Oid) a->w[0]) ? get_op_opfamily_strategy(o0, (Oid) a->w[0]) : 0)) : (a->w[0] = ((Relation) a->p[0])->rd_opcintype[0], (void) (a->w[1] = get_opcode(get_opfamily_member(((Relation) a->p[0])->rd_opfamily[0], (Oid) a->w[0], (Oid) a->w[0], BTEqualStrategyNumber))));
		else
			a->w[0] = w == 0 ? getBaseType(o0) : w == 1 ? get_element_type(o0) : w == 2 ? get_array_type(o0) : w == 7 ? (a->b[0] ? sift_default_btree_opfamily(o0) : lookup_type_cache(o0, TYPECACHE_BTREE_OPFAMILY)->btree_opf) : w == 8 ? get_commutator(o0) : get_opcode(o0);
	}
	else if (op == 31)
	{
		if (w == 3 || w == 4 || w == 5 || w == 7)
		{
			struct varlena *t = w == 3 ? pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) a->u[0])) : w == 4 ? (struct varlena *) DatumGetTextPP((Datum) a->u[0]) : NULL;
			char	   *cs = (w == 4 && a->b[0]) ? text_to_cstring((text *) t) : NULL;
			const Interval *iv = w == 5 ? DatumGetIntervalP((Datum) a->u[0]) : NULL;
			Jsonb	   *jb = w == 7 ? DatumGetJsonbP((Datum) a->u[0]) : NULL;
			*a = w == 3 ? (F2AggLeafArgs) {.p = {VARDATA_ANY(t)}, .w = {(uint32) VARSIZE_ANY_EXHDR(t)}} :
				w == 4 ? (F2AggLeafArgs) {.p = {cs ? (void *) cs : (void *) VARDATA_ANY(t)}, .w = {(uint32) VARSIZE_ANY_EXHDR(t)}, .b = {a->b[0], cs && sift_agg_json_text_unambiguous(cs)}} :
				w == 5 ? (F2AggLeafArgs) {.i = {iv->time}, .s = {iv->month, iv->day}, .b = {!INTERVAL_NOT_FINITE(iv)}} :
				(F2AggLeafArgs) {.p = {jb}, .w = {(uint32) VARSIZE(jb)}};
		}
		else
			w == 0 ? (a->u[1] = a->b[0] ? 0 : (uint64) datumGetSize((Datum) a->u[0], false, (int16) a->s[0]) + MAXIMUM_ALIGNOF, (void) (a->u[0] = (uint64) datumCopy((Datum) a->u[0], a->b[0], (int16) a->s[0]))) :
				w == 1 ? (void) (a->b[0] = datum_image_eq((Datum) a->u[0], (Datum) a->u[1], a->b[0], (int16) a->s[0])) :
				w == 2 ? (void) (a->u[0] = (uint64) PointerGetDatum(a->b[0] ? cstring_to_text((const char *) a->p[0]) : cstring_to_text_with_len((const char *) a->p[0], a->s[0]))) :
				(void) (*a = (F2AggLeafArgs) {.p = {(void *) VARDATA_ANY((const char *) a->p[0])}, .w = {(uint32) VARSIZE_ANY_EXHDR((const char *) a->p[0])}});
	}
	else if (op == 32)
	{
		if (w == 0 || w == 2)
		{
			ArrayType  *ar = w == 0 ? DatumGetArrayTypeP((Datum) a->u[0]) : NULL;
			Oid			et = w == 0 ? ARR_ELEMTYPE(ar) : (Oid) a->w[1];
			int16		tl;
			bool		bv;
			char		al;
			get_typlenbyvalalign(et, &tl, &bv, &al);
			w == 0 ? (deconstruct_array(ar, et, tl, bv, al, (Datum **) &a->p[0], (bool **) &a->p[1], &a->s[0]), (void) (a->w[0] = et)) : (void) (a->u[0] = (uint64) PointerGetDatum(construct_array((Datum *) a->p[0], a->s[0], et, tl, bv, al)));
		}
		else if (w == 4 || w == 5)
		{
			ArrayMetaState m = {.element_type = (Oid) a->w[1], .typlen = (int16) a->s[0], .typbyval = a->b[0], .typalign = (char) a->s[1]};
			Datum		d = 0;
			w == 4 ? (void) (a->p[0] = array_create_iterator(DatumGetArrayTypeP((Datum) a->u[0]), 0, &m)) : (a->b[0] = array_iterate((ArrayIterator) a->p[0], &d, &a->b[1]), (void) (a->u[0] = (uint64) d));
		}
		else
			w == 3 ? (a->s[0] = ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP((Datum) a->u[0])), ARR_DIMS(DatumGetArrayTypeP((Datum) a->u[0]))), (void) (a->b[0] = array_contains_nulls(DatumGetArrayTypeP((Datum) a->u[0])))) :
				sift_store_deconstruct_array(DatumGetArrayTypeP((Datum) a->u[0]), (Oid) a->w[1], (Datum **) &a->p[0], (bool **) &a->p[1], &a->s[0]);
	}
	else if (op == 33)
	{
		if (w == 3)
		{
			FmgrInfo	fl;
			text	   *arg_t = cstring_to_text_with_len((const char *) a->p[0], a->s[0]);
			LOCAL_FCINFO(fcinfo, 1);
			Datum		res;
			fmgr_info_cxt((Oid) a->w[1], &fl, CurrentMemoryContext);
			InitFunctionCallInfoData(*fcinfo, &fl, 1, (Oid) a->w[2], NULL, NULL);
			fcinfo->args[0].value = PointerGetDatum(arg_t), fcinfo->args[0].isnull = false, res = FunctionCallInvoke(fcinfo), pfree(arg_t), a->b[0] = fcinfo->isnull;
			!fcinfo->isnull ? (a->p[0] = VARDATA_ANY(DatumGetTextPP(res)), (void) (a->u[0] = (uint64) VARSIZE_ANY_EXHDR(DatumGetTextPP(res)))) : (void) 0;
		}
		else if (w == 4)
		{
			Interval	iv = {.time = a->i[1], .day = a->s[2], .month = a->s[1]};
			int			sub = a->s[0];
			a->u[0] = (uint64) (sub == 0 ? DirectFunctionCall1(dtof, Float8GetDatum(a->f[0])) : sub == 1 ? sift_f4_datum(a->f[0]) : sub == 2 ? DirectFunctionCall1(float8_numeric, Float8GetDatum(a->f[0])) : sub == 3 ? DirectFunctionCall2(numeric_div, DirectFunctionCall1(float8_numeric, Float8GetDatum(a->f[0])), NumericGetDatum(int64_to_numeric(a->i[1]))) : sub == 4 ? sift_agg_scaled_numeric((SiftI128) {.lo = a->u[0], .hi = a->i[0]}, a->s[1]) : sub == 5 ? DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric((SiftI128) {.lo = a->u[0], .hi = a->i[0]}, a->s[1]), NumericGetDatum(int64_to_numeric(a->i[1]))) : sub == 8 ? DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) a->i[0])) : sub == 9 ? DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(a->i[0]), IntervalPGetDatum(&iv))) : sub == 10 ? DirectFunctionCall1(timestamp_date, DirectFunctionCall2(date_pl_interval, DateADTGetDatum((DateADT) a->i[0]), IntervalPGetDatum(&iv))) : sub == 11 ? DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(a->i[0]), IntervalPGetDatum(&iv)) : sub == 12 ? DirectFunctionCall2(timestamptz_pl_interval, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) a->i[0])), IntervalPGetDatum(&iv)) : sub == 13 ? DirectFunctionCall1(int4_numeric, Int32GetDatum(0)) : DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum(a->i[0]), IntervalPGetDatum(&iv)));
		}
		else if (w == 5)
		{
			int			ovf = 0, sub = a->s[0];
			if (sub == 5)
			{
				ZoneOff    *z = zone_open(CurrentMemoryContext, session_timezone);
				zone_cover(z, a->i[0] - 2 * USECS_PER_DAY, a->i[0] + 2 * USECS_PER_DAY);
				*a = (F2AggLeafArgs) {.i = {z->n > 1 ? z->from[1] : 0, z->off[0], z->n > 1 ? z->off[1] : z->off[0]}, .s = {(a->i[0] >= z->reach || z->n > 2) ? -1 : z->n}};
			}
			else
				a->i[0] = sub == 0 ? sift_date_to_tz((DateADT) a->i[0], &ovf) : sub == 1 ? sift_date_to_ts((DateADT) a->i[0], &ovf) : sub == 2 ? sift_ts_to_tz(a->i[0], &ovf) : sub == 3 ? (int64) DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum(a->i[0]))) : (ovf = sift_agg_shift_ts_safe(a->i[1], (Interval) {.time = a->i[0], .day = a->s[1], .month = a->s[2]}, &a->i[2]) ? 1 : 0, a->i[0]), a->s[0] = ovf;
		}
		else if (w == 6 && !zone_is_utc(session_timezone))
		{
			const Datum unit = CStringGetTextDatum(sift_calendar_unit_name(a->i[0]));
			a->b[0] = (DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) a->s[0]))))) == (DateADT) a->s[0] && DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) a->s[1]))))) == (DateADT) a->s[0]), pfree(DatumGetPointer(unit));
		}
		else if (w == 7 && a->s[0] == 2)
		{
			JsonbValue	val;
			bool		nerr = false;
			a->b[0] = JB_ROOT_IS_OBJECT((Jsonb *) a->p[0]) && getKeyJsonValueFromContainer(&((Jsonb *) a->p[0])->root, (const char *) a->p[1], a->w[1], &val) != NULL && val.type == jbvNumeric && DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(val.val.numeric))) == 0 && (a->i[0] = sift_numeric_int8(val.val.numeric, &nerr), !nerr);
		}
		else
			w == 6 ? (void) (a->b[0] = true) :
				w == 7 && a->s[0] == 1 ? (a->p[0] = DatumGetJsonbP(DirectFunctionCall1(jsonb_in, CStringGetDatum(a->b[0] ? "{}" : "null"))), (void) (a->w[0] = (uint32) VARSIZE((Jsonb *) a->p[0]))) :
				w == 0 ? (void) (a->w[0] = DatumGetUInt32(FunctionCall1Coll((FmgrInfo *) a->p[0], OidIsValid((Oid) a->w[1]) ? (Oid) a->w[1] : DEFAULT_COLLATION_OID, (Datum) a->u[0]))) :
				w == 1 ? (void) (a->b[0] = DatumGetBool(FunctionCall2Coll((FmgrInfo *) a->p[0], OidIsValid((Oid) a->w[1]) ? (Oid) a->w[1] : DEFAULT_COLLATION_OID, (Datum) a->u[0], (Datum) a->u[1]))) :
				w == 2 ? (void) (a->s[0] = DatumGetInt32(FunctionCall2Coll((FmgrInfo *) a->p[0], OidIsValid((Oid) a->w[1]) ? (Oid) a->w[1] : C_COLLATION_OID, (Datum) a->u[0], (Datum) a->u[1]))) :
				(void) (a->b[0] = DatumGetBool(DirectFunctionCall2(jsonb_exists, JsonbPGetDatum((Jsonb *) a->p[0]), PointerGetDatum(a->p[1]))));
	}
	else if (op == 34)
	{
		Oid			cid = (Oid) a->w[1];
		if (w == 4)
		{
			char	   *low = str_tolower((const char *) a->p[1], a->w[3], cid);
			a->b[0] = strlen(low) >= a->w[2] && memmem(low, strlen(low), a->p[0], a->w[2]) != NULL, pfree(low);
		}
		else
			a->b[0] = w == 0 ? (cid == C_COLLATION_OID || sift_collation_deterministic(cid)) : w == 1 ? (cid == C_COLLATION_OID || sift_collate_is_c(cid)) : w == 2 ? (cid == C_COLLATION_OID || sift_ctype_is_c(cid)) : w == 3 ? sift_collation_ascii_lower(cid) : sift_text_bytes_equal(cid);
	}
}
static void
leaf_a_ast_sys(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	if (op == 40)
	{
		const Node *n = (const Node *) a->p[0];
		if (w != 0)
			return (void) (w == 2 ? (void) (a->p[0] = (void *) leaf_a_strip_relabel(n)) : w == 3 ? (void) (a->w[0] = exprType(n)) : (void) (a->b[0] = is_orclause(n), a->p[0] = a->b[0] ? ((const BoolExpr *) n)->args : NULL));
		n = a->b[0] ? leaf_a_strip_relabel(n) : n;
		*a = (F2AggLeafArgs) {0};
		if (n == NULL)
			return;
		if (IsA(n, Var))
			*a = (F2AggLeafArgs) {.w = {((const Var *) n)->vartype, ((const Var *) n)->varcollid}, .s = {1, (int32) ((const Var *) n)->varno, ((const Var *) n)->varattno, (int32) ((const Var *) n)->varlevelsup}, .b = {bms_is_empty(((const Var *) n)->varnullingrels)}};
		else if (IsA(n, Const))
			*a = (F2AggLeafArgs) {.u = {(uint64) ((const Const *) n)->constvalue}, .w = {((const Const *) n)->consttype}, .s = {2, ((const Const *) n)->constlen}, .b = {((const Const *) n)->constisnull, ((const Const *) n)->constbyval}};
		else if (IsA(n, OpExpr))
			*a = (F2AggLeafArgs) {.p = {NULL, ((const OpExpr *) n)->args, list_length(((const OpExpr *) n)->args) >= 1 ? linitial(((const OpExpr *) n)->args) : NULL, list_length(((const OpExpr *) n)->args) >= 2 ? lsecond(((const OpExpr *) n)->args) : NULL}, .w = {((const OpExpr *) n)->opno, ((const OpExpr *) n)->opfuncid, ((const OpExpr *) n)->inputcollid}, .s = {3, list_length(((const OpExpr *) n)->args)}};
		else if (IsA(n, FuncExpr))
			*a = (F2AggLeafArgs) {.p = {NULL, ((const FuncExpr *) n)->args, list_length(((const FuncExpr *) n)->args) >= 1 ? linitial(((const FuncExpr *) n)->args) : NULL}, .w = {((const FuncExpr *) n)->funcid, ((const FuncExpr *) n)->inputcollid}, .s = {4, list_length(((const FuncExpr *) n)->args)}};
		else if (IsA(n, NullTest))
			*a = (F2AggLeafArgs) {.p = {NULL, ((const NullTest *) n)->arg}, .s = {5, (int32) ((const NullTest *) n)->nulltesttype}, .b = {((const NullTest *) n)->argisrow}};
		else if (IsA(n, BoolExpr))
			*a = (F2AggLeafArgs) {.p = {NULL, ((const BoolExpr *) n)->args, list_length(((const BoolExpr *) n)->args) >= 1 ? linitial(((const BoolExpr *) n)->args) : NULL}, .s = {6, (int32) ((const BoolExpr *) n)->boolop, list_length(((const BoolExpr *) n)->args)}};
		else if (IsA(n, ScalarArrayOpExpr))
			*a = (F2AggLeafArgs) {.p = {NULL, ((const ScalarArrayOpExpr *) n)->args, list_length(((const ScalarArrayOpExpr *) n)->args) >= 1 ? linitial(((const ScalarArrayOpExpr *) n)->args) : NULL, list_length(((const ScalarArrayOpExpr *) n)->args) >= 2 ? lsecond(((const ScalarArrayOpExpr *) n)->args) : NULL}, .w = {((const ScalarArrayOpExpr *) n)->opno, ((const ScalarArrayOpExpr *) n)->inputcollid, ((const ScalarArrayOpExpr *) n)->inputcollid}, .s = {7, list_length(((const ScalarArrayOpExpr *) n)->args)}, .b = {((const ScalarArrayOpExpr *) n)->useOr}};
		else if (IsA(n, List))
			*a = (F2AggLeafArgs) {.p = {NULL, (void *) n, list_length((const List *) n) > 0 ? linitial((const List *) n) : NULL}, .s = {8, list_length((const List *) n)}};
		else if (IsA(n, Param))
			*a = (F2AggLeafArgs) {.w = {((const Param *) n)->paramtype, ((const Param *) n)->paramcollid}, .s = {9, (int32) ((const Param *) n)->paramkind, ((const Param *) n)->paramid, ((const Param *) n)->paramtypmod}};
	}
	else if (op == 41)
		w == 5 ? (void) (a->p[0] = get_tle_by_resno((List *) a->p[0], a->s[0]) ? (void *) (a->b[0] ? leaf_a_strip_relabel((const Node *) get_tle_by_resno((List *) a->p[0], a->s[0])->expr) : (const Node *) get_tle_by_resno((List *) a->p[0], a->s[0])->expr) : NULL) :
			w == 0 ? (void) (a->b[0] = predicate_implied_by(a->b[0] ? list_make1(a->p[0]) : (List *) a->p[0], (List *) a->p[1], false)) :
			w == 1 ? (void) (a->p[0] = a->b[0] ? eval_const_expressions(NULL, (Node *) make_ands_explicit((List *) a->p[0])) : (Node *) make_ands_implicit(canonicalize_qual((Expr *) eval_const_expressions(NULL, (Node *) make_ands_explicit((List *) a->p[0])), true))) :
			w == 2 ? fix_opfuncids((Node *) a->p[0]) :
			w == 3 ? (void) (a->b[0] = a->s[0] == 0 ? equal(a->p[0], a->p[1]) : a->s[0] == 1 ? agg_node_quiet((Node *) a->p[0]) : a->s[0] == 2 ? agg_node_may_raise((Node *) a->p[0]) : a->s[0] == 3 ? agg_node_has_exec_param((Node *) a->p[0]) : a->s[0] == 4 ? agg_node_alone((Node *) a->p[0]) : a->s[0] == 5 ? sift_agg_cells_pgexpr_ok((const Node *) a->p[0]) : a->s[0] == 6 ? contain_subplans((Node *) a->p[0]) : a->s[0] == 7 ? contain_volatile_functions((Node *) a->p[0]) : a->s[0] == 8 ? agg_coll_det((Oid) a->w[1]) : contain_var_clause((Node *) a->p[0])) :
			w == 4 ? (void) (a->b[0] = agg_date_in_range((Node *) a->p[0], a->i[0], a->i[1], false, NULL, NIL)) :
			(void) (a->p[0] = make_ands_implicit(canonicalize_qual((Expr *) a->p[0], true)));
	else if (op == 42 && w == 0)
	{
		AttStatsSlot slot;
		double		days = 0.0;
		HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum((Oid) a->w[1]), Int16GetDatum(a->s[0]), BoolGetDatum(false));
		if (HeapTupleIsValid(tp))
		{
			if (get_attstatsslot(&slot, tp, STATISTIC_KIND_HISTOGRAM, InvalidOid, ATTSTATSSLOT_VALUES))
				days = (slot.nvalues >= 2 && slot.valuetype == DATEOID) ? (double) DatumGetDateADT(slot.values[slot.nvalues - 1]) - (double) DatumGetDateADT(slot.values[0]) + 1.0 : (slot.nvalues >= 2 && (slot.valuetype == TIMESTAMPOID || slot.valuetype == TIMESTAMPTZOID)) ? floor((double) DatumGetTimestamp(slot.values[slot.nvalues - 1]) / (double) USECS_PER_DAY) - floor((double) DatumGetTimestamp(slot.values[0]) / (double) USECS_PER_DAY) + 1.0 : 0.0, free_attstatsslot(&slot);
			ReleaseSysCache(tp);
		}
		a->f[0] = days;
	}
	else if (op == 42)
	{
		if (TupleDescAttr(RelationGetDescr((Relation) a->p[0]), a->s[0] - 1)->attnotnull)
		{
			Oid			hoid = RelationGetRelid((Relation) a->p[0]);
			HeapTuple	tup;
#if PG_VERSION_NUM >= 180000
			tup = findNotNullConstraintAttnum(hoid, (AttrNumber) a->s[0]);
			HeapTupleIsValid(tup) ? (a->b[0] = ((Form_pg_constraint) GETSTRUCT(tup))->convalidated && TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), ((Snapshot) a->p[1])->xmin), heap_freetuple(tup)) : (void) 0;
#else
			tup = SearchSysCache2(ATTNUM, ObjectIdGetDatum(hoid), Int16GetDatum(a->s[0]));
			a->b[0] = TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), ((Snapshot) a->p[1])->xmin), ReleaseSysCache(tup);
#endif
		}
	}
}
SiftStatus
sift_f2agg_leaf_a(uint32 op, F2AggLeafArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	uint32		w = a->w[0];

	if ((op == 0 && (w == 0 || w == 2)) || (op == 10 && w <= 3) ||
		(op == 11 && ((w == 0 && a->s[0] >= 0) || w == 4 || w == 5 || w == 6)) ||
		(op == 12 && (w <= 1 || w == 6)))
		leaf_a_mem_list(op, a);
	else if (op == 21 && ((w == 0 && !a->b[0]) || w == 2 || w == 3 || w == 9))
		leaf_a_rel_env(op, a);
	else if (op == 31 && (w == 5 || w == 6))
		leaf_a_type_datum(op, a);
	else if ((op == 40 && w <= 2) || (op == 41 && w == 5))
		leaf_a_ast_sys(op, a);
	else
	{
		SIFT_HOST_TRY(err, st)
		{
			op < 20 ? leaf_a_mem_list(op, a) : op < 30 ? leaf_a_rel_env(op, a) : op < 40 ? leaf_a_type_datum(op, a) : leaf_a_ast_sys(op, a);
		}
		SIFT_HOST_CATCH();
		return st;
	}
	return SIFT_STATUS_OK;
}
/* Unit-test & sibling-shard compatibility exports (filter.mk, skip.mk, pred/, r3_f2as_ffi/). */
void
sift_pg_pp_note_stat_impl(int which)
{
	F2AggLeafArgs a = {.w = {7}, .s = {which}};
	leaf_a_rel_env(24, &a);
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
	F2AggLeafArgs a = {.p = {(void *) nd, (void *) s}, .w = {4, c, nl, l}};
	return sift_f2agg_leaf_a(34, &a, e) == SIFT_STATUS_OK && a.b[0];
}
