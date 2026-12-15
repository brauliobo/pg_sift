/*
 * agg/plan/date_shift.c - injective date-shift recognition for union collapse and post-reduction placement (agg/plan/date_shift.h).
 */
#include "postgres.h"

#include "catalog/namespace.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"

#include "agg/int_bounds.h"
#include "agg/plan/date_shift.h"
#include "agg/win/datebin.h"

static const Expr *
strip_same_relabel(const Expr *e)
{
	while (e != NULL && IsA(e, RelabelType))
	{
		const RelabelType *r = (const RelabelType *) e;

		if (r->resulttype != exprType((const Node *) r->arg) ||
			r->resulttypmod != exprTypmod((const Node *) r->arg))
			break;
		e = r->arg;
	}
	return e;
}

static Oid
op_funcid(const OpExpr *op)
{
	return OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
}

static bool
pure_day_interval_const(const Node *n, int32 *days_out)
{
	const Const *c = (n != NULL && IsA(n, Const)) ? (const Const *) n : NULL;
	const Interval *iv;

	if (c == NULL || c->constisnull || c->consttype != INTERVALOID)
		return false;
	iv = DatumGetIntervalP(c->constvalue);
	if (INTERVAL_NOT_FINITE(iv) || iv->month != 0 || iv->time != 0)
		return false;
	*days_out = iv->day;
	return true;
}

static bool
split_date_op(const OpExpr *op, Oid fn_add, Oid fn_sub, Oid fn_rev,
			  Node **base_out, Node **delta_out, bool *neg_out)
{
	Oid			fn;

	if (list_length(op->args) != 2)
		return false;
	fn = op_funcid(op);
	if (fn == fn_add || fn == fn_sub)
	{
		*base_out = linitial(op->args);
		*delta_out = lsecond(op->args);
		*neg_out = (fn == fn_sub);
	}
	else if (fn == fn_rev)
	{
		*delta_out = linitial(op->args);
		*base_out = lsecond(op->args);
		*neg_out = false;
	}
	else
		return false;
	return exprType(*base_out) == DATEOID;
}

bool
sift_agg_union_date_shift_day(const Expr *expr, Expr **base_out, int32 *days_out)
{
	const Expr *e = strip_same_relabel(expr);
	Node	   *base = NULL,
			   *delta = NULL;
	bool		neg = false;
	int32		d;

	if (e == NULL || exprType((const Node *) e) != DATEOID)
		return false;
	if (IsA(e, OpExpr))
	{
		const Const *k;

		if (!split_date_op((const OpExpr *) e, F_DATE_PLI, F_DATE_MII, F_INTEGER_PL_DATE, &base, &delta, &neg) ||
			!IsA(delta, Const))
			return false;
		k = (const Const *) delta;
		if (k->constisnull || k->consttype != INT4OID)
			return false;
		d = DatumGetInt32(k->constvalue);
	}
	else if (IsA(e, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) e;

		if (f->funcid != F_DATE_TIMESTAMP || list_length(f->args) != 1 || !IsA(linitial(f->args), OpExpr) ||
			!split_date_op(linitial_node(OpExpr, f->args), F_DATE_PL_INTERVAL, F_DATE_MI_INTERVAL, F_INTERVAL_PL_DATE,
						   &base, &delta, &neg) ||
			!pure_day_interval_const(delta, &d))
			return false;
	}
	else
		return false;
	if (neg && d == PG_INT32_MIN)
		return false;
	*base_out = (Expr *) base;
	*days_out = neg ? -d : d;
	return true;
}

Expr *
sift_agg_make_date_pli(Expr *base, Expr *shift)
{
	Oid			opno = OpernameGetOprid(list_make1(makeString("+")), DATEOID, INT4OID);
	OpExpr	   *op = (OpExpr *) make_opclause(opno, DATEOID, false, base, shift, InvalidOid, InvalidOid);

	op->opfuncid = get_opcode(opno);
	return (Expr *) op;
}

bool
sift_agg_union_day_shifts(Expr **exprs, int narms, Expr **shifts, Expr **base_out)
{
	Expr	   *base = NULL;
	int32		days = 0;

	for (int i = 0; i < narms && base == NULL; i++)
		if (!sift_agg_union_date_shift_day(exprs[i], &base, &days))
			base = NULL;
	if (base == NULL)
		return false;
	for (int i = 0; i < narms; i++)
	{
		Expr	   *arm_base = NULL;
		int32		arm_days = 0;

		if (equal(exprs[i], base))
			arm_days = 0;
		else if (!sift_agg_union_date_shift_day(exprs[i], &arm_base, &arm_days) || !equal(arm_base, base))
			return false;
		shifts[i] = (Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(arm_days), false, true);
	}
	*base_out = base;
	return true;
}

