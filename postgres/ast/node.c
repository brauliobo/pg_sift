/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "postgres/reset.h"
#include "access/attmap.h"
#include "access/transam.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_index.h"
#include "catalog/pg_language_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "utils/syscache.h"
#include "optimizer/appendinfo.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/prep.h"
#include "optimizer/restrictinfo.h"
#include "parser/parse_coerce.h"
#include "parser/parse_relation.h"
#include "utils/fmgroids.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/gen/gen.h"
#include "agg/ext.h"
#include "agg/planning.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "bm25/ffi.h"
#include "col/pg.h"
#include "postgres/pg_plan.h"
#include "utils/builtins.h"
#include "utils/numeric.h"
#include "core/cpu.h"
#include "agg/accumulator.h"
#include "core/span.h"
#include "core/ffi.h"
#include "postgres/callbacks/ast.h"
static const uint16 ap_sizes[] = {sizeof(AggPlan),			sizeof(SiftRefusalNote),
								  sizeof(SiftScopeSpecs),	sizeof(SiftScopeSpec),
								  sizeof(SiftScopeRel),		sizeof(CteWalk),
								  sizeof(SiftAggJoinShape), sizeof(SiftAggGuardDim),
								  sizeof(SiftStarLazy),		sizeof(SiftAggSpec),
								  sizeof(SiftClause),		sizeof(SiftAggRecFn),
								  sizeof(ScopeKeyGroup),	sizeof(ScopeTopkDim),
								  sizeof(Interval),			sizeof(ScopeLookupJoin),
								  sizeof(ScopeLookupGroup), sizeof(SiftAggCall),
								  sizeof(SiftWinPsKey),		sizeof(SiftWinFuncSpec),
								  sizeof(ScanKeyData),		sizeof(IndexRuntimeKeyInfo),
								  sizeof(SiftArrQuery),		sizeof(SiftAggMarker),
								  sizeof(SiftAggScanArm),	sizeof(AggGenAgg),
								  sizeof(AggGenArg),		sizeof(SiftScopeLeg),
								  sizeof(SiftAggJoinDim),	sizeof(SiftAggXDim),
								  sizeof(SiftAggCol),		sizeof(SiftAggScanSrc),
								  sizeof(FmgrInfo),			sizeof(SiftColDef),
								  sizeof(SiftStoreSchema),	sizeof(SiftCardPred),
								  sizeof(SiftAggCardQuery), sizeof(SortSupportData),
								  sizeof(LazyMemoEntry),	sizeof(StarCell),
								  sizeof(SiftColCardStats), sizeof(SiftRsSpecialJoin),
								  sizeof(SiftScopeLayout)};
typedef struct ApTreeBuf {
	uint64_t   *buf;
	size_t		n;
	size_t		cap;
	bool		apply;
} ApTreeBuf;
typedef struct ApCbCtx {
	union
	{
		ApWalk		walk;
		ApMutate	mutate;
	};
	void	   *ctx;
	SiftStatus	st;
	SiftErrBuf *err;
} ApCbCtx;
void sift_ap_planner_settings(ApPlannerSettings *out) {
	*out = (ApPlannerSettings){
		CurrentMemoryContext,
		TopTransactionContext,
		(sift_enable_agg ? 1ULL : 0ULL) | (sift_agg_force ? 2ULL : 0ULL) | (sift_agg_scope ? 4ULL : 0ULL) |
			(sift_agg_exact_float ? 8ULL : 0ULL) | (sift_parallel_scan ? 16ULL : 0ULL) |
			(parallel_leader_participation ? 32ULL : 0ULL) | (sift_planning_without_sift_agg ? 64ULL : 0ULL) |
			(SIFT_JSON_NULL_CAST_RAISES ? 128ULL : 0ULL) | (enable_nestloop ? 256ULL : 0ULL) |
			(enable_indexscan ? 512ULL : 0ULL) | (enable_hashagg ? 1024ULL : 0ULL) |
			(enable_hashjoin ? 2048ULL : 0ULL) | (enable_seqscan ? 4096ULL : 0ULL) |
			(sift_explain_refusals ? 8192ULL : 0ULL) | (sift_refuse_notice ? 16384ULL : 0ULL) |
			(sift_refuse_count ? 32768ULL : 0ULL) |
			((debug_parallel_query != DEBUG_PARALLEL_OFF) ? 65536ULL : 0ULL),
		(uint64) sift_work_budget(),
		(uint64) sift_cache_scan_bytes(),
		ap_f64_u64(parallel_tuple_cost),
		(uint64) BLCKSZ | ((uint64) SIFT_BLK_PAGES << 32),
		(uint64) PG_VERSION_NUM | ((uint64) (uint32) sift_format_version << 32),
		work_mem,
		max_parallel_workers_per_gather,
		effective_cache_size,
		sift_agg_par_min_rows,
		cpu_operator_cost,
		cpu_tuple_cost,
		cpu_index_tuple_cost,
		seq_page_cost,
		random_page_cost,
		parallel_setup_cost};
}
void sift_ap_expression_limits(ApExpressionLimits *out) {
	*out = (ApExpressionLimits){(uint64) sift_limit(agg_case_conds, SIFT_AGG_MAX_CASE),
								(uint64) sift_limit(arith_tokens, SIFT_ARITH_MAX_TOKENS),
								(uint64) sift_limit(arith_stack, SIFT_ARITH_MAX_STACK),
								(uint64) sift_limit(agg_topk_items, SIFT_AGG_MAX_TOPK_ITEMS),
								(uint64) sift_limit(agg_topk_k, SIFT_TOPK_MAX_K),
								(uint64) sift_limit(agg_lock_k, SIFT_LOCK_MAX_K),
								(uint64) sift_limit(lateral_union_arms, SIFT_LATERAL_UNION_MAX_ARMS),
								(uint64) sift_limit(lateral_union_distinct, SIFT_LATERAL_UNION_MAX_DISTINCT)};
}
void sift_ap_plan_limits(ApPlanLimits *out) {
	*out =
		(ApPlanLimits){(uint64) sift_limit(cte_read_steps, SIFT_CTE_READ_MAX_STEPS),
					   (uint64) sift_limit(agg_derived, SIFT_AGG_MAX_DERIVE),
					   (uint64) sift_limit(vexpr_in_elems, SIFT_VEXPR_MAX_IN_ELEMS),
					   (uint64) sift_limit(route_memo_entries, SIFT_ROUTE_MEMO_MAX),
					   (uint64) sift_limit(scope_member_array_max, MaxAllocSize - ARR_OVERHEAD_NONULLS(1)),
					   (uint64) FirstNormalObjectId,
					   (uint64) (uint32) INNER_VAR | ((uint64) (uint32) OUTER_VAR << 32),
					   (uint64) (uint32) INDEX_VAR | ((uint64) (uint32) FirstLowInvalidHeapAttributeNumber << 32)};
}
void sift_ap_planner_constants(ApPlannerConstants *out) {
	*out = (ApPlannerConstants){UPPERREL_GROUP_AGG,
								UPPERREL_DISTINCT,
								UPPERREL_ORDERED,
								UPPERREL_FINAL,
								(uint64) JOIN_UNIQUE_OUTER | ((uint64) (GetDatabaseEncoding() == PG_UTF8) << 16) |
									((uint64) pg_database_encoding_max_length() << 24),
								(uint64) sizeof(RelOptInfo) | ((uint64) sizeof(IndexOptInfo) << 16) |
									((uint64) sizeof(Query) << 32) | ((uint64) sizeof(RangeTblEntry) << 48),
								(uint64) sizeof(SiftStoreAtt) | ((uint64) sizeof(SiftAggXDim) << 16) |
									((uint64) sizeof(SiftAggDerive) << 32)};
}
void sift_ap_plan_methods(ApPlanMethods *out) {
	*out = (ApPlanMethods){unconstify(CustomPathMethods *, &sift_agg_group_path_methods),
						   unconstify(CustomScanMethods *, &sift_agg_plan_methods),
						   unconstify(CustomScanMethods *, &sift_agg_ordered_plan_methods),
						   unconstify(CustomPathMethods *, sift_agg_push_methods())};
}
void sift_ap_path_settings(ApPathSettings *out) {
	*out = (ApPathSettings){T_DistinctExpr,
							T_CustomScan,
							T_NullIfExpr,
							T_SeqScan,
							T_ValuesScan,
							T_IndexOnlyScan,
							enable_sort | ((uint64) enable_mergejoin << 1) | ((uint64) enable_nestloop << 2) |
								((uint64) enable_indexscan << 3) |
								((uint64) (debug_parallel_query != DEBUG_PARALLEL_OFF) << 4) |
								((uint64) sift_enable_scan << 5) | ((uint64) SIFT_JSON_NULL_CAST_RAISES << 6),
							disable_cost,
							parallel_tuple_cost,
							sift_f2_granule_rows()};
}
void sift_ap_store_settings(ApStoreSettings *out) {
	const SiftCatalog *cat = sift_catalog();
	*out =
		(ApStoreSettings){(uint64) SIFT_BLK_PAGES | ((uint64) sift_limit(num_factors, SIFT_VN_MAX_FACTORS) << 16) |
							  ((uint64) sift_limit(star_join_parts, STAR_MAX_PARTS) << 32),
						  (uint64) sizeof(SiftAggSlot64) | ((uint64) sizeof(AggAcc) << 16) |
							  ((uint64) sizeof(SiftAggRecHdr) << 32) | ((uint64) SIFT_RADIX_CHUNK_SIZE << 48),
						  cat->match_op,
						  cat->match_func,
						  cat->match_idx_func,
						  (uint64) (uint32) sift_format_version,
						  (uint64) sift_ap_semi_planning(),
						  (uint64) (uint32) sizeof(SiftArrQuery)};
}
void sift_ap_scan_settings(ApScanSettings *out) {
	const SiftCatalog *cat = sift_catalog();
	*out = (ApScanSettings){cat->col_am,
							cat->scope_am,
							cat->tbl_am,
							cat->preagg_am,
							cat->proj_am,
							cat->score_func,
							cat->max_score_func,
							(uint64) sift_enable_col_scan | ((uint64) parallel_leader_participation << 1) |
								((uint64) sift_explain_refusals << 2) |
								((uint64) (sift_limit(pivot_filters, SIFT_PIVOT_MAX_FILTERS) & 0xFFFF) << 8) |
								((uint64) (sift_limit(agg_text_arms, SIFT_AGG_TEXT_MAX_ARMS) & 0xFFFF) << 24) |
								((uint64) (sift_limit(win_offset, SIFT_WIN_MAX_OFFSET) & 0xFFFF) << 40),
							NBuffers,
							hash_mem_multiplier};
}
uint64 sift_ap_plan_gen = 0;
static uint64 sift_ap_plan_seq = 0;

