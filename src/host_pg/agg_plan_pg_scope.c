/*
 * host_pg/agg_plan_pg_scope.c - thin SIFT_HOST_TRY-guarded PostgreSQL C-API
 * leaf primitives and CustomPath/CustomScan trampolines for scope planning and
 * execution (`rust/crates/sift-ffi/src/agg_plan_ffi/scope_*.rs`).
 */
/* check-memory: allow-allocs planner and scan allocations bounded by statement */
#include "postgres.h"
#include "access/nbtree.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_statistic.h"
#include "datatype/timestamp.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/clauses.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/prep.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/group/nan.h"
#include "agg/join/pairs.h"
#include "agg/join/push.h"
#include "agg/jsonpath.h"
#include "agg/part_prune.h"
#include "agg/plan/ast.h"
#include "agg/plan/index_advice.h"
#include "agg/plan/part.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/ffi.h"
#include "agg/scope/marker.h"
#include "agg/session.h"
#include "agg/source_rel.h"
#include "agg/unnest/exists.h"
#include "col/scope/memo.h"
#include "core/catname.h"
#include "core/dispatch.h"
#include "core/int_key.h"
#include "core/opclass.h"
#include "core/ring.h"
#include "host_pg/plan_bridge.h"

#define U2P(x) ((void *) (uintptr_t) (x))
#define P2U(x) ((uint64) (uintptr_t) (x))
#define F2U(x) ((uint64) Float8GetDatum(x))
#define U2F(x) DatumGetFloat8((Datum) (x))

typedef SiftStatus (*ScopePgCb) (void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err);
typedef SiftStatus (*ScopeExtCb) (void *ctx, uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32, uint8 *io_u8, int n_u8, uint64 *out, SiftErrBuf *err);

extern SiftStatus sift_rs_scope_ops_run(uint32 entry, void *ctx, ScopePgCb pg_cb, ScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out_vals, int out_cap, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_plan_path(void *root, void *rel, void *best, void *tlist, void *clauses, void *custom_plans, void **out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_scan_cb(uint32 op, void *node, void *a, void *b, int c, void **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_union_probe_cb(uint32 op, void *a, void *b, void *c, void *d, void *e, void *f, int g, void **out_ptr, SiftErrBuf *err);
extern void sift_rs_scope_route_cx_gone(void *cx);
extern void sift_rs_union_ix_cache_inval_cb(void);
SiftStatus sift_scope_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err);
SiftStatus sift_pg_scope_cat(uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, uint64 *out, SiftErrBuf *err);
SiftStatus sift_pg_scope_exec(uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, uint64 *out, SiftErrBuf *err);
uint64 sift_scope_run(uint32 entry, void *ctx, ScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out4);
extern const CustomPathMethods sift_agg_scope_union_path_methods;

typedef struct ScopeScanState
{
	CustomScanState css;
	void	   *rs;
} ScopeScanState;
typedef struct UnionSemiProbeState
{
	CustomScanState css;
	void	   *rs;
} UnionSemiProbeState;
#define UNION_MEMO_N 8
typedef struct UnionMemberMemo
{
	SiftScopeMemoSlot memo;
	Oid			index;
	int32		ord;
	int64		key;
	SiftScopeLeg legs[2];
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS];
	uint32		n;
	int64	   *members;
} UnionMemberMemo;
static UnionMemberMemo union_memo[UNION_MEMO_N];
static SiftRing union_memo_ring;
static SiftScopeMemoRing union_memo_rg = SIFT_SCOPE_MEMO_RING(union_memo);
static const SiftCacheKind union_memo_kind = SIFT_SCOPE_MEMO_KIND("scope_union_members", &union_memo_rg);
static bool union_inval_reg = false;
static bool union_memo_reg = false;
static void shared_route_gone_cb(void *arg) { sift_rs_scope_route_cx_gone(arg); }
static void union_ix_inval_cb(Datum a pg_attribute_unused(), int cid pg_attribute_unused(), uint32 hv pg_attribute_unused()) { sift_rs_union_ix_cache_inval_cb(); }

static uint64
scope_tag_code(const Node *n)
{
	static const NodeTag map[] = {
		T_Invalid, T_Var, T_Const, T_OpExpr, T_FuncExpr, T_ScalarArrayOpExpr, T_NullTest, T_BoolExpr,
		T_SubLink, T_Param, T_CaseExpr, T_CaseWhen, T_CoerceViaIO, T_CoalesceExpr, T_RelabelType,
		T_BooleanTest, T_CaseTestExpr, T_DistinctExpr, T_NullIfExpr, T_SubPlan, T_AlternativeSubPlan,
		T_Aggref, T_WindowFunc, T_GroupingFunc, T_PlaceHolderVar, T_CurrentOfExpr, T_NextValueExpr,
		T_Query, T_List, T_IntList, T_ArrayExpr, T_SubscriptingRef, T_JoinExpr, T_FromExpr,
		T_RangeTblRef, T_CustomPath, T_GatherPath, T_NestPath, T_Invalid,
		T_MinMaxExpr, T_RowCompareExpr, T_CoerceToDomain, T_CollateExpr, T_FieldSelect,
		T_ArrayCoerceExpr, T_RowExpr, T_ConvertRowtypeExpr, T_NamedArgExpr, T_SetOperationStmt,
		T_TargetEntry, T_SubqueryScan, T_Append, T_MergeAppend, T_BitmapAnd, T_BitmapOr,
		T_NestLoop, T_HashJoin, T_MergeJoin, T_SeqScan, T_SampleScan, T_IndexScan,
		T_IndexOnlyScan, T_BitmapHeapScan, T_TidScan, T_TidRangeScan, T_CustomScan
	};
	NodeTag		t = n != NULL ? nodeTag(n) : T_Invalid;

	if (n == NULL)
		return 0;
	if (t == T_OidList || t == T_XidList)
		return 29;
	for (uint64 i = 1; i < lengthof(map); i++)
		if (i != 38 && map[i] == t)
			return i;
	return 38;
}

static bool collect_child_cb(Node *child, List **kids) { return (child != NULL ? (*kids = lappend(*kids, child), 0) : 0), false; }

static bool
reads_rel_walker(Node *n, Oid *rel)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
		return query_tree_walker((Query *) n, reads_rel_walker, rel, QTW_EXAMINE_RTES_BEFORE);
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_RELATION && ((RangeTblEntry *) n)->relid == *rel;
	return expression_tree_walker(n, reads_rel_walker, rel);
}

static bool
sublink_id_walker(Node *n, int *pair)
{
	if (n == NULL)
		return false;
	if (IsA(n, SubPlan) && ((SubPlan *) n)->plan_id == pair[0])
		return (pair[1] = ((SubPlan *) n)->subLinkType == ARRAY_SUBLINK ? 5 : ((SubPlan *) n)->subLinkType), true;
	return expression_tree_walker(n, sublink_id_walker, pair);
}

typedef struct VarMutCtx
{
	int			mode;
	Index		varno;
	AttrNumber	attno;
	Node	   *repl;
	const List *row;
	const uint64 *origs;
	const uint64 *vals;
	int			npairs;
	bool		ok;
} VarMutCtx;

static Node *
scope_var_mutator(Node *n, VarMutCtx *m)
{
	if (n == NULL || !m->ok)
		return NULL;
	if (m->mode == 4)
		for (int i = 0; i < m->npairs; i++)
			if (equal(n, U2P(m->origs[i])))
				return copyObject(U2P(m->vals[i]));
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) n;

		if (m->mode == 0)
		{
			Var		   *nv = copyObject(v);

			nv->varnullingrels = NULL;
			return (Node *) nv;
		}
		if (v->varno == m->varno && v->varlevelsup == 0)
		{
			if (m->mode == 1)
				return (Node *) makeNullConst(v->vartype, v->vartypmod, v->varcollid);
			if (m->mode == 2 && (m->attno == 0 || v->varattno == m->attno))
				return copyObject(m->repl);
			if (m->mode == 3 || (m->mode == 4 && m->row != NIL))
			{
				const Node *k = v->varattno > 0 && v->varattno <= list_length(m->row) ? list_nth(m->row, v->varattno - 1) : NULL;

				return (k == NULL || !IsA(k, Const) || exprType(k) != v->vartype) ? (m->ok = false, n) : copyObject(unconstify(Node *, k));
			}
		}
	}
	return expression_tree_mutator(n, scope_var_mutator, m);
}

static uint64
scope_pg_expr(uint64 a, uint64 b, int c, uint64 *out)
{
	Node	   *na = U2P(a);

	if (c == 0)
		return out[1] = (uint64) (int64) exprTypmod(na), out[2] = exprCollation(na), exprType(na);
	if (c == 34)
	{
		CHECK_FOR_INTERRUPTS();
		return 0;
	}
	if (c == 59)
		return fix_opfuncids(na), 0;
	if (c <= 15)
		return c == 1 ? (uint64) equal(U2P(a), U2P(b)) : c == 2 ? P2U(copyObject(U2P(a))) : c == 3 ? P2U(na == NULL ? NIL : IsA(na, List) ? (List *) na : make_ands_implicit((Expr *) na)) : c == 4 ? P2U(make_ands_explicit((List *) na)) : c == 5 ? P2U(pull_varnos(U2P(a), U2P(b))) : c == 6 ? (uint64) contain_var_clause(na) : c == 7 ? (uint64) contain_volatile_functions(na) : c == 8 ? (uint64) contain_subplans(na) : c == 9 ? (uint64) contain_vars_of_level(na, 1) : c == 10 ? (uint64) expression_returns_set(na) : c == 11 ? (uint64) is_andclause(na) : c == 12 ? (uint64) is_orclause(na) : c == 13 ? (uint64) agg_coll_det((Oid) a) : c == 14 ? (uint64) agg_node_colls_det(na) : (uint64) (a != 0 ? agg_planned_expr_may_raise(U2P(a), U2P(b)) : agg_node_may_raise(U2P(b)));
	if (c <= 33)
		return c == 16 ? (uint64) agg_node_quiet(na) : c == 17 ? (uint64) agg_node_has_param(na) : c == 18 ? (uint64) agg_node_has_exec_param(na) : c == 19 ? (uint64) get_opcode((Oid) a) : c == 20 ? (uint64) get_commutator((Oid) a) : c == 21 ? (b == 0 ? (uint64) get_element_type((Oid) a) : b == 1 ? (uint64) type_is_array((Oid) a) : (uint64) get_array_type((Oid) a)) : c == 22 ? ((type_is_collatable((Oid) a) ? 1U : 0U) | (get_typbyval((Oid) a) ? 2U : 0U)) : c == 23 ? (uint64) get_op_opfamily_strategy((Oid) a, (Oid) b) : c == 24 ? (uint64) sift_default_btree_opfamily((Oid) a) : c == 25 ? (uint64) get_opfamily_proc((Oid) a, (Oid) b, (Oid) b, BTORDER_PROC) : c == 26 ? P2U(sift_agg_plain_var(na)) : c == 27 ? (uint64) agg_op_strategy((Oid) a, (Oid) b) : c == 28 ? (uint64) (uint8) func_volatile((Oid) a) : c == 29 ? (uint64) get_collation_isdeterministic((Oid) a) : c == 30 ? (uint64) (contain_agg_clause(na) || contain_window_function(na)) : c == 31 ? (uint64) sift_agg_guc_independent_io_type((Oid) a) : c == 32 ? (uint64) sift_keymap_type((Oid) a) : (uint64) sift_agg_scope_expr_hashable_det(na);
	if (c <= 49)
		return c == 35 ? (uint64) contain_mutable_functions(na) : c == 36 ? (uint64) op_strict((Oid) a) : c == 37 ? (uint64) agg_rel_security_ok(U2P(a), U2P(b)) : c == 38 ? (uint64) agg_query_reads_rls(U2P(a)) : c == 39 ? (uint64) agg_relid_has_rls((Oid) a) : c == 40 ? (uint64) agg_planned_dim_may_raise(U2P(a), U2P(b)) : c == 41 ? (uint64) agg_planned_query_may_raise(U2P(a)) : c == 42 ? (uint64) agg_planned_rinfos_may_raise(U2P(a), U2P(b)) : c == 43 ? (uint64) agg_cte_query_may_raise(na) : c == 44 ? (uint64) agg_node_alone(na) : c == 45 ? (uint64) agg_rinfos_may_raise(U2P(a)) : c == 46 ? (uint64) lut_subplan_ok(U2P(a), U2P(b)) : c == 47 ? (uint64) is_parallel_safe(U2P(a), U2P(b)) : c == 48 ? (uint64) pathkeys_contained_in(U2P(a), U2P(b)) : (uint64) sift_pathkey_descending((const PathKey *) na);
	return c == 50 ? P2U(sift_agg_strip_zero_interval(na)) : c == 51 ? P2U(strip_implicit_coercions(na)) : c == 52 ? P2U(pull_var_clause(na, PVC_RECURSE_PLACEHOLDERS)) : c == 53 ? P2U(get_relids_in_jointree(na, false, false)) : c == 54 ? (uint64) sift_scope_rel_has_placeholder(U2P(a), (Index) b) : c == 55 ? P2U(sift_scope_base_expr_varnos(U2P(a), U2P(b))) : c == 56 ? (uint64) predicate_implied_by(U2P(a), U2P(b), false) : c == 57 ? (uint64) predicate_refuted_by(U2P(a), U2P(b), false) : c == 58 ? P2U(eval_const_expressions(NULL, na)) : c == 60 ? (uint64) sift_agg_class((Oid) a) : c == 61 ? (uint64) sift_agg_type_native((Oid) a) : (uint64) (int64) get_typlen((Oid) a);
}

