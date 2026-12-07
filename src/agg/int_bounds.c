/*
 * agg/int_bounds.c - the range of the values an integer expression takes, from its constants (agg/int_bounds.h): a constant, generate_series of constant
 * bounds, a remainder by a constant, a widening cast, and sums, differences and products of those; any other expression of an integer type takes all the
 * values of its type (x + 0, x * 1) but a column the conditions of the rows compare with constants (or a list of them), a column of a VALUES list of integer constants or
 * of a generate_series of constant bounds in FROM, and the length of a text, and x - x of no volatile x is 0. An operation whose result range stays in its type does not overflow.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rangetypes.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/int_bounds.h"

typedef struct Range
{
	int64		lo;
	int64		hi;
} Range;

/* the rows an expression is computed for: the conditions that keep them (an AND or a list of conjuncts, NULL: none) and the range table of its Vars (NIL: none) */
typedef struct Rows
{
	Node	   *quals;
	List	   *rtable;
} Rows;

static bool range_of(Node *n, Range *r, const Rows *rows);

/* the width of an integer operation's name (int48pl: 2 digits) and its operation after them; 0 for another name */
static size_t
int_op(const char *name, const char **op)
{
	const size_t w = strncmp(name, "int", 3) == 0 ? strspn(name + 3, "248") : 0;

	*op = name + 3 + w;
	return w >= 1 && w <= 2 ? w : 0;
}

/* the range of the operation op of the arguments args */
static bool
op_range(const char *op, List *args, Range *r, const Rows *rows)
{
	Range		a,
				b;
	int64		p[4];
	bool		over = false;

	if (strcmp(op, "mod") == 0 && list_length(args) == 2 && IsA(lsecond(args), Const) && range_of(lsecond(args), &b, NULL) && b.lo != 0 && b.lo != PG_INT64_MIN)
	{
		*r = (Range) {-(i64abs(b.lo) - 1), i64abs(b.lo) - 1};
		return true;
	}
	if (!range_of(linitial(args), &a, rows) || (list_length(args) == 2 && !range_of(lsecond(args), &b, rows)))
		return false;
	if (strcmp(op, "um") == 0 || strcmp(op, "abs") == 0)
	{
		if (a.lo == PG_INT64_MIN)
			return false;
		*r = strcmp(op, "um") == 0 ? (Range) {-a.hi, -a.lo} : (Range) {a.lo > 0 ? a.lo : (a.hi < 0 ? -a.hi : 0), Max(-a.lo, a.hi)};
		return true;
	}
	if (list_length(args) != 2)
		return false;
	if (strcmp(op, "pl") == 0)
		return !pg_add_s64_overflow(a.lo, b.lo, &r->lo) && !pg_add_s64_overflow(a.hi, b.hi, &r->hi);
	if (strcmp(op, "mi") == 0 && equal(linitial(args), lsecond(args)) && !contain_volatile_functions(linitial(args)))
	{
		*r = (Range) {0, 0};
		return true;
	}
	if (strcmp(op, "mi") == 0)
		return !pg_sub_s64_overflow(a.lo, b.hi, &r->lo) && !pg_sub_s64_overflow(a.hi, b.lo, &r->hi);
	if (strcmp(op, "mul") != 0)
		return false;
	over |= pg_mul_s64_overflow(a.lo, b.lo, &p[0]);
	over |= pg_mul_s64_overflow(a.lo, b.hi, &p[1]);
	over |= pg_mul_s64_overflow(a.hi, b.lo, &p[2]);
	over |= pg_mul_s64_overflow(a.hi, b.hi, &p[3]);
	*r = (Range) {Min(Min(p[0], p[1]), Min(p[2], p[3])), Max(Max(p[0], p[1]), Max(p[2], p[3]))};
	return !over;
}