void sift_ap_plan_cache_begin(void) {
	sift_ap_plan_gen = ++sift_ap_plan_seq;
	if (sift_ap_plan_gen == 0)
		sift_ap_plan_gen = ++sift_ap_plan_seq;
}
void sift_ap_plan_cache_end(void) { sift_ap_plan_gen = 0; }

void sift_ap_set_without_agg(bool value) {
	sift_planning_without_sift_agg = value;
	if (sift_ap_plan_gen != 0)
		sift_ap_plan_cache_begin();
}
void sift_ap_set_explain_refusals(bool value) {
	sift_explain_refusals = value;
	if (sift_ap_plan_gen != 0)
		sift_ap_plan_cache_begin();
}
void sift_ap_set_hashjoin(bool value) {
	enable_hashjoin = value;
	if (sift_ap_plan_gen != 0)
		sift_ap_plan_cache_begin();
}
void sift_ap_count_specs(void) { SIFT_PLAN_COUNT(specs); }
void sift_ap_count_legs(void) { SIFT_PLAN_COUNT(legs); }
SiftStatus sift_ap_parent_members(const EquivalenceClass *ec, uint64 *out, SiftErrBuf *err) {
#if PG_VERSION_NUM < 180000
	SIFT_LEAF_TRY(*out = SIFT_U64_PTR(sift_ec_parent_members(ec)));
#else
	*out = SIFT_U64_PTR(ec->ec_members);
	return SIFT_STATUS_OK;
#endif
}
uint64 sift_ap_rel_flags(const RelOptInfo *p) { return ((uint64) IS_DUMMY_REL((RelOptInfo *) p) | ((uint64) IS_SIMPLE_REL((const RelOptInfo *) p) << 1)); }
uint64 sift_ap_row_kind(const RowCompareExpr *p) { return ROWCMP_KIND(p); }
uint64 sift_ap_disabled(const Path *p) { return sift_path_disabled(p); }
uint64 sift_ap_descending(const PathKey *p) { return sift_pathkey_descending(p); }
uint64 sift_ap_scan_flags(const CustomScan *p) {
	return ((uint64) sift_is_agg_scan((const CustomScan *) p) |
			((uint64) sift_is_agg_scan_excl_join_filter((const CustomScan *) p) << 1) |
			((uint64) sift_has_agg_spec((const CustomScan *) p) << 2) |
			((uint64) sift_is_scope_scan((const CustomScan *) p) << 3) |
			((uint64) sift_is_agg_family_scan((const CustomScan *) p) << 4) |
			((uint64) (p->methods == &sift_agg_push_plan_methods) << 5));
}
uint64 sift_ap_part_count(const RelOptInfo *p) { return p->part_scheme ? p->part_scheme->partnatts : 0; }
ApPartKey sift_ap_part_key(const RelOptInfo *p, int64 idx) {
	return (ApPartKey) {SIFT_U64_PTR(p->partexprs[idx]), p->part_scheme->partopfamily[idx], p->part_scheme->partcollation[idx]};
}
ApIndexRelation sift_ap_index_metadata(const RelationData *rel) {
	Form_pg_index ix = rel->rd_index;
	ApIndexRelation info = {.oid = RelationGetRelid(rel), .am = rel->rd_rel->relam};
	if (ix != NULL) {
		info.has_index = true;
		info.index_relid = ix->indrelid;
		if (ix->indnatts > 0) {
			info.first_key = ix->indkey.values[0];
			info.valid_lead = ix->indisvalid && info.am < FirstNormalObjectId;
		}
	}
	return info;
}
ApRelation sift_ap_relation_info(const RelationData *p) {
	TupleDesc td = RelationGetDescr(p);
	return (ApRelation) {td->natts, td->constr && td->constr->has_generated_stored, SIFT_U64_PTR(p->rd_options), p->rd_options ? VARSIZE_ANY(p->rd_options) : 0, RelationGetRelid(p)};
}