static void
scope_pg_node(uint64 a, uint64 b, int c, uint64 *out)
{
	const void *n = U2P(a);

	if (c >= 1 && c <= 4)
		out[0] = c == 1 ? P2U(((const OpExpr *) n)->args) : c == 2 ? P2U(((const FuncExpr *) n)->args) : c == 3 ? P2U(((const CoerceViaIO *) n)->arg) : P2U(((const CaseExpr *) n)->arg), out[1] = c == 1 ? ((const OpExpr *) n)->opno : c == 2 ? ((const FuncExpr *) n)->funcid : c == 3 ? ((const CoerceViaIO *) n)->resulttype : P2U(((const CaseExpr *) n)->args), out[2] = c == 1 ? ((const OpExpr *) n)->opfuncid : c == 2 ? ((const FuncExpr *) n)->funcresulttype : c == 3 ? (((const CoerceViaIO *) n)->coerceformat == COERCE_EXPLICIT_CAST ? 1 : ((const CoerceViaIO *) n)->coerceformat == COERCE_IMPLICIT_CAST ? 2 : ((const CoerceViaIO *) n)->coerceformat == COERCE_SQL_SYNTAX ? 3 : 0) : P2U(((const CaseExpr *) n)->defresult), out[3] = c == 1 ? ((uint64) ((const OpExpr *) n)->opcollid | ((uint64) ((const OpExpr *) n)->inputcollid << 32)) : c == 2 ? ((uint64) ((const FuncExpr *) n)->funccollid | ((uint64) ((const FuncExpr *) n)->inputcollid << 32)) : c == 3 ? ((const CoerceViaIO *) n)->resultcollid : ((uint64) ((const CaseExpr *) n)->casetype | ((uint64) ((const CaseExpr *) n)->casecollid << 32));
	else if (c == 5 || c == 6 || c == 7 || c == 12 || c == 13 || c == 20 || c == 21)
		out[0] = c == 5 ? P2U(((const CaseWhen *) n)->expr) : c == 6 ? P2U(((const BoolExpr *) n)->args) : c == 7 ? P2U(((const NullTest *) n)->arg) : c == 12 ? P2U(((const RestrictInfo *) n)->clause) : c == 13 ? P2U(((const FromExpr *) n)->fromlist) : c == 20 ? (((const Param *) n)->paramkind == PARAM_EXTERN ? 0 : ((const Param *) n)->paramkind == PARAM_EXEC ? 1 : ((const Param *) n)->paramkind == PARAM_SUBLINK ? 2 : 99) : (((const SpecialJoinInfo *) n)->jointype == JOIN_INNER ? 0 : ((const SpecialJoinInfo *) n)->jointype == JOIN_SEMI ? 4 : ((const SpecialJoinInfo *) n)->jointype == JOIN_LEFT ? 1 : 99), out[1] = c == 5 ? P2U(((const CaseWhen *) n)->result) : c == 6 ? (((const BoolExpr *) n)->boolop == AND_EXPR ? 0 : ((const BoolExpr *) n)->boolop == OR_EXPR ? 1 : 2) : c == 7 ? (((const NullTest *) n)->nulltesttype == IS_NOT_NULL ? 1 : 0) : c == 12 ? (((const RestrictInfo *) n)->pseudoconstant ? 1 : 0) : c == 13 ? P2U(((const FromExpr *) n)->quals) : c == 20 ? (uint64) ((const Param *) n)->paramid : P2U(((const SpecialJoinInfo *) n)->min_righthand), out[2] = c == 7 ? (((const NullTest *) n)->argisrow ? 1 : 0) : c == 12 ? P2U(((const RestrictInfo *) n)->required_relids) : c == 20 ? ((const Param *) n)->paramtype : c == 21 ? P2U(((const SpecialJoinInfo *) n)->syn_righthand) : 0, out[3] = c == 12 ? (uint64) ((const RestrictInfo *) n)->security_level : c == 21 ? (uint64) ((const SpecialJoinInfo *) n)->ojrelid : 0;
	else if (c == 11 || c == 15 || c == 16 || c == 17 || c == 19)
		out[0] = c == 11 ? P2U(((const TargetEntry *) n)->expr) : c == 15 ? P2U(((const ScalarArrayOpExpr *) n)->args) : c == 16 ? (((const SubLink *) n)->subLinkType == EXISTS_SUBLINK ? 0 : ((const SubLink *) n)->subLinkType == ANY_SUBLINK ? 2 : ((const SubLink *) n)->subLinkType == ARRAY_SUBLINK ? 5 : 99) : c == 17 ? P2U(((const Aggref *) n)->args) : ((((const JoinExpr *) n)->jointype == JOIN_INNER ? 0U : ((const JoinExpr *) n)->jointype == JOIN_LEFT ? 1U : ((const JoinExpr *) n)->jointype == JOIN_SEMI ? 4U : ((const JoinExpr *) n)->jointype == JOIN_ANTI ? 5U : 99U) | (((const JoinExpr *) n)->alias != NULL ? 256U : 0U) | ((uint64) (uint32) ((const JoinExpr *) n)->rtindex << 16)), out[1] = c == 11 ? (uint64) ((const TargetEntry *) n)->resno : c == 15 ? ((const ScalarArrayOpExpr *) n)->opno : c == 16 ? P2U(((const SubLink *) n)->subselect) : c == 17 ? P2U(((const Aggref *) n)->aggfilter) : P2U(((const JoinExpr *) n)->larg), out[2] = c == 11 ? (((const TargetEntry *) n)->resjunk ? 1 : 0) : c == 15 ? (((const ScalarArrayOpExpr *) n)->useOr ? 1 : 0) : c == 16 ? P2U(((const SubLink *) n)->testexpr) : c == 17 ? ((uint64) ((const Aggref *) n)->aggtype | ((uint64) ((const Aggref *) n)->inputcollid << 32)) : P2U(((const JoinExpr *) n)->rarg), out[3] = c == 11 ? ((const TargetEntry *) n)->ressortgroupref : c == 15 ? ((const ScalarArrayOpExpr *) n)->inputcollid : c == 16 ? (((const SubLink *) n)->subselect != NULL && IsA(((const SubLink *) n)->subselect, Query) ? 1 : 0) : c == 17 ? ((((const Aggref *) n)->aggdistinct != NIL ? 1U : 0U) | (((const Aggref *) n)->aggorder != NIL ? 2U : 0U) | (((const Aggref *) n)->aggstar ? 4U : 0U)) : P2U(((const JoinExpr *) n)->quals);
	else if (c >= 22 && c <= 28)
		out[0] = c == 22 ? ((const SortGroupClause *) n)->sortop : c == 23 ? ((((const SetOperationStmt *) n)->op == SETOP_UNION ? 1U : 0U) | (((const SetOperationStmt *) n)->all ? 2U : 0U)) : c == 24 ? P2U(((const RangeTblFunction *) n)->funcexpr) : c == 25 ? P2U(((const CommonTableExpr *) n)->ctename) : c == 26 ? ((const AppendRelInfo *) n)->parent_relid : c == 27 ? P2U(((const PathKey *) n)->pk_eclass) : P2U(((const RestrictInfo *) n)->left_relids), out[1] = c == 22 ? (((const SortGroupClause *) n)->nulls_first ? 1U : 0U) : c == 23 ? P2U(((const SetOperationStmt *) n)->larg) : c == 24 ? P2U(((const RangeTblFunction *) n)->funccolnames) : c == 25 ? (((const CommonTableExpr *) n)->cterecursive ? 1U : 0U) : c == 26 ? ((const AppendRelInfo *) n)->child_relid : c == 27 ? ((const PathKey *) n)->pk_opfamily : P2U(((const RestrictInfo *) n)->right_relids), out[2] = c == 22 ? ((const SortGroupClause *) n)->tleSortGroupRef : c == 23 ? P2U(((const SetOperationStmt *) n)->rarg) : c == 24 ? P2U(((const RangeTblFunction *) n)->funccoltypes) : c == 25 ? P2U(((const CommonTableExpr *) n)->ctequery) : c == 27 ? ((((const PathKey *) n)->pk_nulls_first ? 1U : 0U) | (sift_pathkey_descending((const PathKey *) n) ? 2U : 0U)) : 0;
	else if (c == 29)
		((TargetEntry *) U2P(a))->resno = (AttrNumber) b;
	else
		out[0] = c == 8 ? P2U(((const BooleanTest *) n)->arg) : c == 9 ? P2U(((const CoalesceExpr *) n)->args) : c == 10 ? P2U(((const RelabelType *) n)->arg) : c == 14 ? (uint64) ((const RangeTblRef *) n)->rtindex : c == 30 ? (b == 0 ? P2U(strVal(unconstify(void *, n))) : b == 1 ? (uint64) (int64) intVal(unconstify(void *, n)) : b == 2 ? F2U(floatVal(unconstify(void *, n))) : (uint64) boolVal(unconstify(void *, n))) : c == 31 ? (b == 0 ? P2U(((const SubPlan *) n)->paramIds) : b == 1 ? P2U(((const AlternativeSubPlan *) n)->subplans) : b == 2 ? P2U(((const PlaceHolderVar *) n)->phrels) : b == 3 ? (uint64) ((const CaseTestExpr *) n)->collation : b == 4 ? ((uint64) ((const MinMaxExpr *) n)->minmaxcollid | ((uint64) ((const MinMaxExpr *) n)->inputcollid << 32)) : P2U(((const RowCompareExpr *) n)->inputcollids)) : P2U(((const ArrayExpr *) n)->elements);
}

static void
scope_pg_struct(uint64 a, uint64 b, int c, uint64 *out)
{
	const void *n = U2P(a);

	if (c <= 4)
		out[0] = c == 0 ? ((const IndexOptInfo *) n)->indexoid : c == 1 ? (uint64) (int64) ((const IndexOptInfo *) n)->indexkeys[(int) b] : c == 2 ? F2U(((const Path *) n)->startup_cost) : c == 3 ? P2U(((const Path *) n)->pathtarget) : P2U(((const CustomPath *) n)->custom_paths), out[1] = c == 0 ? ((const IndexOptInfo *) n)->relam : c == 1 ? ((const IndexOptInfo *) n)->opfamily[(int) b] : c == 2 ? F2U(((const Path *) n)->total_cost) : c == 3 ? P2U(((const Path *) n)->pathkeys) : P2U(((const CustomPath *) n)->custom_private), out[2] = c == 0 ? ((((const IndexOptInfo *) n)->unique ? 1U : 0U) | (((const IndexOptInfo *) n)->immediate ? 2U : 0U) | (((const IndexOptInfo *) n)->hypothetical ? 4U : 0U) | ((uint64) (uint16) ((const IndexOptInfo *) n)->nkeycolumns << 8) | ((uint64) (uint16) ((const IndexOptInfo *) n)->ncolumns << 24) | ((uint64) ((const IndexOptInfo *) n)->pages << 40)) : c == 1 ? ((const IndexOptInfo *) n)->indexcollations[(int) b] : c == 2 ? F2U(((const Path *) n)->rows) : c == 3 ? P2U(((const Path *) n)->parent) : ((const CustomPath *) n)->flags, out[3] = c == 0 ? P2U(((const IndexOptInfo *) n)->indpred) : c == 2 ? ((((const Path *) n)->parallel_safe ? 1U : 0U) | (((const Path *) n)->param_info == NULL ? 2U : 0U) | (IsA(n, CustomPath) && ((const CustomPath *) n)->methods == &sift_agg_scope_path_methods ? 4U : 0U) | (IsA(n, NestPath) ? 8U : 0U)) : c == 3 ? (IsA(n, CustomPath) ? P2U(((const CustomPath *) n)->custom_private) : 0) : c == 4 ? P2U(((const CustomPath *) n)->methods) : 0;
	else if (c <= 9)
		out[0] = c == 5 ? P2U(((const Plan *) n)->lefttree) : c == 6 ? P2U(((const Plan *) n)->initPlan) : c == 7 ? P2U(((const CustomScan *) n)->custom_plans) : c == 8 ? P2U(((const PlannedStmt *) n)->planTree) : (b == 0 ? ((nodeTag(n) == T_SeqScan || nodeTag(n) == T_SampleScan || nodeTag(n) == T_IndexScan || nodeTag(n) == T_IndexOnlyScan || nodeTag(n) == T_BitmapHeapScan || nodeTag(n) == T_TidScan || nodeTag(n) == T_TidRangeScan || nodeTag(n) == T_SubqueryScan || nodeTag(n) == T_CustomScan) ? ((const Scan *) n)->scanrelid : 0) : b == 1 ? P2U(((const PathTarget *) n)->exprs) : b == 2 ? P2U(((const GroupPathExtraData *) n)->havingQual) : b == 3 ? P2U(((const JoinPathExtraData *) n)->sjinfo) : P2U(((const JoinPathExtraData *) n)->restrictlist)), out[1] = c == 5 ? P2U(((const Plan *) n)->righttree) : c == 6 ? P2U(((const Plan *) n)->qual) : c == 7 ? P2U(((const CustomScan *) n)->custom_exprs) : c == 8 ? P2U(((const PlannedStmt *) n)->subplans) : 0, out[2] = c == 5 ? P2U(IsA(n, CustomScan) ? ((const CustomScan *) n)->custom_plans : IsA(n, Append) ? ((const Append *) n)->appendplans : IsA(n, MergeAppend) ? ((const MergeAppend *) n)->mergeplans : IsA(n, BitmapAnd) ? ((const BitmapAnd *) n)->bitmapplans : IsA(n, BitmapOr) ? ((const BitmapOr *) n)->bitmapplans : NIL) : c == 6 ? ((IsA(n, NestLoop) || IsA(n, HashJoin) || IsA(n, MergeJoin)) ? P2U(((const Join *) n)->joinqual) : 0) : c == 7 ? P2U(((const CustomScan *) n)->custom_relids) : c == 8 ? P2U(((const PlannedStmt *) n)->rtable) : 0, out[3] = c == 5 ? (IsA(n, SubqueryScan) ? P2U(((const SubqueryScan *) n)->subplan) : P2U(((const Plan *) n)->targetlist)) : c == 6 ? (IsA(n, CustomScan) ? P2U(((const CustomScan *) n)->custom_private) : 0) : c == 7 ? ((((const CustomScan *) n)->methods == &sift_agg_push_plan_methods ? 1U : 0U) | (sift_has_agg_spec(n) ? 2U : 0U) | (sift_is_scope_scan(n) ? 4U : 0U) | (sift_is_agg_scan_excl_join_filter(n) ? 8U : 0U)) : 0;
	else if (c <= 12)
		out[0] = c == 10 ? P2U(((const AggPlan *) n)->spec.route) : c == 11 ? P2U(((const AggPlan *) n)->rel) : P2U(((const AggPlan *) n)->spec.ext), out[1] = c == 10 ? P2U(((const AggPlan *) n)->ops) : c == 11 ? P2U(((const AggPlan *) n)->index) : P2U(((const AggPlan *) n)->dim_rels), out[2] = c == 10 ? ((uint64) ((const AggPlan *) n)->relid | (((const AggPlan *) n)->is_table ? (UINT64_C(1) << 32) : 0) | ((uint64) (uint32) ((const AggPlan *) n)->spec.nparts << 33)) : c == 11 ? P2U(((const AggPlan *) n)->out) : F2U(((const AggPlan *) n)->spec.key_share), out[3] = c == 10 ? P2U(((const AggPlan *) n)->root) : c == 11 ? P2U(((const AggPlan *) n)->elem_rel) : F2U(((const AggPlan *) n)->spec.key_runs);
	else
	{
		const AggPlan *ap = n;
		const int	di = c == 13 ? (int) b : (int) (b >> 16), k = (int) (b & 0xFFFF);
		const SiftAggXDim *xd = &ap->spec.ext->dim[di];

		out[0] = c == 13 ? ((uint64) xd->nkeys | ((uint64) (uint32) xd->npay << 16) | ((uint64) (uint32) xd->mode << 32) | (xd->first_row ? (UINT64_C(1) << 40) : 0) | (xd->probed ? (UINT64_C(1) << 41) : 0)) : ((uint64) (uint32) xd->fsrc[k] | ((uint64) (uint16) xd->fatt[k] << 16) | ((uint64) (uint16) xd->kcol[k] << 32)), out[1] = c == 13 ? P2U(ap->spec.ext->on[di]) : ((uint64) (uint32) xd->kx[k] | ((uint64) (uint32) xd->kres[k] << 32)), out[2] = c == 13 ? xd->scope_summary_oid : xd->ftype[k], out[3] = c == 13 ? ((uint64) ap->spec.ext->ndims | (ap->spec.ext->quals_first ? (UINT64_C(1) << 32) : 0)) : 0;
	}
}

