/*
 * host_pg/agg_plan_pg_unnest.c - Thin SIFT_HOST_TRY-guarded PostgreSQL C-API
 * leaf primitives for Rust unnest planning and execution (`unnest_pg`).
 *
 * Every fallible PG or external Sift C call runs inside SIFT_HOST_TRY so no
 * siglongjmp ever unwinds across a Rust stack frame.
 */
/* check-memory: allow-allocs leaf allocations mirror PG planner/executor contexts */
#include "postgres.h"
#include "catalog/namespace.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_statistic_d.h"
#include "funcapi.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/typcache.h"
#include "agg/cost/card.h"
#include "agg/datum.h"
#include "agg/exists_plan.h"
#include "agg/expr/num.h"
#include "agg/first/node.h"
#include "agg/join/pairs.h"
#include "agg/jsonb_check.h"
#include "agg/jsonpath.h"
#include "agg/par/pg.h"
#include "agg/pg_exec.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/star/run.h"
#include "agg/unique_key.h"
#include "agg/unnest/cells_int.h"
#include "col/am/preds.h"
#include "core/opclass.h"
#include "host_pg/ffi_pg.h"

#define UN_C(T, x) ((const T *) (x))
#define UN_M(T, x) ((T *) (x))

typedef struct SiftUnPgNode
{
	uint64		u64s[2];
	double		f64;
	void	   *ptrs[8];
	const char *cstr;
	uint32		u32s[4];
	int32		i32s[8];
	uint16		tag, _pad[3];
} SiftUnPgNode;

typedef struct SiftUnPgReq
{
	uint64		u64s[4];
	int64		i64s[4];
	double		f64s[4];
	void	   *p[8];
	uint32		u32s[8];
	int32		i32s[8];
} SiftUnPgReq;

typedef struct SiftUnCbCtx
{
	void	   *cb, *ctx;
	SiftStatus	st;
	SiftErrBuf *err;
} SiftUnCbCtx;

extern SiftStatus sift_pg_un_node_inspect(const void *node, uint32 hint, SiftUnPgNode *out, SiftErrBuf *err);
extern SiftStatus sift_pg_un_list_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_un_ast_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_un_cat_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_un_plan_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_un_exec_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err);

static void
un_raise_read(const void *arg, int col)
{
	sift_error_throw(((ErrorData *const *) arg)[col]);
}

static bool
un_add_kid(Node *n, List **kids)
{
	*kids = lappend(*kids, n);
	return false;
}

static Node *
un_mut_cb(Node *n, SiftUnCbCtx *mc)
{
	return mc->st != SIFT_STATUS_OK ? n :
		(Node *) ((void *(*) (void *, void *, SiftStatus *, SiftErrBuf *)) mc->cb)(n, mc->ctx, &mc->st, mc->err);
}

static bool
un_walk_cb(Node *n, SiftUnCbCtx *wc)
{
	return wc->st != SIFT_STATUS_OK ? true :
		((bool (*) (void *, void *, SiftStatus *, SiftErrBuf *)) wc->cb)(n, wc->ctx, &wc->st, wc->err);
}

static void
un_inspect_plan_or_state(const Node *n, uint32 hint, SiftUnPgNode *out)
{
	if (hint == 1 || IsA(n, SeqScan) || IsA(n, IndexScan) || IsA(n, IndexOnlyScan) || IsA(n, BitmapHeapScan) || IsA(n, NestLoop) || IsA(n, Limit) || IsA(n, Result) || IsA(n, SubqueryScan) || IsA(n, Sort) || IsA(n, CustomScan))
	{
		int32		sk = IsA(n, SeqScan) ? 1 : IsA(n, IndexScan) ? 2 : IsA(n, IndexOnlyScan) ? 3 : IsA(n, BitmapHeapScan) ? 4 : IsA(n, NestLoop) ? 5 : IsA(n, Limit) ? 6 : IsA(n, Result) ? 7 : IsA(n, SubqueryScan) ? 8 : IsA(n, Sort) ? 9 : IsA(n, CustomScan) ? 10 : 0;
		int32		a1 = (sk >= 1 && sk <= 4) || sk == 8 ? (int32) UN_C(Scan, n)->scanrelid : sk == 5 ? (int32) UN_C(NestLoop, n)->join.jointype : sk == 6 ? (int32) UN_C(Limit, n)->limitOption : 0;
		void	   *p2 = sk == 2 ? (void *) UN_C(IndexScan, n)->indexqualorig : sk == 3 ? (void *) (UN_C(IndexOnlyScan, n)->recheckqual ? UN_C(IndexOnlyScan, n)->recheckqual : UN_C(IndexOnlyScan, n)->indexqual) : sk == 4 ? (void *) UN_C(BitmapHeapScan, n)->bitmapqualorig : sk == 5 ? (void *) UN_C(NestLoop, n)->nestParams : sk == 6 ? (void *) UN_C(Limit, n)->limitCount : sk == 7 ? (void *) UN_C(Result, n)->resconstantqual : NULL;
		void	   *p3 = sk == 3 ? (void *) UN_C(IndexOnlyScan, n)->indextlist : sk == 5 ? (void *) UN_C(NestLoop, n)->join.joinqual : sk == 6 ? (void *) UN_C(Limit, n)->limitOffset : NULL;
		*out = (SiftUnPgNode) {.tag = 42, .f64 = UN_C(Plan, n)->total_cost, .i32s = {sk, a1}, .ptrs = {UN_C(Plan, n)->targetlist, UN_C(Plan, n)->qual, p2, p3}};
	}
	else if (hint == 2 || IsA(n, SubqueryScanState) || IsA(n, CustomScanState) || IsA(n, IndexScanState) || IsA(n, IndexOnlyScanState) || IsA(n, BitmapIndexScanState) || IsA(n, BitmapHeapScanState) || IsA(n, SeqScanState))
	{
		int32		sk = IsA(n, SubqueryScanState) ? 1 : IsA(n, CustomScanState) ? 2 : IsA(n, IndexScanState) ? 3 : IsA(n, IndexOnlyScanState) ? 4 : IsA(n, BitmapIndexScanState) ? 5 : IsA(n, BitmapHeapScanState) || IsA(n, SeqScanState) ? 6 : 0;
		void	   *p3 = sk == 1 ? (void *) UN_C(SubqueryScanState, n)->subplan : sk == 2 && UN_C(CustomScanState, n)->custom_ps ? linitial(UN_C(CustomScanState, n)->custom_ps) : NULL;
		void	   *p4 = sk == 3 || sk == 4 || sk == 6 ? (void *) UN_C(ScanState, n)->ss_currentRelation : NULL;
		void	   *p5 = sk == 3 ? (void *) UN_C(IndexScanState, n)->iss_RelationDesc : sk == 4 ? (void *) UN_C(IndexOnlyScanState, n)->ioss_RelationDesc : sk == 5 ? (void *) UN_C(BitmapIndexScanState, n)->biss_RelationDesc : NULL;
		*out = (SiftUnPgNode) {.tag = 43, .i32s = {sk}, .ptrs = {UN_C(PlanState, n)->plan, outerPlanState(n), innerPlanState(n), p3, p4, p5}};
	}
	else
		out->tag = 44;
}