/* `sift_ap_features` lives in `fast.c`. */

ApInterval
sift_ap_interval(const Const *p)
{
	const Interval *iv = DatumGetIntervalP(p->constvalue);
	return (ApInterval) {INTERVAL_NOT_FINITE(iv), (uint64) (int64) iv->month, (uint64) (int64) iv->day, (uint64) iv->time};
}
uint64 sift_ap_tid(const Const *p) {
	const Const *c = p;
	return !c->constisnull && c->consttype == TIDOID ? (((uint64) ItemPointerGetBlockNumberNoCheck(DatumGetItemPointer(c->constvalue)) << 16) | ItemPointerGetOffsetNumberNoCheck(DatumGetItemPointer(c->constvalue))) : 0;
}
uint64 sift_ap_group_path(const CustomPath *p) { return p->methods == sift_agg_group_methods(); }
uint64 sift_ap_agg_path(const CustomPath *p) {
	const CustomPathMethods *m = p->methods;
	return (m == &sift_agg_group_path_methods || m == &sift_agg_asof_path_methods ||
			m == &sift_agg_first_path_methods || m == &sift_agg_batch_agg_path_methods ||
			m == &sift_agg_join_path_methods || m == &sift_agg_push_path_methods ||
			m == &sift_agg_scope_path_methods || m == &sift_agg_sip_path_methods ||
			m == &sift_agg_col_scan_path_methods || m == &sift_agg_stream_path_methods ||
			m == &sift_agg_topn_path_methods || m == &sift_agg_two_path_methods ||
			m == &sift_agg_window_path_methods);
}
uint64 sift_ap_method_flags(const CustomScan *p)
{
	const CustomScanMethods *m = p->methods;
			bool		sc = m == &sift_agg_scope_scan_methods;
			for (int i = 0; !sc && i < sift_store_ops_count(); i++)
				sc = sift_store_ops_at(i)->scope && m == sift_store_ops_at(i)->scope->exec;
			bool		a2 = m == &sift_agg_plan_methods || m == &sift_agg_ordered_plan_methods;
			bool a3 = a2 || m == &sift_agg_asof_plan_methods || m == &sift_agg_first_plan_methods ||
					  m == &sift_agg_batch_agg_plan_methods || m == &sift_agg_join_plan_methods ||
					  m == &sift_agg_push_plan_methods || m == &sift_agg_stream_plan_methods ||
					  m == &sift_agg_topn_plan_methods || m == &sift_agg_two_plan_methods ||
					  m == &sift_agg_window_plan_methods || sc;
			bool		a4 = m == &sift_agg_sip_plan_methods || m == &sift_agg_col_scan_plan_methods || a3;
			return ((uint64) sc << 1) | ((uint64) a2 << 2) | ((uint64) a3 << 3) | ((uint64) a4 << 4) | ((uint64) (m == &sift_hybrid_agg_plan_methods || a4) << 5) | ((uint64) (m == &sift_agg_rank_plan_methods) << 7);
}
uint64 sift_ap_scan_order(const CustomScan *p) {
	const CustomScanMethods *m = p->methods;
	return (m == &sift_agg_plan_methods || m == &sift_agg_stream_plan_methods) ? 1 : (m == &sift_agg_ordered_plan_methods || m == &sift_agg_topn_plan_methods) ? 2 : m == &sift_agg_two_plan_methods ? 3 : 0;
}
uint64 sift_ap_struct_size(uint64 id) { return id < lengthof(ap_sizes) ? ap_sizes[id] : 0; }
SiftStatus sift_ap_lookup_proc_row(Oid fn, uint64 *flags, uint64 *ns, uint64 *is_gs, bool *found, SiftErrBuf *err)
{
	SIFT_LEAF_TRY({
		HeapTuple tp = SearchSysCache1(PROCOID, ObjectIdGetDatum(fn));
		Form_pg_proc pf = HeapTupleIsValid(tp) ? (Form_pg_proc) GETSTRUCT(tp) : NULL;

		if (pf == NULL)
		{
			*found = false;
		}
		else
		{
			*flags = (pf->proisstrict ? 1ULL : 0ULL) | (pf->provolatile == PROVOLATILE_IMMUTABLE ? 2ULL : 0ULL) |
					 (pf->prolang == SQLlanguageId ? 4ULL : 0ULL) | (pf->pronamespace == PG_CATALOG_NAMESPACE ? 8ULL : 0ULL) |
					 (pf->proleakproof ? 16ULL : 0ULL);
			*ns = pf->pronamespace;
			*is_gs = strcmp(NameStr(pf->proname), "generate_series") == 0;
			ReleaseSysCache(tp);
			*found = true;
		}
	});
}
static int ap_path_cost_cmp(const ListCell *a, const ListCell *b) { return compare_path_costs((Path *) lfirst(a), (Path *) lfirst(b), TOTAL_COST); }
static Node * ap_mut_buf_cb(Node *n, ApTreeBuf *m) {
	if (m->apply)
		return m->n < m->cap ? (Node *) (uintptr_t) m->buf[m->n++] : n;
	if (m->n < m->cap)
		m->buf[m->n] = SIFT_U64_PTR(n);
	m->n++;
	return n;
}
static Node * ap_cb_mut(Node *n, ApCbCtx *mc) { return mc->st != SIFT_STATUS_OK ? n : (Node *) mc->mutate(n, mc->ctx, &mc->st, mc->err); }
static bool ap_cb_walk(Node *n, ApCbCtx *wc) { return wc->st != SIFT_STATUS_OK ? true : wc->walk(n, wc->ctx, &wc->st, wc->err); }

AP_PG_CALL(sift_ap_make_node_special, (uint64 kind, void **out, SiftErrBuf *err), *out = kind == 17 ? (void *) makeNode(JsonBehavior) : (void *) makeNode(AggState))
AP_PG_CALL(sift_ap_insert, (List *list, int64 index, void *item, List **out, SiftErrBuf *err), *out = list_insert_nth(list,(int)index,item))
AP_PG_CALL(sift_ap_difference, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_difference_ptr(list,other))
#define AP_PG_NULL_CALL(fn, args, ret0, body) \
	SiftStatus fn args \
	{ \
		SiftStatus st; \
		if (ret0) \
			return SIFT_STATUS_OK; \
		SIFT_HOST_TRY(err, st) { body; } \
		SIFT_HOST_CATCH(); \
		return st; \
	}