SiftStatus
sift_scope_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (op == 1)
			out[1] = P2U(b == 1 ? sift_strip_relabel(U2P(a)) : U2P(a)), out[0] = scope_tag_code(U2P(out[1]));
		else if (op == 2)
			out[0] = c == -3 ? (list_free(U2P(a)), 0) : c == -19 ? (linitial((List *) U2P(a)) = U2P(b), 0) : c == -1 ? (uint64) list_length(U2P(a)) : c >= 0 ? (b == 1 ? (uint64) list_nth_int(U2P(a), c) : b == 2 ? (uint64) list_nth_oid(U2P(a), c) : P2U(list_nth(U2P(a), c))) : c == -2 ? P2U(lappend(U2P(a), U2P(b))) : c == -4 ? P2U(list_concat(U2P(a), U2P(b))) : c == -5 ? P2U(list_concat_copy(U2P(a), U2P(b))) : c == -6 ? P2U(list_make1(U2P(a))) : c == -7 ? (uint64) list_member(U2P(a), U2P(b)) : c == -8 ? (uint64) list_member_int(U2P(a), (int) b) : c == -9 ? P2U(list_copy(U2P(a))) : c == -10 ? P2U(list_delete_ptr(U2P(a), U2P(b))) : c == -12 ? P2U(lcons(U2P(b), U2P(a))) : c == -13 ? P2U(lappend_int(U2P(a), (int) b)) : c == -14 ? P2U(lappend_oid(U2P(a), (Oid) b)) : c == -15 ? (uint64) list_member_oid(U2P(a), (Oid) b) : c == -16 ? P2U(list_append_unique_oid(U2P(a), (Oid) b)) : c == -17 ? P2U(list_copy_tail(U2P(a), (int) b)) : c == -18 ? (uint64) list_member_ptr(U2P(a), U2P(b)) : P2U(list_make1_int((int) a));
		else if (op == 3)
			out[0] = c == 5 ? (bms_free(U2P(a)), 0) : c == 0 ? (uint64) bms_next_member(U2P(a), (int) b) : c == 1 ? (uint64) bms_is_member((int) b, U2P(a)) : c == 2 ? P2U(bms_add_member(U2P(a), (int) b)) : c == 3 ? (uint64) bms_overlap(U2P(a), U2P(b)) : c == 4 ? (uint64) bms_is_subset(U2P(a), U2P(b)) : c == 6 ? (uint64) bms_num_members(U2P(a)) : c == 7 ? P2U(bms_del_member(U2P(a), (int) b)) : c == 8 ? P2U(bms_copy(U2P(a))) : c == 9 ? P2U(bms_union(U2P(a), U2P(b))) : c == 10 ? P2U(bms_intersect(U2P(a), U2P(b))) : c == 11 ? P2U(bms_make_singleton((int) a)) : c == 12 ? (uint64) bms_is_empty(U2P(a)) : c == 13 ? (uint64) bms_membership(U2P(a)) : c == 14 ? (uint64) bms_singleton_member(U2P(a)) : c == 15 ? P2U(bms_add_range(NULL, (int) a, (int) b)) : (uint64) bms_equal(U2P(a), U2P(b));
		else if (op == 4 || op == 5)
			out[0] = op == 4 ? (c == 0 ? ((const Var *) U2P(a))->varno : ((const Var *) U2P(a))->vartype) : (c == 1 ? ((const Const *) U2P(a))->constcollid : (((const Const *) U2P(a))->constisnull ? 1U : 0U)), out[1] = op == 4 ? (c == 0 ? (uint64) ((const Var *) U2P(a))->varattno : (uint64) (int64) ((const Var *) U2P(a))->vartypmod) : ((const Const *) U2P(a))->consttype, out[2] = op == 4 ? (c == 0 ? ((const Var *) U2P(a))->varlevelsup : ((const Var *) U2P(a))->varcollid) : (uint64) ((const Const *) U2P(a))->constvalue, out[3] = op == 4 ? (c == 0 ? P2U(((const Var *) U2P(a))->varnullingrels) : 0) : ((((const Const *) U2P(a))->constbyval ? 1U : 0U) | ((uint64) (uint16) ((const Const *) U2P(a))->constlen << 16));
		else if (op == 6)
			out[0] = scope_pg_expr(a, b, c, out);
		else if (op == 7)
			scope_pg_node(a, b, c, out);
		else if (op == 8)
		{
			const Query *q = U2P(a);
			const bool	base = c == 0 && q->commandType == CMD_SELECT && !q->hasAggs && !q->hasWindowFuncs && !q->hasTargetSRFs && !q->hasModifyingCTE && q->groupClause == NIL && q->groupingSets == NIL && q->havingQual == NULL && q->distinctClause == NIL && q->sortClause == NIL && q->limitCount == NULL && q->limitOffset == NULL && q->rowMarks == NIL;
			const bool	vshape = base && !q->hasDistinctOn && !q->hasSubLinks && !q->hasRowSecurity && q->setOperations == NULL && q->cteList == NIL && q->jointree != NULL && q->jointree->quals == NULL;

			out[0] = c == 0 ? ((q->commandType == CMD_SELECT ? 1U : 0U) | (vshape ? 2U : 0U) | (base ? 4U : 0U)) : c == 1 ? P2U(q->setOperations) : c == 2 ? ((q->hasAggs ? 1U : 0U) | (q->hasWindowFuncs ? 2U : 0U) | (q->hasTargetSRFs ? 4U : 0U) | (q->hasRowSecurity ? 8U : 0U) | (q->hasDistinctOn ? 16U : 0U) | (q->hasSubLinks ? 32U : 0U) | (q->hasModifyingCTE ? 64U : 0U)) : P2U(q->limitCount), out[1] = c == 0 ? P2U(q->rtable) : c == 1 ? P2U(q->cteList) : c == 2 ? P2U(q->groupClause) : P2U(q->limitOffset), out[2] = c == 0 ? P2U(q->jointree) : c == 1 ? P2U(q->havingQual) : c == 2 ? P2U(q->groupingSets) : (q->limitOption == LIMIT_OPTION_COUNT ? 1U : 0U), out[3] = c == 0 ? P2U(q->targetList) : c == 1 ? P2U(q->sortClause) : c == 2 ? P2U(q->distinctClause) : P2U(q->rowMarks);
		}
		else if (op == 9)
		{
			const RangeTblEntry *r = U2P(a);
			const uint64 k = r->rtekind == RTE_VALUES ? 1 : r->rtekind == RTE_SUBQUERY ? 2 : r->rtekind == RTE_CTE ? 3 : r->rtekind == RTE_FUNCTION ? 4 : r->rtekind == RTE_RELATION ? 5 : r->rtekind == RTE_JOIN ? 6 : 0;

			out[0] = c == 0 ? (k | (r->lateral ? 16U : 0U) | (r->securityQuals != NIL ? 32U : 0U) | (r->self_reference ? 64U : 0U) | (r->security_barrier ? 256U : 0U)) : c == 1 ? r->relid : ((r->inh ? 1U : 0U) | (r->tablesample != NULL ? 2U : 0U) | (r->funcordinality ? 4U : 0U) | ((uint64) (uint32) r->jointype << 8)), out[1] = c == 0 ? (k == 1 ? P2U(r->values_lists) : k == 2 ? P2U(r->subquery) : 0) : c == 1 ? (uint64) (uint8) r->relkind : P2U(r->functions), out[2] = c == 0 ? r->ctelevelsup : c == 2 ? P2U(r->ctename) : 0, out[3] = c == 2 ? P2U(r->joinaliasvars) : 0;
		}
		else if (op == 10)
		{
			const RelOptInfo *rel = U2P(a);
			PlannerInfo *rt = U2P(a);

			if (c >= 100)
				out[0] = P2U(rt->simple_rel_array[c - 100]);
			else if (c == 0 || c == 3 || c == 4 || c == 5)
				out[0] = c == 0 ? rel->relid : c == 3 ? ((rel->reloptkind == RELOPT_BASEREL ? 1U : 0U) | (rel->rtekind == RTE_SUBQUERY ? 2U : rel->rtekind == RTE_RELATION ? 4U : 0U) | (rel->consider_parallel ? 8U : 0U) | ((uint64) (uint16) rel->max_attr << 16)) : c == 4 ? F2U(rel->rows) : P2U(rel->reltarget), out[1] = c == 0 ? P2U(rel->baserestrictinfo) : c == 3 ? P2U(rel->relids) : c == 4 ? rel->pages : P2U(rel->pathlist), out[2] = c == 0 ? P2U(rel->lateral_relids) : c == 3 ? P2U(rel->joininfo) : c == 4 ? P2U(rel->indexlist) : P2U(rel->notnullattnums), out[3] = c == 0 ? (rel->has_eclass_joins ? 1U : 0U) : c == 3 ? P2U(rel->cheapest_total_path) : c == 4 ? P2U(rel->subroot) : F2U(rel->tuples);
			else if (c == 9)
				out[0] = b == 0 ? P2U(sift_agg_cte_root(rt, ctx)) : P2U(planner_rt_fetch((Index) b, rt));
			else
			{
				out[0] = c == 1 ? P2U(rt->eq_classes) : c == 2 ? (uint64) list_length(rt->join_info_list) : c == 6 ? P2U(rt->parse) : c == 7 ? P2U(rt->upper_targets[UPPERREL_GROUP_AGG]) : ((uint64) (uint32) rt->qual_security_level | (rt->glob->parallelModeOK ? (UINT64_C(1) << 32) : 0) | ((uint64) (uint32) rt->simple_rel_array_size << 33)), out[1] = c == 1 ? P2U(rt->join_info_list) : c == 2 ? 0 : c == 6 ? P2U(rt->all_baserels) : c == 7 ? P2U(rt->upper_targets[UPPERREL_ORDERED]) : F2U(rt->limit_tuples), out[2] = c == 6 ? P2U(rt->processed_groupClause) : c == 7 ? P2U(rt->group_pathkeys) : c == 8 ? P2U(rt->rowMarks) : 0, out[3] = c == 6 ? P2U(rt->parent_root) : c == 7 ? P2U(rt->sort_pathkeys) : c == 8 ? P2U(rt->append_rel_list) : 0;
				if (c == 2)
					foreach_node(SpecialJoinInfo, sj, rt->join_info_list)
						if (sj->jointype != JOIN_INNER && sj->jointype != JOIN_SEMI)
							out[1] = 1;
			}
		}
		else if (op == 11)
			out[0] = c == 0 ? ((((const EquivalenceClass *) U2P(a))->ec_broken ? 1U : 0U) | (((const EquivalenceClass *) U2P(a))->ec_has_const ? 2U : 0U) | (((const EquivalenceClass *) U2P(a))->ec_has_volatile ? 4U : 0U)) : c == 1 ? P2U(((const EquivalenceClass *) U2P(a))->ec_opfamilies) : P2U(((const EquivalenceMember *) U2P(a))->em_expr), out[1] = c == 0 ? P2U(sift_ec_parent_members((const EquivalenceClass *) U2P(a))) : c == 1 ? P2U(((const EquivalenceClass *) U2P(a))->ec_members) : ((((const EquivalenceMember *) U2P(a))->em_is_const ? 1U : 0U) | (((const EquivalenceMember *) U2P(a))->em_is_child ? 2U : 0U)), out[2] = c == 0 ? P2U(((const EquivalenceClass *) U2P(a))->ec_relids) : c >= 2 ? P2U(((const EquivalenceMember *) U2P(a))->em_relids) : 0, out[3] = c == 0 ? ((const EquivalenceClass *) U2P(a))->ec_collation : 0;
		else if (op == 12)
			scope_pg_struct(a, b, c, out);
	}
	SIFT_HOST_CATCH();
	return st;
}

