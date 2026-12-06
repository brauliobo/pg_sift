/*
 * agg/int_bounds.c - the range of the values an integer expression takes, from its constants (agg/int_bounds.h): a constant, generate_series of constant
 * bounds, a remainder by a constant, a widening cast, and sums, differences and products of those; any other expression of an integer type takes all the
 * values of its type (x + 0, x * 1), and x - x of no volatile x is 0. An operation whose result range stays in its type does not overflow.
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "optimizer/optimizer.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/int_bounds.h"

typedef struct Range
{
	int64		lo;
	int64		hi;
} Range;

static bool range_of(Node *n, Range *r);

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
op_range(const char *op, List *args, Range *r)
{
	Range		a,
				b;
	int64		p[4];
	bool		over = false;

	if (strcmp(op, "mod") == 0 && list_length(args) == 2 && IsA(lsecond(args), Const) && range_of(lsecond(args), &b) && b.lo != 0 && b.lo != PG_INT64_MIN)
	{
		*r = (Range) {-(i64abs(b.lo) - 1), i64abs(b.lo) - 1};
		return true;
	}
	if (!range_of(linitial(args), &a) || (list_length(args) == 2 && !range_of(lsecond(args), &b)))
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
call_range(Oid fid, List *args, Range *r)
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
		if (!IsA(linitial(args), Const) || !IsA(lsecond(args), Const) || !range_of(linitial(args), &a) || !range_of(lsecond(args), &b))
			return false;
		*r = (Range) {Min(a.lo, b.lo), Max(a.hi, b.hi)};
		return true;
	}
	if (fid == F_INT8_INT4 || fid == F_INT8_INT2 || fid == F_INT4_INT2)
		return range_of(linitial(args), r);
	name = get_func_name(fid);
	ok = name != NULL && int_op(name, &op) != 0 && op_range(op, args, r);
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

static bool
range_of(Node *n, Range *r)
{
	if (IsA(n, RelabelType))
		return range_of((Node *) ((RelabelType *) n)->arg, r);
	if (IsA(n, Const) && (((Const *) n)->consttype == INT2OID || ((Const *) n)->consttype == INT4OID || ((Const *) n)->consttype == INT8OID))
	{
		const Const *c = (const Const *) n;
		const int64 v = c->constisnull ? 0 : c->consttype == INT2OID ? DatumGetInt16(c->constvalue) : c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);

		*r = (Range) {v, v};
		return true;
	}
	if ((IsA(n, FuncExpr) && call_range(((FuncExpr *) n)->funcid, ((FuncExpr *) n)->args, r)) ||
		(IsA(n, OpExpr) && call_range(get_opcode(((OpExpr *) n)->opno), ((OpExpr *) n)->args, r)))
		return true;
	return type_range(exprType(n), r);
}

bool
agg_int_op_overflows(const char *name, List *args)
{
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
	return hit && !(op_range(op, args, &r) && r.lo >= -max - 1 && r.hi <= max);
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
