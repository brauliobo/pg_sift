/*
 * agg/scope/periods_case.c - CASE WHEN / CoerceViaIO(CaseExpr) / companion JSONBOID
 * period label matching, span normalization/refinement, and constant evaluation.
 */
/* check-memory: allow-allocs the periods of one statement, at most SCOPE_PERIODS_MAX */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/stratnum.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"

#include "agg/expr/pg.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/periods_int.h"
#include "core/limits.h"
#include "core/opclass.h"

bool
sift_agg_scope_period_label_type_ok(Oid type, Oid coll)
{
	if (type == INT2OID || type == INT4OID || type == INT8OID || type == BOOLOID ||
		type == DATEOID || type == TIMESTAMPOID || type == TIMESTAMPTZOID || type == JSONBOID)
		return true;
	return (type == TEXTOID || type == VARCHAROID) && (!OidIsValid(coll) || get_collation_isdeterministic(coll));
}

static bool
time_var(const ScopePlan *p, const Node *n)
{
	return IsA(n, Var) && sift_agg_scope_index_col(p, (const Var *) n) == p->layout.time_col;
}

static bool
bound_finite(Oid time_type, Datum v)
{
	return time_type == DATEOID ? !DATE_NOT_FINITE(DatumGetDateADT(v)) :
		(time_type == TIMESTAMPOID || time_type == TIMESTAMPTZOID) && !TIMESTAMP_NOT_FINITE(DatumGetInt64(v));
}

static Datum
step_bound(Oid time_type, Datum v, int delta, bool *ok)
{
	if (time_type == DATEOID)
	{
		const DateADT d = DatumGetDateADT(v);

		*ok = delta < 0 ? (d > PG_INT32_MIN + 1 && IS_VALID_DATE(d - 1)) : (d < PG_INT32_MAX - 1 && IS_VALID_DATE(d + 1));
		return *ok ? DateADTGetDatum(d + delta) : (Datum) 0;
	}
	{
		const int64 t = DatumGetInt64(v);

		*ok = delta < 0 ? (t > MIN_TIMESTAMP) : (t < END_TIMESTAMP - 1);
		return *ok ? Int64GetDatum(t + delta) : (Datum) 0;
	}
}

/* Normalize a span: 1 ok, 2 genuinely empty, 0 invalid (unbounded, non-finite, or step overflow) */
int
sift_agg_scope_norm_span(const PeriodSpan *in, Oid time_type, PeriodSpan *out)
{
	*out = *in;
	if (in->empty)
		return 2;
	if ((!in->lo.has && !in->hi.has) ||
		(in->lo.has && !bound_finite(time_type, in->lo.v)) ||
		(in->hi.has && !bound_finite(time_type, in->hi.v)))
		return 0;
	if (out->lo.has && out->lo.strict)
	{
		bool		step_ok = false;

		out->lo.v = step_bound(time_type, out->lo.v, 1, &step_ok);
		out->lo.strict = false;
		if (!step_ok)
			return 0;
	}
	if (out->hi.has && out->hi.strict)
	{
		bool		step_ok = false;

		out->hi.v = step_bound(time_type, out->hi.v, -1, &step_ok);
		out->hi.strict = false;
		if (!step_ok)
			return 0;
	}
	if (out->lo.has && out->hi.has)
	{
		const int	c = DatumGetInt32(FunctionCall2(&out->cmp, out->lo.v, out->hi.v));

		if (!(c < 0 || (c == 0 && !out->lo.strict && !out->hi.strict)))
		{
			out->empty = true;
			return 2;
		}
	}
	return 1;
}

static bool
span_nonempty(const PeriodSpan *s)
{
	if (s->empty || !s->lo.has || !s->hi.has)
		return !s->empty;
	{
		const int	c = DatumGetInt32(FunctionCall2((FmgrInfo *) &s->cmp, s->lo.v, s->hi.v));

		return c < 0 || (c == 0 && !s->lo.strict && !s->hi.strict);
	}
}

static PeriodSpan *
dup_span(const PeriodSpan *s)
{
	return memcpy(palloc(sizeof(*s)), s, sizeof(*s));
}