static bool
const_not_distinct(const Const *a, const Const *b)
{
	if (a->constisnull || b->constisnull)
		return a->constisnull == b->constisnull;
	if (a->consttype != b->consttype)
		return false;
	return datumIsEqual(a->constvalue, b->constvalue, a->constbyval, a->constlen);
}

/*
 * Check that a VALUES column `shift_var` has only non-null INT4 Const entries and is functionally
 * determined by the other columns of the same RTE_VALUES that appear in `group_exprs`.
 */
static bool
values_shift_fd_ok(const PlannerInfo *root, const Var *shift_var, const List *group_exprs, int64 *max_days)
{
	const RangeTblEntry *rte;
	List	   *key_atts = NIL;
	int			nrows;
	const Const *shifts[256];

	if (shift_var->varlevelsup != 0 || shift_var->vartype != INT4OID ||
		shift_var->varno < 1 || shift_var->varno > list_length(root->parse->rtable))
		return false;
	rte = rt_fetch(shift_var->varno, root->parse->rtable);
	if (rte->rtekind != RTE_VALUES || rte->values_lists == NIL)
		return false;
	nrows = list_length(rte->values_lists);
	if (nrows > (int) lengthof(shifts))
		return false;
	*max_days = 0;
	for (int r = 0; r < nrows; r++)
	{
		const List *row = list_nth_node(List, rte->values_lists, r);
		const Node *val;
		int64		abs_d;

		if (shift_var->varattno < 1 || shift_var->varattno > list_length(row))
			return false;
		val = list_nth(row, shift_var->varattno - 1);
		if (!IsA(val, Const))
			return false;
		shifts[r] = (const Const *) val;
		if (shifts[r]->constisnull || shifts[r]->consttype != INT4OID)
			return false;
		abs_d = llabs((int64) DatumGetInt32(shifts[r]->constvalue));
		if (abs_d > *max_days)
			*max_days = abs_d;
	}
	foreach_ptr(Expr, g, group_exprs)
	{
		const Expr *ge = strip_same_relabel(g);

		if (IsA(ge, Var))
		{
			const Var  *gv = (const Var *) ge;

			if (gv->varlevelsup == 0 && gv->varno == shift_var->varno && gv->varattno >= 1)
				key_atts = list_append_unique_int(key_atts, gv->varattno);
		}
	}
	for (int r1 = 0; r1 < nrows; r1++)
	{
		const List *row1 = list_nth_node(List, rte->values_lists, r1);

		for (int r2 = r1 + 1; r2 < nrows; r2++)
		{
			const List *row2 = list_nth_node(List, rte->values_lists, r2);
			bool		distinguished = false;

			if (const_not_distinct(shifts[r1], shifts[r2]))
				continue;
			foreach_int(att, key_atts)
			{
				const Node *v1,
						   *v2;

				if (att > list_length(row1) || att > list_length(row2))
					continue;
				v1 = list_nth(row1, att - 1);
				v2 = list_nth(row2, att - 1);
				if (IsA(v1, Const) && IsA(v2, Const) && !const_not_distinct((const Const *) v1, (const Const *) v2))
				{
					distinguished = true;
					break;
				}
			}
			if (!distinguished)
				return false;
		}
	}
	return true;
}

static bool
date_in_range_or(Node *base, int32 lo, int32 hi, Node *qual, List *rtable)
{
	if (qual == NULL)
		return false;
	if (agg_date_in_range(base, lo, hi, false, qual, rtable))
		return true;
	if (IsA(qual, List))
	{
		foreach_ptr(Node, item, (List *) qual)
			if (date_in_range_or(base, lo, hi, item, rtable))
				return true;
		return false;
	}
	if (is_orclause(qual))
	{
		const BoolExpr *bo = (const BoolExpr *) qual;

		if (bo->args == NIL)
			return false;
		foreach_ptr(Node, arg, bo->args)
			if (!date_in_range_or(base, lo, hi, arg, rtable))
				return false;
		return true;
	}
	return false;
}

static bool
date_shift_safe_to_place(const AggPlan *p, const Expr *out, Expr *base, int64 max_days)
{
	const int64 lo = (int64) SIFT_DATEBIN_MONTH_DAY_MIN + max_days + 2;
	const int64 hi = (int64) SIFT_DATEBIN_MONTH_DAY_MAX - max_days - 2;
	const Query *q = p->root->parse;

	if (lo <= hi)
	{
		List	   *quals = NIL;

		if (q->jointree != NULL && q->jointree->quals != NULL)
			quals = agg_append_and_quals(quals, q->jointree->quals);
		if (p->rel != NULL)
			foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
				quals = agg_append_and_quals(quals, (Node *) ri->clause);
		if (quals != NIL && date_in_range_or((Node *) base, (int32) lo, (int32) hi, (Node *) quals, q->rtable))
			return true;
	}
	if (p->root->parent_root == NULL && q->havingQual == NULL &&
		q->limitCount == NULL && q->limitOffset == NULL &&
		p->out != NULL && p->out->reltarget != NULL &&
		list_member(p->out->reltarget->exprs, out))
		return true;
	return false;
}

