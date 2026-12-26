#include "postgres.h"
#include "access/heapam.h"
#include "datatype/timestamp.h"
#include "utils/typcache.h"
#include "access/nbtree.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_amop.h"
#include "catalog/pg_amproc.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_language.h"
#include "catalog/pg_opfamily.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "commands/defrem.h"
#include "executor/functions.h"
#include "executor/nodeSubplan.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planmain.h"
#include "optimizer/planner.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/subselect.h"
#include "optimizer/tlist.h"
#include "parser/parse_agg.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "rewrite/rewriteManip.h"
#include "storage/predicate.h"
#include "tcop/tcopprot.h"
#include "utils/acl.h"
#include "utils/catcache.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/rls.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/uuid.h"
#include "agg/call_raises.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/first/node.h"
#include "agg/hybrid/int.h"
#include "agg/join/batch_agg.h"
#include "agg/join/pairs.h"
#include "agg/jsonb_check.h"
#include "agg/jsonpath.h"
#include "agg/lateral_memo.h"
#include "agg/par/pg.h"
#include "agg/part_prune.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/safety.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "agg/session.h"
#include "agg/sip_int.h"
#include "agg/source_rel.h"
#include "agg/stream.h"
#include "agg/topn/topn.h"
#include "agg/two/two.h"
#include "agg/unnest/exists_lookup.h"
#include "agg/win/window.h"
#include "bm25/planner/int.h"
#include "core/catalog.h"
#include "core/catmemo.h"
#include "core/int_key.h"
#include "core/meta_peek.h"
#include "core/phase.h"
#include "core/progress.h"
#include "core/quarantine/quarantine.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"
StaticAssertDecl(sizeof(SiftSipStats) == 32 && sizeof(SiftSipProbeState) == 80 && sizeof(SiftAggBatch) == 48 && sizeof(SiftAggSource) == 48 && sizeof(SiftAggCol) == 44 && sizeof(SiftAggBin) == 32 && sizeof(SiftAggBound) == 32 && sizeof(SiftAggRange) == 264 && sizeof(SiftAggRangeSet) == 24 && sizeof(SiftPageMatch) == 208 && offsetof(SiftAggInSet, has_empty) == 60, "ILE struct ABI");
StaticAssertDecl(jpiNull == 0 && jpiEqual == 8 && jpiNotEqual == 9 && jpiLess == 10 && jpiGreater == 11 && jpiLessOrEqual == 12 && jpiGreaterOrEqual == 13 && jpiAnyArray == 21 && jpiAnyKey == 22 && jpiAny == 24 && jpiKey == 25 && jpiCurrent == 26 && jpiRoot == 27 && jpiFilter == 29 && jpiExists == 30 && jpiType == 31 && jpiStartsWith == 41 && sizeof(JsonPathItem) <= 64, "JsonPathItem ABI");
typedef struct SiftRsScanState { CustomScanState css; void *rs; } SiftRsScanState;
typedef SiftStatus (*IleMutCb) (void *node, void *ctx, void **res_out, bool *recurse_out, SiftErrBuf *err);
#define P(T, x) ((T *) (uintptr_t) (x))
#define U(p) SIFT_U64_PTR(p)
#define F64U(d) (((union { double f; uint64 u; }) {.f = (d)}).u)
#define U64F(x) (((union { uint64 u; double f; }) {.u = (x)}).f)
#define MK(T, ...) ile_nd(sizeof(T), &(T){.type = T_##T, __VA_ARGS__})
#define XMK(T, ...) ile_nd(sizeof(T), &(T){.xpr.type = T_##T, __VA_ARGS__})
static inline uint64 p2(uint64 *o, uint64 a, uint64 b) { return (o[0] = a), (o[1] = b), a; }
static inline uint64 p3(uint64 *o, uint64 a, uint64 b, uint64 c) { return (o[0] = a), (o[1] = b), (o[2] = c), a; }
static inline uint64 p4(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d) { return (o[0] = a), (o[1] = b), (o[2] = c), (o[3] = d), a; }
static inline uint64 p5(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e) { return (o[4] = e), p4(o, a, b, c, d); }
static inline uint64 p6(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e, uint64 f) { return (o[4] = e), (o[5] = f), p4(o, a, b, c, d); }
static inline uint64 p8(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e, uint64 f, uint64 g, uint64 h) { return (o[4] = e), (o[5] = f), (o[6] = g), (o[7] = h), p4(o, a, b, c, d); }
static inline void *ile_nd(Size sz, const void *src) { return memcpy(palloc(sz), src, sz); }
static inline uint64 ile_stmt(int k, void *p) {
	if (k == 0)
		pgstat_count_index_scan((Relation) p);
	else if (k == 1)
		pgstat_count_heap_scan((Relation) p);
	else if (k == 2)
		SIFT_COL_OPEN_GATE();
	else if (k == 3)
		ResetExprContext((ExprContext *) p);
	else
		CHECK_FOR_INTERRUPTS();
	return 0;
}
static const SiftHybridStore agg_text_store = {.host = SIFT_HYB_HOST_TABLE};
extern bool sift_agg_pg_read(uint32 op, uint64 a, uint64 b, int64 c, uint64 *out);
extern SiftStatus sift_agg_pg_host_op(uint32 op, uint64 a, uint64 b, int64 c, uint64 *out, SiftErrBuf *err), sift_agg_pg_host_slice(uint32 op, uint64 a, uint64 b, int64 c, const uint64 *s1, int n1, const uint64 *s2, int n2, uint64 *out, SiftErrBuf *err), sift_agg_pg_children(uint64 node, int kind, int flags, bool skip_const_list, uint64 *out, int cap, int *n_out, SiftErrBuf *err), sift_ile_tree_mutate(void *node, bool is_query, int flags, IleMutCb cb, void *ctx, void **out, SiftErrBuf *err), sift_ile_pg_op(uint32 op, const uint64 *in, uint64 *out, SiftErrBuf *err);
static int pg_node_tag_code(const Node *n) {
	static const NodeTag tbl[] = {T_Invalid, T_Var, T_Const, T_Param, T_OpExpr, T_FuncExpr, T_BoolExpr, T_NullTest, T_BooleanTest, T_ScalarArrayOpExpr, T_CaseExpr, T_CoalesceExpr, T_Aggref, T_WindowFunc, T_SubLink, T_RangeTblRef, T_JoinExpr, T_Query, T_RowExpr, T_TargetEntry, T_RestrictInfo, T_SubPlan, T_AlternativeSubPlan, T_GroupingFunc, T_PlaceHolderVar, T_RangeTblEntry, T_RowCompareExpr, T_MinMaxExpr, T_DistinctExpr, T_NullIfExpr, T_CoerceViaIO, T_JsonExpr, T_CoerceToDomain, T_CurrentOfExpr, T_NextValueExpr, T_IntList, T_OidList, T_XidList, T_List, T_SQLValueFunction, T_String, T_SetOperationStmt, T_RelabelType, T_PartitionPruneInfo, T_PartitionedRelPruneInfo, T_PartitionPruneStepOp, T_PartitionPruneStepCombine, T_Bitmapset, T_Integer, T_Float, T_Boolean, T_BitString, T_FieldSelect, T_ArrayExpr, T_SubscriptingRef, T_JsonConstructorExpr, T_JsonIsPredicate, T_XmlExpr, T_TableFunc, T_FromExpr, T_CaseTestExpr, T_IndexPath, T_BitmapHeapPath, T_SubqueryScanPath, T_ProjectionPath, T_SortPath, T_IncrementalSortPath, T_GroupPath, T_AggPath, T_UniquePath, T_LimitPath, T_MaterialPath, T_MemoizePath, T_NestPath, T_HashPath, T_MergePath, T_CustomPath, T_SeqScan, T_IndexScan, T_IndexOnlyScan, T_BitmapHeapScan, T_SubqueryScan, T_Agg, T_Unique, T_Sort, T_Material, T_Limit, T_Hash, T_Append, T_HashJoin, T_MergeJoin, T_NestLoop, T_CaseWhen};
	if (n == NULL)
		return 0;
	for (int i = 1; i < (int) lengthof(tbl); i++)
		if (tbl[i] == nodeTag(n))
			return i;
	return 99;
}
typedef struct ChildBuf {
	uint64	   *out;
	int			n, cap;
} ChildBuf;
static bool collect_child_cb(Node *n, ChildBuf *b) { return n != NULL ? ((b->n < b->cap ? (b->out[b->n] = U(n)) : 0), b->n++, false) : false; }
SiftStatus sift_agg_pg_children(uint64 node, int kind, int flags, bool skip_const_list, uint64 *out, int cap, int *n_out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	Node	   *n = P(Node, node);
	ChildBuf	b = {.out = out, .n = 0, .cap = cap};
	*n_out = 0;
	if (n == NULL || (skip_const_list && sift_const_list(n)))
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		CHECK_FOR_INTERRUPTS();
		(void) (kind == 0 ? expression_tree_walker(n, collect_child_cb, &b) : kind == 1 ? query_tree_walker((Query *) n, collect_child_cb, &b, flags) : kind == 2 ? range_table_entry_walker((RangeTblEntry *) n, collect_child_cb, &b, flags) : kind == 3 ? range_table_walker((List *) n, collect_child_cb, &b, flags) : false);
		*n_out = b.n;
	} SIFT_HOST_CATCH();
	return st;
}
typedef struct IleMutCtx {
	IleMutCb	cb;
	void	   *ctx;
	SiftStatus	st;
	SiftErrBuf *err;
} IleMutCtx;
static Node *ile_mut_trampoline(Node *n, IleMutCtx *m) {
	void	   *res = NULL;
	bool		rec = false;
	return (m->st != SIFT_STATUS_OK || n == NULL) ? NULL : ((m->st = m->cb(n, m->ctx, &res, &rec, m->err)) != SIFT_STATUS_OK) ? NULL : rec ? expression_tree_mutator(n, ile_mut_trampoline, m) : (Node *) res;
}
SiftStatus sift_ile_tree_mutate(void *node, bool is_query, int flags, IleMutCb cb, void *ctx, void **out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	IleMutCtx	m = {.cb = cb, .ctx = ctx, .st = SIFT_STATUS_OK, .err = err};
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		*out = is_query ? (void *) query_tree_mutator((Query *) node, ile_mut_trampoline, &m, flags) : (void *) ile_mut_trampoline((Node *) node, &m);
	} SIFT_HOST_CATCH();
	return st != SIFT_STATUS_OK ? st : m.st;
}
static uint64 pg_host_op_inner(uint32 op, uint64 a, uint64 b, int64 c) {
	const void *p = P(const void, a);
	if (op <= 9)
		return op == 1 ? (uint64) list_length((const List *) p) : op == 2 ? U(list_nth((const List *) p, (int) c)) : op == 3 ? equal((const Node *) p, P(const Node, b)) : op == 4 ? U(copyObject(p)) : op == 5 ? U(sift_strip_relabel(P(Node, a))) : op == 6 ? (c == 0 ? exprType((const Node *) p) : c == 1 ? (uint64) (int64) exprTypmod((const Node *) p) : c == 2 ? exprCollation((const Node *) p) : getBaseType((Oid) a)) : op == 7 ? (c == 0 ? (a ? U(make_ands_implicit(P(Expr, a))) : 0) : c == 1 ? (a ? U(make_ands_explicit(P(List, a))) : 0) : c == 2 ? U(make_andclause(list_make2(P(void, a), P(void, b)))) : (a == 0 ? 0 : U(IsA(P(Node, a), BoolExpr) && P(BoolExpr, a)->boolop == AND_EXPR ? P(BoolExpr, a)->args : list_make1(P(void, a))))) : op == 8 ? (c == 0 ? contain_volatile_functions(P(Node, a)) : c == 1 ? contain_mutable_functions(P(Node, a)) : c == 2 ? contain_subplans(P(Node, a)) : c == 3 ? agg_node_may_raise(P(Node, a)) : c == 4 ? agg_node_quiet(P(Node, a)) : agg_query_has_extern_param((const Node *) p)) : (uint64) pg_node_tag_code((const Node *) p);
	if (op <= 19)
		return op == 10 ? (c == 0 ? ((uint64) (uint16) P(const Var, a)->varno | ((uint64) (uint16) P(const Var, a)->varattno << 16) | ((uint64) (uint16) P(const Var, a)->varlevelsup << 32) | ((uint64) bms_is_empty(P(const Var, a)->varnullingrels) << 48)) : c == 1 ? P(const Var, a)->vartype : P(const Var, a)->varcollid) : op == 11 ? (c == 0 ? ((uint64) P(const Const, a)->consttype | ((uint64) P(const Const, a)->constisnull << 32)) : (uint64) (P(const Const, a)->consttype == INT2OID ? (int64) DatumGetInt16(P(const Const, a)->constvalue) : P(const Const, a)->consttype == INT4OID ? (int64) DatumGetInt32(P(const Const, a)->constvalue) : DatumGetInt64(P(const Const, a)->constvalue))) : op == 12 ? (c == 0 ? ((uint64) P(const OpExpr, a)->opno | ((uint64) P(const OpExpr, a)->opfuncid << 32)) : c == 1 ? U(P(const OpExpr, a)->args) : c == 2 ? P(const OpExpr, a)->inputcollid : get_opcode(P(const OpExpr, a)->opno)) : op == 13 ? (c == 0 ? ((uint64) P(const FuncExpr, a)->funcid | ((uint64) P(const FuncExpr, a)->funcretset << 32)) : c == 1 ? U(P(const FuncExpr, a)->args) : c == 2 ? P(const FuncExpr, a)->inputcollid : P(const FuncExpr, a)->funcresulttype) : op == 14 ? (c == 0 ? (uint64) P(const BoolExpr, a)->boolop : U(P(const BoolExpr, a)->args)) : op == 15 ? (c == 0 ? ((uint64) P(const NullTest, a)->nulltesttype | ((uint64) P(const NullTest, a)->argisrow << 8)) : U(P(const NullTest, a)->arg)) : op == 16 ? (c == 0 ? ((uint64) P(const Aggref, a)->aggfnoid | ((uint64) P(const Aggref, a)->aggtype << 32)) : c == 1 ? U(P(const Aggref, a)->args) : c == 2 ? U(P(const Aggref, a)->aggfilter) : ((uint64) (uint8) P(const Aggref, a)->aggkind | ((uint64) P(const Aggref, a)->aggstar << 8) | ((uint64) P(const Aggref, a)->aggvariadic << 9) | ((uint64) (P(const Aggref, a)->aggorder != NIL) << 10) | ((uint64) (P(const Aggref, a)->aggdistinct != NIL) << 11))) : op == 17 ? (c < 4 ? (c == 0 ? U(P(const CaseExpr, a)->arg) : c == 1 ? U(P(const CaseExpr, a)->args) : c == 2 ? U(P(const CaseExpr, a)->defresult) : ((uint64) P(const CaseExpr, a)->casetype | ((uint64) P(const CaseExpr, a)->casecollid << 32))) : (c == 4 ? U(P(const CaseWhen, a)->expr) : U(P(const CaseWhen, a)->result))) : op == 18 ? (c == 0 ? U(P(const TargetEntry, a)->expr) : ((uint64) P(const TargetEntry, a)->resjunk | ((uint64) P(const TargetEntry, a)->ressortgroupref << 1) | ((uint64) (uint16) P(const TargetEntry, a)->resno << 33))) : ((uint64) P(const Param, a)->paramkind | ((uint64) (uint16) P(const Param, a)->paramid << 8) | ((uint64) P(const Param, a)->paramtype << 32));
	if (op == 25 && (c == 1 || c == 2)) {
		const char *nm = c == 1 ? (get_func_namespace((Oid) a) == PG_CATALOG_NAMESPACE ? get_func_name((Oid) a) : NULL) : (get_func_namespace(get_opcode((Oid) a)) == PG_CATALOG_NAMESPACE ? get_opname((Oid) a) : NULL);
		return nm == NULL ? 0 : c == 1 ? (strcmp(nm, "sum") == 0 ? 1 : strcmp(nm, "count") == 0 ? 2 : strcmp(nm, "min") == 0 ? 3 : strcmp(nm, "max") == 0 ? 4 : strcmp(nm, "avg") == 0 ? 5 : 0) : (nm[1] == '\0' ? (nm[0] == '+' ? 1 : nm[0] == '-' ? 2 : nm[0] == '*' ? 3 : 0) : 0);
	}
	return op == 20 ? (c == 0 ? (uint64) P(const SubLink, a)->subLinkType : c == 1 ? U(P(const SubLink, a)->subselect) : U(P(const SubLink, a)->testexpr)) : op == 21 ? (c == 0 ? U(P(const Query, a)->rtable) : c == 1 ? U(P(const Query, a)->targetList) : c == 2 ? (P(const Query, a)->jointree ? U(P(const Query, a)->jointree->fromlist) : 0) : c == 3 ? (P(const Query, a)->jointree ? U(P(const Query, a)->jointree->quals) : 0) : c == 4 ? U(P(const Query, a)->windowClause) : c == 5 ? U(P(const Query, a)->distinctClause) : c == 6 ? U(P(const Query, a)->sortClause) : c == 7 ? U(P(const Query, a)->groupClause) : c == 8 ? U(P(const Query, a)->limitCount) : ((uint64) (P(const Query, a)->commandType == CMD_SELECT) | ((uint64) (P(const Query, a)->jointree != NULL) << 1) | ((uint64) P(const Query, a)->hasWindowFuncs << 2) | ((uint64) P(const Query, a)->hasAggs << 3) | ((uint64) P(const Query, a)->hasSubLinks << 4) | ((uint64) (P(const Query, a)->rowMarks != NIL) << 5) | ((uint64) P(const Query, a)->hasDistinctOn << 6) | ((uint64) P(const Query, a)->hasTargetSRFs << 7) | ((uint64) (P(const Query, a)->limitOption == LIMIT_OPTION_WITH_TIES) << 8) | ((uint64) (P(const Query, a)->setOperations != NULL) << 9) | ((uint64) (P(const Query, a)->groupingSets != NIL) << 10) | ((uint64) P(const Query, a)->hasRecursive << 11) | ((uint64) (P(const Query, a)->cteList != NIL) << 12) | ((uint64) (P(const Query, a)->limitOffset != NULL) << 13) | ((uint64) (P(const Query, a)->havingQual != NULL) << 14) | ((uint64) P(const Query, a)->hasForUpdate << 15))) : op == 22 ? (c == 0 ? U(rt_fetch((Index) b, P(const Query, a)->rtable)) : c == 1 ? ((uint64) P(const RangeTblEntry, a)->rtekind | ((uint64) (uint8) P(const RangeTblEntry, a)->relkind << 8) | ((uint64) P(const RangeTblEntry, a)->inh << 16) | ((uint64) (P(const RangeTblEntry, a)->securityQuals != NIL) << 17) | ((uint64) (P(const RangeTblEntry, a)->tablesample != NULL) << 18) | ((uint64) P(const RangeTblEntry, a)->lateral << 19) | ((uint64) (P(const RangeTblEntry, a)->inh && OidIsValid(P(const RangeTblEntry, a)->relid) && has_subclass(P(const RangeTblEntry, a)->relid)) << 20)) : c == 2 ? P(const RangeTblEntry, a)->relid : U(P(const RangeTblEntry, a)->subquery)) : op == 23 ? (c == 0 ? P(const RangeTblRef, a)->rtindex : c == 1 ? P(const JoinExpr, a)->jointype : c == 2 ? U(P(const JoinExpr, a)->larg) : U(P(const JoinExpr, a)->rarg)) : op == 24 ? (c == 0 ? U(P(const WindowClause, a)->partitionClause) : c == 1 ? U(P(const WindowClause, a)->orderClause) : c == 2 ? (P(const WindowClause, a)->winref | ((uint64) (P(const WindowClause, a)->frameOptions == FRAMEOPTION_DEFAULTS) << 32)) : c == 3 ? U(get_sortgroupclause_expr(P(SortGroupClause, a), P(List, b))) : c == 4 ? (get_sortgroupref_clause_noerr((Index) a, P(List, b)) != NULL) : c == 5 ? P(const SortGroupClause, a)->tleSortGroupRef : c == 6 ? ((uint64) P(const WindowFunc, a)->winfnoid | ((uint64) (P(const WindowFunc, a)->aggfilter != NULL) << 32) | ((uint64) P(const WindowFunc, a)->winref << 33)) : U(P(const WindowFunc, a)->args)) : op == 25 ? (c == 0 ? (get_func_namespace((Oid) a) == PG_CATALOG_NAMESPACE) : c == 3 ? op_strict((Oid) a) : c == 4 ? op_mergejoinable((Oid) a, (Oid) b) : c == 5 ? (uint64) (int64) get_typlen((Oid) a) : c == 6 ? get_array_type((Oid) a) : c == 7 ? ((uint64) type_is_array((Oid) a) | ((uint64) type_is_rowtype((Oid) a) << 1)) : c == 8 ? sift_text_bytes_equal((Oid) a) : c == 9 ? agg_type_equal_image((Oid) a, (Oid) b) : c == 10 ? (uint64) sift_agg_class((Oid) a) : c == 11 ? get_element_type((Oid) a) : c == 12 ? get_commutator((Oid) a) : c == 13 ? get_negator((Oid) a) : c == 14 ? (uint64) get_op_opfamily_strategy((Oid) a, (Oid) b) : (OidIsValid((Oid) a) && get_collation_isdeterministic((Oid) a))) : op == 26 ? (c == 0 ? U(P(const CoalesceExpr, a)->args) : P(const CoalesceExpr, a)->coalescetype) : op == 27 ? (c == 0 ? ((uint64) P(const ScalarArrayOpExpr, a)->opno | ((uint64) P(const ScalarArrayOpExpr, a)->useOr << 32)) : c == 1 ? U(P(const ScalarArrayOpExpr, a)->args) : P(const ScalarArrayOpExpr, a)->inputcollid) : 0;
}
bool sift_agg_pg_read(uint32 op, uint64 a, uint64 b, int64 c, uint64 *out) {
	if (!(op == 1 || op == 2 || op == 5 || (op >= 9 && op <= 24) || op == 26 || op == 27))
		return false;
	if ((op == 12 && (c < 0 || c > 2)) || (op == 22 && c == 1) || (op == 24 && c == 3))
		return false;
	*out = pg_host_op_inner(op, a, b, c);
	return true;
}
SiftStatus sift_agg_pg_host_op(uint32 op, uint64 a, uint64 b, int64 c, uint64 *out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		*out = pg_host_op_inner(op, a, b, c);
	} SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_agg_pg_host_slice(uint32 op, uint64 a pg_attribute_unused(), uint64 b pg_attribute_unused(), int64 c, const uint64 *s1, int n1, const uint64 *s2 pg_attribute_unused(), int n2 pg_attribute_unused(), uint64 *out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	*out = 0;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			List	   *l = NIL;
			for (int i = 0; i < n1; i++)
				l = lappend(l, P(void, s1[i]));
			*out = U(c == 1 ? (void *) (l == NIL ? NULL : make_ands_explicit(l)) : (void *) l);
		}
	} SIFT_HOST_CATCH();
	return st;
}
/* ---- 2. ILE PG C-API leaf helpers & dispatchers ---- */
static bool ile_list_child(Node *n, List **out) { return n != NULL ? ((*out = lappend(*out, n)), false) : false; }
static bool ile_family_of_user(Oid opf) {
	static struct {
		Oid			opf;
		uint64		gen;
		bool		user;
	} memo[16];
	static SiftCatMemo ring = SIFT_CATMEMO_SYSCACHES(AMOPSTRATEGY, AMPROCNUM, OPFAMILYOID, OPEROID);
	const uint64 gen = sift_catmemo_begin(&ring);
	HeapTuple	ft;
	bool		bt, user = false;
	for (int i = 0; i < 16; i++)
		if (memo[i].opf == opf && memo[i].gen == gen)
			return memo[i].user;
	ft = SearchSysCache1(OPFAMILYOID, ObjectIdGetDatum(opf)), bt = HeapTupleIsValid(ft) && ((Form_pg_opfamily) GETSTRUCT(ft))->opfmethod == BTREE_AM_OID;
	if (HeapTupleIsValid(ft))
		ReleaseSysCache(ft);
	if (bt) {
		CatCList   *ops = SearchSysCacheList1(AMOPSTRATEGY, ObjectIdGetDatum(opf)), *procs = SearchSysCacheList1(AMPROCNUM, ObjectIdGetDatum(opf));
		for (int i = 0; i < ops->n_members && !user; i++)
			user = ((Form_pg_amop) GETSTRUCT(&ops->members[i]->tuple))->amopopr >= FirstNormalObjectId && get_opcode(((Form_pg_amop) GETSTRUCT(&ops->members[i]->tuple))->amopopr) >= FirstNormalObjectId;
		for (int i = 0; i < procs->n_members && !user; i++)
			user = ((Form_pg_amproc) GETSTRUCT(&procs->members[i]->tuple))->amproc >= FirstNormalObjectId;
		ReleaseSysCacheList(ops), ReleaseSysCacheList(procs);
	}
	if (sift_catmemo_valid(&ring, gen))
		memo[SIFT_CATMEMO_SLOT(ring, 16)] = (typeof(memo[0])) {opf, gen, user};
	return user;
}
static List *ile_sql_body_queries(FuncExpr *call) {
	HeapTuple	tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(call->funcid));
	bool		isnull;
	List	   *qs = NIL;
	Datum		sb;
	SIFT_INVARIANT(HeapTupleIsValid(tup), "function %u of an expression is in pg_proc", call->funcid);
	if (call->funcresulttype == RECORDOID || ((Form_pg_proc) GETSTRUCT(tup))->provolatile == PROVOLATILE_VOLATILE || object_aclcheck(ProcedureRelationId, call->funcid, GetUserId(), ACL_EXECUTE) != ACLCHECK_OK)
		return ReleaseSysCache(tup), NIL;
	sb = SysCacheGetAttr(PROCOID, tup, Anum_pg_proc_prosqlbody, &isnull);
	if (!isnull) {
		Node	   *n = stringToNode(TextDatumGetCString(sb));
		foreach_node(Query, q, IsA(n, List) ? linitial_node(List, (List *) n) : list_make1(n))
			AcquireRewriteLocks(q, true, false), qs = list_concat(qs, pg_rewrite_query(q));
	} else {
		char	   *src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, tup, Anum_pg_proc_prosrc));
		SQLFunctionParseInfoPtr pinfo = prepare_sql_fn_parse_info(tup, (Node *) call, call->inputcollid);
		foreach_node(RawStmt, raw, pg_parse_query(src))
			qs = list_concat(qs, pg_analyze_and_rewrite_withcb(raw, src, (ParserSetupHook) sql_fn_parser_setup, pinfo, NULL));
	}
	return ReleaseSysCache(tup), qs;
}
static uint64 ile_create_index_paths(PlannerInfo *root, RelOptInfo *rel, bool pg17_all_dis) {
#if PG_VERSION_NUM < 180000
	if (pg17_all_dis) {
		enable_indexscan = enable_bitmapscan = enable_indexonlyscan = true;
		PG_TRY(); {
			create_index_paths(root, rel);
		} PG_FINALLY(); {
			enable_indexscan = enable_bitmapscan = enable_indexonlyscan = false;
		} PG_END_TRY();
		return 1;
	}
#endif
	return create_index_paths(root, rel), 0;
}
static uint64 ile_dim_sample_entries(Oid relid, Oid idxoid, Datum arr_d, Oid opno, Oid collid, double cutoff, int samples, double lim) {
	ArrayType  *keys = DatumGetArrayTypeP(arr_d);
	Relation	heap = table_open(relid, NoLock), index = index_open(idxoid, AccessShareLock);
	IndexScanDesc scan = sift_index_beginscan(heap, index, GetActiveSnapshot(), 1);
	TypeCacheEntry *tp = lookup_type_cache(ARR_ELEMTYPE(keys), 0);
	Datum	   *vals;
	bool	   *nulls;
	int			nk;
	double		entries = 0;
	deconstruct_array(keys, tp->type_id, tp->typlen, tp->typbyval, tp->typalign, &vals, &nulls, &nk);
	for (int i = 0; i < samples && entries <= lim; i++) {
		int			idx = ((2 * (int64) i + 1) * nk) / (2 * samples);
		ScanKeyData skey;
		if (nulls[idx])
			continue;
		ScanKeyEntryInitialize(&skey, 0, 1, BTEqualStrategyNumber, tp->type_id, collid, get_opcode(opno), vals[idx]), index_rescan(scan, &skey, 1, NULL, 0);
		while (entries <= lim && index_getnext_tid(scan, ForwardScanDirection) != NULL)
			entries++;
	}
	return index_endscan(scan), index_close(index, AccessShareLock), table_close(heap, NoLock), pfree(nulls), pfree(vals), F64U(entries > lim ? cutoff : entries * nk / samples);
}
static List *ile_rte_check_conjs(const RangeTblEntry *rte) {
	Relation	heap = table_open(rte->relid, AccessShareLock);
	const TupleConstr *constr = heap->rd_att->constr;
	List	   *conjs = NIL;
	bool		ok = !rte->inh || (heap->rd_rel->relkind == RELKIND_PARTITIONED_TABLE || !heap->rd_rel->relhassubclass);
	if (rte->inh && heap->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
		foreach_oid(child, find_all_inheritors(RelationGetRelid(heap), AccessShareLock, NULL))
			ok &= get_rel_relkind(child) != RELKIND_FOREIGN_TABLE;
	if (constr != NULL && ok)
		for (int i = 0; i < constr->num_check; i++)
			if (constr->check[i].ccvalid && sift_check_enforced(&constr->check[i]) && !(rte->inh && constr->check[i].ccnoinherit))
				conjs = list_concat(conjs, make_ands_implicit((Expr *) stringToNode(constr->check[i].ccbin)));
	return table_close(heap, NoLock), conjs;
}
static uint64 ile_ast_37(const uint64 *in, uint64 *o) {
	const void *p = P(const void, in[0]);
	if (in[1] <= 12)
		return in[1] == 0 ? p2(o, U(((const FromExpr *) p)->fromlist), U(((const FromExpr *) p)->quals)) : in[1] == 1 ? p4(o, (uint64) ((const JoinExpr *) p)->jointype, U(((const JoinExpr *) p)->larg), U(((const JoinExpr *) p)->rarg), U(((const JoinExpr *) p)->quals)) : in[1] == 2 ? ((const ArrayExpr *) p)->multidims : in[1] == 3 ? p2(o, U(((const SubscriptingRef *) p)->refassgnexpr), ((const SubscriptingRef *) p)->refcontainertype) : in[1] == 4 ? U(((const JsonIsPredicate *) p)->expr) : in[1] == 5 ? (((const SQLValueFunction *) p)->op == SVFOP_CURRENT_DATE) : in[1] == 6 ? p4(o, U(((const SetOperationStmt *) p)->colTypes), U(((const SetOperationStmt *) p)->groupClauses), U(((const SetOperationStmt *) p)->larg), U(((const SetOperationStmt *) p)->rarg)) : in[1] == 7 ? p5(o, (uint64) (uint32) ((const WindowClause *) p)->frameOptions, U(((const WindowClause *) p)->startOffset), U(((const WindowClause *) p)->endOffset), U(((const WindowClause *) p)->partitionClause), U(((const WindowClause *) p)->orderClause)) : in[1] == 8 ? p2(o, ((const SortGroupClause *) p)->sortop, ((const SortGroupClause *) p)->eqop) : in[1] == 9 ? p4(o, U(((const Aggref *) p)->aggdirectargs), U(((const Aggref *) p)->aggorder), U(((const Aggref *) p)->aggdistinct), U(((const Aggref *) p)->args)) : in[1] == 10 ? p3(o, ((const WindowFunc *) p)->winfnoid, ((const WindowFunc *) p)->winstar, U(((const WindowFunc *) p)->args)) : in[1] == 11 ? p5(o, U(((const RowCompareExpr *) p)->opnos), U(((const RowCompareExpr *) p)->opfamilies), U(((const RowCompareExpr *) p)->inputcollids), U(((const RowCompareExpr *) p)->largs), U(((const RowCompareExpr *) p)->rargs)) : p3(o, ((const MinMaxExpr *) p)->minmaxtype, ((const MinMaxExpr *) p)->inputcollid, U(((const MinMaxExpr *) p)->args));
	return in[1] == 13 ? p8(o, (uint64) (uint32) ((const SubPlan *) p)->plan_id, (uint64) ((const SubPlan *) p)->subLinkType, ((const SubPlan *) p)->firstColType, ((const SubPlan *) p)->useHashTable, U(((const SubPlan *) p)->testexpr), U(((const SubPlan *) p)->parParam), U(((const SubPlan *) p)->args), U(((const SubPlan *) p)->setParam)) : in[1] == 14 ? p3(o, U(((const CommonTableExpr *) p)->ctename), ((const CommonTableExpr *) p)->cterecursive, U(((const CommonTableExpr *) p)->ctequery)) : in[1] == 15 ? U(((const RangeTblFunction *) p)->funcexpr) : in[1] == 16 ? p8(o, ((const RangeTblEntry *) p)->rtekind, ((const RangeTblEntry *) p)->relid, (uint64) ((const RangeTblEntry *) p)->security_barrier | ((uint64) ((const RangeTblEntry *) p)->self_reference << 1) | ((uint64) ((const RangeTblEntry *) p)->inh << 2) | ((uint64) (((const RangeTblEntry *) p)->securityQuals != NIL) << 3) | ((uint64) (((const RangeTblEntry *) p)->tablesample != NULL) << 4) | ((uint64) (uint8) ((const RangeTblEntry *) p)->relkind << 8) | ((uint64) ((const RangeTblEntry *) p)->funcordinality << 16), ((const RangeTblEntry *) p)->perminfoindex, U(((const RangeTblEntry *) p)->functions), U(((const RangeTblEntry *) p)->values_lists), U(((const RangeTblEntry *) p)->ctename), ((const RangeTblEntry *) p)->ctelevelsup) : in[1] == 17 ? p8(o, U(((const Query *) p)->cteList), U(((const Query *) p)->rtable), U(((const Query *) p)->rteperminfos), U(((const Query *) p)->jointree), U(((const Query *) p)->setOperations), U(((const Query *) p)->havingQual), U(((const Query *) p)->limitOffset), (uint64) ((const Query *) p)->hasRowSecurity | ((uint64) ((const Query *) p)->hasModifyingCTE << 1) | ((uint64) (((const Query *) p)->utilityStmt != NULL) << 2) | ((uint64) (((const Query *) p)->rowMarks != NIL) << 3) | ((uint64) (((const Query *) p)->commandType == CMD_SELECT) << 4)) : in[1] == 18 ? p8(o, U(((const PlannerInfo *) p)->parent_root), U(((const PlannerInfo *) p)->parse), U(((const PlannerInfo *) p)->glob), U(((const PlannerInfo *) p)->init_plans), U(((const PlannerInfo *) p)->append_rel_list), ((const PlannerInfo *) p)->qual_security_level, U(((const PlannerInfo *) p)->simple_rel_array), (uint64) ((const PlannerInfo *) p)->simple_rel_array_size) : in[1] == 19 ? U(((const PlannerGlobal *) p)->subroots) : in[1] == 20 ? p2(o, ((const AppendRelInfo *) p)->parent_relid, ((const AppendRelInfo *) p)->child_relid) : in[1] == 21 ? p5(o, ((const IndexOptInfo *) p)->hypothetical, U(((const IndexOptInfo *) p)->indpred), ((const IndexOptInfo *) p)->predOK, (uint64) ((const IndexOptInfo *) p)->ncolumns, U(((const IndexOptInfo *) p)->indexkeys)) : in[1] == 22 ? p6(o, ((RelOptInfo *) p)->reloptkind, IS_DUMMY_REL(P(RelOptInfo, in[0])), U(((RelOptInfo *) p)->subroot), ((RelOptInfo *) p)->rtekind, U(((RelOptInfo *) p)->baserestrictinfo), U(((RelOptInfo *) p)->joininfo)) : in[1] == 24 ? p3(o, (uint64) ((const SetOperationStmt *) p)->op, ((const SetOperationStmt *) p)->all, U(((const SetOperationStmt *) p)->larg)) : p3(o, ((const RestrictInfo *) p)->security_level, U(((const RestrictInfo *) p)->orclause), U(((const RestrictInfo *) p)->clause));
}
static uint64 ile_ast_45_make(const uint64 *in, uint64 *o) {
	if (in[1] <= 4)
		return in[1] == 0 ? U(XMK(CaseExpr, .casetype = (Oid) in[4], .casecollid = (Oid) in[5], .args = list_make1(XMK(CaseWhen, .expr = P(Expr, in[2]), .result = P(Expr, in[3]), .location = -1)), .defresult = P(Expr, in[6]), .location = -1)) : in[1] == 1 ? U(XMK(NullTest, .arg = P(Expr, in[2]), .nulltesttype = IS_NULL, .argisrow = false)) : in[1] == 2 ? U(MK(RangeTblEntry, .rtekind = RTE_SUBQUERY, .subquery = P(Query, in[2]), .lateral = in[3] != 0, .eref = makeAlias(P(const char, in[4]), P(List, in[5])), .inFromCl = true)) : in[1] == 3 ? p2(o, U(MK(WindowClause, .partitionClause = P(List, in[2]), .orderClause = P(List, in[3]), .frameOptions = FRAMEOPTION_DEFAULTS, .winref = 1)), U(XMK(WindowFunc, .winfnoid = F_ROW_NUMBER, .wintype = INT8OID, .winref = 1, .location = -1))) : (expand_planner_arrays(P(PlannerInfo, in[2]), 1), (P(PlannerInfo, in[2])->parse->rtable = lappend(P(PlannerInfo, in[2])->parse->rtable, P(RangeTblEntry, in[3]))), (P(PlannerInfo, in[2])->simple_rte_array[list_length(P(PlannerInfo, in[2])->parse->rtable)] = P(RangeTblEntry, in[3])), (uint64) list_length(P(PlannerInfo, in[2])->parse->rtable));
	if (in[1] == 5) {
		const RangeTblEntry *og = P(const RangeTblEntry, in[2]);
		RangeTblEntry *cp = ile_nd(sizeof(*cp), og);
		cp->eref = copyObject(og->eref);
		if (in[3] != 0)
			*cp = (RangeTblEntry) {.type = T_RangeTblEntry, .rtekind = og->rtekind, .eref = cp->eref, .lateral = true, .functions = P(List, in[4]), .funcordinality = og->funcordinality, .inFromCl = og->inFromCl, .coltypes = og->coltypes, .coltypmods = og->coltypmods, .colcollations = og->colcollations};
		else if (in[4] != 0)
			*cp = (RangeTblEntry) {.type = T_RangeTblEntry, .rtekind = RTE_RESULT, .eref = makeAlias(og->eref->aliasname, NIL), .inFromCl = true};
		return U(cp);
	}
	if (in[1] == 6) {
		RelOptInfo *dim = in[2] != 0 ? ile_nd(sizeof(*dim), P(const RelOptInfo, in[2])) : makeNode(RelOptInfo);
		dim->reloptkind = RELOPT_BASEREL, dim->relid = (Index) in[3], dim->relids = bms_make_singleton((int) in[3]), dim->rtekind = (RTEKind) in[4], dim->reltarget = P(PathTarget, in[5]), dim->subroot = P(PlannerInfo, in[6]), dim->lateral_relids = P(Bitmapset, in[7]);
		dim->lateral_vars = dim->subplan_params = dim->baserestrictinfo = dim->joininfo = dim->pathlist = dim->partial_pathlist = NIL;
		if (in[8] != 0)
			dim->rows = P(const RelOptInfo, in[8])->rows, dim->tuples = P(const RelOptInfo, in[8])->tuples, dim->cheapest_total_path = P(const RelOptInfo, in[8])->cheapest_total_path;
		return U(dim);
	}
	if (in[1] == 7) {
		RelOptInfo *dim = P(RelOptInfo, in[2]);
		Path	   *sub = P(Path, in[3]);
		SubqueryScanPath *sp = ile_nd(sizeof(*sp), &(SubqueryScanPath) {.path.type = T_SubqueryScanPath, .path.pathtype = T_SubqueryScan, .path.parent = dim, .path.pathtarget = dim->reltarget, .path.parallel_safe = sub->parallel_safe, .path.rows = sub->rows, .path.startup_cost = sub->startup_cost, .path.total_cost = U64F(in[4]), .subpath = sub});
		return (dim->rows = sub->rows), (dim->pathlist = dim->cheapest_parameterized_paths = list_make1(sp)), (dim->cheapest_startup_path = dim->cheapest_total_path = (Path *) sp), U(sp);
	}
	if (in[1] == 8) {
		RestrictInfo *c = ile_nd(sizeof(*c), P(const RestrictInfo, in[2]));
		return (c->clause = P(Expr, in[3])), U(c);
	}
	return in[1] == 9 ? ((P(RelOptInfo, in[2])->baserestrictinfo = lappend(P(RelOptInfo, in[2])->baserestrictinfo, P(void, in[3]))), 0) : ((P(RestrictInfo, in[2])->is_pushed_down = in[3] != 0), (P(RestrictInfo, in[2])->pseudoconstant = in[4] != 0), 0);
}
static uint64 ile_op_ast(uint32 op, const uint64 *in, uint64 *out) {
	if (op <= 8)
		return op == 1 ? U(lappend(P(List, in[0]), P(void, in[1]))) : op == 2 ? U(lappend_int(P(List, in[0]), (int) in[1])) : op == 3 ? U(lappend_oid(P(List, in[0]), (Oid) in[1])) : op == 4 ? U(list_concat(P(List, in[0]), P(const List, in[1]))) : op == 5 ? U(list_copy(P(const List, in[0]))) : op == 6 ? (uint64) (int64) list_nth_int(P(const List, in[0]), (int) in[1]) : op == 7 ? ((list_nth_cell(P(List, in[0]), (int) in[1])->int_value = (int) in[2]), 0) : ((list_nth_cell(P(List, in[0]), (int) in[1])->ptr_value = P(void, in[2])), 0);
	if (op == 9 || op == 10) {
		List	   *l = NIL;
		int			n = op == 10 ? list_length(P(const List, in[0])) : (int) in[1];
		for (int i = 0; i < n; i++)
			if (op == 9)
				l = lappend_int(l, P(const int, in[0])[i]);
			else if (i < (int) in[2])
				P(int, in[1])[i] = list_nth_int(P(const List, in[0]), i);
		return op == 9 ? U(l) : (uint64) n;
	}
	if (op <= 23)
		return op == 11 ? U(makeVar((Index) in[0], (AttrNumber) in[1], (Oid) in[2], (int32) in[3], (Oid) in[4], (Index) in[5])) : op == 12 ? U(makeConst((Oid) in[0], (int32) in[1], (Oid) in[2], (int) in[3], (Datum) in[4], in[5] != 0, in[6] != 0)) : op == 13 ? U(makeString(pstrdup(P(const char, in[0])))) : op == 14 ? U(P(const String, in[0])->sval) : op == 15 ? ((P(Var, in[0])->varattno = P(Var, in[0])->varattnosyn = (AttrNumber) in[1]), 0) : op == 16 ? U(sift_agg_plain_var(P(const Node, in[0]))) : op == 17 ? (in[1] == 0 ? U(P(const PartitionPruneInfo, in[0])->prune_infos) : in[1] == 1 ? p2(out, U(P(const PartitionedRelPruneInfo, in[0])->initial_pruning_steps), U(P(const PartitionedRelPruneInfo, in[0])->exec_pruning_steps)) : U(P(const PartitionPruneStepOp, in[0])->exprs)) : op == 18 ? p3(out, U(P(const CoerceViaIO, in[0])->arg), P(const CoerceViaIO, in[0])->resulttype, P(const CoerceViaIO, in[0])->resultcollid) : op == 19 ? p8(out, U(P(const RestrictInfo, in[0])->clause), U(P(const RestrictInfo, in[0])->clause_relids), U(P(const RestrictInfo, in[0])->left_relids), U(P(const RestrictInfo, in[0])->right_relids), U(P(const RestrictInfo, in[0])->outer_relids), U(P(const RestrictInfo, in[0])->mergeopfamilies), (uint64) P(const RestrictInfo, in[0])->pseudoconstant | ((uint64) P(const RestrictInfo, in[0])->can_join << 1) | ((uint64) P(const RestrictInfo, in[0])->is_pushed_down << 2) | ((uint64) P(const RestrictInfo, in[0])->is_clone << 3), 0) : op == 20 ? p8(out, U(P(const EquivalenceClass, in[0])->ec_merged), U(P(const EquivalenceClass, in[0])->ec_relids), U(P(const EquivalenceClass, in[0])->ec_sources), U(P(const EquivalenceClass, in[0])->ec_members), P(const EquivalenceClass, in[0])->ec_collation, (uint64) P(const EquivalenceClass, in[0])->ec_has_const | ((uint64) P(const EquivalenceClass, in[0])->ec_has_volatile << 1) | ((uint64) sift_agg_std_ec_ops(P(const EquivalenceClass, in[0])) << 2), 0, 0) : op == 21 ? p3(out, P(const EquivalenceMember, in[0])->em_is_child, U(P(const EquivalenceMember, in[0])->em_expr), U(P(const EquivalenceMember, in[0])->em_relids)) : op == 22 ? p3(out, (uint64) P(const SpecialJoinInfo, in[0])->jointype, U(P(const SpecialJoinInfo, in[0])->syn_lefthand), U(P(const SpecialJoinInfo, in[0])->syn_righthand)) : (in[1] == 5 ? (bms_free(P(Bitmapset, in[0])), 0) : in[1] == 0 ? (uint64) bms_membership(P(const Bitmapset, in[0])) : in[1] == 1 ? bms_is_member((int) in[2], P(const Bitmapset, in[0])) : in[1] == 2 ? bms_overlap(P(const Bitmapset, in[0]), P(const Bitmapset, in[2])) : in[1] == 3 ? (uint64) bms_num_members(P(const Bitmapset, in[0])) : (uint64) (int64) bms_next_member(P(const Bitmapset, in[0]), (int) (int64) in[2]));
	if (op == 24) {
		Bitmapset  *attrs = P(Bitmapset, in[2]);
		return pull_varattnos(P(Node, in[0]), (Index) in[1], &attrs), U(attrs);
	}
	if (op <= 38)
		return op == 25 ? U(pull_var_clause(P(Node, in[0]), PVC_RECURSE_PLACEHOLDERS)) : op == 26 ? U(pull_varnos(P(PlannerInfo, in[0]), P(Node, in[1]))) : op == 27 ? U(extract_actual_clauses(P(List, in[0]), false)) : op == 28 ? p2(out, (uint64) (int64) FirstLowInvalidHeapAttributeNumber, (uint64) (int64) INDEX_VAR) : op == 29 ? U(P(const Plan, in[0])->targetlist) : op == 31 ? U(P(const PlaceHolderVar, in[0])->phexpr) : op == 32 ? U(&P(const SiftAggRelSource, in[0])[(int) in[1]]) : op == 33 ? U(CurrentMemoryContext) : op == 34 ? U(makeBoolExpr((BoolExprType) in[0], P(List, in[1]), -1)) : op == 35 ? U(makeFuncExpr((Oid) in[0], (Oid) in[1], P(List, in[2]), (Oid) in[3], (Oid) in[4], COERCE_EXPLICIT_CALL)) : op == 36 ? U(XMK(Param, .paramkind = (ParamKind) in[0], .paramid = (int) in[1], .paramtype = (Oid) in[2], .paramtypmod = (int32) in[3], .paramcollid = (Oid) in[4], .location = -1)) : op == 37 ? ile_ast_37(in, out) : (in[1] == 0 ? (set_opfuncid(P(OpExpr, in[0])), p4(out, P(OpExpr, in[0])->opfuncid, P(OpExpr, in[0])->opresulttype, P(OpExpr, in[0])->opcollid, P(OpExpr, in[0])->inputcollid)) : in[1] == 1 ? (set_sa_opfuncid(P(ScalarArrayOpExpr, in[0])), p3(out, P(ScalarArrayOpExpr, in[0])->opfuncid, P(ScalarArrayOpExpr, in[0])->inputcollid, U(P(ScalarArrayOpExpr, in[0])->args))) : in[1] == 4 ? (check_stack_depth(), 0) : in[1] == 11 ? (list_free(P(List, in[0])), 0) : in[1] == 2 ? U(eval_const_expressions(NULL, P(Node, in[0]))) : in[1] == 3 ? contain_nonstrict_functions(P(Node, in[0])) : in[1] == 5 ? IsInParallelMode() : in[1] == 6 ? IsTransactionState() : in[1] == 7 ? bms_is_subset(P(const Bitmapset, in[0]), P(const Bitmapset, in[2])) : in[1] == 8 ? bms_is_empty(P(const Bitmapset, in[0])) : in[1] == 9 ? list_member_int(P(const List, in[0]), (int) in[2]) : in[1] == 10 ? list_nth_oid(P(const List, in[0]), (int) in[2]) : in[1] == 12 ? U(list_make1(P(void, in[0]))) : in[1] == 13 ? U(list_make2(P(void, in[0]), P(void, in[2]))) : in[1] == 14 ? is_andclause(P(const void, in[0])) : in[1] == 15 ? U(get_tle_by_resno(P(List, in[0]), (AttrNumber) in[2])) : in[1] == 16 ? U(P(const RangeTblEntry, in[0])->securityQuals) : in[1] == 17 ? P(const FuncExpr, in[0])->funcvariadic : P(const FuncExpr, in[0])->funccollid);
	if (op == 39 && in[1] == 0) {
		Query		post = *P(const Query, in[0]);
		List	   *res = NIL;
		post.cteList = post.rtable = NIL, post.jointree = NULL, post.setOperations = NULL;
		return (void) query_tree_walker(&post, ile_list_child, &res, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES), U(res);
	}
	if (op == 40 && in[1] == 9) {
		if (in[2] == 3) {
			RelOptInfo *rel = ile_nd(sizeof(*rel), P(const RelOptInfo, in[0]));
			rel->pathlist = rel->ppilist = rel->partial_pathlist = rel->cheapest_parameterized_paths = rel->indexlist = NIL;
			rel->cheapest_startup_path = rel->cheapest_total_path = NULL;
			rel->baserestrictinfo = list_concat(list_copy(rel->baserestrictinfo), P(List, in[3]));
			foreach_ptr(IndexOptInfo, ix, P(const RelOptInfo, in[0])->indexlist) {
				IndexOptInfo *o = ile_nd(sizeof(*o), ix);
				o->rel = rel, rel->indexlist = lappend(rel->indexlist, o);
			}
			return set_baserel_size_estimates(P(PlannerInfo, in[4]), rel), check_index_predicates(P(PlannerInfo, in[4]), rel), U(rel);
		}
		if (in[2] == 4) {
			RelOptInfo *rr = ile_nd(sizeof(*rr), P(const IndexOptInfo, in[0])->rel);
			IndexOptInfo *ri = ile_nd(sizeof(*ri), P(const IndexOptInfo, in[0]));
			IndexClause *ic = MK(IndexClause, .rinfo = P(RestrictInfo, in[3]), .indexquals = list_make1(P(RestrictInfo, in[3])));
			ri->rel = rr, ri->indrestrictinfo = lappend(list_copy(ri->indrestrictinfo), P(RestrictInfo, in[3])), rr->baserestrictinfo = lappend(list_copy(rr->baserestrictinfo), P(RestrictInfo, in[3])), rr->rows = clamp_row_est(Min(rr->rows, U64F(in[5])));
			return p2(out, U(create_index_path(P(PlannerInfo, in[4]), ri, list_make1(ic), NIL, NIL, NIL, ForwardScanDirection, false, NULL, 1.0, false)), F64U(rr->baserestrictcost.per_tuple));
		}
		if (in[2] == 1) {
			OpExpr	   *c = ile_nd(sizeof(*c), P(const OpExpr, in[0]));
			return (c->args = P(List, in[3])), U(c);
		}
		ScalarArrayOpExpr *sa = in[2] == 0 && in[0] != 0 ? ile_nd(sizeof(*sa), P(const ScalarArrayOpExpr, in[0])) : XMK(ScalarArrayOpExpr, .opno = (Oid) in[0], .opfuncid = in[2] == 2 ? get_opcode((Oid) in[0]) : InvalidOid, .useOr = true, .inputcollid = (Oid) in[3], .location = -1);
		return (sa->args = P(List, in[in[2] == 2 ? 4 : 3])), U(sa);
	}
	if (op <= 44)
		return op == 39 ? (in[1] == 4 ? ((P(Var, in[0])->varnullingrels = NULL), (P(Var, in[0])->varno = 1), (P(Var, in[0])->varlevelsup = 0), 0) : in[1] == 5 ? (IsA(P(const Node, in[0]), Var) ? P(const Var, in[0])->varlevelsup : IsA(P(const Node, in[0]), Aggref) ? P(const Aggref, in[0])->agglevelsup : IsA(P(const Node, in[0]), GroupingFunc) ? P(const GroupingFunc, in[0])->agglevelsup : IsA(P(const Node, in[0]), PlaceHolderVar) ? P(const PlaceHolderVar, in[0])->phlevelsup : 0) : in[1] == 1 ? QTW_EXAMINE_RTES_BEFORE : in[1] == 2 ? (QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES | QTW_IGNORE_JOINALIASES) : in[1] == 3 ? U(P(const Var, in[0])->varnullingrels) : in[1] == 7 ? QTW_IGNORE_JOINALIASES : U(P(const RangeTblEntry, in[0])->eref != NULL ? P(const RangeTblEntry, in[0])->eref->aliasname : NULL)) : op == 40 ? (in[1] == 0 ? (ChangeVarNodes(P(Node, in[0]), (int) in[2], (int) in[3], 0), 0) : in[1] == 1 ? U(bms_make_singleton((int) in[0])) : in[1] == 2 ? U(bms_add_member(P(Bitmapset, in[0]), (int) in[2])) : in[1] == 3 ? bms_equal(P(const Bitmapset, in[0]), P(const Bitmapset, in[2])) : in[1] == 4 ? (uint64) bms_singleton_member(P(const Bitmapset, in[0])) : in[1] == 5 ? U(list_concat_copy(P(const List, in[0]), P(const List, in[2]))) : in[1] == 6 ? list_member(P(const List, in[0]), P(const void, in[2])) : in[1] == 7 ? U(list_append_unique_ptr(P(List, in[0]), P(void, in[2]))) : U(make_simple_restrictinfo(P(PlannerInfo, in[0]), P(Expr, in[2])))) : op == 41 ? (in[1] == 3 ? (IsA(P(const PlanState, in[0])->plan, IndexScan) ? p2(out, U(list_concat_copy(((const IndexScan *) P(const PlanState, in[0])->plan)->indexqualorig, P(const PlanState, in[0])->plan->qual)), U(RelationGetIndexPredicate(((const IndexScanState *) P(const PlanState, in[0]))->iss_RelationDesc))) : p2(out, U(list_concat(list_concat_copy(((const IndexOnlyScan *) P(const PlanState, in[0])->plan)->indexqual, ((const IndexOnlyScan *) P(const PlanState, in[0])->plan)->recheckqual), list_concat_copy(((const IndexOnlyScan *) P(const PlanState, in[0])->plan)->indexorderby, P(const PlanState, in[0])->plan->qual))), U(RelationGetIndexPredicate(((const IndexOnlyScanState *) P(const PlanState, in[0]))->ioss_RelationDesc)))) : in[1] == 5 ? ((P(Plan, in[0])->qual = lappend(P(Plan, in[0])->qual, P(void, in[2]))), 0) : in[1] == 0 ? p4(out, U(P(const Plan, in[0])->targetlist), U(P(const Plan, in[0])->lefttree), U(P(const Plan, in[0])->righttree), U(P(const Plan, in[0])->qual)) : in[1] == 1 ? (IsA(P(const Plan, in[0]), SubqueryScan) ? U(P(const SubqueryScan, in[0])->subplan) : IsA(P(const Plan, in[0]), Append) ? U(P(const Append, in[0])->appendplans) : (uint64) P(const Join, in[0])->jointype) : in[1] == 2 ? p2(out, U(P(const PlanState, in[0])->plan), U(P(const PlanState, in[0])->chgParam)) : in[1] == 4 ? p2(out, U(&P(CustomScanState, in[0])->ss.ps), U(P(CustomScanState, in[0])->custom_ps)) : in[1] == 6 ? p2(out, U(P(const FieldSelect, in[0])->arg), (uint64) (int64) P(const FieldSelect, in[0])->fieldnum) : in[1] == 7 ? U(P(const NullIfExpr, in[0])->args) : U(makeTargetEntry(P(Expr, in[0]), (AttrNumber) in[2], in[3] != 0 ? pstrdup(P(const char, in[3])) : NULL, in[4] != 0))) : op == 42 ? U(lcons(P(void, in[0]), P(List, in[1]))) : op == 43 ? U(list_delete_first(P(List, in[0]))) : (in[0] == 0 ? (IncrementVarSublevelsUp(P(Node, in[1]), (int) in[2], (int) in[3]), 0) : in[0] == 1 ? contain_vars_of_level(P(Node, in[1]), 1) : in[0] == 2 ? contain_var_clause(P(Node, in[1])) : in[0] == 3 ? contain_agg_clause(P(Node, in[1])) : in[0] == 4 ? contain_window_function(P(Node, in[1])) : in[0] == 5 ? list_member_ptr(P(const List, in[1]), P(const void, in[2])) : in[0] == 6 ? U(list_copy_head(P(const List, in[1]), (int) in[2])) : in[0] == 7 ? U(list_copy_tail(P(const List, in[1]), (int) in[2])) : in[0] == 8 ? U(list_append_unique(P(List, in[1]), P(void, in[2]))) : in[0] == 9 ? U(bms_add_members(P(Bitmapset, in[1]), P(const Bitmapset, in[2]))) : in[0] == 10 ? U(bms_union(P(const Bitmapset, in[1]), P(const Bitmapset, in[2]))) : in[0] == 11 ? U(bms_difference(P(const Bitmapset, in[1]), P(const Bitmapset, in[2]))) : in[0] == 12 ? U(bms_copy(P(const Bitmapset, in[1]))) : in[0] == 13 ? U(get_notclausearg(P(const Expr, in[1]))) : in[0] == 14 ? is_notclause(P(const void, in[1])) : in[0] == 15 ? is_orclause(P(const void, in[1])) : in[0] == 16 ? U(makeNullConst((Oid) in[1], (int32) in[2], (Oid) in[3])) : in[0] == 17 ? U(makeBoolConst(in[1] != 0, in[2] != 0)) : in[0] == 18 ? U(makeAlias(P(const char, in[1]), P(List, in[2]))) : in[0] == 19 ? U(makeFromExpr(P(List, in[1]), P(Node, in[2]))) : in[0] == 20 ? U(makeVarFromTargetEntry((Index) in[1], P(TargetEntry, in[2]))) : in[0] == 21 ? U(make_opclause((Oid) in[1], (Oid) in[2], false, P(Expr, in[3]), P(Expr, in[4]), InvalidOid, InvalidOid)) : in[0] == 22 ? op_hashjoinable((Oid) in[1], (Oid) in[2]) : match_index_to_operand(P(Node, in[1]), (int) in[2], P(IndexOptInfo, in[3])));
	if (op == 45 && in[0] == 2) {
		const Path *p = P(const Path, in[1]);
		NodeTag		t = nodeTag(p);
		const Path *sub = t == T_SubqueryScanPath ? ((const SubqueryScanPath *) p)->subpath : t == T_ProjectionPath ? ((const ProjectionPath *) p)->subpath : t == T_SortPath ? ((const SortPath *) p)->subpath : t == T_IncrementalSortPath ? ((const IncrementalSortPath *) p)->spath.subpath : t == T_GroupPath ? ((const GroupPath *) p)->subpath : t == T_AggPath ? ((const AggPath *) p)->subpath : t == T_UniquePath ? ((const UniquePath *) p)->subpath : t == T_LimitPath ? ((const LimitPath *) p)->subpath : t == T_MaterialPath ? ((const MaterialPath *) p)->subpath : t == T_MemoizePath ? ((const MemoizePath *) p)->subpath : t == T_BitmapHeapPath ? ((const BitmapHeapPath *) p)->bitmapqual : NULL;
		return p8(out, (uint64) (p->pathtype == T_FunctionScan) | ((uint64) (p->pathtype == T_SeqScan) << 1), U(sub), t == T_IndexPath ? U(((const IndexPath *) p)->indexinfo) : 0, U(p->pathkeys), t == T_NestPath || t == T_HashPath || t == T_MergePath ? U(((const JoinPath *) p)->outerjoinpath) : t == T_CustomPath ? U(((const CustomPath *) p)->custom_paths) : 0, t == T_NestPath || t == T_HashPath || t == T_MergePath ? U(((const JoinPath *) p)->innerjoinpath) : 0, t == T_IndexPath ? U(((const IndexPath *) p)->indexclauses) : 0, t == T_IndexPath ? (uint64) ((const IndexPath *) p)->indexscandir : 0);
	}
	if (op == 45)
		return in[0] == 0 ? ((in[2] != 0 ? (P(Var, in[1])->varno = P(Var, in[1])->varnosyn = (Index) in[3]) : 0), (in[4] != 0 ? (P(Var, in[1])->varattno = P(Var, in[1])->varattnosyn = (AttrNumber) in[5]) : 0), (in[6] != 0 ? (P(Var, in[1])->varlevelsup = (Index) in[7]) : 0), (P(Var, in[1])->varnullingrels = NULL), 0) : in[0] == 4 ? (in[2] == 5 ? ((P(RangeTblEntry, in[1])->rtekind = RTE_SUBQUERY), (P(RangeTblEntry, in[1])->relid = InvalidOid), (P(RangeTblEntry, in[1])->perminfoindex = 0), (P(RangeTblEntry, in[1])->subquery = NULL), (P(RangeTblEntry, in[1])->lateral = false), 0) : in[2] == 0 ? ((P(RangeTblEntry, in[1])->ctelevelsup += (Index) in[3]), 0) : in[2] == 1 ? ((P(RangeTblEntry, in[1])->securityQuals = NIL), 0) : in[2] == 2 ? ((P(RangeTblEntry, in[1])->functions = P(List, in[3])), 0) : in[2] == 3 ? ((P(RangeTblEntry, in[1])->perminfoindex = (Index) in[3]), 0) : in[2] == 4 ? ((P(RangeTblEntry, in[1])->inFromCl = in[3] != 0), 0) : in[2] == 6 ? U(P(RangeTblEntry, in[1])->joinaliasvars) : U(P(RangeTblEntry, in[1])->eref)) : in[0] == 6 ? (in[2] == 0 ? ((P(Query, in[1])->rtable = P(List, in[3])), 0) : in[2] == 1 ? ((P(Query, in[1])->rteperminfos = P(List, in[3])), 0) : in[2] == 2 ? ((P(Query, in[1])->jointree = P(FromExpr, in[3])), 0) : in[2] == 3 ? ((P(Query, in[1])->targetList = P(List, in[3])), 0) : in[2] == 4 ? ((P(Query, in[1])->sortClause = P(List, in[3])), 0) : in[2] == 5 ? ((P(Query, in[1])->distinctClause = P(List, in[3])), 0) : in[2] == 6 ? ((P(Query, in[1])->groupClause = P(List, in[3])), 0) : in[2] == 7 ? ((P(Query, in[1])->hasDistinctOn = in[3] != 0), 0) : in[2] == 8 ? ((P(Query, in[1])->limitCount = P(Node, in[3])), 0) : in[2] == 9 ? ((P(Query, in[1])->limitOffset = P(Node, in[3])), 0) : in[2] == 10 ? ((P(Query, in[1])->jointree->quals = P(Node, in[3])), 0) : ((P(Query, in[1])->windowClause = P(List, in[3])), (P(Query, in[1])->hasWindowFuncs = in[4] != 0), 0)) : in[0] == 8 ? ile_ast_45_make(in, out) : in[0] == 1 ? p3(out, P(const PlaceHolderVar, in[1])->phnullingrels == NULL, P(const PlaceHolderVar, in[1])->phlevelsup, U(P(const PlaceHolderVar, in[1])->phexpr)) : in[0] == 3 ? p3(out, (uint64) P(const IndexClause, in[1])->indexcol, P(const IndexClause, in[1])->lossy, U(P(const IndexClause, in[1])->indexquals)) : in[0] == 5 ? (uint64) (int64) (in[2] != 0 ? (P(FuncExpr, in[1])->location = -1) : P(FuncExpr, in[1])->location) : in[0] == 7 ? (in[2] == 0 ? ((P(TargetEntry, in[1])->expr = P(Expr, in[3])), 0) : in[2] == 1 ? ((P(TargetEntry, in[1])->resno = (AttrNumber) in[3]), 0) : U(P(TargetEntry, in[1])->resname)) : in[0] == 9 ? p6(out, (uint64) P(const SpecialJoinInfo, in[1])->jointype, U(P(const SpecialJoinInfo, in[1])->syn_righthand), U(P(const SpecialJoinInfo, in[1])->min_righthand), U(P(const SpecialJoinInfo, in[1])->min_lefthand), P(const SpecialJoinInfo, in[1])->ojrelid, bms_is_empty(P(const SpecialJoinInfo, in[1])->commute_above_l) && bms_is_empty(P(const SpecialJoinInfo, in[1])->commute_above_r) && bms_is_empty(P(const SpecialJoinInfo, in[1])->commute_below_l) && bms_is_empty(P(const SpecialJoinInfo, in[1])->commute_below_r)) : in[0] == 10 ? p4(out, P(const EquivalenceClass, in[1])->ec_broken, U(P(const EquivalenceClass, in[1])->ec_opfamilies), sift_agg_ec_equates(P(const EquivalenceClass, in[1])), U(P(const EquivalenceClass, in[1])->ec_members)) : in[0] == 11 ? p6(out, U(P(const PlannerInfo, in[1])->outer_join_rels), U(P(const PlannerInfo, in[1])->placeholder_list), U(P(const PlannerInfo, in[1])->processed_tlist), U(P(const PlannerInfo, in[1])->join_info_list), U(P(const PlannerInfo, in[1])->upper_targets[UPPERREL_FINAL]), U(P(const PlannerInfo, in[1])->simple_rel_array != NULL && P(const PlannerInfo, in[1])->simple_rel_array_size > 1 ? P(const PlannerInfo, in[1])->simple_rel_array[1] : NULL)) : in[0] == 12 ? p3(out, U(P(const IndexOptInfo, in[1])->sortopfamily), U(P(const IndexOptInfo, in[1])->reverse_sort), U(P(const IndexOptInfo, in[1])->nulls_first)) : in[0] == 13 ? p4(out, U(P(const RestrictInfo, in[1])->clause), U(P(const RestrictInfo, in[1])->required_relids), P(const RestrictInfo, in[1])->pseudoconstant, (uint64) P(const RestrictInfo, in[1])->has_clone | ((uint64) P(const RestrictInfo, in[1])->is_clone << 1) | ((uint64) P(const RestrictInfo, in[1])->is_pushed_down << 2)) : p2(out, (uint64) P(const BooleanTest, in[1])->booltesttype, U(P(const BooleanTest, in[1])->arg));
	return op == 46 ? U(((SiftAggLatSupersetFn) (uintptr_t) in[0])(P(const Bitmapset, in[1]), P(void, in[2]))) : op == 47 ? U(NameStr(TupleDescAttr(P(TupleDescData, in[0]), (int) in[1] - 1)->attname)) : op == 48 ? ((P(Path, in[0])->rows = U64F(in[1])), (P(Path, in[0])->startup_cost = U64F(in[2])), (P(Path, in[0])->total_cost = U64F(in[3])), 0) : op == 49 ? U(P(const GroupPathExtraData, in[0])->havingQual) : 0;
}
static uint64 ile_op_cat(uint32 op, const uint64 *in, uint64 *out) {
	if (op <= 114) {
		Oid			a = InvalidOid, b = InvalidOid;
		int32		m = -1;
		uint64		rv = 0;
		if (op == 105)
			return get_atttypetypmodcoll((Oid) in[0], (AttrNumber) in[1], &a, &m, &b), p3(out, a, (uint64) (int64) m, b);
		if (op == 112) {
			TypeCacheEntry *tc = lookup_type_cache((Oid) in[0], TYPECACHE_BTREE_OPFAMILY | TYPECACHE_CMP_PROC | TYPECACHE_HASH_PROC | TYPECACHE_HASH_EXTENDED_PROC | TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);
			return p8(out, tc->btree_opf, tc->btree_opintype, tc->cmp_proc, tc->hash_proc, tc->hash_extended_proc, tc->eq_opr, tc->lt_opr, tc->gt_opr);
		}
		if (op == 113) {
			TupleDesc	td = lookup_rowtype_tupdesc((Oid) in[0], -1);
			int			n = 0;
			for (int i = 0; i < td->natts; i++)
				if (!TupleDescAttr(td, i)->attisdropped && n < (int) in[2])
					P(Oid, in[1])[n++] = TupleDescAttr(td, i)->atttypid;
			ReleaseTupleDesc(td);
			return (uint64) n;
		}
		return op == 100 ? U(get_opname((Oid) in[0])) : op == 101 ? get_opclass_family(GetDefaultOpClass((Oid) in[0], BTREE_AM_OID)) : op == 102 ? op_in_opfamily((Oid) in[0], (Oid) in[1]) : op == 103 ? get_rel_relkind((Oid) in[0]) : op == 104 ? U(get_rel_name((Oid) in[0])) : op == 106 ? (uint64) (int64) get_attavgwidth((Oid) in[0], (AttrNumber) in[1]) : op == 107 ? p3(out, sift_catalog()->am, sift_catalog()->col_am, sift_catalog()->json_build_object_func) : op == 108 ? (in[0] == 0 ? sift_store_ops_any() : in[0] == 1 ? sift_db_has_extension() : in[0] == 2 ? U(sift_store_ops_for_oid((Oid) in[1], in[2] != 0)) : U(sift_store_order_ops((Oid) in[1], in[2] != 0))) : op == 109 ? (in[0] == 0 ? sift_agg_guc_independent_io_type((Oid) in[1]) : in[0] == 1 ? sift_agg_guc_independent_in_type((Oid) in[1]) : in[0] == 2 ? agg_coll_det((Oid) in[1]) : sift_agg_type_native((Oid) in[1])) : op == 110 ? U(get_func_name((Oid) in[0])) : op == 111 ? (in[0] == 0 ? (uint64) (uint8) get_typtype((Oid) in[1]) : in[0] == 1 ? get_range_subtype((Oid) in[1]) : in[0] == 2 ? get_multirange_range((Oid) in[1]) : in[0] == 3 ? type_is_range((Oid) in[1]) : in[0] == 4 ? type_is_multirange((Oid) in[1]) : in[0] == 5 ? type_is_array_domain((Oid) in[1]) : in[0] == 6 ? get_typsubscript((Oid) in[1], &a) : in[0] == 7 ? IsPolymorphicType((Oid) in[1]) : sift_base_type((Oid) in[1])) : (in[0] == 0 ? ((rv = get_op_hash_functions((Oid) in[1], &a, &b)), p3(out, rv, a, b)) : in[0] == 1 ? ((rv = get_compatible_hash_operators((Oid) in[1], NULL, &b)), p2(out, rv, b)) : in[0] == 2 ? (op_input_types((Oid) in[1], &a, &b), p2(out, a, b)) : in[0] == 3 ? U(get_mergejoin_opfamilies((Oid) in[1])) : get_opfamily_proc((Oid) in[1], (Oid) in[2], (Oid) in[3], (int16) in[4]));
	}
	if ((op == 115 && in[0] <= 2) || (op == 125 && in[0] == 6)) {
		HeapTuple	t = op == 125 ? SearchSysCache2(ATTNUM, ObjectIdGetDatum((Oid) in[1]), Int16GetDatum((int) in[2])) : SearchSysCache1(in[0] == 0 ? RELOID : in[0] == 1 ? OPFAMILYOID : PROCOID, ObjectIdGetDatum((Oid) in[1]));
		bool		res = HeapTupleIsValid(t) && (op == 125 ? ((Form_pg_attribute) GETSTRUCT(t))->attnotnull : in[0] == 0 ? ((Form_pg_class) GETSTRUCT(t))->relispopulated : in[0] == 1 ? ((Form_pg_opfamily) GETSTRUCT(t))->opfmethod == BTREE_AM_OID : (((Form_pg_proc) GETSTRUCT(t))->prolang == SQLlanguageId && ((Form_pg_proc) GETSTRUCT(t))->prokind == PROKIND_FUNCTION && !((Form_pg_proc) GETSTRUCT(t))->prosecdef && !((Form_pg_proc) GETSTRUCT(t))->proretset && !OidIsValid(((Form_pg_proc) GETSTRUCT(t))->prosupport) && ((Form_pg_proc) GETSTRUCT(t))->pronargs == (int) in[2] && heap_attisnull(t, Anum_pg_proc_proconfig, NULL)));
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		return res;
	}
	if (op == 116 && in[0] != 0) {
		Relation	rel = table_open((Oid) in[1], AccessShareLock);
		bool		inh = in[2] != 0, held = false, ri = !inh || rel->rd_rel->relkind == RELKIND_PARTITIONED_TABLE || !rel->rd_rel->relhassubclass;
		if (inh && rel->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
			foreach_oid(ch, find_all_inheritors(RelationGetRelid(rel), AccessShareLock, NULL))
				ri &= get_rel_relkind(ch) != RELKIND_FOREIGN_TABLE;
		foreach_oid(ix, ri ? RelationGetIndexList(rel) : NIL) {
			Relation	ir = index_open(ix, AccessShareLock);
			held |= ir->rd_index->indisvalid && heap_attisnull(ir->rd_indextuple, Anum_pg_index_indpred, NULL) && list_member(RelationGetIndexExpressions(ir), P(void, in[3]));
			index_close(ir, NoLock);
		}
		return table_close(rel, NoLock), held;
	}
	if (op == 118 && in[0] == 2) {
		text	   *t = DatumGetTextPP(P(const Const, in[1])->constvalue);
		pg_wchar   *wide;
		regex_t		re;
		int			rc;
		if (VARSIZE_ANY_EXHDR(t) > sift_limit(agg_pattern_bytes, 4096))
			return 0;
		wide = palloc_array(pg_wchar, VARSIZE_ANY_EXHDR(t) + 1);
		rc = pg_regcomp(&re, wide, pg_mb2wchar_with_len(VARDATA_ANY(t), wide, VARSIZE_ANY_EXHDR(t)), REG_ADVANCED | REG_NOSUB | (in[2] != 0 ? REG_ICASE : 0), (Oid) in[3]);
		pfree(wide);
		if (rc != REG_OKAY)
			return 0;
		return (rc = re.re_info & (REG_UBOUNDS | REG_UBACKREF | REG_ULOOKAROUND)), pg_regfree(&re), rc == 0;
	}
	if (op == 120 && in[0] != 0) {
		ErrorData  *e = sift_run_in_subxact((void (*) (void *)) (uintptr_t) in[1], P(void, in[2]), NULL, NULL, 0);
		return e ? (FreeErrorData(e), 1) : 0;
	}
	if (op == 125)
		return in[0] == 1 ? (RelationClose(P(RelationData, in[1])), 0) : in[0] == 13 ? (relation_close(P(RelationData, in[1]), (LOCKMODE) in[2]), 0) : in[0] == 14 ? p4(out, P(RelationData, in[1])->rd_rel->relhasindex, (uint64) (uint8) P(RelationData, in[1])->rd_rel->relkind, P(RelationData, in[1])->rd_rel->relhassubclass, P(RelationData, in[1])->rd_index != NULL ? P(RelationData, in[1])->rd_index->indrelid : 0) : in[0] == 15 ? p8(out, (uint64) P(RelationData, in[1])->rd_index->indisunique | ((uint64) P(RelationData, in[1])->rd_index->indimmediate << 1) | ((uint64) P(RelationData, in[1])->rd_index->indisvalid << 2) | ((uint64) P(RelationData, in[1])->rd_index->indislive << 3) | ((uint64) P(RelationData, in[1])->rd_index->indnullsnotdistinct << 4) | ((uint64) (!P(RelationData, in[1])->rd_index->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(P(RelationData, in[1])->rd_indextuple->t_data), TransactionXmin)) << 5) | ((uint64) heap_attisnull(P(RelationData, in[1])->rd_indextuple, Anum_pg_index_indpred, NULL) << 6), (uint64) P(RelationData, in[1])->rd_index->indnkeyatts, (uint64) P(RelationData, in[1])->rd_index->indnatts, 0, U(P(RelationData, in[1])->rd_index->indkey.values), U(P(RelationData, in[1])->rd_opfamily), U(P(RelationData, in[1])->rd_indcollation), P(RelationData, in[1])->rd_index->indrelid) : in[0] == 0 ? U(RelationIdGetRelation((Oid) in[1])) : in[0] == 2 ? U(RelationGetIndexList(P(RelationData, in[1]))) : in[0] == 3 ? U(RelationGetIndexPredicate(P(RelationData, in[1]))) : in[0] == 4 ? U(RelationGetIndexExpressions(P(RelationData, in[1]))) : in[0] == 5 ? U(find_inheritance_children((Oid) in[1], AccessShareLock)) : in[0] == 7 ? IndexGetRelation((Oid) in[1], true) : in[0] == 8 ? sift_relid_is_sift_table((Oid) in[1]) : in[0] == 9 ? sift_relid_relam((Oid) in[1]) : in[0] == 10 ? sift_scope_journal_managed((Oid) in[1]) : in[0] == 11 ? sift_att_notnull_validated((Oid) in[1], (AttrNumber) in[2]) : in[0] == 16 ? U(ile_rte_check_conjs(P(const RangeTblEntry, in[1]))) : in[0] == 17 ? F64U((double) sift_f4_datum_wide((Datum) in[1])) : in[0] == 18 ? sift_cte_float_agg_ok(P(const Aggref, in[1]), P(Query, in[2]), true) : U(relation_open((Oid) in[1], (LOCKMODE) in[2]));
	return op == 115 ? (in[0] == 3 ? ile_family_of_user((Oid) in[1]) : in[0] == 4 ? (func_volatile((Oid) in[1]) == PROVOLATILE_IMMUTABLE ? 0 : func_volatile((Oid) in[1]) == PROVOLATILE_STABLE ? 1 : 2) : in[0] == 5 ? get_func_retset((Oid) in[1]) : get_func_rettype((Oid) in[1])) : op == 116 ? U(has_subclass((Oid) in[1]) ? find_all_inheritors((Oid) in[1], AccessShareLock, NULL) : NIL) : op == 117 ? (in[0] == 0 ? (uint64) check_enable_rls((Oid) in[1], (Oid) in[2], true) : in[0] == 1 ? getRTEPermissionInfo(P(List, in[1]), P(RangeTblEntry, in[2]))->checkAsUser : ExecCheckPermissions(P(List, in[1]), P(List, in[2]), false)) : op == 118 ? (in[0] == 0 ? (GetConfigOption(P(const char, in[1]), true, false) != NULL && (GetConfigOptionFlags(P(const char, in[1]), true) & (GUC_SUPERUSER_ONLY | GUC_NO_SHOW_ALL | GUC_CUSTOM_PLACEHOLDER)) == 0) : in[0] == 1 ? (sift_agg_resolve_tz(P(const char, in[1])) != NULL) : sift_bm25_call_quiet((Oid) in[1], P(List, in[2]), P(const Query, in[3]))) : op == 119 ? U(ile_sql_body_queries(P(FuncExpr, in[0]))) : op == 120 ? DatumGetBool(OidFunctionCall1Coll((Oid) in[1], (Oid) in[2], ObjectIdGetDatum((Oid) in[3]))) : op == 121 ? agg_builtin_fid_raises((Oid) in[0], P(List, in[1]), (Oid) in[2], (Oid) in[3], (in[4] & 1) != 0, (int) (int32) (in[4] >> 32), (in[4] & 2) != 0, (in[4] & 4) != 0, P(Node, in[5]), P(List, in[6]), P(List, in[7]), (in[4] & 8) != 0) : op == 122 ? get_opcode((Oid) in[0]) : get_opfamily_member((Oid) in[0], (Oid) in[1], (Oid) in[2], (int16) in[3]);
}
static uint64 ile_op_plan(uint32 op, const uint64 *in, uint64 *out) {
	if (op <= 209) {
#if PG_VERSION_NUM < 180000
		if (op == 200)
			return p5(out, F64U(P(Path, in[0])->startup_cost), F64U(P(Path, in[0])->total_cost), F64U(sift_strip_disable_cost(P(Path, in[0])->startup_cost)), F64U(sift_strip_disable_cost(P(Path, in[0])->total_cost)), 1);
#endif
		return op == 200 ? p5(out, F64U(P(Path, in[0])->startup_cost), F64U(P(Path, in[0])->total_cost), F64U(P(Path, in[0])->startup_cost), F64U(P(Path, in[0])->total_cost), 0) : op == 201 ? ((P(Path, in[0])->startup_cost = U64F(in[1])), (P(Path, in[0])->total_cost = U64F(in[2])), 0) : op == 202 ? p6(out, F64U(cpu_operator_cost), F64U(cpu_tuple_cost), F64U(seq_page_cost), F64U(sift_f2_granule_rows()), ((uint64) enable_indexscan) | ((uint64) enable_bitmapscan << 1) | ((uint64) enable_indexonlyscan << 2) | ((uint64) parallel_leader_participation << 3) | ((uint64) sift_planning_without_sift_agg << 4) | ((uint64) (uint32) max_parallel_workers_per_gather << 32), (uint64) (int64) work_mem) : op == 203 ? p6(out, P(const IndexOptInfo, in[0])->relam, P(const IndexOptInfo, in[0])->indexoid, P(const IndexOptInfo, in[0])->pages, (uint64) (int64) P(const IndexOptInfo, in[0])->indexkeys[0], P(const IndexOptInfo, in[0])->opfamily != NULL ? P(const IndexOptInfo, in[0])->opfamily[0] : 0, (uint64) P(const IndexOptInfo, in[0])->hypothetical | ((uint64) (P(const IndexOptInfo, in[0])->indpred != NIL) << 1) | ((uint64) P(const IndexOptInfo, in[0])->predOK << 2)) : op == 204 ? p8(out, P(const RelOptInfo, in[0])->relid, P(const RelOptInfo, in[0])->pages, P(const RelOptInfo, in[0])->reltablespace, (uint64) (P(const RelOptInfo, in[0])->reloptkind == RELOPT_BASEREL) | ((uint64) P(const RelOptInfo, in[0])->consider_parallel << 1), F64U(P(const RelOptInfo, in[0])->tuples), F64U(P(const RelOptInfo, in[0])->rows), U(P(const RelOptInfo, in[0])->baserestrictinfo), U(P(const RelOptInfo, in[0])->joininfo)) : op == 205 ? p3(out, U(P(const RelOptInfo, in[0])->indexlist), P(const RelOptInfo, in[0])->reltarget != NULL ? U(P(const RelOptInfo, in[0])->reltarget->exprs) : 0, U(P(const RelOptInfo, in[0])->reltarget)) : op == 206 ? p6(out, U(P(const PlannerInfo, in[0])->all_baserels), U(P(const PlannerInfo, in[0])->join_info_list), U(P(const PlannerInfo, in[0])->eq_classes), P(const PlannerInfo, in[0])->glob->parallelModeOK, U(P(const PlannerInfo, in[0])->simple_rel_array), (uint64) P(const PlannerInfo, in[0])->simple_rel_array_size) : op == 207 ? U(planner_rt_fetch((Index) in[1], P(PlannerInfo, in[0]))) : op == 208 ? F64U(clauselist_selectivity(P(PlannerInfo, in[0]), P(List, in[1]), (int) in[2], JOIN_INNER, NULL)) : F64U(sift_dict_cost(P(IndexOptInfo, in[0]), P(List, in[1])));
	}
	if (op == 211 || (op == 225 && in[0] == 15)) {
		VariableStatData vd;
		bool		isdef = op != 211;
		double		nd;
		examine_variable(P(PlannerInfo, in[op == 211 ? 0 : 1]), P(Node, in[op == 211 ? 1 : 2]), 0, &vd);
		nd = (op == 211 || in[3] == 0 || HeapTupleIsValid(vd.statsTuple)) ? get_variable_numdistinct(&vd, &isdef) : 0.0;
		ReleaseVariableStats(vd);
		return F64U(op != 211 && isdef ? 0.0 : nd);
	}
	if (op <= 223) {
		Expr	   *q = NULL;
		Cost		a = 0, b = 0;
		int			n = 0;
		uint64		rv = 0;
		if (op == 219) {
			CustomPath *best = P(CustomPath, in[1]);
			CustomScan *cs = ile_nd(sizeof(*cs), &(CustomScan) {.scan.plan.type = T_CustomScan, .scan.plan.targetlist = P(List, in[2]), .scan.plan.qual = extract_actual_clauses(P(List, in[3]), false), .scan.plan.parallel_aware = best->path.parallel_aware, .scan.plan.parallel_safe = best->path.parallel_safe, .scan.scanrelid = P(RelOptInfo, in[0])->relid, .flags = best->flags, .custom_private = best->custom_private, .methods = P(const CustomScanMethods, in[4])});
			if (list_length(best->custom_private) > Max((int) in[5], (int) in[6]))
				sift_agg_collect_params((Node *) list_nth(best->custom_private, (int) in[5]), &cs->custom_exprs), sift_agg_collect_params((Node *) list_nth(best->custom_private, (int) in[6]), &cs->custom_exprs);
			return U(cs);
		}
		if (op == 222 && in[0] == 5) {
			PlannerInfo *kr = P(PlannerInfo, in[1]), kc = *kr;
			Query		qc = *kr->parse;
			RangeTblEntry *fc = copyObject(P(RangeTblEntry, in[3]));
			qc.rtable = list_copy(kr->parse->rtable), fc->functions = NIL, lfirst(list_nth_cell(qc.rtable, (int) in[2] - 1)) = fc, kc.parse = &qc;
			return agg_planned_query_may_raise(&kc);
		}
		if (op == 223) {
			MemoryContextCallback *cb = MemoryContextAllocZero(P(PlannerInfo, in[0])->planner_cxt, sizeof(*cb));
			return (*cb = (MemoryContextCallback) {.func = (MemoryContextCallbackFunction) (uintptr_t) in[1], .arg = P(void, in[0])}), MemoryContextRegisterResetCallback(P(PlannerInfo, in[0])->planner_cxt, cb), 0;
		}
		return op == 210 ? ((rv = sift_match_clause(P(Node, in[0]), P(IndexOptInfo, in[1]), &q)), p2(out, rv, U(q))) : op == 212 ? F64U(sift_agg_key_top_excess(P(PlannerInfo, in[0]), P(RelOptInfo, in[1]), (AttrNumber) in[2], U64F(in[3]), U64F(in[4]))) : op == 213 ? (in[0] == 5 ? (get_tablespace_page_costs((Oid) in[1], &a, NULL), F64U(a)) : F64U(in[0] == 0 ? clamp_row_est(U64F(in[1])) : in[0] == 1 ? sift_agg_index_prune(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), P(IndexOptInfo, in[3]), P(List, in[4])) : in[0] == 2 ? sift_agg_cold_share((BlockNumber) in[1]) : in[0] == 3 ? sift_agg_fetch_cost(in[1] != 0) : sift_agg_rel_read_cost(P(RelOptInfo, in[1])))) : op == 214 ? ((in[0] == 0 ? sift_agg_source_scan_price : sift_agg_source_filter_price)(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), P(const SiftAggRelSource, in[3]), (AttrNumber) in[4], &a, &b), p2(out, F64U(a), F64U(b))) : op == 215 ? ((rv = U(sift_agg_rel_sources_alloc(P(PlannerInfo, in[0]), P(RelOptInfo, in[1]), &n))), p2(out, rv, (uint64) n)) : op == 216 ? p6(out, P(const SiftAggRelSource, in[0])[(int) in[1]].reloid, P(const SiftAggRelSource, in[0])[(int) in[1]].heapoid, (uint64) P(const SiftAggRelSource, in[0])[(int) in[1]].is_table | ((uint64) sift_agg_source_usable(&P(const SiftAggRelSource, in[0])[(int) in[1]]) << 1), U(P(const SiftAggRelSource, in[0])[(int) in[1]].ix), U(&P(const SiftAggRelSource, in[0])[(int) in[1]].input), P(const SiftAggRelSource, in[0])[(int) in[1]].ix != NULL ? (uint64) (int64) sift_agg_lead_heap_att(P(const SiftAggRelSource, in[0])[(int) in[1]].ix) : 0) : op == 217 ? ((in[0] == 0 ? sift_agg_add_path(P(RelOptInfo, in[1]), &sift_agg_sip_path_methods, U64F(in[2]), U64F(in[3]), U64F(in[4]), NIL, P(List, in[5]), NIL) : add_partial_path(P(RelOptInfo, in[1]), sift_agg_make_parallel_path(P(RelOptInfo, in[1]), &sift_agg_sip_path_methods, U64F(in[2]), U64F(in[3]), U64F(in[4]), (int) in[6], NIL, P(List, in[5]), NIL))), 0) : op == 218 ? (uint64) compute_parallel_worker(P(RelOptInfo, in[0]), (double) Max((BlockNumber) in[1], (BlockNumber) 1), -1, max_parallel_workers_per_gather) : op == 220 ? ((P(CustomPath, in[1])->custom_private != NIL && list_length(linitial(P(CustomPath, in[1])->custom_private)) > 2 ? (P(PlannerInfo, in[0])->glob->relationOids = lappend_oid(lappend_oid(P(PlannerInfo, in[0])->glob->relationOids, (Oid) list_nth_int(linitial(P(CustomPath, in[1])->custom_private), 0)), (Oid) list_nth_int(linitial(P(CustomPath, in[1])->custom_private), 2))) : NIL), U(&sift_agg_sip_plan_methods)) : op == 221 ? (in[0] == 0 ? sift_agg_base_rel_ok(P(PlannerInfo, in[1]), P(RelOptInfo, in[2])) : in[0] == 1 ? agg_rinfos_may_raise(P(const List, in[1])) : agg_rte_has_rls(P(PlannerInfo, in[1]), P(const RangeTblEntry, in[2]))) : (in[0] == 3 ? (IsA(P(const Path, in[1]), NestPath) ? p4(out, (uint64) ((const NestPath *) P(const Path, in[1]))->jpath.jointype, U(((const NestPath *) P(const Path, in[1]))->jpath.joinrestrictinfo), U(((const NestPath *) P(const Path, in[1]))->jpath.innerjoinpath), U(((const NestPath *) P(const Path, in[1]))->jpath.outerjoinpath)) : p2(out, IsA(P(const Path, in[1]), MemoizePath) ? U(((const MemoizePath *) P(const Path, in[1]))->subpath) : 0, P(const Path, in[1])->parent != NULL ? U(P(const Path, in[1])->parent->relids) : 0)) : in[0] == 0 ? U(sift_agg_join_whole_input(P(Path, in[1]))) : in[0] == 1 ? U(sift_agg_guarded_qual(P(PlannerInfo, in[1]), P(const RelOptInfo, in[2]), P(const RestrictInfo, in[3]))) : in[0] == 2 ? U(fetch_upper_rel(P(PlannerInfo, in[1]), UPPERREL_FINAL, NULL) != NULL ? fetch_upper_rel(P(PlannerInfo, in[1]), UPPERREL_FINAL, NULL)->cheapest_total_path : NULL) : sift_agg_jsonb_expr_typeof_checked(P(PlannerInfo, in[1]), P(const RelOptInfo, in[2]), 1, P(const Expr, in[3]), P(const char, in[4])));
	}
	if (op == 224) {
		if (in[0] >= 1 && in[0] <= 3) {
			Cost		a = 0, b = 0;
			QualCost	qc;
			PathTarget	empty = {.exprs = NIL};
			RelOptInfo	filt = in[0] == 2 ? *P(RelOptInfo, in[2]) : (RelOptInfo) {0};
			if (in[0] == 3)
				return cost_qual_eval_node(&qc, P(Node, in[1]), P(PlannerInfo, in[2])), p2(out, F64U(qc.startup), F64U(qc.per_tuple));
			return (in[0] == 1 ? sift_agg_scan_cost(P(const SiftAggCostIn, in[1]), &a, &b) : ((filt.reltarget = &empty), sift_agg_scan_price(P(PlannerInfo, in[1]), in[6] != 0 ? &filt : P(RelOptInfo, in[2]), P(IndexOptInfo, in[3]), (AttrNumber) in[4], NIL, &a, &b))), p2(out, F64U(a), F64U(b));
		}
		return in[0] == 4 ? (sift_store_order_ops((Oid) in[1], true) != NULL ? (uint64) (int64) sift_store_order_ops((Oid) in[1], true)->lead_att((Oid) in[1], true) : 0) : in[0] == 5 ? F64U(in[1] == 0 ? sift_agg_table_prune(P(PlannerInfo, in[2]), (Index) in[3], P(List, in[4]), (AttrNumber) in[5]) : in[1] == 1 ? sift_agg_open_cost(P(PlannerInfo, in[2]), P(RelOptInfo, in[3]), P(const SiftAggSpec, in[4]), (Oid) in[5], true) : in[1] == 2 ? sift_agg_range_join_prune(P(PlannerInfo, in[2]), P(RelOptInfo, in[3]), NULL, P(const SiftAggSpec, in[4]), NULL, U64F(in[5])) : in[1] == 3 ? sift_agg_in_lists_cost(NULL, P(List, in[2])) : in[1] == 4 ? sift_agg_off_key_sel(P(PlannerInfo, in[2]), P(RelOptInfo, in[3]), (AttrNumber) in[4], U64F(in[5])) : sift_agg_dim_cost(P(PlannerInfo, in[2]), P(const Path, in[3]), NULL)) : in[0] == 0 ? sift_agg_index_owned(P(const IndexOptInfo, in[1])) : in[0] == 6 ? (uint64) sift_agg_spec_ncols_read(P(const SiftAggSpec, in[1])) : in[0] == 7 ? sift_agg_bq_runs_pg(P(const SiftAggInput, in[1]), P(const Expr, in[2])) : in[0] == 8 ? predicate_implied_by(P(List, in[1]), P(List, in[2]), false) : in[0] == 9 ? U(find_nonnullable_vars(P(Node, in[1]))) : in[0] == 10 ? sift_bm25_scans_only(P(Path, in[1])) : sift_nestloop_allowed(P(const RelOptInfo, in[1]));
	}
	if (op == 225) {
		if (in[0] == 7) {
			SpecialJoinInfo sj;
			JoinPathExtraData ex = {0};
			JoinCostWorkspace ws;
			PlannerInfo *root = P(PlannerInfo, in[1]);
			RelOptInfo *jrel = P(RelOptInfo, in[2]);
			Path	   *o = P(Path, in[3]), *ip = P(Path, in[4]);
			init_dummy_sjinfo(&sj, o->parent->relids, ip->parent->relids);
			ex.sjinfo = &sj, ex.restrictlist = generate_join_implied_equalities(root, jrel->relids, o->parent->relids, ip->parent, &sj);
			foreach_node(RestrictInfo, ri, list_concat_copy(o->parent->joininfo, ip->parent->joininfo))
				if (bms_is_subset(ri->required_relids, jrel->relids))
					ex.restrictlist = list_append_unique_ptr(ex.restrictlist, ri);
			return sift_initial_cost_nestloop(root, &ws, jrel, o, ip, &ex), U(create_nestloop_path(root, jrel, JOIN_INNER, &ws, &ex, o, ip, ex.restrictlist, NIL, NULL));
		}
		return in[0] == 8 ? (P(RangeTblEntry, in[2])->perminfoindex ? U(list_make1(copyObject(getRTEPermissionInfo(P(PlannerInfo, in[1])->parse->rteperminfos, P(RangeTblEntry, in[2]))))) : 0) : in[0] == 11 ? (SS_make_initplan_from_plan(P(PlannerInfo, in[1]), P(PlannerInfo, in[2]), create_plan(P(PlannerInfo, in[2]), fetch_upper_rel(P(PlannerInfo, in[2]), UPPERREL_FINAL, NULL)->cheapest_total_path), P(Param, in[3])), (llast_node(SubPlan, P(PlannerInfo, in[1])->init_plans)->subLinkType = ARRAY_SUBLINK), 0) : in[0] == 0 ? p8(out, (uint64) P(const RelOptInfo, in[1])->max_attr, U(P(const RelOptInfo, in[1])->notnullattnums), U(P(const RelOptInfo, in[1])->pathlist), U(P(const RelOptInfo, in[1])->subroot), U(P(const RelOptInfo, in[1])->cheapest_total_path), U(P(const RelOptInfo, in[1])->lateral_relids), F64U(P(const RelOptInfo, in[1])->baserestrictcost.per_tuple), U(P(const RelOptInfo, in[1])->relids)) : in[0] == 1 ? p8(out, (uint64) P(const IndexOptInfo, in[1])->unique | ((uint64) P(const IndexOptInfo, in[1])->immediate << 1) | ((uint64) P(const IndexOptInfo, in[1])->hypothetical << 2) | ((uint64) sift_index_nulls_not_distinct(P(const IndexOptInfo, in[1])) << 3), (uint64) P(const IndexOptInfo, in[1])->nkeycolumns, U(P(const IndexOptInfo, in[1])->indpred), U(P(const IndexOptInfo, in[1])->indexprs), U(P(const IndexOptInfo, in[1])->opfamily), U(P(const IndexOptInfo, in[1])->indexcollations), U(P(const IndexOptInfo, in[1])->rel), U(P(const IndexOptInfo, in[1])->indexkeys)) : in[0] == 2 ? p8(out, (uint64) (P(const Path, in[1])->param_info != NULL) | ((uint64) (P(const Path, in[1])->pathtype == T_Gather || P(const Path, in[1])->pathtype == T_GatherMerge) << 1) | ((uint64) sift_path_disabled(P(const Path, in[1])) << 2), F64U(P(const Path, in[1])->startup_cost), F64U(sift_strip_disable_cost(P(const Path, in[1])->total_cost)), F64U(disable_cost), F64U(P(const Path, in[1])->total_cost), F64U(P(const Path, in[1])->rows), P(const Path, in[1])->param_info != NULL ? U(PATH_REQ_OUTER(P(const Path, in[1]))) : 0, U(P(const Path, in[1])->parent)) : in[0] == 3 ? ile_create_index_paths(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), in[3] != 0) : in[0] == 4 ? U(create_seqscan_path(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), NULL, 0)) : in[0] == 5 ? (uint64) (int64) compare_path_costs(P(Path, in[1]), P(Path, in[2]), TOTAL_COST) : in[0] == 6 ? ile_dim_sample_entries((Oid) in[1], (Oid) in[2], (Datum) in[3], (Oid) in[4], (Oid) in[5], U64F(in[6]), (int) in[7], U64F(in[8])) : in[0] == 9 ? U(sift_subquery_planner(P(PlannerInfo, in[1])->glob, P(Query, in[2]), P(PlannerInfo, in[1]), P(const char, in[3]))) : in[0] == 10 ? U(SS_make_initplan_output_param(P(PlannerInfo, in[1]), (Oid) in[2], -1, (Oid) in[3])) : in[0] == 12 ? ((P(RelOptInfo, in[1])->rows = U64F(in[2])), 0) : in[0] == 13 ? ((P(RelOptInfo, in[1])->subroot = P(PlannerInfo, in[2])), 0) : (uint64) (int64) ArrayGetNItems(ARR_NDIM(P(ArrayType, in[1])), ARR_DIMS(P(ArrayType, in[1])));
	}
	if (op == 226) {
		if (in[0] == 2 || (in[0] == 3 && in[2] == 4) || in[0] == 9) {
			SiftStoreSchema sc = {0};
			if (in[0] == 2) {
				SiftAggRel	rel = sift_agg_plan_rel(P(AggPlan, in[1]));
				List	   *path = NIL;
				return (rel.numeric_paths = true), (sift_agg_json_read(&rel, P(Expr, in[2]), P(SiftAggCol, in[3])) || sift_agg_json_map_member(&rel, P(Expr, in[2]), P(SiftAggCol, in[3]), &path));
			}
			if (in[0] == 3) {
				bool		ok = P(const SiftStoreOps, in[1])->schema != NULL && P(const SiftStoreOps, in[1])->jsonb != NULL && P(const SiftStoreOps, in[1])->jsonb->paths_exact != NULL && P(const SiftStoreOps, in[1])->jsonb->float8_paths_bounded != NULL && P(const SiftStoreOps, in[1])->jsonb->recordset_exact != NULL && P(const SiftStoreOps, in[1])->schema((Oid) in[3], false, &sc) && sc.leaves != NULL;
				return p2(out, ok, U(sc.leaves));
			}
			AggPlan    *p = P(AggPlan, in[1]);
			const SiftAggRelSource *s = P(const SiftAggRelSource, in[2]);
			return (p->relid = s->reloid), (p->index = s->ix), (p->tab_att = s->part_att), (s->is_table ? sift_agg_plan_table(p, s->reloid) : !sift_agg_index_owned(s->ix) ? 0 : (sift_agg_plan_index(p, P(RelationData, in[3])), p->ops != NULL));
		}
		return in[0] == 0 ? p8(out, U(P(const AggPlan, in[1])->root), U(P(const AggPlan, in[1])->rel), U(P(const AggPlan, in[1])->pg_input), P(const AggPlan, in[1])->relid, U(P(const AggPlan, in[1])->index), U(P(const AggPlan, in[1])->ops), (uint64) P(const AggPlan, in[1])->is_table | ((uint64) (P(const AggPlan, in[1])->ops != NULL && P(const AggPlan, in[1])->ops->jsonb != NULL && P(const AggPlan, in[1])->ops->jsonb->paths_exact != NULL) << 1) | ((uint64) (P(const AggPlan, in[1])->ops != NULL && P(const AggPlan, in[1])->ops->jsonb != NULL && P(const AggPlan, in[1])->ops->jsonb->recordset_exact != NULL) << 2), U(P(const AggPlan, in[1])->leaves.schema)) : in[0] == 1 ? p4(out, U(&P(const AggPlan, in[1])->spec), U(P(const AggPlan, in[1])->spec.ext), U(P(const AggPlan, in[1])->xseed), U(P(const AggPlan, in[1])->test_dims)) : in[0] == 3 ? (in[2] == 0 ? P(const SiftStoreOps, in[1])->jsonb->paths_exact(P(RelationData, in[3]), in[4] != 0, P(const Bitmapset, in[5])) : in[2] == 1 ? P(const SiftStoreOps, in[1])->jsonb->float8_paths_bounded(P(RelationData, in[3]), in[4] != 0, P(const Bitmapset, in[5]), U64F(in[6])) : in[2] == 2 ? P(const SiftStoreOps, in[1])->jsonb->recordset_exact(P(RelationData, in[3]), in[4] != 0, (int) in[5], P(const Bitmapset, in[6])) : (P(const SiftStoreOps, in[1])->jsonb->path_declared != NULL && P(const SiftStoreOps, in[1])->jsonb->path_declared((Oid) in[3], false, (int) in[4], P(const List, in[5])))) : in[0] == 4 ? U(sift_agg_member_path(P(const SiftAggSpec, in[1]), (int) in[2])) : in[0] == 5 ? ((*P(SiftAggCol, in[3]) = sift_agg_member_col(P(const SiftAggSpec, in[1]), (int) in[2])), 0) : in[0] == 6 ? ((*P(SiftAggCol, in[5]) = sift_agg_vatt_col((int) in[1], (int) in[2], (Oid) in[3], (int) in[4])), 0) : in[0] == 7 ? U(sift_agg_plan_json_vars(P(AggPlan, in[1]), P(const Expr, in[2]), true)) : p4(out, (uint64) P(const SiftColSchema, in[1])->ncols, (uint64) (int64) P(const SiftColSchema, in[1])->cols[(int) in[2]].attno, (uint64) P(const SiftColSchema, in[1])->cols[(int) in[2]].kind | ((uint64) P(const SiftColSchema, in[1])->cols[(int) in[2]].type << 8) | ((uint64) (P(const SiftColSchema, in[1])->cols[(int) in[2]].parent >= 0) << 16) | ((uint64) (int64) P(const SiftColSchema, in[1])->cols[(int) in[2]].parent << 24), U(P(const SiftColSchema, in[1])->cols[(int) in[2]].path));
	}
	if (in[0] <= 4 || in[0] == 6) {
		List	   *l = NIL;
		bool		ns = false;
		uint64		rv = 0;
		if (in[0] == 3) {
			MemoryContextCallback *cb = MemoryContextAllocZero(P(MemoryContextData, in[1]), sizeof(*cb));
			return (*cb = (MemoryContextCallback) {.func = (MemoryContextCallbackFunction) (uintptr_t) in[2], .arg = P(void, in[3])}), MemoryContextRegisterResetCallback(P(MemoryContextData, in[1]), cb), 0;
		}
		if (in[0] == 4) {
			RelOptInfo *fin = fetch_upper_rel(P(PlannerInfo, in[1]), UPPERREL_FINAL, NULL);
			if (in[2] != 0)
				set_cheapest(fin);
			return p3(out, U(fin), U(fin->pathlist), U(fin->cheapest_total_path));
		}
		if (in[0] == 6)
			return sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, ((const AggRefusal[]) {AGG_REFUSE_JOIN, AGG_REFUSE_JSON_ORDER, AGG_REFUSE_WHERE})[in[1]], ((const SiftAggRefusalCat[]) {SAGG_RCAT_BUDGET, SAGG_RCAT_EVAL_ORDER, SAGG_RCAT_CHILD_UNAVAIL, SAGG_RCAT_SHAPE})[in[2]], P(const char, in[3])), 0;
		return in[0] == 0 ? ((rv = U(sift_agg_doc_chain(P(const Expr, in[1]), &l))), p2(out, rv, U(l))) : in[0] == 1 ? ((void) query_tree_walker(P(Query, in[1]), sift_agg_collect_queries_walker, &l, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES), U(l)) : ((rv = U(sift_agg_join_key_op(P(const RestrictInfo, in[1]), &ns))), p2(out, rv, ns));
	}
	return in[0] == 5 ? (in[1] == 0 ? U(create_empty_pathtarget()) : in[1] == 1 ? (add_column_to_pathtarget(P(PathTarget, in[2]), P(Expr, in[3]), 0), 0) : in[1] == 2 ? (add_new_column_to_pathtarget(P(PathTarget, in[2]), P(Expr, in[3])), 0) : (set_pathtarget_cost_width(P(PlannerInfo, in[2]), P(PathTarget, in[3])), 0)) : in[0] == 7 ? (sift_agg_lateral_register(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), P(Plan, in[3])), 0) : in[0] == 8 ? (uint64) (int64) sift_agg_join_role(P(const SiftAggJoinShape, in[1]), P(const Var, in[2])) : in[0] == 9 ? (uint64) (int64) sift_agg_join_expr_role(P(const SiftAggJoinShape, in[1]), P(const Node, in[2])) : in[0] == 10 ? (uint64) (int64) sift_agg_join_closing_dim(P(const SiftAggJoinShape, in[1])) : in[0] == 11 ? sift_agg_join_add_dim(P(SiftAggJoinShape, in[1]), P(Bitmapset, in[2]), (SiftAggJoinMode) in[3]) : in[0] == 12 ? sift_agg_join_add_key_expr_mode(P(SiftAggJoinDim, in[1]), P(const Node, in[2]), P(const Var, in[3]), P(const Node, in[4]), (Oid) in[5], (Oid) in[6], in[7] != 0) : in[0] == 13 ? sift_agg_join_unique_on_keys(P(PlannerInfo, in[1]), P(const SiftAggJoinDim, in[2])) : in[0] == 14 ? U(sift_agg_make_query(P(List, in[1]), P(List, in[2]), P(List, in[3]), P(Node, in[4]), P(List, in[5]))) : in[0] == 15 ? U(sift_agg_single_rel_query(P(RangeTblEntry, in[1]), P(List, in[2]), P(Node, in[3]), P(List, in[4]))) : in[0] == 16 ? U(sift_agg_rtr((Index) in[1])) : in[0] == 17 ? U(sift_agg_tlist_add(P(List *, in[1]), P(Expr, in[2]), in[3] != 0 ? pstrdup(P(const char, in[3])) : NULL, in[4] != 0)) : in[0] == 18 ? U(sift_agg_sort_clause(P(Query, in[1]), P(TargetEntry, in[2]))) : in[0] == 19 ? sift_agg_key_types_agree((Oid) in[1], (Oid) in[2], (Oid) in[3]) : in[0] == 20 ? sift_agg_dim_rel_ok(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), (int) in[3]) : in[0] == 21 ? F64U(sift_agg_read_cost(P(PlannerInfo, in[1]), P(const Path, in[2]), P(const RelOptInfo, in[3]))) : in[0] == 22 ? F64U(sift_agg_dim_cost(P(PlannerInfo, in[1]), P(const Path, in[2]), P(const RelOptInfo, in[3]))) : in[0] == 23 ? F64U(sift_agg_probe_run_cost(P(const Path, in[1]))) : in[0] == 24 ? sift_agg_pgexpr_plan_ok(P(PlannerInfo, in[1]), P(const Expr, in[2])) : in[0] == 25 ? sift_agg_unnest_exists_rte(P(const RangeTblEntry, in[1]), P(const SubPlan, in[2]), P(SiftAggElemRte, in[3])) : in[0] == 26 ? sift_agg_unnest_array_ok(P(PlannerInfo, in[1]), P(const RelOptInfo, in[2]), P(const Expr, in[3])) : in[0] == 27 ? sift_agg_exists_has_subplan_param(P(const Node, in[1]), P(const SubPlan, in[2])) : in[0] == 28 ? U(create_projection_path(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), P(Path, in[3]), P(PathTarget, in[4]))) : in[0] == 29 ? U(sift_create_sorted_unique_path(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), P(Path, in[3]), (int) in[4], U64F(in[5]))) : in[0] == 30 ? F64U((double) tbm_calculate_entries((Size) work_mem * 1024)) : in[0] == 31 ? U(GetMemoryChunkContext(P(void, in[1]))) : U(generate_join_implied_equalities(P(PlannerInfo, in[1]), P(Bitmapset, in[2]), P(Bitmapset, in[3]), P(RelOptInfo, in[4]), NULL));
}
static uint64 ile_op_datum(uint32 op, const uint64 *in, uint64 *out) {
	if (op == 324) {
		int32		len = 0;
		const char *sp = NULL;
		if (in[0] == 0) {
			JsonPath   *jp = DatumGetJsonPathP(P(const Const, in[1])->constvalue);
			return (jp->header & JSONPATH_LAX) ? (jspInit(P(JsonPathItem, in[2]), jp), 1) : 0;
		}
		return in[0] == 1 ? jspGetNext(P(JsonPathItem, in[1]), P(JsonPathItem, in[2])) : in[0] == 2 ? (jspGetArg(P(JsonPathItem, in[1]), P(JsonPathItem, in[2])), 0) : in[0] == 3 ? (jspGetLeftArg(P(JsonPathItem, in[1]), P(JsonPathItem, in[2])), jspGetRightArg(P(JsonPathItem, in[1]), P(JsonPathItem, in[3])), 0) : ((sp = (P(JsonPathItem, in[1])->type == jpiKey || P(JsonPathItem, in[1])->type == jpiString) ? jspGetString(P(JsonPathItem, in[1]), &len) : NULL), p4(out, P(JsonPathItem, in[1])->type, jspHasNext(P(JsonPathItem, in[1])), U(sp), (uint64) len));
	}
	if (op == 302 || op == 303 || op == 304) {
		JsonPathItem k, *v = P(JsonPathItem, in[0]);
		JsonbValue	jv;
		int32		len = 0;
		const char *sp = NULL;
		if (op == 302) {
			const JsonbValue *jbv = P(const JsonbValue, in[0]);
			return (jbv->type != jbvString && jbv->type != jbvNumeric && jbv->type != jbvBool && jbv->type != jbvNull) ? 0 : ((*P(Lit, in[1]) = jbv->type == jbvString ? (Lit) {'s', jbv->val.string.val, jbv->val.string.len, NULL, false} : jbv->type == jbvNumeric ? (Lit) {'n', NULL, 0, jbv->val.numeric, false} : jbv->type == jbvBool ? (Lit) {'b', NULL, 0, NULL, jbv->val.boolean} : (Lit) {'z', NULL, 0, NULL, false}), 1);
		}
		if (op == 304)
			return (v->type == jpiCurrent && jspGetNext(v, &k) && k.type == jpiKey && !jspHasNext(&k)) ? ((sp = jspGetString(&k, &len)), U(pnstrdup(sp, len))) : 0;
		if (jspHasNext(v))
			return 0;
		if (v->type == jpiVariable)
			return in[1] != 0 && ((sp = jspGetString(v, &len)), getKeyJsonValueFromContainer((JsonbContainer *) &P(const Jsonb, in[1])->root, sp, len, &jv) != NULL) && ile_op_datum(302, (const uint64[]) {U(&jv), in[2]}, out);
		return (v->type != jpiString && v->type != jpiNumeric && v->type != jpiBool && v->type != jpiNull) ? 0 : ((sp = v->type == jpiString ? jspGetString(v, &len) : NULL), (*P(Lit, in[2]) = v->type == jpiString ? (Lit) {'s', sp, len, NULL, false} : v->type == jpiNumeric ? (Lit) {'n', NULL, 0, jspGetNumeric(v), false} : v->type == jpiBool ? (Lit) {'b', NULL, 0, NULL, jspGetBool(v)} : (Lit) {'z', NULL, 0, NULL, false}), 1);
	}
	if (op == 305 || op == 306 || op == 307 || op == 309) {
		if (op == 305) {
			Node	   *vars = sift_strip_relabel(P(Node, in[0]));
			Jsonb	   *jb = (IsA(vars, Const) && !((Const *) vars)->constisnull) ? DatumGetJsonbP(((Const *) vars)->constvalue) : NULL;
			return jb ? p2(out, JB_ROOT_IS_OBJECT(jb), JB_ROOT_IS_OBJECT(jb) && JB_ROOT_COUNT(jb) > 0 ? U(jb) : 0) : p2(out, 0, 0);
		}
		if (op == 306) {
			ArrayType  *a = P(ArrayType, in[0]);
			int16		len;
			bool		bv, *nl = NULL;
			char		al;
			Datum	   *el = NULL;
			int			cnt = 0;
			return get_typlenbyvalalign(ARR_ELEMTYPE(a), &len, &bv, &al), deconstruct_array(a, ARR_ELEMTYPE(a), len, bv, al, &el, &nl, &cnt), p3(out, U(el), U(nl), (uint64) cnt);
		}
		if (op == 307) {
			ArrayType  *a = DatumGetArrayTypeP((Datum) in[0]);
			return p2(out, U(a), (Pointer) a != DatumGetPointer((Datum) in[0]));
		}
		const Param *p = P(const Param, in[0]);
		Datum		val = 0;
		bool		nl = false;
		if (p->paramkind == PARAM_EXTERN)
			return in[1] == 0 ? 1 : !sift_agg_param_value(P(ParamListInfoData, in[1]), p, &val, &nl) ? 0 : ((out[1] = (uint64) val), nl ? 2 : 3);
		if (p->paramkind != PARAM_EXEC || in[2] == 0 || !P(EState, in[2])->es_param_exec_vals)
			return p->paramkind == PARAM_EXEC && in[2] == 0;
		if (P(EState, in[2])->es_param_exec_vals[p->paramid].execPlan)
			ExecSetParamPlan(P(EState, in[2])->es_param_exec_vals[p->paramid].execPlan, GetPerTupleExprContext(P(EState, in[2])));
		return (out[1] = (uint64) P(EState, in[2])->es_param_exec_vals[p->paramid].value), P(EState, in[2])->es_param_exec_vals[p->paramid].isnull ? 2 : 3;
	}
	if (op <= 315) {
		if (op == 312 || op == 314) {
			const struct varlena *v = op == 312 ? (const struct varlena *) DatumGetByteaPP(P(const Const, in[0])->constvalue) : pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) in[0]));
			return p2(out, U(VARDATA_ANY(v)), (uint64) VARSIZE_ANY_EXHDR(v));
		}
		if (op == 313) {
			bytea	   *map = palloc(VARHDRSZ + (Size) in[1]);
			SET_VARSIZE(map, VARHDRSZ + (Size) in[1]);
			return memcpy(VARDATA(map), P(const void, in[0]), (Size) in[1]), U(makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(map), false, false));
		}
		return op == 300 ? p3(out, P(const Const, in[0])->consttype, P(const Const, in[0])->constisnull, P(const Const, in[0])->constisnull ? 0 : P(const Const, in[0])->constbyval ? (uint64) P(const Const, in[0])->constvalue : (uint64) DatumGetUInt32(hash_bytes((const unsigned char *) DatumGetPointer(P(const Const, in[0])->constvalue), datumGetSize(P(const Const, in[0])->constvalue, false, P(const Const, in[0])->constlen)))) : op == 301 ? (uint64) DatumGetUInt32(hash_bytes((const unsigned char *) P(const String, in[0])->sval, strlen(P(const String, in[0])->sval))) : op == 308 ? (uint64) sift_int_key((Oid) in[0], (Datum) in[1]) : op == 310 ? U(P(const Const, in[0])->constisnull ? NULL : DatumGetTextPP(P(const Const, in[0])->constvalue)) : op == 311 ? U(TextDatumGetCString(P(const Const, in[0])->constvalue)) : U(DatumGetUUIDP((Datum) in[0])->data);
	}
	if (op == 316 || op == 317) {
		if (op == 316) {
			const FuncExpr *f = P(const FuncExpr, in[0]);
			Datum		r = f->funcresulttype == TEXTOID ? OidFunctionCall2(f->funcid, TimestampGetDatum((int64) in[2]), ((Const *) lsecond(f->args))->constvalue) : OidFunctionCall2(f->funcid, ((Const *) linitial(f->args))->constvalue, TimestampGetDatum((int64) in[2]));
			int			c = f->funcresulttype == TEXTOID ? strcmp(TextDatumGetCString(r), TextDatumGetCString((Datum) in[1])) : f->funcresulttype == NUMERICOID ? DatumGetInt32(DirectFunctionCall2(numeric_cmp, r, (Datum) in[1])) : (DatumGetFloat8(r) > DatumGetFloat8((Datum) in[1])) - (DatumGetFloat8(r) < DatumGetFloat8((Datum) in[1]));
			return (uint64) (int64) ((c > 0) - (c < 0));
		}
		static const char *const unit[] = {NULL, "year", "month", "day", "hour", "minute"};
		int			w = (int) in[1];
		Timestamp	x = (Timestamp) in[2];
		if (in[3] == 0)
			return (uint64) DatumGetTimestamp(DirectFunctionCall2((Oid) in[0] == TIMESTAMPOID ? timestamp_trunc : timestamptz_trunc, CStringGetTextDatum(unit[w]), TimestampGetDatum(x)));
		Interval	iv = {.time = w == 4 ? USECS_PER_HOUR : w == 5 ? USECS_PER_MINUTE : 0, .day = w == 3, .month = w == 1 ? 12 : w == 2};
		Timestamp	step = DatumGetTimestamp(DirectFunctionCall2((Oid) in[0] == TIMESTAMPOID ? timestamp_pl_interval : timestamptz_pl_interval, TimestampGetDatum(x), PointerGetDatum(&iv)));
		Timestamp	next = DatumGetTimestamp(DirectFunctionCall2((Oid) in[0] == TIMESTAMPOID ? timestamp_trunc : timestamptz_trunc, CStringGetTextDatum(unit[w]), TimestampGetDatum(step)));
		return (uint64) (next > x ? next : step);
	}
	if (op == 318 || op == 319) {
		if (op == 318) {
			struct pg_tm tm = {0};
			fsec_t		fsec = 0;
			return p2(out, timestamp2tm((int64) in[0], NULL, &tm, &fsec, NULL, NULL) == 0, (uint64) (int64) tm.tm_year);
		}
		pg_time_t	pt = timestamptz_to_time_t((int64) in[0]), end = timestamptz_to_time_t((int64) in[1]), bnd = 0;
		long int	bef = 0, aft = 0;
		int			bdst = 0, adst = 0, n = 0;
		while (pt <= end && pg_next_dst_boundary(&pt, &bef, &bdst, &bnd, &aft, &adst, session_timezone) == 1 && bnd <= end) {
			if (aft < bef && n >= (int) in[3])
				return (uint64) (int64) -1;
			pt = bnd, (aft < bef ? (void) (P(Timestamp, in[2])[n++] = time_t_to_timestamptz(bnd)) : (void) 0);
		}
		return (uint64) n;
	}
	if (op == 322) {
		if (in[1] == 4) {
			Jsonb	   *j = DatumGetJsonbP(P(const Const, in[0])->constvalue);
			uint64		fl = (uint64) JB_ROOT_IS_OBJECT(j) | ((uint64) JB_ROOT_IS_SCALAR(j) << 1);
			return ((Pointer) j != DatumGetPointer(P(const Const, in[0])->constvalue) ? (pfree(j), fl) : fl);
		}
		if (in[1] == 6) {
			RangeType  *r = DatumGetRangeTypeP(P(const Const, in[0])->constvalue);
			TypeCacheEntry *tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO);
			RangeBound	lo, hi;
			bool		em = false;
			if (!tc || !tc->rngelemtype || tc->rngelemtype->type_id != (Oid) in[2])
				return 0;
			return range_deserialize(tc, r, &lo, &hi, &em), p4(out, 1, (uint64) em | ((uint64) lo.infinite << 1) | ((uint64) lo.inclusive << 2) | ((uint64) hi.infinite << 3) | ((uint64) hi.inclusive << 4) | ((uint64) (!em && !lo.infinite && (Oid) in[2] == DATEOID && DATE_NOT_FINITE(DatumGetDateADT(lo.val))) << 5) | ((uint64) (!em && !hi.infinite && (Oid) in[2] == DATEOID && DATE_NOT_FINITE(DatumGetDateADT(hi.val))) << 6), (uint64) lo.val, (uint64) hi.val);
		}
		return in[1] == 0 ? p3(out, (uint64) (int64) DatumGetDateADT(P(const Const, in[0])->constvalue), DATE_IS_NOBEGIN(DatumGetDateADT(P(const Const, in[0])->constvalue)), DATE_IS_NOEND(DatumGetDateADT(P(const Const, in[0])->constvalue))) : in[1] == 1 ? p2(out, (uint64) DatumGetTimestamp(P(const Const, in[0])->constvalue), TIMESTAMP_NOT_FINITE(DatumGetTimestamp(P(const Const, in[0])->constvalue))) : in[1] == 2 ? p4(out, INTERVAL_NOT_FINITE(DatumGetIntervalP(P(const Const, in[0])->constvalue)), (uint64) (int64) DatumGetIntervalP(P(const Const, in[0])->constvalue)->month, (uint64) (int64) DatumGetIntervalP(P(const Const, in[0])->constvalue)->day, (uint64) DatumGetIntervalP(P(const Const, in[0])->constvalue)->time) : in[1] == 3 ? p2(out, !DATE_NOT_FINITE(GetSQLCurrentDate()), (uint64) (int64) GetSQLCurrentDate()) : p2(out, U(VARDATA_ANY(DatumGetTextPP(P(const Const, in[0])->constvalue))), (uint64) VARSIZE_ANY_EXHDR(DatumGetTextPP(P(const Const, in[0])->constvalue)));
	}
	return op == 320 ? (uint64) P(const Const, in[0])->constvalue : op == 321 ? p6(out, (uint64) (int64) (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE), (uint64) (int64) (DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1), (uint64) (int64) (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1), (uint64) USECS_PER_DAY, (uint64) MIN_TIMESTAMP, (uint64) END_TIMESTAMP) : (uint64) BTCommuteStrategyNumber((StrategyNumber) in[0]);
}
static uint64 ile_op_exec(uint32 op, const uint64 *in, uint64 *out) {
	if (op <= 408) {
		SiftStoreStats st = {0};
		const SiftColCardStats *cs = op == 408 ? sift_card_col(P(const SiftCardStatsView, in[0]), (uint32) in[1]) : NULL;
		return op == 400 ? U(MemoryContextSwitchTo(P(MemoryContextData, in[0]))) : op == 401 ? U(in[0] != 0 ? MemoryContextAlloc(P(MemoryContextData, in[0]), (Size) in[1]) : palloc((Size) in[1])) : op == 402 ? U(in[0] != 0 ? MemoryContextAllocZero(P(MemoryContextData, in[0]), (Size) in[1]) : palloc0((Size) in[1])) : op == 403 ? (pfree(P(void, in[0])), 0) : op == 404 ? (in[3] != 0 ? ((P(SiftRsOwned, in[0])->ptr = NULL), 0) : U(sift_rs_own(P(MemoryContextData, in[0]), P(void, in[1]), (void (*) (void *)) (uintptr_t) in[2]))) : op == 405 ? (in[0] == 2 ? (MemoryContextReset(P(MemoryContextData, in[1])), 0) : in[0] == 3 ? (MemoryContextDelete(P(MemoryContextData, in[1])), 0) : in[0] == 0 ? U(sift_mem_allocset_create(P(MemoryContextData, in[1]), in[2] == 0 ? "sift agg sip" : in[2] == 1 ? "sift agg sip par" : in[2] == 2 ? "sift agg text" : "sift agg text recheck")) : U(AllocSetContextCreateInternal(CurrentMemoryContext, in[1] == 0 ? "sift periodic calendar" : "sift agg sip rescan", ALLOCSET_SMALL_SIZES))) : op == 406 ? (in[0] == 0 ? (sift_agg_topn_upper_paths(P(PlannerInfo, in[1]), (UpperRelationKind) in[2], P(RelOptInfo, in[3]), P(RelOptInfo, in[4]), P(void, in[5])), sift_agg_window_upper_paths(P(PlannerInfo, in[1]), (UpperRelationKind) in[2], P(RelOptInfo, in[3]), P(RelOptInfo, in[4]), P(void, in[5])), sift_agg_first_upper_paths(P(PlannerInfo, in[1]), (UpperRelationKind) in[2], P(RelOptInfo, in[3]), P(RelOptInfo, in[4]), P(void, in[5])), sift_agg_stream_upper_paths(P(PlannerInfo, in[1]), (UpperRelationKind) in[2], P(RelOptInfo, in[3]), P(RelOptInfo, in[4]), P(void, in[5])), 0) : ((in[0] == 1 ? sift_agg_two_upper_paths(P(PlannerInfo, in[1]), (UpperRelationKind) in[2], P(RelOptInfo, in[3]), P(RelOptInfo, in[4]), P(void, in[5])) : sift_agg_batch_agg_paths(P(PlannerInfo, in[1]), P(RelOptInfo, in[2]), P(RelOptInfo, in[3]), P(GroupPathExtraData, in[4]))), 0)) : op == 408 ? (cs != NULL ? p5(out, 1, cs->total_rows, cs->null_rows, (uint64) cs->min_i64, (uint64) cs->max_i64) : 0) : in[0] == 7 ? (P(const SiftStoreOps, in[1])->par->source_plan(P(EState, in[2]), P(const SiftAggInput, in[3]), P(SiftParPlan, in[4])), 0) : in[0] == 0 ? P(const SiftStoreOps, in[1])->leaf_holds((Oid) in[2], in[3] != 0, (int) in[4], (SiftAggClass) in[5]) : in[0] == 1 ? P(const SiftOrderOps, in[1])->sorted_by((Oid) in[2], in[3] != 0, P(const int, in[4]), (int) in[5]) : in[0] == 2 ? (P(const SiftStoreOps, in[1])->card_view != NULL ? U(P(const SiftStoreOps, in[1])->card_view((Oid) in[2], in[3] != 0)) : 0) : in[0] == 3 ? (uint64) (int64) (P(const SiftStoreOps, in[1])->card_leaf != NULL ? P(const SiftStoreOps, in[1])->card_leaf((Oid) in[2], (int) in[3]) : -1) : in[0] == 4 ? F64U(P(const SiftStoreOps, in[1])->stats((Oid) in[2], in[3] != 0, &st) ? (in[4] != 0 ? st.addr_frac : st.row_frac) : 0.0) : in[0] == 5 ? U(sift_store_ops_require((Oid) in[1], in[2] != 0)->open(P(EState, in[3]), P(const SiftAggInput, in[4]), P(const SiftAggVexpr, in[5]), in[6] != 0)) : (P(const SiftStoreOps, in[1])->par != NULL && P(const SiftStoreOps, in[1])->par->source_plan != NULL);
	}
	if (op <= 412) {
		CustomScanState *css = P(CustomScanState, in[0]);
		const CustomScan *cs = op == 412 && in[1] == 2 ? P(const CustomScan, in[0]) : op == 412 && in[1] == 0 ? (const CustomScan *) css->ss.ps.plan : NULL;
		return op == 409 ? (in[0] == 1 ? (sift_agg_derive_unpack(P(SiftAggSpec, in[1]), P(const List, in[2]), (int) in[3]), 0) : in[0] == 3 ? (sift_agg_part_prune_unpack(P(List, in[1]), P(SiftAggSpec, in[2])), 0) : in[0] == 8 ? (sift_agg_bind_params(P(SiftAggSpec, in[1]), P(ParamListInfoData, in[2])), 0) : in[0] == 0 ? U(sift_agg_derive_pack(P(List, in[1]), P(const SiftAggSpec, in[2]))) : in[0] == 2 ? U(sift_agg_part_prune_pack(P(const SiftAggSpec, in[1]))) : in[0] == 4 ? U(sift_agg_marker_pack(P(const SiftAggMarker, in[1]))) : in[0] == 5 ? U(sift_agg_marker_unpack(P(const List, in[1]))) : in[0] == 6 ? U(sift_agg_scope_route_pack(P(const SiftAggScopeRoute, in[1]))) : in[0] == 7 ? U(sift_agg_scope_route_unpack(P(const List, in[1]))) : P(const ParamListInfoData, in[1])->numParams) : op == 410 ? (in[0] == 3 ? (sift_agg_input_bind(P(SiftAggInput, in[1]), P(EState, in[2])), 0) : in[0] == 0 ? (uint64) (int64) sift_agg_input_add_var(P(SiftAggInput, in[1]), P(const Var, in[2])) : in[0] == 1 ? (uint64) (int64) sift_agg_input_add_text(P(SiftAggInput, in[1]), P(const Var, in[2])) : in[0] == 2 ? (uint64) (int64) sift_agg_input_add_value(P(SiftAggInput, in[1]), P(const Var, in[2])) : in[0] == 4 ? sift_agg_vexpr_quals(P(MemoryContextData, in[1]), P(const List, in[2]), (Index) in[3], P(ParamListInfoData, in[4]), P(SiftAggInput, in[5]), P(SiftAggVexpr, in[6])) : (uint64) sift_agg_vec_datum(P(const SiftVec, in[1]), (uint16) in[2], (Oid) in[3], (int16) in[4], P(bool, in[5]))) : op == 411 ? (in[0] == 1 ? (table_close(P(RelationData, in[1]), (LOCKMODE) in[2]), 0) : in[0] == 3 ? (index_close(P(RelationData, in[1]), (LOCKMODE) in[2]), 0) : in[0] == 6 ? ile_stmt(0, P(RelationData, in[1])) : in[0] == 0 ? U(table_open((Oid) in[1], (LOCKMODE) in[2])) : in[0] == 2 ? U(index_open((Oid) in[1], (LOCKMODE) in[2])) : in[0] == 4 ? p3(out, RelationGetRelid(P(RelationData, in[1])), (uint64) RelationGetNumberOfAttributes(P(RelationData, in[1])), U(RelationGetDescr(P(RelationData, in[1])))) : p3(out, TupleDescAttr(P(TupleDescData, in[1]), (int) in[2] - 1)->atttypid, TupleDescAttr(P(TupleDescData, in[1]), (int) in[2] - 1)->attisdropped, TupleDescAttr(P(TupleDescData, in[1]), (int) in[2] - 1)->attnotnull)) : (in[1] == 0 ? p8(out, U(((SiftRsScanState *) css)->rs), U(cs), U(css->ss.ss_currentRelation), U(css->ss.ps.state), U(css->ss.ss_ScanTupleSlot), U(css->ss.ps.ps_ExprContext), U(cs->custom_private), cs->scan.plan.parallel_aware) : in[1] == 1 ? ((((SiftRsScanState *) css)->rs = P(void, in[2])), 0) : in[1] == 2 ? p3(out, U(cs->scan.plan.targetlist), U(cs->scan.plan.qual), cs->scan.scanrelid) : in[1] == 3 ? p3(out, U(P(EState, in[0])->es_query_cxt), U(P(EState, in[0])->es_snapshot), U(P(EState, in[0])->es_param_list_info)) : in[1] == 4 ? U(P(ExprContext, in[0])->ecxt_per_tuple_memory) : in[1] == 5 ? U(ExecInitQual(P(List, in[0]), NULL)) : (sift_cscan_rescan(css), 0));
	}
	if (op == 413) {
		bool		nl = false;
		uint64		rv = 0;
		if (in[0] == 7) {
			TupleTableSlot *sl = P(TupleTableSlot, in[1]);
			ExecClearTuple(sl);
			memset(sl->tts_isnull, true, sl->tts_tupleDescriptor->natts * sizeof(bool));
			for (int i = 0; i < (int) in[5]; i++)
				sl->tts_values[P(const AttrNumber, in[2])[i] - 1] = P(const Datum, in[3])[i], sl->tts_isnull[P(const AttrNumber, in[2])[i] - 1] = P(const bool, in[4])[i];
			return U(ExecStoreVirtualTuple(sl));
		}
		return in[0] == 4 ? ((rv = (uint64) slot_getattr(P(TupleTableSlot, in[1]), (AttrNumber) in[2], &nl)), p2(out, rv, nl)) : in[0] == 0 ? U(sift_table_beginscan(P(RelationData, in[1]), P(SnapshotData, in[2]), 0, NULL)) : in[0] == 1 ? U(table_slot_create(P(RelationData, in[1]), NULL)) : in[0] == 2 ? table_scan_getnextslot(P(TableScanDescData, in[1]), ForwardScanDirection, P(TupleTableSlot, in[2])) : in[0] == 3 ? ((P(ExprContext, in[1])->ecxt_scantuple = P(TupleTableSlot, in[2])), in[3] == 0 || ExecQual(P(ExprState, in[3]), P(ExprContext, in[1]))) : in[0] == 5 ? (ile_stmt(3, P(ExprContext, in[1])), ile_stmt(4, NULL)) : (ExecDropSingleTupleTableSlot(P(TupleTableSlot, in[1])), table_endscan(P(TableScanDescData, in[2])), 0);
	}
	if (op == 414)
		return in[0] == 6 ? (in[2] == 0 ? (sift_agg_explain_index(P(ExplainState, in[1]), (Oid) in[3], in[4] != 0), 0) : in[2] == 1 ? (ExplainPropertyList("Lookup Joins", list_make1(get_rel_name((Oid) in[3])), P(ExplainState, in[1])), 0) : in[2] == 2 ? (ExplainPropertyInteger("Join Key Filters", NULL, 1, P(ExplainState, in[1])), 0) : in[2] == 3 ? (ExplainPropertyUInteger("Rows Reread From Heap", NULL, in[3], P(ExplainState, in[1])), 0) : in[2] == 4 ? (sift_agg_explain_count(P(ExplainState, in[1]), P(const char, in[3]), (int64) in[4]), 0) : P(ExplainState, in[1])->analyze) : in[0] == 0 ? U(sift_agg_source_open((Oid) in[1], in[2] != 0, (LOCKMODE) in[3], P(SiftAggInput, in[4]))) : in[0] == 1 ? (sift_agg_source_enter(P(RelationData, in[1]), in[2] != 0, P(SnapshotData, in[3])), 0) : in[0] == 2 ? (sift_agg_source_close(P(RelationData, in[1]), in[2] != 0, (LOCKMODE) in[3]), 0) : in[0] == 3 ? sift_sip_budget_bytes() : in[0] == 4 ? sift_sip_is_empty(P(const SiftSipFilter, in[1])) : p2(out, P(const SiftSipFilter, in[1])->n_blocks, P(const SiftSipFilter, in[1])->key_type);
	if (op == 415) {
		ItemPointerData tid;
		float4		sc = 0;
		if (in[0] == 2) {
			List	   *qs = P(List, in[2]);
			SiftQuery **q = palloc(Max(list_length(qs), 1) * sizeof(SiftQuery *));
			int			n = 0;
			foreach_node(Const, c, qs) {
				if (c->constisnull)
					return 0;
				q[n++] = sift_state_query(P(SiftIndexState, in[1]), VARDATA_ANY(DatumGetTextPP(c->constvalue)), VARSIZE_ANY_EXHDR(DatumGetTextPP(c->constvalue)));
			}
			return U(sift_plan_bind(P(SiftIndexState, in[1]), q, n, (int) in[3]));
		}
		return in[0] == 11 ? (sift_rank_next(P(SiftRanker, in[1]), &tid, &sc) ? ((*P(SiftKey, in[2]) = sift_f2_tid(&tid)), (*P(float4, in[3]) = sc), 1) : 0) : in[0] == 0 ? U(sift_state_open(P(RelationData, in[1]), P(MemoryContextData, in[2]))) : in[0] == 1 ? sift_agg_spec_reads_score(P(const SiftAggSpec, in[1])) : in[0] == 3 ? sift_plan_recheck_needed(P(const SiftPlan, in[1])) : in[0] == 4 ? U(sift_rank_begin(P(SiftPlan, in[1]), 0, (SiftVerifyFn) (uintptr_t) in[2], P(void, in[3]))) : in[0] == 5 ? U(sift_iter_begin(P(SiftPlan, in[1]))) : in[0] == 6 ? sift_iter_next(P(SiftMatchIter, in[1]), P(SiftPageMatch, in[2])) : in[0] == 7 ? U(sift_hybrid_begin(P(MemoryContextData, in[1]), SIFT_HYB_BM25_TO_COL, &agg_text_store, (Size) work_mem * 1024 / 2, NULL, NULL)) : in[0] == 8 ? sift_hybrid_b_chunk(P(SiftHybridRun, in[1]), (SiftHybridHitFn) (uintptr_t) in[2], P(void, in[3]), in[4] != 0) : in[0] == 9 ? U(P(SiftHybridRun, in[1])->br) : sift_match_page_next(P(SiftPageMatch, in[1]), P(int, in[2]), P(SiftKey, in[3]));
	}
	if (in[0] == 4)
		return in[1] == 0 ? (sift_agg_input_init_table(P(SiftAggInput, in[2]), P(RelationData, in[3])), 0) : in[1] == 1 ? (sift_agg_input_init_info(P(SiftAggInput, in[2]), P(IndexOptInfo, in[3])), 0) : in[1] == 2 ? (sift_agg_input_init_rel(P(SiftAggInput, in[2]), P(RelationData, in[3])), 0) : in[1] == 3 ? (ile_stmt(1, P(RelationData, in[2])), ile_stmt(2, NULL)) : in[1] == 4 ? (sift_quarantine_net(P(RelationData, in[2]), sift_meta_peek_format(P(RelationData, in[2])).flags), ile_stmt(0, P(RelationData, in[2]))) : in[1] == 5 ? IsolationIsSerializable() : in[1] == 6 ? (PredicateLockRelation(P(RelationData, in[2]), P(SnapshotData, in[3])), 0) : in[1] == 7 ? (UpdateChangedParamSet(P(PlanState, in[2]), P(Bitmapset, in[3])), 0) : (ExecReScan(P(PlanState, in[2])), 0);
	if (in[0] == 0) {
		SiftVis    *vis = palloc0(sizeof(SiftVis));
		return sift_vis_begin(vis, P(RelationData, in[1]), P(SnapshotData, in[3]), P(RelationData, in[2]), sift_plan_dir_version(P(const SiftPlan, in[4]))), p4(out, U(vis), U(BuildIndexInfo(P(RelationData, in[2]))), U(CreateExecutorState()), U(table_slot_create(P(RelationData, in[1]), NULL)));
	}
	if (in[0] == 1 || in[0] == 2) {
		ItemPointerData tid;
		text	   *doc = NULL;
		bool		ok;
		if (in[0] == 1)
			ItemPointerSet(&tid, (BlockNumber) in[7], (OffsetNumber) in[8]);
		ok = sift_vis_fetch(P(SiftVis, in[1]), in[0] == 1 ? &tid : P(ItemPointerData, in[6]), P(TupleTableSlot, in[in[0] == 1 ? 5 : 4]));
		if (ok)
			doc = sift_bm25_slot_doc(P(RelationData, in[2]), P(RelationData, in[3]), P(IndexInfo, in[in[0] == 1 ? 4 : 7]), P(TupleTableSlot, in[in[0] == 1 ? 5 : 4]), P(EState, in[in[0] == 1 ? 6 : 5]));
		ResetPerTupleExprContext(P(EState, in[in[0] == 1 ? 6 : 5]));
		return in[0] == 1 ? (doc != NULL && sift_plan_recheck(P(SiftPlan, in[9]), doc)) : p2(out, ok && doc != NULL, U(doc));
	}
	return (in[1] ? (sift_rank_end(P(SiftRanker, in[1])), 0) : 0), (in[2] ? (sift_iter_end(P(SiftMatchIter, in[2])), 0) : 0), (in[3] ? (ExecDropSingleTupleTableSlot(P(TupleTableSlot, in[3])), FreeExecutorState(P(EState, in[4])), sift_vis_end(P(SiftVis, in[5])), 0) : 0), (in[6] ? (sift_hybrid_end(P(SiftHybridRun, in[6])), 0) : 0), (in[7] ? (sift_state_close(P(SiftIndexState, in[7])), 0) : 0), 0;
}
SiftStatus sift_ile_pg_op(uint32 op, const uint64 *in, uint64 *out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		out[0] = op < 100 ? ile_op_ast(op, in, out) : op < 200 ? ile_op_cat(op, in, out) : op < 300 ? ile_op_plan(op, in, out) : op < 400 ? ile_op_datum(op, in, out) : ile_op_exec(op, in, out);
	} SIFT_HOST_CATCH();
	return st;
}
/* ---- 3. PWT Fast Leaves & PG/Plan Dispatchers ---- */
extern uint64 sift_pwt_fast(uint32 op, uint64 a0, uint64 a1, uint64 a2);
extern SiftStatus sift_pwt_pg_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err), sift_pwt_plan_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err);
static const SiftResourceId pwt_phase_res[18] = {sift_resource_id(agg_parallel_fold, batch_growth_visits, count), sift_resource_id(agg_parallel_fold, batch_to_local_visits, count), sift_resource_id(agg_parallel_fold, scan_into_visits, count), sift_resource_id(agg_parallel_fold, par_scan_morsel_visits, count), sift_resource_id(agg_parallel_stream, node_begin_visits, count), sift_resource_id(agg_parallel_rows, scan_reserved_rows_visits, count), sift_resource_id(agg_parallel_stream, write_page_visits, count), sift_resource_id(agg_parallel_stream, delete_units_visits, count), sift_resource_id(agg_parallel_stream, stream_units_visits, count), sift_resource_id(agg_parallel_stream, reader_visits, count), sift_resource_id(table_delta_coverage, par_read_cdview_visits, count), sift_resource_id(agg_parallel_stream, contains_dead_visits, count), sift_resource_id(agg_parallel_stream, begin_unit_visits, count), sift_resource_id(agg_parallel_stream, locate_visits, count), sift_resource_id(agg_parallel_distinct, dist_out_new_visits, count), sift_resource_id(agg_parallel_distinct, dist_export_visits, count), sift_resource_id(agg_topn_execute, topn_run_visits, count), SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens};
uint64 sift_pwt_fast(uint32 op, uint64 a0, uint64 a1, uint64 a2) {
	if (op == 3) {
		if (a0 == 0)
			SpinLockInit(P(slock_t, a1));
		else if (a0 == 1)
			SpinLockAcquire(P(slock_t, a1));
		else
			SpinLockRelease(P(slock_t, a1));
		return 0;
	}
	if (op == 4) {
		pg_read_barrier();
		return 0;
	}
	if (op == 18) {
		const CustomScanState *node = P(const CustomScanState, a0);
		const EState *es = node->ss.ps.state;
		return p4(P(uint64, a1), U(((const CustomScan *) node->ss.ps.plan)->custom_private), U(node->ss.ss_ScanTupleSlot), U(es), U(node->ss.ps.ps_ExprContext)), P(uint64, a1)[4] = U(node->ss.ps.chgParam), p4(P(uint64, a1) + 5, es ? U(es->es_query_cxt) : 0, es ? U(es->es_snapshot) : 0, es ? U(es->es_param_list_info) : 0, es ? (uint64) (es->es_instrument != 0) : 0), 0;
	}
	if (op == 20) {
		SiftParMemBudget *b = P(SiftParMemBudget, a0);
		if (a1 >= 1 && a1 <= 3)
			return (uint64) (a1 == 1 ? sift_par_budget_join(b, (uint32) a2) : a1 == 2 ? sift_par_budget_leave(b, (uint32) a2) : sift_par_budget_close(b, (uint32) a2));
		SiftPhaseInputs in = sift_phase_inputs();
		SiftBoundValue gr;
		in.budget = sift_bound_value(b->total_budget), in.shared = sift_bound_value(pg_atomic_read_u64((pg_atomic_uint64 *) &b->reserved_bytes) - b->leader_bytes), in.leader = sift_bound_value(b->leader_bytes), in.active = sift_bound_value(0), in.consumers = sift_bound_value(b->slots);
		gr = sift_resource_bound(SIFT_RESOURCE_agg_group_hash_admit_grant_bytes, &in);
		return (sift_resources[SIFT_RESOURCE_agg_group_hash_admit_grant_bytes].phase == SIFT_PHASE_agg_group_hash_admit && gr.known && gr.value >= SIFT_PAR_MIN_SHARE_BYTES) ? gr.value : 0;
	}
	return op == 1 ? U(MemoryContextGetParent(P(MemoryContextData, a0))) : op == 2 ? U(GetMemoryChunkContext(P(void, a0))) : op == 5 ? ((void) (a0 < 17 ? (sift_phase_visit(pwt_phase_res[a0]), 0) : 0), a0 < 18 ? (uint64) pwt_phase_res[a0] : (uint64) SIFT_PHASE_agg_topn_f2_expand) : op == 6 ? ((a1 == 0 ? (void) ExecClearTuple(P(TupleTableSlot, a0)) : (void) ExecStoreVirtualTuple(P(TupleTableSlot, a0))), 0) : op == 7 ? (uint64) (int64) list_length(P(const List, a0)) : op == 8 ? U(list_nth(P(const List, a0), (int) a1)) : op == 9 ? (uint64) (int64) list_nth_int(P(const List, a0), (int) a1) : op == 10 ? (a1 == 1 ? (a0 != 0 ? (uint64) T_WindowFunc : (uint64) T_Invalid) : a0 == 0 ? 0 : IsA(P(const Node, a0), Var) ? 1 : IsA(P(const Node, a0), Const) ? 2 : IsA(P(const Node, a0), Param) ? 3 : IsA(P(const Node, a0), OpExpr) ? 4 : IsA(P(const Node, a0), FuncExpr) ? 5 : IsA(P(const Node, a0), NullTest) ? 6 : IsA(P(const Node, a0), ScalarArrayOpExpr) ? 7 : IsA(P(const Node, a0), CaseExpr) ? 8 : IsA(P(const Node, a0), RelabelType) ? 9 : IsA(P(const Node, a0), CoerceViaIO) ? 10 : IsA(P(const Node, a0), PlaceHolderVar) ? 11 : IsA(P(const Node, a0), TargetEntry) ? 12 : IsA(P(const Node, a0), WindowFunc) ? 13 : IsA(P(const Node, a0), Aggref) ? 14 : IsA(P(const Node, a0), CustomPath) ? 15 : IsA(P(const Node, a0), SubqueryScanPath) ? 16 : IsA(P(const Node, a0), ProjectionPath) ? 17 : IsA(P(const Node, a0), MemoizePath) ? 18 : IsA(P(const Node, a0), LimitPath) ? 19 : IsA(P(const Node, a0), SortPath) ? 20 : IsA(P(const Node, a0), IncrementalSortPath) ? 21 : IsA(P(const Node, a0), GatherPath) ? 22 : IsA(P(const Node, a0), GatherMergePath) ? 23 : IsA(P(const Node, a0), NestPath) ? 24 : IsA(P(const Node, a0), IndexPath) ? 25 : 255) : op == 11 ? (a1 == 0 ? (uint64) IsMVCCSnapshot(P(SnapshotData, a0)) : (uint64) sift_path_disabled(P(const Path, a0))) : op == 12 ? (uint64) VARSIZE(P(const void, a0)) : op == 13 ? U(strVal(P(void, a0))) : op == 14 ? (uint64) (int64) RelationGetNumberOfAttributes(P(RelationData, a0)) : op == 15 ? (a0 == 0 ? U(&sift_agg_window_path_methods) : a0 == 1 ? U(&sift_agg_window_plan_methods) : a0 == 2 ? U(&sift_agg_topn_path_methods) : a0 == 3 ? U(&sift_agg_topn_plan_methods) : U(&P(CustomScanState, a1)->ss.ps)) : op == 16 ? (a1 == 0 ? U(P(SiftRsScanState, a0)->rs) : ((P(SiftRsScanState, a0)->rs = P(void, a2)), 0)) : op == 17 ? (p4(P(uint64, a1), U(P(const TupleTableSlot, a0)->tts_values), U(P(const TupleTableSlot, a0)->tts_isnull), U(P(const TupleTableSlot, a0)->tts_tupleDescriptor), (uint64) (int64) P(const TupleTableSlot, a0)->tts_tupleDescriptor->natts), 0) : op == 19 ? (uint64) ((P(const ExplainState, a0)->verbose ? 1U : 0U) | (P(const ExplainState, a0)->analyze ? 2U : 0U)) : op == 21 ? (p4(P(uint64, a1), P(RelationData, a0)->rd_index != NULL ? (uint64) P(RelationData, a0)->rd_index->indrelid : 0, F64U((double) P(RelationData, a0)->rd_rel->reltuples), (uint64) (int64) RelationGetNumberOfAttributes(P(RelationData, a0)), (uint64) (P(RelationData, a0)->rd_tableam == GetHeapamTableAmRoutine())), 0) : op == 22 ? (p4(P(uint64, a1), (uint64) (int64) P(const ParallelContext, a0)->nworkers, (uint64) (int64) P(const ParallelContext, a0)->nworkers_launched, U(P(const ParallelContext, a0)->seg), U(P(const ParallelContext, a0)->toc)), 0) : op == 23 ? U(P(const ParallelContext, a0)->worker[(int) a1].bgwhandle) : op == 24 ? (p2(P(uint64, a1), U(P(const EState, a0)->es_snapshot), U(P(const EState, a0)->es_param_list_info)), 0) : 0;
}
typedef struct PwtScopeUsage {
	BufferUsage buffer;
	WalUsage	wal;
} PwtScopeUsage;
static void pwt_pg_dispatch(uint32 op, const uint64 *a, uint64 *r) {
	if (op == 0)
		elog((int) a[0], "%s", P(const char, a[1]));
	else if (op == 1)
		ereport(ERROR, (errcode(a[0] == 1 ? ERRCODE_IO_ERROR : a[0] == 2 ? ERRCODE_CONNECTION_FAILURE : a[0] == 3 ? ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE : ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s", P(const char, a[1])), a[2] != 0 ? errdetail("%s", P(const char, a[2])) : 0, a[3] != 0 ? errhint("%s", P(const char, a[3])) : 0));
	else if (op == 2)
		SIFT_INVARIANT(false, "%s", P(const char, a[0]));
	else if (op == 3)
		(void) (a[0] == 0 ? (shm_toc_estimate_chunk(&P(ParallelContext, a[1])->estimator, (Size) a[2]), 0) : a[0] == 1 ? (shm_toc_estimate_keys(&P(ParallelContext, a[1])->estimator, (int) a[2]), 0) : a[0] == 2 ? (r[0] = sizeof(PwtScopeUsage)) : a[0] == 3 ? (InstrEndParallelQuery(&P(PwtScopeUsage, a[1])[ParallelWorkerNumber].buffer, &P(PwtScopeUsage, a[1])[ParallelWorkerNumber].wal), 0) : (InstrAccumParallelQuery(&P(PwtScopeUsage, a[1])[a[2]].buffer, &P(PwtScopeUsage, a[1])[a[2]].wal), 0));
	else if (op == 4) {
		TypeCacheEntry *te = lookup_type_cache((Oid) a[0], (int) a[1]);
		p4(r, te->cmp_proc, te->eq_opr, te->lt_opr, te->gt_opr), p2(r + 4, U(&te->cmp_proc_finfo), U(&te->hash_proc_finfo));
		if (a[2] != 0)
			fmgr_info_copy(P(FmgrInfo, a[2]), a[4] == 0 ? &te->cmp_proc_finfo : &te->eq_opr_finfo, P(MemoryContextData, a[3]));
	} else if (op == 5) {
		if (a[0] == 0) {
			bytea	   *b = palloc(VARHDRSZ + (size_t) a[2]);
			SET_VARSIZE(b, VARHDRSZ + (size_t) a[2]), (a[2] > 0 ? (void) memcpy(VARDATA(b), P(const void, a[1]), (size_t) a[2]) : (void) 0), r[0] = (uint64) PointerGetDatum(b);
		} else {
			const bytea *b = DatumGetByteaPP((Datum) a[1]);
			p2(r, U(VARDATA_ANY(b)), (uint64) VARSIZE_ANY_EXHDR(b));
		}
	} else if (op == 7) {
		Relation	heap = P(RelationData, a[0]);
		TupleTableSlot *sl = P(TupleTableSlot, a[1]);
		Snapshot	snap = P(SnapshotData, a[3]);
		Buffer	   *bufp = P(Buffer, a[4]);
		BlockNumber *blkp = P(BlockNumber, a[5]);
		ItemPointerData tid;
		sift_f2_tid_set(&tid, a[2]);
		if (a[6] == 2) {
			bool		ag = false, dd = false;
			r[0] = table_index_fetch_tuple(P(IndexFetchTableData, a[0]), &tid, snap, sl, &ag, &dd);
		} else if (a[6] == 3)
			(BufferIsValid(*bufp) ? (ExecClearTuple(sl), ReleaseBuffer(*bufp), *bufp = InvalidBuffer) : 0);
		else if (a[6] != 0) {
			BlockNumber blk = ItemPointerGetBlockNumber(&tid);
			OffsetNumber off = ItemPointerGetOffsetNumber(&tid);
			Page		page;
			HeapTupleData htup;
			bool		valid = false;
			if (blk != *blkp)
				ExecClearTuple(sl), *bufp = ReleaseAndReadBuffer(*bufp, heap, blk), *blkp = blk;
			LockBuffer(*bufp, BUFFER_LOCK_SHARE), page = BufferGetPage(*bufp);
			if (off >= FirstOffsetNumber && off <= PageGetMaxOffsetNumber(page) && ItemIdIsNormal(PageGetItemId(page, off)))
				htup.t_self = tid, htup.t_tableOid = RelationGetRelid(heap), htup.t_data = (HeapTupleHeader) PageGetItem(page, PageGetItemId(page, off)), htup.t_len = ItemIdGetLength(PageGetItemId(page, off)), valid = HeapTupleSatisfiesVisibility(&htup, snap, *bufp);
			LockBuffer(*bufp, BUFFER_LOCK_UNLOCK), (valid ? (ExecStoreBufferHeapTuple(&htup, sl, *bufp), 0) : 0), r[0] = valid;
		} else
			r[0] = table_tuple_fetch_row_version(heap, &tid, snap, sl);
	} else if (op == 8) {
		HeapTuple	tp = a[0] == 0 ? SearchSysCache3(STATRELATTINH, ObjectIdGetDatum((Oid) a[1]), Int16GetDatum((AttrNumber) a[2]), BoolGetDatum(false)) : a[0] == 1 ? SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) a[1])) : SearchSysCache1(AGGFNOID, ObjectIdGetDatum(P(const Aggref, a[1])->aggfnoid));
		if (a[0] <= 1)
			r[0] = a[0] == 0 ? HeapTupleIsValid(tp) : (HeapTupleIsValid(tp) && (int) a[2] >= 1 && (int) a[2] <= ((Form_pg_index) GETSTRUCT(tp))->indnatts ? (uint64) (int64) ((Form_pg_index) GETSTRUCT(tp))->indkey.values[(int) a[2] - 1] : 0), (HeapTupleIsValid(tp) ? ((a[0] == 0 ? (r[1] = F64U((double) ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct)) : 0), ReleaseSysCache(tp), 0) : 0);
		else {
			const Aggref *ar = P(const Aggref, a[1]);
			Form_pg_aggregate ag;
			Oid			itys[FUNC_MAX_ARGS], tt;
			SIFT_INVARIANT(HeapTupleIsValid(tp), "cache lookup failed for aggregate %u", ar->aggfnoid);
			ag = (Form_pg_aggregate) GETSTRUCT(tp), tt = resolve_aggregate_transtype(ar->aggfnoid, ag->aggtranstype, itys, get_aggregate_argtypes((Aggref *) ar, itys)), r[0] = OidIsValid(ag->aggcombinefn) && (tt != INTERNALOID || (OidIsValid(ag->aggserialfn) && OidIsValid(ag->aggdeserialfn))), ReleaseSysCache(tp);
		}
	} else if (op == 10 && a[2] == 0) {
		ScanKey		sk = P(IndexRuntimeKeyInfo, a[0])[(int) a[1]].scan_key;
		int16		tl = 0;
		bool		bv = false;
		get_typlenbyval(exprType((Node *) P(IndexRuntimeKeyInfo, a[0])[(int) a[1]].key_expr->expr), &tl, &bv), p4(r, (uint64) sk->sk_argument, (sk->sk_flags & SK_ISNULL) != 0, bv, (uint64) (int64) tl);
	} else if (op == 12) {
		SiftPhaseInputs inputs = sift_phase_inputs();
		inputs.limit_rows = sift_bound_value(a[1]), inputs.offset_rows = sift_bound_value(0), sift_progress_enter(P(RelationData, a[0]), SIFT_PHASE_agg_topn_f2_expand, &inputs);
	} else {
		bool		nl = false;
		(void) (op == 6 ? (a[0] == 0 ? (ExecCopySlot(P(TupleTableSlot, a[1]), P(TupleTableSlot, a[2])), 0) : a[0] == 1 ? (r[0] = U(ExecCopySlotMinimalTuple(P(TupleTableSlot, a[1])))) : a[0] == 2 ? (r[0] = (uint64) slot_getattr(P(TupleTableSlot, a[1]), (int) a[2], &nl), r[1] = nl) : (slot_getallattrs(P(TupleTableSlot, a[1])), 0)) : op == 9 ? (*P(ScanKeyData, a[0]) = (ScanKeyData) {.sk_flags = SK_SEARCHARRAY, .sk_attno = (AttrNumber) a[1], .sk_strategy = BTEqualStrategyNumber, .sk_argument = PointerGetDatum(P(ArrayType, a[2]))}, 0) : op == 10 ? (P(IndexRuntimeKeyInfo, a[0])[(int) a[1]].scan_key->sk_argument = (Datum) a[3], P(IndexRuntimeKeyInfo, a[0])[(int) a[1]].scan_key->sk_flags = a[4] != 0 ? (P(IndexRuntimeKeyInfo, a[0])[(int) a[1]].scan_key->sk_flags | SK_ISNULL) : (P(IndexRuntimeKeyInfo, a[0])[(int) a[1]].scan_key->sk_flags & ~SK_ISNULL), 0) : op == 11 ? (sift_cscan_rescan(P(CustomScanState, a[0])), 0) : (sift_tupdesc_finalize(P(TupleDescData, a[1])), 0));
	}
}
SiftStatus sift_pwt_pg_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		pwt_pg_dispatch(op, a, r);
	} SIFT_HOST_CATCH();
	return st;
}
static Node *pwt_initplan_mut(Node *n, PlannerInfo *root) {
	if (n != NULL && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC) {
		SIFT_LINEAR_WALK(w, list_length(root->init_plans));
		foreach_node(SubPlan, sp, root->init_plans) {
			SIFT_WALK_STEP(w);
			if (list_member_int(sp->setParam, ((const Param *) n)->paramid))
				return copyObject((Node *) sp);
		}
	}
	return expression_tree_mutator(n, pwt_initplan_mut, root);
}
typedef struct PwtRowMutCtx {
	int			(*place_fn) (void *, const Var *);
	void	   *ctx;
} PwtRowMutCtx;
static Node *pwt_row_var_mut(Node *n, PwtRowMutCtx *mc) {
	if (n != NULL && IsA(n, Var)) {
		Var		   *v = (Var *) copyObject(n);
		return (v->varattno = (AttrNumber) (mc->place_fn(mc->ctx, v) + 1)), (Node *) v;
	}
	return expression_tree_mutator(n, pwt_row_var_mut, mc);
}
static void pwt_node_fields(uint32 k, const void *p, uint64 *r) {
	if (k <= 11)
		(void) (k == 0 ? (p4(r, ((const Var *) p)->varno, (uint64) (int64) ((const Var *) p)->varattno, ((const Var *) p)->varlevelsup, ((const Var *) p)->vartype), p2(r + 4, (uint64) (int64) ((const Var *) p)->vartypmod, ((const Var *) p)->varcollid)) : k == 1 ? p3(r, ((const Const *) p)->consttype, ((const Const *) p)->constisnull, ((const Const *) p)->constvalue) : k == 2 ? p3(r, ((const Param *) p)->paramkind, (uint64) (int64) ((const Param *) p)->paramid, ((const Param *) p)->paramtype) : k == 3 ? p2(r, ((const OpExpr *) p)->opno, U(((const OpExpr *) p)->args)) : k == 4 ? p3(r, ((const FuncExpr *) p)->funcid, ((const FuncExpr *) p)->funcformat, U(((const FuncExpr *) p)->args)) : k == 5 ? p2(r, ((const NullTest *) p)->argisrow, U(((const NullTest *) p)->arg)) : k == 6 ? p3(r, ((const ScalarArrayOpExpr *) p)->opno, ((const ScalarArrayOpExpr *) p)->useOr, U(((const ScalarArrayOpExpr *) p)->args)) : k == 7 ? p3(r, U(((const CaseExpr *) p)->arg), U(((const CaseExpr *) p)->args), U(((const CaseExpr *) p)->defresult)) : k == 8 ? p3(r, U(((const TargetEntry *) p)->expr), (uint64) (int64) ((const TargetEntry *) p)->resno, ((const TargetEntry *) p)->ressortgroupref) : k == 9 ? (p4(r, ((const WindowFunc *) p)->winfnoid, ((const WindowFunc *) p)->wintype, ((const WindowFunc *) p)->winref, ((const WindowFunc *) p)->winstar), p3(r + 4, U(((const WindowFunc *) p)->args), U(((const WindowFunc *) p)->aggfilter), U(((const WindowFunc *) p)->runCondition))) : k == 10 ? p3(r, ((const WindowFuncRunCondition *) p)->opno, ((const WindowFuncRunCondition *) p)->wfunc_left, U(((const WindowFuncRunCondition *) p)->arg)) : p3(r, ((const WindowClause *) p)->winref, U(((const WindowClause *) p)->partitionClause), U(((const WindowClause *) p)->orderClause)));
	else if (k == 16) {
		const Path *pt = p;
		p6(r, U(pt->pathkeys), pt->pathtarget != NULL ? (uint64) (int64) pt->pathtarget->width : 0, pt->pathtarget != NULL ? U(pt->pathtarget->exprs) : 0, IsA(pt, CustomPath) ? U(((const CustomPath *) pt)->methods) : IsA(pt, SubqueryScanPath) ? U(((const SubqueryScanPath *) pt)->subpath) : IsA(pt, ProjectionPath) ? U(((const ProjectionPath *) pt)->subpath) : IsA(pt, MemoizePath) ? U(((const MemoizePath *) pt)->subpath) : IsA(pt, LimitPath) ? U(((const LimitPath *) pt)->subpath) : IsA(pt, SortPath) ? U(((const SortPath *) pt)->subpath) : IsA(pt, IncrementalSortPath) ? U(((const IncrementalSortPath *) pt)->spath.subpath) : IsA(pt, GatherMergePath) ? U(((const GatherMergePath *) pt)->subpath) : IsA(pt, NestPath) ? U(((const NestPath *) pt)->jpath.outerjoinpath) : 0, IsA(pt, CustomPath) ? U(((const CustomPath *) pt)->custom_paths) : IsA(pt, LimitPath) ? U(((const LimitPath *) pt)->limitOffset) : IsA(pt, NestPath) ? U(((const NestPath *) pt)->jpath.innerjoinpath) : 0, IsA(pt, CustomPath) ? U(((const CustomPath *) pt)->custom_private) : 0);
	} else
		(void) (k == 12 ? p2(r, ((const SortGroupClause *) p)->sortop, ((const SortGroupClause *) p)->nulls_first) : k == 13 ? p2(r, ((const RestrictInfo *) p)->pseudoconstant, U(((const RestrictInfo *) p)->clause)) : k == 14 ? (p4(r, ((const Aggref *) p)->aggfnoid, ((const Aggref *) p)->aggstar, ((const Aggref *) p)->aggkind, U(((const Aggref *) p)->args)), p2(r + 4, U(((const Aggref *) p)->aggdistinct), U(((const Aggref *) p)->aggorder))) : k == 15 ? p8(r, nodeTag(p), U(((const Path *) p)->parent), U(((const Path *) p)->pathtarget), U(((const Path *) p)->param_info), ((const Path *) p)->parallel_safe, F64U(((const Path *) p)->rows), F64U(((const Path *) p)->startup_cost), F64U(((const Path *) p)->total_cost)) : k == 17 ? p8(r, ((const RelOptInfo *) p)->relid, ((const RelOptInfo *) p)->reloptkind, ((const RelOptInfo *) p)->rtekind, ((const RelOptInfo *) p)->consider_parallel, (uint64) (int64) ((const RelOptInfo *) p)->rel_parallel_workers, F64U(((const RelOptInfo *) p)->rows), F64U(((const RelOptInfo *) p)->tuples), U(((const RelOptInfo *) p)->baserestrictinfo)) : k == 18 ? p4(r, U(((const RelOptInfo *) p)->reltarget), ((const RelOptInfo *) p)->reltarget != NULL ? U(((const RelOptInfo *) p)->reltarget->exprs) : 0, U(((const RelOptInfo *) p)->pathlist), U(((const RelOptInfo *) p)->lateral_relids)) : k == 19 ? p8(r, U(((const PlannerInfo *) p)->parse), ((const PlannerInfo *) p)->glob->parallelModeOK, ((const PlannerInfo *) p)->glob->boundParams != NULL, ((const PlannerInfo *) p)->parent_root != NULL, ((const PlannerInfo *) p)->query_level, U(((const PlannerInfo *) p)->sort_pathkeys), U(((const PlannerInfo *) p)->window_pathkeys), U(((const PlannerInfo *) p)->distinct_pathkeys)) : k == 20 ? p8(r, ((const Query *) p)->commandType, (((const Query *) p)->hasAggs ? 1U : 0U) | (((const Query *) p)->hasWindowFuncs ? 2U : 0U) | (((const Query *) p)->hasTargetSRFs ? 4U : 0U) | (((const Query *) p)->hasDistinctOn ? 8U : 0U) | (((const Query *) p)->groupClause != NIL ? 16U : 0U) | (((const Query *) p)->groupingSets != NIL ? 32U : 0U) | (((const Query *) p)->distinctClause != NIL ? 64U : 0U) | (((const Query *) p)->setOperations != NULL ? 128U : 0U) | (((const Query *) p)->rowMarks != NIL ? 256U : 0U) | ((uint32) ((const Query *) p)->limitOption << 16), U(((const Query *) p)->targetList), U(((const Query *) p)->sortClause), U(((const Query *) p)->distinctClause), U(((const Query *) p)->windowClause), U(((const Query *) p)->limitCount), U(((const Query *) p)->limitOffset)) : k == 21 ? p3(r, U(((const PlannerInfo *) p)->processed_groupClause), U(((const PlannerInfo *) p)->processed_tlist), U(((const PlannerInfo *) p)->parse->groupClause)) : p2(r, IsA(p, RelabelType) ? U(((const RelabelType *) p)->arg) : IsA(p, PlaceHolderVar) ? U(((const PlaceHolderVar *) p)->phexpr) : IsA(p, CoerceViaIO) ? U(((const CoerceViaIO *) p)->arg) : IsA(p, CaseWhen) ? U(((const CaseWhen *) p)->result) : IsA(p, RangeTblFunction) ? U(((const RangeTblFunction *) p)->funcexpr) : 0, IsA(p, RelabelType) ? ((const RelabelType *) p)->resulttype : 0));
}
static void pwt_plan_dispatch(uint32 op, const uint64 *a, uint64 *r) {
	if (op == 0)
		pwt_node_fields((uint32) a[0], P(const void, a[1]), r);
	else if (op == 1) {
		ParamListInfo pl = P(ParamListInfoData, a[0]);
		ParamExternData work;
		const ParamExternData *prm = pl->paramFetch ? pl->paramFetch(pl, (int) a[1], false, &work) : &pl->params[(int) a[1] - 1];
		p3(r, (uint64) prm->value, prm->isnull, prm->ptype);
	} else if (op == 2) {
		RangeTblEntry *rte = a[0] ? planner_rt_fetch((Index) a[2], P(PlannerInfo, a[0])) : exec_rt_fetch((Index) a[2], P(EState, a[1]));
		int			att = (int) a[3];
		p6(r, rte->relid, rte->rtekind, rte->eref ? U(rte->eref->aliasname) : 0, att > 0 ? U(get_rte_attribute_name(rte, (AttrNumber) att)) : 0, (att > 0 && rte->eref && att <= list_length(rte->eref->colnames)) ? U(strVal(list_nth(rte->eref->colnames, att - 1))) : 0, U(rte->functions));
	} else if (op == 3) {
		VariableStatData vd;
		bool		isdef = false;
		double		nd;
		examine_variable(P(PlannerInfo, a[0]), P(Node, a[1]), 0, &vd), nd = get_variable_numdistinct(&vd, &isdef);
		ReleaseVariableStats(vd);
		p2(r, isdef, F64U(nd));
	} else if (op == 4) {
		QualCost	qc = {0};
		cost_qual_eval_node(&qc, P(Node, a[0]), P(PlannerInfo, a[1])), r[0] = F64U(qc.per_tuple);
	} else if (op == 5 && a[0] == 4) {
		LimitPath  *lp = P(LimitPath, a[1]);
		CustomPath *pushed = P(CustomPath, a[2]);
		pushed->custom_private = P(List, a[3]), lp->limitOffset = P(Node, a[4]);
		if (IsA(lp->subpath, ProjectionPath)) {
			ProjectionPath *pp = ile_nd(sizeof(ProjectionPath), lp->subpath);
			pp->subpath = &pushed->path, lp->subpath = &pp->path;
		} else
			lp->subpath = &pushed->path;
	} else if (op == 6) {
		const PlannerInfo *rt = P(const PlannerInfo, a[0]);
		const RelOptInfo *rel = ((Index) a[1] > 0 && (int) a[1] < rt->simple_rel_array_size) ? rt->simple_rel_array[(Index) a[1]] : NULL;
		AttrNumber	att = (AttrNumber) a[2];
		int32		fb = (int32) a[3];
		r[0] = (rel && att >= rel->min_attr && att <= rel->max_attr && rel->attr_widths[att - rel->min_attr] > 0) ? (uint64) (int64) Max(fb, rel->attr_widths[att - rel->min_attr]) : (uint64) (int64) fb;
	} else if (op == 7) {
		IndexPath  *ip = P(IndexPath, a[1]);
		Cost		st = 0.0, tot = 0.0;
		Selectivity sel = 0.0;
		double		corr = 0.0, pgs = 0.0;
		if (ip->indexinfo && ip->indexinfo->amcostestimate)
			ip->indexinfo->amcostestimate(P(PlannerInfo, a[0]), ip, 1.0, &st, &tot, &sel, &corr, &pgs);
		r[0] = F64U(tot);
	} else if (op == 9) {
		Var		   *v = copyObject(P(Var, a[2]));
		v->varno = INDEX_VAR;
		if (a[0] == 0)
			r[0] = U(copyObject(P(NullTest, a[1]))), P(NullTest, r[0])->arg = (Expr *) v;
		else if (a[0] == 1)
			r[0] = U(copyObject(P(OpExpr, a[1]))), P(OpExpr, r[0])->opno = (Oid) a[3], P(OpExpr, r[0])->opfuncid = get_opcode((Oid) a[3]), P(OpExpr, r[0])->args = list_make2(v, copyObject(P(void, a[4])));
		else
			r[0] = U(copyObject(P(ScalarArrayOpExpr, a[1]))), P(ScalarArrayOpExpr, r[0])->args = list_make2(v, copyObject(P(void, a[4])));
	} else if (op == 12) {
		if (a[0] == 0) {
			PathTarget	tgt = {.exprs = P(List, a[3])};
			RelOptInfo	sr = *P(const RelOptInfo, a[2]);
			Cost		opn = 0.0, scn = 0.0;
			sr.reltarget = &tgt, sift_agg_source_scan_price(P(PlannerInfo, a[1]), &sr, P(const SiftAggRelSource, a[4]), 0, &opn, &scn), p2(r, F64U(opn), F64U(scn));
		} else {
			Path		s = {0};
			sift_cost_internal_sort(&s, P(PlannerInfo, a[1]), U64F(a[2]), U64F(a[3]), (int) a[4], 0, (int) a[5], U64F(a[6])), p2(r, F64U(s.startup_cost), F64U(s.total_cost));
		}
	} else if (op == 11 && a[0] > 1) {
		PwtRowMutCtx mc = {(int (*) (void *, const Var *)) (uintptr_t) a[2], P(void, a[3])};
		r[0] = U(pwt_row_var_mut(P(Node, a[1]), &mc));
	} else {
		bool		nl = false;
		(void) (op == 5 ? (a[0] == 0 ? (P(Path, a[1])->startup_cost = U64F(a[2]), P(Path, a[1])->total_cost = U64F(a[3]), 0) : a[0] == 1 ? (r[0] = U(sift_agg_copy_custom_path(P(const CustomPath, a[1])))) : a[0] == 2 ? (P(CustomPath, a[1])->path.parallel_aware = P(CustomPath, a[1])->path.parallel_safe = true, P(CustomPath, a[1])->path.parallel_workers = (int) a[2], P(CustomPath, a[1])->path.startup_cost = U64F(a[3]), P(CustomPath, a[1])->path.total_cost = U64F(a[4]), P(CustomPath, a[1])->custom_paths = P(List, a[5]), P(CustomPath, a[1])->custom_private = P(List, a[6]), 0) : (P(Path, a[1])->pathkeys = P(List, a[2]), 0)) : op == 8 ? (r[0] = U(pwt_initplan_mut(P(Node, a[0]), P(PlannerInfo, a[1])))) : op == 10 ? (r[0] = (uint64) ExecEvalExprSwitchContext(P(ExprState, a[0]), P(ExprContext, a[1]), &nl), r[1] = nl) : a[0] == 0 ? (ResetExprContext(P(ExprContext, a[1])), 0) : (P(ExprContext, a[1])->ecxt_scantuple = P(TupleTableSlot, a[2]), 0));
	}
}
SiftStatus sift_pwt_plan_op(uint32 op, const uint64 *a, uint64 *r, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		pwt_plan_dispatch(op, a, r);
	} SIFT_HOST_CATCH();
	return st;
}