/* `sift_ap_ast_copy` lives in `fast.c`. */
AP_PG_CALL(sift_ap_sort_paths, (List *list, List **out, SiftErrBuf *err), *out = (list_sort(list,ap_path_cost_cmp), list))
AP_PG_CALL(sift_ap_append_unique, (List *list, void *item, List **out, SiftErrBuf *err), *out = list_append_unique(list,item))
AP_PG_CALL(sift_ap_bms_add_range, (Bitmapset *set, int64 member, int64 last, Bitmapset **out, SiftErrBuf *err), *out = bms_add_range(set,(int)member,(int)last))
AP_PG_CALL(sift_ap_resize, (void *value, uint64 bytes, void **out, SiftErrBuf *err), *out = repalloc(value,bytes))
AP_PG_CALL(sift_ap_create_context, (MemoryContext context, const char *label, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = sift_mem_allocset_create(cx,label))
AP_PG_CALL(sift_ap_own, (MemoryContext context, void *value, void *dropper, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = sift_rs_own(cx,value,(void (*)(void *))dropper))
AP_PG_CALL(sift_ap_on_reset, (MemoryContext context, void *callback, void *arg, void **out, SiftErrBuf *err),
		   MemoryContext cx = context ? context : CurrentMemoryContext;
		   sift_on_reset(cx, (MemoryContextCallbackFunction) callback, arg ? arg : cx); *out = context)

AP_PG_NULL_CALL(sift_ap_ast_has_vars, (Node *n, uint64 *out, SiftErrBuf *err),
	((n == NULL || IsA(n, Const) || IsA(n, Param)) ? (*out = 0, true) : IsA(n, Var) ? (*out = 1, true) : false),
	*out = (uint64) contain_var_clause(n))
#define AP_PG_LEAF0_CALL(fn, call) \
	SiftStatus fn(Node *n, uint64 *out, SiftErrBuf *err) \
	{ \
		SiftStatus st; \
		if (n == NULL || IsA(n, Var) || IsA(n, Const) || IsA(n, Param)) \
		{ \
			*out = 0; \
			return SIFT_STATUS_OK; \
		} \
		SIFT_HOST_TRY(err, st) \
		{ \
			*out = (uint64) (call); \
		} \
		SIFT_HOST_CATCH(); \
		return st; \
	}
AP_PG_LEAF0_CALL(sift_ap_ast_agg, contain_agg_clause(n))
AP_PG_LEAF0_CALL(sift_ap_ast_window, contain_window_function(n))
AP_PG_LEAF0_CALL(sift_ap_ast_leaked_vars, contain_leaked_vars(n))
#undef AP_PG_LEAF0_CALL
AP_PG_CALL(sift_ap_ast_implied, (Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err), *out = (uint64) predicate_implied_by((List *) n, (List *) other, first != 0))
AP_PG_CALL(sift_ap_ast_refuted, (Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err), *out = (uint64) predicate_refuted_by((List *) n, (List *) other, first != 0))
#undef AP_PG_NULL_CALL
AP_PG_CALL(sift_ap_ast_set_op, (Node *n, SiftErrBuf *err), set_opfuncid((OpExpr *) n))
AP_PG_CALL(sift_ap_ast_varattnos, (Node * n, uint64 first, void **out, SiftErrBuf *err), Bitmapset *vars = NULL;
		   pull_varattnos(n, (Index) first, &vars); *out = vars)
AP_PG_CALL(sift_ap_ast_combine_tables, (Query *query, const Query *source, SiftErrBuf *err), CombineRangeTables(&query->rtable, &query->rteperminfos, source->rtable, source->rteperminfos))
AP_PG_CALL(sift_ap_ast_map_attnos,
		   (Node * n, void *other, uint64 first, int64 index, int64 level, void **out, SiftErrBuf *err),
		   bool whole_row = false;
		   *out = map_variable_attnos(n, (int) index, (int) level, (const AttrMap *) other, (Oid) first,
									  &whole_row))
AP_PG_CALL(sift_ap_ast_expand_rte, (Node *n, int64 index, ApExpandedRte *out, SiftErrBuf *err), sift_expand_rte_dropped((RangeTblEntry *) n, (int) index, &out->names, &out->columns))
AP_PG_CALL(sift_ap_ast_and_qual, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) make_and_qual(n, (Node *) other))
AP_PG_CALL(sift_ap_ast_strip_coercions, (Node *n, void **out, SiftErrBuf *err), *out = (void *) strip_implicit_coercions(n))
AP_PG_CALL(sift_ap_ast_varnos, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) pull_varnos((PlannerInfo *) other, n))
AP_PG_CALL(sift_ap_ast_varnos_at_level, (Node *n, void *other, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_varnos_of_level((PlannerInfo *) other, n, (int) index))
AP_PG_CALL(sift_ap_ast_vars_of_level, (Node *n, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_vars_of_level(n, (int) index))
AP_PG_CALL(sift_ap_ast_nonnullable, (Node *n, void **out, SiftErrBuf *err), *out = (void *) find_nonnullable_vars(n))
AP_PG_CALL(sift_ap_ast_jointree_relids, (Node *n, uint64 first, uint64 second, void **out, SiftErrBuf *err), *out = (void *) get_relids_in_jointree(n, first != 0, second != 0))
AP_PG_CALL(sift_ap_ast_add_nulling, (Node *n, void *other, void *parent, void **out, SiftErrBuf *err), *out = (void *) add_nulling_relids(n, (Relids) other, (Relids) parent))
AP_PG_CALL(sift_ap_ast_permissions, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) getRTEPermissionInfo((List *) n, (RangeTblEntry *) other))
AP_PG_CALL(sift_ap_ast_attrmap, (int64 index, void **out, SiftErrBuf *err), *out = (void *) make_attrmap((int) index))
AP_PG_CALL(sift_ap_ast_coerce,
		   (Node * n, uint64 first, uint64 second, int64 index, uint64 explicit_cast, void **out, SiftErrBuf *err),
		   *out = (void *) coerce_to_target_type(NULL, n, (Oid) first, (Oid) second, (int32) index,
												 explicit_cast != 0 ? COERCION_EXPLICIT : COERCION_IMPLICIT,
												 COERCE_IMPLICIT_CAST, -1))
AP_PG_CALL(sift_ap_ast_actual_clauses, (Node *n, uint64 first, void **out, SiftErrBuf *err), *out = (void *) extract_actual_clauses((List *) n, first != 0))
AP_PG_CALL(sift_ap_ast_adjust_appendrel,
		   (Node * n, void *other, void *parent, void *child, void **out, SiftErrBuf *err),
		   *out = (void *) adjust_appendrel_attrs_multilevel((PlannerInfo *) other, n, (RelOptInfo *) parent,
															 (RelOptInfo *) child))
static bool ap_mut_visit_cb(Node *child, void *ctx) {
	ap_mut_buf_cb(child, (ApTreeBuf *) ctx);
	return false;
}
static bool ap_mut_fields(Node *node, ApTreeBuf *tb) {
	bool stopped = false;
	return sift_expr_visit_children(node, false, ap_mut_visit_cb, tb, &stopped);
}
SiftStatus sift_ap_mutate_expr_buffer(Node *node, uint64 *buffer, size_t capacity, bool apply, uint64 *out, SiftErrBuf *err) {
	ApTreeBuf tb = {buffer, 0, capacity, apply};
	if (!apply && (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param))) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	if (!apply && !stack_is_too_deep() && ap_mut_fields(node, &tb)) {
		*out = tb.n;
		return SIFT_STATUS_OK;
	}
	SIFT_LEAF_TRY(
		Node *result = expression_tree_mutator(node, ap_mut_buf_cb, &tb);
		if (!apply && result != node && result != NULL)
			pfree(result);
		*out = apply ? SIFT_U64_PTR(result) : tb.n;
	
	);
}
SiftStatus
sift_ap_walk_expr(Node *node, ApWalk callback, void *context, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;
	ApCbCtx cb = {.walk = callback, .ctx = context, .st = SIFT_STATUS_OK, .err = err};
	bool hit = false;

	if (node == NULL)
	{
		*out = 0;
		return SIFT_STATUS_OK;
	}
	if (!unlikely(InterruptPending) && sift_expr_visit_children(node, false, (bool (*) (Node *, void *)) ap_cb_walk, &cb, &hit))
	{
		*out = hit;
		return cb.st;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = expression_tree_walker(node, ap_cb_walk, &cb);
		st = cb.st;
	}
	SIFT_HOST_CATCH();
	return st;
}
AP_PG_CALL(sift_ap_mutate_expr, (Node *node, ApMutate callback, void *context, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {.mutate = callback, .ctx = context, .st = SIFT_STATUS_OK, .err = err};
	*out = (Node *) expression_tree_mutator(node, ap_cb_mut, &cb); st = cb.st)
AP_PG_CALL(sift_ap_raw_walk_expr, (Node *node, void *context, uint64 *out, SiftErrBuf *err), *out = expression_tree_walker(node, ap_j_expr_walk, context))
AP_PG_CALL(sift_ap_mutate_query_buffer, (Query *node, uint64 *buffer, size_t capacity, bool apply, int flags, uint64 *out, SiftErrBuf *err),
	ApTreeBuf tb = {buffer, 0, capacity, apply};
	Node *result = (Node *) query_tree_mutator(node, ap_mut_buf_cb, &tb, apply ? flags : flags & ~QTW_DONT_COPY_QUERY);
	*out = apply ? SIFT_U64_PTR(result) : tb.n)
AP_PG_CALL(sift_ap_walk_query, (Query *node, ApWalk callback, void *context, int flags, uint64 *out, SiftErrBuf *err),
	ApCbCtx cb = {.walk = callback, .ctx = context, .st = SIFT_STATUS_OK, .err = err};
	*out = query_tree_walker(node, ap_cb_walk, &cb, flags); st = cb.st)
AP_PG_CALL(sift_ap_mutate_query, (Query *node, ApMutate callback, void *context, int flags, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {.mutate = callback, .ctx = context, .st = SIFT_STATUS_OK, .err = err};
	*out = (Node *) query_tree_mutator(node, ap_cb_mut, &cb, flags); st = cb.st)
AP_PG_CALL(sift_ap_raw_walk_query, (Query *node, void *context, uint64 *out, SiftErrBuf *err), *out = query_tree_walker(node, ap_j_expr_walk, context, 0))
AP_PG_CALL(sift_ap_short_mutate, (Node *node, ApMutate callback, void *context, PlannerInfo *root, int *count, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {.mutate = callback, .ctx = context, .st = SIFT_STATUS_OK, .err = err};
	*out = sift_agg_short_mutator(node, (Node *(*) (Node *, void *)) ap_cb_mut, &cb, root, count); st = cb.st)
AP_PG_CALL(sift_ap_raw_mutate_expr, (Node *node, Node *(*callback)(Node *, void *), void *context, Node **out, SiftErrBuf *err), *out = expression_tree_mutator(node, callback, context))
AP_PG_CALL(sift_ap_make_var, (uint64 varno, int64 attno, uint64 type, int64 typmod, uint64 coll, uint64 level, void **out, SiftErrBuf *err),
	*out = (void *) makeVar((Index) varno, (AttrNumber) attno, (Oid) type, (int32) typmod, (Oid) coll, (Index) level))
AP_PG_CALL(sift_ap_make_op,
		   (uint64 op, uint64 type, uint64 returns_set, void *left, void *right, uint64 coll, uint64 input_coll, int64 resolve, void **out, SiftErrBuf *err),
		   OpExpr *oe = (OpExpr *) make_opclause((Oid) op, (Oid) type, returns_set != 0, (Expr *) left,
												 (Expr *) right, (Oid) coll, (Oid) input_coll);
		   if (resolve != 0) set_opfuncid(oe); *out = oe)
AP_PG_CALL(sift_ap_bool_const, (uint64 value, uint64 is_null, void **out, SiftErrBuf *err), *out = (void *) makeBoolConst(value != 0, is_null != 0))
AP_PG_CALL(sift_ap_null_const, (uint64 type, int64 typmod, uint64 coll, void **out, SiftErrBuf *err), *out = (void *) makeNullConst((Oid) type, (int32) typmod, (Oid) coll))
AP_PG_CALL(sift_ap_var_from_entry, (uint64 varno, void *entry, void **out, SiftErrBuf *err), *out = (void *) makeVarFromTargetEntry((Index) varno, (TargetEntry *) entry))
AP_PG_CALL(sift_ap_from_expr, (void *from_list, void *quals, void **out, SiftErrBuf *err), *out = (void *) makeFromExpr((List *) from_list, (Node *) quals))
AP_PG_CALL(sift_ap_make_string, (void *value, uint64 duplicate, void **out, SiftErrBuf *err),
	*out = (void *) makeString(duplicate != 0 ? pstrdup((const char *) value) : (char *) value))
AP_PG_CALL(sift_ap_make_integer, (int64 value, void **out, SiftErrBuf *err), *out = (void *) makeInteger((int) value))
AP_PG_CALL(sift_ap_make_alias, (void *name, uint64 duplicate, void *columns, void **out, SiftErrBuf *err),
	*out = (void *) makeAlias(duplicate != 0 ? pstrdup((const char *) name) : (char *) name, (List *) columns))
AP_PG_CALL(sift_ap_grouping_set, (int64 kind, void *content, int64 location, void **out, SiftErrBuf *err), *out = (void *) makeGroupingSet((GroupingSetKind) kind, (List *) content, (int) location))
AP_PG_CALL(sift_ap_copy_entry, (void *entry, void **out, SiftErrBuf *err), *out = (void *) flatCopyTargetEntry((TargetEntry *) entry))
static char * ap_fmt_one(const char *fmt, const char *sarg, int iarg, bool is_str) {
	StringInfoData buf;
	const char *p = strstr(fmt, is_str ? "%s" : "%d");
	initStringInfo(&buf);
	if (p == NULL) {
		appendStringInfoString(&buf, fmt);
		return buf.data;
	}
	appendBinaryStringInfo(&buf, fmt, (int) (p - fmt));
	if (is_str)
		appendStringInfoString(&buf, sarg ? sarg : "");
	else
		appendStringInfo(&buf, "%d", iarg);
	appendStringInfoString(&buf, p + 2);
	return buf.data;
}
AP_PG_CALL(sift_ap_quote_name, (const char *name, char **out, SiftErrBuf *err), *out = (char *) quote_identifier(name))
AP_PG_CALL(sift_ap_format_string, (const char *fmt, const char *value, char **out, SiftErrBuf *err), *out = ap_fmt_one(fmt, value, 0, true))
AP_PG_CALL(sift_ap_report_error, (int code, const char *msg, SiftErrBuf *err), ereport(ERROR, (errcode(code), errmsg("%s", msg))))
void * sift_du_counters(void) {
#ifdef SIFT_TESTING
	return &sift_du_stats;
#else
	return NULL;
#endif
}
int sift_active_simd(void) { return sift_cpu.active; }
uint32 sift_distinct_varlena(Datum d, bool trim, void **data, void **copy) {
	struct varlena *v = PG_DETOAST_DATUM_PACKED(d);
	int			len = VARSIZE_ANY_EXHDR(v);
	*data = VARDATA_ANY(v);
	*copy = (Pointer) v != DatumGetPointer(d) ? v : NULL;
	return trim ? bpchartruelen(*data, len) : len;
}
void * sift_distinct_wire(Datum d, void **data, uint32 *len) {
	bytea	   *wire = DatumGetByteaP(DirectFunctionCall1(numeric_send, d));
	memset(VARDATA(wire) + 6, 0, sizeof(uint16));
	*data = VARDATA(wire);
	*len = VARSIZE(wire) - VARHDRSZ;
	return wire;
}
int sift_distinct_decimal(Datum d, char **text) {
	Numeric		num = DatumGetNumeric(d);
	if (numeric_is_nan(num))
		return 1;
	if (numeric_is_inf(num))
		return DatumGetBool(DirectFunctionCall2(numeric_lt, d, NumericGetDatum(int64_to_numeric(0)))) ? 3 : 2;
	*text = DatumGetCString(DirectFunctionCall1(numeric_out, d));
	return 0;
}
void sift_tourn_note_frontier(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_frontier, tourn_page_frontier_visits, count));
}
void sift_tourn_note_push(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_execute, tourn_push_visits, count));
}
void sift_tourn_note_tokens(uint64 count)
{
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), count);
}
void sift_tourn_note_add(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_winners, win_add_visits, count));
}
void sift_tourn_note_winners(uint64 count)
{
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), count);
}
void sift_tourn_note_finish(uint64 tokens, uint64 winners) {
	sift_tourn_note_tokens(tokens);
	sift_tourn_note_winners(winners);
	sift_progress_pass(SIFT_PHASE_agg_topn_f2_expand);
}
bool sift_ordered_eligible(const Aggref *ar) {
	if (ar->aggkind == AGGKIND_HYPOTHETICAL) {
		if (list_length(ar->aggorder) != list_length(ar->args))
			return false;
	} else if (ar->aggkind != AGGKIND_ORDERED_SET || list_length(ar->aggorder) != 1 || list_length(ar->args) != 1)
		return false;
	foreach_node(SortGroupClause, sc, ar->aggorder)
		if (!OidIsValid(sc->sortop))
			return false;
	return true;
}
bool sift_ordered_hypothetical(const AggGenAgg *agg) { return agg->hyp; }

