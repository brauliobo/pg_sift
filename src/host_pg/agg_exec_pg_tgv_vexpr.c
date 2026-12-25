/*
 * host_pg/agg_exec_pg_tgv_vexpr.c - thin PG C-API leaf primitives for Wave-32
 * Slice 4 (vexpr, vexpr-ext, jsonb-order, group-order).
 */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include "access/detoast.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeSubplan.h"
#include "mb/pg_wchar.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "regex/regex.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/formatting.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/selfuncs.h"
#include "utils/syscache.h"
#include "utils/varlena.h"
#include "agg/agg.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/expr/pg.h"
#include "agg/filter/eval.h"
#include "agg/group/order.h"
#include "agg/jsonb_check.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/qual/qual.h"
#include "agg/qual/step.h"
#include "agg/safety.h"
#include "agg/sweep.h"
#include "agg/vexpr.h"
#include "agg/vexpr/ext.h"
#include "core/bounds.h"
#include "core/collation.h"
#include "core/compat.h"
#include "host_pg/ffi_pg.h"

typedef struct TgvIo
{
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	double		f[2];
	bool		b[6];
} TgvIo;

extern SiftStatus sift_tgv_vx_row_try(uint32 op, TgvIo *io, void **host_err_out, SiftErrBuf *err);
extern SiftStatus sift_tgv_jorder_op(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_tgv_vx_op(uint32 op, TgvIo *io, SiftErrBuf *err);


SiftStatus
sift_tgv_vx_row_try(uint32 op, TgvIo *io, void **host_err_out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	MemoryContext old = CurrentMemoryContext;
	MemoryContext bcx = (op != 4 && op != 5 && io->p[0] != NULL) ? (MemoryContext) io->p[0] : old;
	const uint32 ho = InterruptHoldoffCount, cho = QueryCancelHoldoffCount;

	*host_err_out = NULL;
	SIFT_PG_TRY_QUIET();
	{
		if (bcx != old)
			MemoryContextSwitchTo(bcx);
		switch (op)
		{
			case 1:
				io->u[3] = (uint64) (io->u[2] == VOP_ADD ? DirectFunctionCall2(numeric_add, (Datum) io->u[0], (Datum) io->u[1]) :
					io->u[2] == VOP_SUB ? DirectFunctionCall2(numeric_sub, (Datum) io->u[0], (Datum) io->u[1]) :
					io->u[2] == VOP_MUL ? DirectFunctionCall2(numeric_mul, (Datum) io->u[0], (Datum) io->u[1]) :
					io->u[2] == VOP_NEG ? DirectFunctionCall1(numeric_uminus, (Datum) io->u[0]) : DirectFunctionCall1(numeric_abs, (Datum) io->u[0]));
				break;
			case 2:
				io->u[0] = (uint64) (io->i[0] == 0 ? DirectFunctionCall1(int4_numeric, Int32GetDatum((int32) io->i[1])) :
					io->i[0] == 1 ? DirectFunctionCall1(int8_numeric, Int64GetDatum(io->i[1])) :
					DirectFunctionCall3(numeric_in, CStringGetDatum((const char *) io->p[1]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)));
				break;
			case 3:
				io->i[0] = DatumGetInt32(DirectFunctionCall2(numeric_cmp, (Datum) io->u[0], (Datum) io->u[1]));
				break;
			case 4:
				io->u[0] = (uint64) DirectFunctionCall3(numeric_in, CStringGetDatum((const char *) io->p[0]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
				break;
			case 5:
				io->i[0] = varstr_cmp((const char *) io->p[0], (int) io->u[0], (const char *) io->p[1], (int) io->u[1], (Oid) io->u[2]);
				break;
			case 6:
				{
					char		sb[128];
					const uint32 sl = (uint32) io->u[0];
					text	   *t = sl <= 126 ? (SET_VARSIZE_SHORT(sb, sl + VARHDRSZ_SHORT), memcpy(sb + VARHDRSZ_SHORT, io->p[1], sl), (text *) sb) : cstring_to_text_with_len((const char *) io->p[1], (int) sl);

					io->b[1] = DatumGetBool(DirectFunctionCall2Coll(io->b[0] ? texticlike : textlike, (Oid) io->u[1], PointerGetDatum(t), PointerGetDatum(io->p[2])));
					if (t != (text *) sb)
						pfree(t);
				}
				break;
			case 7:
				{
					const uint32 sl = (uint32) io->u[0];
					pg_wchar	ws[512], *wb = sl < 512 ? ws : palloc((size_t) (sl + 1) * sizeof(pg_wchar));
					int			wl = pg_mb2wchar_with_len((const char *) io->p[1], wb, (int) sl), rc;
					regex_t    *re = io->p[3] ? (regex_t *) io->p[3] : RE_compile_and_cache((text *) io->p[2], (int) io->i[0], (Oid) io->u[1]);

					io->p[3] = re;
					rc = pg_regexec(re, wb, (size_t) wl, 0, NULL, 0, NULL, 0);
					if (wb != ws)
						pfree(wb);
					if (rc != REG_OKAY && rc != REG_NOMATCH)
					{
						char		eb[100];

						pg_regerror(rc, re, eb, sizeof(eb));
						ereport(ERROR, (errcode(ERRCODE_INVALID_REGULAR_EXPRESSION), errmsg("regular expression failed: %s", eb)));
					}
					io->b[0] = rc == REG_OKAY;
				}
				break;
			case 8:
				{
					const uint32 kl = (uint32) io->u[1];
					char		kb[128];
					Datum		kd = kl <= 126 ? (SET_VARSIZE_SHORT(kb, kl + VARHDRSZ_SHORT), memcpy(kb + VARHDRSZ_SHORT, io->p[1], kl), PointerGetDatum(kb)) : PointerGetDatum(cstring_to_text_with_len((const char *) io->p[1], (int) kl));
					FmgrInfo	fl;
					Datum		res;
					LOCAL_FCINFO(fc, 2);

					fmgr_info(F_JSONB_OBJECT_FIELD_TEXT, &fl);
					InitFunctionCallInfoData(*fc, &fl, 2, InvalidOid, NULL, NULL);
					fc->args[0] = (NullableDatum) {.value = (Datum) io->u[0], .isnull = false};
					fc->args[1] = (NullableDatum) {.value = kd, .isnull = false};
					res = jsonb_object_field_text(fc);
					if (kl > 126)
						pfree(DatumGetPointer(kd));
					io->b[0] = fc->isnull;
					if (!fc->isnull)
					{
						text	   *t = DatumGetTextPP(res);

						io->p[2] = VARDATA_ANY(t);
						io->u[2] = VARSIZE_ANY_EXHDR(t);
					}
				}
				break;
			case 9:
				{
					char	   *cv = io->b[0] ? str_toupper((const char *) io->p[1], (size_t) io->u[0], (Oid) io->u[1]) : str_tolower((const char *) io->p[1], (size_t) io->u[0], (Oid) io->u[1]);

					io->p[2] = cv;
					io->u[2] = (uint32) strlen(cv);
				}
				break;
		}
		MemoryContextSwitchTo(old);
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_DATA_EXCEPTION && op != 4)
		{
			InterruptHoldoffCount = ho;
			QueryCancelHoldoffCount = cho;
			MemoryContextSwitchTo(bcx);
			*host_err_out = CopyErrorData();
			MemoryContextSwitchTo(old);
			FlushErrorState();
		}
		else
		{
			MemoryContextSwitchTo(old);
			st = sift_pg_capture_error(err);
		}
	}
	SIFT_PG_END_TRY_QUIET();
	return st;
}

static bool
direct_child_w(Node *n, List **out)
{
	if (n != NULL)
		*out = lappend(*out, n);
	return false;
}

static int
jcol_read_c(const AggPlan *p, const SiftAggCol *c)
{
	if (sift_agg_json_check_safe(p, c))
		return -1;
	return c->jmember > 0 ? SIFT_AGG_JVIRT_SPAN + sift_agg_col_input_attno(c) - SIFT_AGG_JMEMBER_VATT :
		(c->jleaf > 0 && !c->jtype && (c->jint || c->jsonb_cast || c->typid == FLOAT8OID) ? c->jleaf : -1);
}

static int
jvatt_read_c(const AggPlan *p, int att)
{
	if (sift_agg_vatt_is_member(att))
		return sift_agg_json_check_vatt_safe(p, att) ? -1 : SIFT_AGG_JVIRT_SPAN + att - SIFT_AGG_JMEMBER_VATT;
	return sift_agg_vatt_raises(att) ? (sift_agg_json_check_vatt_safe(p, att) ? -1 : sift_agg_vatt_leaf(att)) : -1;
}

SiftStatus
sift_tgv_jorder_op(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		const AggPlan *p = (const AggPlan *) (uintptr_t) a;

		switch (op)
		{
			case 1:
				{
					const SiftJsonbOps *j = p->ops ? p->ops->jsonb : NULL;

					SIFT_OUT4(out, SIFT_U64_PTR(&p->spec), SIFT_U64_PTR(p->xseed), SIFT_U64_PTR(p->rel->baserestrictinfo),
							  (p->text ? 1 : 0) | (j ? 2 : 0) | (j && j->raise_after_quals ? 4 : 0) | (j && j->raise_after_filter ? 8 : 0) |
							  (j && j->raise_in_groups ? 16 : 0) | (j && j->tests_raise_in_groups ? 32 : 0) | (j && j->unnest_raise_rows ? 64 : 0));
				}
				break;
			case 2:
				out[0] = sift_agg_json_check_safe(p, (const SiftAggCol *) (uintptr_t) b) ? 1 : 0;
				break;
			case 8:
				{
					const SiftAggDerive *d = &p->spec.derive[(int) b - 1];
					List	   *l = NIL;

					if (d->kind != SVD_PG_EXPR)
					{
						l = lappend_int(l, jcol_read_c(p, &d->src));
						for (int i = 0; i < d->ncond; i++)
							l = lappend_int(l, jcol_read_c(p, &d->cond[i]));
					}
					else
					{
						SiftAggPgItem it;

						sift_agg_pgexpr_item(&p->spec, d, &it);
						for (int i = 0; i < it.nin; i++)
						{
							int			rd = jvatt_read_c(p, it.col[i].attno);

							l = lappend_int(l, rd >= 0 ? rd : jcol_read_c(p, &it.col[i]));
						}
					}
					out[0] = SIFT_U64_PTR(l);
				}
				break;
			case 9:
				out[0] = (p->leaves.schema && (int) b <= p->leaves.schema->ncols && p->leaves.schema->cols[(int) b - 1].kind == SIFT_COLK_GROUP) ? 1 : 0;
				break;
			case 12:
				out[0] = (uint64) (int64) jvatt_read_c(p, (int) (int64) b);
				break;
			case 15:
				{
					const SiftAggCol mc = sift_agg_member_col(&p->spec, (int) (int64) b);

					out[0] = (uint64) (int64) (SIFT_AGG_JVIRT_SPAN + (mc.jsonb_cast ? (int) mc.typid : 0));
				}
				break;
			case 16:
				out[0] = (a && IsA((const Node *) (uintptr_t) a, Const) && DatumGetBool(((const Const *) (uintptr_t) a)->constvalue)) ? 1 : 0;
				break;
			case 20:
				SIFT_OUT3(out, SIFT_U64_PTR(((const CaseExpr *) (uintptr_t) a)->arg), SIFT_U64_PTR(((const CaseExpr *) (uintptr_t) a)->args), SIFT_U64_PTR(((const CaseExpr *) (uintptr_t) a)->defresult));
				break;
			case 21:
				SIFT_OUT2(out, SIFT_U64_PTR(((const CaseWhen *) (uintptr_t) a)->expr), SIFT_U64_PTR(((const CaseWhen *) (uintptr_t) a)->result));
				break;
			case 22:
				out[0] = ((const CoalesceExpr *) (uintptr_t) a)->args ? SIFT_U64_PTR(linitial(((const CoalesceExpr *) (uintptr_t) a)->args)) : 0;
				break;
			case 23:
				SIFT_OUT2(out, ((const RowCompareExpr *) (uintptr_t) a)->largs ? SIFT_U64_PTR(linitial(((const RowCompareExpr *) (uintptr_t) a)->largs)) : 0, ((const RowCompareExpr *) (uintptr_t) a)->rargs ? SIFT_U64_PTR(linitial(((const RowCompareExpr *) (uintptr_t) a)->rargs)) : 0);
				break;
			case 24:
				out[0] = SIFT_U64_PTR(((const JsonExpr *) (uintptr_t) a)->formatted_expr);
				break;
			case 25:
				{
					List	   *l = NIL;

					(void) expression_tree_walker((Node *) (uintptr_t) a, direct_child_w, &l);
					out[0] = SIFT_U64_PTR(l);
				}
				break;
			case 26:
				out[0] = contain_leaked_vars((Node *) (uintptr_t) a) ? 1 : 0;
				break;
			case 27:
				out[0] = contain_subplans((Node *) (uintptr_t) a) ? 1 : 0;
				break;
			case 28:
				{
					QualCost	qc;
					double		tot;

					cost_qual_eval_node(&qc, (Node *) ((const RestrictInfo *) (uintptr_t) b)->clause, p->root);
					tot = qc.startup + qc.per_tuple;
					memcpy(&out[0], &tot, sizeof(double));
				}
				break;
			case 29:
				{
					const RestrictInfo *ri = (const RestrictInfo *) (uintptr_t) b;

					SIFT_OUT4(out, ri->pseudoconstant ? 1 : 0, SIFT_U64_PTR(ri->clause), SIFT_U64_PTR(sift_agg_guarded_qual(p->root, p->rel, ri)), list_member_ptr(p->batch_quals, ri) ? 1 : 0);
					out[4] = sift_agg_unnest_test_ri(p, ri) ? 1 : 0;
				}
				break;
			case 30:
				out[0] = SIFT_U64_PTR(sift_agg_plan_json_vars((AggPlan *) (uintptr_t) a, (const Expr *) (uintptr_t) b, true));
				break;
			case 31:
				{
					AggPlan    *mp = (AggPlan *) (uintptr_t) a;
					const Query *q = mp->root->parse;
					bool		ok = true;

					foreach_node(SortGroupClause, sgc, list_copy_head(q->sortClause, mp->spec.ntopk))
						if (agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, (Expr *) get_sortgroupclause_expr(sgc, q->targetList), true))))
							ok = false;
					foreach_node(TargetEntry, te, q->targetList)
						if (ok && contain_window_function((Node *) te->expr) && agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, te->expr, true))))
							ok = false;
					if (ok && b == 0 && mp->spec.vqual && agg_planned_qual_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) mp->spec.vqual)))
						ok = false;
					out[0] = ok ? 1 : 0;
				}
				break;
			case 32:
				out[0] = sift_agg_expr_has_jsonb((Node *) (uintptr_t) a) ? 1 : 0;
				break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_tgv_vx_op(uint32 op, TgvIo *io, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		switch (op)
		{
			case 1:
				{
					const Node *e = (const Node *) io->p[0];

					check_stack_depth();
					if (IsA(e, RestrictInfo))
					{
						io->i[0] = 1;
						io->p[1] = ((const RestrictInfo *) e)->clause;
					}
					else if (IsA(e, Var))
					{
						const Var  *v = (const Var *) e;

						SIFT_OUT3(io->i, 2, v->vartypmod, v->varattno);
						SIFT_OUT4(io->u, v->vartype, sift_base_type(v->vartype), v->varno, v->varlevelsup);
					}
					else if (IsA(e, Const))
					{
						const Const *k = (const Const *) e;

						SIFT_OUT2(io->i, 3, k->consttypmod);
						io->u[0] = k->consttype;
						io->u[4] = (uint64) k->constvalue;
						io->b[0] = k->constisnull;
					}
					else if (IsA(e, Param))
					{
						const Param *p = (const Param *) e;

						SIFT_OUT2(io->i, 4, p->paramtypmod);
						SIFT_OUT2(io->u, p->paramtype, sift_base_type(p->paramtype));
					}
					else if (IsA(e, RelabelType))
					{
						io->i[0] = 5;
						SIFT_OUT2(io->u, sift_base_type(exprType(e)), sift_base_type(exprType((Node *) ((const RelabelType *) e)->arg)));
						io->p[1] = ((const RelabelType *) e)->arg;
					}
					else if (IsA(e, CaseTestExpr))
						io->i[0] = 6;
					else if (IsA(e, OpExpr) || IsA(e, DistinctExpr))
					{
						const OpExpr *oe = (const OpExpr *) e;

						SIFT_OUT2(io->i, IsA(e, DistinctExpr) ? 8 : 7, list_length(oe->args));
						io->p[4] = sift_pg_catalog_opname(oe->opno, oe->opfuncid);
						io->p[1] = oe->args;
						SIFT_OUT4(io->u, io->i[1] >= 1 ? sift_base_type(exprType(linitial(oe->args))) : 0, io->i[1] >= 2 ? sift_base_type(exprType(lsecond(oe->args))) : 0, sift_base_type(oe->opresulttype), oe->inputcollid);
					}
					else if (IsA(e, ScalarArrayOpExpr))
					{
						const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) e;
						const Oid	eq = sa->useOr ? sa->opno : get_negator(sa->opno);
						const Node *arr = lsecond(sa->args);

						io->i[0] = 9;
						io->p[4] = get_opname(eq);
						SIFT_OUT2(io->b, sa->useOr, IsA(arr, Const) && get_func_namespace(get_opcode(eq)) == PG_CATALOG_NAMESPACE);
						io->p[1] = linitial(sa->args);
						SIFT_OUT2(io->u, sift_base_type(exprType(linitial(sa->args))), IsA(arr, Const) ? sift_base_type(get_element_type(((const Const *) arr)->consttype)) : InvalidOid);
					}
					else if (IsA(e, FuncExpr))
					{
						const FuncExpr *f = (const FuncExpr *) e;

						SIFT_OUT2(io->i, 10, list_length(f->args));
						io->p[4] = (f->funcid >= FirstGenbkiObjectId && get_func_namespace(f->funcid) != PG_CATALOG_NAMESPACE) ? NULL : get_func_name(f->funcid);
						io->p[1] = f->args;
						io->u[2] = sift_base_type(f->funcresulttype);
						if (io->i[1] == 1)
						{
							io->u[3] = exprType(linitial(f->args));
							io->u[0] = sift_base_type((Oid) io->u[3]);
						}
					}
					else if (IsA(e, BoolExpr))
					{
						SIFT_OUT2(io->i, 11, list_length(((const BoolExpr *) e)->args));
						io->u[0] = (uint32) ((const BoolExpr *) e)->boolop;
						io->p[1] = ((const BoolExpr *) e)->args;
					}
					else if (IsA(e, NullTest))
					{
						io->i[0] = 12;
						SIFT_OUT2(io->b, ((const NullTest *) e)->argisrow, ((const NullTest *) e)->nulltesttype == IS_NULL);
						io->p[1] = ((const NullTest *) e)->arg;
					}
					else if (IsA(e, CaseExpr))
					{
						SIFT_OUT2(io->i, 13, list_length(((const CaseExpr *) e)->args));
						SIFT_OUT3(io->p + 1, ((const CaseExpr *) e)->args, ((const CaseExpr *) e)->arg, ((const CaseExpr *) e)->defresult);
					}
					else if (IsA(e, CoalesceExpr))
					{
						SIFT_OUT2(io->i, 14, list_length(((const CoalesceExpr *) e)->args));
						io->p[1] = ((const CoalesceExpr *) e)->args;
					}
				}
				break;
			case 2:
				{
					SiftAggInput *in = (SiftAggInput *) io->p[0];

					if (io->i[0] == 0)
					{
						const IndexOptInfo *ix = (const IndexOptInfo *) io->p[1];

						in->indexoid = ix->indexoid;
						in->nkeys = ix->ncolumns;
						for (int i = 0; i < ix->ncolumns; i++)
							in->keys[i] = ix->indexkeys[i];
					}
					else if (io->i[0] == 1)
					{
						Relation	idx = (Relation) io->p[1];

						in->indexoid = RelationGetRelid(idx);
						in->nkeys = idx->rd_index->indnatts;
						memcpy(in->keys, idx->rd_index->indkey.values, in->nkeys * sizeof(AttrNumber));
					}
					else
					{
						in->indexoid = RelationGetRelid((Relation) io->p[1]);
						in->is_table = true;
						in->nkeys = RelationGetDescr((Relation) io->p[1])->natts;
					}
				}
				break;
			case 3:
				SIFT_OUT2(io->i, ((const Var *) io->p[0])->varattno, ((const Var *) io->p[0])->vartypmod);
				io->u[0] = sift_base_type(((const Var *) io->p[0])->vartype);
				break;
			case 4:
				io->b[0] = sift_agg_input_holds((const SiftAggInput *) io->p[0], (int) io->i[0], (SiftAggClass) io->u[0]);
				break;
			case 5:
				{
					MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);

					io->u[1] = (uint64) datumCopy((Datum) io->u[0], false, -1);
					MemoryContextSwitchTo(old);
				}
				break;
			case 6:
				if (!io->b[0])
				{
					Numeric		num = DatumGetNumeric((Datum) io->u[0]);

					io->b[0] = numeric_is_nan(num) || numeric_is_inf(num);
					if (!io->b[0])
						io->i[1] = DatumGetInt32(DirectFunctionCall1(numeric_scale, (Datum) io->u[0]));
				}
				else
				{
					bool		bad = false;

					io->i[2] = sift_numeric_int8(sift_numeric_mul(DatumGetNumeric((Datum) io->u[0]), int64_to_numeric(io->i[0]), &bad), &bad);
					io->b[1] = bad;
				}
				break;
			case 7:
				{
					text	   *t = DatumGetTextPP((Datum) io->u[0]);

					io->p[0] = VARDATA_ANY(t);
					io->u[1] = VARSIZE_ANY_EXHDR(t);
				}
				break;
			case 8:
				{
					const Param *p = (const Param *) io->p[0];
					Datum		val = (Datum) 0;
					bool		isnull = true;

					if (p->paramkind == PARAM_EXEC)
					{
						EState	   *es = (EState *) io->p[2];

						io->b[0] = true;
						if (es && es->es_param_exec_vals)
						{
							ParamExecData *prm = &es->es_param_exec_vals[p->paramid];

							if (prm->execPlan)
								ExecSetParamPlan(prm->execPlan, GetPerTupleExprContext(es));
							val = prm->value;
							isnull = prm->isnull;
						}
					}
					else if (p->paramkind == PARAM_EXTERN)
						io->b[0] = !io->p[1] || sift_agg_param_value((ParamListInfo) io->p[1], p, &val, &isnull);
					io->u[0] = (uint64) val;
					io->b[1] = isnull;
				}
				break;
			case 9:
				if (io->b[0])
				{
					pg_tz	   *tzp = sift_agg_resolve_tz((const char *) io->p[1]);

					io->b[1] = tzp != NULL;
					if (tzp)
					{
						io->b[2] = zone_is_utc(tzp);
						io->p[2] = io->b[2] ? NULL : zone_open((MemoryContext) io->p[0], tzp);
					}
				}
				else
					io->p[2] = zone_open((MemoryContext) io->p[0], session_timezone);
				break;
			case 10:
				{
					const Node *e = (const Node *) io->p[0];

					io->u[0] = sift_base_type(exprType(e));
					if (io->b[0] && IsA(e, FuncExpr))
					{
						const FuncExpr *f = (const FuncExpr *) e;
						const char *fn;

						if (list_length(f->args) == 1 && (f->funcid < FirstGenbkiObjectId || get_func_namespace(f->funcid) == PG_CATALOG_NAMESPACE) &&
							(fn = get_func_name(f->funcid)) && (!strcmp(fn, "timestamptz") || !strcmp(fn, "timestamp")) && exprType(linitial(f->args)) == DATEOID)
							io->p[1] = linitial(f->args);
					}
				}
				break;
			case 11:
				{
					const Node *e = (const Node *) io->p[0];

					while (IsA(e, RelabelType))
						e = (const Node *) ((const RelabelType *) e)->arg;
					io->b[0] = IsA(e, Const);
					if (io->b[0])
					{
						io->u[0] = (uint64) ((const Const *) e)->constvalue;
						io->b[1] = ((const Const *) e)->constisnull;
					}
				}
				break;
			case 12:
				io->p[1] = list_nth((const List *) io->p[0], (int) io->i[0]);
				break;
			case 13:
				{
					const CaseWhen *w = (const CaseWhen *) list_nth((const List *) io->p[0], (int) io->i[0]);

					SIFT_OUT2(io->p + 1, w->expr, w->result);
				}
				break;
			case 14:
				{
					const Const *arr = (const Const *) lsecond(((const ScalarArrayOpExpr *) io->p[0])->args);
					Datum	   *el = NULL;
					bool	   *nulls = NULL;
					int			n = 0;

					io->b[0] = arr->constisnull;
					io->u[0] = get_element_type(arr->consttype);
					if (!arr->constisnull)
					{
						ArrayType  *at = DatumGetArrayTypeP(arr->constvalue);

						if (ArrayGetNItems(ARR_NDIM(at), ARR_DIMS(at)) > io->i[0])
							io->b[1] = true;
						else
							sift_agg_array_elems(at, &el, &nulls, &n);
					}
					io->i[1] = n;
					SIFT_OUT2(io->p + 1, el, nulls);
				}
				break;
			case 15:
				{
					SiftAggVexpr *out = (SiftAggVexpr *) io->p[3];
					SiftAggInput *in = (SiftAggInput *) (uintptr_t) io->u[1];

					sift_agg_bounds_of((const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->nbounds, out->bound);
					if (out->nsets < SIFT_AGG_MAX_SETS && (sift_agg_or_ranges_of((MemoryContext) io->p[0], (const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->set[out->nsets]) ||
														   sift_agg_null_range_of((MemoryContext) io->p[0], (const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->set[out->nsets])))
						out->nsets++;
					if (out->ninsets < SIFT_AGG_MAX_INSETS && sift_agg_inset_of((MemoryContext) io->p[0], (const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->inset[out->ninsets]))
					{
						out->ninsets++;
						io->b[0] = true;
					}
				}
				break;
			case 16:
				{
					const Const *k = (const Const *) io->p[0];

					io->b[0] = k && IsA(k, Const) && !k->constisnull && k->consttype == TEXTOID;
					if (io->b[0])
						io->p[1] = TextDatumGetCString(k->constvalue);
				}
				break;
			case 17:
				{
					Oid			cid = (Oid) io->u[0];

					SIFT_OUT4(io->b, OidIsValid(cid) && sift_collate_is_c(cid), OidIsValid(cid) && sift_collation_deterministic(cid),
							  !OidIsValid(cid) || sift_ctype_is_c(cid), OidIsValid(cid) && sift_collation_ascii_lower(cid));
				}
				break;
			case 18:
				{
					MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);

					io->p[2] = cstring_to_text_with_len((const char *) io->p[1], (int) io->u[0]);
					io->i[0] = REG_ADVANCED | (io->b[1] ? REG_ICASE : 0);
					MemoryContextSwitchTo(old);
				}
				break;
			case 19:
				{
					const Node *e = (const Node *) io->p[0];

					if (io->i[0] == 0)
						io->u[0] = sift_base_type(exprType(e));
					else if (io->i[0] == 1)
					{
						while (e && IsA(e, RelabelType))
							e = (const Node *) ((const RelabelType *) e)->arg;
						if (e && IsA(e, Const) && !((const Const *) e)->constisnull && (sift_base_type(((const Const *) e)->consttype) == TEXTOID || sift_base_type(((const Const *) e)->consttype) == VARCHAROID))
						{
							text	   *t = DatumGetTextPP(((const Const *) e)->constvalue);

							io->b[0] = true;
							io->p[1] = VARDATA_ANY(t);
							io->u[0] = VARSIZE_ANY_EXHDR(t);
						}
					}
					else if (io->i[0] == 2)
					{
						io->u[0] = ((const FuncExpr *) e)->inputcollid;
						io->b[0] = ((const FuncExpr *) e)->funcvariadic;
					}
					else if (io->i[0] == 3)
						io->p[1] = (io->i[1] == 1 && IsA(linitial((const List *) e), ArrayExpr)) ? ((const ArrayExpr *) linitial((const List *) e))->elements : io->p[0];
					else if (io->i[0] == 4)
					{
						while (e && IsA(e, RelabelType))
							e = (const Node *) ((const RelabelType *) e)->arg;
						io->p[1] = unconstify(Node *, e);
						if (e && IsA(e, Const))
						{
							io->i[1] = ((const Const *) e)->constisnull ? 1 : 2;
							io->u[0] = ((const Const *) e)->consttype;
							if (io->i[1] == 2 && io->u[0] == UNKNOWNOID)
							{
								const char *cs = DatumGetCString(((const Const *) e)->constvalue);

								io->p[2] = unconstify(char *, cs);
								io->u[1] = (uint32) strlen(cs);
							}
						}
					}
				}
				break;
			case 20:
				io->i[0] = list_length((const List *) io->p[0]);
				break;
			case 21:
				sift_in_set_add_numeric((SiftInSet *) io->p[0], (Datum) io->u[0], (int) io->i[0]);
				break;
			case 22:
				{
					const SiftVexprIn vin = {.cols = (const SiftVec *) io->p[2], .masks = (const SiftVexprMaskIn *) io->p[3]};

					io->u[1] = sift_vexpr_filter((SiftVexprCtx *) io->p[0], (const SiftVexprProg *) io->p[1], &vin, (uint64 *) io->p[4], (uint16) io->u[0]);
				}
				break;
			case 23:
				{
					MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
					const SiftAggSpec *spec = (const SiftAggSpec *) io->p[1];
					TupleDesc	node_d = ((TupleTableSlot *) io->p[2])->tts_tupleDescriptor, d;
					ExprState **exprs = (ExprState **) io->p[3];
					int			ne = 0;

					for (int i = 0; i < spec->nord; i++)
						ne += (spec->ord_expr && list_nth(spec->ord_expr, i));
					d = CreateTemplateTupleDesc(node_d->natts + ne);
					for (int a = 0; a < node_d->natts; a++)
						TupleDescCopyEntry(d, a + 1, node_d, a + 1);
					for (int i = 0, a = node_d->natts; i < spec->nord; i++)
					{
						const Node *e = spec->ord_expr ? (const Node *) list_nth(spec->ord_expr, i) : NULL;

						exprs[i] = e ? ExecInitExpr((Expr *) e, NULL) : NULL;
						if (e)
						{
							TupleDescInitEntry(d, ++a, NULL, exprType(e), exprTypmod(e), 0);
							TupleDescInitEntryCollation(d, a, exprCollation(e));
						}
					}
					sift_tupdesc_finalize(d);
					SIFT_OUT2(io->p + 4, d, MakeSingleTupleTableSlot(d, &TTSOpsVirtual));
					SIFT_OUT2(io->u, SIFT_U64_PTR(MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple)), SIFT_U64_PTR(CreateStandaloneExprContext()));
					io->i[0] = node_d->natts;
					MemoryContextSwitchTo(old);
				}
				break;
			case 24:
				{
					MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
					TupleTableSlot *slot = (TupleTableSlot *) io->p[1], *in = (TupleTableSlot *) io->p[2];
					ExprContext *ec = (ExprContext *) io->p[3];
					ExprState **exprs = (ExprState **) io->p[4];
					const int	natts = (int) io->i[0], nord = (int) io->i[1];
					bool		got = io->b[0] ? sift_agg_group_next((SiftAggGroup *) io->p[5], slot->tts_values, slot->tts_isnull) : ((SiftAggGroupNext) (uintptr_t) io->u[0])(io->p[5], slot);

					io->b[1] = got;
					if (got)
					{
						ExecClearTuple(in);
						memcpy(in->tts_values, slot->tts_values, natts * sizeof(Datum));
						memcpy(in->tts_isnull, slot->tts_isnull, natts * sizeof(bool));
						memset(in->tts_isnull + natts, true, (in->tts_tupleDescriptor->natts - natts) * sizeof(bool));
						ExecStoreVirtualTuple(in);
						ec->ecxt_scantuple = in;
						for (int i = 0, a = natts; i < nord; i++)
							if (exprs[i])
							{
								in->tts_values[a] = ExecEvalExpr(exprs[i], ec, &in->tts_isnull[a]);
								a++;
							}
						ResetExprContext(ec);
					}
					MemoryContextSwitchTo(old);
				}
				break;
			case 25:
				{
					TupleTableSlot *out = (TupleTableSlot *) io->p[0], *slot = (TupleTableSlot *) io->p[1];

					slot_getsomeattrs(out, (int) io->i[0]);
					memcpy(slot->tts_values, out->tts_values, (int) io->i[0] * sizeof(Datum));
					memcpy(slot->tts_isnull, out->tts_isnull, (int) io->i[0] * sizeof(bool));
				}
				break;
			case 26:
				if (io->p[0])
					sift_agg_sweep_end((SiftAggSweep *) io->p[0]);
				ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p[1]);
				ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p[2]);
				FreeExprContext((ExprContext *) io->p[3], true);
				break;
			case 27:
				{
					const SiftAggScanSrc *src = (const SiftAggScanSrc *) io->p[0];
					HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(src->heap)), Int16GetDatum(src->index->rd_index->indkey.values[(int) io->i[0] - 1]), BoolGetDatum(false));

					io->f[0] = 0;
					io->b[0] = HeapTupleIsValid(tp);
					if (io->b[0])
					{
						AttStatsSlot mcv;

						io->f[1] = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
						io->u[0] = (uint64) src->heap->rd_rel->reltuples;
						if (get_attstatsslot(&mcv, tp, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS))
						{
							io->f[0] = mcv.nnumbers > 0 ? mcv.numbers[0] * src->heap->rd_rel->reltuples : 0;
							free_attstatsslot(&mcv);
						}
						ReleaseSysCache(tp);
					}
				}
				break;
			case 28:
				if (io->i[0] == 0)
				{
					io->b[0] = ((const SiftAggScanSrc *) io->p[0])->index != NULL;
					io->f[0] = (double) get_hash_memory_limit();
				}
				else if (io->i[0] == 1)
					io->p[1] = sift_agg_sweep_next((SiftAggSweep *) io->p[0]);
				else if (io->i[0] == 2)
				{
					sift_agg_sweep_done((SiftAggSweep *) io->p[0], (SiftAggGroup *) io->p[1]);
					io->u[0] = sift_agg_sweep_spills((SiftAggSweep *) io->p[0]);
				}
				else
				{
					SiftAggSweepLead *lead = (SiftAggSweepLead *) io->p[5];
					bool		rev = false;

					get_equality_op_for_ordering_op((Oid) io->u[0], &rev);
					lead->desc = rev;
					lead->nulls_first = io->b[0];
					io->p[0] = sift_agg_sweep_begin((const SiftAggSpec *) io->p[0], (const SiftAggScanSrc *) io->p[1], (Snapshot) io->p[2], (SiftAggScanStats *) io->p[3], (TupleDesc) io->p[4], lead);
				}
				break;
			case 29:
				SIFT_OUT3(io->b, ((const ExplainState *) io->p[0])->analyze, ((const ExplainState *) io->p[0])->format == EXPLAIN_FORMAT_TEXT, ((const ExplainState *) io->p[0])->verbose);
				break;
			case 30:
				{
					MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
					Datum		cp = datumCopy((Datum) io->u[0], false, -1);

					MemoryContextSwitchTo(old);
					io->b[0] = numeric_is_nan(DatumGetNumeric(cp));
					io->u[1] = (uint64) cp;
				}
				break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

