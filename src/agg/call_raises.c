/*
 * agg/call_raises.c - whether a builtin function raises for some values of its arguments (agg/call_raises.h): by its name or C symbol (a zero divisor, an overflow, a text that is no
 * number, date or pattern, a JSON path, a range whose bounds are out of order or not contiguous), or by a value it compares by a comparison of a user's: a range of a user's type, or an
 * array or composite of one; the nodes that raise by themselves, and the support functions a hashed sub-plan calls
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/call_raises.h"
#include "agg/int_bounds.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"

/* an integer division or remainder by a constant other than 0 and -1 (the overflow of the smallest value) cannot raise */
static bool
safe_int_divisor(const char *name, List *args)
{
	Const	   *k;

	if (strncmp(name, "int", 3) != 0 || (!strstr(name, "div") && !strstr(name, "mod")) || list_length(args) != 2)
		return false;
	k = (Const *) lsecond(args);
	if (!IsA(k, Const) || k->constisnull || (k->consttype != INT2OID && k->consttype != INT4OID && k->consttype != INT8OID))
		return false;
	return k->consttype == INT2OID ? DatumGetInt16(k->constvalue) != 0 && DatumGetInt16(k->constvalue) != -1 :
		k->consttype == INT4OID ? DatumGetInt32(k->constvalue) != 0 && DatumGetInt32(k->constvalue) != -1 :
		DatumGetInt64(k->constvalue) != 0 && DatumGetInt64(k->constvalue) != -1;
}

/* a jsonpath item that raises for some document in lax mode: arithmetic, an item method, a variable, a subscript */
static bool
jsp_raises(JsonPathItem *v)
{
	JsonPathItem a;

	switch (v->type)
	{
		case jpiRoot:
		case jpiCurrent:
		case jpiKey:
		case jpiAnyArray:
		case jpiAnyKey:
		case jpiAny:
		case jpiNull:
		case jpiString:
		case jpiNumeric:
		case jpiBool:
			break;
		case jpiAnd:
		case jpiOr:
		case jpiEqual:
		case jpiNotEqual:
		case jpiLess:
		case jpiGreater:
		case jpiLessOrEqual:
		case jpiGreaterOrEqual:
		case jpiStartsWith:
			jspGetLeftArg(v, &a);
			if (jsp_raises(&a))
				return true;
			jspGetRightArg(v, &a);
			if (jsp_raises(&a))
				return true;
			break;
		case jpiNot:
		case jpiIsUnknown:
		case jpiExists:
		case jpiFilter:
			jspGetArg(v, &a);
			if (jsp_raises(&a))
				return true;
			break;
		default:
			return true;
	}
	return jspGetNext(v, &a) && jsp_raises(&a);
}

/*
 * jsonb_path_exists and the queries raise on vars that are no object even when silent; else, unless silent, only on a structural error of a strict path or an item that raises (jsp_raises): a
 * constant lax path of comparisons raises for no document
 */
static bool
path_call_raises(List *args)
{
	const Const *path = list_length(args) >= 2 ? lsecond(args) : NULL;
	const Const *vars = list_length(args) >= 3 ? lthird(args) : NULL;
	const Const *silent = list_length(args) >= 4 ? lfourth(args) : NULL;
	const bool	no_object = vars != NULL && !(IsA(vars, Const) && (vars->constisnull || JB_ROOT_IS_OBJECT(DatumGetJsonbP(vars->constvalue))));
	const bool	quiet = silent != NULL && IsA(silent, Const) && !silent->constisnull && DatumGetBool(silent->constvalue);
	const bool	lax = path != NULL && IsA(path, Const) && !path->constisnull && (DatumGetJsonPathP(path->constvalue)->header & JSONPATH_LAX);
	JsonPathItem v;

	if (lax)
		jspInit(&v, DatumGetJsonPathP(path->constvalue));
	return no_object || (!quiet && (!lax || jsp_raises(&v)));
}

/* split_part raises for a field position of 0 */
static bool
field_raises(List *args)
{
	const Const *k = list_length(args) == 3 ? lthird(args) : NULL;

	return k == NULL || !IsA(k, Const) || (!k->constisnull && DatumGetInt32(k->constvalue) == 0);
}