uint64
sift_scope_run(uint32 entry, void *ctx, ScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out4)
{
	uint64		local[4] = {0};
	uint64	   *dst = out4 != NULL ? out4 : local;

	SIFT_RS_CALL(NULL, sift_rs_scope_ops_run(entry, ctx, sift_scope_pg_cb, ext_cb, args, n_args, dst, 4, &_sift_eb));
	return dst[0];
}

static uint64
scope_cat_dispatch(uint32 op, uint64 a, uint64 b, int c, const uint64 *in, uint64 *out)
{
	switch (op * 8 + (uint32) c)
	{
		/* op 1: AST & Path/Plan constructors & mutators */
		case 8:
		{
			Var		   *v = b == 0 ? makeVar((Index) a, (AttrNumber) in[4], (Oid) in[0], (int32) in[1], (Oid) in[2], 0) : NULL;
			NullTest   *nt = b == 11 ? makeNode(NullTest) : NULL;

			if (b == 0)
				return (in[3] != 0 ? (v->varnosyn = (Index) a, v->varattnosyn = (AttrNumber) in[4], 0) : 0), P2U(v);
			if (b == 11)
				return nt->arg = U2P(a), nt->nulltesttype = in[0] != 0 ? IS_NOT_NULL : IS_NULL, P2U(nt);
			return b == 1 ? P2U(makeConst((Oid) a, (int32) in[5], (Oid) in[0], (int) in[1], (Datum) in[2], in[3] != 0, in[4] != 0)) : b == 2 ? P2U(makeNullConst((Oid) a, (int32) in[0], (Oid) in[1])) : b == 3 ? P2U(makeString(pstrdup(U2P(a)))) : b == 4 ? P2U(makeInteger((int) a)) : b == 5 ? P2U(makeBoolean(a != 0)) : b == 6 ? P2U(makeFloat(psprintf("%.0f", U2F(a)))) : b == 7 ? P2U(makeRelabelType(U2P(a), (Oid) in[0], (int32) in[1], (Oid) in[2], COERCE_IMPLICIT_CAST)) : b == 8 ? P2U(makeTargetEntry(U2P(a), (AttrNumber) in[0], NULL, false)) : b == 9 ? P2U(pstrdup(U2P(a))) : b == 10 ? P2U(sift_agg_single_rel_query(U2P(a), NIL, U2P(in[0]), U2P(in[1]))) : (pfree(U2P(a)), 0);
		}
		case 9:
		{
			CustomScan *cs = b == 9 ? makeNode(CustomScan) : NULL;

			if (b == 9)
				return cs->scan.plan.targetlist = U2P(in[0]), cs->scan.scanrelid = 0, cs->flags = (uint32) a, cs->scan.plan.parallel_safe = in[8] != 0, cs->custom_plans = U2P(in[1]), cs->custom_private = U2P(in[2]), cs->custom_scan_tlist = U2P(in[3]), cs->scan.plan.qual = U2P(in[4]), cs->custom_exprs = U2P(in[5]), cs->scan.plan.lefttree = U2P(in[6]), cs->methods = U2P(in[7]), P2U(&cs->scan.plan);
#if PG_VERSION_NUM < 190000
			if (b == 10)
				return P2U(create_unique_path(U2P(a), U2P(in[0]), U2P(in[1]), U2P(in[2])));
#else
			if (b == 10)
				return in[1];
#endif
			if (b >= 20)
				return b == 20 ? (add_column_to_pathtarget(U2P(a), U2P(in[0]), 0), 0) : b == 21 ? (set_pathtarget_cost_width(U2P(a), U2P(in[0])), 0) : b == 22 ? (add_path(U2P(a), U2P(in[0])), 0) : b == 23 ? (((PlannerInfo *) U2P(a))->glob->relationOids = lappend_oid(((PlannerInfo *) U2P(a))->glob->relationOids, (Oid) in[0]), 0) : b == 24 ? (((CustomPath *) U2P(a))->path.startup_cost = U2F(in[0]), ((CustomPath *) U2P(a))->path.total_cost = U2F(in[1]), ((CustomPath *) U2P(a))->path.parallel_safe = in[2] != 0, 0) : b == 25 ? (((CustomPath *) U2P(a))->path.pathkeys = U2P(in[0]), ((CustomPath *) U2P(a))->custom_paths = U2P(in[1]), ((CustomPath *) U2P(a))->custom_private = U2P(in[2]), ((CustomPath *) U2P(a))->path.pathtarget = in[3] != 0 ? U2P(in[3]) : ((CustomPath *) U2P(a))->path.pathtarget, 0) : b == 26 ? (((RelOptInfo *) U2P(a))->pathlist = U2P(in[0]), 0) : (((RelOptInfo *) U2P(a))->rows = U2F(in[0]), 0);
			return b == 0 ? P2U(create_empty_pathtarget()) : b == 1 ? P2U(make_pathtarget_from_tlist(U2P(a))) : b == 2 ? P2U(copy_pathtarget(U2P(a))) : b == 3 ? P2U(find_join_rel(U2P(a), U2P(in[0]))) : b == 4 ? P2U(create_projection_path(U2P(a), U2P(in[0]), U2P(in[1]), U2P(in[2]))) : b == 5 ? P2U(create_sort_path(U2P(a), U2P(in[0]), U2P(in[1]), U2P(in[2]), -1.0)) : b == 6 ? P2U(sift_agg_make_path(U2P(a), in[6] == 0 ? &sift_agg_scope_path_methods : U2P(in[6]), U2F(in[0]), U2F(in[1]), U2F(in[2]), U2P(in[3]), U2P(in[4]), U2P(in[5]))) : b == 7 ? P2U(sift_agg_postgres_path(U2P(a), U2P(in[0]), U2P(in[1]), U2P(in[2]), U2P(in[3]), U2F(in[4]))) : P2U(memcpy(palloc(IsA(U2P(a), CustomPath) ? sizeof(CustomPath) : sizeof(GatherPath)), U2P(a), IsA(U2P(a), CustomPath) ? sizeof(CustomPath) : sizeof(GatherPath)));
		}
		/* op 2: Walkers / mutators / deparse / const eval */
		case 16:
		{
			List	   *kids = NIL;
			Oid			rel = (Oid) b;
			int			pair[2] = {(int) b, -1};

			if (in[7] == 1)
				return ChangeVarNodes(U2P(a), (int) b, (int) in[0], 0), 0;
			if (in[7] == 2)
				return expression_tree_walker(U2P(a), collect_child_cb, &kids), P2U(kids);
			if (in[7] == 3)
				return reads_rel_walker(U2P(a), &rel);
			if (in[7] == 4)
				return sublink_id_walker(U2P(a), pair) ? (uint64) (int64) pair[1] : (uint64) (int64) (-1);
			if (in[7] == 9)
			{
				VarMutCtx	m = {(int) b, (Index) in[0], (AttrNumber) in[1], U2P(in[2]), U2P(in[3]), U2P(in[4]), U2P(in[5]), (int) in[6], true};
				Node	   *r = scope_var_mutator(U2P(a), &m);

				return out[1] = m.ok, P2U(r);
			}
			if (in[7] == 10)
			{
				const Oid	ty = exprType(U2P(b));
				int16		tl;
				bool		bv, nl = false;
				ExprContext *ec = CreateStandaloneExprContext();
				Datum		res;

				fix_opfuncids(U2P(a)), res = ExecEvalExpr(ExecInitExpr(U2P(a), NULL), ec, &nl), get_typlenbyval(ty, &tl, &bv);
				if (!nl && !bv)
					res = datumCopy(res, false, tl);
				return FreeExprContext(ec, true), P2U(makeConst(ty, exprTypmod(U2P(b)), exprCollation(U2P(b)), tl, res, nl, bv));
			}
			return in[7] == 5 ? P2U(get_sortgroupclause_expr(U2P(a), U2P(b))) : in[7] == 6 ? P2U(get_tle_by_resno(U2P(a), (AttrNumber) b)) : in[7] == 7 ? P2U(deparse_expression(U2P(a), deparse_context_for(b != 0 ? get_rel_name((Oid) b) : sift_rel_name((Oid) in[0]), (Oid) (b != 0 ? b : in[0])), in[1] != 0, false)) : P2U(sift_agg_deparse_planning(U2P(a), U2P(b), in[0] != 0));
		}
		/* op 3: Catalog / Relation / Index / SysCache / Stats */
		case 24: return b == 0 ? P2U(table_open((Oid) a, (LOCKMODE) in[0])) : b == 1 ? P2U(index_open((Oid) a, (LOCKMODE) in[0])) : b == 2 ? P2U(try_index_open((Oid) a, (LOCKMODE) in[0])) : b == 3 ? P2U(relation_open((Oid) a, (LOCKMODE) in[0])) : b == 4 ? P2U(try_relation_open((Oid) a, (LOCKMODE) in[0])) : b == 5 ? P2U(sift_agg_source_open((Oid) a, in[0] != 0, AccessShareLock, NULL)) : b == 6 ? (table_close(U2P(a), (LOCKMODE) in[0]), 0) : b == 7 ? (index_close(U2P(a), (LOCKMODE) in[0]), 0) : b == 8 ? (relation_close(U2P(a), (LOCKMODE) in[0]), 0) : b == 9 ? (sift_agg_source_close(U2P(a), in[0] != 0, (LOCKMODE) in[1]), 0) : (sift_agg_source_enter(U2P(a), in[0] != 0, U2P(in[1])), 0);
		case 25:
		{
			Oid			ty, co;
			int32		tm;
			int16		tl;
			bool		bv;
			char		al;
			TypeCacheEntry *tc = b == 13 ? lookup_type_cache((Oid) a, (int) in[0]) : NULL;

			if (b == 0)
				return get_atttypetypmodcoll((Oid) a, (AttrNumber) in[0], &ty, &tm, &co), out[1] = (uint64) (int64) tm, out[2] = co, ty;
			if (b == 1)
				return get_typlenbyvalalign((Oid) a, &tl, &bv, &al), out[1] = bv, out[2] = (uint64) (uint8) al, (uint64) (int64) tl;
			if (b == 13)
				return out[1] = (uint64) tc->eq_opr | ((uint64) tc->hash_proc << 32), out[2] = P2U(((int) in[0] & TYPECACHE_EQ_OPR_FINFO) != 0 ? &tc->eq_opr_finfo : &tc->cmp_proc_finfo), out[3] = P2U(&tc->hash_proc_finfo), tc->btree_opf;
			return b == 2 ? get_atttype((Oid) a, (AttrNumber) in[0]) : b == 3 ? P2U(get_attname((Oid) a, (AttrNumber) in[0], false)) : b == 4 ? P2U(get_rel_name((Oid) a)) : b == 5 ? P2U(sift_rel_name((Oid) a)) : b == 6 ? P2U(RelationGetRelationName((Relation) U2P(a))) : b == 7 ? P2U(sift_func_name((Oid) a)) : b == 8 ? (uint64) get_func_namespace((Oid) a) : b == 9 ? (uint64) IndexGetRelation((Oid) a, false) : b == 10 ? (uint64) has_subclass((Oid) a) : b == 11 ? (uint64) sift_rel_must_exist((Oid) a) : (uint64) RelationGetRelid((Relation) U2P(a));
		}
		case 26:
		{
			Relation	r = U2P(a);

			if (b == 4)
				return out[1] = (uint64) (uint8) r->rd_rel->relkind, out[2] = (r->rd_index != NULL && r->rd_index->indisvalid && r->rd_index->indislive ? 1U : 0U) | (r->rd_indam != NULL && r->rd_indam->amgettuple != NULL ? 2U : 0U) | (r->rd_index != NULL ? ((uint64) (uint16) r->rd_index->indnkeyatts << 8) : 0), out[3] = r->rd_index != NULL ? P2U(r->rd_index->indkey.values) : 0, r->rd_rel->relam;
			if (b == 5)
			{
				const Form_pg_attribute att = TupleDescAttr(RelationGetDescr(r), (int) in[0] - 1);

				return out[1] = (uint64) (int64) att->attlen, out[2] = (att->attbyval ? 1U : 0U) | ((uint64) (uint8) att->attalign << 8), out[3] = r->rd_index != NULL ? r->rd_index->indrelid : 0, att->atttypid;
			}
			if (b == 6)
			{
				const TupleConstr *cs = r->rd_att->constr;
				List	   *l = NIL;

				for (int i = 0; cs != NULL && i < cs->num_check; i++)
					if (cs->check[i].ccvalid && sift_check_enforced(&cs->check[i]))
						l = list_concat(l, make_ands_implicit((Expr *) stringToNode(cs->check[i].ccbin)));
				return P2U(l);
			}
			return b == 0 ? P2U(RelationGetIndexList(r)) : b == 1 ? P2U(RelationGetIndexPredicate(r)) : b == 2 ? (uint64) RelationGetNumberOfBlocks(r) : P2U(RelationGetFKeyList(r));
		}
		case 27:
		{
			HeapTuple	tp = b == 3 ? SearchSysCache3(STATRELATTINH, ObjectIdGetDatum((Oid) a), Int16GetDatum((int16) in[0]), BoolGetDatum(false)) : b <= 2 ? SearchSysCache1(b == 0 ? INDEXRELID : b == 1 ? CONSTROID : RELOID, ObjectIdGetDatum((Oid) a)) : NULL;
			const ForeignKeyCacheInfo *fk = b == 4 ? U2P(a) : NULL;
			uint64		res = 0;

			if (b == 4)
				return out[1] = fk->confrelid, out[2] = (uint64) (uint32) fk->nkeys | ((uint64) (uint16) fk->conkey[0] << 16) | ((uint64) (uint16) fk->confkey[0] << 32), out[3] = fk->conoid, fk->conrelid;
			if (b == 3 && in[1] != 0)
				out[2] = F2U((double) ((Relation) U2P(in[1]))->rd_rel->reltuples);
			if (HeapTupleIsValid(tp))
			{
				res = b == 0 ? (out[1] = (uint64) (int64) ((Form_pg_index) GETSTRUCT(tp))->indkey.values[0], ((Form_pg_index) GETSTRUCT(tp))->indisvalid && ((Form_pg_index) GETSTRUCT(tp))->indislive && ((Form_pg_index) GETSTRUCT(tp))->indisunique && ((Form_pg_index) GETSTRUCT(tp))->indimmediate && ((Form_pg_index) GETSTRUCT(tp))->indnkeyatts == 1 && heap_attisnull(tp, Anum_pg_index_indpred, NULL)) : b == 1 ? (((Form_pg_constraint) GETSTRUCT(tp))->contype == CONSTRAINT_FOREIGN && ((Form_pg_constraint) GETSTRUCT(tp))->convalidated && !((Form_pg_constraint) GETSTRUCT(tp))->condeferrable && sift_pg_constraint_enforced((Form_pg_constraint) GETSTRUCT(tp))) : b == 2 ? (((Form_pg_class) GETSTRUCT(tp))->relkind == RELKIND_INDEX ? ((Form_pg_class) GETSTRUCT(tp))->relam : 0) : (out[1] = F2U((double) ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct), 1);
				ReleaseSysCache(tp);
			}
			return res;
		}
		case 28:
		{
			ScanKeyData key[2];
			SysScanDesc sc;
			HeapTuple	tp;
			List	   *res = b < 100 ? U2P(in[2]) : NIL;

			if (a == 0 || b == 102)
			{
				if (b == 101 && !union_inval_reg)
					sift_syscache_register(RELOID, union_ix_inval_cb, (Datum) 0), sift_syscache_register(AMOID, union_ix_inval_cb, (Datum) 0), sift_syscache_register(CLAOID, union_ix_inval_cb, (Datum) 0), union_inval_reg = true;
				return b == 101 ? P2U(GetActiveSnapshot()) : b == 102 ? (uint64) IsMVCCSnapshot((Snapshot) U2P(a)) : (out[1] = sift_catalog()->col_am, out[2] = SharedInvalidMessageCounter, out[3] = (uint64) GetCurrentCommandId(false) | (ActiveSnapshotSet() ? (UINT64_C(1) << 32) : 0) | (TransactionIdIsValid(GetTopTransactionIdIfAny()) ? (UINT64_C(1) << 33) : 0) | (IsolationIsSerializable() ? (UINT64_C(1) << 34) : 0), sift_catalog()->scope_am);
			}
			ScanKeyInit(&key[0], Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) b));
			ScanKeyInit(&key[1], Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) in[0]));
			sc = systable_beginscan(U2P(a), DependReferenceIndexId, true, NULL, 2, key);
			while (HeapTupleIsValid(tp = systable_getnext(sc)))
				if (((Form_pg_depend) GETSTRUCT(tp))->classid == (Oid) in[1])
					res = list_append_unique_oid(res, ((Form_pg_depend) GETSTRUCT(tp))->objid);
			return systable_endscan(sc), P2U(res);
		}
		/* op 4: Datum / Array / Interval / Range / JsonPath */
		case 32: return b == 0 ? P2U(TextDatumGetCString((Datum) a)) : b == 1 ? (uint64) CStringGetTextDatum(U2P(a)) : b == 2 ? (uint64) PointerGetDatum(cstring_to_text_with_len(U2P(a), (int) in[0])) : b == 3 ? (uint64) sift_int_key((Oid) a, (Datum) in[0]) : b == 4 ? F2U(sift_f4_datum_wide((Datum) a)) : b == 5 ? (uint64) datum_image_eq((Datum) in[0], (Datum) in[1], in[2] != 0, (int) in[3]) : b == 6 ? (uint64) DatumGetBool(DirectFunctionCall2(jsonb_eq, (Datum) in[0], (Datum) in[1])) : b == 7 ? (uint64) DatumGetUInt32(FunctionCall1Coll(U2P(in[0]), (Oid) in[1], (Datum) in[2])) : (uint64) FunctionCall2Coll(U2P(in[0]), (Oid) in[1], (Datum) in[2], (Datum) in[3]);
		case 33:
		{
			const Interval *iv = b == 0 ? DatumGetIntervalP((Datum) a) : NULL;
			Interval	iv2 = b == 1 ? (Interval) {.time = (TimeOffset) in[2], .day = (int32) in[1], .month = (int32) in[0]} : (Interval) {0};
			FmgrInfo	fl;
			ErrorSaveContext es = {T_ErrorSaveContext};
			Datum		d = 0;

			if (b == 0)
				return out[1] = (uint64) (uint32) iv->month | ((uint64) (uint32) iv->day << 32), out[2] = (uint64) iv->time, !INTERVAL_NOT_FINITE(iv);
			if (b == 1)
				return d = DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum((Timestamp) a), IntervalPGetDatum(&iv2)), out[1] = (uint64) DirectFunctionCall1(timestamp_date, d), (uint64) DatumGetTimestamp(d);
			return fmgr_info(F_DATE_IN, &fl), InputFunctionCallSafe(&fl, U2P(a), InvalidOid, -1, (Node *) &es, &d) && !es.error_occurred ? (out[1] = (uint64) d, 1) : 0;
		}
		case 34:
		{
			ArrayType  *arr = DatumGetArrayTypeP((Datum) b);
			ArrayIterator it = array_create_iterator(arr, 0, NULL);
			int64	   *ks = U2P(in[0]);
			int			cap = (int) in[1], n = 0;
			Datum		d;
			bool		nl;

			while (array_iterate(it, &d, &nl))
				if (!nl)
				{
					if (n == cap)
						cap = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr)), ks = memcpy(palloc_array(int64, cap), U2P(in[0]), n * sizeof(int64));
					ks[n++] = sift_int_key((Oid) a, d);
				}
			array_free_iterator(it);
			if ((Pointer) arr != DatumGetPointer((Datum) b))
				pfree(arr);
			return out[1] = P2U(ks), (uint64) n;
		}
		case 35:
		{
			ArrayType  *arr = b <= 2 ? DatumGetArrayTypeP((Datum) a) : NULL;
			Datum	   *el = NULL;
			bool	   *nl = NULL;
			int			n = 0;

			if (b == 0)
				return ARR_NDIM(arr) == 0 || ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr)) == 0;
			if (b == 3)
				return P2U(construct_array(U2P(a), (int) in[4], (Oid) in[0], (int) in[1], in[2] != 0, (char) in[3]));
			if (b == 4)
			{
				const Form_pg_attribute att = TupleDescAttr(RelationGetDescr((Relation) U2P(a)), (int) in[2] - 1);
				const Datum *m = U2P(in[0]);
				Size		elem = 0;

				if (att->attbyval)
					return (Size) in[1] * att_align_nominal(att->attlen, att->attalign);
				for (uint32 i = 0; i < (uint32) in[1]; i++)
					elem = att_align_nominal(att_addlength_datum(elem, att->attlen, m[i]), att->attalign);
				return elem;
			}
			if (b == 5)
			{
				TypeCacheEntry *rt = lookup_type_cache((Oid) a, TYPECACHE_RANGE_INFO);
				RangeBound	lo, hi;
				bool		em = false;

				if (rt == NULL || rt->rngelemtype == NULL)
					return 0;
				if (in[1] != 0)
					range_deserialize(rt, DatumGetRangeTypeP((Datum) in[0]), &lo, &hi, &em), out[1] = (em ? 1U : 0U) | (lo.infinite ? 2U : 0U) | (lo.inclusive ? 4U : 0U) | (hi.infinite ? 8U : 0U) | (hi.inclusive ? 16U : 0U), out[2] = (!em && !lo.infinite) ? (uint64) lo.val : 0, out[3] = (!em && !hi.infinite) ? (uint64) hi.val : 0;
				return rt->rngelemtype->type_id;
			}
			if (b == 1 && ARR_NDIM(arr) == 1)
				deconstruct_array_builtin(arr, TEXTOID, &el, &nl, &n);
			else if (b == 2)
				deconstruct_array(arr, (Oid) in[0], (int) in[1], in[2] != 0, (char) in[3], &el, &nl, &n);
			return out[1] = (uint64) n, out[2] = P2U(el), out[3] = P2U(nl), b == 1 ? (ARR_NDIM(arr) <= 1) : (uint64) n;
		}
		case 36:
		{
			const JsonPath *jp = DatumGetJsonPathP((Datum) a);
			bool		vok = true;
			const Jsonb *vars = b != 0 ? jsonpath_vars(U2P(b), &vok) : NULL;
			JsonPathItem rt, any, flt, cmp, lhs, rhs, cur;
			char	   *ak = NULL, *fld = NULL;
			Lit			lit;

			if (!vok || (jp->header & JSONPATH_LAX) == 0 || (jspInit(&rt, unconstify(JsonPath *, jp)), rt.type != jpiRoot || !jspGetNext(&rt, &any)))
				return 0;
			if (any.type == jpiKey)
			{
				int32		kl;
				char	   *ks = jspGetString(&any, &kl);

				ak = pnstrdup(ks, kl), cur = any;
				if (!jspGetNext(&cur, &any))
					return 0;
			}
			if (any.type != jpiAnyArray || !jspGetNext(&any, &flt) || flt.type != jpiFilter || jspGetNext(&flt, &cur))
				return 0;
			jspGetArg(&flt, &cmp);
			if (cmp.type != jpiEqual || (jspGetLeftArg(&cmp, &lhs), jspGetRightArg(&cmp, &rhs), !((fld = jsonpath_key(&lhs)) != NULL && jsonpath_lit(&rhs, vars, &lit)) && !((fld = jsonpath_key(&rhs)) != NULL && jsonpath_lit(&lhs, vars, &lit))) || lit.kind != 's')
				return 0;
			return out[1] = P2U(ak), out[2] = P2U(fld), out[3] = P2U(pnstrdup(lit.s, lit.len)), 1;
		}
		/* op 5: Non-owned Sift C-subsystem leaves */
		case 40:
		{
			SiftAggKind k = SAGG_COUNT_STAR;
			Aggref		pl;
			const Aggref *ar = U2P(a);
			const Node *res = NULL, *pred;
			List	   *sub = NIL;

			if (b <= 1)
				return (b != 0 ? (pl = *ar, pl.aggfilter = NULL, ar = &pl, 0) : 0), sift_agg_agg_kind(ar, &k) ? (out[1] = (uint64) k, 1) : 0;
			return b == 2 ? (pred = sift_agg_case_count_pred(U2P(a), in[0] != 0, &res), out[1] = P2U(res), P2U(pred)) : b == 3 ? (uint64) sift_agg_distinct_key_of_row(U2P(a), U2P(in[0])) : (pred = (const Node *) sift_agg_doc_chain(U2P(a), &sub), out[1] = P2U(sub), P2U(pred));
		}
		case 41:
		{
			const ScopePlan *p = U2P(a);
			SiftStoreSchema sch;
			SiftAggRel	rel = {.relid = p->fact->relid, .reloid = p->spec.relid, .index = p->index, .ops = p->ops, .numeric_paths = true};
			SiftAggCol	col = {0};
			List	   *keys = NIL;
			CoerceViaIO c_alt;
			FuncExpr	f_alt;
			const Expr *ex = U2P(b);
			const SiftColSchema *cs = p->index != NULL ? sift_col_rel(p->irel)->schema : (p->ops != NULL && p->ops->schema(p->spec.relid, true, &sch) ? sch.leaves : NULL);

			if (in[7] == 1)
				return cs == NULL ? 0 : b == 1 ? P2U(cs->cols[(int) in[0]].name) : ((int) in[0] >= 0 && (int) in[0] < cs->ncols ? (out[1] = (uint64) (uint32) cs->cols[(int) in[0]].attno | ((uint64) (uint32) cs->cols[(int) in[0]].kind << 16) | ((uint64) (uint32) cs->cols[(int) in[0]].type << 32), out[2] = P2U(cs->cols[(int) in[0]].path), out[3] = (uint64) (int64) cs->cols[(int) in[0]].parent, (uint64) cs->ncols) : (uint64) cs->ncols);
			if (p->ops == NULL || p->ops->jsonb == NULL || !p->ops->jsonb->exact_values)
				return 0;
			rel.int_casts = p->ops->jsonb->int_casts;
			if (p->index != NULL)
				rel.colrel = sift_col_rel(p->irel);
			else if (p->ops->schema(p->spec.relid, true, &sch))
				rel.table = &sch;
			else
				return 0;
			if (in[0] == 2)
				c_alt = *(const CoerceViaIO *) ex, c_alt.resulttype = (Oid) in[1], ex = (const Expr *) &c_alt;
			else if (in[0] == 3)
				f_alt = *(const FuncExpr *) ex, f_alt.funcresulttype = (Oid) in[1], f_alt.funcid = (Oid) in[2], ex = (const Expr *) &f_alt;
			if (!(in[0] == 0 ? sift_agg_json_read(&rel, ex, &col) : (sift_agg_json_read(&rel, ex, &col) || sift_agg_json_map_member(&rel, ex, &col, &keys))))
				return 0;
			return out[1] = (uint64) (uint32) col.attno | ((uint64) (uint32) col.jleaf << 32), out[2] = (uint64) col.typid | ((uint64) (uint32) sift_agg_rel_leaves(&rel)->cols[col.jleaf - 1].store << 32), out[3] = (keys != NIL && sift_agg_rel_leaves(&rel)->cols[col.jleaf - 1].parent >= 0) ? P2U(strVal(llast(keys))) : 0, 1;
		}
		case 42:
		{
			const SiftCardStatsView *v = b <= 1 ? sift_agg_rel_card_view((Oid) a, b != 0) : NULL;
			bool		ex = false;
			uint64		pl = 0, ep = 0;
			int			nsjs = 0;

			if (b == 2)
				return F2U(sift_card_scope_rows(U2P(a), U2P(in[0]), (uint32) in[1], &ex));
			if (b == 3)
				return sift_col_plan_memo(&pl) != NULL ? ((void) sift_col_plan_cache_memo(&ep), out[1] = pl, out[2] = ep, 1) : 0;
			if (b == 4)
				return out[0] = P2U(sift_scope_pack_sjs(U2P(in[0]), U2P(a), &nsjs)), out[1] = (uint64) nsjs, out[0];
			if (b == 5)
			{
				const SiftRsRtiSpan sp = sift_scope_rti_pool_add(U2P(a), U2P(in[0]));

				return out[1] = sp.len, sp.off;
			}
			if (v == NULL)
				return 0;
			out[1] = (uint64) v->total_granules | ((uint64) v->n_scope << 32), out[2] = v->total_live_rows;
			if (in != NULL && in[0] != 0)
			{
				const int	lf = sift_agg_rel_card_leaf((Oid) a, (int) in[0] - 1);
				const SiftColCardStats *cs = lf >= 0 ? sift_card_col(v, (uint32) lf) : NULL;

				if (cs != NULL)
					return out[3] = F2U(in[1] == 0 ? cs->zone_overlap_ratio : ((cs->flags & SIFT_CSTAT_HAS_NDV) && cs->ndv_est > 0 ? cs->ndv_est : 0.0)), P2U(v) | (in[1] == 0 ? 1U : 0U);
			}
			return P2U(v);
		}
		case 43: return b == 0 ? (uint64) sift_agg_scope_candidate(U2P(a), U2P(in[0]), U2P(in[1])) : b == 1 ? (uint64) sift_agg_scope_index_usable(U2P(a), U2P(in[0])) : b == 2 ? (uint64) sift_agg_scope_count(U2P(a)) : b == 3 ? (uint64) sift_agg_scope_compile_member_rollup(U2P(a), U2P(in[0])) : b == 4 ? (uint64) sift_agg_scope_out_float_sum_has_nan(U2P(a), U2P(in[0])) : b == 5 ? (uint64) sift_agg_scope_const_keys(U2P(a)) : b == 6 ? (uint64) sift_agg_const_array_len(U2P(a)) : b == 7 ? P2U(sift_agg_scope_spec_pack(U2P(a))) : b == 8 ? P2U(sift_agg_scope_spec_unpack(U2P(a))) : b == 9 ? P2U(sift_agg_scope_why_subselect) : b == 10 ? (uint64) (int64) sift_agg_scope_union_key_col(U2P(a), U2P(in[0])) : b == 11 ? (uint64) sift_agg_join_has_custom_path(U2P(a)) : b == 12 ? F2U(sift_agg_normal_cost(U2P(a), -1)) : b == 13 ? F2U(sift_agg_scope_join_cost(U2P(a), (Index) in[0])) : b == 14 ? F2U(sift_agg_dim_cost(U2P(a), U2P(in[0]), U2P(in[1]))) : b == 15 ? F2U(estimate_num_groups(U2P(a), U2P(in[0]), U2F(in[1]), NULL, NULL)) : b == 16 ? F2U(sift_agg_card_group_estimate(U2P(a), U2P(in[0]), U2P(in[1]), U2P(in[2]), U2F(in[3]))) : F2U(sift_agg_quals_sel(U2P(a), U2P(in[0]), 0));
		case 44:
		{
			SiftRefusalCandidate cd = {.indexoid = (Oid) a, .amoid = (Oid) in[0], .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

			return b == 0 ? (sift_agg_scope_open(U2P(a)), 0) : b == 1 ? (sift_agg_scope_close(U2P(a)), 0) : b == 2 ? (sift_agg_tlist_add(U2P(a), U2P(in[0]), NULL, false), 0) : b == 3 ? (sift_agg_force_price(U2P(a)), 0) : b == 4 ? (sift_agg_arm_priced(U2P(a), U2F(in[0]), U2F(in[1])), 0) : b == 5 ? (in[1] == 0 ? sift_agg_arm_candidate_priced("sift_scope", &cd, U2F(in[2]), U2F(in[3])) : sift_agg_arm_candidate_refused("sift_scope", &cd, AGG_REFUSE_DERIVED_SHAPE, U2P(in[2]), true), 0) : b == 6 ? (sift_agg_scope_index_advice(U2P(a), U2P(in[0]), (AttrNumber) in[1], (AttrNumber) in[2]), 0) : b == 7 ? (sift_agg_spec_free(U2P(a)), 0) : b == 8 ? (uint64) (int64) sift_agg_leaf_attno_of(U2P(a), U2P(in[0]), (Index) in[1], (AttrNumber) in[2]) : b == 9 ? (uint64) (int64) sift_agg_top_attno_of(U2P(a), U2P(in[0]), (Index) in[1], (AttrNumber) in[2]) : b == 10 ? P2U(sift_agg_group_exprs_of(U2P(a))) : b == 11 ? P2U(sift_vn_rewrite_tlist(U2P(a))) : b == 12 ? P2U(sift_vn_rewrite_aggs(U2P(a))) : b == 13 ? P2U(sift_agg_spec_pack(U2P(a))) : b == 14 ? P2U(sift_agg_spec_unpack(U2P(a), U2P(in[0]))) : b == 15 ? P2U(sift_store_ops_require((Oid) a, in[0] != 0)) : b == 16 ? P2U(sift_scope_read_indexes(U2P(a))) : b == 17 ? (uint64) sift_scope_legs(U2P(a), (int) in[0], U2P(in[1])) : b == 18 ? (uint64) sift_scope_pairs_multiset(U2P(a), sift_scope_specs(U2P(a))->s[(int) in[0]]) : b == 19 ? (uint64) (sift_scope_specs(U2P(a)) != NULL ? sift_scope_specs(U2P(a))->n : 0) : b == 20 ? P2U(sift_scope_specs(U2P(a))->s[(int) in[0]]->key_name) : (uint64) sift_scope_fact_oid(U2P(a));
		}
		case 45:
		{
			ScopePlan  *p = U2P(a);
			RelOptInfo *rel = (b == 1 || b == 2) ? (p->leaf == NULL ? p->fact : p->leaf) : NULL;
			IndexOptInfo *ix = (b == 1 || b == 2) ? p->leaf_index : NULL;
			Cost		bo = 0, bs = 0;
			double		nd = 0.0;
			Bitmapset  *kept = NULL;

			if (b == 0)
			{
				AggPlan		f = {.root = p->root, .rel = p->fact, .out = U2P(in[1]), .relid = p->spec.relid, .index = p->index, .tab_att = p->spec.is_table && p->leaf != NULL ? sift_agg_table_attnos(p->root, p->leaf, p->fact) : NULL};
				bool		ok = sift_agg_compile_fact_source(&f, U2P(in[0]), p->irel), it = true;

				if (!ok && !p->spec.by_key && sift_agg_unnest_match_type(TupleDescAttr(RelationGetDescr(p->irel), p->spec.member_col - 1)->atttypid))
					f = (AggPlan) {.root = p->root, .rel = p->fact, .out = U2P(in[1]), .relid = p->spec.relid, .index = p->index, .tab_att = f.tab_att}, ok = (f.index != NULL ? (sift_agg_plan_index(&f, p->irel), true) : sift_agg_plan_table(&f, f.relid)) && f.ops != NULL && f.ops->jsonb != NULL && f.ops->jsonb->unnest_run != NULL && sift_agg_unnest_exists_seed(&f, U2P(in[0])) && (f.spec.ext == NULL || f.spec.ext->test_inits == NIL) && sift_agg_unnest_exists_compile(&f, U2P(in[0]), sift_agg_group_exprs_of(p->root));
				if (!ok || (f.tab_att != NULL && !sift_agg_spec_renames(&f.spec)))
					return 0;
				p->fact_tlist = f.scan_tlist, p->scan_spec = p->scan_top = f.spec;
				if (f.tab_att != NULL)
					f.spec.nparts = 1, f.spec.part_is_table = &it, f.spec.part_ncols = p->fact->max_attr, f.spec.part_attno = (AttrNumber *) f.tab_att, p->scan_spec = *sift_agg_spec_of_source(&f.spec, 0), p->scan_spec.nparts = 0;
				return 1;
			}
			if (b == 1)
				return (ix != NULL ? sift_agg_scan_price(p->root, rel, ix, 0, p->scan_spec.vqual, &bo, &bs) : sift_agg_table_spec_cost(p->root, rel, p->spec.relid, &p->scan_spec, U2F(in[0]), &bo, &bs)), out[1] = F2U(bs), out[2] = F2U(in[2] != 0 ? sift_agg_aggs_row_cost(p->root, &p->scan_spec) * U2F(in[1]) + sift_agg_group_spill_cost(&p->scan_spec, U2F(in[0]), U2F(in[1]), &nd) : 0.0), out[3] = F2U(ix != NULL ? sift_agg_index_parts(ix) : 0.0), F2U(bo);
			if (b == 2)
			{
				const bool	ps = p->root->glob->parallelModeOK && p->fact->consider_parallel && p->scan_spec.ext == NULL && sift_agg_spec_serial_why(p->root, &p->scan_spec) == NULL;
				const int	pw = (ps && !p->spec.is_table && max_parallel_workers_per_gather > 0 && sift_parallel_scan && sift_agg_par_shareable(&p->scan_spec)) ? compute_parallel_worker(rel, Max(rel->pages, (BlockNumber) 1), -1, max_parallel_workers_per_gather) : 0;

				return out[1] = F2U(sift_agg_cold_share((BlockNumber) in[1])), out[2] = (ps ? 1U : 0U) | ((uint64) (uint32) pw << 1), out[3] = (p->scan_spec.ext == NULL && sift_agg_spec_serial_why(p->root, &p->scan_spec) == NULL), F2U(ix != NULL ? sift_agg_parts_open_cost(0, rel, ix, U2F(in[0])) : 0.0);
			}
			return b == 3 ? (in[0] == 0 ? (sift_agg_part_prune_plan(U2P(in[1]), U2P(in[2]), U2P(in[3]), U2P(a)), 0) : in[0] == 1 ? F2U(sift_agg_part_prune_start_share(U2P(in[1]), U2P(a), (int) in[2])) : in[0] == 2 ? P2U(sift_agg_part_prune_pack(U2P(a))) : (sift_agg_part_prune_packed(U2P(in[1]), (int) in[2], U2P(in[3]), (int) in[4], &kept) ? (out[1] = P2U(kept), 1) : 0)) : b == 4 ? (sift_agg_spec_collect_params(U2P(a), U2P(in[0])), 0) : F2U(a != 0 ? sift_agg_index_parts(U2P(a)) : 0.0);
		}
		case 46:
		{
			const SiftStarDim *d = b == 6 ? sift_agg_star_dim_try(U2P(a), (int) in[0]) : NULL;

			return b <= 3 ? (b == 0 ? (((AggPlan *) U2P(a))->spec.route = U2P(in[0]), 0) : b == 1 ? (((AggPlan *) U2P(a))->route_why = U2P(in[0]), 0) : b == 2 ? (((AggPlan *) U2P(a))->spec.key_share = U2F(in[0]), ((AggPlan *) U2P(a))->spec.key_runs = U2F(in[1]), 0) : (((AggPlan *) U2P(a))->spec.ext->dim[(int) in[0]].scope_summary_oid = (Oid) in[1], ((AggPlan *) U2P(a))->spec.ext->dim[(int) in[0]].scope_ord = (int) in[2], ((AggPlan *) U2P(a))->spec.ext->dim[(int) in[0]].scope_keys = U2P(in[3]), 0)) : b == 4 ? (out[1] = ((const SiftAggSpec *) U2P(a))->marker != NULL ? P2U(((const SiftAggSpec *) U2P(a))->marker->router) : 0, out[2] = (uint64) ((const SiftAggSpec *) U2P(a))->relid | (((const SiftAggSpec *) U2P(a))->is_table ? (UINT64_C(1) << 32) : 0), P2U(((const SiftAggSpec *) U2P(a))->route)) : b == 5 ? (in[0] != 0 ? (((SiftAggScanSrc *) U2P(a))[(int) in[1]].router = U2P(in[2]), 0) : (out[1] = P2U(((SiftAggScanSrc *) U2P(a))->index), out[2] = P2U(((SiftAggScanSrc *) U2P(a))->ops), P2U(((SiftAggScanSrc *) U2P(a))->router))) : b == 6 ? (d == NULL ? 0 : (out[1] = P2U(d->exact), out[2] = (uint64) d->nexact, d->shape.kcls[0] == SSC_INT && !d->shape.null_safe && !d->shape.date_to_ts_mask && !d->shape.dim_date_to_ts_mask && d->exact != NULL)) : (in[0] == 0 ? (((PlannerInfo *) U2P(a))->parse->targetList = U2P(in[1]), 0) : in[0] == 1 ? (((RelOptInfo *) U2P(in[1]))->reltarget = U2P(in[2]), 0) : in[0] == 2 ? (((PlannerInfo *) U2P(a))->upper_targets[UPPERREL_GROUP_AGG] = U2P(in[1]), 0) : in[0] == 3 ? (((GroupPathExtraData *) U2P(in[1]))->havingQual = U2P(in[2]), 0) : in[0] == 5 ? (((PathTarget *) U2P(in[1]))->exprs = U2P(in[2]), 0) : (((Query *) U2P(a))->jointree->quals = U2P(in[1]), 0));
		}
		default: return 0;
	}
}

