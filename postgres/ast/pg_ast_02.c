#include "postgres.h"
#include "access/attmap.h"
#include "access/transam.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_index.h"
#include "catalog/pg_proc.h"
#include "optimizer/appendinfo.h"
#include "optimizer/pathnode.h"
#include "optimizer/prep.h"
#include "optimizer/restrictinfo.h"
#include "parser/parse_coerce.h"
#include "parser/parse_relation.h"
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

static inline List * func_args(Node *n) { return IsA(n, FuncExpr) ? ((FuncExpr *) n)->args : IsA(n, OpExpr) ? ((OpExpr *) n)->args : NIL; }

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
	void	   *cb;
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
								((uint64) sift_enable_scan << 5) | ((uint64) SIFT_JSON_NULL_CAST_RAISES << 6) |
								((uint64) (sift_planner_epoch & 0xFFFFFFFFULL) << 32),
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
void sift_ap_set_without_agg(bool value) { sift_planning_without_sift_agg = value; }
void sift_ap_set_explain_refusals(bool value) { sift_explain_refusals = value; }
void sift_ap_set_hashjoin(bool value) { enable_hashjoin = value; }
void sift_ap_count_specs(void) { SIFT_PLAN_COUNT(specs); }
void sift_ap_count_legs(void) { SIFT_PLAN_COUNT(legs); }
SiftStatus sift_ap_parent_members(const EquivalenceClass *ec, uint64 *out, SiftErrBuf *err) {
#if PG_VERSION_NUM < 180000
	SiftStatus st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
 {
  *out = SIFT_U64_PTR(sift_ec_parent_members(ec));
 }
	SIFT_HOST_CATCH();
	return st;
#else
	*out = SIFT_U64_PTR(ec->ec_members);
	return SIFT_STATUS_OK;
#endif
}
uint64 sift_ap_rel_flags(const RelOptInfo *p) { return ((uint64) IS_DUMMY_REL((RelOptInfo *) p) | ((uint64) IS_SIMPLE_REL((const RelOptInfo *) p) << 1)); }
uint64 sift_ap_row_kind(const RowCompareExpr *p) { return ROWCMP_KIND(p); }
uint64 sift_ap_float_value(Float *p) { return ap_f64_u64(floatVal(p)); }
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
ApStoreFeatures sift_ap_features(const SiftStoreOps *p) {
	const SiftStoreOps *ops = p;
	const SiftZoneOps *z = ops ? ops->zone : NULL;
		const SiftOrderOps *o = ops ? ops->order : NULL;
		const SiftJsonbOps *j = ops ? ops->jsonb : NULL;
		const SiftScopeOps *sc = ops ? ops->scope : NULL;

		return (ApStoreFeatures){
			z ? ((uint64) z->table_text | ((uint64) z->table_star << 1) | ((uint64) z->table_json << 2) |
				 ((uint64) (uint32) z->batch_cols << 32))
			  : 0,
			o ? ((uint64) o->rows_serves | ((uint64) (o->scan_rows != NULL) << 8) |
				 ((uint64) (o->walk_rows != NULL) << 9) | ((uint64) (o->lead_att != NULL) << 10))
			  : 0,
			j ? ((uint64) j->exact_values | ((uint64) j->doc_presence << 1) | ((uint64) j->int_casts << 2) |
				 ((uint64) j->unnest_raise_rows << 3) | ((uint64) (j->unnest_par != NULL) << 4) |
				 ((uint64) j->unnest_keys << 5) | ((uint64) j->array_length << 6) |
				 ((uint64) (j->paths_exact != NULL) << 7) | ((uint64) (j->path_declared != NULL) << 8) |
				 ((uint64) j->table_elems << 9) | ((uint64) j->row_quals << 10) | ((uint64) j->streams << 11) |
				 ((uint64) j->where_flags << 12) | ((uint64) (j->float8_paths_bounded != NULL) << 13) |
				 ((uint64) (j->key_leaf != NULL) << 14))
			  : 0,
			(ops && ops->par != NULL ? 1ULL : 0ULL) | (sc && sc->topk_paths ? 2ULL : 0ULL) |
				(ops && ops->cached_open != NULL ? 4ULL : 0ULL) | (sc != NULL ? 8ULL : 0ULL)};
}
ApInterval sift_ap_interval(const Const *p) {
	const Interval *iv = DatumGetIntervalP(p->constvalue);
	return (ApInterval) {INTERVAL_NOT_FINITE(iv), (uint64) (int64) iv->month, (uint64) (int64) iv->day, (uint64) iv->time};
}
uint64 sift_ap_source(const SiftAggRelSource *p, int64 idx) { return SIFT_U64_PTR(&p[idx]); }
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

