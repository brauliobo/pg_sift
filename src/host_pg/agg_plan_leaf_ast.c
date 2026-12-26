/*
 * host_pg/agg_plan_leaf_ast.c - Flat `SIFT_HOST_TRY`-guarded PG AST/Catalog/Planner
 * leaf primitives (`sift_s1_ast_leaf`) for Slice 1 Rust-driven planner subsystems
 * (`filter`, `expr`, `gen`, `qual`, `jsonb`, `star`). Zero C loops, zero C entrypoints.
 */
#include "postgres.h"
#include "utils/typcache.h"

#include "catalog/namespace.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "executor/nodeIndexscan.h"
#include "executor/nodeSubplan.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planmain.h"
#include "optimizer/tlist.h"
#include "rewrite/rewriteManip.h"

#include "agg/cost/card.h"
#include "agg/datum.h"
#include "agg/dim_keys.h"
#include "agg/explain.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/join/found.h"
#include "agg/join/pairs.h"
#include "agg/join/series_plan.h"
#include "agg/jsonb_check.h"
#include "agg/jsonpath.h"
#include "agg/osa/osa.h"
#include "agg/osa/ship.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/rows.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/source_quals.h"
#include "agg/text_qual.h"
#include "agg/unique_key.h"
#include "agg/unnest/exists.h"
#include "core/catname.h"
#include "host_pg/agg_plan_leaf.h"

typedef struct S1MutCtx
{
	uint32		entry;
	uint64		arg;
	int64		mode;
} S1MutCtx;

typedef struct S1QualSource
{
	SiftAggSource src;
	SiftAggSource *inner;
	void	   *rs;
} S1QualSource;

static inline bool s1_fn_psafe(Oid f) { return !OidIsValid(f) || func_parallel(f) == PROPARALLEL_SAFE; }
static Node *s1_tree_mut(Node *n, S1MutCtx *c) { return n ? S1_P(Node *, s1_call_i(c->entry, S1_U(n), c->arg, 0, 0, c->mode, 0)) : NULL; }
static bool s1_star_clause_cb(RestrictInfo *ri, void *arg) { return s1_call_i(178, S1_U(ri), S1_U(arg), 0, 0, 1, 0) != 0; }
static bool s1_star_compile_cb(AggPlan *p, const void *arg) { return s1_call_i(178, S1_U(p), S1_U(arg), 0, 0, 2, 0) != 0; }
static void s1_star_add_cb(AggPlan *p, const void *arg) { (void) s1_call_i(178, S1_U(p), S1_U(arg), 0, 0, 3, 0); }
static const SiftVec *s1_sq_held_col(void *arg, const SiftAggInCol *col) { return S1_P(const SiftVec *, s1_call_i(118, S1_U(arg), 0, 0, 0, col->attno, 0)); }
static bool s1_sq_next(SiftAggSource *s, SiftAggBatch *out) { return s1_call(117, S1_U(((S1QualSource *) s)->inner), S1_U(((S1QualSource *) s)->rs), S1_U(out), 0, 0, 0) != 0; }
static void s1_sq_skip(SiftAggSource *s, const int64 *pk, const bool *pn) { if (((S1QualSource *) s)->inner->skip) ((S1QualSource *) s)->inner->skip(((S1QualSource *) s)->inner, pk, pn); }
static bool s1_sq_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *a, int n, Datum *v, bool *nu) { return ((S1QualSource *) s)->inner->fetch(((S1QualSource *) s)->inner, tag, a, n, v, nu); }
static void s1_sq_close(SiftAggSource *s) { ((S1QualSource *) s)->inner->close(((S1QualSource *) s)->inner); }
__attribute__((weak)) void sift_s1_hyb_plan_leaf(S1Io *io) { (void) io; }

static bool
s1_num_exact_i64(Numeric num, int64 *out)
{
	bool		err = false;
	*out = sift_numeric_int8(num, &err);
	return !err && DatumGetBool(DirectFunctionCall2(numeric_eq, NumericGetDatum(num), NumericGetDatum(int64_to_numeric(*out))));
}

static uint64
s1_make_node_op(const S1Io *io)
{
	int64		k = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4];
	if (k == 1)
		return S1_U(memcpy(makeNode(CaseWhen), &(CaseWhen) {.xpr.type = T_CaseWhen, .expr = S1_P(Expr *, a0), .result = S1_P(Expr *, a1), .location = (int) io->i[1]}, sizeof(CaseWhen)));
	if (k == 2)
		return S1_U(memcpy(makeNode(CaseExpr), &(CaseExpr) {.xpr.type = T_CaseExpr, .casetype = (Oid) a0, .casecollid = (Oid) a1, .args = S1_P(List *, a2), .defresult = S1_P(Expr *, a3), .arg = S1_P(Expr *, a4), .location = (int) io->i[1]}, sizeof(CaseExpr)));
	if (k == 3)
		return S1_U(memcpy(makeNode(CoalesceExpr), &(CoalesceExpr) {.xpr.type = T_CoalesceExpr, .coalescetype = (Oid) a0, .coalescecollid = (Oid) a2, .args = S1_P(List *, a1), .location = (int) io->i[1]}, sizeof(CoalesceExpr)));
	if (k == 4)
		return S1_U(memcpy(makeNode(BooleanTest), &(BooleanTest) {.xpr.type = T_BooleanTest, .arg = S1_P(Expr *, a0), .booltesttype = (BoolTestType) a1, .location = (int) io->i[1]}, sizeof(BooleanTest)));
	if (k == 5)
		return S1_U(memcpy(makeNode(NullTest), &(NullTest) {.xpr.type = T_NullTest, .arg = S1_P(Expr *, a0), .nulltesttype = (NullTestType) a1, .location = -1}, sizeof(NullTest)));
	if (k == 8)
	{
		Aggref	   *cp = copyObject(S1_P(Aggref *, a0));
		int64		fl = io->i[1];
		if (a1)
			cp->aggfnoid = (Oid) a1;
		cp->aggstar = (fl & 1) != 0;
		if (fl & 2)
			cp->aggfilter = S1_P(Expr *, a2);
		if (fl & 4)
			cp->args = cp->aggargtypes = NIL;
		else if (fl & 8)
		{
			cp->args = sift_agg_arg_list(S1_P(Expr *, a3));
			cp->aggargtypes = list_make1_oid(exprType(S1_P(Node *, a3)));
			cp->inputcollid = exprCollation(S1_P(Node *, a3));
		}
		else if (fl & 16)
		{
			linitial_node(TargetEntry, cp->args)->expr = S1_P(Expr *, a3);
			cp->aggargtypes = list_make1_oid(exprType(S1_P(Node *, a3)));
		}
		else if (fl & 32)
		{
			cp->args = list_make1(makeTargetEntry(S1_P(Expr *, a3), 1, NULL, false));
			cp->aggargtypes = list_make1_oid(INT4OID);
		}
		else if (fl & 128)
			linitial_node(TargetEntry, cp->args)->expr = S1_P(Expr *, a3);
		if (fl & 64)
			cp->aggtype = cp->aggtranstype = INT8OID;
		cp->aggno = cp->aggtransno = -1;
		return S1_U(cp);
	}
	return k == 6 ? S1_U(makeTargetEntry(S1_P(Expr *, a0), (AttrNumber) io->i[1], NULL, false))
		: S1_U(makeFuncExpr((Oid) a0, (Oid) a1, S1_P(List *, a2), (Oid) a3, (Oid) a4, (CoercionForm) io->i[1]));
}