SiftStatus
sift_pg_un_node_inspect(const void *node_ptr, uint32 hint, SiftUnPgNode *out, SiftErrBuf *err)
{
	const Node *n = UN_C(Node, node_ptr);
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		memset(out, 0, sizeof(*out));
		if (n == NULL)
			out->tag = 0;
		else if (hint != 0)
			un_inspect_plan_or_state(n, hint, out);
		else if (IsA(n, Var))
			*out = (SiftUnPgNode) {.tag = 1, .i32s = {(int32) UN_C(Var, n)->varno, UN_C(Var, n)->varattno, (int32) UN_C(Var, n)->varlevelsup, UN_C(Var, n)->vartypmod}, .u32s = {UN_C(Var, n)->vartype, UN_C(Var, n)->varcollid}, .ptrs = {UN_C(Var, n)->varnullingrels}};
		else if (IsA(n, Const))
			*out = (SiftUnPgNode) {.tag = 2, .i32s = {UN_C(Const, n)->consttypmod, UN_C(Const, n)->constlen, UN_C(Const, n)->constisnull, UN_C(Const, n)->constbyval}, .u32s = {UN_C(Const, n)->consttype, UN_C(Const, n)->constcollid}, .u64s = {(uint64) UN_C(Const, n)->constvalue}};
		else if (IsA(n, Param))
			*out = (SiftUnPgNode) {.tag = 3, .i32s = {(int32) UN_C(Param, n)->paramkind, UN_C(Param, n)->paramid, UN_C(Param, n)->paramtypmod}, .u32s = {UN_C(Param, n)->paramtype, UN_C(Param, n)->paramcollid}};
		else if (IsA(n, OpExpr))
			*out = (SiftUnPgNode) {.tag = 4, .i32s = {UN_C(OpExpr, n)->location}, .u32s = {UN_C(OpExpr, n)->opno, UN_C(OpExpr, n)->opfuncid, UN_C(OpExpr, n)->opresulttype, UN_C(OpExpr, n)->inputcollid}, .ptrs = {UN_C(OpExpr, n)->args}};
		else if (IsA(n, FuncExpr))
			*out = (SiftUnPgNode) {.tag = 5, .i32s = {(int32) UN_C(FuncExpr, n)->funcformat, UN_C(FuncExpr, n)->funcvariadic, UN_C(FuncExpr, n)->location}, .u32s = {UN_C(FuncExpr, n)->funcid, UN_C(FuncExpr, n)->funcresulttype, UN_C(FuncExpr, n)->inputcollid}, .ptrs = {UN_C(FuncExpr, n)->args}};
		else if (IsA(n, BoolExpr))
			*out = (SiftUnPgNode) {.tag = 6, .i32s = {(int32) UN_C(BoolExpr, n)->boolop, UN_C(BoolExpr, n)->location}, .ptrs = {UN_C(BoolExpr, n)->args}};
		else if (IsA(n, NullTest))
			*out = (SiftUnPgNode) {.tag = 7, .i32s = {(int32) UN_C(NullTest, n)->nulltesttype, UN_C(NullTest, n)->argisrow, UN_C(NullTest, n)->location}, .ptrs = {UN_C(NullTest, n)->arg}};
		else if (IsA(n, BooleanTest))
			*out = (SiftUnPgNode) {.tag = 8, .i32s = {(int32) UN_C(BooleanTest, n)->booltesttype, UN_C(BooleanTest, n)->location}, .ptrs = {UN_C(BooleanTest, n)->arg}};
		else if (IsA(n, CaseExpr))
			*out = (SiftUnPgNode) {.tag = 9, .i32s = {UN_C(CaseExpr, n)->location}, .u32s = {UN_C(CaseExpr, n)->casetype, UN_C(CaseExpr, n)->casecollid}, .ptrs = {UN_C(CaseExpr, n)->arg, UN_C(CaseExpr, n)->args, UN_C(CaseExpr, n)->defresult}};
		else if (IsA(n, CaseWhen))
			*out = (SiftUnPgNode) {.tag = 10, .ptrs = {UN_C(CaseWhen, n)->expr, UN_C(CaseWhen, n)->result}};
		else if (IsA(n, CaseTestExpr))
			out->tag = 11;
		else if (IsA(n, ScalarArrayOpExpr))
			*out = (SiftUnPgNode) {.tag = 12, .i32s = {UN_C(ScalarArrayOpExpr, n)->useOr, UN_C(ScalarArrayOpExpr, n)->location}, .u32s = {UN_C(ScalarArrayOpExpr, n)->opno, UN_C(ScalarArrayOpExpr, n)->opfuncid, UN_C(ScalarArrayOpExpr, n)->inputcollid}, .ptrs = {UN_C(ScalarArrayOpExpr, n)->args}};
		else if (IsA(n, DistinctExpr))
			*out = (SiftUnPgNode) {.tag = 13, .u32s = {UN_C(DistinctExpr, n)->opno, UN_C(DistinctExpr, n)->opfuncid, UN_C(DistinctExpr, n)->inputcollid}, .ptrs = {UN_C(DistinctExpr, n)->args}};
		else if (IsA(n, RelabelType))
			*out = (SiftUnPgNode) {.tag = 14, .i32s = {UN_C(RelabelType, n)->resulttypmod}, .u32s = {UN_C(RelabelType, n)->resulttype, UN_C(RelabelType, n)->resultcollid}, .ptrs = {UN_C(RelabelType, n)->arg}};
		else if (IsA(n, CoerceViaIO))
			*out = (SiftUnPgNode) {.tag = 15, .u32s = {UN_C(CoerceViaIO, n)->resulttype, UN_C(CoerceViaIO, n)->resultcollid}, .ptrs = {UN_C(CoerceViaIO, n)->arg}};
		else if (IsA(n, PlaceHolderVar))
			*out = (SiftUnPgNode) {.tag = 16, .i32s = {(int32) UN_C(PlaceHolderVar, n)->phlevelsup, (int32) UN_C(PlaceHolderVar, n)->phid}, .ptrs = {UN_C(PlaceHolderVar, n)->phexpr, UN_C(PlaceHolderVar, n)->phnullingrels}};
		else if (IsA(n, SubLink))
			*out = (SiftUnPgNode) {.tag = 17, .i32s = {(int32) UN_C(SubLink, n)->subLinkType, UN_C(SubLink, n)->location}, .ptrs = {UN_C(SubLink, n)->testexpr, UN_C(SubLink, n)->subselect}};
		else if (IsA(n, SubPlan))
			*out = (SiftUnPgNode) {.tag = 18, .i32s = {(int32) UN_C(SubPlan, n)->subLinkType, UN_C(SubPlan, n)->useHashTable, UN_C(SubPlan, n)->plan_id}, .ptrs = {UN_C(SubPlan, n)->testexpr, UN_C(SubPlan, n)->parParam, UN_C(SubPlan, n)->args, UN_C(SubPlan, n)->setParam, UN_C(SubPlan, n)->paramIds}};
		else if (IsA(n, AlternativeSubPlan))
			out->tag = 19;
		else if (IsA(n, Aggref))
			*out = (SiftUnPgNode) {.tag = 20, .u32s = {UN_C(Aggref, n)->aggfnoid, UN_C(Aggref, n)->aggtype}, .ptrs = {UN_C(Aggref, n)->args, UN_C(Aggref, n)->aggfilter, UN_C(Aggref, n)->aggorder, UN_C(Aggref, n)->aggdistinct}};
		else if (IsA(n, WindowFunc))
			out->tag = 21;
		else if (IsA(n, TargetEntry))
			*out = (SiftUnPgNode) {.tag = 22, .i32s = {UN_C(TargetEntry, n)->resno, UN_C(TargetEntry, n)->resjunk}, .ptrs = {UN_C(TargetEntry, n)->expr}};
		else if (IsA(n, RestrictInfo))
			*out = (SiftUnPgNode) {.tag = 23, .i32s = {UN_C(RestrictInfo, n)->pseudoconstant, UN_C(RestrictInfo, n)->is_pushed_down, UN_C(RestrictInfo, n)->is_clone}, .ptrs = {UN_C(RestrictInfo, n)->clause, UN_C(RestrictInfo, n)->outer_relids, UN_C(RestrictInfo, n)->required_relids}};
		else if (IsA(n, Query))
		{
			const Query *q = UN_C(Query, n);
			uint32		fl = (q->hasAggs ? 1u : 0u) | (q->hasWindowFuncs ? 2u : 0u) | (q->hasTargetSRFs ? 4u : 0u) | (q->hasForUpdate ? 8u : 0u) | (q->hasModifyingCTE ? 16u : 0u) | (q->hasSubLinks ? 32u : 0u) | (q->groupClause ? 64u : 0u) | (q->groupingSets ? 128u : 0u) | (q->havingQual ? 256u : 0u) | (q->limitCount ? 512u : 0u) | (q->limitOffset ? 1024u : 0u) | (q->distinctClause ? 2048u : 0u) | (q->rowMarks ? 4096u : 0u) | (q->setOperations ? 8192u : 0u) | (q->cteList ? 16384u : 0u);
			*out = (SiftUnPgNode) {.tag = 24, .i32s = {(int32) q->commandType}, .u32s = {fl}, .ptrs = {q->jointree, q->rtable, q->targetList, q->havingQual, q->cteList, q->rteperminfos, q->groupClause}};
		}
		else if (IsA(n, FromExpr))
			*out = (SiftUnPgNode) {.tag = 25, .ptrs = {UN_C(FromExpr, n)->fromlist, UN_C(FromExpr, n)->quals}};
		else if (IsA(n, JoinExpr))
			*out = (SiftUnPgNode) {.tag = 26, .i32s = {(int32) UN_C(JoinExpr, n)->jointype, (int32) UN_C(JoinExpr, n)->rtindex}, .ptrs = {UN_C(JoinExpr, n)->larg, UN_C(JoinExpr, n)->rarg, UN_C(JoinExpr, n)->quals}};
		else if (IsA(n, RangeTblEntry))
			*out = (SiftUnPgNode) {.tag = 27, .i32s = {(int32) UN_C(RangeTblEntry, n)->rtekind, (int32) (unsigned char) UN_C(RangeTblEntry, n)->relkind, UN_C(RangeTblEntry, n)->funcordinality, UN_C(RangeTblEntry, n)->security_barrier, UN_C(RangeTblEntry, n)->inh, UN_C(RangeTblEntry, n)->lateral, UN_C(RangeTblEntry, n)->inFromCl, (int32) UN_C(RangeTblEntry, n)->perminfoindex}, .u32s = {UN_C(RangeTblEntry, n)->relid, (uint32) UN_C(RangeTblEntry, n)->jointype}, .ptrs = {UN_C(RangeTblEntry, n)->functions, UN_C(RangeTblEntry, n)->subquery, UN_C(RangeTblEntry, n)->tablesample, UN_C(RangeTblEntry, n)->securityQuals, UN_C(RangeTblEntry, n)->alias, UN_C(RangeTblEntry, n)->eref}};
		else if (IsA(n, RangeTblFunction))
			*out = (SiftUnPgNode) {.tag = 28, .i32s = {UN_C(RangeTblFunction, n)->funccolcount}, .ptrs = {UN_C(RangeTblFunction, n)->funcexpr, UN_C(RangeTblFunction, n)->funccolnames, UN_C(RangeTblFunction, n)->funccoltypes, UN_C(RangeTblFunction, n)->funccoltypmods}};
		else if (IsA(n, RangeTblRef))
			*out = (SiftUnPgNode) {.tag = 29, .i32s = {(int32) UN_C(RangeTblRef, n)->rtindex}};
		else if (IsA(n, List))
			*out = (SiftUnPgNode) {.tag = 30, .i32s = {list_length(UN_C(List, n))}};
		else if (IsA(n, String))
			*out = (SiftUnPgNode) {.tag = 31, .cstr = strVal(unconstify(Node *, n))};
		else if (IsA(n, CoalesceExpr))
			*out = (SiftUnPgNode) {.tag = 32, .ptrs = {UN_C(CoalesceExpr, n)->args}};
		else if (IsA(n, MinMaxExpr))
			out->tag = 33;
		else if (IsA(n, RowCompareExpr))
			*out = (SiftUnPgNode) {.tag = 34, .ptrs = {UN_C(RowCompareExpr, n)->largs, UN_C(RowCompareExpr, n)->rargs}};
		else if (IsA(n, JsonExpr))
			*out = (SiftUnPgNode) {.tag = 35, .ptrs = {UN_C(JsonExpr, n)->formatted_expr, UN_C(JsonExpr, n)->path_spec, UN_C(JsonExpr, n)->passing_values, UN_C(JsonExpr, n)->on_empty ? UN_C(JsonExpr, n)->on_empty->expr : NULL, UN_C(JsonExpr, n)->on_error ? UN_C(JsonExpr, n)->on_error->expr : NULL}};
		else if (IsA(n, ArrayExpr))
			*out = (SiftUnPgNode) {.tag = 36, .ptrs = {UN_C(ArrayExpr, n)->elements}};
		else if (IsA(n, SubscriptingRef))
			out->tag = 37;
		else if (IsA(n, SpecialJoinInfo))
			*out = (SiftUnPgNode) {.tag = 38, .i32s = {(int32) UN_C(SpecialJoinInfo, n)->jointype}, .ptrs = {UN_C(SpecialJoinInfo, n)->min_righthand}};
		else if (IsA(n, CommonTableExpr))
			*out = (SiftUnPgNode) {.tag = 39, .ptrs = {UN_C(CommonTableExpr, n)->ctequery}};
		else if (IsA(n, PlannerParamItem))
			*out = (SiftUnPgNode) {.tag = 40, .i32s = {UN_C(PlannerParamItem, n)->paramId}};
		else if (IsA(n, NestLoopParam))
			*out = (SiftUnPgNode) {.tag = 41, .i32s = {UN_C(NestLoopParam, n)->paramno}, .ptrs = {UN_C(NestLoopParam, n)->paramval}};
		else
			un_inspect_plan_or_state(n, 0, out);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_pg_un_list_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 6)
			lfirst(list_nth_cell(UN_C(List, r->p[0]), r->i32s[0])) = r->p[1];
		else if (op == 17)
			list_free(UN_M(List, r->p[0]));
		else if (op == 32)
			bms_free(UN_M(Bitmapset, r->p[0]));
		else if (op == 1 || op == 3 || op == 4 || (op >= 18 && op <= 28))
			r->i64s[0] = op == 1 ? list_length(UN_C(List, r->p[0])) : op == 3 ? list_nth_int(UN_C(List, r->p[0]), r->i32s[0]) : op == 4 ? (int64) list_nth_oid(UN_C(List, r->p[0]), r->i32s[0]) : op == 18 ? (int64) list_member(UN_C(List, r->p[0]), r->p[1]) : op == 19 ? (int64) list_member_ptr(UN_C(List, r->p[0]), r->p[1]) : op == 20 ? (int64) list_member_int(UN_C(List, r->p[0]), r->i32s[0]) : op == 21 ? (int64) bms_is_empty(UN_C(Bitmapset, r->p[0])) : op == 22 ? (int64) bms_is_member(r->i32s[0], UN_C(Bitmapset, r->p[0])) : op == 23 ? (int64) bms_equal(UN_C(Bitmapset, r->p[0]), UN_C(Bitmapset, r->p[1])) : op == 24 ? (int64) bms_is_subset(UN_C(Bitmapset, r->p[0]), UN_C(Bitmapset, r->p[1])) : op == 25 ? (int64) bms_overlap(UN_C(Bitmapset, r->p[0]), UN_C(Bitmapset, r->p[1])) : op == 26 ? bms_num_members(UN_C(Bitmapset, r->p[0])) : op == 27 ? bms_next_member(UN_C(Bitmapset, r->p[0]), r->i32s[0]) : bms_singleton_member(UN_C(Bitmapset, r->p[0]));
		else
			r->p[0] = op == 2 ? list_nth(UN_C(List, r->p[0]), r->i32s[0]) : op == 5 ? (void *) &list_nth_cell(UN_C(List, r->p[0]), r->i32s[0])->ptr_value : op == 7 ? (void *) lappend(UN_M(List, r->p[0]), r->p[1]) : op == 8 ? (void *) lappend_int(UN_M(List, r->p[0]), r->i32s[0]) : op == 9 ? (void *) lappend_oid(UN_M(List, r->p[0]), r->u32s[0]) : op == 10 ? (void *) list_make1(r->p[0]) : op == 11 ? (void *) list_make2(r->p[0], r->p[1]) : op == 12 ? (void *) list_make3(r->p[0], r->p[1], r->p[2]) : op == 13 ? (void *) list_copy(UN_C(List, r->p[0])) : op == 14 ? (void *) list_concat(UN_M(List, r->p[0]), UN_C(List, r->p[1])) : op == 15 ? (void *) list_concat_copy(UN_C(List, r->p[0]), UN_C(List, r->p[1])) : op == 16 ? (void *) list_insert_nth(UN_M(List, r->p[0]), r->i32s[0], r->p[1]) : op == 29 ? (void *) bms_make_singleton(r->i32s[0]) : op == 30 ? (void *) bms_add_member(UN_M(Bitmapset, r->p[0]), r->i32s[0]) : (void *) bms_del_member(UN_M(Bitmapset, r->p[0]), r->i32s[0]);
	}
	SIFT_HOST_CATCH();
	return st;
}