/* `t op C` of the time leaf and a constant of its type, by an order operator of its btree family: the strategy as the time leaf is on the left (0: not one) */
static int
case_test(const ScopePlan *p, const Node *n, Oid *time_type_io, const Const **c)
{
	const OpExpr *op = IsA(n, OpExpr) && list_length(((const OpExpr *) n)->args) == 2 ? (const OpExpr *) n : NULL;
	const Node *l = op != NULL ? sift_agg_strip_relabel(linitial(op->args)) : NULL;
	const Node *r = op != NULL ? sift_agg_strip_relabel(lsecond(op->args)) : NULL;
	Oid			opno = op != NULL ? op->opno : InvalidOid;
	Oid			ltype;
	int			strat;

	if (op == NULL)
		return 0;
	if (!time_var(p, l))
	{
		const Node *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!time_var(p, l) || !IsA(r, Const) || ((const Const *) r)->constisnull || exprType(r) != exprType(l) || !OidIsValid(opno))
		return 0;
	ltype = exprType(l);
	if (ltype != DATEOID && ltype != TIMESTAMPOID && ltype != TIMESTAMPTZOID)
		return 0;
	if (*time_type_io != InvalidOid && *time_type_io != ltype)
		return 0;
	if (!bound_finite(ltype, ((const Const *) r)->constvalue))
		return 0;
	strat = get_op_opfamily_strategy(opno, sift_default_btree_opfamily(ltype));
	if (strat == BTEqualStrategyNumber || strat == 0)
		return 0;
	*time_type_io = ltype;
	*c = (const Const *) r;
	return strat;
}

/* Parse a WHEN clause (single `t op C` or `AND` conjunction of them) into a normalized span: 1 ok, 2 empty, 0 invalid */
static int
case_arm_span(const ScopePlan *p, const Node *n, Oid *time_type_io, Oid cmp_proc, PeriodSpan *out)
{
	const List *conj = is_andclause(n) ? ((const BoolExpr *) n)->args : list_make1((void *) n);
	PeriodSpan	raw = {0};
	FmgrInfo	cmp = {0};
	Oid			ttype = *time_type_io;

	if (conj == NIL)
		return 0;
	foreach_ptr(Node, q, conj)
	{
		const Const *c = NULL;
		const int	strat = case_test(p, q, &ttype, &c);

		if (strat == 0)
			return 0;
		if (!OidIsValid(cmp_proc))
			cmp_proc = get_opfamily_proc(sift_default_btree_opfamily(ttype), ttype, ttype, BTORDER_PROC);
		if (!OidIsValid(cmp_proc))
			return 0;
		if (!OidIsValid(cmp.fn_oid))
			fmgr_info(cmp_proc, &cmp);
		if (strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
		{
			const bool	strict = strat == BTGreaterStrategyNumber;
			const int	r = raw.lo.has ? DatumGetInt32(FunctionCall2(&cmp, c->constvalue, raw.lo.v)) : 1;

			if (!raw.lo.has || r > 0 || (r == 0 && strict))
				raw.lo = (PeriodBound) {.has = true,.strict = strict,.v = c->constvalue};
		}
		else
		{
			const bool	strict = strat == BTLessStrategyNumber;
			const int	r = raw.hi.has ? DatumGetInt32(FunctionCall2(&cmp, c->constvalue, raw.hi.v)) : -1;

			if (!raw.hi.has || r < 0 || (r == 0 && strict))
				raw.hi = (PeriodBound) {.has = true,.strict = strict,.v = c->constvalue};
		}
	}
	raw.cmp = cmp;
	*time_type_io = ttype;
	return sift_agg_scope_norm_span(&raw, ttype, out);
}

static Const *
cast_text_to_date(const Const *c)
{
	char	   *s;
	const char *t;
	size_t		len;
	bool		ok = false;
	FmgrInfo	fl;
	ErrorSaveContext es = {T_ErrorSaveContext};
	Datum		d;

	if (c->constisnull)
		return (Const *) makeNullConst(DATEOID, -1, InvalidOid);
	if (c->consttype != TEXTOID && c->consttype != VARCHAROID)
		return NULL;
	s = TextDatumGetCString(c->constvalue);
	t = s;
	while (isspace((unsigned char) *t))
		t++;
	len = strlen(t);
	while (len > 0 && isspace((unsigned char) t[len - 1]))
		len--;
	if (len == 10 &&
		isdigit((unsigned char) t[0]) && isdigit((unsigned char) t[1]) &&
		isdigit((unsigned char) t[2]) && isdigit((unsigned char) t[3]) &&
		t[4] == '-' &&
		isdigit((unsigned char) t[5]) && isdigit((unsigned char) t[6]) &&
		t[7] == '-' &&
		isdigit((unsigned char) t[8]) && isdigit((unsigned char) t[9]))
		ok = true;
	else if ((len == 8 && pg_strncasecmp(t, "infinity", 8) == 0) ||
			 (len == 9 && (pg_strncasecmp(t, "+infinity", 9) == 0 || pg_strncasecmp(t, "-infinity", 9) == 0)) ||
			 (len == 5 && pg_strncasecmp(t, "epoch", 5) == 0))
		ok = true;
	if (!ok)
	{
		pfree(s);
		return NULL;
	}
	fmgr_info(F_DATE_IN, &fl);
	if (!InputFunctionCallSafe(&fl, s, InvalidOid, -1, (Node *) &es, &d) || es.error_occurred)
	{
		pfree(s);
		return NULL;
	}
	pfree(s);
	return (Const *) makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT), d, false, true);
}