/* the range of a call of the builtin fid: generate_series of constant bounds, a widening cast, an integer operation */
static bool
call_range(Oid fid, List *args, Range *r, const Rows *rows)
{
	const char *op;
	char	   *name;
	Range		a,
				b;
	bool		ok;

	if (fid >= FirstNormalObjectId || list_length(args) < 1 || list_length(args) > 3)
		return false;
	if (fid == F_GENERATE_SERIES_INT4_INT4 || fid == F_GENERATE_SERIES_INT4_INT4_INT4 || fid == F_GENERATE_SERIES_INT8_INT8 || fid == F_GENERATE_SERIES_INT8_INT8_INT8)
	{
		if (!IsA(linitial(args), Const) || !IsA(lsecond(args), Const) || !range_of(linitial(args), &a, NULL) || !range_of(lsecond(args), &b, NULL))
			return false;
		*r = (Range) {Min(a.lo, b.lo), Max(a.hi, b.hi)};
		return true;
	}
	if (fid == F_INT8_INT4 || fid == F_INT8_INT2 || fid == F_INT4_INT2)
		return range_of(linitial(args), r, rows);
	if (fid == F_LENGTH_TEXT || fid == F_CHAR_LENGTH_TEXT || fid == F_CHARACTER_LENGTH_TEXT || fid == F_OCTET_LENGTH_TEXT || fid == F_LENGTH_BPCHAR)
	{
		*r = (Range) {0, MaxAllocSize};
		return true;
	}
	name = get_func_name(fid);
	ok = name != NULL && int_op(name, &op) != 0 && op_range(op, args, r, rows);
	if (name != NULL)
		pfree(name);
	return ok;
}

/* the values of an integer type: those of any expression of it whose range nothing narrows */
static bool
type_range(Oid type, Range *r)
{
	if (type == INT2OID)
		*r = (Range) {PG_INT16_MIN, PG_INT16_MAX};
	else if (type == INT4OID)
		*r = (Range) {PG_INT32_MIN, PG_INT32_MAX};
	else if (type == INT8OID)
		*r = (Range) {PG_INT64_MIN, PG_INT64_MAX};
	return type == INT2OID || type == INT4OID || type == INT8OID;
}

/* the comparison op (lt, le, gt, ge, eq) of a column with a constant of the range b, the column on its right when right, narrows the range r of the column */
static void
narrow_by(const char *op, bool right, Range b, Range *r)
{
	const bool	lt = strcmp(op, right ? "gt" : "lt") == 0;
	const bool	gt = strcmp(op, right ? "lt" : "gt") == 0;
	const bool	eq = strcmp(op, "eq") == 0;

	if (lt || eq || strcmp(op, right ? "ge" : "le") == 0)
		r->hi = Min(r->hi, lt && b.lo > PG_INT64_MIN ? b.lo - 1 : b.lo);
	if (gt || eq || strcmp(op, right ? "le" : "ge") == 0)
		r->lo = Max(r->lo, gt && b.hi < PG_INT64_MAX ? b.hi + 1 : b.hi);
}

/* the comparison c of the column v with a constant (v < 10, 10 > v, v = 3) narrows the range r of v */
static void
narrow(const Node *c, const Var *v, Range *r)
{
	const OpExpr *o = (const OpExpr *) c;
	const bool	right = IsA(c, OpExpr) && list_length(o->args) == 2 && equal(lsecond(o->args), v);
	const Node *k = !IsA(c, OpExpr) || list_length(o->args) != 2 ? NULL : right ? linitial(o->args) : equal(linitial(o->args), v) ? lsecond(o->args) : NULL;
	const Oid	fid = k != NULL && IsA(k, Const) && !((const Const *) k)->constisnull ? get_opcode(o->opno) : InvalidOid;
	char	   *name = OidIsValid(fid) && fid < FirstNormalObjectId ? get_func_name(fid) : NULL;
	const char *op;
	Range		b;

	if (name != NULL && int_op(name, &op) != 0 && range_of(unconstify(Node *, k), &b, NULL))
		narrow_by(op, right, b, r);
	if (name != NULL)
		pfree(name);
}

/* v = ANY (a constant array of integers) narrows the range r of v to that of the elements other than NULL (none: it narrows nothing) */
static void
narrow_any(const ScalarArrayOpExpr *s, const Var *v, Range *r)
{
	const Const *a = list_length(s->args) == 2 && equal(linitial(s->args), v) ? lsecond(s->args) : NULL;
	const Oid	t = a != NULL && IsA(a, Const) && !a->constisnull && s->useOr ? ARR_ELEMTYPE(DatumGetArrayTypeP(a->constvalue)) : InvalidOid;
	const Oid	fid = t == INT2OID || t == INT4OID || t == INT8OID ? get_opcode(s->opno) : InvalidOid;
	char	   *name = OidIsValid(fid) && fid < FirstNormalObjectId ? get_func_name(fid) : NULL;
	const char *op;
	Datum	   *elems = NULL;
	bool	   *nulls = NULL;
	int			n = 0;
	Range		b = {PG_INT64_MAX, PG_INT64_MIN};
	int16		len;
	bool		byval;
	char		align;

	if (name != NULL && int_op(name, &op) != 0 && strcmp(op, "eq") == 0)
	{
		get_typlenbyvalalign(t, &len, &byval, &align);
		deconstruct_array(DatumGetArrayTypeP(a->constvalue), t, len, byval, align, &elems, &nulls, &n);
	}
	for (int i = 0; i < n; i++)
		if (!nulls[i])
		{
			const int64 x = t == INT2OID ? DatumGetInt16(elems[i]) : t == INT4OID ? DatumGetInt32(elems[i]) : DatumGetInt64(elems[i]);

			b = (Range) {Min(b.lo, x), Max(b.hi, x)};
		}
	if (b.lo <= b.hi)
		*r = (Range) {Max(r->lo, b.lo), Min(r->hi, b.hi)};
	if (elems != NULL)
		pfree(elems);
	if (nulls != NULL)
		pfree(nulls);
	if (name != NULL)
		pfree(name);
}

