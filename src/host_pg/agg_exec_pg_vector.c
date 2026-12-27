/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/exec/int.h"
#include "agg/filter/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/gpu/scan.h"
#include "agg/order/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "core/bounds.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/ffi_pg.h"

extern SiftStatus sift_vx_inspect(const Node *node, int64 *kind, int64 *detail, int64 *att, uint64 *type,
								  uint64 *base, uint64 *result, uint64 *coll, uint64 *value, bool *flag,
								  bool *catalog, void **args, void **arg, void **fallback, void **name,
								  SiftErrBuf *err);
SiftStatus
sift_vx_inspect(const Node *node, int64 *kind, int64 *detail, int64 *att, uint64 *type, uint64 *base,
				uint64 *result, uint64 *coll, uint64 *value, bool *flag, bool *catalog, void **args,
				void **arg, void **fallback, void **name, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const Node *e = (const Node *)node;
		check_stack_depth();
		switch (nodeTag(e))
		{
		case T_RestrictInfo:
		{
			*kind = 1;
			*args = ((const RestrictInfo *)e)->clause;
		}
		break;
		case T_Var:
		{
			const Var *var = (const Var *)e;
			*kind = 2;
			*detail = var->vartypmod;
			*att = var->varattno;
			*type = var->vartype;
			*base = sift_base_type(var->vartype);
			*result = var->varno;
			*coll = var->varlevelsup;
		}
		break;
		case T_Const:
		{
			const Const *literal = (const Const *)e;
			*kind = 3;
			*detail = literal->consttypmod;
			*type = literal->consttype;
			*value = (uint64)literal->constvalue;
			*flag = literal->constisnull;
		}
		break;
		case T_Param:
		{
			const Param *param = (const Param *)e;
			*kind = 4;
			*detail = param->paramtypmod;
			*type = param->paramtype;
			*base = sift_base_type(param->paramtype);
		}
		break;
		case T_RelabelType:
		{
			const RelabelType *relabel = (const RelabelType *)e;
			*kind = 5;
			*type = sift_base_type(exprType(e));
			*base = sift_base_type(exprType((Node *)relabel->arg));
			*args = relabel->arg;
		}
		break;
		case T_CaseTestExpr:
			*kind = 6;
			break;
		case T_DistinctExpr:
		case T_OpExpr:
		{
			const OpExpr *oe = (const OpExpr *)e;
			{
				*kind = IsA(e, DistinctExpr) ? 8 : 7;
				*detail = list_length(oe->args);
				*name = sift_pg_catalog_opname(oe->opno, oe->opfuncid);
				*args = oe->args;
			}
			{
				*type = (*detail) >= 1 ? sift_base_type(exprType(linitial(oe->args))) : 0;
				*base = (*detail) >= 2 ? sift_base_type(exprType(lsecond(oe->args))) : 0;
				*result = sift_base_type(oe->opresulttype);
				*coll = oe->inputcollid;
			}
		}
		break;
		case T_ScalarArrayOpExpr:
		{
			const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *)e;
			const Oid eq = sa->useOr ? sa->opno : get_negator(sa->opno);
			const Node *arr = lsecond(sa->args);
			{
				*kind = 9;
				*name = get_opname(eq);
				*args = linitial(sa->args);
			}
			{
				*flag = sa->useOr;
				*catalog = IsA(arr, Const) && get_func_namespace(get_opcode(eq)) == PG_CATALOG_NAMESPACE;
			}
			{
				*type = sift_base_type(exprType(linitial(sa->args)));
				*base = IsA(arr, Const) ? sift_base_type(get_element_type(((const Const *)arr)->consttype))
										: InvalidOid;
			}
		}
		break;
		case T_FuncExpr:
		{
			const FuncExpr *f = (const FuncExpr *)e;
			{
				*kind = 10;
				*detail = list_length(f->args);
				*args = f->args;
				*result = sift_base_type(f->funcresulttype);
			}
			(*name) =
				(f->funcid >= FirstGenbkiObjectId && get_func_namespace(f->funcid) != PG_CATALOG_NAMESPACE)
					? NULL
					: get_func_name(f->funcid);
			if ((*detail) == 1)
			{
				*coll = exprType(linitial(f->args));
				*type = sift_base_type((Oid)(*coll));
			}
		}
		break;
		case T_BoolExpr:
		{
			const BoolExpr *boolean = (const BoolExpr *)e;
			*kind = 11;
			*args = boolean->args;
			*type = (uint32)boolean->boolop;
			*detail = list_length(boolean->args);
		}
		break;
		case T_NullTest:
		{
			const NullTest *test = castNode(NullTest, e);
			*kind = 12;
			*flag = test->argisrow;
			*catalog = test->nulltesttype == IS_NULL;
			*args = test->arg;
		}
		break;
		case T_CaseExpr:
		{
			const CaseExpr *expr = (const CaseExpr *)e;
			*kind = 13;
			*detail = list_length(expr->args);
			*args = expr->args;
			*arg = expr->arg;
			*fallback = expr->defresult;
		}
		break;
		case T_CoalesceExpr:
		{
			const CoalesceExpr *coalesce = (const CoalesceExpr *)e;
			*kind = 14;
			*detail = list_length(coalesce->args);
			*args = coalesce->args;
		}
		break;
		default:
			break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_index(SiftAggInput *in, const IndexOptInfo *ix);
SiftStatus
sift_vx_index(SiftAggInput *in, const IndexOptInfo *ix)
{
	in->indexoid = ix->indexoid;
	in->nkeys = ix->ncolumns;
	for (int i = 0; i < ix->ncolumns; i++)
		in->keys[i] = ix->indexkeys[i];
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_relation(SiftAggInput *in, Relation idx);
SiftStatus
sift_vx_relation(SiftAggInput *in, Relation idx)
{
	in->indexoid = RelationGetRelid(idx);
	in->nkeys = idx->rd_index->indnatts;
	memcpy(in->keys, idx->rd_index->indkey.values, in->nkeys * sizeof(AttrNumber));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_table(SiftAggInput *in, Relation rel);
SiftStatus
sift_vx_table(SiftAggInput *in, Relation rel)
{
	in->indexoid = RelationGetRelid(rel);
	in->is_table = true;
	in->nkeys = RelationGetDescr(rel)->natts;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_var(const Var *var, int64 *att, int64 *mod, uint64 *type, SiftErrBuf *err);
SiftStatus
sift_vx_var(const Var *var, int64 *att, int64 *mod, uint64 *type, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*att = var->varattno;
		*mod = var->vartypmod;
		*type = sift_base_type(var->vartype);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_holds(const SiftAggInput *in, int64 att, uint64 cls, bool *ok);
SiftStatus
sift_vx_holds(const SiftAggInput *in, int64 att, uint64 cls, bool *ok)
{
	*ok = sift_agg_input_holds(in, att, cls);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_copy(MemoryContext ctx, Datum value, Datum *result, SiftErrBuf *err);
SiftStatus
sift_vx_copy(MemoryContext ctx, Datum value, Datum *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo(ctx);
		*result = datumCopy(value, false, -1);
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_pattern(MemoryContext ctx, const char *data, uint64 len, bool icase, text **result,
								  int64 *flags, SiftErrBuf *err);
SiftStatus
sift_vx_pattern(MemoryContext ctx, const char *data, uint64 len, bool icase, text **result, int64 *flags,
				SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo(ctx);
		*result = cstring_to_text_with_len(data, len);
		*flags = REG_ADVANCED | (icase ? REG_ICASE : 0);
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_numeric_copy(MemoryContext ctx, Datum value, Datum *result, bool *nan,
									   SiftErrBuf *err);
SiftStatus
sift_vx_numeric_copy(MemoryContext ctx, Datum value, Datum *result, bool *nan, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo(ctx);
		*result = datumCopy(value, false, -1);
		*nan = numeric_is_nan(DatumGetNumeric(*result));
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_scale(Datum value, bool *special, int64 factor, int64 *scale, int64 *result,
								bool *failed, SiftErrBuf *err);
SiftStatus
sift_vx_scale(Datum value, bool *special, int64 factor, int64 *scale, int64 *result, bool *failed,
			  SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (!(*special))
		{
			Numeric num = DatumGetNumeric((Datum)value);
			(*special) = numeric_is_nan(num) || numeric_is_inf(num);
			if (!(*special))
				(*scale) = DatumGetInt32(DirectFunctionCall1(numeric_scale, (Datum)value));
		}
		else
		{
			bool bad = false;
			{
				(*result) = sift_numeric_int8(
					sift_numeric_mul(DatumGetNumeric((Datum)value), int64_to_numeric(factor), &bad), &bad);
				(*failed) = bad;
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_text(Datum value, char **data, uint64 *len, SiftErrBuf *err);
SiftStatus
sift_vx_text(Datum value, char **data, uint64 *len, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		text *t = DatumGetTextPP(value);
		*data = VARDATA_ANY(t);
		*len = VARSIZE_ANY_EXHDR(t);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_param(const Param *param, ParamListInfo params, EState *estate, bool *found,
								bool *null_out, Datum *value, SiftErrBuf *err);
SiftStatus
sift_vx_param(const Param *param, ParamListInfo params, EState *estate, bool *found, bool *null_out,
			  Datum *value, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const Param *p = (const Param *)param;
		Datum val = (Datum)0;
		bool isnull = true;
		if (p->paramkind == PARAM_EXEC)
		{
			EState *es = (EState *)estate;
			(*found) = true;
			if (es && es->es_param_exec_vals)
			{
				ParamExecData *prm = &es->es_param_exec_vals[p->paramid];
				if (prm->execPlan)
					ExecSetParamPlan(prm->execPlan, GetPerTupleExprContext(es));
				{
					val = prm->value;
					isnull = prm->isnull;
				}
			}
		}
		else if (p->paramkind == PARAM_EXTERN)
			(*found) = !params || sift_agg_param_value((ParamListInfo)params, p, &val, &isnull);
		{
			(*value) = (uint64)val;
			(*null_out) = isnull;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_zone(MemoryContext ctx, const char *name, bool named, bool *found, bool *utc,
							   void **zone, SiftErrBuf *err);
SiftStatus
sift_vx_zone(MemoryContext ctx, const char *name, bool named, bool *found, bool *utc, void **zone,
			 SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		pg_tz *tzp = named ? sift_agg_resolve_tz((const char *)name) : session_timezone;
		if (named)
		{
			(*found) = tzp != NULL;
			(*utc) = tzp != NULL && zone_is_utc(tzp);
		}
		if (tzp && (!named || !(*utc)))
			(*zone) = zone_open((MemoryContext)ctx, tzp);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_date(const Node *expr, bool unwrap, uint64 *type, void **arg, SiftErrBuf *err);
SiftStatus
sift_vx_date(const Node *expr, bool unwrap, uint64 *type, void **arg, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const Node *e = (const Node *)expr;
		(*type) = sift_base_type(exprType(e));
		if (unwrap && IsA(e, FuncExpr))
		{
			const FuncExpr *f = (const FuncExpr *)e;
			const char *fn;
			if (list_length(f->args) == 1 &&
				(f->funcid < FirstGenbkiObjectId || get_func_namespace(f->funcid) == PG_CATALOG_NAMESPACE) &&
				(fn = get_func_name(f->funcid)) && (!strcmp(fn, "timestamptz") || !strcmp(fn, "timestamp")) &&
				exprType(linitial(f->args)) == DATEOID)
				(*arg) = linitial(f->args);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_constant(const Node *expr, bool *found, Datum *value, bool *isnull);
SiftStatus
sift_vx_constant(const Node *expr, bool *found, Datum *value, bool *isnull)
{
	const Node *e = (const Node *)expr;
	while (IsA(e, RelabelType))
		e = (const Node *)((const RelabelType *)e)->arg;
	(*found) = IsA(e, Const);
	if ((*found))
	{
		(*value) = (uint64)((const Const *)e)->constvalue;
		(*isnull) = ((const Const *)e)->constisnull;
	}
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_nth(const List *list, int64 index, void **item);
SiftStatus
sift_vx_nth(const List *list, int64 index, void **item)
{
	*item = list_nth(list, index);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_when(const List *list, int64 index, Expr **expr, Expr **result);
SiftStatus
sift_vx_when(const List *list, int64 index, Expr **expr, Expr **result)
{
	const CaseWhen *arm = list_nth(list, index);
	*expr = arm->expr;
	*result = arm->result;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_array(const ScalarArrayOpExpr *expr, int64 limit, bool *isnull, uint64 *type,
								bool *large, int64 *count, Datum **values, bool **flags, SiftErrBuf *err);
SiftStatus
sift_vx_array(const ScalarArrayOpExpr *expr, int64 limit, bool *isnull, uint64 *type, bool *large,
			  int64 *count, Datum **values, bool **flags, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const Const *arr = (const Const *)lsecond(((const ScalarArrayOpExpr *)expr)->args);
		Datum *el = NULL;
		bool *nulls = NULL;
		int n = 0;
		{
			(*isnull) = arr->constisnull;
			(*type) = get_element_type(arr->consttype);
		}
		if (!arr->constisnull)
		{
			ArrayType *at = DatumGetArrayTypeP(arr->constvalue);
			if (ArrayGetNItems(ARR_NDIM(at), ARR_DIMS(at)) > limit)
				(*large) = true;
			else
				sift_agg_array_elems(at, &el, &nulls, &n);
		}
		{
			(*count) = n;
			(*values) = el;
			(*flags) = nulls;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_bounds(MemoryContext ctx, const Node *expr, ParamListInfo params,
								 SiftAggVexpr *result, uint64 rel, uint64 input, bool *added,
								 SiftErrBuf *err);
SiftStatus
sift_vx_bounds(MemoryContext ctx, const Node *expr, ParamListInfo params, SiftAggVexpr *result, uint64 rel,
			   uint64 input, bool *added, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftAggVexpr *out = (SiftAggVexpr *)result;
		SiftAggInput *in = (SiftAggInput *)(uintptr_t)input;
		sift_agg_bounds_of((const Node *)expr, (Index)rel, (ParamListInfo)params, in, &out->nbounds,
						   out->bound);
		if (out->nsets < SIFT_AGG_MAX_SETS &&
			(sift_agg_or_ranges_of((MemoryContext)ctx, (const Node *)expr, (Index)rel, (ParamListInfo)params,
								   in, &out->set[out->nsets]) ||
			 sift_agg_null_range_of((MemoryContext)ctx, (const Node *)expr, (Index)rel, (ParamListInfo)params,
									in, &out->set[out->nsets])))
			out->nsets++;
		if (out->ninsets < SIFT_AGG_MAX_INSETS &&
			sift_agg_inset_of((MemoryContext)ctx, (const Node *)expr, (Index)rel, (ParamListInfo)params, in,
							  &out->inset[out->ninsets]))
		{
			out->ninsets++;
			(*added) = true;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_cstring(const Node *expr, bool *ok, char **result, SiftErrBuf *err);
SiftStatus
sift_vx_cstring(const Node *expr, bool *ok, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*ok = expr && IsA(expr, Const) && !((const Const *)expr)->constisnull &&
			  ((const Const *)expr)->consttype == TEXTOID;
		if (*ok)
			*result = TextDatumGetCString(((const Const *)expr)->constvalue);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_collation(uint64 oid, bool *binary, bool *deterministic, bool *ctype, bool *ascii,
									SiftErrBuf *err);
SiftStatus
sift_vx_collation(uint64 oid, bool *binary, bool *deterministic, bool *ctype, bool *ascii, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*binary = oid && sift_collate_is_c(oid);
		*deterministic = oid && sift_collation_deterministic(oid);
		*ctype = !oid || sift_ctype_is_c(oid);
		*ascii = oid && sift_collation_ascii_lower(oid);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_type(const Node *e, uint64 *type, SiftErrBuf *err);
SiftStatus
sift_vx_type(const Node *e, uint64 *type, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*type = sift_base_type(exprType(e));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_function(const FuncExpr *f, uint64 *coll, bool *variadic);
SiftStatus
sift_vx_function(const FuncExpr *f, uint64 *coll, bool *variadic)
{
	*coll = f->inputcollid;
	*variadic = f->funcvariadic;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_elements(List *list, int64 count, List **items);
SiftStatus
sift_vx_elements(List *list, int64 count, List **items)
{
	*items = count == 1 && IsA(linitial(list), ArrayExpr) ? ((ArrayExpr *)linitial(list))->elements : list;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_literal(const Node *expr, int64 mode, int64 *kind, uint64 *type, uint64 *len,
								  bool *found, void **arg, void **value, SiftErrBuf *err);
SiftStatus
sift_vx_literal(const Node *expr, int64 mode, int64 *kind, uint64 *type, uint64 *len, bool *found, void **arg,
				void **value, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const Node *e = (const Node *)expr;
		if (mode == 1 || mode == 4)
		{
			while (e && IsA(e, RelabelType))
				e = (const Node *)((const RelabelType *)e)->arg;
			if (mode == 1 && e && IsA(e, Const) && !((const Const *)e)->constisnull &&
				(sift_base_type(((const Const *)e)->consttype) == TEXTOID ||
				 sift_base_type(((const Const *)e)->consttype) == VARCHAROID))
			{
				text *t = DatumGetTextPP(((const Const *)e)->constvalue);
				{
					(*found) = true;
					(*arg) = VARDATA_ANY(t);
					(*type) = VARSIZE_ANY_EXHDR(t);
				}
			}
			else if (mode == 4)
			{
				(*arg) = unconstify(Node *, e);
				if (e && IsA(e, Const))
				{
					{
						(*kind) = ((const Const *)e)->constisnull ? 1 : 2;
						(*type) = ((const Const *)e)->consttype;
					}
					if ((*kind) == 2 && (*type) == UNKNOWNOID)
					{
						(*value) = DatumGetCString(((const Const *)e)->constvalue);
						(*len) = (uint32)strlen((const char *)(*value));
					}
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_length(const List *list, int64 *count);
SiftStatus
sift_vx_length(const List *list, int64 *count)
{
	*count = list_length(list);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_add(SiftInSet *set, Datum value, int64 scale, SiftErrBuf *err);
SiftStatus
sift_vx_add(SiftInSet *set, Datum value, int64 scale, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_in_set_add_numeric(set, value, scale);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_filter(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVec *cols,
								 const SiftVexprMaskIn *masks, uint64 *mask, uint64 count, uint64 *result,
								 SiftErrBuf *err);
SiftStatus
sift_vx_filter(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVec *cols,
			   const SiftVexprMaskIn *masks, uint64 *mask, uint64 count, uint64 *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const SiftVexprIn in = {.cols = cols, .masks = masks};
		*result = sift_vexpr_filter(ctx, prog, &in, mask, count);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_order(MemoryContext ctx, const SiftAggSpec *plan, TupleTableSlot *slot,
								ExprState **states, TupleDesc *desc, TupleTableSlot **input, uint64 *minimal,
								uint64 *context, int64 *count, SiftErrBuf *err);
SiftStatus
sift_vx_order(MemoryContext ctx, const SiftAggSpec *plan, TupleTableSlot *slot, ExprState **states,
			  TupleDesc *desc, TupleTableSlot **input, uint64 *minimal, uint64 *context, int64 *count,
			  SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo((MemoryContext)ctx);
		const SiftAggSpec *spec = (const SiftAggSpec *)plan;
		TupleDesc node_d = ((TupleTableSlot *)slot)->tts_tupleDescriptor, d;
		ExprState **exprs = (ExprState **)states;
		int ne = 0;
		for (int i = 0; i < spec->nord; i++)
			ne += (spec->ord_expr && list_nth(spec->ord_expr, i));
		d = CreateTemplateTupleDesc(node_d->natts + ne);
		for (int a = 0; a < node_d->natts; a++)
			TupleDescCopyEntry(d, a + 1, node_d, a + 1);
		for (int i = 0, a = node_d->natts; i < spec->nord; i++)
		{
			const Node *e = spec->ord_expr ? (const Node *)list_nth(spec->ord_expr, i) : NULL;
			exprs[i] = e ? ExecInitExpr((Expr *)e, NULL) : NULL;
			if (e)
			{
				TupleDescInitEntry(d, ++a, NULL, exprType(e), exprTypmod(e), 0);
				TupleDescInitEntryCollation(d, a, exprCollation(e));
			}
		}
		{
			sift_tupdesc_finalize(d);
			(*desc) = d;
			(*input) = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
			(*minimal) = SIFT_U64_PTR(MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple));
			(*context) = SIFT_U64_PTR(CreateStandaloneExprContext());
			(*count) = node_d->natts;
			MemoryContextSwitchTo(old);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_step(MemoryContext ctx, TupleTableSlot *src, TupleTableSlot *dest,
							   ExprContext *context, ExprState **states, void *group, int64 attrs,
							   int64 orders, bool grouped, uint64 next, bool *result, SiftErrBuf *err);
SiftStatus
sift_vx_step(MemoryContext ctx, TupleTableSlot *src, TupleTableSlot *dest, ExprContext *context,
			 ExprState **states, void *group, int64 attrs, int64 orders, bool grouped, uint64 next,
			 bool *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo((MemoryContext)ctx);
		TupleTableSlot *slot = (TupleTableSlot *)src, *in = (TupleTableSlot *)dest;
		ExprContext *ec = (ExprContext *)context;
		ExprState **exprs = (ExprState **)states;
		const int natts = (int)attrs, nord = (int)orders;
		bool got = grouped ? sift_agg_group_next((SiftAggGroup *)group, slot->tts_values, slot->tts_isnull)
						   : ((SiftAggGroupNext)(uintptr_t)next)(group, slot);
		(*result) = got;
		if (got)
		{
			{
				ExecClearTuple(in);
				memcpy(in->tts_values, slot->tts_values, natts * sizeof(Datum));
				memcpy(in->tts_isnull, slot->tts_isnull, natts * sizeof(bool));
				memset(in->tts_isnull + natts, true, (in->tts_tupleDescriptor->natts - natts) * sizeof(bool));
				ExecStoreVirtualTuple(in);
				ec->ecxt_scantuple = in;
			}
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
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_slot(TupleTableSlot *src, TupleTableSlot *dest, int64 count, SiftErrBuf *err);
SiftStatus
sift_vx_slot(TupleTableSlot *src, TupleTableSlot *dest, int64 count, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		slot_getsomeattrs(src, count);
		memcpy(dest->tts_values, src->tts_values, count * sizeof(Datum));
		memcpy(dest->tts_isnull, src->tts_isnull, count * sizeof(bool));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_end(SiftAggSweep *sweep, TupleTableSlot *input, TupleTableSlot *output,
							  ExprContext *ctx, SiftErrBuf *err);
SiftStatus
sift_vx_end(SiftAggSweep *sweep, TupleTableSlot *input, TupleTableSlot *output, ExprContext *ctx,
			SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (sweep)
			sift_agg_sweep_end(sweep);
		ExecDropSingleTupleTableSlot(input);
		ExecDropSingleTupleTableSlot(output);
		FreeExprContext(ctx, true);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_spread(const SiftAggScanSrc *scan, int64 att, double *freq, double *distinct,
								 bool *found, uint64 *rows, SiftErrBuf *err);
SiftStatus
sift_vx_spread(const SiftAggScanSrc *scan, int64 att, double *freq, double *distinct, bool *found,
			   uint64 *rows, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const SiftAggScanSrc *src = (const SiftAggScanSrc *)scan;
		HeapTuple tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(src->heap)),
									   Int16GetDatum(src->index->rd_index->indkey.values[(int)att - 1]),
									   BoolGetDatum(false));
		{
			(*freq) = 0;
			(*found) = HeapTupleIsValid(tp);
		}
		if ((*found))
		{
			AttStatsSlot mcv;
			{
				(*distinct) = ((Form_pg_statistic)GETSTRUCT(tp))->stadistinct;
				(*rows) = (uint64)src->heap->rd_rel->reltuples;
			}
			if (get_attstatsslot(&mcv, tp, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS))
			{
				(*freq) = mcv.nnumbers > 0 ? mcv.numbers[0] * src->heap->rd_rel->reltuples : 0;
				free_attstatsslot(&mcv);
			}
			ReleaseSysCache(tp);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_meta(const SiftAggScanSrc *src, bool *indexed, double *limit);
SiftStatus
sift_vx_meta(const SiftAggScanSrc *src, bool *indexed, double *limit)
{
	*indexed = src->index != NULL;
	*limit = get_hash_memory_limit();
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_vx_next(SiftAggSweep *sweep, SiftAggGroup **result, SiftErrBuf *err);
SiftStatus
sift_vx_next(SiftAggSweep *sweep, SiftAggGroup **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = sift_agg_sweep_next(sweep);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_done(SiftAggSweep *sweep, SiftAggGroup *group, uint64 *spills, SiftErrBuf *err);
SiftStatus
sift_vx_done(SiftAggSweep *sweep, SiftAggGroup *group, uint64 *spills, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_agg_sweep_done(sweep, group);
		*spills = sift_agg_sweep_spills(sweep);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_begin(void **handle, const SiftAggScanSrc *src, Snapshot snapshot,
								SiftAggScanStats *stats, TupleDesc desc, SiftAggSweepLead *key, uint64 oid,
								bool first, SiftErrBuf *err);
SiftStatus
sift_vx_begin(void **handle, const SiftAggScanSrc *src, Snapshot snapshot, SiftAggScanStats *stats,
			  TupleDesc desc, SiftAggSweepLead *key, uint64 oid, bool first, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftAggSweepLead *lead = (SiftAggSweepLead *)key;
		bool rev = false;
		{
			get_equality_op_for_ordering_op((Oid)oid, &rev);
			lead->desc = rev;
			lead->nulls_first = first;
		}
		(*handle) =
			sift_agg_sweep_begin((const SiftAggSpec *)(*handle), (const SiftAggScanSrc *)src,
								 (Snapshot)snapshot, (SiftAggScanStats *)stats, (TupleDesc)desc, lead);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_vx_explain(const ExplainState *es, bool *analyze, bool *text_format, bool *verbose);
SiftStatus
sift_vx_explain(const ExplainState *es, bool *analyze, bool *text_format, bool *verbose)
{
	*analyze = es->analyze;
	*text_format = es->format == EXPLAIN_FORMAT_TEXT;
	*verbose = es->verbose;
	return SIFT_STATUS_OK;
}