static const Node *
unwrap_date_cast(const Node *n, bool *text_to_date)
{
	if (n != NULL && IsA(n, CoerceViaIO))
	{
		const CoerceViaIO *c = (const CoerceViaIO *) n;
		const Node *arg = sift_agg_strip_relabel((Node *) c->arg);

		if (c->resulttype == DATEOID &&
			(c->coerceformat == COERCE_EXPLICIT_CAST || c->coerceformat == COERCE_IMPLICIT_CAST || c->coerceformat == COERCE_SQL_SYNTAX) &&
			arg != NULL && exprType((const Node *) c->arg) == TEXTOID &&
			(exprType(arg) == TEXTOID || exprType(arg) == VARCHAROID))
		{
			*text_to_date = true;
			return arg;
		}
		return NULL;
	}
	*text_to_date = false;
	return n;
}

static int
case_expr_ok(const ScopePlan *p, const CaseExpr *ce, bool text_to_date, bool allow_any_type)
{
	Oid			ttype = InvalidOid;
	PeriodSpan	sp;
	const Node *def;

	if (ce == NULL || ce->arg != NULL || ce->args == NIL)
		return 0;
	if (text_to_date)
	{
		if ((ce->casetype != TEXTOID && ce->casetype != VARCHAROID) || !agg_coll_det(ce->casecollid))
			return 0;
	}
	else if (allow_any_type ? !agg_coll_det(ce->casecollid) : !sift_agg_scope_period_label_type_ok(ce->casetype, ce->casecollid))
		return 0;
	def = sift_agg_strip_relabel((Node *) ce->defresult);
	if (def != NULL && (!IsA(def, Const) || (text_to_date && cast_text_to_date((const Const *) def) == NULL)))
		return 0;
	foreach_node(CaseWhen, w, ce->args)
	{
		const Node *res = sift_agg_strip_relabel((Node *) w->result);

		if (res == NULL || !IsA(res, Const) || case_arm_span(p, (const Node *) w->expr, &ttype, InvalidOid, &sp) == 0)
			return 0;
		if (text_to_date && cast_text_to_date((const Const *) res) == NULL)
			return 0;
	}
	return 1;
}