static bool
injective_date_shift(const AggPlan *p, const Expr *out, const List *group_exprs,
					 Expr **base_out, Expr **shift_out)
{
	const Expr *e = strip_same_relabel(out);
	Expr	   *base = NULL;
	Expr	   *shift_var = NULL;
	int64		max_days = 0;

	if (p->root->parse->groupingSets != NIL || e == NULL)
		return false;
	if (IsA(e, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) e;
		Oid			fn;
		Node	   *rhs = NULL;

		if (list_length(op->args) != 2)
			return false;
		fn = op_funcid(op);
		if (fn == F_DATE_PLI || fn == F_DATE_MII)
		{
			base = linitial(op->args);
			rhs = lsecond(op->args);
		}
		else if (fn == F_INTEGER_PL_DATE)
		{
			rhs = linitial(op->args);
			base = lsecond(op->args);
		}
		else if (fn == F_DATE_PL_INTERVAL || fn == F_DATE_MI_INTERVAL || fn == F_INTERVAL_PL_DATE)
		{
			const Node *ivn = (fn == F_INTERVAL_PL_DATE) ? linitial(op->args) : lsecond(op->args);
			const Const *c;
			const Interval *iv;

			base = (fn == F_INTERVAL_PL_DATE) ? lsecond(op->args) : linitial(op->args);
			if (!IsA(ivn, Const))
				return false;
			c = (const Const *) ivn;
			if (c->constisnull || c->consttype != INTERVALOID)
				return false;
			iv = DatumGetIntervalP(c->constvalue);
			/* Only month == 0 is injective on DATE; month/year shifts clamp month-ends and Feb 29. */
			if (INTERVAL_NOT_FINITE(iv) || iv->month != 0)
				return false;
			max_days = llabs((int64) iv->day) + llabs(iv->time / USECS_PER_DAY) + 2;
		}
		else
			return false;

		if (rhs != NULL)
		{
			if (IsA(rhs, Const))
			{
				const Const *k = (const Const *) rhs;

				if (k->constisnull || k->consttype != INT4OID)
					return false;
				max_days = llabs((int64) DatumGetInt32(k->constvalue));
			}
			else if (IsA(rhs, Var))
			{
				if (!values_shift_fd_ok(p->root, (const Var *) rhs, group_exprs, &max_days))
					return false;
				shift_var = (Expr *) rhs;
			}
			else
				return false;
		}
	}
	else if (IsA(e, FuncExpr))
	{
		int32		days = 0;

		if (!sift_agg_union_date_shift_day(e, &base, &days))
			return false;
		max_days = llabs((int64) days);
	}
	else
		return false;

	if (base == NULL || !IsA(base, Var) || ((const Var *) base)->varlevelsup != 0 ||
		exprType((const Node *) base) != DATEOID)
		return false;
	if (!date_shift_safe_to_place(p, out, base, max_days))
		return false;
	*base_out = base;
	*shift_out = shift_var;
	return true;
}

bool
sift_agg_place_date_shift_key(AggPlan *p, Expr *out, const List *group_exprs,
							  bool (*has_var)(const AggPlan *, const Expr *),
							  void (*add_var)(AggPlan *, Expr *))
{
	Expr	   *base = NULL,
			   *shift = NULL;
	SiftAggCol	bc,
				sc;
	int			need = 0;

	if (!injective_date_shift(p, out, group_exprs, &base, &shift) ||
		!sift_agg_read_of(p, base, false, &bc) || bc.derive != 0 || bc.typid != DATEOID)
		return false;
	need += !has_var(p, base);
	if (shift != NULL)
	{
		if (!sift_agg_read_of(p, shift, false, &sc) || sc.derive != 0 || sc.src != SAGG_SRC_DIM)
			return false;
		need += !has_var(p, shift);
	}
	if (p->spec.nkeys + need > SIFT_AGG_MAX_KEYS)
		return false;
	if (!has_var(p, base))
	{
		p->spec.key[p->spec.nkeys++] = bc;
		add_var(p, base);
	}
	if (shift != NULL && !has_var(p, shift))
	{
		p->spec.key[p->spec.nkeys++] = sc;
		add_var(p, shift);
	}
	return true;
}