SiftStatus
sift_pg_scope_cat(uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		out[0] = scope_cat_dispatch(op, a, b, c, in_u64, out);
	}
	SIFT_HOST_CATCH();
	return st;
}

static uint64
scope_exec_dispatch(uint32 op, uint64 a, uint64 b, int c, const uint64 *in, uint64 *out)
{
	switch (op * 8 + (uint32) c)
	{
		/* op 1: GUCs, cost globals, limits, MemoryContext */
		case 8:
			if (b == 1)
				return out[1] = F2U(cpu_tuple_cost), out[2] = F2U(cpu_index_tuple_cost), out[3] = F2U(seq_page_cost), F2U(cpu_operator_cost);
			if (b == 2)
				return out[1] = F2U(parallel_setup_cost), out[2] = (uint64) sift_limit(scope_member_array_max, MaxAllocSize - ARR_OVERHEAD_NONULLS(1)), out[3] = (uint64) sift_cache_scan_bytes(), F2U(random_page_cost);
			out[1] = (uint64) (int64) work_mem, out[2] = (uint64) (int64) max_parallel_workers_per_gather, out[3] = (uint64) sift_limit(route_memo_entries, SIFT_ROUTE_MEMO_MAX);
			return (sift_agg_scope ? 1U : 0U) | (sift_enable_agg ? 2U : 0U) | (sift_planning_without_sift_agg ? 4U : 0U) | (sift_agg_force ? 8U : 0U) | (sift_agg_exact_float ? 16U : 0U) | (sift_parallel_scan ? 32U : 0U) | (parallel_leader_participation ? 64U : 0U) | (SIFT_JSON_NULL_CAST_RAISES ? 128U : 0U) | ((uint64) JOIN_UNIQUE_OUTER << 16)
#if PG_VERSION_NUM >= 190000
				| 256U
#endif
				;
		case 9:
			if (b == 6)
			{
				MemoryContextCallback *cb = MemoryContextAllocZero(U2P(a), sizeof(MemoryContextCallback));

				return cb->func = shared_route_gone_cb, cb->arg = U2P(a), MemoryContextRegisterResetCallback(U2P(a), cb), 0;
			}
			return b == 0 ? P2U(CurrentMemoryContext) : b == 1 ? P2U(MemoryContextSwitchTo(U2P(a))) : b == 2 ? P2U(sift_mem_allocset_create(U2P(a), U2P(in[0]))) : b == 3 ? (MemoryContextDelete(U2P(a)), 0) : b == 4 ? P2U(MemoryContextAlloc(U2P(a), (Size) in[0])) : b == 5 ? P2U(MemoryContextAllocZero(U2P(a), (Size) in[0])) : b == 7 ? P2U(MemoryContextAllocExtended(U2P(a), (Size) in[0], MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO)) : P2U(sift_rs_own(U2P(a), U2P(in[0]), (void (*) (void *)) U2P(in[1])));
		/* op 2: Executor / PlanState / TupleTableSlot / Explain */
		case 16:
		{
			bool		nl = false;
			ExprContext *ec = U2P(b);
			TupleTableSlot *sv;

			if (in[7] == 6)
				return out[2] = exprType((Node *) ((ExprState *) U2P(a))->expr), out[0] = (uint64) ExecEvalExprSwitchContext(U2P(a), U2P(b), &nl), out[1] = nl, out[0];
			if (in[7] == 7)
				return sv = ec->ecxt_scantuple, ec->ecxt_scantuple = U2P(in[0]), nl = ExecQual(U2P(a), ec), ec->ecxt_scantuple = sv, nl;
			return in[7] == 0 ? P2U(ExecInitNode(U2P(a), U2P(b), (int) in[0])) : in[7] == 1 ? (ExecEndNode(U2P(a)), 0) : in[7] == 2 ? (ExecReScan(U2P(a)), 0) : in[7] == 3 ? P2U(ExecProcNode(U2P(a))) : in[7] == 4 ? P2U(ExecInitExpr(U2P(a), U2P(b))) : in[7] == 5 ? P2U(ExecInitQual(U2P(a), NULL)) : in[7] == 8 ? (ExecIndexEvalRuntimeKeys(U2P(a), U2P(b), (int) in[0]), 0) : (sift_cscan_rescan(U2P(a)), 0);
		}
		case 17:
		{
			PlanState  *ps = U2P(a);
			CustomScanState *css = U2P(a);
			TupleTableSlot *sl = U2P(a);

			if (b == 2)
				return css->custom_ps = U2P(in[0]), (in[1] != 0 ? (outerPlanState(css) = U2P(in[1]), 0) : 0), 0;
			if (b == 5)
				return in[0] != 0 ? (((ScopeScanState *) U2P(a))->rs = U2P(in[1]), 0) : P2U(((ScopeScanState *) U2P(a))->rs);
			if (b == 6)
				return in[0] != 0 ? (((UnionSemiProbeState *) U2P(a))->rs = U2P(in[1]), 0) : P2U(((UnionSemiProbeState *) U2P(a))->rs);
			if (b == 7)
				return P2U(ps->state->es_param_list_info);
			if (b == 8)
				return (uint64) (((const SiftAggSpec *) U2P(a))->ext != NULL && ((const SiftAggSpec *) U2P(a))->ext->unnest);
			if (b == 9)
				return in[0] == 0 ? (((SiftAggSpec *) U2P(a))->relid = (Oid) in[1], 0) : in[0] == 1 ? P2U(((const SiftAggSpec *) U2P(a))->indexqual) : in[0] == 2 ? (((SiftAggSpec *) U2P(a))->scope_weights = U2P(in[1]), 0) : (((SiftAggSpec *) U2P(a))->relid = InvalidOid, ((SiftAggSpec *) U2P(a))->is_table = false, 0);
			out[1] = b == 0 ? P2U(ps->state->es_snapshot) : b == 1 ? P2U(css->custom_ps) : b == 3 ? (sl != NULL && sl->tts_tupleDescriptor != NULL ? (uint64) sl->tts_tupleDescriptor->natts : 0) : (in != NULL && in[0] != 0 ? (uint64) ExecGetResultType(U2P(in[0]))->natts : 0), out[2] = b == 0 ? P2U(ps->state->es_query_cxt) : b == 1 ? P2U(ps->ps_ProjInfo) : b == 3 && sl != NULL ? P2U(sl->tts_values) : 0, out[3] = b == 0 ? P2U(ps->plan) : b == 1 ? P2U(ps->ps_ExprContext->ecxt_per_tuple_memory) : b == 3 && sl != NULL ? P2U(sl->tts_isnull) : 0;
			return b == 0 ? P2U(ps->ps_ExprContext) : b == 1 ? P2U(css->ss.ss_ScanTupleSlot) : b == 3 ? (uint64) TupIsNull(sl) : P2U(sl->tts_tupleDescriptor);
		}
		case 18:
		{
			bool		nl = false;
			const ScopeShow sh = b == 14 ? (ScopeShow) {U2P(in[0]), U2P(in[1]), U2P(in[2]), (int64) in[3], U2P(in[4])} : (ScopeShow) {0};

			if (b == 13)
			{
				pgstat_count_index_scan((Relation) U2P(a));
				return 0;
			}
			return b >= 10 ? (b == 10 ? (uint64) ((ExplainState *) U2P(a))->analyze : b == 11 ? (ExplainPropertyText(U2P(in[0]), U2P(in[1]), U2P(a)), 0) : b == 12 ? (ExplainPropertyInteger(U2P(in[0]), NULL, (int64) in[1], U2P(a)), 0) : b == 14 ? (sift_agg_scope_show(&sh, U2P(in[5]), U2P(in[6]), U2P(a)), 0) : (sift_agg_scope_show_scan(U2P(in[0]), (int) in[1], U2P(in[2]), in[3] != 0, U2P(a)), 0)) : b == 5 ? (((ExprContext *) U2P(a))->ecxt_scantuple = U2P(in[0]), ((ExprContext *) U2P(a))->ecxt_outertuple = U2P(in[1]), 0) : b == 6 ? (out[0] = (uint64) slot_getattr(U2P(a), (int) in[0], &nl), out[1] = nl, out[0]) : b == 0 ? (ExecClearTuple(U2P(a)), 0) : b == 1 ? P2U(ExecStoreVirtualTuple(U2P(a))) : b == 2 ? P2U(ExecCopySlot(U2P(a), U2P(in[0]))) : b == 3 ? P2U(ExecProject(U2P(a))) : (slot_getallattrs(U2P(a)), 0);
		}
		/* op 3: Btree scan/probe + UnionMemberMemo ring */
		case 24:
		{
			ScanKeyData sk[2];
			IndexScanDesc sc;
			TupleTableSlot *sl;
			const int	nk = (int) in[0];

			if (nk == 0)
				return in[7] == 1 ? (uint64) index_getnext_slot(U2P(a), ForwardScanDirection, U2P(b)) : (ExecDropSingleTupleTableSlot(U2P(b)), index_endscan(U2P(a)), 0);
			ScanKeyInit(&sk[0], (AttrNumber) in[1], BTEqualStrategyNumber, (RegProcedure) in[2], (Datum) in[3]);
			if (nk == 2)
				ScanKeyInit(&sk[1], (AttrNumber) in[4], BTEqualStrategyNumber, (RegProcedure) in[5], (Datum) in[6]);
			sc = sift_index_beginscan(U2P(a), U2P(b), U2P(in[7]), nk), index_rescan(sc, sk, nk, NULL, 0), sl = table_slot_create(U2P(a), NULL);
			if (nk == 2)
			{
				const bool	f = index_getnext_slot(sc, ForwardScanDirection, sl);

				return ExecDropSingleTupleTableSlot(sl), index_endscan(sc), f;
			}
			return out[1] = P2U(sl), P2U(sc);
		}
		case 25:
		{
			uint32		n = 0;

			if (b <= 3)
				return b == 0 ? P2U(&union_memo[(int) a]) : b == 1 ? (((UnionMemberMemo *) U2P(a))->memo.used = sift_cache_tick(), sift_scope_changed(U2P(in[0]), (int) in[1], ((UnionMemberMemo *) U2P(a))->stamp, U2P(in[2]), 64, U2P(in[3]), 1, NULL, U2P(in[4])) == SIFT_CONN_OK) : b == 2 ? (out[0] = P2U(sift_scope_members(U2P(a), U2P(in[0]), U2P(in[1]), NULL, U2P(in[2]), U2P(in[3]), 1, &n)), out[1] = n, out[0]) : (sift_scope_take(U2P(a), (int) in[0], U2P(in[1]), U2P(in[2])) == SIFT_CONN_OK);
			{
				UnionMemberMemo *m = a != 0 ? U2P(a) : &union_memo[SIFT_RING_SLOT(union_memo_ring, UNION_MEMO_N)];
				MemoryContext mcx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope union members");

				return sift_scope_memo_register(&union_memo_reg, &union_memo_kind), sift_scope_memo_publish(&m->memo, mcx) ? (out[1] = P2U(mcx), P2U(m)) : 0;
			}
		}
		/* op 4: SiftAggGroup / AggAcc / SiftVec / Scan */
		case 32: return b == 0 ? P2U(sift_agg_group_new(U2P(a), U2P(in[0]), U2P(in[1]))) : b == 1 ? (sift_agg_group_finish(U2P(a)), 0) : b == 2 ? (sift_agg_group_free(U2P(a)), 0) : b == 3 ? (uint64) sift_agg_group_next(U2P(a), U2P(in[0]), U2P(in[1])) : b == 4 ? (out[1] = sift_agg_group_takes_cells(U2P(a)), P2U(((SiftAggGroup *) U2P(a))->spec)) : b == 5 ? (sift_agg_group_update(U2P(a), U2P(in[0]), U2P(in[1]), U2P(in[2])), 0) : b == 6 ? (sift_agg_group_update_cells(U2P(a), U2P(in[0]), U2P(in[1]), U2P(in[2]), U2P(in[3])), 0) : b == 7 ? (group_filter_invalidate(U2P(a)), 0) : b == 8 ? (sift_agg_acc_combine(group_acc_op(U2P(a)), sift_agg_nan_op(U2P(a)), U2P(in[0]), U2P(in[1])), 0) : b == 9 ? (sift_agg_exec_begin(U2P(a), U2P(in[0])), 0) : b == 10 ? (sift_agg_exec_reset(U2P(a)), 0) : b == 11 ? (sift_agg_qual_scankeys(U2P(a), ((const SiftAggSpec *) U2P(in[0]))->jsonqual, U2P(in[1]), ((const SiftAggSpec *) U2P(in[0]))->indexqual, 1, U2P(in[2]), U2P(in[3]), U2P(in[4]), U2P(in[5])), 0) : b == 13 ? (((SiftAggBatchFn) U2P(a))(U2P(in[0]), U2P(in[1]), U2P(in[2]), U2P(in[3])), 0) : (sift_phase_visit(sift_resource_id(scope_members_lookup, member_pairs_visits, count)), 0);
		case 33:
		{
			const SiftAggCall *ac = U2P(a);
			AggAcc	   *acc = U2P(b);
			const SiftVec *v = U2P(in[0]);
			const uint16 r = (uint16) in[1];
			bool		nl = false;

			return in[2] == 8 ? (out[0] = (uint64) sift_agg_vec_datum(U2P(a), (uint16) b, (Oid) in[0], 0, &nl), out[1] = nl, out[0]) : in[2] == 0 ? ((sift_agg_agg_takes_nan(ac) ? 1U : 0U) | (group_sum_wide(ac) ? 2U : 0U) | (v != NULL && acc_nan_row(v, r) ? 4U : 0U) | (v != NULL && is_valid(v, r) ? 8U : 0U)) : in[2] == 2 ? (fsum_add(acc, ((const double *) v->data)[r], sift_agg_nan_op(ac)), out[1] = (uint64) (int64) fsum_top(acc), (fsum_top(acc) >= 0 ? (fsum_cols(acc, U2P(in[3])), 0) : 0), 0) : in[2] == 1 ? (acc_wide_set_nan(acc), 0) : in[2] == 3 ? (fsum_set_cols(acc, U2P(in[3])), 0) : in[2] == 4 ? (v->type == SVEC_NUM256 ? acc_wide_add_i256(acc, &((const SiftI256 *) v->data)[r]) : v->type == SVEC_NUM128 ? acc_wide_add_i128(acc, ((const SiftI128 *) v->data)[r]) : acc_wide_add_i64(acc, sift_vec_int(v, r)), 0) : in[2] == 5 ? (acc_wide_combine(acc, U2P(in[3])), 0) : in[2] == 6 ? (acc_set_i128(acc, (SiftI128) {.lo = in[3], .hi = (int64) in[4]}), 0) : (uint64) sift_vec_int(group_sum_narrow(v), r);
		}
		case 34:
		{
			const SiftStoreOps *ops = U2P(in[1]);
			SiftAggScanSrc src = sift_agg_scan_src_make(U2P(a), U2P(b), U2P(in[0]), ops);
			ArrayType  *m = U2P(in[2]);
			const int	nk = (int) in[4];
			const char *sb = U2P(in[11]);

			src.router = U2P(in[3]), src.keys = U2P(in[5]), src.nkeys = nk + (m != NULL), src.rtkeys = U2P(in[6]), src.nrt = (int) in[7];
			if (m != NULL)
				sift_agg_scope_member_key(&src.keys[nk], (int) in[8], m);
			if (in[12] != 0)
				return ops->jsonb->unnest_run(U2P(a), U2P(in[9]), U2P(b), U2P(in[0]), src.keys, src.nkeys, U2P(in[10]), src.router, U2P(in[13]), NULL), 0;
			{
				const int	w = in[14] == 0 ? sift_agg_par_run(&src, U2P(in[9]), m, (int) in[8], U2P(in[10]), U2P(in[13]), &sb) : 0;

				if (w == 0)
					ops->zone->scan_run(U2P(a), U2P(in[9]), U2P(b), U2P(in[0]), src.keys, src.nkeys, U2P(in[10]), NULL, 0, src.router, U2P(in[13]), NULL, NULL, NULL);
				return out[1] = P2U(sb), (uint64) w;
			}
		}
		/* op 5: SiftStoreOps / SiftScopeOps vtable */
		case 40:
		{
			const SiftStoreOps *o = U2P(a);
			int64		kp = 0, tot = 0;
			uint64		rw = 0;
			double		ex = 1.0;
			int			ord = 0;
			Expr	   *ks = NULL;
			Oid			sm = InvalidOid;

			if (b == 100)
				return (o != NULL && o->scope != NULL ? 1U : 0U) | (o != NULL && o->scope != NULL && o->scope->build_router != NULL ? 2U : 0U) | (o != NULL && o->scope != NULL && o->scope->build_member_router != NULL ? 4U : 0U) | (o != NULL && o->scope != NULL && o->scope->router_counts != NULL ? 8U : 0U) | (o != NULL && o->scope != NULL && o->scope->router_intersect != NULL ? 16U : 0U) | (o != NULL && o->scope != NULL && o->scope->router_equal != NULL ? 32U : 0U) | (o != NULL && o->scope != NULL && o->scope->route_key != NULL ? 64U : 0U) | (o != NULL && o->scope != NULL && o->scope->route_member != NULL ? 128U : 0U) | (o != NULL && o->scope != NULL && o->scope->key_rows != NULL ? 256U : 0U) | (o != NULL && o->scope != NULL && o->scope->route_share_est != NULL ? 512U : 0U) | (o != NULL && o->jsonb != NULL && o->jsonb->exact_values ? 1024U : 0U) | (o != NULL && o->jsonb != NULL && o->jsonb->int_casts ? 2048U : 0U) | (o != NULL && o->jsonb != NULL && o->jsonb->key_leaf != NULL ? 4096U : 0U) | (o != NULL && o->cached_open != NULL ? 8192U : 0U) | (o != NULL && o->order != NULL ? 16384U : 0U);
			return b <= 1 ? P2U(b != 0 ? o->scope->build_member_router(U2P(in[0]), U2P(in[1]), (int) in[2], U2P(in[3]), U2P(in[4]), (int) in[5], U2P(in[6])) : o->scope->build_router(U2P(in[0]), U2P(in[1]), (int) in[2], U2P(in[3]), U2P(in[4]), (int) in[5], U2P(in[6]))) : b == 2 ? P2U(o->scope->router_intersect(U2P(in[0]), U2P(in[1]), U2P(in[2]))) : b == 3 ? (o->scope->router_counts(U2P(in[0]), &kp, &tot), out[1] = (uint64) tot, out[2] = o->scope->router_nparts != NULL ? F2U(o->scope->router_nparts(U2P(in[0]))) : 0, (uint64) kp) : b == 4 ? (uint64) o->scope->router_equal(U2P(in[0]), U2P(in[1])) : b == 5 ? (((const SiftScopeOps *) (in[5] != 0 ? U2P(in[5]) : o->scope))->key_rows != NULL && ((const SiftScopeOps *) (in[5] != 0 ? U2P(in[5]) : o->scope))->key_rows((Oid) in[0], (Oid) in[1], (int) in[2], U2P(in[3]), (int) in[4], &rw) ? (out[1] = rw, 1) : 0) : b == 6 ? (o->scope->route_share_est != NULL && o->scope->route_share_est((Oid) in[0], (int) in[1], U2P(in[2]), (int) in[3], &ex) ? (out[1] = F2U(ex), 1) : 0) : (o->scope->route_key(U2P(in[0]), U2P(in[1]), U2P(in[2]), U2P(in[3]), (AttrNumber) in[4], (AttrNumber) in[5], &ord, &ks, &sm) ? (out[1] = (uint64) (int64) ord, out[2] = P2U(ks), out[3] = sm, 1) : 0);
		}
		case 41:
		{
			const SiftScopeOps *sc = U2P(a);
			const SiftStoreOps *o = U2P(a);
			bool		pub = false;
			int			dm = 0;
			double		dlp = 0.0;

			if (b < 10)
				return b == 0 ? (uint64) (sc->members_covered != NULL && sc->members_covered((Oid) in[0], (Oid) in[1], (int) in[2], (int64) in[3], U2P(in[4]), (int) in[5])) : b == 1 ? (sc->topk_window_in_reach != NULL ? (uint64) sc->topk_window_in_reach((Oid) in[0], (Oid) in[1], (int) in[2], U2P(in[3]), (int) in[4], (int64) in[5], (int) in[6]) : 2) : b == 2 ? (sc->key_summary_state != NULL && sc->key_summary_state((Oid) in[0], (Oid) in[1], (int) in[2], U2P(in[3]), (int) in[4], &pub, &dm, &dlp) ? (out[1] = pub, out[2] = (uint64) (int64) dm, out[3] = F2U(dlp), 1) : 0) : b == 3 ? (uint64) (sc->ring_col != NULL && sc->ring_col(U2P(in[0]), (int) in[1])) : b == 4 ? P2U(sc->exec) : b == 5 ? P2U(o->scope->exec) : P2U(o->scope);
			return b == 10 ? (uint64) o->leaf_holds((Oid) in[0], in[1] != 0, (int) in[2], (SiftAggClass) in[3]) : b == 11 ? (uint64) (o->cached_open != NULL && o->cached_open((Oid) in[0])) : b == 12 ? (uint64) (int64) (o->order != NULL ? o->order->lead_att((Oid) in[0], in[1] != 0) : 0) : b == 13 ? (uint64) (int64) o->jsonb->key_leaf((Oid) in[0], in[1] != 0, (int) in[2], U2P(in[3])) : b == 14 ? P2U(o->zone->compile_quals(U2P(in[0]), U2P(in[1]), U2P(in[2]), U2P(in[3]))) : b == 15 ? (o->zone->bind_quals(U2P(in[0]), U2P(in[1]), U2P(in[2])), 0) : b == 16 ? (o->zone->scan_table(U2P(in[0]), U2P(in[1]), U2P(in[2]), U2P(in[3]), U2P(in[4]), NULL, 0, U2P(in[5]), NULL, NULL, NULL), 0) : b == 17 ? (o->jsonb->unnest_run(U2P(in[0]), U2P(in[1]), U2P(in[2]), NULL, NULL, 0, U2P(in[3]), U2P(in[4]), U2P(in[5]), NULL), 0) : (o->scope->key_members(U2P(in[0]), U2P(in[1]), (int) in[2], U2P(in[3]), (Oid) in[4], U2P(in[5]), (int) in[6], (Oid) in[7], U2P(in[8]), (int) in[9], U2P(in[10]), in[11] != 0, U2P(in[12]), U2P(in[13])), 0);
		}
		default: return 0;
	}
}