/* Unwrap `CASE ... END`, `CAST(CASE ... END AS date)`, or `((...) +/- iv)[::date]`: 1 ok, 0 not */
static int
unwrap_case_expr(const ScopePlan *p, const Node *n, CaseShiftSpec *out, bool allow_any_type)
{
	const Node *orig = n;
	const Node *arg;
	const Node *iv_node;
	const OpExpr *op;
	Oid			fn;
	bool		neg = false;

	n = sift_agg_strip_relabel((Node *) n);
	if (n == NULL || (!IsA(n, CaseExpr) && !IsA(n, CoerceViaIO) && !IsA(n, FuncExpr) && !IsA(n, OpExpr)))
		return 0;
	*out = (CaseShiftSpec) {.orig = orig,.final_type = exprType(orig),.final_coll = exprCollation(orig)};
	if (allow_any_type ? !agg_coll_det(out->final_coll) : !sift_agg_scope_period_label_type_ok(out->final_type, out->final_coll))
		return 0;
	if (IsA(n, CoerceViaIO))
	{
		n = unwrap_date_cast(n, &out->text_to_date);
		if (n == NULL || !IsA(n, CaseExpr))
			return 0;
	}
	if (IsA(n, CaseExpr))
	{
		out->ce = (const CaseExpr *) n;
		return case_expr_ok(p, out->ce, out->text_to_date, allow_any_type);
	}
	if (p->period_rel == NULL)
		return 0;
	if (IsA(n, FuncExpr) && list_length(((const FuncExpr *) n)->args) == 1 && ((const FuncExpr *) n)->funcid == F_DATE_TIMESTAMP)
		n = sift_agg_strip_relabel(linitial(((const FuncExpr *) n)->args));
	if (n == NULL || !IsA(n, OpExpr) || list_length(((const OpExpr *) n)->args) != 2)
		return 0;
	op = (const OpExpr *) n;
	fn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
	if (fn == F_DATE_PL_INTERVAL || fn == F_TIMESTAMP_PL_INTERVAL)
		arg = linitial(op->args), iv_node = lsecond(op->args);
	else if (fn == F_DATE_MI_INTERVAL || fn == F_TIMESTAMP_MI_INTERVAL)
		arg = linitial(op->args), iv_node = lsecond(op->args), neg = true;
	else if (fn == F_INTERVAL_PL_DATE || fn == F_INTERVAL_PL_TIMESTAMP)
		iv_node = linitial(op->args), arg = lsecond(op->args);
	else
		return 0;
	iv_node = sift_agg_strip_relabel((Node *) iv_node);
	if (iv_node != NULL && IsA(iv_node, Var) && ((const Var *) iv_node)->varno == p->period_rel->relid &&
		((const Var *) iv_node)->varlevelsup == 0 && ((const Var *) iv_node)->varattno > 0 &&
		((const Var *) iv_node)->vartype == INTERVALOID)
		out->iv_var = (const Var *) iv_node;
	else if (iv_node != NULL && IsA(iv_node, Const) && ((const Const *) iv_node)->consttype == INTERVALOID)
		out->iv_const = (const Const *) iv_node;
	else
		return 0;
	arg = sift_agg_strip_relabel((Node *) arg);
	if (arg != NULL && IsA(arg, FuncExpr) && list_length(((const FuncExpr *) arg)->args) == 1 &&
		((const FuncExpr *) arg)->funcid == F_TIMESTAMP_DATE)
		arg = sift_agg_strip_relabel(linitial(((const FuncExpr *) arg)->args));
	if (arg != NULL && IsA(arg, CoerceViaIO))
		arg = unwrap_date_cast(arg, &out->text_to_date);
	if (arg == NULL || !IsA(arg, CaseExpr))
		return 0;
	out->ce = (const CaseExpr *) arg;
	if ((!out->text_to_date && out->ce->casetype != DATEOID && out->ce->casetype != TIMESTAMPOID) ||
		(out->final_type != DATEOID && out->final_type != TIMESTAMPOID))
		return 0;
	out->has_iv = true;
	out->neg_iv = neg;
	return case_expr_ok(p, out->ce, out->text_to_date, false);
}