static void
un_ast_make_or_set(uint32 op, SiftUnPgReq *r)
{
	int32		k = r->i32s[0];
	if (op == 35 && k == 1)
	{
		SubLink    *sl = makeNode(SubLink);
		ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
		*sl = (SubLink) {.xpr = sl->xpr, .subLinkType = ARRAY_SUBLINK, .subselect = UN_M(Node, r->p[1]), .location = r->i32s[1]};
		*sa = (ScalarArrayOpExpr) {.xpr = sa->xpr, .opno = r->u32s[0], .opfuncid = get_opcode(r->u32s[0]), .useOr = true, .inputcollid = r->u32s[1], .args = list_make2(copyObject(r->p[0]), sl), .location = r->i32s[1]};
		r->p[0] = sa;
	}
	else if (op == 35 && k == 2)
	{
		NullTest   *nt = makeNode(NullTest);
		*nt = (NullTest) {.xpr = nt->xpr, .arg = UN_M(Expr, r->p[0]), .nulltesttype = (NullTestType) r->i32s[1], .location = -1};
		r->p[0] = nt;
	}
	else if (op == 35 && k == 3)
	{
		CaseWhen   *w = makeNode(CaseWhen);
		CaseExpr   *c = makeNode(CaseExpr);
		*w = (CaseWhen) {.xpr = w->xpr, .expr = UN_M(Expr, r->p[0]), .result = UN_M(Expr, r->p[1])};
		*c = (CaseExpr) {.xpr = c->xpr, .casetype = r->u32s[0], .args = list_make1(w), .defresult = UN_M(Expr, r->p[2])};
		r->p[0] = c;
	}
	else if (op == 35 && k == 4)
	{
		RangeTblRef *rtr = makeNode(RangeTblRef);
		rtr->rtindex = (Index) r->u32s[0];
		r->p[0] = rtr;
	}
	else if (op == 35 && k == 5)
	{
		RangeTblEntry *rte = makeNode(RangeTblEntry);
		*rte = (RangeTblEntry) {.type = T_RangeTblEntry, .rtekind = RTE_SUBQUERY, .alias = UN_M(Alias, r->p[0]), .eref = UN_M(Alias, r->p[1]), .lateral = true, .inFromCl = true, .subquery = UN_M(Query, r->p[2])};
		r->p[0] = rte;
	}
	else if (k == 1)
	{
		Var		   *v = UN_M(Var, r->p[0]);
		v->varno = (r->u32s[1] & 1u) ? (Index) r->i32s[1] : v->varno;
		v->varnosyn = (r->u32s[1] & 2u) ? (Index) r->i32s[2] : v->varnosyn;
		v->varlevelsup += (Index) r->i32s[3];
		v->varnullingrels = r->i32s[4] == 1 ? NULL : r->i32s[4] == 2 ? bms_del_member(v->varnullingrels, (int) r->u32s[0]) : v->varnullingrels;
	}
	else if (k == 2)
	{
		UN_M(PlaceHolderVar, r->p[0])->phnullingrels = r->u32s[0] > 0 ? bms_del_member(UN_M(PlaceHolderVar, r->p[0])->phnullingrels, (int) r->u32s[0]) : UN_M(PlaceHolderVar, r->p[0])->phnullingrels;
		UN_M(PlaceHolderVar, r->p[0])->phexpr = r->p[1] ? UN_M(Expr, r->p[1]) : UN_M(PlaceHolderVar, r->p[0])->phexpr;
	}
	else if (k == 3)
	{
		UN_M(OpExpr, r->p[0])->opno = r->u32s[0] ? r->u32s[0] : UN_M(OpExpr, r->p[0])->opno;
		UN_M(OpExpr, r->p[0])->opfuncid = r->u32s[1] ? r->u32s[1] : UN_M(OpExpr, r->p[0])->opfuncid;
		UN_M(OpExpr, r->p[0])->args = r->p[1] ? UN_M(List, r->p[1]) : UN_M(OpExpr, r->p[0])->args;
	}
	else if (k == 4)
		linitial(UN_M(ScalarArrayOpExpr, r->p[0])->args) = r->p[1];
	else if (k == 5)
		UN_M(BoolExpr, r->p[0])->args = UN_M(List, r->p[1]);
	else if (k == 6)
		UN_M(NullTest, r->p[0])->arg = UN_M(Expr, r->p[1]);
	else if (k == 7)
	{
		UN_M(Aggref, r->p[0])->aggfilter = UN_M(Expr, r->p[1]);
		if (r->p[2])
			linitial_node(TargetEntry, UN_M(Aggref, r->p[0])->args)->expr = UN_M(Expr, r->p[2]);
	}
	else if (k == 8)
	{
		Query	   *q = UN_M(Query, r->p[0]);
		q->jointree = (r->i32s[1] & 1) ? UN_M(FromExpr, r->p[1]) : q->jointree;
		q->hasSubLinks = (r->i32s[1] & 2) ? (r->i32s[2] != 0) : q->hasSubLinks;
		q->targetList = (r->i32s[1] & 4) ? UN_M(List, r->p[2]) : q->targetList;
		q->limitCount = (r->i32s[1] & 8) ? UN_M(Node, r->p[3]) : q->limitCount;
		if (r->i32s[1] & 16)
			q->jointree->quals = UN_M(Node, r->p[4]);
	}
	else if (k == 9)
	{
		RangeTblEntry *rte = UN_M(RangeTblEntry, r->p[0]);
		rte->inFromCl = (r->i32s[1] & 1) ? (r->i32s[2] != 0) : rte->inFromCl;
		rte->perminfoindex = (r->i32s[1] & 2) ? (Index) r->i32s[3] : rte->perminfoindex;
		rte->jointype = (r->i32s[1] & 4) ? (JoinType) r->i32s[4] : rte->jointype;
	}
	else if (k == 10)
		UN_M(JoinExpr, r->p[0])->quals = UN_M(Node, r->p[1]);
	else if (k == 11)
		linitial(UN_M(OpExpr, r->p[0])->args) = r->p[1];
}