SiftStatus
sift_pg_scope_exec(uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		out[0] = scope_exec_dispatch(op, a, b, c, in_u64, out);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- PG CustomPath / CustomScan method tables & SIFT_RS_CALL trampolines ---- */
static Plan *
scope_plan_path_cb(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	void	   *plan = NULL;
	SIFT_RS_CALL(NULL, sift_rs_scope_plan_path(r, rl, b, tl, cl, cp, &plan, &_sift_eb));
	return plan;
}
const CustomPathMethods sift_agg_scope_path_methods = {"Sift Scope Summary", scope_plan_path_cb, NULL};
static void scan_begin_cb(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(0, n, e, NULL, f, NULL, &_sift_eb)); }
static void scan_end_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(3, n, NULL, NULL, 0, NULL, &_sift_eb)); }
static void scan_rescan_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(4, n, NULL, NULL, 0, NULL, &_sift_eb)); }
static void scan_explain_cb(CustomScanState *n, List *a, ExplainState *e) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(5, n, a, e, 0, NULL, &_sift_eb)); }
static bool scan_recheck_cb(ScanState *ss, TupleTableSlot *slot) { return true; }
static TupleTableSlot *
scan_next_cb(ScanState *ss)
{
	void	   *slot = NULL;
	SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(1, ss, NULL, NULL, 0, &slot, &_sift_eb));
	return slot;
}
static TupleTableSlot *
scan_join_next_cb(ScanState *ss)
{
	TupleTableSlot *row = ExecProcNode((PlanState *) linitial(((CustomScanState *) ss)->custom_ps));
	return TupIsNull(row) ? NULL : ExecCopySlot(ss->ss_ScanTupleSlot, row);
}
static TupleTableSlot *
scan_exec_cb(CustomScanState *node)
{
	MemoryContext old = CurrentMemoryContext;
	void	   *use_join = NULL;
	TupleTableSlot *slot;
	SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(2, node, node->ss.ps.state, NULL, 0, &use_join, &_sift_eb));
	slot = ExecScan(&node->ss, use_join != NULL ? scan_join_next_cb : scan_next_cb, scan_recheck_cb);
	MemoryContextSwitchTo(old);
	return slot;
}
static const CustomExecMethods scan_exec_methods = {.CustomName = "Sift Scope Scan", .BeginCustomScan = scan_begin_cb, .ExecCustomScan = scan_exec_cb, .EndCustomScan = scan_end_cb, .ReScanCustomScan = scan_rescan_cb, .ExplainCustomScan = scan_explain_cb};
SIFT_CSCAN_CREATE_STATE(scan_create_state, ScopeScanState, scan_exec_methods, NULL)
const CustomScanMethods sift_agg_scope_scan_methods = {"Sift Scope Scan", scan_create_state};
static Plan *
union_plan_cb(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	void	   *plan = NULL;
	SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(0, r, rl, b, tl, cl, cp, 0, &plan, &_sift_eb));
	return plan;
}
static TupleTableSlot *
union_exec_cb(CustomScanState *node)
{
	void	   *slot = NULL;
	SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(2, node, NULL, NULL, NULL, NULL, NULL, 0, &slot, &_sift_eb));
	return slot;
}
static void union_begin_cb(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(1, n, e, NULL, NULL, NULL, NULL, f, NULL, &_sift_eb)); }
static void union_end_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(3, n, NULL, NULL, NULL, NULL, NULL, 0, NULL, &_sift_eb)); }
static void union_rescan_cb(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(4, n, NULL, NULL, NULL, NULL, NULL, 0, NULL, &_sift_eb)); }
static const CustomExecMethods union_exec_methods = {.CustomName = "Sift Scope Union Semi-Probe", .BeginCustomScan = union_begin_cb, .ExecCustomScan = union_exec_cb, .EndCustomScan = union_end_cb, .ReScanCustomScan = union_rescan_cb};
SIFT_CSCAN_CREATE_STATE(union_create_state, UnionSemiProbeState, union_exec_methods, NULL)
const CustomPathMethods sift_agg_scope_union_path_methods = {"Sift Scope Union Semi-Probe", union_plan_cb, NULL};
const CustomScanMethods sift_agg_scope_union_semi_probe_methods = {"Sift Scope Union Semi-Probe", union_create_state};