/* Refine span `in` by multi-arm CASE `ce` (SQL first-match wins); returns 1 ok, 0 invalid/limit */
static int
refine_span_by_case(const ScopePlan *p, const PeriodSpan *in, const CaseExpr *ce, Oid time_type, Oid cmp_proc,
					int max_p, List **spans_out, List **consts_out)
{
	List	   *rem = list_make1(dup_span(in));

	*spans_out = *consts_out = NIL;
	if (in->empty)
	{
		*spans_out = rem;
		*consts_out = list_make1(makeNullConst(ce->casetype, -1, ce->casecollid));
		return 1;
	}
	foreach_node(CaseWhen, w, ce->args)
	{
		PeriodSpan	arm = {0};
		const int	rc = case_arm_span(p, (const Node *) w->expr, &time_type, cmp_proc, &arm);
		List	   *next_rem = NIL;

		if (rc == 0)
			return 0;
		if (rc == 2)
			continue;
		foreach_ptr(PeriodSpan, r, rem)
		{
			PeriodSpan	inter = *r;

			if (arm.lo.has && (!inter.lo.has || DatumGetInt32(FunctionCall2(&inter.cmp, arm.lo.v, inter.lo.v)) > 0))
				inter.lo = arm.lo;
			if (arm.hi.has && (!inter.hi.has || DatumGetInt32(FunctionCall2(&inter.cmp, arm.hi.v, inter.hi.v)) < 0))
				inter.hi = arm.hi;
			if (span_nonempty(&inter))
			{
				bool		ok = false;
				PeriodSpan	side;

				*spans_out = lappend(*spans_out, dup_span(&inter));
				*consts_out = lappend(*consts_out, w->result);
				if (list_length(*spans_out) > max_p)
					return 0;
				if (arm.lo.has)
				{
					const Datum prev = step_bound(time_type, arm.lo.v, -1, &ok);

					if (!ok)
					{
						if (!r->lo.has)
							return 0;
					}
					else if (side = *r, side.hi = (PeriodBound) {.has = true,.v = prev}, span_nonempty(&side))
						next_rem = lappend(next_rem, dup_span(&side));
				}
				if (arm.hi.has)
				{
					const Datum next = step_bound(time_type, arm.hi.v, 1, &ok);

					if (!ok)
					{
						if (!r->hi.has)
							return 0;
					}
					else if (side = *r, side.lo = (PeriodBound) {.has = true,.v = next}, span_nonempty(&side))
						next_rem = lappend(next_rem, dup_span(&side));
				}
			}
			else
				next_rem = lappend(next_rem, r);
		}
		rem = next_rem;
	}
	foreach_ptr(PeriodSpan, r, rem)
	{
		*spans_out = lappend(*spans_out, r);
		*consts_out = lappend(*consts_out, ce->defresult != NULL ? (Const *) ce->defresult : makeNullConst(ce->casetype, -1, ce->casecollid));
		if (list_length(*spans_out) > max_p)
			return 0;
	}
	return 1;
}

static Const *
eval_case_shift(const CaseShiftSpec *spec, const List *vrow, Const *c)
{
	const Const *iv_c;
	const Interval *raw_iv;
	Interval	iv;
	Timestamp	ts,
				res_ts;

	c = (Const *) sift_agg_strip_relabel((Node *) c);
	if (c == NULL || !IsA(c, Const))
		return NULL;
	if (spec->text_to_date)
	{
		c = cast_text_to_date(c);
		if (c == NULL)
			return NULL;
	}
	if (!spec->has_iv)
		return c;
	iv_c = spec->iv_var != NULL && vrow != NIL && spec->iv_var->varattno > 0 && spec->iv_var->varattno <= list_length(vrow) ?
		(const Const *) list_nth(vrow, spec->iv_var->varattno - 1) : spec->iv_const;
	if (iv_c == NULL || !IsA(iv_c, Const) || iv_c->consttype != INTERVALOID)
		return NULL;
	if (c->constisnull || iv_c->constisnull)
		return makeNullConst(spec->final_type, -1, spec->final_coll);
	raw_iv = DatumGetIntervalP(iv_c->constvalue);
	if (INTERVAL_NOT_FINITE(raw_iv))
		return NULL;
	if (spec->neg_iv && (raw_iv->month == PG_INT32_MIN || raw_iv->day == PG_INT32_MIN || raw_iv->time == PG_INT64_MIN))
		return NULL;
	iv = spec->neg_iv ? (Interval) {.time = -raw_iv->time,.day = -raw_iv->day,.month = -raw_iv->month} : *raw_iv;
	if (c->consttype == DATEOID)
	{
		const DateADT d = DatumGetDateADT(c->constvalue);

		if (DATE_NOT_FINITE(d) || pg_mul_s64_overflow((int64) d, USECS_PER_DAY, &ts))
			return NULL;
	}
	else if (TIMESTAMP_NOT_FINITE(ts = DatumGetTimestamp(c->constvalue)))
		return NULL;
	if (!sift_agg_shift_ts_safe(ts, iv, &res_ts))
		return NULL;
	res_ts = DatumGetTimestamp(DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum(ts), IntervalPGetDatum(&iv)));
	if (spec->final_type == DATEOID)
		return (Const *) makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT),
								   DirectFunctionCall1(timestamp_date, TimestampGetDatum(res_ts)), false, true);
	return (Const *) makeConst(TIMESTAMPOID, -1, InvalidOid, sizeof(Timestamp), TimestampGetDatum(res_ts), false, true);
}