static bool
name_raises(const char *name, List *args, Node *quals, List *rtable)
{
	static const char *const names[] = {"int2div", "int4div", "int8div", "int24div", "int42div", "int28div", "int82div", "int48div", "int84div",
		"int2mod", "int4mod", "int8mod", "numeric_div", "numeric_mod", "numeric_div_trunc", "float8div", "float4div", "float48div",
		"float84div", "float4pl", "float4mi", "float4mul", "float8pl", "float8mi", "float8mul", "float48pl", "float48mi", "float48mul",
		"float84pl", "float84mi", "float84mul", "dpow", "numeric_power", "dexp", "numeric_exp", "dlog1", "dlog10", "numeric_ln",
		"numeric_log", "dsqrt", "numeric_sqrt", "dcbrt", "acos", "asin", "acosh", "atanh", "int84", "int82", "i4toi2", "dtoi2", "dtoi4",
		"dtoi8", "ftoi2", "ftoi4", "ftoi8", "dtof", "numeric_int2", "numeric_int4", "numeric_int8", "numeric_float4", "numeric_float8",
		"jsonb_int2", "jsonb_int4", "jsonb_int8", "jsonb_float4", "jsonb_float8", "jsonb_numeric", "jsonb_bool", "jsonb_array_length",
		"date_bin", "timestamp_bin", "timestamptz_bin", "to_date", "to_timestamp", "float8_timestamptz", "to_number", "numeric_to_number",
		"textregexeq", "textregexne", "texticregexeq", "texticregexne", "nameregexeq", "nameregexne", "nameicregexeq", "nameicregexne",
		"regexp_match", "regexp_matches", "regexp_replace", "textregexreplace", "textregexreplace_noopt", "regexp_like", "regexp_count",
		"regexp_instr", "regexp_substr", "regexp_split_to_array", "textregexsubstr", "range_union", "range_minus", "range_constructor2",
		"range_constructor3", "multirange_constructor2", "nextval", "currval", "setval", "lastval", "set_config", "pg_notify"};

	if (strncmp(name, "pg_advisory_", 12) == 0 || strncmp(name, "pg_try_advisory_", 16) == 0)
		return true;
	if (strncmp(name, "jsonb_path_", 11) == 0)
		return strstr(name, "_opr") == NULL && (strncmp(name + 11, "match", 5) == 0 || path_call_raises(args));
	for (int i = 0; i < lengthof(names); i++)
		if (strcmp(name, names[i]) == 0)
			return !safe_int_divisor(name, args);
	return agg_int_op_overflows(name, args, quals, rtable) || (strcmp(name, "numeric") == 0 && list_length(args) == 2) || (strcmp(name, "substring") == 0 && list_length(args) == 3) ||
		(strcmp(name, "split_part") == 0 && field_raises(args)) || (strcmp(name, "generate_series") == 0 && agg_series_raises(args)) ||
		((strcmp(name, "text_substr") == 0 || strcmp(name, "bytea_substr") == 0) && !agg_int_const_in(llast(args), 0, PG_INT32_MAX, true));
}

/* a range or multirange of a user's type (of a domain too): a builtin that returns one constructs it by the comparison of its subtype */
static bool
user_range(Oid type)
{
	Oid			t = getBaseType(type);

	return t >= FirstNormalObjectId && (type_is_range(t) || type_is_multirange(t));
}

/* the levels of arrays, ranges and composites user_compared looks into: deeper, a value is taken for one that runs a user's comparison */
#define COMPARED_DEPTH 8

/*
 * a value (of a domain too) a builtin function compares by a comparison of a user's: a range or multirange of a user's type, whose subtype's comparison it runs, or an array or
 * composite that holds one or a value of any type of a user's but an enum (whose order is builtin); a record, whose members are not known, may hold one
 */
static bool
user_compared(Oid type, int depth)
{
	Oid			t = getBaseType(type);
	Oid			elem = get_element_type(t);
	TupleDesc	td;
	bool		r = false;

	if (t == RECORDOID || depth > COMPARED_DEPTH)
		return true;
	if (OidIsValid(elem))
		return user_compared(elem, depth + 1);
	if (type_is_multirange(t))
		t = get_multirange_range(t);
	if (get_typtype(t) != TYPTYPE_COMPOSITE)
		return t >= FirstNormalObjectId && (type_is_range(t) || (depth > 0 && get_typtype(t) != TYPTYPE_ENUM));
	td = lookup_rowtype_tupdesc(t, -1);
	for (int i = 0; i < td->natts && !r; i++)
		r = !TupleDescAttr(td, i)->attisdropped && user_compared(TupleDescAttr(td, i)->atttypid, depth + 1);
	ReleaseTupleDesc(td);
	return r;
}

bool
agg_node_raises_itself(Node *n)
{
	Oid			elem;

	switch (nodeTag(n))
	{
		case T_CoerceToDomain:
		case T_JsonExpr:
		case T_JsonConstructorExpr:
		case T_XmlExpr:
		case T_TableFunc:
		case T_NextValueExpr:
			return true;
		case T_CoerceViaIO:
			return agg_cast_raises((CoerceViaIO *) n);
		case T_ArrayExpr:
			return ((ArrayExpr *) n)->multidims;
		case T_SubscriptingRef:
			return ((SubscriptingRef *) n)->refassgnexpr != NULL || get_typsubscript(((SubscriptingRef *) n)->refcontainertype, &elem) >= FirstNormalObjectId;
		default:
			return false;
	}
}

bool
agg_hashed_test_may_raise(PlannerInfo *root, SubPlan *sp)
{
	bool		raises = false;

	foreach_node(OpExpr, op, is_andclause(sp->testexpr) ? ((BoolExpr *) sp->testexpr)->args : list_make1(sp->testexpr))
	{
		Node	   *rhs = lsecond(op->args);
		Oid			lhash,
					rhash,
					rhs_eq;

		set_opfuncid(op);
		raises |= !get_op_hash_functions(op->opno, &lhash, &rhash) || !get_compatible_hash_operators(op->opno, NULL, &rhs_eq) ||
			agg_planned_support_call_may_raise(root, get_opcode(rhs_eq), list_make2(rhs, rhs), BOOLOID, op->inputcollid) ||
			agg_planned_support_call_may_raise(root, rhash, list_make1(rhs), INT4OID, op->inputcollid);
	}
	return raises;
}

bool
agg_type_user_compared(Oid type)
{
	return user_compared(type, 0);
}

bool
agg_builtin_call_raises(const char *name, const char *src, List *args, Oid result, Node *quals, List *rtable)
{
	bool		raises = user_range(result) || name_raises(name, args, quals, rtable) || name_raises(src, args, quals, rtable);

	foreach_ptr(Node, a, args)
		raises |= user_compared(exprType(a), 0);
	return raises;
}