static uint64 ile_make_expression(uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 arg7, uint64 arg8, uint64 *o) {
	if (arg1 <= 4)
		return arg1 == 0 ? U(XMK(CaseExpr, .casetype = (Oid)arg4, .casecollid = (Oid)arg5,
								 .args = list_make1(XMK(CaseWhen, .expr = P(Expr, arg2), .result = P(Expr, arg3), .location = -1)),
								 .defresult = P(Expr, arg6), .location = -1))
			   : arg1 == 1
				   ? U(XMK(NullTest, .arg = P(Expr, arg2), .nulltesttype = IS_NULL, .argisrow = false))
			   : arg1 == 2 ? U(MK(RangeTblEntry, .rtekind = RTE_SUBQUERY, .subquery = P(Query, arg2),
								  .lateral = arg3 != 0, .eref = makeAlias(P(const char, arg4), P(List, arg5)),
								  .inFromCl = true))
			   : arg1 == 3
				   ? p2(o,
						U(MK(WindowClause, .partitionClause = P(List, arg2), .orderClause = P(List, arg3), .frameOptions = FRAMEOPTION_DEFAULTS, .winref = 1)),
						U(XMK(WindowFunc, .winfnoid = F_ROW_NUMBER, .wintype = INT8OID, .winref = 1,
							  .location = -1)))
				   : (expand_planner_arrays(P(PlannerInfo, arg2), 1),
					  (P(PlannerInfo, arg2)->parse->rtable = lappend(P(PlannerInfo, arg2)->parse->rtable, P(RangeTblEntry, arg3))),
					  (P(PlannerInfo, arg2) ->simple_rte_array[list_length(P(PlannerInfo, arg2)->parse->rtable)] = P(RangeTblEntry, arg3)),
					  (uint64)list_length(P(PlannerInfo, arg2)->parse->rtable));
	if (arg1 == 5) {
		const RangeTblEntry *og = P(const RangeTblEntry, arg2);
		RangeTblEntry *cp = ile_nd(sizeof(*cp), og);
		cp->eref = copyObject(og->eref);
		if (arg3 != 0)
			*cp = (RangeTblEntry){.type = T_RangeTblEntry,
								  .rtekind = og->rtekind,
								  .eref = cp->eref,
								  .lateral = true,
								  .functions = P(List, arg4),
								  .funcordinality = og->funcordinality,
								  .inFromCl = og->inFromCl,
								  .coltypes = og->coltypes,
								  .coltypmods = og->coltypmods,
								  .colcollations = og->colcollations};
		else if (arg4 != 0)
			*cp = (RangeTblEntry){.type = T_RangeTblEntry,
								  .rtekind = RTE_RESULT,
								  .eref = makeAlias(og->eref->aliasname, NIL),
								  .inFromCl = true};
		return U(cp);
	}
	if (arg1 == 6) {
		RelOptInfo *dim = arg2 != 0 ? ile_nd(sizeof(*dim), P(const RelOptInfo, arg2)) : makeNode(RelOptInfo);
		dim->reloptkind = RELOPT_BASEREL, dim->relid = (Index)arg3,
		dim->relids = bms_make_singleton((int)arg3), dim->rtekind = (RTEKind)arg4,
		dim->reltarget = P(PathTarget, arg5), dim->subroot = P(PlannerInfo, arg6),
		dim->lateral_relids = P(Bitmapset, arg7);
		dim->lateral_vars = dim->subplan_params = dim->baserestrictinfo = dim->joininfo = dim->pathlist =
			dim->partial_pathlist = NIL;
		if (arg8 != 0)
			dim->rows = P(const RelOptInfo, arg8)->rows, dim->tuples = P(const RelOptInfo, arg8)->tuples,
			dim->cheapest_total_path = P(const RelOptInfo, arg8)->cheapest_total_path;
		return U(dim);
	}
	if (arg1 == 7) {
		RelOptInfo *dim = P(RelOptInfo, arg2);
		Path *sub = P(Path, arg3);
		SubqueryScanPath *sp =
			ile_nd(sizeof(*sp), &(SubqueryScanPath){.path.type = T_SubqueryScanPath,
													.path.pathtype = T_SubqueryScan,
													.path.parent = dim,
													.path.pathtarget = dim->reltarget,
													.path.parallel_safe = sub->parallel_safe,
													.path.rows = sub->rows,
													.path.startup_cost = sub->startup_cost,
													.path.total_cost = U64F(arg4),
													.subpath = sub});
		return (dim->rows = sub->rows), (dim->pathlist = dim->cheapest_parameterized_paths = list_make1(sp)),
			   (dim->cheapest_startup_path = dim->cheapest_total_path = (Path *)sp), U(sp);
	}
	if (arg1 == 8) {
		RestrictInfo *c = ile_nd(sizeof(*c), P(const RestrictInfo, arg2));
		return (c->clause = P(Expr, arg3)), U(c);
	}
	return arg1 == 9 ? ((P(RelOptInfo, arg2)->baserestrictinfo =
							 lappend(P(RelOptInfo, arg2)->baserestrictinfo, P(void, arg3))),
						0)
					 : ((P(RestrictInfo, arg2)->is_pushed_down = arg3 != 0),
						(P(RestrictInfo, arg2)->pseudoconstant = arg4 != 0), 0);
}