typedef struct DerivedLabelCtx
{
	const ScopePlan *p;
	List	   *specs;
	bool		bad;
} DerivedLabelCtx;

static bool
expr_may_raise(const ScopePlan *p, Node *n)
{
	return contain_volatile_functions(n) || contain_subplans(n) || agg_node_has_param(n) ||
		(p->root != NULL ? agg_planned_expr_may_raise(p->root, n) : agg_node_may_raise(n));
}

static bool
guc_independent_io_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || t == BOOLOID ||
		t == TEXTOID || t == VARCHAROID || t == BPCHAROID || t == UUIDOID || t == NUMERICOID;
}

static bool
guc_independent_jsonb_arg_type(Oid t)
{
	return guc_independent_io_type(t) || t == JSONBOID || t == JSONOID || t == UNKNOWNOID;
}

static bool
derived_label_walk(Node *n, DerivedLabelCtx *ctx)
{
	CaseShiftSpec spec;

	if (n == NULL || ctx->bad)
		return ctx->bad;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList))
		return false;
	if (!IsA(n, List) && !IsA(n, CaseWhen) && !IsA(n, TargetEntry) && !agg_coll_det(exprCollation(n)))
		return ctx->bad = true;
	if (IsA(n, OpExpr) && !agg_coll_det(((const OpExpr *) n)->inputcollid))
		return ctx->bad = true;
	if (IsA(n, FuncExpr) && !agg_coll_det(((const FuncExpr *) n)->inputcollid))
		return ctx->bad = true;
	if (IsA(n, CaseExpr) && !agg_coll_det(((const CaseExpr *) n)->casecollid))
		return ctx->bad = true;
	if (unwrap_case_expr(ctx->p, n, &spec, true) != 0)
	{
		foreach_ptr(CaseShiftSpec, prev, ctx->specs)
			if (equal(prev->orig, n))
				return false;
		ctx->specs = lappend(ctx->specs, memcpy(palloc(sizeof(spec)), &spec, sizeof(spec)));
		return false;
	}
	switch (nodeTag(n))
	{
		case T_List:
		case T_CaseExpr:
		case T_CaseWhen:
		case T_BoolExpr:
		case T_NullTest:
		case T_BooleanTest:
		case T_CoalesceExpr:
		case T_RelabelType:
			return expression_tree_walker(n, derived_label_walk, ctx);
		case T_Const:
		case T_CaseTestExpr:
			return false;
		case T_Var:
			if (ctx->p->period_rel != NULL && sift_agg_scope_period_values_label(ctx->p, n))
				return false;
			return ctx->bad = true;
		case T_FuncExpr:
			{
				const FuncExpr *fe = (const FuncExpr *) n;

				if (fe->funcid == F_JSONB_BUILD_OBJECT_ANY || fe->funcid == F_JSONB_BUILD_OBJECT_)
				{
					foreach_ptr(Node, a, fe->args)
						if (!guc_independent_jsonb_arg_type(exprType(a)))
							return ctx->bad = true;
				}
				else if (func_volatile(fe->funcid) != PROVOLATILE_IMMUTABLE)
					return ctx->bad = true;
				return expression_tree_walker(n, derived_label_walk, ctx);
			}
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			{
				const OpExpr *op = (const OpExpr *) n;
				const Oid	fn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);

				if (!OidIsValid(fn) || func_volatile(fn) != PROVOLATILE_IMMUTABLE ||
					!agg_coll_det(op->opcollid) || !agg_coll_det(op->inputcollid))
					return ctx->bad = true;
				return expression_tree_walker(n, derived_label_walk, ctx);
			}
		case T_CoerceViaIO:
			{
				const CoerceViaIO *cv = (const CoerceViaIO *) n;

				if (!guc_independent_io_type(exprType((const Node *) cv->arg)) ||
					!guc_independent_io_type(cv->resulttype))
					return ctx->bad = true;
				return expression_tree_walker(n, derived_label_walk, ctx);
			}
		default:
			return ctx->bad = true;
	}
}