/* the integer constants (a NULL one too, which no row takes the value of) the rows of VALUES have in column col narrow the range r of the column; any other value narrows nothing */
static void
narrow_values(List *values_lists, int col, Range *r)
{
	Range		b = {PG_INT64_MAX, PG_INT64_MIN},
				c;

	foreach_node(List, row, values_lists)
	{
		Node	   *v = list_nth(row, col);

		if (!IsA(v, Const) || !range_of(v, &c, NULL))
			return;
		if (!((Const *) v)->constisnull)
			b = (Range) {Min(b.lo, c.lo), Max(b.hi, c.hi)};
	}
	if (b.lo <= b.hi)
		*r = (Range) {Max(r->lo, b.lo), Min(r->hi, b.hi)};
}

/* the relation of the range table rtable the column v is of narrows the range r of v: a VALUES list, or the integer generate_series of constant bounds of a FROM */
static void
narrow_rte(const Var *v, List *rtable, Range *r)
{
	const RangeTblEntry *rte = v->varlevelsup == 0 && v->varno >= 1 && v->varno <= list_length(rtable) ? rt_fetch(v->varno, rtable) : NULL;
	const RangeTblFunction *f = rte != NULL && rte->rtekind == RTE_FUNCTION && list_length(rte->functions) == 1 ? linitial(rte->functions) : NULL;
	Range		b;

	if (rte != NULL && rte->rtekind == RTE_VALUES && v->varattno >= 1)
		narrow_values(rte->values_lists, v->varattno - 1, r);
	if (f != NULL && v->varattno == 1 && IsA(f->funcexpr, FuncExpr) && ((FuncExpr *) f->funcexpr)->funcretset &&
		call_range(((FuncExpr *) f->funcexpr)->funcid, ((FuncExpr *) f->funcexpr)->args, &b, NULL))
		*r = (Range) {Max(r->lo, b.lo), Min(r->hi, b.hi)};
}

static bool
range_of(Node *n, Range *r, const Rows *rows)
{
	if (IsA(n, RelabelType))
		return range_of((Node *) ((RelabelType *) n)->arg, r, rows);
	if (IsA(n, Var) && rows != NULL && type_range(exprType(n), r))
	{
		narrow_rte((const Var *) n, rows->rtable, r);
		foreach_ptr(Node, c, rows->quals == NULL || IsA(rows->quals, List) ? (List *) rows->quals : make_ands_implicit((Expr *) rows->quals))
			if (IsA(c, ScalarArrayOpExpr))
				narrow_any((const ScalarArrayOpExpr *) c, (const Var *) n, r);
			else
				narrow(c, (const Var *) n, r);
		return true;
	}
	if (IsA(n, Const) && (((Const *) n)->consttype == INT2OID || ((Const *) n)->consttype == INT4OID || ((Const *) n)->consttype == INT8OID))
	{
		const Const *c = (const Const *) n;
		const int64 v = c->constisnull ? 0 : c->consttype == INT2OID ? DatumGetInt16(c->constvalue) : c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);

		*r = (Range) {v, v};
		return true;
	}
	if ((IsA(n, FuncExpr) && call_range(((FuncExpr *) n)->funcid, ((FuncExpr *) n)->args, r, rows)) ||
		(IsA(n, OpExpr) && call_range(get_opcode(((OpExpr *) n)->opno), ((OpExpr *) n)->args, r, rows)))
		return true;
	return type_range(exprType(n), r);
}