SiftStatus sift_ile_partition(void *arg0, uint64 arg1, uint64 *out) {
	out[0] = ((arg1 == 0   ? U(P(const PartitionPruneInfo, arg0)->prune_infos)
			   : arg1 == 1 ? p2(out, U(P(const PartitionedRelPruneInfo, arg0)->initial_pruning_steps),
								U(P(const PartitionedRelPruneInfo, arg0)->exec_pruning_steps))
						   : U(P(const PartitionPruneStepOp, arg0)->exprs)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_copy_index(uint64 arg0, uint64 arg2, uint64 arg3, void *arg4, uint64 arg5, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			if (arg2 == 3) {
				RelOptInfo *rel = ile_nd(sizeof(*rel), P(const RelOptInfo, arg0));
				rel->pathlist = rel->ppilist = rel->partial_pathlist = rel->cheapest_parameterized_paths =
					rel->indexlist = NIL;
				rel->cheapest_startup_path = rel->cheapest_total_path = NULL;
				rel->baserestrictinfo = list_concat(list_copy(rel->baserestrictinfo), P(List, arg3));
				foreach_ptr (IndexOptInfo, ix, P(const RelOptInfo, arg0)->indexlist) {
					IndexOptInfo *o = ile_nd(sizeof(*o), ix);
					o->rel = rel, rel->indexlist = lappend(rel->indexlist, o);
				} {
					out[0] = (set_baserel_size_estimates(P(PlannerInfo, arg4), rel),
							  check_index_predicates(P(PlannerInfo, arg4), rel), U(rel));
					goto done;
				}
			}
			if (arg2 == 4) {
				RelOptInfo *rr = ile_nd(sizeof(*rr), P(const IndexOptInfo, arg0)->rel);
				IndexOptInfo *ri = ile_nd(sizeof(*ri), P(const IndexOptInfo, arg0));
				IndexClause *ic = MK(IndexClause, .rinfo = P(RestrictInfo, arg3),
									 .indexquals = list_make1(P(RestrictInfo, arg3)));
				ri->rel = rr,
				ri->indrestrictinfo = lappend(list_copy(ri->indrestrictinfo), P(RestrictInfo, arg3)),
				rr->baserestrictinfo = lappend(list_copy(rr->baserestrictinfo), P(RestrictInfo, arg3)),
				rr->rows = clamp_row_est(Min(rr->rows, U64F(arg5)));
				{
					out[0] = (p2(out,
								 U(create_index_path(P(PlannerInfo, arg4), ri, list_make1(ic), NIL, NIL, NIL, ForwardScanDirection, false, NULL, 1.0, false)),
								 F64U(rr->baserestrictcost.per_tuple)));
					goto done;
				}
			}
			if (arg2 == 1) {
				OpExpr *c = ile_nd(sizeof(*c), P(const OpExpr, arg0));
				{
					out[0] = ((c->args = P(List, arg3)), U(c));
					goto done;
				}
			}
			ScalarArrayOpExpr *sa = arg2 == 0 && arg0 != 0
										? ile_nd(sizeof(*sa), P(const ScalarArrayOpExpr, arg0))
										: XMK(ScalarArrayOpExpr, .opno = (Oid)arg0,
											  .opfuncid = arg2 == 2 ? get_opcode((Oid)arg0) : InvalidOid,
											  .useOr = true, .inputcollid = (Oid)arg3, .location = -1);
			{
				out[0] = ((sa->args = P(List, (arg2 == 2 ? U(arg4) : U(arg3)))), U(sa));
				goto done;
			}
		}
	done:
		(void)0;
	); }
SiftStatus sift_ile_state(void *arg0, uint64 arg1, uint64 arg2, void *arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((
			arg1 == 3
				? (IsA(P(const PlanState, arg0)->plan, IndexScan)
					   ? p2(out,
							U(list_concat_copy( ((const IndexScan *)P(const PlanState, arg0)->plan)->indexqualorig, P(const PlanState, arg0)->plan->qual)),
							U(RelationGetIndexPredicate(
								((const IndexScanState *)P(const PlanState, arg0))->iss_RelationDesc)))
					   : p2(out,
							U(list_concat(
								list_concat_copy( ((const IndexOnlyScan *)P(const PlanState, arg0)->plan)->indexqual, ((const IndexOnlyScan *)P(const PlanState, arg0)->plan)->recheckqual),
								list_concat_copy(
									((const IndexOnlyScan *)P(const PlanState, arg0)->plan)->indexorderby,
									P(const PlanState, arg0)->plan->qual))),
							U(RelationGetIndexPredicate(
								((const IndexOnlyScanState *)P(const PlanState, arg0))->ioss_RelationDesc))))
			: arg1 == 5 ? ((P(Plan, arg0)->qual = lappend(P(Plan, arg0)->qual, P(void, arg2))), 0)
			: arg1 == 0 ? p4(out, U(P(const Plan, arg0)->targetlist), U(P(const Plan, arg0)->lefttree),
							 U(P(const Plan, arg0)->righttree), U(P(const Plan, arg0)->qual))
			: arg1 == 1 ? (IsA(P(const Plan, arg0), SubqueryScan) ? U(P(const SubqueryScan, arg0)->subplan)
						   : IsA(P(const Plan, arg0), Append)	  ? U(P(const Append, arg0)->appendplans)
																  : (uint64)P(const Join, arg0)->jointype)
			: arg1 == 2 ? p2(out, U(P(const PlanState, arg0)->plan), U(P(const PlanState, arg0)->chgParam))
			: arg1 == 4 ? p2(out, U(&P(CustomScanState, arg0)->ss.ps), U(P(CustomScanState, arg0)->custom_ps))
			: arg1 == 6 ? p2(out, U(P(const FieldSelect, arg0)->arg),
							 (uint64)(int64)P(const FieldSelect, arg0)->fieldnum)
			: arg1 == 7 ? U(P(const NullIfExpr, arg0)->args)
						: U(makeTargetEntry(P(Expr, arg0), (AttrNumber)arg2,
											arg3 != 0 ? pstrdup(P(const char, arg3)) : NULL, arg4 != 0))));
	); }