static bool
derived_case_label(const ScopePlan *p, const Node *n, List **specs_out)
{
	DerivedLabelCtx ctx = {.p = p};

	if (n == NULL || (!IsA(n, CaseExpr) && !IsA(n, FuncExpr) && !IsA(n, OpExpr) &&
					  !IsA(n, CoalesceExpr) && !IsA(n, RelabelType) && !IsA(n, CoerceViaIO)))
		return false;
	if (exprType(n) != JSONBOID || !agg_coll_det(exprCollation(n)) ||
		expression_returns_set((Node *) n) || expr_may_raise(p, (Node *) n))
		return false;
	derived_label_walk((Node *) n, &ctx);
	if (ctx.bad || ctx.specs == NIL)
		return false;
	if (specs_out != NULL)
		*specs_out = ctx.specs;
	return true;
}

bool
sift_agg_scope_period_case_label(const ScopePlan *p, const Node *n)
{
	CaseShiftSpec spec;

	return unwrap_case_expr(p, n, &spec, false) != 0 || derived_case_label(p, n, NULL);
}

bool
sift_agg_scope_period_same_labels(const List *a, const List *b)
{
	ListCell   *x;
	ListCell   *y;

	forboth(x, a, y, b)
	{
		const Const *c = lfirst(x);
		const Const *d = lfirst(y);

		if (c->constisnull != d->constisnull || c->consttype != d->consttype)
			return false;
		if (!c->constisnull)
		{
			if (c->consttype == JSONBOID)
			{
				if (!DatumGetBool(DirectFunctionCall2(jsonb_eq, c->constvalue, d->constvalue)))
					return false;
			}
			else if (!datum_image_eq(c->constvalue, d->constvalue, c->constbyval, c->constlen))
				return false;
		}
	}
	return true;
}

typedef struct DerivedSubstCtx
{
	const ScopePlan *p;
	const List *vrow;
	const List *specs;
	const List *vals;
	bool		ok;
} DerivedSubstCtx;

static Node *
derived_subst_mutator(Node *n, DerivedSubstCtx *ctx)
{
	ListCell   *sc,
			   *vc;

	if (n == NULL || !ctx->ok)
		return NULL;
	forboth(sc, ctx->specs, vc, ctx->vals)
		if (equal(n, ((const CaseShiftSpec *) lfirst(sc))->orig))
			return copyObject((Node *) lfirst(vc));
	if (IsA(n, Var) && ctx->p->period_rel != NULL && sift_agg_scope_period_values_label(ctx->p, n))
	{
		const Var  *v = (const Var *) n;
		const Node *c = v->varattno > 0 && v->varattno <= list_length(ctx->vrow) ?
			list_nth(ctx->vrow, v->varattno - 1) : NULL;

		if (c == NULL || !IsA(c, Const) || exprType(c) != v->vartype)
		{
			ctx->ok = false;
			return n;
		}
		return copyObject(unconstify(Node *, c));
	}
	return expression_tree_mutator(n, derived_subst_mutator, ctx);
}

static Const *
eval_const_expr(Node *expr)
{
	Oid			typid = exprType(expr);
	int32		typmod = exprTypmod(expr);
	Oid			collid = exprCollation(expr);
	int16		typlen;
	bool		typbyval;
	ExprState  *es;
	ExprContext *ec;
	Datum		res;
	bool		isnull = false;

	fix_opfuncids(expr);
	es = ExecInitExpr((Expr *) expr, NULL);
	ec = CreateStandaloneExprContext();
	res = ExecEvalExpr(es, ec, &isnull);
	get_typlenbyval(typid, &typlen, &typbyval);
	if (!isnull && !typbyval)
		res = datumCopy(res, false, typlen);
	FreeExprContext(ec, true);
	return makeConst(typid, typmod, collid, typlen, res, isnull, typbyval);
}