uint64
sift_ap_method_flags(const CustomScan *p)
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
static int ap_path_cost_cmp(const ListCell *a, const ListCell *b) { return compare_path_costs((Path *) lfirst(a), (Path *) lfirst(b), TOTAL_COST); }
static bool ap_collect_child_cb(Node *n, List **out) {
	if (n != NULL)
		*out = lappend(*out, n);
	return false;
}
static Node * ap_collect_mut_cb(Node *n, List **out) {
	*out = lappend(*out, n);
	return n;
}
static Node * ap_mut_buf_cb(Node *n, ApTreeBuf *m) {
	if (m->apply)
		return m->n < m->cap ? (Node *) (uintptr_t) m->buf[m->n++] : n;
	if (m->n < m->cap)
		m->buf[m->n] = SIFT_U64_PTR(n);
	m->n++;
	return n;
}
static Node * ap_cb_mut(Node *n, ApCbCtx *mc) { return mc->st != SIFT_STATUS_OK ? n : (Node *) ((void *(*) (void *, void *, SiftStatus *, SiftErrBuf *)) mc->cb)(n, mc->ctx, &mc->st, mc->err); }
static bool ap_cb_walk(Node *n, ApCbCtx *wc) { return wc->st != SIFT_STATUS_OK ? true : ((bool (*) (void *, void *, SiftStatus *, SiftErrBuf *)) wc->cb)(n, wc->ctx, &wc->st, wc->err); }
static bool ap_leader_only_fn(Oid fid, void *ctx pg_attribute_unused()) { return func_parallel(fid) != PROPARALLEL_SAFE; }

static void *
ap_make_or_copy(uint32 k, const void *src)
{
	static const Size sz[] = {
		0, sizeof(Query), sizeof(RangeTblEntry), sizeof(RangeTblRef), sizeof(FromExpr), sizeof(JoinExpr),
		sizeof(CommonTableExpr), sizeof(SortGroupClause), sizeof(Param), sizeof(NullTest), sizeof(BooleanTest),
		sizeof(CaseExpr), sizeof(CaseWhen), sizeof(CoalesceExpr), sizeof(BoolExpr), sizeof(RowCompareExpr),
		sizeof(JsonExpr), sizeof(JsonBehavior), sizeof(ScalarArrayOpExpr), sizeof(SubLink), sizeof(Aggref),
		sizeof(CustomPath), sizeof(CustomScan), sizeof(WindowAggPath), sizeof(SubqueryScanPath),
		sizeof(IndexOptInfo), sizeof(RelOptInfo), sizeof(AggPath), sizeof(GroupPath), sizeof(GroupingSetsPath),
		sizeof(ProjectionPath), sizeof(PathTarget), sizeof(SetOperationStmt), sizeof(CaseTestExpr),
		sizeof(CoerceViaIO), sizeof(PlannerInfo), sizeof(RelabelType), sizeof(RestrictInfo), sizeof(GroupingFunc), sizeof(PlannerGlobal), sizeof(JoinDomain), sizeof(AggState)
	};
	static const NodeTag tg[] = {
		0, T_Query, T_RangeTblEntry, T_RangeTblRef, T_FromExpr, T_JoinExpr,
		T_CommonTableExpr, T_SortGroupClause, T_Param, T_NullTest, T_BooleanTest,
		T_CaseExpr, T_CaseWhen, T_CoalesceExpr, T_BoolExpr, T_RowCompareExpr,
		T_JsonExpr, T_JsonBehavior, T_ScalarArrayOpExpr, T_SubLink, T_Aggref,
		T_CustomPath, T_CustomScan, T_WindowAggPath, T_SubqueryScanPath,
		T_IndexOptInfo, T_RelOptInfo, T_AggPath, T_GroupPath, T_GroupingSetsPath,
		T_ProjectionPath, T_PathTarget, T_SetOperationStmt, T_CaseTestExpr,
		T_CoerceViaIO, T_PlannerInfo, T_RelabelType, T_RestrictInfo, T_GroupingFunc, T_PlannerGlobal, T_JoinDomain, T_AggState
	};
	void	   *dst;

	if (k == 0 || k >= lengthof(sz))
		return src ? copyObjectImpl(src) : NULL;
	if (src != NULL)
		return memcpy(palloc(sz[k]), src, sz[k]);
	dst = palloc0(sz[k]);
	((Node *) dst)->type = tg[k];
	return dst;
}