SiftStatus
sift_pg_un_ast_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 1 || (op >= 3 && op <= 6) || (op >= 27 && op <= 31))
			r->u64s[0] = op == 1 ? (uint64) equal(r->p[0], r->p[1]) : op == 3 ? (uint64) exprType(UN_C(Node, r->p[0])) : op == 4 ? (uint64) (int64) exprTypmod(UN_C(Node, r->p[0])) : op == 5 ? (uint64) exprCollation(UN_C(Node, r->p[0])) : op == 6 ? (uint64) exprInputCollation(UN_C(Node, r->p[0])) : op == 27 ? (uint64) contain_volatile_functions(UN_M(Node, r->p[0])) : op == 28 ? (uint64) contain_subplans(UN_M(Node, r->p[0])) : op == 29 ? (uint64) contain_agg_clause(UN_M(Node, r->p[0])) : op == 30 ? (uint64) contain_window_function(UN_M(Node, r->p[0])) : (uint64) checkExprHasSubLink(UN_M(Node, r->p[0]));
		else if (op == 15)
		{
			r->p[0] = make_opclause(r->u32s[0], r->u32s[1], r->i32s[0] != 0, UN_M(Expr, r->p[0]), UN_M(Expr, r->p[1]), r->u32s[2], r->u32s[3]);
			if (r->i32s[1] != 0)
				set_opfuncid(UN_M(OpExpr, r->p[0]));
		}
		else if (op == 25)
			ChangeVarNodes(UN_M(Node, r->p[0]), (Index) r->u32s[0], (Index) r->u32s[1], r->i32s[0]);
		else if (op == 26)
			fix_opfuncids(UN_M(Node, r->p[0]));
		else if (op == 32)
		{
			List	   *kids = NIL;
			(void) expression_tree_walker(UN_M(Node, r->p[0]), un_add_kid, &kids);
			r->p[0] = kids;
		}
		else if (op == 33 || op == 34)
		{
			SiftUnCbCtx cb = {r->p[1], r->p[2], SIFT_STATUS_OK, err};
			if (op == 33)
				r->p[0] = r->i32s[0] == 0 ? expression_tree_mutator(UN_M(Node, r->p[0]), un_mut_cb, &cb) : r->i32s[0] == 1 ? (Node *) query_tree_mutator(UN_M(Query, r->p[0]), un_mut_cb, &cb, r->i32s[1]) : sift_agg_short_mutator(UN_M(Node, r->p[0]), (Node *(*) (Node *, void *)) un_mut_cb, &cb, UN_M(PlannerInfo, r->p[3]), UN_M(int, r->p[4]));
			else
				r->u64s[0] = r->i32s[0] == 0 ? (uint64) expression_tree_walker(UN_M(Node, r->p[0]), un_walk_cb, &cb) : (uint64) query_tree_walker(UN_M(Query, r->p[0]), un_walk_cb, &cb, r->i32s[1]);
			st = cb.st != SIFT_STATUS_OK ? cb.st : st;
		}
		else if (op == 35 || op == 36)
			un_ast_make_or_set(op, r);
		else if (op == 37)
		{
			check_stack_depth();
			CHECK_FOR_INTERRUPTS();
		}
		else if (op == 38)
		{
			List	   *names = NIL, *cols = NIL;
			sift_expand_rte_dropped(UN_M(RangeTblEntry, r->p[0]), r->i32s[0], &names, &cols);
			r->p[0] = names;
			r->p[1] = cols;
		}
		else
			r->p[0] = op == 2 ? copyObject(r->p[0]) : op == 7 ? (void *) sift_strip_relabel(UN_M(Node, r->p[0])) : op == 8 ? (void *) unconstify(Node *, sift_strip_relabel_const(UN_C(Node, r->p[0]))) : op == 9 ? (void *) func_args(UN_M(Node, r->p[0])) : op == 10 ? (void *) makeVar((Index) r->u32s[0], (AttrNumber) r->i32s[0], r->u32s[1], r->i32s[1], r->u32s[2], r->u32s[3]) : op == 11 ? (void *) makeConst(r->u32s[0], r->i32s[0], r->u32s[1], r->i32s[1], (Datum) r->u64s[0], r->i32s[2] != 0, r->i32s[3] != 0) : op == 12 ? (void *) makeBoolConst(r->i32s[0] != 0, r->i32s[1] != 0) : op == 13 ? (void *) makeNullConst(r->u32s[0], r->i32s[0], r->u32s[1]) : op == 14 ? (void *) makeBoolExpr((BoolExprType) r->i32s[0], UN_M(List, r->p[0]), r->i32s[1]) : op == 16 ? (void *) make_ands_implicit(UN_M(Expr, r->p[0])) : op == 17 ? (void *) make_ands_explicit(UN_M(List, r->p[0])) : op == 18 ? (void *) makeFromExpr(UN_M(List, r->p[0]), UN_M(Node, r->p[1])) : op == 19 ? (void *) makeTargetEntry(UN_M(Expr, r->p[0]), (AttrNumber) r->i32s[0], UN_M(char, r->p[1]), r->i32s[1] != 0) : op == 20 ? (void *) makeString(pstrdup(UN_C(char, r->p[0]))) : op == 21 ? (void *) pull_var_clause(UN_M(Node, r->p[0]), r->i32s[0]) : op == 22 ? (void *) pull_varnos(UN_M(PlannerInfo, r->p[0]), UN_M(Node, r->p[1])) : op == 23 ? (void *) pull_varnos_of_level(UN_M(PlannerInfo, r->p[0]), UN_M(Node, r->p[1]), r->i32s[0]) : op == 24 ? (void *) get_tle_by_resno(UN_M(List, r->p[0]), (AttrNumber) r->i32s[0]) : (void *) getRTEPermissionInfo(UN_M(List, r->p[0]), UN_M(RangeTblEntry, r->p[1]));
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_pg_un_cat_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 8 || op == 26 || op == 27)
			r->p[0] = op == 8 ? (void *) get_opname(r->u32s[0]) : op == 26 ? (void *) RelationGetIndexPredicate((Relation) r->p[0]) : (void *) sift_op_strategies(r->u32s[0]);
		else if (op == 14)
		{
			int16		len = 0;
			bool		bv = false;
			char		al = 0;
			get_typlenbyvalalign(r->u32s[0], &len, &bv, &al);
			*r = (SiftUnPgReq) {.i32s = {len, bv, (int32) (unsigned char) al}};
		}
		else if (op == 21)
			get_atttypetypmodcoll(r->u32s[0], (AttrNumber) r->i32s[0], &r->u32s[0], &r->i32s[0], &r->u32s[1]);
		else if (op == 23)
			get_tablespace_page_costs(r->u32s[0], &r->f64s[0], NULL);
		else if (op == 29)
			*r = (SiftUnPgReq) {.f64s = {cpu_operator_cost, cpu_tuple_cost}, .i64s = {work_mem}, .u32s = {(sift_agg_exact_float ? 1u : 0u) | (SIFT_JSON_NULL_CAST_RAISES ? 2u : 0u)}};
		else if (op == 30 || op == 32)
			r->f64s[0] = op == 30 ? clamp_row_est(r->f64s[0]) : clauselist_selectivity(UN_M(PlannerInfo, r->p[0]), UN_M(List, r->p[1]), r->i32s[0], (JoinType) r->i32s[1], NULL);
		else if (op == 31)
		{
			QualCost	qc;
			cost_qual_eval_node(&qc, UN_M(Node, r->p[0]), UN_M(PlannerInfo, r->p[1]));
			*r = (SiftUnPgReq) {.f64s = {qc.startup, qc.per_tuple}};
		}
		else if (op == 33)
		{
			VariableStatData vd;
			AttStatsSlot sl;
			examine_variable(UN_M(PlannerInfo, r->p[0]), UN_M(Node, r->p[1]), 0, &vd);
			if (HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_DECHIST, InvalidOid, ATTSTATSSLOT_NUMBERS))
			{
				r->f64s[0] = sl.nnumbers > 0 ? sl.numbers[sl.nnumbers - 1] : r->f64s[0];
				free_attstatsslot(&sl);
			}
			ReleaseVariableStats(vd);
		}
		else
			r->u64s[0] = op == 1 ? getBaseType(r->u32s[0]) : op == 2 ? get_element_type(r->u32s[0]) : op == 3 ? get_array_type(r->u32s[0]) : op == 4 ? get_opcode(r->u32s[0]) : op == 5 ? get_commutator(r->u32s[0]) : op == 6 ? get_negator(r->u32s[0]) : op == 7 ? get_func_rettype(r->u32s[0]) : op == 9 ? (uint64) get_collation_isdeterministic(r->u32s[0]) : op == 10 ? (uint64) op_mergejoinable(r->u32s[0], r->u32s[1]) : op == 11 ? (uint64) op_strict(r->u32s[0]) : op == 12 ? (uint64) func_strict(r->u32s[0]) : op == 13 ? (uint64) (int64) func_volatile(r->u32s[0]) : op == 15 ? lookup_type_cache(r->u32s[0], TYPECACHE_EQ_OPR)->eq_opr : op == 16 ? lookup_type_cache(r->u32s[0], TYPECACHE_BTREE_OPFAMILY)->btree_opf : op == 17 ? get_opclass_family(sift_default_btree_opclass(r->u32s[0])) : op == 18 ? sift_default_btree_opfamily(r->u32s[0]) : op == 19 ? (uint64) (int64) get_op_opfamily_strategy(r->u32s[0], r->u32s[1]) : op == 20 ? get_opfamily_member(r->u32s[0], r->u32s[1], r->u32s[2], (int16) r->i32s[0]) : op == 22 ? OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString(UN_M(char, r->p[0]))), r->u32s[0], r->u32s[1]) : op == 24 ? (uint64) has_subclass(r->u32s[0]) : op == 25 ? RelationGetRelid((Relation) r->p[0]) : op == 28 ? (uint64) sift_limit(vexpr_in_elems, SIFT_VEXPR_MAX_IN_ELEMS) : op == 34 ? (uint64) sift_text_bytes_equal(r->u32s[0]) : op == 35 ? (uint64) sift_agg_type_native(r->u32s[0]) : (uint64) sift_agg_key_generic(UN_C(SiftAggSpec, r->p[0]), UN_C(SiftAggCol, r->p[1]));
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_pg_un_plan_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 1)
		{
			AggPlan    *p = UN_M(AggPlan, r->p[0]);
			const SiftJsonbOps *jb = p->ops ? p->ops->jsonb : NULL;
			void	   *ptrs[28] = {&p->root, &p->rel, &p->pg_input, &p->out, &p->index, &p->why_at, &p->xseed, &p->dim_rels, &p->elem_rel, &p->series_rel, &p->sub_qual, &p->key_quals, &p->tests, &p->test_dims, &p->elem_map, &p->leaves, &p->spec, &p->relid, &p->why, &p->sch.natts, &p->elem_ord_attno, &p->elem_stream, &p->pair_doc, &p->is_table, &p->batch_ok, &p->check_path_avg, &p->heap_rows, &p->in_filter_case};
			memcpy(r->p[1], ptrs, sizeof(ptrs));
			r->u32s[0] = (p->ops ? 1u : 0u) | (jb ? 2u : 0u) | (jb && jb->row_quals ? 4u : 0u) | (jb && jb->unnest_keys ? 8u : 0u) | (jb && jb->exact_values ? 16u : 0u) | (jb && jb->unnest_raise_rows ? 32u : 0u) | (jb && jb->streams ? 64u : 0u) | (jb && jb->where_flags ? 128u : 0u) | (p->ops && p->ops->zone && jb && jb->float8_paths_bounded ? 256u : 0u);
		}
		else if (op == 2)
		{
			AggPlan    *p = palloc0(sizeof(AggPlan));
			*p = (AggPlan) {.root = UN_M(PlannerInfo, r->p[0]), .rel = UN_M(RelOptInfo, r->p[1]), .pg_input = UN_M(RelOptInfo, r->p[2]), .out = UN_M(RelOptInfo, r->p[3])};
			r->p[0] = p;
		}
		else if (op == 3)
			*r = (SiftUnPgReq) {.p = {UN_C(PlannerInfo, r->p[0])->parse, UN_C(PlannerInfo, r->p[0])->glob ? UN_C(PlannerInfo, r->p[0])->glob->subroots : NIL, UN_C(PlannerInfo, r->p[0])->glob ? UN_C(PlannerInfo, r->p[0])->glob->subplans : NIL, UN_C(PlannerInfo, r->p[0])->all_baserels, UN_C(PlannerInfo, r->p[0])->outer_join_rels, UN_C(PlannerInfo, r->p[0])->join_info_list, UN_C(PlannerInfo, r->p[0])->parent_root, UN_C(PlannerInfo, r->p[0])->plan_params}, .i32s = {UN_C(PlannerInfo, r->p[0])->simple_rel_array_size}, .u64s = {(uint64) (uintptr_t) UN_C(PlannerInfo, r->p[0])->glob, (uint64) (uintptr_t) UN_C(PlannerInfo, r->p[0])->init_plans}};
		else if (op == 4 && r->i32s[0] == 3)
			UN_M(PlannerInfo, r->p[0])->init_plans = UN_M(List, r->p[1]);
		else if (op == 4)
			r->p[0] = r->i32s[0] == 0 ? ((r->i32s[1] >= 0 && r->i32s[1] < UN_M(PlannerInfo, r->p[0])->simple_rel_array_size) ? UN_M(PlannerInfo, r->p[0])->simple_rel_array[r->i32s[1]] : NULL) : r->i32s[0] == 1 ? (void *) planner_rt_fetch((Index) r->u32s[0], UN_M(PlannerInfo, r->p[0])) : (void *) find_base_rel(UN_M(PlannerInfo, r->p[0]), r->i32s[1]);
		else if (op == 5)
			*r = (SiftUnPgReq) {.i32s = {(int32) UN_C(RelOptInfo, r->p[0])->relid, (int32) UN_C(RelOptInfo, r->p[0])->reloptkind, (int32) UN_C(RelOptInfo, r->p[0])->rtekind}, .u32s = {UN_C(RelOptInfo, r->p[0])->reltablespace}, .f64s = {UN_C(RelOptInfo, r->p[0])->rows, UN_C(RelOptInfo, r->p[0])->tuples}, .p = {UN_C(RelOptInfo, r->p[0])->relids, UN_C(RelOptInfo, r->p[0])->lateral_relids, UN_C(RelOptInfo, r->p[0])->joininfo, UN_C(RelOptInfo, r->p[0])->baserestrictinfo, UN_C(RelOptInfo, r->p[0])->reltarget, UN_C(RelOptInfo, r->p[0])->reltarget ? UN_C(RelOptInfo, r->p[0])->reltarget->exprs : NIL, UN_C(RelOptInfo, r->p[0])->cheapest_total_path, UN_C(RelOptInfo, r->p[0])->pathlist}};
		else if (op == 6)
			UN_M(RelOptInfo, r->p[0])->rows = UN_M(RelOptInfo, r->p[0])->tuples = r->f64s[0];
		else if (op == 7 && r->i32s[0] != 0)
			UN_M(Path, r->p[0])->rows = r->f64s[0];
		else if (op == 7)
			*r = (SiftUnPgReq) {.f64s = {UN_C(Path, r->p[0])->total_cost, UN_C(Path, r->p[0])->rows}, .u64s = {sift_path_disabled(UN_C(Path, r->p[0]))}};
		else if (op == 8)
			*r = (SiftUnPgReq) {.u32s = {UN_C(IndexOptInfo, r->p[0])->indexoid}, .i32s = {UN_C(IndexOptInfo, r->p[0])->ncolumns}, .p = {UN_C(IndexOptInfo, r->p[0])->indexkeys, UN_C(IndexOptInfo, r->p[0])->indexprs}};
		else if (op == 13)
			r->p[0] = sift_agg_rel_sources_alloc(UN_M(PlannerInfo, r->p[0]), UN_M(RelOptInfo, r->p[1]), &r->i32s[0]);
		else if (op == 14)
		{
			const SiftAggRelSource *s = &UN_C(SiftAggRelSource, r->p[0])[r->i32s[0]];
			*r = (SiftUnPgReq) {.u32s = {s->reloid}, .i32s = {s->is_table}, .p = {unconstify(SiftAggRelSource *, s)}};
		}
		else if (op == 53)
		{
			SiftAggDistinctOn d;
			*r = sift_agg_distinct_on(UN_C(Plan, r->p[0]), &d) ? (SiftUnPgReq) {.u64s = {1}, .i32s = {d.nkey}, .p = {unconstify(AttrNumber *, d.key_att), unconstify(Oid *, d.key_eqop), unconstify(Oid *, d.key_coll)}} : (SiftUnPgReq) {0};
		}
		else if (op == 16)
			sift_agg_source_close((Relation) r->p[0], r->i32s[0] != 0, NoLock);
		else if (op == 19)
			sift_agg_add_join_path(UN_M(AggPlan, r->p[0]), UN_M(List, r->p[1]), UN_M(List, r->p[2]), UN_M(List, r->p[3]), r->f64s[0], r->f64s[1], r->f64s[2]);
		else if (op == 40)
			r->p[0] = sift_agg_doc_present_var(UN_M(AggPlan, r->p[0]), UN_M(Expr, r->p[1]), &r->i32s[0]);
		else if (op == 46)
		{
			SiftAggRel	ar = sift_agg_plan_rel(UN_C(AggPlan, r->p[0]));
			r->i32s[0] = (int32) sift_agg_json_presence(&ar, UN_C(Expr, r->p[1]));
		}
		else if (op == 47)
		{
			const Var  *v = NULL;
			const char *key = NULL;
			r->u64s[0] = sift_agg_json_member(UN_C(Expr, r->p[0]), r->i32s[0] != 0, &v, &key);
			r->p[0] = unconstify(Var *, v);
			r->p[1] = unconstify(char *, key);
		}
		else if (op == 55)
		{
			if (r->i32s[0] == 0)
				r->u64s[0] = sift_agg_arms_noted();
			else if (r->i32s[0] == 1)
				sift_agg_arm_refused_rows(UN_C(char, r->p[1]), (AggRefusal) r->u32s[1], UN_C(char, r->p[0]), r->f64s[0]);
			else if (r->i32s[0] == 2)
				sift_agg_single_refused(UN_M(AggPlan, r->p[0]));
			else
				sift_agg_refuse(UN_C(char, r->p[0]), (AggRefusal) r->u32s[0], UN_C(char, r->p[1]), r->f64s[0], r->f64s[1]);
		}
		else if (op == 56)
		{
			int32		k = r->i32s[0];
			if (k == 15)
				r->p[0] = initplan_of(UN_M(PlannerInfo, r->p[0]), UN_M(Param, r->p[1]));
			else
				r->u64s[0] = k == 0 ? (uint64) agg_node_may_raise(UN_M(Node, r->p[0])) : k == 1 ? (uint64) agg_node_quiet(UN_M(Node, r->p[0])) : k == 2 ? (uint64) agg_node_alone(UN_M(Node, r->p[0])) : k == 3 ? (uint64) agg_node_has_extern_param(UN_M(Node, r->p[0])) : k == 4 ? (uint64) agg_node_has_outer_ref(UN_M(Node, r->p[0]), r->i32s[1]) : k == 5 ? (uint64) (int64) agg_op_strategy(r->u32s[0], r->u32s[1]) : k == 6 ? (uint64) agg_planned_qual_may_raise(UN_M(PlannerInfo, r->p[0]), UN_M(Node, r->p[1])) : k == 7 ? (uint64) agg_planned_rinfos_may_raise(UN_M(PlannerInfo, r->p[0]), UN_M(List, r->p[1])) : k == 8 ? (uint64) agg_planned_virtual_expr_may_raise(UN_M(PlannerInfo, r->p[0]), UN_M(Node, r->p[1])) : k == 9 ? (uint64) agg_query_expr_may_raise(UN_M(Query, r->p[0]), UN_M(Node, r->p[1])) : k == 10 ? (uint64) agg_query_qual_may_raise(UN_M(Query, r->p[0]), UN_M(Node, r->p[1])) : k == 11 ? (uint64) agg_query_has_outer_refs(UN_C(Query, r->p[0])) : k == 12 ? (uint64) agg_query_reads_rls(UN_C(Query, r->p[0])) : k == 13 ? (uint64) agg_query_rte_has_rls(UN_C(Query, r->p[0]), UN_C(RangeTblEntry, r->p[1])) : k == 14 ? (uint64) agg_lookup_skip_unsafe(UN_M(PlanState, r->p[0]), r->i32s[1] != 0, UN_C(struct SiftAggScanSrc, r->p[1])) : (uint64) initplan_ok(UN_M(PlannerInfo, r->p[0]), UN_M(Param, r->p[1]));
		}
		else if (op == 57)
		{
			int32		k = r->i32s[0];
			if (k == 0)
				r->p[0] = unconstify(Node *, sift_agg_case_count_pred(UN_C(Node, r->p[0]), r->i32s[1] != 0, (const Node **) &r->p[1]));
			else if (k == 2 || k == 9)
				r->p[0] = k == 2 ? (void *) unconstify(Var *, sift_agg_cells_vqual_dict_var(UN_C(Node, r->p[0]))) : (void *) unconstify(SiftCardStatsView *, sift_agg_rel_card_view(r->u32s[0], r->i32s[1] != 0));
			else if (k == 3)
				r->u64s[0] = sift_agg_two_const_double(UN_C(Node, r->p[0]), &r->f64s[0]);
			else if (k == 6 || k == 7)
				r->f64s[0] = k == 6 ? sift_agg_fetch_cost(r->i32s[1] != 0) : sift_agg_native_read_cost(UN_M(PlannerInfo, r->p[0]), UN_C(RelOptInfo, r->p[1]));
			else if (k == 8)
				*r = (SiftUnPgReq) {.f64s = {sift_agg_granule_rows(UN_M(AggPlan, r->p[0])->root, UN_M(AggPlan, r->p[0])->rel, &UN_M(AggPlan, r->p[0])->spec, sift_agg_plan_bound_scan(UN_M(AggPlan, r->p[0]))), sift_agg_plan_read_share(UN_M(AggPlan, r->p[0]), r->f64s[2])}};
			else if (k == 12)
				*UN_M(SiftAggCol, r->p[1]) = sift_agg_xdim_key_col(UN_C(SiftAggXDim, r->p[0]), r->i32s[1]);
			else
				r->u64s[0] = k == 1 ? (uint64) sift_agg_cells_month_key_ok(UN_C(SiftAggSpec, r->p[0]), r->i32s[1]) : k == 4 ? (uint64) (int64) sift_agg_const_array_len(UN_C(Node, r->p[0])) : k == 5 ? (uint64) sift_col_eq_pred(r->i32s[1], UN_C(OpExpr, r->p[0]), UN_M(SiftColPred, r->p[1]), UN_M(SiftColValue, r->p[2])) : (uint64) (int64) sift_agg_rel_card_leaf(r->u32s[0], r->i32s[1]);
		}
		else if (op == 9 || op == 11 || op == 12 || op == 15 || op == 22 || op == 23 || op == 24 || op == 29 || op == 32 || op == 35 || op == 36 || op == 38 || op == 39 || op == 41 || op == 42 || op == 44 || op == 45 || op == 52 || op == 54)
			r->p[0] = op == 9 ? (r->p[0] ? UN_C(GroupPathExtraData, r->p[0])->havingQual : NULL) : op == 11 ? (void *) sift_agg_exists_split_values(UN_C(SiftAggExistsSplit, r->p[0])) : op == 12 ? (void *) UN_C(SiftAggJoinShape, r->p[0])->dim[r->i32s[0]].on : op == 15 ? (void *) sift_agg_source_open(r->u32s[0], r->i32s[0] != 0, AccessShareLock, NULL) : op == 22 ? (void *) sift_agg_plan_base_relids(UN_M(PlannerInfo, r->p[0]), UN_M(RelOptInfo, r->p[1])) : op == 23 ? (void *) sift_agg_group_exprs_of(UN_M(PlannerInfo, r->p[0])) : op == 24 ? (void *) sift_agg_ext_new() : op == 29 ? (void *) sift_agg_plan_json_test(UN_M(AggPlan, r->p[0]), UN_M(Expr, r->p[1]), r->i32s[0] != 0) : op == 32 ? (void *) sift_agg_cte_root(UN_M(PlannerInfo, r->p[0]), UN_M(RangeTblEntry, r->p[1])) : op == 35 ? (void *) sift_agg_placeholder_strip(UN_M(Node, r->p[0])) : op == 36 ? (void *) unconstify(Node *, sift_agg_placeholder_unwrap(UN_C(PlannerInfo, r->p[0]), UN_C(Node, r->p[1]))) : op == 38 ? (void *) sift_vn_rewrite_target(UN_C(PathTarget, r->p[0])) : op == 39 ? (void *) sift_vn_rewrite_aggs(UN_M(Node, r->p[0])) : op == 41 ? (void *) unconstify(SiftAggExistsTestDim *, sift_agg_exists_test_dim_of(UN_C(List, r->p[0]), UN_C(RestrictInfo, r->p[1]))) : op == 42 ? (void *) unconstify(SiftAggExistsTestDim *, sift_agg_exists_test_dim_of_sp(UN_C(List, r->p[0]), UN_C(SubPlan, r->p[1]))) : op == 44 ? (void *) sift_agg_guarded_qual(UN_M(PlannerInfo, r->p[0]), UN_M(RelOptInfo, r->p[1]), UN_M(RestrictInfo, r->p[2])) : op == 45 ? (void *) sift_agg_strip_safe_json_casts(UN_M(AggPlan, r->p[0]), UN_M(Node, r->p[1])) : op == 52 ? (void *) sift_agg_distinct_tests(UN_C(DistinctExpr, r->p[0])) : (void *) sift_agg_single_rel_query(UN_M(RangeTblEntry, r->p[0]), UN_M(List, r->p[1]), UN_M(Node, r->p[2]), UN_M(List, r->p[3]));
		else
			r->u64s[0] = op == 17 ? (uint64) sift_agg_plan_bind(UN_M(AggPlan, r->p[0]), UN_C(SiftAggRelSource, r->p[1]), (Relation) r->p[2]) : op == 18 ? (uint64) sift_agg_compile_on(UN_M(AggPlan, r->p[0]), UN_M(GroupPathExtraData, r->p[1]), UN_M(List, r->p[2])) : op == 20 ? (uint64) sift_agg_plan_fact_ok(UN_M(PlannerInfo, r->p[0]), UN_M(RelOptInfo, r->p[1])) : op == 21 ? (uint64) sift_agg_plan_query_ok(UN_M(PlannerInfo, r->p[0]), UN_M(RelOptInfo, r->p[1])) : op == 25 ? (uint64) sift_agg_plan_column(UN_M(AggPlan, r->p[0]), UN_C(Expr, r->p[1]), r->i32s[0] != 0, UN_M(SiftAggCol, r->p[2])) : op == 26 ? (uint64) sift_agg_plan_read_column(UN_M(AggPlan, r->p[0]), UN_C(Expr, r->p[1]), r->i32s[0] != 0, UN_M(SiftAggCol, r->p[2])) : op == 27 ? (uint64) sift_agg_plan_doc_column(UN_M(AggPlan, r->p[0]), UN_C(Expr, r->p[1]), UN_M(SiftAggCol, r->p[2])) : op == 28 ? (uint64) sift_agg_star_column(UN_M(AggPlan, r->p[0]), UN_C(Expr, r->p[1]), UN_M(SiftAggCol, r->p[2])) : op == 30 ? (uint64) sift_agg_rel_unique_on(UN_M(RelOptInfo, r->p[0]), r->i32s[0], UN_C(SiftAggKey, r->p[1])) : op == 31 ? (uint64) sift_agg_unique_key(r->u32s[0], (Index) r->u32s[1], r->i32s[0], r->i32s[1], UN_C(SiftAggKey, r->p[0])) : op == 33 ? (uint64) sift_agg_is_lateral_arm_case(UN_M(PlannerInfo, r->p[0]), UN_C(CaseExpr, r->p[1])) : op == 34 ? (uint64) sift_agg_placeholder_values(UN_M(AggPlan, r->p[0]), UN_M(Node, r->p[1]), (Node **) &r->p[2]) : op == 37 ? (uint64) sift_agg_placeholder_is_expr(UN_M(PlannerInfo, r->p[0]), UN_M(PlaceHolderVar, r->p[1])) : op == 43 ? (uint64) sift_agg_exists_filters_late(UN_C(List, r->p[0]), UN_M(Node, r->p[1])) : op == 48 ? (uint64) sift_agg_json_text_unambiguous(UN_C(char, r->p[0])) : op == 49 ? (uint64) sift_agg_elems_rte(UN_C(RangeTblFunction, r->p[0]), UN_C(Expr, r->p[1]), UN_M(SiftAggElemRte, r->p[2])) : op == 50 ? (uint64) sift_agg_elems_seed(UN_C(SiftAggLeaves, r->p[0]), UN_M(SiftAggXElem, r->p[1]), UN_C(char, r->p[2]), r->i32s[0], (List **) r->p[3]) : (uint64) sift_agg_table_elems_seed(UN_C(AggPlan, r->p[0]), UN_M(SiftAggXElem, r->p[1]), UN_C(SiftAggElemRte, r->p[2]), (List **) r->p[3]);
	}
	SIFT_HOST_CATCH();
	return st;
}