static uint64
s1_qual_leaf_op(S1Io *io)
{
	int64		sub = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	switch (sub)
	{
		case 1:
			{
				SiftAggInput *in = S1_P(SiftAggInput *, a0);
				const SiftStoreOps *ops = ((Oid) a1 == JSONBOID && in->is_table) ? sift_store_ops_for_oid(in->indexoid, true) : NULL;
				return ((Oid) a1 != JSONBOID || (ops && ops->jsonb && ops->jsonb->exact_values)) && sift_store_ops_any() && sift_agg_input_holds(in, (int) io->i[1], (SiftAggClass) a2);
			}
		case 4:
			{
				int			m = (int) io->i[1];
				MemoryContext cx = a0 ? S1_P(MemoryContext, a0) : CurrentMemoryContext, old = m < 2 ? MemoryContextSwitchTo(cx) : NULL;
				SiftAggInput sc = *S1_P(const SiftAggInput *, a2);
				SiftAggVexpr vx;
				bool		ok = m == 3 ? (!a1 || sift_agg_vexpr_quals(cx, S1_P(List *, a1), (Index) a4, S1_P(ParamListInfo, a3), S1_P(SiftAggInput *, a2), &S1_P(SiftAggSplitQuals *, a5)->machine))
					: (m == 2 ? sift_agg_vexpr_quals(cx, S1_P(const List *, a1), (Index) a4, S1_P(ParamListInfo, a3), &sc, &vx)
					   : (sift_store_ops_any() && sift_agg_vexpr_quals(cx, S1_P(const List *, a1), SIFT_AGG_BQ_RELID, NULL, &sc, &vx) && sc.nmasks == 0 && !vx.zone));
				if (m < 2)
					MemoryContextSwitchTo(old);
				if (m == 3)
					return (S1_P(SiftAggSplitQuals *, a5)->has_machine = a1 != 0, (uint64) ok);
				if (m == 0 || m == 2)
					return ok && (m == 2 || !a3 || vx.ninsets == 0);
				return ok ? (*S1_P(SiftAggInput *, a2) = sc, S1_U(memcpy(MemoryContextAlloc(cx, sizeof(vx)), &vx, sizeof(vx)))) : 0;
			}
		case 6:
			{
				SiftTextQual q;
				const Var  *col;
				bool		loc;
				if (io->i[1] != 0)
					return sift_text_qual_of(S1_P(const Node *, a0), SIFT_AGG_BQ_RELID, &q, &col) ? 0 : (uint64) sift_agg_calendar_step(S1_P(const Node *, a0), SIFT_AGG_BQ_RELID, &col, &loc);
				if (!sift_text_qual_of(S1_P(const Node *, a1), SIFT_AGG_BQ_RELID, &q, &col))
					return (uint64) (int64) -1;
				if (a2)
					*S1_P(SiftTextQual *, a2) = q;
				return (uint64) (int64) sift_agg_input_add_text(S1_P(SiftAggInput *, a0), col);
			}
		case 9:
			{
				SiftAggStep *st = MemoryContextAllocZero(S1_P(MemoryContext, a0), sizeof(SiftAggStep));
				const Var  *scol;
				sift_agg_step_open(S1_P(MemoryContext, a0), S1_P(const Node *, a1), SIFT_AGG_BQ_RELID, st, &scol);
				io->out[1] = (uint64) (int64) sift_agg_input_add_var(S1_P(SiftAggInput *, a2), scol);
				return S1_U(st);
			}
		case 10:
			{
				Relation	ix = S1_P(Relation, a0);
				if (!ix)
					return 0;
				if (io->i[1] < 0)
					return (io->out[1] = (uint64) IndexRelationGetNumberOfKeyAttributes(ix), io->out[2] = ix->rd_indam->amsearcharray, S1_U(ix->rd_index->indkey.values));
				return (uint64) (uint16) get_op_opfamily_strategy((Oid) a1, ix->rd_opfamily[io->i[1]]) | ((uint64) getBaseType(TupleDescAttr(RelationGetDescr(ix), (int) io->i[1])->atttypid) << 32);
			}
		case 11:
		case 12:
			{
				const Var  *v = S1_P(const Var *, a2);
				List	   *args = list_make2(makeVar(INDEX_VAR, (AttrNumber) io->i[1], getBaseType(v->vartype), v->vartypmod, v->varcollid, 0), copyObject(S1_P(Node *, a3)));
				if (sub == 11)
				{
					OpExpr	   *q = copyObject(S1_P(OpExpr *, a0));
					q->opno = (Oid) a1;
					q->opfuncid = get_opcode((Oid) a1);
					q->args = args;
					return S1_U(q);
				}
				{
					ScalarArrayOpExpr *q = copyObject(S1_P(ScalarArrayOpExpr *, a0));
					q->args = args;
					return S1_U(q);
				}
			}
		case 27:
			{
				ScanKey		sk = NULL, dst;
				IndexRuntimeKeyInfo *rt = NULL, *drt;
				int			nstd = 0, nrt = 0;
				ExecIndexBuildScanKeys(S1_P(PlanState *, a0), S1_P(Relation, a1), S1_P(List *, a2), false, &sk, &nstd, &rt, &nrt, NULL, NULL);
				dst = palloc(Max(nstd + (int) a3, 1) * sizeof(ScanKeyData));
				if (nstd > 0)
					memcpy(dst, sk, nstd * sizeof(ScanKeyData));
				drt = palloc(Max(nrt + (int) a4, 1) * sizeof(IndexRuntimeKeyInfo));
				if (nrt > 0)
					memcpy(drt, rt, nrt * sizeof(IndexRuntimeKeyInfo));
				io->out[1] = S1_U(drt);
				io->out[2] = (uint64) (uint32) nstd | ((uint64) (uint32) nrt << 32);
				io->out[3] = S1_U(sk);
				return S1_U(dst);
			}
		case 31:
			{
				SiftAggSource *inner = S1_P(SiftAggSource *, a1);
				S1QualSource *q = MemoryContextAllocZero(S1_P(MemoryContext, a0), sizeof(S1QualSource));
				*q = (S1QualSource) {.src = {.next = s1_sq_next, .skip = inner->skip ? s1_sq_skip : NULL, .fetch = s1_sq_fetch, .close = s1_sq_close}, .inner = inner, .rs = S1_P(void *, a2)};
				io->out[1] = S1_U(s1_sq_held_col);
				return S1_U(&q->src);
			}
		case 32:
			if (io->i[1] < 0)
				return S1_V(S1_P(IndexRuntimeKeyInfo *, a0)[a1].scan_key = S1_P(ScanKey, a2) + (S1_P(IndexRuntimeKeyInfo *, a0)[a1].scan_key - S1_P(ScanKey, a3)));
			{
				const OpExpr *op = S1_P(const OpExpr *, a2);
				const Var  *v = linitial(op->args);
				Expr	   *arg = lsecond(op->args);
				ScanKey		k = S1_P(ScanKey, a3) + (int) io->i[1];
				*k = (ScanKeyData) {.sk_attno = v->varattno, .sk_strategy = sift_agg_qual_private_strategy(op->opno, S1_P(Relation, a1)->rd_opfamily[v->varattno - 1]), .sk_subtype = exprType((Node *) arg), .sk_collation = op->inputcollid};
				if (IsA(arg, Const))
					return S1_V(k->sk_argument = castNode(Const, arg)->constvalue);
				S1_P(IndexRuntimeKeyInfo *, a4)[a5] = (IndexRuntimeKeyInfo) {.scan_key = k, .key_expr = ExecInitExpr(arg, S1_P(PlanState *, a0)), .key_toastable = TypeIsToastable(exprType((Node *) arg))};
				return 1;
			}
		default:
			if (sub == 2)
			{
				SiftAggInCol col = {.typid = (Oid) a0};
				sift_agg_vec_type((Oid) a0, (int32) a1, &col);
				return (uint64) (int64) col.scale;
			}
			return sub == 8 ? S1_U(MemoryContextAllocZero(S1_P(MemoryContext, a0), sizeof(SiftTextQual)))
				: sub == 16 ? agg_node_has_param(S1_P(Node *, a0))
				: sub == 18 ? S1_V(ChangeVarNodes(S1_P(Node *, a0), (Index) a1, (Index) a2, 0))
				: sub == 19 ? S1_V(S1_P(SiftAggSplitQuals *, a0)->text = lappend(S1_P(SiftAggSplitQuals *, a0)->text, S1_P(void *, a1)))
				: sub == 20 ? S1_U(sift_vexpr_ctx_new(S1_P(MemoryContext, a0)))
				: sub == 21 ? S1_U(S1_P(SiftAggBqCol, a2)(S1_P(void *, a3), &S1_P(const SiftAggInput *, a0)->col[a1]))
				: sub == 23 ? sift_agg_vexpr_filter(S1_P(SiftVexprCtx *, a0), S1_P(const SiftAggVexpr *, a1), &(SiftAggBatch) {.n = (uint16) a5, .col = S1_P(SiftVec *, a2), .mask = S1_P(const uint64 *, a3)}, S1_P(uint64 *, a4))
				: sub == 24 ? (S1_P(SiftAggInput *, a1)->indexoid = S1_P(const IndexOptInfo *, a0)->indexoid, sift_agg_input_init_info(S1_P(SiftAggInput *, a1), S1_P(const IndexOptInfo *, a0)), a1)
				: sub == 26 ? (uint64) get_op_opfamily_strategy((Oid) a1, S1_P(Relation, a0)->rd_opfamily[(int) io->i[1] - 1])
				: sub == 28 ? S1_V(*S1_P(SiftAggSplitQuals *, a0) = (SiftAggSplitQuals) {.text = NIL})
				: sub == 29 ? S1_U(S1_P(const SiftAggSplitQuals *, a0)->text)
				: sub == 33 ? S1_P(SiftAggSource *, a0)->next(S1_P(SiftAggSource *, a0), S1_P(SiftAggBatch *, a1))
				: sub == 34 ? (uint64) RelationGetRelid(S1_P(Relation, a0))
				: (uint64) (int64) sift_agg_input_add_text(S1_P(SiftAggInput *, a0), S1_P(const Var *, a1));
	}
}