bool
agg_int_op_overflows(const char *name, List *args, Node *quals, List *rtable)
{
	const Rows	rows = {quals, rtable};
	static const char *const ops[] = {"pl", "mi", "mul", "um", "abs"};
	const char *op;
	const size_t w = int_op(name, &op);
	char		widest = '2';
	int64		max;
	bool		hit = false;
	Range		r;

	for (size_t i = 0; i < w; i++)
		widest = Max(widest, name[3 + i]);
	max = widest == '8' ? PG_INT64_MAX : widest == '4' ? PG_INT32_MAX : PG_INT16_MAX;
	for (int i = 0; w != 0 && i < lengthof(ops); i++)
		hit |= strcmp(op, ops[i]) == 0;
	return hit && !(op_range(op, args, &r, &rows) && r.lo >= -max - 1 && r.hi <= max);
}

bool
agg_int_const_in(Node *n, int64 lo, int64 hi, bool null_ok)
{
	const Const *c;
	int64		v;

	if (n != NULL && IsA(n, FuncExpr) && ((FuncExpr *) n)->funcid == F_INT8_INT4)
		n = linitial(((FuncExpr *) n)->args);
	c = (const Const *) n;
	if (c == NULL || !IsA(c, Const) || (c->consttype != INT4OID && c->consttype != INT8OID))
		return false;
	v = c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);
	return c->constisnull ? null_ok : v >= lo && v <= hi;
}

bool
agg_series_raises(List *args)
{
	const Oid	t = exprType(linitial(args));
	Node	   *step = list_length(args) == 3 ? lthird(args) : NULL;

	return (t != INT4OID && t != INT8OID) || (step != NULL && !agg_int_const_in(step, 1, PG_INT64_MAX, false) && !agg_int_const_in(step, PG_INT64_MIN, -1, false));
}