static void
un_recfn_open_body(SiftAggRecFn *f, Datum doc, MemoryContext cx, bool is_members)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Jsonb	   *jb = is_members ? DatumGetJsonbP(doc) : NULL;
	JsonbValue	v;
	if (jb != NULL && JB_ROOT_IS_ARRAY(jb) && !JB_ROOT_IS_SCALAR(jb))
	{
		f->jb = jb;
		f->jrem = JB_ROOT_COUNT(jb);
		if (f->jrem > 0)
		{
			f->jit = JsonbIteratorInit(&jb->root);
			(void) JsonbIteratorNext(&f->jit, &v, true);
		}
		MemoryContextSwitchTo(old);
		return;
	}
	{
		LOCAL_FCINFO(fcinfo, 1);
		Datum		d;
		f->rsinfo = (ReturnSetInfo) {.type = T_ReturnSetInfo, .econtext = f->econtext, .expectedDesc = f->desc, .allowedModes = (int) SFRM_Materialize, .returnMode = SFRM_ValuePerCall, .isDone = ExprSingleResult};
		f->econtext->ecxt_per_query_memory = cx;
		f->flinfo.fn_mcxt = cx;
		f->flinfo.fn_extra = NULL;
		InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
		fcinfo->args[0] = (NullableDatum) {doc, false};
		d = FunctionCallInvoke(fcinfo);
		if (f->rsinfo.setResult == NULL && f->rsinfo.isDone == ExprMultipleResult)
		{
			Tuplestorestate *ts = tuplestore_begin_heap(false, false, work_mem);
			while (f->rsinfo.isDone == ExprMultipleResult)
			{
				ExecClearTuple(f->slot);
				f->slot->tts_values[0] = d;
				f->slot->tts_isnull[0] = fcinfo->isnull;
				tuplestore_puttupleslot(ts, ExecStoreVirtualTuple(f->slot));
				InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
				fcinfo->args[0] = (NullableDatum) {doc, false};
				d = FunctionCallInvoke(fcinfo);
			}
			f->rsinfo.setResult = ts;
			f->flinfo.fn_extra = NULL;
		}
	}
	MemoryContextSwitchTo(old);
}