static uint64
s1_jsonb_leaf_op(S1Io *io)
{
	int64		sub = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4];
	switch (sub)
	{
		case 1:
			{
				const SiftAggRel *rel = S1_P(const SiftAggRel *, a0);
				if (io->i[1] != 0)
					return rel->table ? (io->out[1] = (uint64) (rel->table->natts + 1), S1_U(rel->table->att_nleaves))
						: (io->out[1] = (uint64) rel->index->ncolumns, io->out[2] = S1_U(rel->colrel->json), io->out[3] = (uint64) (rel->index->ncolumns + 1), S1_U(rel->index->indexkeys));
				io->out[1] = rel->ops && rel->ops->jsonb;
				io->out[2] = rel->ops && rel->ops->jsonb && rel->ops->jsonb->key_presence;
				io->out[3] = S1_U(rel->table ? rel->table->leaves : rel->colrel ? rel->colrel->schema : NULL);
				return (uint64) rel->relid | ((uint64) (rel->table != NULL) << 32) | ((uint64) (SIFT_JSON_NULL_CAST_RAISES ? 1 : 0) << 33);
			}
		case 7:
			if (IsA(S1_P(const Node *, a0), SubscriptingRef))
				return (io->out[1] = S1_U(S1_P(const SubscriptingRef *, a0)->refexpr), io->out[2] = S1_U(S1_P(const SubscriptingRef *, a0)->refupperindexpr), io->out[3] = (S1_P(const SubscriptingRef *, a0)->refassgnexpr || S1_P(const SubscriptingRef *, a0)->reflowerindexpr) ? 1 : 0, (uint64) S1_P(const SubscriptingRef *, a0)->refcontainertype | (1ULL << 32));
			return IsA(S1_P(const Node *, a0), ArrayExpr) ? (io->out[2] = S1_U(S1_P(const ArrayExpr *, a0)->elements), 2ULL << 32) : 0;
		case 8:
			{
				const Const *c = S1_P(const Const *, a0);
				if (c->consttype == TEXTOID)
				{
					char	   *s = TextDatumGetCString(c->constvalue);
					return (io->out[1] = strlen(s), S1_U(s));
				}
				if (c->consttype == TEXTARRAYOID)
				{
					ArrayType  *arr = DatumGetArrayTypeP(c->constvalue);
					int			nd = ARR_NDIM(arr);
					return (io->out[1] = nd > 0 ? (uint64) ArrayGetNItems(nd, ARR_DIMS(arr)) : 0, (uint64) (uint32) nd);
				}
				{
					JsonbValue	val;
					int64		num = 0;
					return (JsonbExtractScalar(&DatumGetJsonbP(c->constvalue)->root, &val) && val.type == jbvNumeric) ? (io->out[1] = s1_num_exact_i64(val.val.numeric, &num), io->out[2] = (uint64) num, 1ULL) : 0ULL;
				}
			}
		case 11:
			{
				Datum	   *el;
				bool	   *nl;
				int			n;
				deconstruct_array_builtin(DatumGetArrayTypeP(S1_P(const Const *, a0)->constvalue), TEXTOID, &el, &nl, &n);
				if (io->i[1] < 0 || io->i[1] >= n || nl[io->i[1]])
					return 0;
				io->out[1] = S1_U(TextDatumGetCString(el[io->i[1]]));
				io->out[2] = strlen(S1_P(const char *, io->out[1]));
				return 1;
			}
		case 12:
			{
				const SiftAggRel *rel = S1_P(const SiftAggRel *, a0);
				const SiftJsonbOps *jb = rel && rel->ops ? rel->ops->jsonb : NULL;
				int			leaf = !jb ? -1 : a2 ? (jb->member_leaf ? jb->member_leaf(rel->reloid, (int) io->i[1], S1_P(List *, a1)) : -1) : jb->key_leaf(rel->table ? rel->reloid : rel->index->indexoid, rel->table != NULL, (int) io->i[1], S1_P(List *, a1));
				const SiftColDef *d = leaf >= 0 ? &sift_agg_rel_leaves(rel)->cols[leaf] : NULL;
				uint64		b = (rel->table ? 1U : 0U) | (jb ? 2U : 0U) | (jb && jb->exact_values ? 4U : 0U) | (jb && jb->path_casts ? 8U : 0U) | (jb && jb->key_exists ? 16U : 0U) | (jb && jb->key_presence ? 32U : 0U) | (rel->numeric_paths ? 64U : 0U) | (rel->int_casts ? 128U : 0U) | (d && sift_col_def_has_kinds(d) ? 256U : 0U);
				if (d)
					io->out[2] = (uint64) d->kind | ((uint64) d->store << 8) | ((uint64) d->type << 16) | ((uint64) d->flags << 32);
				io->out[1] = b;
				return (uint64) (uint32) leaf | ((uint64) (uint16) (d ? d->parent : -1) << 32);
			}
		case 18:
			{
				const JsonbValue *v = S1_P(const JsonbValue *, a0);
				int			kind = v->type == jbvNull ? 0 : v->type == jbvString ? 1 : v->type == jbvBool ? 2 : v->type == jbvNumeric ? 3 : -1;
				int64		iv = 0;
				if (kind == 1)
					return (io->out[2] = S1_U(v->val.string.val), io->out[3] = (uint32) v->val.string.len, 1ULL);
				if (kind == 2)
					return (io->out[2] = v->val.boolean, 2ULL);
				if (kind == 3)
					return (io->out[1] = s1_num_exact_i64(v->val.numeric, &iv), io->out[2] = (uint64) iv, 3ULL);
				return (uint64) (int64) kind;
			}
		case 19:
			{
				JsonbContainer *obj = S1_P(JsonbContainer *, a0);
				JsonbIterator *it = JsonbIteratorInit(obj);
				JsonbValue	k;
				return (JsonContainerSize(obj) != 0 && JsonbIteratorNext(&it, &k, true) == WJB_BEGIN_OBJECT) ? (*S1_P(JsonbIterator **, a1) = it, 1ULL) : 0ULL;
			}
		case 20:
			{
				JsonbIterator **itp = S1_P(JsonbIterator **, a0);
				JsonbValue	k, *v = S1_P(JsonbValue *, a1);
				if (JsonbIteratorNext(itp, &k, true) != WJB_KEY)
					return 0;
				(void) JsonbIteratorNext(itp, v, true);
				io->out[1] = S1_U(k.val.string.val);
				io->out[2] = (uint32) k.val.string.len;
				io->out[3] = v->type == jbvBinary ? (JsonContainerIsObject(v->val.binary.data) ? S1_U(v->val.binary.data) : 1) : 0;
				return 1;
			}
		case 24:
			if (io->i[1] == 0)
			{
				bool		ok = true;
				const Jsonb *vars = a2 ? jsonpath_vars(S1_P(Node *, a2), &ok) : NULL;
				const JsonPath *jp = DatumGetJsonPathP(S1_P(const Const *, a0)->constvalue);
				return (ok && !(jp->header & JSONPATH_LAX)) ? (jspInit(S1_P(JsonPathItem *, a1), unconstify(JsonPath *, jp)), io->out[1] = S1_U(vars), 1ULL) : 0ULL;
			}
			if (io->i[1] == 1)
			{
				JsonPathItem *v = S1_P(JsonPathItem *, a0), *nx = S1_P(JsonPathItem *, a1);
				int32		len = 0;
				if (!jspGetNext(v, nx))
					return 0;
				return nx->type == jpiKey ? (io->out[1] = S1_U(jspGetString(nx, &len)), io->out[2] = (uint32) len, *v = *nx, 1ULL) : ((v->type != jpiRoot && nx->type == jpiFilter && !jspHasNext(nx)) ? 2ULL : 0ULL);
			}
			{
				JsonPathItem cmp, lhs, rhs;
				Lit			lit;
				uint64	   *o = S1_P(uint64 *, a2);
				int64		iv = 0;
				jspGetArg(S1_P(JsonPathItem *, a0), &cmp);
				if (cmp.type != jpiEqual && cmp.type != jpiNotEqual)
					return 0;
				jspGetLeftArg(&cmp, &lhs);
				jspGetRightArg(&cmp, &rhs);
				if (!(((lhs.type == jpiCurrent && !jspHasNext(&lhs)) && jsonpath_lit(&rhs, S1_P(const Jsonb *, a1), &lit)) || ((rhs.type == jpiCurrent && !jspHasNext(&rhs)) && jsonpath_lit(&lhs, S1_P(const Jsonb *, a1), &lit))))
					return 0;
				o[1] = cmp.type == jpiNotEqual;
				o[2] = (uint8) lit.kind;
				o[3] = lit.kind == 'n' ? s1_num_exact_i64(lit.num, &iv) : 0;
				o[4] = (uint64) iv;
				o[5] = lit.kind == 's' ? S1_U(lit.s) : 0;
				o[6] = lit.kind == 's' ? (uint32) lit.len : 0;
				o[7] = lit.b;
				return 1;
			}
		case 34:
			{
				Jsonb	   *jb = S1_P(Jsonb *, a0);
				const char *ks = strVal(S1_P(Node *, a1));
				JsonbValue	key = {.type = jbvString, .val.string = {.val = (char *) ks, .len = strlen(ks)}}, *v = JB_ROOT_IS_OBJECT(jb) ? findJsonbValueFromContainer(&jb->root, JB_FOBJECT, &key) : NULL;
				Jsonb	   *nj = v ? JsonbValueToJsonb(v) : NULL;
				return (io->out[1] = nj ? VARSIZE(nj) : 0, S1_U(nj));
			}
		case 37:
			{
				const List *q = S1_P(const List *, a0);
				const SiftJsonbOps *ops = sift_store_ops_require((Oid) a1, a2 != 0)->jsonb;
				const char *key = intVal(linitial(q)) == JQ_LENGTH ? NULL : strVal(lthird(q));
				int			att = intVal(lsecond(q)), leaf = key ? ops->key_leaf((Oid) a1, a2 != 0, att, list_make1(makeString(pstrdup(key)))) : intVal(lthird(q));
				int		   *nkeys = S1_P(int *, a4);
				SIFT_INVARIANT(leaf >= 0, "the key of a jsonb qual of the aggregate scan is a leaf of the relation");
				S1_P(ScanKey, a3)[(*nkeys)++] = !key ? sift_agg_json_length_key(q) : intVal(linitial(q)) == JQ_EXISTS ? (ScanKeyData) {.sk_attno = att, .sk_strategy = COL_STRAT_JSONB_EXISTS, .sk_argument = CStringGetTextDatum(key)} : (ScanKeyData) {.sk_attno = att, .sk_strategy = COL_STRAT_JSONB_TYPE, .sk_argument = Int64GetDatum(COL_JSON_TYPE_ARG(leaf, (uint32) intVal(lfourth(q))))};
				return 0;
			}
		default:
			if (sub == 21 || sub == 22)
			{
				const Jsonb *c = DatumGetJsonbP(S1_P(const Const *, a0)->constvalue);
				return sub == 22 ? JsonbExtractScalar((JsonbContainer *) &c->root, S1_P(JsonbValue *, a1)) : (io->out[1] = JsonContainerIsObject(&c->root), io->out[2] = JB_ROOT_COUNT(c), S1_U(&c->root));
			}
			if (sub == 27)
			{
				Oid			ty = InvalidOid;
				int			va = S1_P(SiftAggMemberVatt, a0)(S1_P(void *, a1), S1_P(const Expr *, a2), &ty);
				return (io->out[1] = ty, (uint64) (int64) va);
			}
			return sub == 0 ? (IsA(S1_P(Node *, a0), SubscriptingRef) && S1_P(const SubscriptingRef *, a0)->refcontainertype == JSONBOID)
				: sub == 3 ? (uint64) PointerGetDatum(cstring_to_text_with_len(S1_P(const char *, a0), (int) a1))
				: sub == 4 ? S1_U(makeString(pnstrdup(S1_P(const char *, a0), (Size) a1)))
				: sub == 5 ? S1_U(makeInteger((int) io->i[1]))
				: sub == 6 ? (io->out[1] = strlen(strVal(S1_P(Node *, a0))), S1_U(strVal(S1_P(Node *, a0))))
				: sub == 9 ? agg_coll_det((Oid) a0)
				: sub == 10 ? get_opcode((Oid) a0)
				: sub == 13 ? get_opfamily_member((Oid) a0, (Oid) a1, (Oid) a2, (int16) a3)
				: sub == 14 ? S1_V(S1_P(OpExpr *, a0)->opno = (Oid) a1, S1_P(OpExpr *, a0)->opfuncid = InvalidOid, set_opfuncid(S1_P(OpExpr *, a0)))
				: sub == 17 ? (uint64) JsonbPGetDatum(JsonbValueToJsonb(S1_P(JsonbValue *, a0)))
				: sub == 23 ? bms_is_member((int) io->i[1], S1_P(const SiftAggRel *, a0)->notnull)
				: sub == 25 ? (is_notclause(S1_P(const Node *, a0)) ? S1_U(get_notclausearg(S1_P(const Node *, a0))) : 0)
				: sub == 26 ? S1_U(make_opclause(OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("->")), JSONBOID, TEXTOID), JSONBOID, false, S1_P(Expr *, a0), S1_P(Expr *, a1), InvalidOid, InvalidOid))
				: sub == 31 ? (IsA(S1_P(const Node *, a0), CoerceViaIO) ? S1_U(S1_P(const CoerceViaIO *, a0)->arg) : (IsA(S1_P(const Node *, a0), FuncExpr) && S1_P(const FuncExpr *, a0)->funcformat != COERCE_EXPLICIT_CALL && list_length(S1_P(const FuncExpr *, a0)->args) == 1) ? S1_U(linitial(S1_P(const FuncExpr *, a0)->args)) : 0)
				: sub == 33 ? ((IsA(S1_P(const Node *, a0), PlaceHolderVar) && bms_is_empty(S1_P(const PlaceHolderVar *, a0)->phnullingrels)) ? S1_U(S1_P(const PlaceHolderVar *, a0)->phexpr) : 0)
				: (S1_P(OpExpr *, a0)->args = S1_P(List *, a1), a0);
	}
}