static bool
time_cmp_bound(const Node *c, const Var *v, Oid typid, int *strategy, Const **k)
{
	const OpExpr *o = (const OpExpr *) c;
	bool		right;
	Node	   *other;
	Oid			opf;

	if (!IsA(c, OpExpr) || list_length(o->args) != 2 || o->opno >= FirstNormalObjectId)
		return false;
	right = equal(lsecond(o->args), v);
	if (!right && !equal(linitial(o->args), v))
		return false;
	other = right ? linitial(o->args) : lsecond(o->args);
	if (!IsA(other, Const) || ((const Const *) other)->constisnull || ((const Const *) other)->consttype != typid)
		return false;
	opf = lookup_type_cache(typid, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
	*strategy = OidIsValid(opf) ? get_op_opfamily_strategy(o->opno, opf) : 0;
	if (right && *strategy != 0)
		*strategy = BTCommuteStrategyNumber(*strategy);
	*k = (Const *) other;
	return *strategy >= BTLessStrategyNumber && *strategy <= BTGreaterStrategyNumber;
}

bool
agg_date_in_range(Node *n, int32 lo, int32 hi, bool allow_inf, Node *quals)
{
	int32		dlo = DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
				dhi = DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
	bool		no_lo_inf = false,
				no_hi_inf = false;

	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	if (n == NULL)
		return false;
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;
		DateADT		d;

		if (c->constisnull)
			return true;
		if (c->consttype != DATEOID)
			return false;
		d = DatumGetDateADT(c->constvalue);
		return DATE_NOT_FINITE(d) ? allow_inf : d >= lo && d <= hi;
	}
	if (!IsA(n, Var) || exprType(n) != DATEOID || quals == NULL)
		return false;
	foreach_ptr(Node, c, IsA(quals, List) ? (List *) quals : make_ands_implicit((Expr *) quals))
	{
		int			strat;
		Const	   *k;
		DateADT		d;

		if (!time_cmp_bound(c, (const Var *) n, DATEOID, &strat, &k))
			continue;
		d = DatumGetDateADT(k->constvalue);
		if (DATE_NOT_FINITE(d))
		{
			if ((strat == BTGreaterStrategyNumber && DATE_IS_NOBEGIN(d)) || (strat == BTGreaterEqualStrategyNumber && !DATE_IS_NOBEGIN(d)))
				no_lo_inf = true;
			if ((strat == BTLessStrategyNumber && DATE_IS_NOEND(d)) || (strat == BTLessEqualStrategyNumber && !DATE_IS_NOEND(d)))
				no_hi_inf = true;
			continue;
		}
		if (strat == BTEqualStrategyNumber || strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
		{
			no_lo_inf = true;
			if (strat != BTGreaterStrategyNumber || d < PG_INT32_MAX)
				dlo = Max(dlo, d + (strat == BTGreaterStrategyNumber));
		}
		if (strat == BTEqualStrategyNumber || strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
		{
			no_hi_inf = true;
			if (strat != BTLessStrategyNumber || d > PG_INT32_MIN)
				dhi = Min(dhi, d - (strat == BTLessStrategyNumber));
		}
	}
	return (allow_inf || (no_lo_inf && no_hi_inf)) && dlo <= dhi && dlo >= lo && dhi <= hi;
}

bool
agg_time_in_range(Node *n, int64 lo_us, int64 hi_us, bool allow_inf, Node *quals)
{
	Oid			t;
	int64		vlo = MIN_TIMESTAMP,
				vhi = END_TIMESTAMP - 1;
	bool		no_lo_inf = false,
				no_hi_inf = false;

	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	if (n == NULL)
		return false;
	t = exprType(n);
	if (t == DATEOID)
	{
		const int32 min_d = DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
					max_d = TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
		const int64 dlo = lo_us / USECS_PER_DAY + (lo_us % USECS_PER_DAY > 0),
					dhi = hi_us / USECS_PER_DAY - (hi_us % USECS_PER_DAY < 0);

		return dlo <= dhi && agg_date_in_range(n, (int32) Max(dlo, min_d), (int32) Min(dhi, max_d), allow_inf, quals);
	}
	if (IsA(n, FuncExpr) && list_length(((FuncExpr *) n)->args) == 1 &&
		(((FuncExpr *) n)->funcid == F_TIMESTAMP_DATE || ((FuncExpr *) n)->funcid == F_TIMESTAMPTZ_DATE))
	{
		const int64 margin = ((FuncExpr *) n)->funcid == F_TIMESTAMPTZ_DATE ? USECS_PER_DAY : 0;
		const int64 nlo = Max(lo_us, MIN_TIMESTAMP) + margin,
					nhi = Min(hi_us, END_TIMESTAMP - 1) - margin;

		return nlo <= nhi && agg_time_in_range(linitial(((FuncExpr *) n)->args), nlo, nhi, allow_inf, quals);
	}
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;
		Timestamp	ts;

		if (c->constisnull)
			return true;
		if (c->consttype != TIMESTAMPOID && c->consttype != TIMESTAMPTZOID)
			return false;
		ts = DatumGetTimestamp(c->constvalue);
		return TIMESTAMP_NOT_FINITE(ts) ? allow_inf : ts >= lo_us && ts <= hi_us;
	}
	if (!IsA(n, Var) || (t != TIMESTAMPOID && t != TIMESTAMPTZOID) || quals == NULL)
		return false;
	foreach_ptr(Node, c, IsA(quals, List) ? (List *) quals : make_ands_implicit((Expr *) quals))
	{
		int			strat;
		Const	   *k;
		Timestamp	ts;

		if (!time_cmp_bound(c, (const Var *) n, t, &strat, &k))
			continue;
		ts = DatumGetTimestamp(k->constvalue);
		if (TIMESTAMP_NOT_FINITE(ts))
		{
			if ((strat == BTGreaterStrategyNumber && TIMESTAMP_IS_NOBEGIN(ts)) || (strat == BTGreaterEqualStrategyNumber && !TIMESTAMP_IS_NOBEGIN(ts)))
				no_lo_inf = true;
			if ((strat == BTLessStrategyNumber && TIMESTAMP_IS_NOEND(ts)) || (strat == BTLessEqualStrategyNumber && !TIMESTAMP_IS_NOEND(ts)))
				no_hi_inf = true;
			continue;
		}
		if (strat == BTEqualStrategyNumber || strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
		{
			no_lo_inf = true;
			if (strat != BTGreaterStrategyNumber || ts < PG_INT64_MAX)
				vlo = Max(vlo, ts + (strat == BTGreaterStrategyNumber));
		}
		if (strat == BTEqualStrategyNumber || strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
		{
			no_hi_inf = true;
			if (strat != BTLessStrategyNumber || ts > PG_INT64_MIN)
				vhi = Min(vhi, ts - (strat == BTLessStrategyNumber));
		}
	}
	return (allow_inf || (no_lo_inf && no_hi_inf)) && vlo <= vhi && vlo >= lo_us && vhi <= hi_us;
}

static bool
date_or_ts_safe(Oid typid, Datum val, bool check_hi)
{
	if (typid == DATEOID)
	{
		const DateADT d = DatumGetDateADT(val);

		return !DATE_NOT_FINITE(d) && d >= -2451545 + 366002 &&
			(!check_hi || d <= (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - 366002);
	}
	if (typid == TIMESTAMPOID || typid == TIMESTAMPTZOID)
	{
		const Timestamp ts = DatumGetTimestamp(val);

		return !TIMESTAMP_NOT_FINITE(ts) && ts >= MIN_TIMESTAMP + INT64CONST(366002) * USECS_PER_DAY &&
			(!check_hi || ts <= (END_TIMESTAMP - 1) - INT64CONST(366002) * USECS_PER_DAY);
	}
	return false;
}

static bool
range_expr_lower_safe(const Node *e, Oid elem_type, bool check_hi)
{
	if (e == NULL)
		return false;
	if (IsA(e, Const))
	{
		const Const *c = (const Const *) e;
		RangeType  *r;
		TypeCacheEntry *tc;
		RangeBound	lo,
					hi;
		bool		empty = false;

		if (c->constisnull)
			return false;
		r = DatumGetRangeTypeP(c->constvalue);
		tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO);
		if (tc == NULL || tc->rngelemtype == NULL || tc->rngelemtype->type_id != elem_type)
			return false;
		range_deserialize(tc, r, &lo, &hi, &empty);
		return empty || (!lo.infinite && date_or_ts_safe(elem_type, lo.val, check_hi) &&
						 (!check_hi || (!hi.infinite && date_or_ts_safe(elem_type, hi.val, true))));
	}
	if (IsA(e, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) e;
		const Const *lo;
		const Const *hi;

		if (elem_type == DATEOID && (f->funcid == F_DATERANGE_DATE_DATE || f->funcid == F_DATERANGE_DATE_DATE_TEXT) &&
			list_length(f->args) >= 2 && IsA(linitial(f->args), Const) && IsA(lsecond(f->args), Const))
		{
			lo = linitial_node(Const, f->args);
			hi = lsecond_node(Const, f->args);
			return !lo->constisnull && !hi->constisnull &&
				date_or_ts_safe(DATEOID, lo->constvalue, check_hi) && date_or_ts_safe(DATEOID, hi->constvalue, check_hi);
		}
	}
	return false;
}

static const Query *
find_cte_values_query(const Var *rv, const List *rtable, const List *queries, int *att_out)
{
	const RangeTblEntry *rte;
	const Query *q;

	if (rv->varlevelsup != 0 || rv->varno < 1 || rv->varno > (Index) list_length(rtable))
		return NULL;
	rte = rt_fetch(rv->varno, rtable);
	if (rte->rtekind == RTE_CTE && !rte->self_reference && queries != NIL && (int) rte->ctelevelsup < list_length(queries))
	{
		const Query *owner = list_nth_node(Query, queries, list_length(queries) - 1 - (int) rte->ctelevelsup);

		foreach_node(CommonTableExpr, cte, owner->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
			{
				q = castNode(Query, cte->ctequery);
				while (q != NULL && q->commandType == CMD_SELECT && q->setOperations == NULL &&
					   list_length(q->rtable) == 1 && linitial_node(RangeTblEntry, q->rtable)->rtekind == RTE_SUBQUERY)
				{
					const TargetEntry *te = get_tle_by_resno(q->targetList, rv->varattno);

					if (te == NULL || !IsA(te->expr, Var) || ((const Var *) te->expr)->varlevelsup != 0)
						return NULL;
					*att_out = ((const Var *) te->expr)->varattno;
					q = linitial_node(RangeTblEntry, q->rtable)->subquery;
					rv = (const Var *) te->expr;
				}
				if (q != NULL && q->commandType == CMD_SELECT && q->setOperations == NULL &&
					list_length(q->rtable) == 1 && linitial_node(RangeTblEntry, q->rtable)->rtekind == RTE_VALUES)
				{
					const TargetEntry *te = get_tle_by_resno(q->targetList, rv->varattno);

					if (te == NULL || !IsA(te->expr, Var) || ((const Var *) te->expr)->varlevelsup != 0)
						return NULL;
					*att_out = ((const Var *) te->expr)->varattno;
					return q;
				}
				return NULL;
			}
	}
	if (rte->rtekind == RTE_VALUES)
	{
		*att_out = rv->varattno;
		return NULL;
	}
	return NULL;
}

static bool
values_col_ranges_safe(const RangeTblEntry *vrte, int attno, Oid elem_type, bool check_hi)
{
	if (vrte->rtekind != RTE_VALUES || attno < 1)
		return false;
	foreach_ptr(List, row, vrte->values_lists)
		if (attno > list_length(row) || !range_expr_lower_safe((const Node *) list_nth(row, attno - 1), elem_type, check_hi))
			return false;
	return vrte->values_lists != NIL;
}

static bool
interval_const_small(const Node *e)
{
	const Const *c = (const Const *) e;
	const Interval *iv;

	if (e == NULL || !IsA(e, Const) || c->consttype != INTERVALOID)
		return false;
	if (c->constisnull)
		return true;
	iv = DatumGetIntervalP(c->constvalue);
	return !INTERVAL_NOT_FINITE(iv) && iv->month >= -1200 && iv->month <= 1200 &&
		iv->day >= -36600 && iv->day <= 36600 &&
		iv->time >= -INT64CONST(36600) * USECS_PER_DAY && iv->time <= INT64CONST(36600) * USECS_PER_DAY;
}

static bool
interval_small_safe(const Node *e, List *rtable, List *queries)
{
	const Var  *v;
	int			att = 0;
	const Query *vq;
	const RangeTblEntry *vrte = NULL;

	if (interval_const_small(e))
		return true;
	if (e == NULL || !IsA(e, Var))
		return false;
	v = (const Var *) e;
	if (v->varlevelsup != 0)
		return false;
	vq = find_cte_values_query(v, rtable, queries, &att);
	if (vq != NULL && vq->rtable != NIL)
		vrte = linitial_node(RangeTblEntry, vq->rtable);
	else if (vq == NULL && att > 0 && v->varno >= 1 && v->varno <= (Index) list_length(rtable))
		vrte = rt_fetch(v->varno, rtable);
	if (vrte == NULL || vrte->rtekind != RTE_VALUES || att < 1 || vrte->values_lists == NIL)
		return false;
	foreach_ptr(List, row, vrte->values_lists)
		if (att > list_length(row) || !interval_const_small((const Node *) list_nth(row, att - 1)))
			return false;
	return true;
}

bool
agg_ts_arg_safe_in_quals(const Node *ts_arg, Node *quals, List *rtable, List *queries, bool check_hi)
{
	const Var  *v;
	bool		have_lo = false,
				have_hi = false;

	while (ts_arg != NULL)
	{
		if (IsA(ts_arg, RelabelType))
			ts_arg = (const Node *) ((const RelabelType *) ts_arg)->arg;
		else if (IsA(ts_arg, FuncExpr) &&
				 (((const FuncExpr *) ts_arg)->funcid == F_TIMESTAMPTZ_DATE || ((const FuncExpr *) ts_arg)->funcid == F_TIMESTAMP_DATE ||
				  ((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMPTZ || ((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMP) &&
				 list_length(((const FuncExpr *) ts_arg)->args) == 1)
		{
			if (((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMPTZ || ((const FuncExpr *) ts_arg)->funcid == F_DATE_TIMESTAMP)
				check_hi = true;
			ts_arg = (const Node *) linitial(((const FuncExpr *) ts_arg)->args);
		}
		else if (IsA(ts_arg, FuncExpr) &&
				 (((const FuncExpr *) ts_arg)->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP || ((const FuncExpr *) ts_arg)->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ) &&
				 list_length(((const FuncExpr *) ts_arg)->args) == 2 && IsA(linitial(((const FuncExpr *) ts_arg)->args), Const))
		{
			check_hi = true;
			ts_arg = (const Node *) lsecond(((const FuncExpr *) ts_arg)->args);
		}
		else
			break;
	}
	if (ts_arg == NULL || !IsA(ts_arg, Var) || quals == NULL)
		return false;
	v = (const Var *) ts_arg;
	if (v->varlevelsup != 0)
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		const OpExpr *op;
		const Node *l,
				   *r;
		Oid			fid;

		if (!IsA(c, OpExpr) || list_length(((const OpExpr *) c)->args) != 2)
			continue;
		op = (const OpExpr *) c;
		l = linitial(op->args);
		r = lsecond(op->args);
		fid = get_opcode(op->opno);
		if (fid == F_ELEM_CONTAINED_BY_RANGE && equal(l, v))
		{
			if (range_expr_lower_safe(r, v->vartype, check_hi))
				return true;
			if (IsA(r, Var))
			{
				const Var  *rv = (const Var *) r;
				int			att = 0;
				const Query *vq = find_cte_values_query(rv, rtable, queries, &att);

				if (vq != NULL && vq->rtable != NIL && values_col_ranges_safe(linitial_node(RangeTblEntry, vq->rtable), att, v->vartype, check_hi))
					return true;
				if (vq == NULL && att > 0 && rv->varlevelsup == 0 && rv->varno >= 1 && rv->varno <= (Index) list_length(rtable) &&
					values_col_ranges_safe(rt_fetch(rv->varno, rtable), att, v->vartype, check_hi))
					return true;
			}
		}
		if (equal(l, v) && IsA(r, Const) && !((const Const *) r)->constisnull &&
			(fid == F_DATE_GE || fid == F_DATE_GT || fid == F_DATE_EQ ||
			 fid == F_TIMESTAMP_GE || fid == F_TIMESTAMP_GT || fid == F_TIMESTAMP_EQ ||
			 fid == F_TIMESTAMPTZ_GE || fid == F_TIMESTAMPTZ_GT || fid == F_TIMESTAMPTZ_EQ) &&
			date_or_ts_safe(((const Const *) r)->consttype, ((const Const *) r)->constvalue, check_hi))
		{
			have_lo = true;
			if (fid == F_DATE_EQ || fid == F_TIMESTAMP_EQ || fid == F_TIMESTAMPTZ_EQ)
				have_hi = true;
		}
		if (equal(r, v) && IsA(l, Const) && !((const Const *) l)->constisnull &&
			(fid == F_DATE_LE || fid == F_DATE_LT || fid == F_DATE_EQ ||
			 fid == F_TIMESTAMP_LE || fid == F_TIMESTAMP_LT || fid == F_TIMESTAMP_EQ ||
			 fid == F_TIMESTAMPTZ_LE || fid == F_TIMESTAMPTZ_LT || fid == F_TIMESTAMPTZ_EQ) &&
			date_or_ts_safe(((const Const *) l)->consttype, ((const Const *) l)->constvalue, check_hi))
		{
			have_hi = true;
			if (fid == F_DATE_EQ || fid == F_TIMESTAMP_EQ || fid == F_TIMESTAMPTZ_EQ)
				have_lo = true;
		}
		if (have_lo && (!check_hi || have_hi))
			return true;
	}
	return false;
}

bool
agg_date_op_safe(const char *name, List *args, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)
{
	if ((strcmp(name, "date_timestamp") == 0 || strcmp(name, "date_timestamptz") == 0) && list_length(args) == 1)
	{
		const int32 margin = strcmp(name, "date_timestamptz") == 0 ? 1 : 0;

		return ignore_bc_trunc ||
			agg_date_in_range(linitial(args), (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + margin,
							  (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - margin, true, quals) ||
			agg_ts_arg_safe_in_quals(linitial(args), quals, rtable, queries, true);
	}
	if ((strcmp(name, "date_pl_interval") == 0 || strcmp(name, "date_mi_interval") == 0 || strcmp(name, "interval_pl_date") == 0) && list_length(args) == 2)
	{
		const bool	iv_first = strcmp(name, "interval_pl_date") == 0;
		const Node *d = iv_first ? lsecond(args) : linitial(args);
		const Node *iv = iv_first ? linitial(args) : lsecond(args);

		return interval_small_safe(iv, rtable, queries) && agg_ts_arg_safe_in_quals(d, quals, rtable, queries, true);
	}
	if ((strcmp(name, "date_pli") == 0 || strcmp(name, "date_mii") == 0 || strcmp(name, "integer_pl_date") == 0) && list_length(args) == 2)
	{
		const bool	int_first = strcmp(name, "integer_pl_date") == 0;
		const Const *k = int_first ? linitial(args) : lsecond(args);
		Node	   *d = int_first ? lsecond(args) : linitial(args);
		int64		delta;
		const int32 min_d = DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE,
					max_d = DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1;
		int64		lo,
					hi;

		if (!IsA(k, Const) || k->consttype != INT4OID)
			return false;
		if (k->constisnull)
			return true;
		delta = strcmp(name, "date_mii") == 0 ? -(int64) DatumGetInt32(k->constvalue) : (int64) DatumGetInt32(k->constvalue);
		lo = Max((int64) min_d, (int64) min_d - delta);
		hi = Min((int64) max_d, (int64) max_d - delta);
		return lo <= hi && agg_date_in_range(d, (int32) lo, (int32) hi, true, quals);
	}
	return false;
}