SiftStatus sift_ile_make(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, void *arg6, uint64 arg7, void *arg8, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			(arg0 == 0
				 ? ((arg2 != 0 ? (P(Var, arg1)->varno = P(Var, arg1)->varnosyn = (Index)arg3) : 0),
					(arg4 != 0 ? (P(Var, arg1)->varattno = P(Var, arg1)->varattnosyn = (AttrNumber)arg5) : 0),
					(arg6 != 0 ? (P(Var, arg1)->varlevelsup = (Index)arg7) : 0),
					(P(Var, arg1)->varnullingrels = NULL), 0)
			 : arg0 == 4 ? (arg2 == 5	? ((P(RangeTblEntry, arg1)->rtekind = RTE_SUBQUERY),
										   (P(RangeTblEntry, arg1)->relid = InvalidOid),
										   (P(RangeTblEntry, arg1)->perminfoindex = 0),
										   (P(RangeTblEntry, arg1)->subquery = NULL),
										   (P(RangeTblEntry, arg1)->lateral = false), 0)
							: arg2 == 0 ? ((P(RangeTblEntry, arg1)->ctelevelsup += (Index)arg3), 0)
							: arg2 == 1 ? ((P(RangeTblEntry, arg1)->securityQuals = NIL), 0)
							: arg2 == 2 ? ((P(RangeTblEntry, arg1)->functions = P(List, arg3)), 0)
							: arg2 == 3 ? ((P(RangeTblEntry, arg1)->perminfoindex = (Index)arg3), 0)
							: arg2 == 4 ? ((P(RangeTblEntry, arg1)->inFromCl = arg3 != 0), 0)
							: arg2 == 6 ? U(P(RangeTblEntry, arg1)->joinaliasvars)
										: U(P(RangeTblEntry, arg1)->eref))
			 : arg0 == 6 ? (arg2 == 0	 ? ((P(Query, arg1)->rtable = P(List, arg3)), 0)
							: arg2 == 1	 ? ((P(Query, arg1)->rteperminfos = P(List, arg3)), 0)
							: arg2 == 2	 ? ((P(Query, arg1)->jointree = P(FromExpr, arg3)), 0)
							: arg2 == 3	 ? ((P(Query, arg1)->targetList = P(List, arg3)), 0)
							: arg2 == 4	 ? ((P(Query, arg1)->sortClause = P(List, arg3)), 0)
							: arg2 == 5	 ? ((P(Query, arg1)->distinctClause = P(List, arg3)), 0)
							: arg2 == 6	 ? ((P(Query, arg1)->groupClause = P(List, arg3)), 0)
							: arg2 == 7	 ? ((P(Query, arg1)->hasDistinctOn = arg3 != 0), 0)
							: arg2 == 8	 ? ((P(Query, arg1)->limitCount = P(Node, arg3)), 0)
							: arg2 == 9	 ? ((P(Query, arg1)->limitOffset = P(Node, arg3)), 0)
							: arg2 == 10 ? ((P(Query, arg1)->jointree->quals = P(Node, arg3)), 0)
										 : ((P(Query, arg1)->windowClause = P(List, arg3)),
											(P(Query, arg1)->hasWindowFuncs = arg4 != 0), 0))
			 : arg0 == 8 ? ile_make_expression(arg1, arg2, arg3, arg4, arg5, U(arg6), arg7, U(arg8), out)
			 : arg0 == 1
				 ? p3(out, P(const PlaceHolderVar, arg1)->phnullingrels == NULL,
					  P(const PlaceHolderVar, arg1)->phlevelsup, U(P(const PlaceHolderVar, arg1)->phexpr))
			 : arg0 == 3  ? p3(out, (uint64)P(const IndexClause, arg1)->indexcol,
							   P(const IndexClause, arg1)->lossy, U(P(const IndexClause, arg1)->indexquals))
			 : arg0 == 5  ? (uint64)(int64)(arg2 != 0 ? (P(FuncExpr, arg1)->location = -1)
													  : P(FuncExpr, arg1)->location)
			 : arg0 == 7  ? (arg2 == 0	 ? ((P(TargetEntry, arg1)->expr = P(Expr, arg3)), 0)
							 : arg2 == 1 ? ((P(TargetEntry, arg1)->resno = (AttrNumber)arg3), 0)
										 : U(P(TargetEntry, arg1)->resname))
			 : arg0 == 9  ? p6(out, (uint64)P(const SpecialJoinInfo, arg1)->jointype,
							   U(P(const SpecialJoinInfo, arg1)->syn_righthand),
							   U(P(const SpecialJoinInfo, arg1)->min_righthand),
							   U(P(const SpecialJoinInfo, arg1)->min_lefthand),
							   P(const SpecialJoinInfo, arg1)->ojrelid,
							   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_above_l) &&
								   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_above_r) &&
								   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_below_l) &&
								   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_below_r))
			 : arg0 == 10 ? p4(out, P(const EquivalenceClass, arg1)->ec_broken,
							   U(P(const EquivalenceClass, arg1)->ec_opfamilies),
							   sift_agg_ec_equates(P(const EquivalenceClass, arg1)),
							   U(P(const EquivalenceClass, arg1)->ec_members))
			 : arg0 == 11 ? p6(out, U(P(const PlannerInfo, arg1)->outer_join_rels),
							   U(P(const PlannerInfo, arg1)->placeholder_list),
							   U(P(const PlannerInfo, arg1)->processed_tlist),
							   U(P(const PlannerInfo, arg1)->join_info_list),
							   U(P(const PlannerInfo, arg1)->upper_targets[UPPERREL_FINAL]),
							   U(P(const PlannerInfo, arg1)->simple_rel_array != NULL &&
										 P(const PlannerInfo, arg1)->simple_rel_array_size > 1
									 ? P(const PlannerInfo, arg1)->simple_rel_array[1]
									 : NULL))
			 : arg0 == 12 ? p3(out, U(P(const IndexOptInfo, arg1)->sortopfamily),
							   U(P(const IndexOptInfo, arg1)->reverse_sort),
							   U(P(const IndexOptInfo, arg1)->nulls_first))
			 : arg0 == 13 ? p4(out, U(P(const RestrictInfo, arg1)->clause),
							   U(P(const RestrictInfo, arg1)->required_relids),
							   P(const RestrictInfo, arg1)->pseudoconstant,
							   (uint64)P(const RestrictInfo, arg1)->has_clone |
								   ((uint64)P(const RestrictInfo, arg1)->is_clone << 1) |
								   ((uint64)P(const RestrictInfo, arg1)->is_pushed_down << 2))
						  : p2(out, (uint64)P(const BooleanTest, arg1)->booltesttype,
							   U(P(const BooleanTest, arg1)->arg)));
	); }
SiftStatus sift_ile_superset(uint64 arg0, const Bitmapset *arg1, void *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(((SiftAggLatSupersetFn)(uintptr_t)arg0)(arg1, arg2)))); }
SiftStatus sift_ile_having(const GroupPathExtraData *arg0, uint64 *out) {
	out[0] = (U(arg0->havingQual));
	return SIFT_STATUS_OK;
}