static void
un_exec_recfn(SiftUnPgReq *r)
{
	int32		k = r->i32s[0];
	SiftAggRecFn *f = UN_M(SiftAggRecFn, r->p[0]);
	if (k == 0)
	{
		f = palloc0(sizeof(SiftAggRecFn));
		r->p[1] = f->desc = CreateTemplateTupleDesc(r->i32s[1]);
		r->p[0] = f;
	}
	else if (k == 1)
	{
		TupleDescInitEntry(f->desc, (AttrNumber) r->i32s[1], UN_C(char, r->p[1]), r->u32s[0], -1, 0);
		if (r->u32s[1])
			TupleDescInitEntryCollation(f->desc, (AttrNumber) r->i32s[1], r->u32s[1]);
	}
	else if (k == 2)
	{
		Oid			ti;
		getTypeInputInfo(r->u32s[0], &ti, &f->vio[r->i32s[1]]);
		fmgr_info(ti, &f->vin[r->i32s[1]]);
	}
	else if (k == 3)
	{
		sift_tupdesc_finalize(f->desc);
		BlessTupleDesc(f->desc);
		if (r->u32s[0])
		{
			fmgr_info(r->u32s[0], &f->vfn);
			f->vtype = get_func_rettype(f->vfn.fn_oid);
		}
		f->empty_path = r->i32s[1] ? PointerGetDatum(construct_empty_array(TEXTOID)) : f->empty_path;
		fmgr_info(r->u32s[1], &f->flinfo);
		f->econtext = CreateStandaloneExprContext();
		f->slot = MakeSingleTupleTableSlot(f->desc, &TTSOpsMinimalTuple);
		f->rsinfo = (ReturnSetInfo) {.type = T_ReturnSetInfo, .econtext = f->econtext, .expectedDesc = f->desc, .allowedModes = (int) SFRM_Materialize, .returnMode = SFRM_ValuePerCall};
	}
	else if (k == 4 && r->p[2] == NULL)
		un_recfn_open_body(f, (Datum) r->u64s[0], (MemoryContext) r->p[1], r->i32s[1] != 0);
	else if (k == 4 || k == 9)
	{
		ErrorData  *volatile caught = NULL;
		SIFT_PG_TRY_QUIET();
		{
			if (k == 4)
				un_recfn_open_body(f, (Datum) r->u64s[0], (MemoryContext) r->p[1], r->i32s[1] != 0);
			else
			{
				LOCAL_FCINFO(fcinfo, 1);
				InitFunctionCallInfoData(*fcinfo, &f->vfn, 1, InvalidOid, NULL, NULL);
				fcinfo->args[0] = (NullableDatum) {(Datum) r->u64s[0], false};
				(void) FunctionCallInvoke(fcinfo);
			}
		}
		SIFT_PG_CATCH_QUIET();
		{
			if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
				PG_RE_THROW();
			{
				MemoryContext old = MemoryContextSwitchTo((MemoryContext) r->p[1]);
				caught = CopyErrorData();
				MemoryContextSwitchTo(old);
				FlushErrorState();
				if (k == 4)
				{
					f->rsinfo.setResult = NULL;
					f->flinfo.fn_extra = NULL;
					f->jb = NULL;
					f->jit = NULL;
					f->jrem = 0;
				}
			}
		}
		SIFT_PG_END_TRY_QUIET();
		if (k == 4 && caught)
			*(ErrorData **) r->p[2] = caught;
		else if (k == 9)
			r->p[0] = caught;
	}
	else if (k == 5)
		*r = (SiftUnPgReq) {.u64s = {f->rsinfo.setResult ? (uint64) tuplestore_tuple_count(f->rsinfo.setResult) : 0}, .p = {f->rsinfo.setResult}};
	else if (k == 6)
	{
		r->u64s[0] = f->rsinfo.setResult && tuplestore_gettupleslot(f->rsinfo.setResult, true, false, f->slot);
		if (r->u64s[0])
		{
			slot_getallattrs(f->slot);
			r->p[0] = f->slot->tts_values;
			r->p[1] = f->slot->tts_isnull;
		}
	}
	else if (k == 7)
	{
		if (f->rsinfo.setResult)
			tuplestore_end(f->rsinfo.setResult);
		f->rsinfo.setResult = NULL;
		ResetExprContext(f->econtext);
	}
	else if (k == 8)
	{
		FreeExprContext(f->econtext, true);
		ExecDropSingleTupleTableSlot(f->slot);
	}
	else if (k == 10)
	{
		ErrorSaveContext es = {.type = T_ErrorSaveContext, .details_wanted = true};
		Datum		od = 0;
		bool		ok = InputFunctionCallSafe(&f->vin[r->i32s[1]], UN_M(char, r->p[1]), f->vio[r->i32s[1]], -1, (Node *) &es, &od);
		*r = (SiftUnPgReq) {.u64s = {(uint64) ok, (uint64) od}, .p = {es.error_data}};
	}
	else if (k == 11)
	{
		LOCAL_FCINFO(fcinfo, 2);
		InitFunctionCallInfoData(*fcinfo, &f->vfn, 2, InvalidOid, NULL, NULL);
		fcinfo->args[0] = (NullableDatum) {(Datum) r->u64s[0], false};
		fcinfo->args[1] = (NullableDatum) {f->empty_path, false};
		r->u64s[1] = (uint64) FunctionCallInvoke(fcinfo);
		r->u64s[0] = !fcinfo->isnull;
	}
	else if (k == 12)
	{
		Jsonb	   *doc = DatumGetJsonbP((Datum) r->u64s[0]);
		SiftAggJsonValue val = {0};
		SiftAggJsonExc ex = sift_agg_json_exception_read(f->vtype, true, (const char *) doc, VARSIZE(doc), (MemoryContext) r->p[1], &val);
		*r = (SiftUnPgReq) {.u32s = {(uint32) ex}, .u64s = {(uint64) val.value}};
	}
	else if (k == 13)
	{
		void	   *ptrs[23] = {&f->ncols, &f->ord_slot, &f->kind_slot, &f->ord, f->type, f->typlen, f->typbyval, f->present, &f->fn, &f->vread, f->member, f->mkey, f->mkeylen, &f->has_late, &f->need_val, &f->jb, &f->jit, &f->jrem, &f->elem_jbv, &f->val, &f->val_null, &f->key, f->desc};
		memcpy(r->p[1], ptrs, sizeof(ptrs));
	}
}