static uint64
s1_star_plan_leaf_op(S1Io *io)
{
	int64		sub = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	switch (sub)
	{
		case 3:
			{
				EquivalenceClass *ec = S1_P(EquivalenceClass *, a0);
				return (ec->ec_has_const || ec->ec_has_volatile || ec->ec_broken || !sift_agg_ec_equates(ec)) ? 0ULL
					: (io->out[1] = S1_U(ec->ec_members), io->out[2] = ec->ec_collation, io->out[3] = sift_agg_std_ec_ops(ec), 1ULL);
			}
		case 4:
			{
				const EquivalenceMember *em = S1_P(const EquivalenceMember *, a0);
				const Var  *v = sift_agg_plain_var((Node *) em->em_expr);
				return (io->out[1] = em->em_is_child, io->out[2] = v ? lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR)->eq_opr : 0, io->out[3] = S1_U(em->em_expr), S1_U(v));
			}
		case 6:
			{
				SiftAggCol	col;
				return (sift_agg_plan_read_column(S1_P(AggPlan *, a0), S1_P(const Expr *, a1), false, &col) && sift_agg_key_type_ok(col.typid) && sift_agg_in_target(S1_P(const RelOptInfo *, a2), S1_P(const Var *, a3)))
					? (io->out[1] = (uint64) (uint32) col.attno | ((uint64) col.typid << 32), 1ULL) : 0ULL;
			}
		case 10:
			{
				AggPlan    *p = S1_P(AggPlan *, a0);
				if (io->i[1] == 0)
					return (io->out[1] = S1_U(p->spec.ext), io->out[2] = S1_U(p->dim_rels), S1_U(p->root));
				if (io->i[1] == 2)
				{
					Var		   *v = copyObject(S1_P(Var *, a1));
					return (v->varnullingrels = bms_intersect(v->varnullingrels, S1_P(const RelOptInfo *, a2)->relids), S1_U(v));
				}
				return io->i[1] == 1 ? ((uint64) (sift_agg_type_native((Oid) a1) || (a2 && sift_agg_type_generic((Oid) a1) && sift_genkey_supported((Oid) a1))) | ((uint64) agg_planned_expr_may_raise(p->root, S1_P(Node *, a3)) << 1))
					: io->i[1] == 3 ? S1_U(p->dim_pexpr[a1][a2]) : S1_V(p->dim_pexpr[a1][a2] = S1_P(Expr *, a3));
			}
		case 14:
			{
				AggPlan    *p = S1_P(AggPlan *, a0);
				Expr	   *e = S1_P(Expr *, a1);
				SiftAggExt *x = p->spec.ext;
				Oid			rt = getBaseType(exprType((Node *) e));
				bool		raises = p->root ? agg_planned_virtual_expr_may_raise(p->root, (Node *) e) : agg_node_may_raise((Node *) e);
				io->out[1] = (uint64) (uint32) p->jexpr_order | ((uint64) (uint32) p->jexpr_last_order << 32);
				return (uint64) ((uint32) sift_agg_ext_piped(x) | ((uint32) p->derive_raises << 1) | ((uint32) sift_agg_gen_raises(p->spec.gen_written) << 2)
					| ((uint32) raises << 3) | ((uint32) sift_agg_pgexpr_plan_ok(p->root, (Expr *) sift_agg_placeholder_above_join((Node *) e)) << 4)
					| ((uint32) contain_var_clause((Node *) e) << 5) | ((uint32) sift_agg_type_native(rt) << 6) | ((uint32) (a2 && sift_agg_type_generic(rt) && sift_genkey_supported(rt)) << 7)
					| ((uint32) p->jexpr_unordered << 8) | ((uint32) (x && x->jexpr_row) << 9) | ((uint32) (x && x->jexpr != NIL) << 10)
					| ((uint32) (raises && x && x->jexpr != NIL && (p->root ? agg_planned_virtual_expr_may_raise(p->root, (Node *) x->jexpr) : agg_node_may_raise((Node *) x->jexpr))) << 11)) | ((uint64) rt << 32);
			}
		case 20:
			{
				AggPlan    *p = S1_P(AggPlan *, a0);
				bool		tests = (a4 & 1) != 0, cut_eq = (a4 & 2) != 0;
				uint32		topk = (uint32) a3;
				bool		ok = (tests && topk == 0) ? sift_agg_unnest_exists_compile(p, S1_P(GroupPathExtraData *, a1), S1_P(List *, a2)) : ((topk > 0 ? sift_agg_rows_compile(p, topk) : sift_agg_compile_on(p, S1_P(GroupPathExtraData *, a1), S1_P(List *, a2))) && (!tests || sift_agg_unnest_ready(p)));
				if (!ok || (cut_eq && p->spec.indexqual != NIL && agg_planned_qual_may_raise(p->root, sift_agg_strip_safe_json_casts(p, (Node *) p->spec.indexqual))))
					return 0;
				p->xseed->cut_equi_only = cut_eq;
				if (cut_eq)
					p->xseed->quals_first = false;
				p->xseed->empty_reads = (SiftAggEmptyReads) (a5 & 0xffffffff);
				p->xseed->dim_empty_none = (uint32) (a5 >> 32);
				p->xseed->first_quals = p->xseed->empty_reads == SAGG_EMPTY_FIRST ? sift_agg_join_first_quals(p->root, p->rel) : NIL;
				return 1;
			}
		case 22:
			{
				AggPlan    *p = S1_P(AggPlan *, a0);
				Path	   *ch = S1_P(Path *, a1);
				bool		f = !p->is_table && sift_agg_found_planned(p->root, p->ops, p->relid, p->spec.ext, (int) io->i[1], ch);
				if (a3)
					sift_agg_join_key_prune_one(p, S1_P(const Var *, a3), S1_P(RelOptInfo *, a2), S1_P(const Var *, a4));
				return (io->out[1] = s1_f64_u64(f ? 0.0 : sift_agg_dim_cost(p->root, ch, p->rel)), io->out[2] = s1_f64_u64(ch->rows), (uint64) f);
			}
		case 23:
			{
				AggPlan    *p = S1_P(AggPlan *, a0);
				p->lift_rows = s1_u64_f64(a1);
				if (a3 == 0)
					sift_agg_scope_route_price(p, s1_u64_f64(a2));
				else
					sift_agg_scope_route_attach(p);
				return (io->out[1] = p->xseed->row_tests, io->out[2] = s1_f64_u64(p->xseed->row_tests ? sift_agg_unnest_exists_cost(p) : 0.0), io->out[3] = s1_f64_u64(p->spec.key_share), s1_f64_u64(cpu_operator_cost));
			}
		case 34:
			if (io->i[1] <= 2)
				return io->i[1] == 0 ? (S1_U(memcpy(palloc0(sizeof(SiftAggJoinShape)), &(SiftAggJoinShape) {.fact = S1_P(RelOptInfo *, a0), .nd = (int) a1}, sizeof(SiftAggJoinShape))))
					: io->i[1] == 1 ? S1_V(S1_P(SiftAggJoinShape *, a0)->dim[a1] = (SiftAggJoinDim) {.rel = S1_P(RelOptInfo *, a2), .rels = S1_P(RelOptInfo *, a2)->relids, .mode = (SiftAggJoinMode) a3, .nkeys = (int) a4})
					: S1_V(S1_P(SiftAggJoinShape *, a0)->dim[a1].key[a2] = S1_P(const Var *, a3), S1_P(SiftAggJoinShape *, a0)->dim[a1].probe[a2] = S1_P(const Node *, a4), S1_P(SiftAggJoinShape *, a0)->dim[a1].kopno[a2] = (Oid) a5, S1_P(SiftAggJoinShape *, a0)->dim[a1].kcoll[a2] = (Oid) (a5 >> 32));
			{
				Relids		nr = NULL;
				bool		ce = false;
				SiftAggEmptyReads er = sift_agg_join_fact_empty_reads(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(Relids, a2), S1_P(RelOptInfo *, a3), S1_P(SiftAggJoinShape *, a4), &nr, &ce);
				return (io->out[1] = ce, io->out[2] = S1_U(nr), (uint64) er);
			}
		case 35:
			if (io->i[1] <= 2)
				return io->i[1] == 0 ? S1_U(palloc0(sizeof(SiftAggGuardDim) * SIFT_STAR_MAX_DIMS))
					: io->i[1] == 1 ? S1_V(S1_P(SiftAggGuardDim *, a0)[a1] = (SiftAggGuardDim) {.rels = S1_P(RelOptInfo *, a2)->relids, .mode = (SiftAggJoinMode) a3, .nkeys = (int) a4})
					: S1_V(S1_P(SiftAggGuardDim *, a0)[a1].keys[a2] = S1_P(const Node *, a3));
			{
				uint32		gd = 0, ga = 0;
				if (!sift_agg_join_dim_quals_raise(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a2)->relids))
					return 1;
				return sift_agg_join_dim_guards(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(RelOptInfo *, a2)->relids, S1_P(const SiftAggGuardDim *, a3), (int) a4, (int) a4, &gd, &ga) ? (io->out[1] = gd, io->out[2] = ga, 1ULL) : 0ULL;
			}
		case 43:
			if (io->i[1] <= 1)
				return io->i[1] == 0 ? S1_U(copy_pathtarget(S1_P(Path *, a0)->pathtarget)) : (add_column_to_pathtarget(S1_P(PathTarget *, a0), copyObject(S1_P(Expr *, a1)), 0), (uint64) list_length(S1_P(PathTarget *, a0)->exprs));
			{
				PathTarget *t = S1_P(PathTarget *, a2);
				ProjectionPath *proj;
				set_pathtarget_cost_width(S1_P(PlannerInfo *, a0), t);
				proj = create_projection_path(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(Path *, a3), t);
				proj->path.parallel_safe = S1_P(Path *, a3)->parallel_safe && is_parallel_safe(S1_P(PlannerInfo *, a0), (Node *) t->exprs);
				return S1_U(proj);
			}
		case 45:
		case 46:
			{
				AggPlan    *p = S1_P(AggPlan *, a0);
				SiftAggCompileSnap *s = S1_P(SiftAggCompileSnap *, a1);
				if (sub == 45)
					*s = (SiftAggCompileSnap) {.nderive = p->spec.nderive, .derive_raises = p->derive_raises, .nfcols = p->spec.nfcols, .nfilters = p->spec.nfilters, .nfreg = sift_freg_count(p->freg), .npgexpr = list_length(p->spec.pgexpr), .njmembers = list_length(p->spec.jmembers), .jexpr_last_order = p->jexpr_last_order, .jexpr_unordered = p->jexpr_unordered, .heap_rows = p->heap_rows};
				else
				{
					p->spec.nderive = s->nderive;
					p->derive_raises = s->derive_raises;
					p->spec.nfcols = s->nfcols;
					p->spec.nfilters = s->nfilters;
					p->spec.filter = list_truncate(p->spec.filter, s->nfilters);
					sift_freg_truncate(p->freg, s->nfreg);
					p->spec.pgexpr = list_truncate(p->spec.pgexpr, s->npgexpr);
					p->spec.jmembers = list_truncate(p->spec.jmembers, s->njmembers);
					p->jexpr_last_order = s->jexpr_last_order;
					p->jexpr_unordered = s->jexpr_unordered;
					p->heap_rows = s->heap_rows;
				}
				return S1_U(p->spec.ext ? p->spec.ext : p->xseed);
			}
		case 48:
			{
				RestrictInfo *ri = S1_P(RestrictInfo *, a0);
				const OpExpr *op = ri->is_clone ? NULL : sift_agg_join_key_op(ri, NULL);
				const Var  *a = op ? sift_agg_plain_var(linitial(op->args)) : NULL, *b = op ? sift_agg_plain_var(lsecond(op->args)) : NULL;
				return (io->out[1] = S1_U(a), io->out[2] = S1_U(b), io->out[3] = op ? ((uint64) op->opno | ((uint64) op->inputcollid << 32)) : 0, (uint64) ri->is_clone | ((uint64) (op != NULL) << 1) | ((uint64) ri->is_pushed_down << 2) | ((uint64) (a && bms_is_member(a->varno, ri->outer_relids)) << 5) | ((uint64) (b && bms_is_member(b->varno, ri->outer_relids)) << 6));
			}
		default:
			if (sub == 15)
			{
				Node	   *je = sift_agg_pair_expr(S1_P(AggPlan *, a0), S1_P(Node *, a1));
				return je ? (S1_P(AggPlan *, a0)->jexpr_unordered = (a2 & 1) != 0, S1_P(AggPlan *, a0)->jexpr_last_order = (int) (int32) a3, S1_P(AggPlan *, a0)->spec.ext->jexpr_row = (a2 & 2) != 0, S1_P(AggPlan *, a0)->spec.ext->jexpr = lappend(S1_P(AggPlan *, a0)->spec.ext->jexpr, je), io->out[1] = (uint64) (list_length(S1_P(AggPlan *, a0)->spec.ext->jexpr) - 1), 1ULL) : 0ULL;
			}
			return sub == 1 ? sift_agg_key_types_agree((Oid) a0, (Oid) a1, (Oid) a2)
				: sub == 2 ? S1_U(S1_P(PlannerInfo *, a0)->eq_classes)
				: sub == 5 ? (S1_P(AggPlan *, a0)->xseed = S1_P(AggPlan *, a0)->xseed ? S1_P(AggPlan *, a0)->xseed : sift_agg_ext_new(), S1_P(AggPlan *, a0)->ext_no_fanout = true, S1_U(S1_P(AggPlan *, a0)->xseed))
				: sub == 7 ? (S1_P(AggPlan *, a0)->ext_no_fanout &= S1_P(RelOptInfo *, a1)->relid != 0 && bms_membership(S1_P(RelOptInfo *, a1)->relids) == BMS_SINGLETON && sift_agg_rel_unique_on(S1_P(RelOptInfo *, a1), (int) a3, S1_P(const SiftAggKey *, a2)), S1_P(AggPlan *, a0)->dim_rels = lappend(S1_P(AggPlan *, a0)->dim_rels, S1_P(RelOptInfo *, a1)), 0ULL)
				: sub == 8 ? (io->out[1] = S1_P(const RelOptInfo *, a0)->relid, io->out[2] = S1_U(S1_P(const RelOptInfo *, a0)->relids), io->out[3] = s1_f64_u64(S1_P(const RelOptInfo *, a0)->tuples), s1_f64_u64(S1_P(const RelOptInfo *, a0)->rows))
				: sub == 9 ? ((uint64) S1_P(const AggPlan *, a0)->is_table | ((uint64) (S1_P(const AggPlan *, a0)->ops->order && (S1_P(const AggPlan *, a0)->ops->order->rows_serves & SIFT_ROWS_MORSELS)) << 1) | ((uint64) (S1_P(const AggPlan *, a0)->ops->jsonb && S1_P(const AggPlan *, a0)->ops->jsonb->unnest_raise_rows) << 2))
				: sub == 11 ? S1_U(sift_agg_placeholder_above_join(S1_P(Node *, a0)))
				: sub == 12 ? func_strict((Oid) a0)
				: sub == 13 ? S1_U(S1_P(const AlternativeSubPlan *, a0)->subplans)
				: sub == 16 ? sift_agg_series_column(S1_P(AggPlan *, a0), S1_P(const Var *, a1), S1_P(SiftAggCol *, a2))
				: sub == 17 ? sift_agg_in_target(S1_P(const RelOptInfo *, a0), S1_P(const Var *, a1))
				: sub == 18 ? sift_agg_unnest_exists_seed(S1_P(AggPlan *, a0), S1_P(GroupPathExtraData *, a1))
				: sub == 19 ? S1_V(S1_P(AggPlan *, a0)->pg_input = S1_P(RelOptInfo *, a1), S1_P(AggPlan *, a0)->check_path_avg = S1_P(AggPlan *, a0)->ops->zone && S1_P(AggPlan *, a0)->ops->jsonb && S1_P(AggPlan *, a0)->ops->jsonb->float8_paths_bounded)
				: sub == 21 ? S1_V(S1_P(AggPlan *, a0)->spec.key_share = 1.0, S1_P(AggPlan *, a0)->spec.key_runs = 0)
				: sub == 24 ? S1_V(sift_agg_join_add_result(S1_P(AggPlan *, a0), (uint32) io->i[1], S1_P(GroupPathExtraData *, a1), S1_P(List *, a2), S1_P(List *, a3), s1_u64_f64(a4), s1_u64_f64(a5), io->f[0]))
				: sub == 25 ? (sift_store_ops_for_oid(S1_P(const IndexOptInfo *, a0)->indexoid, false) && sift_store_ops_for_oid(S1_P(const IndexOptInfo *, a0)->indexoid, false)->conn)
				: sub == 26 ? (io->out[1] = S1_U(S1_P(const RelOptInfo *, a0)->indexlist), io->out[2] = S1_U(S1_P(const RelOptInfo *, a1)->pathlist), (uint64) (sift_agg_force || S1_P(const RelOptInfo *, a0)->part_scheme != NULL))
				: sub == 27 ? s1_f64_u64(sift_agg_dim_cost(S1_P(PlannerInfo *, a0), S1_P(Path *, a1), S1_P(const RelOptInfo *, a2)))
				: sub == 28 ? (io->out[1] = s1_f64_u64(S1_P(Path *, a1)->total_cost), (uint64) sift_path_disabled(S1_P(Path *, a1)) | ((uint64) (sift_agg_arms_noted() && sift_agg_path_is_agg(S1_P(Path *, a1))) << 1) | ((uint64) pathkeys_contained_in(S1_P(PlannerInfo *, a0)->query_pathkeys, S1_P(Path *, a1)->pathkeys) << 2))
				: sub == 29 ? sift_agg_join_fact_ok(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1))
				: sub == 30 ? (io->out[1] = sift_agg_dim_rel_readable_lim(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(bool *, &io->out[2])), io->out[2])
				: sub == 31 ? S1_U(S1_P(PlannerInfo *, a0)->join_info_list)
				: sub == 32 ? (io->out[2] = S1_U(S1_P(const SpecialJoinInfo *, a0)->syn_righthand), io->out[3] = S1_U(S1_P(const SpecialJoinInfo *, a0)->syn_lefthand), io->out[1] = bms_membership(S1_P(const SpecialJoinInfo *, a0)->syn_righthand) == BMS_SINGLETON ? (uint64) bms_singleton_member(S1_P(const SpecialJoinInfo *, a0)->syn_righthand) : 0, (uint64) S1_P(const SpecialJoinInfo *, a0)->jointype | ((uint64) (bms_membership(S1_P(const SpecialJoinInfo *, a0)->syn_righthand) == BMS_SINGLETON) << 8))
				: sub == 33 ? sift_agg_join_for_clauses(S1_P(PlannerInfo *, a0), S1_P(Relids, a1), s1_star_clause_cb, S1_P(void *, a2))
				: sub == 36 ? s1_f64_u64(sift_agg_dim_dense_bytes(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), (SiftAggJoinMode) (a5 & 0xffffffff), (int) (a5 >> 32), S1_P(const Var *, a2), S1_P(const Var *, a3)->vartype, a4, S1_P(double *, &io->out[1]), S1_P(bool *, &io->out[2])))
				: sub == 37 ? S1_V(sift_agg_arm_refused_by(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, psprintf("a limited lookup table (%.0f rows) passes its share of work_mem", S1_P(const RelOptInfo *, a0)->rows)))
				: sub == 38 ? S1_U(sift_agg_dim_path(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(RelOptInfo *, a2), (SiftAggJoinMode) (a5 & 0xffffffff), (int) (a5 >> 32), S1_P(const AttrNumber *, a3), S1_P(const Var *const *, a4)))
				: sub == 39 ? s1_f64_u64(sift_agg_join_charge_and_lift(S1_P(RelOptInfo *, a1), S1_P(RelOptInfo *, a2), sift_agg_lookups_guess(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(const AttrNumber *, a3), S1_P(RelOptInfo *const *, a4), (int) io->i[1], io->f[0]), 0.0, io->f[0], S1_P(double *, a5)))
				: sub == 40 ? S1_V(sift_agg_fact_paths(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(RelOptInfo *, a2), s1_star_compile_cb, s1_star_add_cb, S1_P(const void *, a3)))
				: sub == 41 ? (io->out[1] = S1_U(S1_P(PlannerInfo *, a0)->placeholder_list), io->out[2] = S1_U(S1_P(PlannerInfo *, a0)->join_info_list), io->out[3] = (uint64) S1_P(PlannerInfo *, a0)->hasLateralRTEs | ((uint64) S1_P(PlannerInfo *, a0)->hasPseudoConstantQuals << 1), S1_U(sift_agg_plan_base_relids(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1))))
				: sub == 44 ? (sift_agg_plan_query_ok(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1)) ? (io->i[1] > 0 ? S1_V(sift_agg_arm_refused_by(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, psprintf("%d tables, the fact table and up to %d it looks up", (int) io->i[1], SIFT_STAR_MAX_DIMS))) : 0, 1ULL) : 0ULL)
				: sub == 47 ? (io->i[1] < list_length(S1_P(const PlannerInfo *, a0)->processed_groupClause) && get_sortgroupref_tle(((const SortGroupClause *) list_nth(S1_P(const PlannerInfo *, a0)->processed_groupClause, (int) io->i[1]))->tleSortGroupRef, S1_P(const PlannerInfo *, a0)->parse->targetList) ? (uint64) get_sortgroupref_tle(((const SortGroupClause *) list_nth(S1_P(const PlannerInfo *, a0)->processed_groupClause, (int) io->i[1]))->tleSortGroupRef, S1_P(const PlannerInfo *, a0)->parse->targetList)->resno : 0)
				: sub == 49 ? (io->out[1] = S1_U(S1_P(const PlaceHolderInfo *, a0)->ph_eval_at), S1_U(S1_P(const PlaceHolderInfo *, a0)->ph_var))
				: sub == 50 ? S1_V(list_nth_cell(S1_P(List *, a0), (int) io->i[1])->ptr_value = S1_P(void *, a1))
				: S1_U(S1_P(PlannerInfo *, a0)->simple_rel_array[a1]);
	}
}

