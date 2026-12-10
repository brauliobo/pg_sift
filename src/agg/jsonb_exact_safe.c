/*
 * agg/jsonb_exact_safe.c - expression safety walkers for exact/bounded JSONB union and CTE proofs.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/jsonb_check.h"
#include "agg/jsonb_exact_int.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/catalog.h"

static bool json_expr_safe_for_jsonb(const Node *e, const List *stack, int depth);

static bool
numeric_cast_arg_covered(Node *n, ExactQueryCx *cx)
{
	const Expr *arg;
	List	   *path = NIL;
	AttrNumber	att = 0;

	if (IsA(n, CoerceViaIO))
		arg = ((const CoerceViaIO *) n)->arg;
	else if (IsA(n, FuncExpr) && list_length(((const FuncExpr *) n)->args) == 1)
		arg = linitial(((const FuncExpr *) n)->args);
	else
		return false;
	while (arg != NULL && IsA(arg, RelabelType))
		arg = ((const RelabelType *) arg)->arg;
	if (arg == NULL || !IsA(arg, OpExpr))
		return false;
	{
		const OpExpr *op = (const OpExpr *) arg;
		const Oid	fid = get_opcode(op->opno);
		const Const *k;
		const Expr *doc;

		if ((fid != F_JSONB_OBJECT_FIELD_TEXT && fid != F_JSONB_EXTRACT_PATH_TEXT) || list_length(op->args) != 2)
			return false;
		doc = (const Expr *) linitial(op->args);
		k = (const Const *) lsecond(op->args);
		if (!IsA(k, Const) || k->constisnull || k->consttype != TEXTOID)
			return false;
		path = list_make1(makeString(TextDatumGetCString(k->constvalue)));
		if (!sift_exact_expr_traces_to_rel(doc, cx->stack, cx->target_relid, &att, &path))
			return false;
		return sift_exact_schema_covers_path(cx->ir, cx->ops, cx->cs, att, path, false);
	}
}

static const Node *
unwrap_nullif_denom(const Node *n)
{
	while (n != NULL)
	{
		if (IsA(n, RelabelType))
			n = (const Node *) ((const RelabelType *) n)->arg;
		else if (IsA(n, FuncExpr))
		{
			const FuncExpr *fe = (const FuncExpr *) n;

			if (list_length(fe->args) == 1 &&
				(fe->funcid == F_FLOAT8_INT2 || fe->funcid == F_FLOAT8_INT4 ||
				 fe->funcid == F_FLOAT8_INT8 || fe->funcid == F_FLOAT8_FLOAT4 ||
				 fe->funcid == F_FLOAT4_INT2 || fe->funcid == F_FLOAT4_INT4 ||
				 fe->funcid == F_FLOAT4_INT8))
				n = linitial(fe->args);
			else
				break;
		}
		else
			break;
	}
	return n;
}

static bool
is_zero_const(const Node *n)
{
	const Const *c;

	n = unwrap_nullif_denom(n);
	if (n == NULL || !IsA(n, Const))
		return false;
	c = (const Const *) n;
	if (c->constisnull)
		return false;
	if (c->consttype == INT2OID)
		return DatumGetInt16(c->constvalue) == 0;
	if (c->consttype == INT4OID)
		return DatumGetInt32(c->constvalue) == 0;
	if (c->consttype == INT8OID)
		return DatumGetInt64(c->constvalue) == 0;
	if (c->consttype == FLOAT4OID)
		return DatumGetFloat4(c->constvalue) == 0.0f;
	if (c->consttype == FLOAT8OID)
		return DatumGetFloat8(c->constvalue) == 0.0;
	return false;
}

static bool
is_count_derived_expr(const Node *e, const List *stack, int depth)
{
	while (e != NULL)
	{
		if (IsA(e, RelabelType))
			e = (const Node *) ((const RelabelType *) e)->arg;
		else if (IsA(e, FuncExpr) && list_length(((const FuncExpr *) e)->args) == 1 &&
				 (((const FuncExpr *) e)->funcid == F_INT8_INT4 ||
				  ((const FuncExpr *) e)->funcid == F_INT8_INT2 ||
				  ((const FuncExpr *) e)->funcid == F_INT4_INT2))
			e = linitial(((const FuncExpr *) e)->args);
		else
			break;
	}
	if (e == NULL || depth > 16)
		return false;
	if (IsA(e, Const))
	{
		const Const *c = (const Const *) e;

		if (c->constisnull)
			return true;
		if (c->consttype == INT2OID || c->consttype == INT4OID || c->consttype == INT8OID)
		{
			int64		v = c->consttype == INT2OID ? DatumGetInt16(c->constvalue) :
				c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);

			return v >= 0 && v <= 1000000;
		}
		return false;
	}
	if (IsA(e, CoalesceExpr))
	{
		foreach_ptr(Node, a, ((const CoalesceExpr *) e)->args)
			if (!is_count_derived_expr(a, stack, depth + 1))
				return false;
		return true;
	}
	if (IsA(e, Aggref))
	{
		const Aggref *a = (const Aggref *) e;

		return a->aggfnoid == F_COUNT_ || a->aggfnoid == F_COUNT_ANY;
	}
	if (IsA(e, Var))
	{
		const Var  *v = (const Var *) e;
		const Query *q;
		const RangeTblEntry *rte;
		const Query *sub = NULL;
		const TargetEntry *te;
		List	   *next_stack;
		bool		ok;
		int			pop;

		if ((int) v->varlevelsup >= list_length(stack) || v->varattno <= 0)
			return false;
		q = list_nth_node(Query, stack, v->varlevelsup);
		if (v->varno < 1 || v->varno > list_length(q->rtable))
			return false;
		rte = rt_fetch(v->varno, q->rtable);
		if (rte->rtekind == RTE_SUBQUERY)
			sub = rte->subquery;
		else if (rte->rtekind == RTE_JOIN && v->varattno <= list_length(rte->joinaliasvars))
		{
			List	   *join_stack = list_copy_tail(stack, v->varlevelsup);

			ok = is_count_derived_expr((const Node *) list_nth(rte->joinaliasvars, v->varattno - 1), join_stack, depth + 1);
			list_free(join_stack);
			return ok;
		}
		else if (rte->rtekind == RTE_CTE && !rte->self_reference &&
				 (int) (v->varlevelsup + rte->ctelevelsup) < list_length(stack))
		{
			const Query *owner = list_nth_node(Query, stack, v->varlevelsup + rte->ctelevelsup);

			foreach_node(CommonTableExpr, cte, owner->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
				{
					sub = castNode(Query, cte->ctequery);
					break;
				}
		}
		pop = (rte->rtekind == RTE_CTE ? (int) v->varlevelsup + (int) rte->ctelevelsup : (int) v->varlevelsup);
		if (sub == NULL || sub->setOperations != NULL)
			return false;
		te = get_tle_by_resno(sub->targetList, v->varattno);
		if (te == NULL || te->resjunk)
			return false;
		next_stack = lcons(unconstify(Query *, sub), list_copy_tail(stack, pop));
		ok = is_count_derived_expr((const Node *) te->expr, next_stack, depth + 1);
		list_free(next_stack);
		return ok;
	}
	return false;
}

static bool
bounded_float_op_oid(Oid fid, const List *args, const List *stack)
{
	switch (fid)
	{
		case F_FLOAT4PL: case F_FLOAT4MI: case F_FLOAT4MUL:
		case F_FLOAT8PL: case F_FLOAT8MI: case F_FLOAT8MUL:
		case F_FLOAT48PL: case F_FLOAT48MI: case F_FLOAT48MUL:
		case F_FLOAT84PL: case F_FLOAT84MI: case F_FLOAT84MUL:
		case F_FLOAT4_INT2: case F_FLOAT4_INT4: case F_FLOAT4_INT8:
		case F_FLOAT8_INT2: case F_FLOAT8_INT4: case F_FLOAT8_INT8:
		case F_FLOAT8_FLOAT4:
			return true;
		case F_JSONB_BUILD_OBJECT_ANY:
		case F_JSONB_BUILD_OBJECT_:
		{
			int			idx = 0;

			if (list_length(args) % 2 != 0)
				return false;
			foreach_ptr(Node, a, args)
			{
				const Oid	t = getBaseType(exprType(a));

				if (idx % 2 == 0)
				{
					const Const *k = (const Const *) a;

					if (!IsA(k, Const) || k->constisnull ||
						(t != TEXTOID && t != VARCHAROID && t != UNKNOWNOID &&
						 t != INT2OID && t != INT4OID && t != INT8OID && t != BOOLOID))
						return false;
				}
				else if (!agg_json_value_type_safe(t, true) &&
						 !(t == JSONOID && json_expr_safe_for_jsonb(a, stack, 0)))
					return false;
				idx++;
			}
			return true;
		}
		case F_INT8PL:
			return list_length(args) == 2 &&
				is_count_derived_expr(linitial(args), stack, 0) &&
				is_count_derived_expr(lsecond(args), stack, 0);
		case F_INT4_NUMERIC:
			if (list_length(args) == 1 && IsA(linitial(args), Aggref))
			{
				const Aggref *a = (const Aggref *) linitial(args);

				return a->aggfnoid == F_SUM_INT8 || a->aggfnoid == F_COUNT_ || a->aggfnoid == F_COUNT_ANY;
			}
			return false;
		case F_FLOAT4DIV: case F_FLOAT8DIV: case F_FLOAT48DIV: case F_FLOAT84DIV:
			if (list_length(args) == 2)
			{
				const Node *den = unwrap_nullif_denom(lsecond(args));

				if (IsA(den, Const))
				{
					const Const *d = (const Const *) den;

					if (d->constisnull)
						return true;
					if (d->consttype == FLOAT8OID && DatumGetFloat8(d->constvalue) == 0.0)
						return false;
					if (d->consttype == FLOAT4OID && DatumGetFloat4(d->constvalue) == 0.0f)
						return false;
					return true;
				}
				if (IsA(den, NullIfExpr) && list_length(((const NullIfExpr *) den)->args) == 2 &&
					is_zero_const(lsecond(((const NullIfExpr *) den)->args)))
					return true;
			}
			return false;
		default:
			return false;
	}
}

static Node *
make_dummy_param(const Node *a)
{
	Param	   *p = makeNode(Param);

	p->paramkind = PARAM_EXTERN;
	p->paramid = 1;
	p->paramtype = exprType(a);
	p->paramtypmod = exprTypmod(a);
	p->paramcollid = exprCollation(a);
	p->location = -1;
	return (Node *) p;
}

static bool
shallow_call_raises(Node *n)
{
	if (IsA(n, FuncExpr))
	{
		FuncExpr   *fe = copyObject((FuncExpr *) n);
		ListCell   *lc;

		foreach(lc, fe->args)
		{
			Node	   *a = (Node *) lfirst(lc);

			if (!IsA(a, Const))
				lfirst(lc) = make_dummy_param(a);
		}
		return agg_node_may_raise((Node *) fe);
	}
	if (IsA(n, OpExpr))
	{
		OpExpr	   *op = copyObject((OpExpr *) n);
		ListCell   *lc;

		foreach(lc, op->args)
		{
			Node	   *a = (Node *) lfirst(lc);

			if (!IsA(a, Const))
				lfirst(lc) = make_dummy_param(a);
		}
		return agg_node_may_raise((Node *) op);
	}
	return agg_node_raises_itself(n);
}

static bool
resolve_json_source_subquery(const Node *e, const List *stack, int depth, AttrNumber fieldnum, bool *ok_out)
{
	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	if (e == NULL || depth > 16)
		return false;
	if (IsA(e, Var))
	{
		const Var  *v = (const Var *) e;
		const Query *q;
		const RangeTblEntry *rte;
		const Query *sub = NULL;

		if ((int) v->varlevelsup >= list_length(stack))
			return false;
		q = list_nth_node(Query, stack, v->varlevelsup);
		if (v->varno < 1 || v->varno > list_length(q->rtable))
			return false;
		rte = rt_fetch(v->varno, q->rtable);
		if (v->varattno > 0)
		{
			const TargetEntry *te;
			List	   *next_stack;
			bool		found;
			int			pop = (int) v->varlevelsup;

			if (rte->rtekind == RTE_SUBQUERY)
				sub = rte->subquery;
			else if (rte->rtekind == RTE_CTE && !rte->self_reference &&
					 (int) (v->varlevelsup + rte->ctelevelsup) < list_length(stack))
			{
				const Query *owner = list_nth_node(Query, stack, v->varlevelsup + rte->ctelevelsup);

				pop = (int) v->varlevelsup + (int) rte->ctelevelsup;
				foreach_node(CommonTableExpr, cte, owner->cteList)
					if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
					{
						sub = castNode(Query, cte->ctequery);
						break;
					}
			}
			if (sub == NULL || sub->setOperations != NULL)
				return false;
			te = get_tle_by_resno(sub->targetList, v->varattno);
			if (te == NULL || te->resjunk)
				return false;
			next_stack = lcons(unconstify(Query *, sub), list_copy_tail(stack, pop));
			found = resolve_json_source_subquery((const Node *) te->expr, next_stack, depth + 1, fieldnum, ok_out);
			list_free(next_stack);
			return found;
		}
		if (v->varattno != 0 || fieldnum <= 0)
			return false;
		{
			int			pop = (int) v->varlevelsup;

			if (rte->rtekind == RTE_SUBQUERY)
				sub = rte->subquery;
			else if (rte->rtekind == RTE_CTE && !rte->self_reference &&
					 (int) (v->varlevelsup + rte->ctelevelsup) < list_length(stack))
			{
				const Query *owner = list_nth_node(Query, stack, v->varlevelsup + rte->ctelevelsup);

				pop = (int) v->varlevelsup + (int) rte->ctelevelsup;
				foreach_node(CommonTableExpr, cte, owner->cteList)
					if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
					{
						sub = castNode(Query, cte->ctequery);
						break;
					}
			}
			if (sub == NULL || sub->setOperations != NULL)
				return false;
			{
				const TargetEntry *te = get_tle_by_resno(sub->targetList, fieldnum);
				List	   *next_stack;

				if (te == NULL || te->resjunk)
					return false;
				next_stack = lcons(unconstify(Query *, sub), list_copy_tail(stack, pop));
				*ok_out = json_expr_safe_for_jsonb((const Node *) te->expr, next_stack, depth + 1);
				list_free(next_stack);
				return true;
			}
		}
	}
	return false;
}

static bool
json_expr_safe_for_jsonb(const Node *e, const List *stack, int depth)
{
	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	if (e == NULL || depth > 16)
		return false;
	if (IsA(e, Const))
		return true;
	if (IsA(e, CoalesceExpr))
	{
		foreach_ptr(Node, a, ((const CoalesceExpr *) e)->args)
			if (!json_expr_safe_for_jsonb(a, stack, depth + 1))
				return false;
		return true;
	}
	if (IsA(e, FieldSelect))
	{
		const FieldSelect *fs = (const FieldSelect *) e;
		bool		ok = false;

		return resolve_json_source_subquery((const Node *) fs->arg, stack, depth + 1, fs->fieldnum, &ok) && ok;
	}
	if (IsA(e, Var))
	{
		const Var  *v = (const Var *) e;
		const Query *q;
		const RangeTblEntry *rte;
		const Query *sub = NULL;
		const TargetEntry *te;
		List	   *next_stack = NIL;
		bool		ok;
		int			pop;

		if ((int) v->varlevelsup >= list_length(stack) || v->varattno <= 0)
			return false;
		q = list_nth_node(Query, stack, v->varlevelsup);
		if (v->varno < 1 || v->varno > list_length(q->rtable))
			return false;
		rte = rt_fetch(v->varno, q->rtable);
		pop = (int) v->varlevelsup;
		if (rte->rtekind == RTE_SUBQUERY)
			sub = rte->subquery;
		else if (rte->rtekind == RTE_CTE && !rte->self_reference &&
				 (int) (v->varlevelsup + rte->ctelevelsup) < list_length(stack))
		{
			const Query *owner = list_nth_node(Query, stack, v->varlevelsup + rte->ctelevelsup);

			pop = (int) v->varlevelsup + (int) rte->ctelevelsup;
			foreach_node(CommonTableExpr, cte, owner->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
				{
					sub = castNode(Query, cte->ctequery);
					break;
				}
		}
		if (sub == NULL || sub->setOperations != NULL)
			return false;
		te = get_tle_by_resno(sub->targetList, v->varattno);
		if (te == NULL || te->resjunk)
			return false;
		next_stack = lcons(unconstify(Query *, sub), list_copy_tail(stack, pop));
		ok = json_expr_safe_for_jsonb((const Node *) te->expr, next_stack, depth + 1);
		list_free(next_stack);
		return ok;
	}
	if (IsA(e, FuncExpr))
	{
		const FuncExpr *fe = (const FuncExpr *) e;
		int			idx = 0;

		if (fe->funcid != F_JSON_BUILD_OBJECT_ANY && fe->funcid != F_JSON_BUILD_OBJECT_ &&
			(!OidIsValid(sift_catalog()->json_build_object_func) ||
			 fe->funcid != sift_catalog()->json_build_object_func))
			return false;
		if (list_length(fe->args) % 2 != 0)
			return false;
		foreach_ptr(Node, a, fe->args)
		{
			const Oid	t = getBaseType(exprType(a));

			if (idx % 2 == 0)
			{
				const Const *k = (const Const *) a;

				if (!IsA(k, Const) || k->constisnull ||
					(t != INT2OID && t != INT4OID && t != INT8OID && t != FLOAT4OID && t != FLOAT8OID && t != BOOLOID &&
					 t != TEXTOID && t != VARCHAROID && t != UNKNOWNOID))
					return false;
			}
			else if (t != INT2OID && t != INT4OID && t != INT8OID && t != FLOAT4OID &&
					 t != FLOAT8OID && t != NUMERICOID && t != BOOLOID &&
					 (t != JSONOID || !json_expr_safe_for_jsonb(a, stack, depth + 1)))
				return false;
			idx++;
		}
		return true;
	}
	return false;
}

bool
sift_exact_expr_walker(Node *n, ExactQueryCx *cx)
{
	if (n == NULL || cx->bad)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;
		Query	   *q = linitial_node(Query, cx->stack);

		if (agg_aggref_raises(a) && !sift_cte_float_agg_ok(a, q, true))
			return (cx->bad = true), true;
		return expression_tree_walker(n, sift_exact_expr_walker, cx);
	}
	if ((IsA(n, CoerceViaIO) || IsA(n, FuncExpr)) &&
		(exprType(n) == FLOAT8OID || exprType(n) == FLOAT4OID || exprType(n) == NUMERICOID) &&
		agg_node_may_raise(n))
	{
		const Expr *arg = IsA(n, CoerceViaIO) ? ((const CoerceViaIO *) n)->arg :
			list_length(((const FuncExpr *) n)->args) == 1 ? linitial(((const FuncExpr *) n)->args) : NULL;
		const Oid	atyp = arg != NULL ? exprType((const Node *) arg) : InvalidOid;

		if (IsA(n, FuncExpr) && atyp != TEXTOID && atyp != JSONBOID && atyp != VARCHAROID)
			return expression_tree_walker(n, sift_exact_expr_walker, cx);
		if (numeric_cast_arg_covered(n, cx))
			return false;
		/* Cast over already-typed JSONB SRF column (e.g. (k.value #>> '{}')::float from jsonb_each): verify its source SRF is covered. */
		if (arg != NULL && IsA(arg, OpExpr) && get_opcode(((const OpExpr *) arg)->opno) == F_JSONB_EXTRACT_PATH_TEXT)
		{
			const OpExpr *op = (const OpExpr *) arg;

			if (list_length(op->args) == 2 && IsA(linitial(op->args), Var) && IsA(lsecond(op->args), Const))
			{
				const Var  *v = (const Var *) linitial(op->args);
				const Const *pconst = (const Const *) lsecond(op->args);

				if (!pconst->constisnull && pconst->consttype == TEXTARRAYOID &&
					ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(pconst->constvalue)),
								   ARR_DIMS(DatumGetArrayTypeP(pconst->constvalue))) == 0 &&
					(int) v->varlevelsup < list_length(cx->stack))
				{
					const Query *q = list_nth_node(Query, cx->stack, v->varlevelsup);

					if (v->varno >= 1 && v->varno <= list_length(q->rtable))
					{
						const RangeTblEntry *rte = rt_fetch(v->varno, q->rtable);

						if (rte->rtekind == RTE_FUNCTION && list_length(rte->functions) == 1)
						{
							const RangeTblFunction *rtf = linitial_node(RangeTblFunction, rte->functions);

							if (IsA(rtf->funcexpr, FuncExpr))
							{
								const FuncExpr *fe = (const FuncExpr *) rtf->funcexpr;
								List	   *srf_stack = v->varlevelsup > 0 ? list_copy_tail(cx->stack, v->varlevelsup) : cx->stack;
								List	   *path = NIL;
								AttrNumber	att = 0;
								bool		covered;

								covered = (fe->funcid == F_JSONB_EACH || fe->funcid == F_JSONB_EACH_TEXT) &&
									list_length(fe->args) == 1 &&
									sift_exact_expr_traces_to_rel(linitial(fe->args), srf_stack, cx->target_relid, &att, &path) &&
									sift_exact_schema_covers_path(cx->ir, cx->ops, cx->cs, att, path, true);
								if (srf_stack != cx->stack)
									list_free(srf_stack);
								list_free(path);
								if (covered)
									return false;
							}
						}
					}
				}
			}
		}
		return (cx->bad = true), true;
	}
	if (IsA(n, FuncExpr) || IsA(n, OpExpr))
	{
		Oid			fid = IsA(n, FuncExpr) ? ((const FuncExpr *) n)->funcid : get_opcode(((const OpExpr *) n)->opno);
		List	   *args = IsA(n, FuncExpr) ? ((const FuncExpr *) n)->args : ((const OpExpr *) n)->args;

		if (IsA(n, FuncExpr) &&
			(fid == F_JSONB_TO_RECORDSET || fid == F_JSONB_EACH ||
			 fid == F_JSONB_EACH_TEXT || fid == F_JSONB_ARRAY_ELEMENTS ||
			 fid == F_JSONB_ARRAY_ELEMENTS_TEXT))
		{
			List	   *path = NIL;
			AttrNumber	att = 0;

			if (list_length(args) != 1 ||
				!sift_exact_expr_traces_to_rel(linitial(args), cx->stack, cx->target_relid, &att, &path) ||
				!sift_exact_schema_covers_path(cx->ir, cx->ops, cx->cs, att, path, true))
				return (cx->bad = true), true;
			return false;
		}
		if (!(cx->allow_float_arith && bounded_float_op_oid(fid, args, cx->stack)) && shallow_call_raises(n))
			return (cx->bad = true), true;
		return expression_tree_walker(n, sift_exact_expr_walker, cx);
	}
	if (IsA(n, CoerceViaIO))
	{
		const CoerceViaIO *c = (const CoerceViaIO *) n;
		const Oid	atyp = exprType((const Node *) c->arg);

		if ((c->resulttype == JSONOID && atyp == JSONBOID) ||
			(c->resulttype == JSONBOID && atyp == JSONOID &&
			 json_expr_safe_for_jsonb((const Node *) c->arg, cx->stack, 0)))
			return expression_tree_walker(n, sift_exact_expr_walker, cx);
	}
	if (agg_node_raises_itself(n))
		return (cx->bad = true), true;
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;

		if (rte->rtekind == RTE_FUNCTION && list_length(rte->functions) == 1)
		{
			const RangeTblFunction *rtf = linitial_node(RangeTblFunction, rte->functions);

			if (IsA(rtf->funcexpr, FuncExpr))
			{
				const FuncExpr *fe = (const FuncExpr *) rtf->funcexpr;

				if (fe->funcid == F_JSONB_TO_RECORDSET || fe->funcid == F_JSONB_EACH ||
					fe->funcid == F_JSONB_EACH_TEXT || fe->funcid == F_JSONB_ARRAY_ELEMENTS ||
					fe->funcid == F_JSONB_ARRAY_ELEMENTS_TEXT)
				{
					List	   *path = NIL;
					AttrNumber	att = 0;

					if (list_length(fe->args) != 1 ||
						!sift_exact_expr_traces_to_rel(linitial(fe->args), cx->stack, cx->target_relid, &att, &path) ||
						!sift_exact_schema_covers_path(cx->ir, cx->ops, cx->cs, att, path, true))
						return (cx->bad = true), true;
					return false;
				}
			}
		}
		return false;
	}
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;

		cx->stack = lcons(q, cx->stack);
		(void) query_tree_walker(q, sift_exact_expr_walker, cx, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
		cx->stack = list_delete_first(cx->stack);
		return cx->bad;
	}
	return expression_tree_walker(n, sift_exact_expr_walker, cx);
}