static void
un_exec_json_jp(uint32 op, SiftUnPgReq *r)
{
	int32		k = r->i32s[0];
	if (op == 9 && k == 0)
	{
		Jsonb	   *j = DatumGetJsonbP((Datum) r->u64s[0]);
		JsonbValue	v;
		bool		sc = JsonbExtractScalar(&j->root, &v);
		*r = (SiftUnPgReq) {.p = {&j->root, sc && v.type == jbvNumeric ? (void *) v.val.numeric : NULL}, .i32s = {(int32) JsonContainerSize(&j->root), sc ? (int32) v.type : JB_ROOT_IS_ARRAY(j) ? (int32) jbvArray : (int32) jbvObject}, .u32s = {(JsonContainerIsArray(&j->root) ? 1u : 0u) | (JsonContainerIsObject(&j->root) ? 2u : 0u) | (JsonContainerIsScalar(&j->root) ? 4u : 0u)}};
	}
	else if (op == 9 && k == 1)
		r->p[0] = JsonbIteratorInit(UN_M(JsonbContainer, r->p[0]));
	else if (op == 9 && k == 2)
	{
		JsonbIterator *it = UN_M(JsonbIterator, r->p[0]);
		JsonbValue	lv, *d = r->p[1] ? UN_M(JsonbValue, r->p[1]) : &lv;
		r->i32s[0] = (int32) JsonbIteratorNext(&it, d, r->i32s[1] != 0);
		*r = (SiftUnPgReq) {.p = {it, d->type == jbvString ? (void *) d->val.string.val : d->type == jbvNumeric ? (void *) d->val.numeric : d->type == jbvBinary ? (void *) d->val.binary.data : NULL}, .i32s = {r->i32s[0], (int32) d->type, d->type == jbvString ? d->val.string.len : d->type == jbvBool ? d->val.boolean : d->type == jbvBinary ? d->val.binary.len : 0}, .u32s = {d->type == jbvBinary ? ((JsonContainerIsObject(d->val.binary.data) ? 1u : 0u) | (JsonContainerIsArray(d->val.binary.data) ? 2u : 0u)) : 0u}};
	}
	else if (op == 9 && k == 3)
	{
		JsonbValue	fv;
		JsonbValue *hit = getKeyJsonValueFromContainer(UN_M(JsonbContainer, r->p[0]), UN_C(char, r->p[1]), r->i32s[1], &fv);
		*r = (SiftUnPgReq) {.i32s = {hit ? (int32) fv.type : -1, hit && fv.type == jbvString ? fv.val.string.len : hit && fv.type == jbvBool ? fv.val.boolean : 0}, .p = {hit && fv.type == jbvString ? (void *) fv.val.string.val : hit && fv.type == jbvNumeric ? (void *) DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(fv.val.numeric))) : hit && fv.type == jbvBinary ? (void *) JsonbToCString(NULL, fv.val.binary.data, fv.val.binary.len) : NULL}};
	}
	else if (op == 9 && k == 5)
	{
		JsonbValue *o = sift_jsonb_push(UN_M(SiftJsonbBuild, r->p[0]), (JsonbIteratorToken) r->i32s[1], UN_M(JsonbValue, r->p[1]));
		*r = (SiftUnPgReq) {.p = {o}, .i32s = {o && o->type == jbvObject ? o->val.object.nPairs : 0}};
	}
	else if (op == 9)
		r->u64s[0] = k == 4 ? (uint64) JsonbPGetDatum(JsonbValueToJsonb(UN_M(JsonbValue, r->p[0]))) : k == 6 ? (uint64) jsonb_lit(UN_C(JsonbValue, r->p[0]), UN_M(Lit, r->p[1])) : k == 7 ? sizeof(JsonbValue) : sizeof(SiftJsonbBuild);
	else if (k == 0)
		*r = (SiftUnPgReq) {.p = {DatumGetJsonPathP((Datum) r->u64s[0])}, .u32s = {DatumGetJsonPathP((Datum) r->u64s[0])->header}};
	else if (k == 1 || k == 2 || k == 4)
	{
		JsonPathItemType jt;
		r->u64s[0] = k == 2 ? (uint64) jspGetNext(UN_M(JsonPathItem, r->p[0]), UN_M(JsonPathItem, r->p[1])) : 0;
		if (k == 1)
			jspInit(UN_M(JsonPathItem, r->p[1]), UN_M(JsonPath, r->p[0]));
		else if (k == 4)
			jspGetArg(UN_M(JsonPathItem, r->p[0]), UN_M(JsonPathItem, r->p[1]));
		jt = UN_M(JsonPathItem, r->p[1])->type;
		r->i32s[0] = jt == jpiRoot ? 1 : jt == jpiKey ? 2 : jt == jpiAnyArray ? 3 : jt == jpiFilter ? 4 : jt == jpiNot ? 5 : jt == jpiAnd ? 6 : jt == jpiOr ? 7 : 0;
	}
	else if (k == 5)
	{
		JsonPathItemType lt, rt;
		jspGetLeftArg(UN_M(JsonPathItem, r->p[0]), UN_M(JsonPathItem, r->p[1]));
		jspGetRightArg(UN_M(JsonPathItem, r->p[0]), UN_M(JsonPathItem, r->p[2]));
		lt = UN_M(JsonPathItem, r->p[1])->type;
		rt = UN_M(JsonPathItem, r->p[2])->type;
		r->i32s[0] = lt == jpiRoot ? 1 : lt == jpiKey ? 2 : lt == jpiAnyArray ? 3 : lt == jpiFilter ? 4 : lt == jpiNot ? 5 : lt == jpiAnd ? 6 : lt == jpiOr ? 7 : 0;
		r->i32s[1] = rt == jpiRoot ? 1 : rt == jpiKey ? 2 : rt == jpiAnyArray ? 3 : rt == jpiFilter ? 4 : rt == jpiNot ? 5 : rt == jpiAnd ? 6 : rt == jpiOr ? 7 : 0;
	}
	else if (k == 6 || k == 8)
		r->p[0] = k == 6 ? (void *) jspGetString(UN_M(JsonPathItem, r->p[0]), &r->i32s[0]) : (void *) jsonpath_key(UN_M(JsonPathItem, r->p[0]));
	else if (k == 10)
	{
		bool		ok = true;
		r->p[0] = unconstify(Jsonb *, jsonpath_vars(UN_M(Node, r->p[0]), &ok));
		r->u64s[0] = ok;
	}
	else
		r->u64s[0] = k == 3 ? (uint64) jspHasNext(UN_M(JsonPathItem, r->p[0])) : k == 7 ? (uint64) (int64) jsonpath_cmp_op(UN_M(JsonPathItem, r->p[0])->type) : k == 9 ? (uint64) jsonpath_lit(UN_M(JsonPathItem, r->p[0]), UN_C(Jsonb, r->p[1]), UN_M(Lit, r->p[2])) : sizeof(JsonPathItem);
}