static uint64
s1_ast_inner(uint32 op, S1Io *io)
{
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	switch (op)
	{
		case 1:
			{
				SiftAggCol	col = sift_agg_vatt_is_json((AttrNumber) io->i[0]) ? sift_agg_spec_vatt_col(S1_P(const SiftAggSpec *, a0), (AttrNumber) io->i[0], (Oid) a1, 0) : sift_agg_elem_vatt_col((AttrNumber) io->i[0], (Oid) a1);
				if ((Oid) a1 == NUMERICOID)
					col.scale = sift_agg_numeric_typmod_scale((int32) a2);
				return S1_V(*S1_P(SiftAggCol *, a3) = col);
			}
		case 4:
			{
				struct varlena *v = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) a0));
				uint32		len = (uint32) VARSIZE_ANY_EXHDR(v);
				return (io->out[1] = len, S1_U(memcpy(MemoryContextAlloc(S1_P(MemoryContext, a1), Max(len, 1)), VARDATA_ANY(v), len)));
			}
		case 6:
			if (io->i[0] < 0)
				return numeric_is_nan(DatumGetNumeric((Datum) a0));
			if (numeric_is_nan(DatumGetNumeric((Datum) a0)))
				return 4;
			if (!sift_col_numeric_key_fits((int) io->i[0], (Datum) a0))
				return DatumGetInt32(DirectFunctionCall2(numeric_cmp, (Datum) a0, NumericGetDatum(int64_to_numeric(0)))) > 0 ? 2 : 3;
			io->out[1] = (uint64) sift_col_numeric_key((int) io->i[0], (Datum) a0, SIFT_COL_ROUND_DOWN);
			return (int64) io->out[1] == sift_col_numeric_key((int) io->i[0], (Datum) a0, SIFT_COL_ROUND_UP) ? 0 : 1;
		case 8:
			{
				const Param *pr = S1_P(const Param *, a0);
				EState	   *es = S1_P(EState *, a1);
				ParamListInfo pl = S1_P(ParamListInfo, a2);
				Datum		ad = 0;
				bool		an = false;
				if (pr->paramkind == PARAM_EXEC)
				{
					if (!es || !es->es_param_exec_vals)
						return io->i[0] ? 2 : 0;
					if (es->es_param_exec_vals[pr->paramid].execPlan)
						ExecSetParamPlan(es->es_param_exec_vals[pr->paramid].execPlan, GetPerTupleExprContext(es));
					ad = es->es_param_exec_vals[pr->paramid].value;
					an = es->es_param_exec_vals[pr->paramid].isnull;
				}
				else if (pr->paramkind != PARAM_EXTERN || !pl)
					return (pr->paramkind == PARAM_EXTERN && io->i[0]) ? 2 : 0;
				else if (!sift_agg_param_value(pl, pr, &ad, &an))
					return 0;
				return (io->out[1] = (uint64) ad, io->out[2] = an, 1ULL);
			}
		case 9:
			if (io->i[0] == 0)
			{
				ArrayType  *arr = DatumGetArrayTypeP((Datum) a0);
				Datum	   *el;
				bool	   *nl;
				int			n;
				int16		tl;
				bool		tbv;
				char		ta;
				get_typlenbyvalalign(ARR_ELEMTYPE(arr), &tl, &tbv, &ta);
				deconstruct_array(arr, ARR_ELEMTYPE(arr), tl, tbv, ta, &el, &nl, &n);
				return (io->out[1] = S1_U(nl), io->out[2] = (uint64) (uint32) n | ((uint64) ARR_ELEMTYPE(arr) << 32), io->out[3] = S1_U(arr), S1_U(el));
			}
			pfree(S1_P(void *, a0));
			pfree(S1_P(void *, a1));
			if (S1_P(Pointer, a2) != DatumGetPointer((Datum) a3))
				pfree(S1_P(void *, a2));
			return 0;
		case 16:
			if (io->i[0] == 2)
				return a0 && IsA(S1_P(const Const *, a0), Const) && !S1_P(const Const *, a0)->constisnull && S1_P(const Const *, a0)->consttype == INTERVALOID && DatumGetIntervalP(S1_P(const Const *, a0)->constvalue)->time == 0 && DatumGetIntervalP(S1_P(const Const *, a0)->constvalue)->day == 0 && DatumGetIntervalP(S1_P(const Const *, a0)->constvalue)->month == 0;
			if (io->i[0] == 6)
				return a0 && S1_P(const PlanState *, a0)->state && S1_P(const PlanState *, a0)->state->es_plannedstmt && S1_P(const SubPlan *, a1)->subLinkType == ANY_SUBLINK && S1_P(const SubPlan *, a1)->useHashTable && S1_P(const SubPlan *, a1)->testexpr && !S1_P(const SubPlan *, a1)->parParam && !S1_P(const SubPlan *, a1)->args && !S1_P(const SubPlan *, a1)->setParam && S1_P(const SubPlan *, a1)->plan_id >= 1 && S1_P(const SubPlan *, a1)->plan_id <= list_length(S1_P(const PlanState *, a0)->state->es_plannedstmt->subplans) && bms_is_empty(((Plan *) list_nth(S1_P(const PlanState *, a0)->state->es_plannedstmt->subplans, S1_P(const SubPlan *, a1)->plan_id - 1))->extParam);
			return io->i[0] == 1 ? (io->i[1] == 0 ? S1_U(S1_P(const RelabelType *, a0)->arg) : S1_P(const RelabelType *, a0)->resulttype)
				: io->i[0] == 3 ? (contain_volatile_functions(S1_P(Node *, a0)) || expression_returns_set(S1_P(Node *, a0)))
				: io->i[0] == 4 ? (io->i[1] == 0 ? initplan_ok(S1_P(PlannerInfo *, a0), S1_P(Param *, a1)) : lut_subplan_ok(S1_P(PlannerInfo *, a0), S1_P(SubPlan *, a1)))
				: io->i[0] == 5 ? (io->i[1] < 0 ? (uint64) list_length(S1_P(const SubPlan *, a0)->paramIds) : (uint64) (int64) list_nth_int(S1_P(const SubPlan *, a0)->paramIds, (int) io->i[1]))
				: io->i[0] == 7 ? (uint64) (a1 ? PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(S1_P(const Const *, a0)->constvalue))) : S1_P(const Const *, a0)->constvalue)
				: is_parallel_safe(S1_P(PlannerInfo *, a0), S1_P(Node *, a1));
		case 19:
			{
				Var		   *v = copyObject(S1_P(Var *, a0));
				v->varno = v->varnosyn = (Index) a1;
				v->varattno = v->varattnosyn = (AttrNumber) io->i[0];
				v->vartype = getBaseType(v->vartype);
				return S1_U(v);
			}
		case 21:
			if (io->i[0] == 1)
			{
				int16		tl = 0;
				bool		bv = false;
				get_typlenbyval((Oid) a0, &tl, &bv);
				return (uint64) (uint16) tl | ((uint64) bv << 16);
			}
			if (io->i[0] == 5)
			{
				TargetEntry *cp = flatCopyTargetEntry(S1_P(TargetEntry *, a0));
				return (cp->expr = S1_P(Expr *, a1), S1_U(cp));
			}
			return io->i[0] == 0 ? (io->out[1] = sift_agg_type_native((Oid) a0) ? (uint64) sift_agg_result_vec_type((Oid) a0) : 0, (uint64) sift_agg_type_native((Oid) a0))
				: io->i[0] == 2 ? sift_agg_key_generic(S1_P(const SiftAggSpec *, a0), S1_P(const SiftAggCol *, a1))
				: io->i[0] == 3 ? sift_agg_kind_distinct((SiftAggKind) a0)
				: io->i[0] == 4 ? S1_U(sift_agg_collapse_offset_sums(S1_P(Node *, a0)))
				: io->i[0] == 6 ? (io->i[1] < 0 ? S1_U(S1_P(const PathTarget *, a0)->exprs) : (uint64) get_pathtarget_sortgroupref(S1_P(const PathTarget *, a0), (int) io->i[1]))
				: io->i[0] == 7 ? (uint64) sift_limit(num_factors, SIFT_VN_MAX_FACTORS)
				: io->i[0] == 8 ? S1_U(DatumGetCString(DirectFunctionCall1(numeric_out, S1_P(const Const *, a0)->constvalue)))
				: io->i[0] == 9 ? (io->out[1] = S1_U(S1_P(const SiftAggScopeRoute *, a0)->keys), S1_U(S1_P(const SiftAggScopeRoute *, a0)->next))
				: sift_agg_col_same(S1_P(const SiftAggCol *, a0), S1_P(const SiftAggCol *, a1));
		case 25:
			if (io->i[0] == 1)
				return S1_U(psprintf("%s: %s", sift_agg_deparse_planning(S1_P(PlannerInfo *, a0), S1_P(Node *, a1), true), S1_P(const char *, a2)));
			{
				HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum((Oid) a0));
				Form_pg_aggregate ag;
				int16		tl = 0;
				bool		bv = false;
				uint64		bits;
				SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", (Oid) a0);
				ag = (Form_pg_aggregate) GETSTRUCT(tup);
				get_typlenbyval(ag->aggtranstype, &tl, &bv);
				bits = (uint64) (func_volatile(ag->aggtransfn) == PROVOLATILE_VOLATILE || (OidIsValid(ag->aggfinalfn) && func_volatile(ag->aggfinalfn) == PROVOLATILE_VOLATILE)) | ((uint64) OidIsValid(ag->aggcombinefn) << 1) | ((uint64) IsPolymorphicType(ag->aggtranstype) << 2) | ((uint64) (OidIsValid(ag->aggcombinefn) && func_volatile(ag->aggcombinefn) == PROVOLATILE_VOLATILE) << 3) | ((uint64) (ag->aggtranstype == INTERNALOID) << 4) | ((uint64) (OidIsValid(ag->aggserialfn) && OidIsValid(ag->aggdeserialfn)) << 5) | ((uint64) (s1_fn_psafe((Oid) a0) && s1_fn_psafe(ag->aggtransfn) && s1_fn_psafe(ag->aggcombinefn) && s1_fn_psafe(ag->aggserialfn) && s1_fn_psafe(ag->aggdeserialfn)) << 6) | ((uint64) (get_func_namespace((Oid) a0) == PG_CATALOG_NAMESPACE) << 7) | ((uint64) (!bv && tl <= 0) << 8) | ((uint64) (a2 && sift_agg_osa_shippable(S1_P(const Aggref *, a2))) << 9);
				if (bits & 128)
					io->out[1] = S1_U(sift_func_name((Oid) a0));
				ReleaseSysCache(tup);
				return bits;
			}
		case 30: return s1_qual_leaf_op(io);
		case 31: return s1_jsonb_leaf_op(io);
		case 40: return s1_star_plan_leaf_op(io);
		case 50: return (sift_s1_hyb_plan_leaf(io), io->out[0]);
		case 102:
			{
				Oid			opno = a0 ? (Oid) a0 : OpernameGetOprid(list_make1(makeString(S1_P(char *, a5))), (Oid) io->i[0], (Oid) io->i[1]);
				OpExpr	   *oe = (OpExpr *) make_opclause(opno, (Oid) a1, false, S1_P(Expr *, a2), S1_P(Expr *, a3), InvalidOid, (Oid) a4);
				return (oe->opfuncid = get_opcode(opno), S1_U(oe));
			}
		case 103: return s1_make_node_op(io);
		case 105:
			{
				S1MutCtx	mc = {(uint32) a1, a2, io->i[0]};
				return S1_U(expression_tree_mutator(S1_P(Node *, a0), s1_tree_mut, &mc));
			}
		default:
			return op == 2 ? (uint64) (int64) list_nth_int(S1_P(const List *, a0), (int) io->i[0])
				: op == 3 ? S1_U(sift_op_strategies((Oid) a0))
				: op == 5 ? (a1 == 0 ? (uint64) S1_P(const Const *, a0)->constvalue : s1_f64_u64(sift_f4_datum_wide((Datum) a0)))
				: op == 7 ? (io->out[1] = S1_U(S1_P(const BooleanTest *, a0)->arg), (uint64) S1_P(const BooleanTest *, a0)->booltesttype)
				: op == 10 ? S1_V(sift_bytes_put(S1_P(SiftBytes *, a0), S1_P(const void *, a1), (uint32) a2))
				: op == 11 ? (io->out[1] = (uint64) (uint32) INNER_VAR | ((uint64) (uint32) OUTER_VAR << 32), io->out[2] = (uint64) (uint32) INDEX_VAR, (uint64) (GetDatabaseEncoding() == PG_UTF8 || pg_database_encoding_max_length() == 1))
				: op == 20 ? (io->i[0] == 0 ? S1_P(const SiftAggResolver *, a0)->elem_relid : (S1_P(const SiftAggResolver *, a0)->column(S1_P(const SiftAggResolver *, a0)->ctx, S1_P(const Expr *, a1), true, S1_P(SiftAggCol *, a2)) ? (io->out[1] = (uint64) (int64) sift_agg_col_input_attno(S1_P(const SiftAggCol *, a2)), 1ULL) : 0ULL))
				: op == 26 ? (io->i[0] == 0 ? (io->out[1] = S1_U(S1_P(const Aggref *, a1)->aggdirectargs), io->out[2] = (uint64) list_length(S1_P(const Aggref *, a1)->aggdistinct), (uint64) (S1_P(const Aggref *, a1)->agglevelsup != 0 || S1_P(const Aggref *, a1)->aggsplit != AGGSPLIT_SIMPLE || sift_agg_float_factor_sum(S1_P(const Aggref *, a1))) | ((uint64) sift_agg_osa_eligible(S1_P(const Aggref *, a1)) << 1)) : io->i[0] == 5 ? (io->out[1] = sizeof(SiftAggSlot64), io->out[2] = sizeof(AggAcc), io->out[3] = (uint64) (int64) work_mem, (uint64) get_hash_memory_limit()) : io->i[0] == 1 ? S1_U(S1_P(TargetEntry *, a1)->expr = (Expr *) sift_agg_placeholder_strip_strict((Node *) sift_agg_plan_json_vars(S1_P(AggPlan *, a0), S1_P(Expr *, a2), true))) : io->i[0] == 3 ? sift_agg_plan_read_column(S1_P(AggPlan *, a0), S1_P(Expr *, a1), true, S1_P(SiftAggCol *, a2)) : io->i[0] == 4 ? S1_V(record_plan_function_dependency(S1_P(AggPlan *, a0)->root, (Oid) a1)) : io->i[0] == 7 ? S1_U(S1_P(AggPlan *, a0)->gen_vars) : io->i[0] == 8 ? S1_V(S1_P(AggPlan *, a0)->gen_vars = S1_P(List *, a1)) : S1_V(S1_P(TargetEntry *, a0)->expr = S1_P(Expr *, a1)))
				: op == 100 ? (a2 ? S1_U(makeNullConst((Oid) a0, (int32) io->i[0], (Oid) a4)) : S1_U(makeConst((Oid) a0, (int32) io->i[0], (Oid) a4, (int) io->i[1], a5 ? NumericGetDatum(int64_to_numeric((int64) a1)) : (Datum) a1, false, a3 != 0)))
				: op == 101 ? S1_U(makeVar((Index) a0, (AttrNumber) io->i[0], (Oid) a1, (int32) io->i[1], (Oid) a2, 0))
				: op == 104 ? (io->i[0] == 0 ? S1_U(list_make1_int((int) a0)) : io->i[0] == 1 ? S1_U(list_concat(S1_P(List *, a0), list_make5_int((int) a1, (int) a2, (int) a3, (int) a4, (int) a5))) : io->i[0] == 2 ? S1_U(list_make2(S1_P(void *, a0), S1_P(void *, a1))) : io->i[0] == 3 ? S1_U(lappend(S1_P(List *, a0), S1_P(void *, a1))) : io->i[0] == 5 ? S1_U(list_make1(S1_P(void *, a0))) : io->i[0] == 6 ? S1_U(list_concat(S1_P(List *, a0), S1_P(List *, a1))) : io->i[0] == 7 ? S1_U(list_copy(S1_P(const List *, a0))) : io->i[0] == 8 ? S1_U(lappend_int(S1_P(List *, a0), (int) a1)) : io->i[0] == 9 ? S1_V(list_free(S1_P(List *, a0))) : a1 == 0 ? S1_U(make_orclause(S1_P(List *, a0))) : a1 == 1 ? S1_U(make_notclause(S1_P(Expr *, a0))) : S1_U(negate_clause(S1_P(Node *, a0))))
				: op == 106 ? (io->i[0] == 0 ? bms_is_member((int) io->i[1], S1_P(const Bitmapset *, a0)) : io->i[0] == 1 ? S1_U(bms_add_member(S1_P(Bitmapset *, a0), (int) io->i[1])) : io->i[0] == 2 ? S1_V(bms_free(S1_P(Bitmapset *, a0))) : io->i[0] == 3 ? (uint64) (int64) bms_next_member(S1_P(const Bitmapset *, a0), (int) io->i[1]) : io->i[0] == 4 ? S1_U(bms_intersect(S1_P(const Bitmapset *, a0), S1_P(const Bitmapset *, a1))) : io->i[0] == 5 ? S1_U(bms_add_members(S1_P(Bitmapset *, a0), S1_P(const Bitmapset *, a1))) : io->i[0] == 6 ? bms_overlap(S1_P(const Bitmapset *, a0), S1_P(const Bitmapset *, a1)) : io->i[0] == 7 ? (uint64) bms_membership(S1_P(const Bitmapset *, a0)) : io->i[0] == 8 ? (uint64) bms_num_members(S1_P(const Bitmapset *, a0)) : io->i[0] == 9 ? (uint64) bms_singleton_member(S1_P(const Bitmapset *, a0)) : io->i[0] == 10 ? S1_U(list_truncate(S1_P(List *, a0), (int) io->i[1])) : io->i[0] == 11 ? list_member_int(S1_P(const List *, a0), (int) io->i[1]) : io->i[0] == 12 ? S1_U(pull_var_clause(S1_P(Node *, a0), (int) io->i[1])) : io->i[0] == 13 ? contain_var_clause(S1_P(Node *, a0)) : io->i[0] == 14 ? S1_U(pull_varnos(S1_P(PlannerInfo *, a0), S1_P(Node *, a1))) : io->i[0] == 15 ? S1_U(sift_agg_plain_var(S1_P(const Node *, a0))) : bms_is_empty(S1_P(const Bitmapset *, a0)))
				: 0;
	}
}

SiftStatus
sift_s1_ast_leaf(uint32 op, S1Io *io, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	io->out[0] = io->out[1] = io->out[2] = io->out[3] = 0;
	SIFT_HOST_TRY(err, st)
	{
		io->out[0] = s1_ast_inner(op, io);
	}
	SIFT_HOST_CATCH();
	return st;
}
