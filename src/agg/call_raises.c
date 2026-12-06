/*
 * agg/call_raises.c - whether a builtin function raises for some values of its arguments (agg/call_raises.h): by its name or C symbol (a zero divisor, an overflow, a text that is no
 * number, date or pattern, a JSON path, a range whose bounds are out of order or not contiguous), or by a range or multirange of a user's type, whose subtype's comparison it runs
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/lsyscache.h"

#include "agg/call_raises.h"
#include "agg/int_bounds.h"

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
		"range_constructor3", "multirange_constructor2"};

	if (strncmp(name, "jsonb_path_", 11) == 0)
		return strstr(name, "_opr") == NULL && (strncmp(name + 11, "match", 5) == 0 || path_call_raises(args));
	for (int i = 0; i < lengthof(names); i++)
		if (strcmp(name, names[i]) == 0)
			return !safe_int_divisor(name, args);
	return agg_int_op_overflows(name, args, quals, rtable) || (strcmp(name, "numeric") == 0 && list_length(args) == 2) || (strcmp(name, "substring") == 0 && list_length(args) == 3) ||
		(strcmp(name, "split_part") == 0 && field_raises(args)) || (strcmp(name, "generate_series") == 0 && agg_series_raises(args)) ||
		((strcmp(name, "text_substr") == 0 || strcmp(name, "bytea_substr") == 0) && !agg_int_const_in(llast(args), 0, PG_INT32_MAX, true));
}


/* a range or multirange of a user's type (of a domain too): a builtin range function compares its bounds by the subtype's comparison, which may raise */
static bool
user_range(Oid type)
{
	Oid			t = getBaseType(type);

	return t >= FirstNormalObjectId && (type_is_range(t) || type_is_multirange(t));
}

bool
agg_builtin_call_raises(const char *name, const char *src, List *args, Oid result, Node *quals, List *rtable)
{
	bool		raises = user_range(result) || name_raises(name, args, quals, rtable) || name_raises(src, args, quals, rtable);

	foreach_ptr(Node, a, args)
		raises |= user_range(exprType(a));
	return raises;
}