static int
refine_derived_label(const ScopePlan *p, const List *vrow, const Node *e, const List *specs,
					 Oid time_type, Oid cmp_proc, int max_p, int cur_out,
					 List *cur_spans, List *cur_labels, List **next_spans_out, List **next_labels_out)
{
	ListCell   *cs,
			   *cl;

	forboth(cs, cur_spans, cl, cur_labels)
	{
		List	   *sub_spans = list_make1(lfirst(cs));
		List	   *sub_vals = list_make1(NIL);
		ListCell   *ss,
				   *sv;

		foreach_ptr(CaseShiftSpec, sp, specs)
		{
			List	   *next_ss = NIL,
					   *next_sv = NIL;

			forboth(ss, sub_spans, sv, sub_vals)
			{
				List	   *r_spans = NIL,
						   *r_consts = NIL;
				ListCell   *rs,
						   *rc;

				if (refine_span_by_case(p, (const PeriodSpan *) lfirst(ss), sp->ce, time_type, cmp_proc, max_p, &r_spans, &r_consts) == 0)
					return 0;
				forboth(rs, r_spans, rc, r_consts)
				{
					Const	   *val = eval_case_shift(sp, vrow, (Const *) lfirst(rc));

					if (val == NULL || !IsA(val, Const))
						return 0;
					next_ss = lappend(next_ss, lfirst(rs));
					next_sv = lappend(next_sv, lappend(list_copy((const List *) lfirst(sv)), val));
					if (cur_out + list_length(*next_spans_out) + list_length(next_ss) > max_p)
						return 0;
				}
			}
			sub_spans = next_ss;
			sub_vals = next_sv;
		}
		forboth(ss, sub_spans, sv, sub_vals)
		{
			DerivedSubstCtx sctx = {.p = p,.vrow = vrow,.specs = specs,.vals = (const List *) lfirst(sv),.ok = true};
			Node	   *subst = derived_subst_mutator(copyObject((Node *) e), &sctx);
			Node	   *folded;
			Const	   *lbl;

			if (!sctx.ok || subst == NULL || expr_may_raise(p, subst))
				return 0;
			folded = eval_const_expressions(NULL, subst);
			lbl = IsA(folded, Const) ? (Const *) folded : eval_const_expr(folded);
			if (lbl == NULL || !IsA(lbl, Const) || exprType((Node *) lbl) != exprType(e))
				return 0;
			*next_spans_out = lappend(*next_spans_out, lfirst(ss));
			*next_labels_out = lappend(*next_labels_out, lappend(list_copy((const List *) lfirst(cl)), lbl));
			if (cur_out + list_length(*next_spans_out) > max_p)
				return 0;
		}
	}
	return 1;
}

int
sift_agg_scope_refine_case_label(const ScopePlan *p, const List *vrow, const Node *e,
								 Oid time_type, Oid cmp_proc, int max_p, int cur_out,
								 List *cur_spans, List *cur_labels,
								 List **next_spans_out, List **next_labels_out)
{
	CaseShiftSpec spec;
	List	   *specs = NIL;

	*next_spans_out = *next_labels_out = NIL;
	if (unwrap_case_expr(p, e, &spec, false) != 0)
	{
		ListCell   *cs,
				   *cl;

		forboth(cs, cur_spans, cl, cur_labels)
		{
			List	   *sub_spans = NIL,
					   *sub_consts = NIL;
			ListCell   *ss,
					   *sc;

			if (refine_span_by_case(p, (const PeriodSpan *) lfirst(cs), spec.ce, time_type, cmp_proc, max_p, &sub_spans, &sub_consts) == 0)
				return 0;
			forboth(ss, sub_spans, sc, sub_consts)
			{
				Const	   *lbl = eval_case_shift(&spec, vrow, (Const *) lfirst(sc));

				if (lbl == NULL || !IsA(lbl, Const) || exprType((Node *) lbl) != exprType(e))
					return 0;
				*next_spans_out = lappend(*next_spans_out, lfirst(ss));
				*next_labels_out = lappend(*next_labels_out, lappend(list_copy((const List *) lfirst(cl)), lbl));
				if (cur_out + list_length(*next_spans_out) > max_p)
					return 0;
			}
		}
		return 1;
	}
	if (!derived_case_label(p, e, &specs))
		return 0;
	return refine_derived_label(p, vrow, e, specs, time_type, cmp_proc, max_p, cur_out,
								cur_spans, cur_labels, next_spans_out, next_labels_out);
}