SiftStatus
sift_pg_un_exec_op(uint32 op, SiftUnPgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		int32		k = r->i32s[0];
		if (op == 1)
			r->p[0] = MemoryContextSwitchTo((MemoryContext) r->p[0]);
		else if (op == 2)
		{
			MemoryContext cx = r->p[0] ? (MemoryContext) r->p[0] : CurrentMemoryContext;
			r->p[0] = k == 0 ? MemoryContextAlloc(cx, (Size) r->u64s[0]) : k == 1 ? MemoryContextAllocZero(cx, (Size) r->u64s[0]) : k == 2 ? MemoryContextAllocAligned(cx, (Size) r->u64s[0], (Size) r->u64s[1], r->i32s[1]) : k == 3 ? repalloc(r->p[1], (Size) r->u64s[0]) : k == 5 ? (void *) GetMemoryChunkContext(r->p[1]) : k == 6 ? (void *) sift_mem_allocset_create((MemoryContext) r->p[0], UN_C(char, r->p[1])) : (void *) CurrentMemoryContext;
		}
		else if (op == 3)
		{
			if (k == 0 || k == 1)
				r->u64s[0] = k == 0 ? (uint64) datumCopy((Datum) r->u64s[0], r->i32s[1] != 0, (int) r->i32s[2]) : (uint64) CStringGetTextDatum(UN_C(char, r->p[0]));
			else if (k >= 2 && k <= 4)
				r->p[0] = k == 2 ? (void *) TextDatumGetCString((Datum) r->u64s[0]) : k == 3 ? (void *) cstring_to_text_with_len(UN_C(char, r->p[0]), r->i32s[1]) : (void *) pnstrdup(UN_C(char, r->p[0]), (Size) r->i32s[1]);
			else if (k == 5)
			{
				struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) r->u64s[0]));
				*r = (SiftUnPgReq) {.p = {VARDATA_ANY(t)}, .u32s = {(uint32) VARSIZE_ANY_EXHDR(t)}};
			}
			else if (k == 6)
			{
				bytea	   *b = palloc(VARHDRSZ + (Size) r->u64s[0]);
				SET_VARSIZE(b, VARHDRSZ + (Size) r->u64s[0]);
				if (r->u64s[0] > 0)
					memcpy(VARDATA(b), r->p[0], (Size) r->u64s[0]);
				r->p[0] = makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(b), false, false);
			}
			else if (k == 7)
				memcpy(r->p[0], DatumGetIntervalP((Datum) r->u64s[0]), sizeof(Interval));
			else if (k == 8)
				r->f64s[0] = sift_f4_datum_wide((Datum) r->u64s[0]);
			else if (k == 9)
				r->i32s[0] = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, (Datum) r->u64s[0], DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) r->i32s[1])))));
		}
		else if (op == 4)
		{
			if (k == 0)
			{
				ArrayType  *a = DatumGetArrayTypeP((Datum) r->u64s[0]);
				*r = (SiftUnPgReq) {.i32s = {ARR_NDIM(a), ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a)), array_contains_nulls(a)}, .u32s = {ARR_ELEMTYPE(a)}, .p = {a}};
			}
			else if (k == 1)
				deconstruct_array(UN_M(ArrayType, r->p[0]), r->u32s[0], (int) r->i32s[1], r->i32s[2] != 0, (char) r->i32s[3], (Datum **) &r->p[0], (bool **) &r->p[1], &r->i32s[0]);
			else if (k == 2)
			{
				bool		ne = false;
				int64		iv = sift_numeric_int8((Numeric) r->p[0], &ne);
				*r = (SiftUnPgReq) {.u64s = {!ne && DatumGetBool(DirectFunctionCall2(numeric_eq, NumericGetDatum((Numeric) r->p[0]), NumericGetDatum(int64_to_numeric(iv))))}, .i64s = {iv}};
			}
			else if (k == 3)
			{
				r->f64s[0] = (!numeric_is_nan((Numeric) r->p[0]) && !numeric_is_inf((Numeric) r->p[0])) ? DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum((Numeric) r->p[0]))) : NAN;
				r->u64s[0] = isfinite(r->f64s[0]);
			}
			else if (k == 4)
				r->i32s[0] = DatumGetInt32(DirectFunctionCall2(numeric_cmp, (Datum) r->u64s[0], DirectFunctionCall1(int8_numeric, Int64GetDatum(r->i64s[0]))));
			else if (k == 5)
				r->p[0] = DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) r->u64s[0]));
		}
		else if (op == 5)
		{
			if (k == 1)
				sift_agg_pgexpr_item(UN_C(SiftAggSpec, r->p[0]), UN_C(SiftAggDerive, r->p[1]), UN_M(SiftAggPgItem, r->p[2]));
			else if (k == 4)
				sift_agg_pgexpr_eval(UN_M(SiftAggPgExpr, r->p[0]), (const SiftVec *const *) r->p[1], UN_C(SiftBatchSel, r->p[2]));
			else if (k == 5)
				sift_agg_pgexpr_derive(UN_M(SiftAggPgExpr, r->p[0]), (const SiftVec *const *) r->p[1], UN_C(SiftBatchSel, r->p[2]), UN_M(SiftVxOut, r->p[3]));
			else if (k == 10)
			{
				SiftAggPgExpr *pg = UN_M(SiftAggPgExpr, r->p[0]);
				if (r->p[2])
					pg->econtext->ecxt_param_list_info = (ParamListInfo) r->p[2];
				pg->restype = r->u32s[0] ? r->u32s[0] : pg->restype;
				*r = (SiftUnPgReq) {.i32s = {pg->nin}, .p = {pg->isnull, pg->vals}};
			}
			else if (k == 2 || k == 3 || k == 9)
				r->p[0] = k == 2 ? (void *) sift_agg_pgexpr_of((MemoryContext) r->p[0], UN_C(SiftAggSpec, r->p[1]), UN_C(SiftAggDerive, r->p[2]), UN_C(SiftAggPgItem, r->p[3]), UN_C(SiftAggPgIn, r->p[4])) : k == 3 ? (void *) sift_agg_pgexpr_open((MemoryContext) r->p[0], UN_M(PlanState, r->p[1]), UN_M(Expr, r->p[2]), r->i32s[1], UN_C(SiftAggPgIn, r->p[3])) : (void *) sift_agg_pgexpr_renumber(UN_C(Expr, r->p[0]), (Index) r->u32s[0], r->i32s[1], UN_C(List, r->p[1]));
			else
				r->u64s[0] = k == 0 ? (uint64) sift_agg_pgexpr_vec_type(UN_C(SiftAggSpec, r->p[0]), UN_C(SiftAggDerive, r->p[1])) : k == 6 ? (uint64) sift_agg_pgexpr_plan_ok(UN_M(PlannerInfo, r->p[0]), UN_C(Expr, r->p[1])) : k == 7 ? (uint64) sift_agg_pgexpr_exec(UN_C(Node, r->p[0])) : (uint64) sift_agg_pgexpr_vars(UN_C(Expr, r->p[0]), (Index) r->u32s[0], r->i32s[1], (List **) r->p[1]);
		}
		else if (op == 6)
		{
			if (k == 0 || k == 6 || k == 9 || k == 11 || k == 13)
				r->p[0] = k == 0 ? (void *) sift_agg_pipe_new((MemoryContext) r->p[0], UN_C(SiftAggSpec, r->p[1]), UN_M(SiftAggGroup, r->p[2]), UN_M(struct SiftAggRows, r->p[3]), r->i32s[1], UN_C(SiftVecType, r->p[4])) : k == 6 ? (void *) sift_agg_pipe_filter_raising(UN_C(SiftAggPipe, r->p[0]), (int (*) (void *, int)) r->p[1], r->p[2]) : k == 9 ? (void *) unconstify(SiftStarDim *, sift_agg_star_dim(UN_C(SiftAggStarRun, r->p[0]), r->i32s[1])) : k == 11 ? (void *) un_raise_read : (void *) sift_rs_own((MemoryContext) r->p[0], r->p[1], (void (*) (void *)) r->p[2]);
			else if (k == 1)
				sift_agg_pipe_semi(UN_M(SiftAggPipe, r->p[0]), r->i32s[1]);
			else if (k == 2)
				sift_agg_star_attach(UN_C(SiftAggStarRun, r->p[0]), UN_M(SiftAggPipe, r->p[1]));
			else if (k == 3)
				sift_agg_pipe_run(UN_M(SiftAggPipe, r->p[0]), (SiftVec *const *) r->p[1], UN_M(SiftBatchSel, r->p[2]));
			else if (k == 4)
				sift_agg_pipe_cells(UN_M(SiftAggPipe, r->p[0]), (SiftVec *const *) r->p[1], UN_M(SiftBatchSel, r->p[2]), UN_C(AggAcc, r->p[3]));
			else if (k == 5)
				sift_agg_pipe_gated(UN_M(SiftAggPipe, r->p[0]), UN_C(SiftAggPipeGate, r->p[1]), (void (*) (void *)) r->p[2], r->p[3]);
			else if (k == 7)
				sift_agg_group_update(UN_M(SiftAggGroup, r->p[0]), UN_C(SiftBatchSel, r->p[1]), (SiftVec *const *) r->p[2], (SiftVec *const *) r->p[3]);
			else if (k == 8)
				((void (*) (void *, const SiftBatchSel *, SiftVec *const *, SiftVec *const *)) r->p[0])(r->p[1], UN_C(SiftBatchSel, r->p[2]), (SiftVec *const *) r->p[3], (SiftVec *const *) r->p[4]);
			else if (k == 10)
				sift_star_probe(UN_C(SiftStarDim, r->p[0]), UN_C(SiftStarProbe, r->p[1]), UN_M(uint32, r->p[2]));
			else if (k == 12)
				sift_error_throw(UN_M(ErrorData, r->p[0]));
			else if (k == 14)
				sift_rs_owned_drop(UN_M(SiftRsOwned, r->p[0]));
		}
		else if (op == 7)
		{
			if (k == 0 || k == 1 || k == 2 || k == 8)
				r->u64s[0] = k == 0 ? (uint64) sift_agg_clause_bind((MemoryContext) r->p[0], UN_C(List, r->p[1]), UN_C(SiftAggSpec, r->p[2]), UN_M(SiftClause, r->p[3])) : k == 1 ? (uint64) sift_agg_clause_make_exec((MemoryContext) r->p[0], UN_C(List, r->p[1]), UN_M(SiftAggSpec, r->p[2]), (ParamListInfo) r->p[3], UN_M(EState, r->p[4]), r->i32s[1] != 0, UN_M(SiftClause, r->p[5])) : k == 2 ? (uint64) sift_agg_clause_make_params((MemoryContext) r->p[0], UN_C(List, r->p[1]), UN_M(SiftAggSpec, r->p[2]), UN_M(SiftClause, r->p[3]), NULL) : (uint64) ExecQual(UN_M(ExprState, r->p[0]), UN_M(ExprContext, r->p[1]));
			else if (k == 3 || k == 4)
			{
				EState	   *es = k == 3 ? UN_M(EState, r->p[0]) : (UN_C(SiftAggSpec, r->p[0])->exec && UN_C(SiftAggSpec, r->p[0])->exec->ps ? UN_C(SiftAggSpec, r->p[0])->exec->ps->state : NULL);
				*r = (SiftUnPgReq) {.p = {k == 3 ? (void *) es->es_query_cxt : (void *) es, es ? (void *) es->es_param_list_info : NULL}};
			}
			else if (k >= 5 && k <= 7)
				r->p[0] = k == 5 ? (void *) ExecInitExtraTupleSlot(UN_M(EState, r->p[0]), (TupleDesc) r->p[1], &TTSOpsVirtual) : k == 6 ? (void *) ExecPrepareQual(UN_M(List, r->p[0]), UN_M(EState, r->p[1])) : (void *) ExecPrepareExpr(UN_M(Expr, r->p[0]), UN_M(EState, r->p[1]));
			else if (k == 9)
			{
				bool		nl = false;
				(void) ExecEvalExprSwitchContext(UN_M(ExprState, r->p[0]), UN_M(ExprContext, r->p[1]), &nl);
			}
			else if (k == 10)
			{
				TupleTableSlot *sl = UN_M(TupleTableSlot, r->p[0]);
				ExecClearTuple(sl);
				sl->tts_values[0] = r->i32s[1] == 1 ? (Datum) r->u64s[0] : sl->tts_values[0];
				sl->tts_isnull[0] = r->i32s[1] == 1 ? false : sl->tts_isnull[0];
				sl->tts_values[r->i32s[1]] = (Datum) r->u64s[1];
				sl->tts_isnull[r->i32s[1]] = r->i32s[2] != 0;
				UN_M(ExprContext, r->p[1])->ecxt_innertuple = ExecStoreVirtualTuple(sl);
			}
		}
		else if (op == 8)
			un_exec_recfn(r);
		else if (op == 9 || op == 10)
			un_exec_json_jp(op, r);
	}
	SIFT_HOST_CATCH();
	return st;
}