AP_PG_CALL(sift_ap_make_or_copy, (uint64 kind, const void *src, void **out, SiftErrBuf *err), *out = ap_make_or_copy((uint32) kind, src))
AP_PG_CALL(sift_ap_prepend, (List *list, void *item, List **out, SiftErrBuf *err), *out = lcons(item,list))
AP_PG_CALL(sift_ap_list1, (void *a, List **out, SiftErrBuf *err), *out = list_make1(a))
AP_PG_CALL(sift_ap_list2, (void *a, void *b, List **out, SiftErrBuf *err), *out = list_make2(a,b))
AP_PG_CALL(sift_ap_list3, (void *a, void *b, void *c, List **out, SiftErrBuf *err), *out = list_make3(a,b,c))
AP_PG_CALL(sift_ap_list4, (void *a, void *b, void *c, void *d, List **out, SiftErrBuf *err), *out = list_make4(a,b,c,d))
AP_PG_CALL(sift_ap_list5, (void *a, void *b, void *c, void *d, void *e, List **out, SiftErrBuf *err), *out = list_make5(a,b,c,d,e))
AP_PG_CALL(sift_ap_int_list, (int64 index, List **out, SiftErrBuf *err), *out = list_make1_int((int)index))
AP_PG_CALL(sift_ap_oid_list, (uint64 oid, List **out, SiftErrBuf *err), *out = list_make1_oid((Oid)oid))
AP_PG_CALL(sift_ap_copy_list, (List *list, List **out, SiftErrBuf *err), *out = list_copy(list))
AP_PG_CALL(sift_ap_copy_head, (List *list, int64 index, List **out, SiftErrBuf *err), *out = list_copy_head(list,(int)index))
AP_PG_CALL(sift_ap_copy_tail, (List *list, int64 index, List **out, SiftErrBuf *err), *out = list_copy_tail(list,(int)index))
AP_PG_CALL(sift_ap_concat, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_concat(list,other))
AP_PG_CALL(sift_ap_concat_copy, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_concat_copy(list,other))
AP_PG_CALL(sift_ap_concat_unique, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_concat_unique_ptr(list,other))
AP_PG_CALL(sift_ap_unique_ptr, (List *list, void *item, List **out, SiftErrBuf *err), *out = list_append_unique_ptr(list,item))
AP_PG_CALL(sift_ap_unique_oid, (List *list, uint64 oid, List **out, SiftErrBuf *err), *out = list_append_unique_oid(list,(Oid)oid))
AP_PG_CALL(sift_ap_insert, (List *list, int64 index, void *item, List **out, SiftErrBuf *err), *out = list_insert_nth(list,(int)index,item))
AP_PG_CALL(sift_ap_delete_ptr, (List *list, void *item, List **out, SiftErrBuf *err), *out = list_delete_ptr(list,item))
AP_PG_CALL(sift_ap_delete_last, (List *list, List **out, SiftErrBuf *err), *out = list_delete_last(list))
AP_PG_CALL(sift_ap_difference, (List *list, List *other, List **out, SiftErrBuf *err), *out = list_difference_ptr(list,other))
AP_PG_CALL(sift_ap_truncate, (List *list, int64 index, List **out, SiftErrBuf *err), *out = list_truncate(list,(int)index))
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
AP_PG_NULL_CALL(sift_ap_free_list, (List *list, List **out, SiftErrBuf *err), (list == NIL && (*out = NIL, true)), list_free(list); *out = list)
AP_PG_CALL(sift_ap_free_deep, (List *list, List **out, SiftErrBuf *err), *out = (list_free_deep(list), list))
AP_PG_CALL(sift_ap_sort_paths, (List *list, List **out, SiftErrBuf *err), *out = (list_sort(list,ap_path_cost_cmp), list))
AP_PG_CALL(sift_ap_append_unique, (List *list, void *item, List **out, SiftErrBuf *err), *out = list_append_unique(list,item))
AP_PG_CALL(sift_ap_bms_singleton, (int64 member, Bitmapset **out, SiftErrBuf *err), *out = bms_make_singleton((int)member))
AP_PG_CALL(sift_ap_bms_del_member, (Bitmapset *set, int64 member, Bitmapset **out, SiftErrBuf *err), *out = bms_del_member(set,(int)member))
AP_PG_CALL(sift_ap_bms_add_range, (Bitmapset *set, int64 member, int64 last, Bitmapset **out, SiftErrBuf *err), *out = bms_add_range(set,(int)member,(int)last))
AP_PG_CALL(sift_ap_bms_union, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_union(set,other))
AP_PG_CALL(sift_ap_bms_add_members, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_add_members(set,other))
AP_PG_CALL(sift_ap_bms_intersect, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_intersect(set,other))
AP_PG_CALL(sift_ap_bms_difference, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_difference(set,other))
AP_PG_CALL(sift_ap_bms_del_members, (Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err), *out = bms_del_members(set,other))
AP_PG_CALL(sift_ap_bms_copy, (Bitmapset *set, Bitmapset **out, SiftErrBuf *err), *out = bms_copy(set))
AP_PG_NULL_CALL(sift_ap_bms_free, (Bitmapset *set, Bitmapset **out, SiftErrBuf *err), (set == NULL && (*out = NULL, true)), bms_free(set); *out = set)
AP_PG_CALL(sift_ap_make_bitmap, (const uint64 *values, uint64 count, Bitmapset **out, SiftErrBuf *err), *out = NULL; for (uint64 k=0;k<count;k++) *out = bms_add_member(*out,(int)values[k]))
AP_PG_CALL(sift_ap_make_list, (const uint64 *values, uint64 count, List **out, SiftErrBuf *err), *out = NIL; for (uint64 k=0;k<count;k++) *out = lappend(*out,(void *)(uintptr_t)values[k]))
AP_PG_CALL(sift_ap_make_ints, (const uint64 *values, uint64 count, List **out, SiftErrBuf *err), *out = NIL; for (uint64 k=0;k<count;k++) *out = lappend_int(*out,(int)values[k]))
AP_PG_CALL(sift_ap_alloc, (uint64 bytes, void **out, SiftErrBuf *err), *out = palloc(bytes))
AP_PG_CALL(sift_ap_alloc_zero, (uint64 bytes, void **out, SiftErrBuf *err), *out = palloc0(bytes))
AP_PG_CALL(sift_ap_resize, (void *value, uint64 bytes, void **out, SiftErrBuf *err), *out = repalloc(value,bytes))
AP_PG_CALL(sift_ap_free, (void *value, void **out, SiftErrBuf *err), *out = (pfree(value),value))
AP_PG_CALL(sift_ap_duplicate, (const char *value, void **out, SiftErrBuf *err), *out = pstrdup(value))
AP_PG_CALL(sift_ap_duplicate_n, (const char *value, uint64 bytes, void **out, SiftErrBuf *err), *out = pnstrdup(value,bytes))
AP_PG_CALL(sift_ap_context_alloc, (MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextAlloc(cx,bytes))
AP_PG_CALL(sift_ap_context_zero, (MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextAllocZero(cx,bytes))
AP_PG_CALL(sift_ap_aligned,
		   (MemoryContext context, uint64 bytes, uint64 align, int64 flags, void **out, SiftErrBuf *err),
		   MemoryContext cx = context ? context : CurrentMemoryContext;
		   *out = MemoryContextAllocAligned(cx, bytes, align, (int) flags))
AP_PG_CALL(sift_ap_delete_context, (MemoryContext context, void **out, SiftErrBuf *err), *out = (MemoryContextDelete(context),context))
AP_PG_CALL(sift_ap_reset_context, (MemoryContext context, void **out, SiftErrBuf *err), *out = (MemoryContextReset(context),context))
AP_PG_CALL(sift_ap_create_context, (MemoryContext context, const char *label, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = sift_mem_allocset_create(cx,label))
AP_PG_CALL(sift_ap_own, (MemoryContext context, void *value, void *dropper, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = sift_rs_own(cx,value,(void (*)(void *))dropper))
AP_PG_CALL(sift_ap_drop_owned, (SiftRsOwned *owned, void **out, SiftErrBuf *err), *out = (sift_rs_owned_drop(owned),owned))
AP_PG_CALL(sift_ap_on_reset, (MemoryContext context, void *callback, void *arg, void **out, SiftErrBuf *err),
		   MemoryContext cx = context ? context : CurrentMemoryContext;
		   MemoryContextCallback *cb = MemoryContextAllocZero(cx, sizeof(*cb));
		   cb->func = (MemoryContextCallbackFunction) callback;
		   cb->arg = arg ? arg : cx;
		   MemoryContextRegisterResetCallback(cx, cb); *out = context)
AP_PG_CALL(sift_ap_huge_zero, (MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextAllocExtended(cx,bytes,MCXT_ALLOC_HUGE|MCXT_ALLOC_ZERO))
AP_PG_CALL(sift_ap_allocated, (MemoryContext context, uint64 recurse, uint64 *out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = MemoryContextMemAllocated(cx,recurse!=0))
AP_PG_CALL(sift_ap_small_context, (MemoryContext context, const char *label, void **out, SiftErrBuf *err), MemoryContext cx = context ? context : CurrentMemoryContext; *out = AllocSetContextCreateInternal(cx,label,ALLOCSET_SMALL_SIZES))

AP_PG_CALL(sift_ap_ast_equal, (Node *n, void *other, uint64 *out, SiftErrBuf *err), *out = (uint64) equal(n, other)) uint64 sift_ap_ast_is_and(Node *n) { return (uint64) is_andclause(n); }
uint64 sift_ap_ast_is_or(Node *n) { return (uint64) is_orclause(n); }
uint64 sift_ap_ast_is_not(Node *n) { return (uint64) is_notclause(n); }
AP_PG_NULL_CALL(sift_ap_ast_has_vars, (Node *n, uint64 *out, SiftErrBuf *err),
	((n == NULL || IsA(n, Const) || IsA(n, Param)) ? (*out = 0, true) : IsA(n, Var) ? (*out = 1, true) : false),
	*out = (uint64) contain_var_clause(n))
AP_PG_NULL_CALL(sift_ap_ast_vars_at_level, (Node *n, int64 index, uint64 *out, SiftErrBuf *err),
	((n == NULL || IsA(n, Const) || IsA(n, Param)) ? (*out = 0, true) : IsA(n, Var) ? (*out = (uint64) (((Var *) n)->varlevelsup == (Index) index), true) : false),
	*out = (uint64) contain_vars_of_level(n, (int) index))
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
AP_PG_LEAF0_CALL(sift_ap_ast_volatile, contain_volatile_functions(n))
AP_PG_LEAF0_CALL(sift_ap_ast_mutable, contain_mutable_functions(n))
AP_PG_LEAF0_CALL(sift_ap_ast_subplans, contain_subplans(n))
AP_PG_LEAF0_CALL(sift_ap_ast_agg, contain_agg_clause(n))
SiftStatus
sift_ap_ast_aggs_at_level(Node *n, int64 index, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;

	if (n == NULL || IsA(n, Var) || IsA(n, Const) || IsA(n, Param)) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = (uint64) contain_aggs_of_level(n, (int) index);
	}
	SIFT_HOST_CATCH();
	return st;
}
AP_PG_LEAF0_CALL(sift_ap_ast_window, contain_window_function(n))
AP_PG_LEAF0_CALL(sift_ap_ast_sublink, checkExprHasSubLink(n))
AP_PG_LEAF0_CALL(sift_ap_ast_returns_set, expression_returns_set(n))
AP_PG_LEAF0_CALL(sift_ap_ast_leaked_vars, contain_leaked_vars(n))
#undef AP_PG_LEAF0_CALL
uint64 sift_ap_ast_const_list(Node *n) {
	return (uint64) sift_const_list(n);
}
AP_PG_CALL(sift_ap_ast_implied, (Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err), *out = (uint64) predicate_implied_by((List *) n, (List *) other, first != 0))
AP_PG_CALL(sift_ap_ast_refuted, (Node *n, void *other, uint64 first, uint64 *out, SiftErrBuf *err), *out = (uint64) predicate_refuted_by((List *) n, (List *) other, first != 0))
AP_PG_CALL(sift_ap_ast_leader_only, (Node *n, uint64 *out, SiftErrBuf *err), *out = (uint64) check_functions_in_node(n, ap_leader_only_fn, NULL))
AP_PG_NULL_CALL(sift_ap_ast_copy, (Node *n, void **out, SiftErrBuf *err), (n == NULL && (*out = NULL, true)), *out = copyObject(n))
#undef AP_PG_NULL_CALL
AP_PG_CALL(sift_ap_ast_negate, (Node *n, void **out, SiftErrBuf *err), *out = (void *) negate_clause(n))
AP_PG_CALL(sift_ap_ast_eval_const, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) eval_const_expressions((PlannerInfo *) other, n))
AP_PG_CALL(sift_ap_ast_ands_implicit, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_ands_implicit((Expr *) n))
AP_PG_CALL(sift_ap_ast_ands_explicit, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_ands_explicit((List *) n))
AP_PG_CALL(sift_ap_ast_make_and, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_andclause((List *) n))
AP_PG_CALL(sift_ap_ast_make_or, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_orclause((List *) n))
AP_PG_CALL(sift_ap_ast_make_not, (Node *n, void **out, SiftErrBuf *err), *out = (void *) make_notclause((Expr *) n))
AP_PG_CALL(sift_ap_ast_change_vars, (Node *n, uint64 first, uint64 second, int64 index, SiftErrBuf *err), ChangeVarNodes(n, (Index) first, (Index) second, (int) index))
AP_PG_CALL(sift_ap_ast_increment_levels, (Node *n, int64 index, int64 level, SiftErrBuf *err), IncrementVarSublevelsUp(n, (int) index, (int) level))
AP_PG_CALL(sift_ap_ast_offset_vars, (Node *n, int64 index, int64 level, SiftErrBuf *err), OffsetVarNodes(n, (int) index, (int) level))
AP_PG_CALL(sift_ap_ast_fix_ops, (Node *n, SiftErrBuf *err), fix_opfuncids(n))
AP_PG_CALL(sift_ap_ast_set_op, (Node *n, SiftErrBuf *err), set_opfuncid((OpExpr *) n))
SiftStatus
sift_ap_ast_check_stack(SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	if (likely(!InterruptPending && !stack_is_too_deep()))
		return st;
	SIFT_HOST_TRY(err, st)
	{
		CHECK_FOR_INTERRUPTS();
		check_stack_depth();
	}
	SIFT_HOST_CATCH();
	return st;
}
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
void *
sift_ap_ast_not_arg(Node *n)
{
	return (void *) get_notclausearg((Expr *) n);
}
AP_PG_CALL(sift_ap_ast_strip_coercions, (Node *n, void **out, SiftErrBuf *err), *out = (void *) strip_implicit_coercions(n)) void * sift_ap_ast_strip_relabel(Node *n) { return (void *) sift_strip_relabel(n); }
AP_PG_CALL(sift_ap_ast_func_args, (Node *n, void **out, SiftErrBuf *err), *out = (void *) func_args(n))
AP_PG_CALL(sift_ap_ast_varnos, (Node *n, void *other, void **out, SiftErrBuf *err), *out = (void *) pull_varnos((PlannerInfo *) other, n))
AP_PG_CALL(sift_ap_ast_varnos_at_level, (Node *n, void *other, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_varnos_of_level((PlannerInfo *) other, n, (int) index))
AP_PG_CALL(sift_ap_ast_var_clause, (Node *n, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_var_clause(n, (int) index))
AP_PG_CALL(sift_ap_ast_vars_of_level, (Node *n, int64 index, void **out, SiftErrBuf *err), *out = (void *) pull_vars_of_level(n, (int) index))
AP_PG_CALL(sift_ap_ast_nonnullable, (Node *n, void **out, SiftErrBuf *err), *out = (void *) find_nonnullable_vars(n))
AP_PG_CALL(sift_ap_ast_jointree_relids, (Node *n, uint64 first, uint64 second, void **out, SiftErrBuf *err), *out = (void *) get_relids_in_jointree(n, first != 0, second != 0))
AP_PG_CALL(sift_ap_ast_add_nulling, (Node *n, void *other, void *parent, void **out, SiftErrBuf *err), *out = (void *) add_nulling_relids(n, (Relids) other, (Relids) parent))
void *
sift_ap_ast_tle_by_resno(Node *n, int64 index)
{
	return (void *) get_tle_by_resno((List *) n, (AttrNumber) index);
}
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

/* `ap_deep_walk_cb`, `sift_ap_deep_expr`, `sift_ap_deep_query` live in `agg_plan_pg_ast.c`. */

/* The mutator visits argument lists as single children and includes null fields. */
static bool ap_mut_fields(Node *node, ApTreeBuf *tb) {
	Node *child;

	switch (nodeTag(node)) {
		case T_List:
			foreach_ptr(Node, item, (List *) node)
				ap_mut_buf_cb(item, tb);
			return true;
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			child = (Node *) ((OpExpr *) node)->args;
			break;
		case T_FuncExpr:
			child = (Node *) ((FuncExpr *) node)->args;
			break;
		case T_BoolExpr:
			child = (Node *) ((BoolExpr *) node)->args;
			break;
		case T_ScalarArrayOpExpr:
			child = (Node *) ((ScalarArrayOpExpr *) node)->args;
			break;
		case T_TargetEntry:
			child = (Node *) ((TargetEntry *) node)->expr;
			break;
		case T_RelabelType:
			child = (Node *) ((RelabelType *) node)->arg;
			break;
		case T_NullTest:
			child = (Node *) ((NullTest *) node)->arg;
			break;
		case T_BooleanTest:
			child = (Node *) ((BooleanTest *) node)->arg;
			break;
		case T_CoerceViaIO:
			child = (Node *) ((CoerceViaIO *) node)->arg;
			break;
		case T_FieldSelect:
			child = (Node *) ((FieldSelect *) node)->arg;
			break;
		case T_CollateExpr:
			child = (Node *) ((CollateExpr *) node)->arg;
			break;
		case T_CoerceToDomain:
			child = (Node *) ((CoerceToDomain *) node)->arg;
			break;
		case T_PlaceHolderVar:
			child = (Node *) ((PlaceHolderVar *) node)->phexpr;
			break;
		case T_CoalesceExpr:
			child = (Node *) ((CoalesceExpr *) node)->args;
			break;
		case T_MinMaxExpr:
			child = (Node *) ((MinMaxExpr *) node)->args;
			break;
		case T_RowExpr:
			child = (Node *) ((RowExpr *) node)->args;
			break;
		case T_GroupingFunc:
			child = (Node *) ((GroupingFunc *) node)->args;
			break;
		case T_ArrayExpr:
			child = (Node *) ((ArrayExpr *) node)->elements;
			break;
		case T_CaseWhen:
			ap_mut_buf_cb((Node *) ((CaseWhen *) node)->expr, tb);
			ap_mut_buf_cb((Node *) ((CaseWhen *) node)->result, tb);
			return true;
		case T_CaseExpr:
			ap_mut_buf_cb((Node *) ((CaseExpr *) node)->arg, tb);
			ap_mut_buf_cb((Node *) ((CaseExpr *) node)->args, tb);
			ap_mut_buf_cb((Node *) ((CaseExpr *) node)->defresult, tb);
			return true;
		case T_FromExpr:
			ap_mut_buf_cb((Node *) ((FromExpr *) node)->fromlist, tb);
			ap_mut_buf_cb((Node *) ((FromExpr *) node)->quals, tb);
			return true;
		case T_JoinExpr:
			ap_mut_buf_cb((Node *) ((JoinExpr *) node)->larg, tb);
			ap_mut_buf_cb((Node *) ((JoinExpr *) node)->rarg, tb);
			ap_mut_buf_cb((Node *) ((JoinExpr *) node)->quals, tb);
			return true;
		case T_SubLink:
			ap_mut_buf_cb((Node *) ((SubLink *) node)->testexpr, tb);
			ap_mut_buf_cb((Node *) ((SubLink *) node)->subselect, tb);
			return true;
		case T_Var:
		case T_Const:
		case T_Param:
		case T_RangeTblRef:
		case T_SortGroupClause:
		case T_CaseTestExpr:
			return true;
		default:
			return false;
	}
	ap_mut_buf_cb(child, tb);
	return true;
}
SiftStatus sift_ap_mutate_expr_buffer(Node *node, uint64 *buffer, size_t capacity, bool apply, uint64 *out, SiftErrBuf *err) {
	ApTreeBuf tb = {buffer, 0, capacity, apply};
	SiftStatus st;

	if (!apply && (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param))) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	if (!apply && !stack_is_too_deep() && ap_mut_fields(node, &tb)) {
		*out = tb.n;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		Node *result = expression_tree_mutator(node, ap_mut_buf_cb, &tb);

		if (!apply && result != node && result != NULL)
			pfree(result);
		*out = apply ? SIFT_U64_PTR(result) : tb.n;
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_walk_expr_children(Node *node, List **out, SiftErrBuf *err) {
	SiftStatus st;

	if (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param)) {
		*out = NIL;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		List *kids = NIL;
		expression_tree_walker(node, ap_collect_child_cb, &kids);
		*out = kids;
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_walk_expr(Node *node, void *callback, void *context, uint64 *out, SiftErrBuf *err) {
	SiftStatus st;

	if (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param) || IsA(node, RangeTblRef)) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
		*out = expression_tree_walker(node, ap_cb_walk, &cb);
		st = cb.st;
	}
	SIFT_HOST_CATCH();
	return st;
}
AP_PG_CALL(sift_ap_mutate_expr_children, (Node * node, List **out, SiftErrBuf *err), List *kids = NIL;
		   expression_tree_mutator(node, ap_collect_mut_cb, &kids); *out = kids)
AP_PG_CALL(sift_ap_mutate_expr, (Node *node, void *callback, void *context, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = (Node *) expression_tree_mutator(node, ap_cb_mut, &cb); st = cb.st)
AP_PG_CALL(sift_ap_raw_walk_expr, (Node *node, void *callback, void *context, uint64 *out, SiftErrBuf *err),
	*out = expression_tree_walker(node, (bool (*) (Node *, void *)) callback, context))
AP_PG_CALL(sift_ap_mutate_query_buffer, (Query *node, uint64 *buffer, size_t capacity, bool apply, int flags, uint64 *out, SiftErrBuf *err),
	ApTreeBuf tb = {buffer, 0, capacity, apply};
	Node *result = (Node *) query_tree_mutator(node, ap_mut_buf_cb, &tb, apply ? flags : flags & ~QTW_DONT_COPY_QUERY);
	*out = apply ? SIFT_U64_PTR(result) : tb.n)
AP_PG_CALL(sift_ap_walk_query_children, (Query * node, int flags, List **out, SiftErrBuf *err), List *kids = NIL;
		   query_tree_walker(node, ap_collect_child_cb, &kids, flags); *out = kids)
AP_PG_CALL(sift_ap_walk_query, (Query *node, void *callback, void *context, int flags, uint64 *out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = query_tree_walker(node, ap_cb_walk, &cb, flags); st = cb.st)
AP_PG_CALL(sift_ap_mutate_query_children, (Query * node, int flags, List **out, SiftErrBuf *err), List *kids = NIL;
		   query_tree_mutator(node, ap_collect_mut_cb, &kids, flags & ~QTW_DONT_COPY_QUERY); *out = kids)
AP_PG_CALL(sift_ap_mutate_query, (Query *node, void *callback, void *context, int flags, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = (Node *) query_tree_mutator(node, ap_cb_mut, &cb, flags); st = cb.st)
AP_PG_CALL(sift_ap_raw_walk_query, (Query *node, void *callback, void *context, uint64 *out, SiftErrBuf *err),
	*out = query_tree_walker(node, (bool (*) (Node *, void *)) callback, context, 0))
AP_PG_CALL(sift_ap_walk_rte_children, (RangeTblEntry * node, int flags, List **out, SiftErrBuf *err),
		   List *kids = NIL;
		   range_table_entry_walker(node, ap_collect_child_cb, &kids, flags); *out = kids)
AP_PG_CALL(sift_ap_short_mutate, (Node *node, void *callback, void *context, PlannerInfo *root, int *count, Node **out, SiftErrBuf *err),
	ApCbCtx cb = {callback, context, SIFT_STATUS_OK, err};
	*out = sift_agg_short_mutator(node, (Node *(*) (Node *, void *)) ap_cb_mut, &cb, root, count); st = cb.st)
AP_PG_CALL(sift_ap_raw_mutate_expr, (Node *node, void *callback, void *context, Node **out, SiftErrBuf *err),
	*out = expression_tree_mutator(node, (Node *(*) (Node *, void *)) callback, context))

AP_PG_CALL(sift_ap_make_var, (uint64 varno, int64 attno, uint64 type, int64 typmod, uint64 coll, uint64 level, void **out, SiftErrBuf *err),
	*out = (void *) makeVar((Index) varno, (AttrNumber) attno, (Oid) type, (int32) typmod, (Oid) coll, (Index) level))
AP_PG_CALL(sift_ap_make_const, (uint64 type, int64 typmod, uint64 coll, int64 length, uint64 value, uint64 is_null, uint64 byval, void **out, SiftErrBuf *err),
	*out = (void *) makeConst((Oid) type, (int32) typmod, (Oid) coll, (int) length, (Datum) value, is_null != 0, byval != 0))
AP_PG_CALL(sift_ap_make_op,
		   (uint64 op, uint64 type, uint64 returns_set, void *left, void *right, uint64 coll, uint64 input_coll,
			int64 resolve, void **out, SiftErrBuf *err),
		   OpExpr *oe = (OpExpr *) make_opclause((Oid) op, (Oid) type, returns_set != 0, (Expr *) left,
												 (Expr *) right, (Oid) coll, (Oid) input_coll);
		   if (resolve != 0) set_opfuncid(oe); *out = oe)
AP_PG_CALL(sift_ap_make_func, (uint64 fn, uint64 type, void *args, uint64 coll, uint64 input_coll, int64 form, void **out, SiftErrBuf *err),
	*out = (void *) makeFuncExpr((Oid) fn, (Oid) type, (List *) args, (Oid) coll, (Oid) input_coll, (CoercionForm) form))
AP_PG_CALL(sift_ap_bool_const, (uint64 value, uint64 is_null, void **out, SiftErrBuf *err),
	*out = (void *) makeBoolConst(value != 0, is_null != 0))
AP_PG_CALL(sift_ap_null_const, (uint64 type, int64 typmod, uint64 coll, void **out, SiftErrBuf *err),
	*out = (void *) makeNullConst((Oid) type, (int32) typmod, (Oid) coll))
AP_PG_CALL(sift_ap_bool_expr, (int64 kind, void *args, int64 location, void **out, SiftErrBuf *err),
	*out = (void *) makeBoolExpr((BoolExprType) kind, (List *) args, (int) location))
AP_PG_CALL(sift_ap_target_entry, (void *expr, int64 resno, void *name, uint64 duplicate, int64 junk, void **out, SiftErrBuf *err),
	*out = (void *) makeTargetEntry((Expr *) expr, (AttrNumber) resno, name != NULL ? (duplicate != 0 ? pstrdup((const char *) name) : (char *) name) : NULL, junk != 0))
AP_PG_CALL(sift_ap_var_from_entry, (uint64 varno, void *entry, void **out, SiftErrBuf *err),
	*out = (void *) makeVarFromTargetEntry((Index) varno, (TargetEntry *) entry))
AP_PG_CALL(sift_ap_relabel, (void *expr, uint64 type, int64 typmod, uint64 coll, int64 form, void **out, SiftErrBuf *err),
	*out = (void *) makeRelabelType((Expr *) expr, (Oid) type, (int32) typmod, (Oid) coll, (CoercionForm) form))
AP_PG_CALL(sift_ap_from_expr, (void *from_list, void *quals, void **out, SiftErrBuf *err),
	*out = (void *) makeFromExpr((List *) from_list, (Node *) quals))
AP_PG_CALL(sift_ap_make_string, (void *value, uint64 duplicate, void **out, SiftErrBuf *err),
	*out = (void *) makeString(duplicate != 0 ? pstrdup((const char *) value) : (char *) value))
AP_PG_CALL(sift_ap_make_integer, (int64 value, void **out, SiftErrBuf *err),
	*out = (void *) makeInteger((int) value))
AP_PG_CALL(sift_ap_make_alias, (void *name, uint64 duplicate, void *columns, void **out, SiftErrBuf *err),
	*out = (void *) makeAlias(duplicate != 0 ? pstrdup((const char *) name) : (char *) name, (List *) columns))
AP_PG_CALL(sift_ap_grouping_set, (int64 kind, void *content, int64 location, void **out, SiftErrBuf *err),
	*out = (void *) makeGroupingSet((GroupingSetKind) kind, (List *) content, (int) location))
AP_PG_CALL(sift_ap_copy_entry, (void *entry, void **out, SiftErrBuf *err),
	*out = (void *) flatCopyTargetEntry((TargetEntry *) entry))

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
AP_PG_CALL(sift_ap_format_int, (const char *fmt, int value, char **out, SiftErrBuf *err), *out = ap_fmt_one(fmt, NULL, value, false))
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

void
sift_tourn_note_frontier(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_frontier, tourn_page_frontier_visits, count));
}

void
sift_tourn_note_push(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_execute, tourn_push_visits, count));
}

void
sift_tourn_note_tokens(uint64 count)
{
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), count);
}

void
sift_tourn_note_add(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_winners, win_add_visits, count));
}

void
sift_tourn_note_winners(uint64 count)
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
	}
	else if (ar->aggkind != AGGKIND_ORDERED_SET || list_length(ar->aggorder) != 1 || list_length(ar->args) != 1)
		return false;
	foreach_node(SortGroupClause, sc, ar->aggorder)
		if (!OidIsValid(sc->sortop))
			return false;
	return true;
}

bool sift_ordered_hypothetical(const AggGenAgg *agg) { return agg->hyp; }
