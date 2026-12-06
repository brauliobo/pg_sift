/*
 * agg/call_raises.c - whether a builtin function raises for some values of its arguments (agg/call_raises.h): by its name or C symbol (a zero divisor, an overflow, a text that is no
 * number, date or pattern, a JSON path, a range whose bounds are out of order or not contiguous), or by a value it compares by a comparison of a user's: a range of a user's type, or an
 * array or composite of one, or a composite of its own comparison; the nodes and scans that raise by themselves, the support functions a hashed sub-plan or a hash or merge join by an operator
 * of a user's calls, and the equalities PostgreSQL may derive from a family of a user's
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_amop.h"
#include "catalog/pg_amproc.h"
#include "catalog/pg_class.h"
#include "catalog/pg_opfamily.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "mb/pg_wchar.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "parser/parsetree.h"
#include "regex/regex.h"
#include "utils/catcache.h"
#include "utils/date.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/call_raises.h"
#include "agg/int_bounds.h"
#include "agg/qual/step.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/catmemo.h"
#include "core/dispatch.h"
#include "core/host.h"
#include "utils/fmgroids.h"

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
date_or_ts_safe(Oid typid, Datum val)
{
	if (typid == DATEOID)
	{
		const DateADT d = DatumGetDateADT(val);

		return !DATE_NOT_FINITE(d) && d >= -2451545 + 366002;
	}
	if (typid == TIMESTAMPOID || typid == TIMESTAMPTZOID)
	{
		const Timestamp ts = DatumGetTimestamp(val);

		return !TIMESTAMP_NOT_FINITE(ts) && ts >= MIN_TIMESTAMP + INT64CONST(366002) * USECS_PER_DAY;
	}
	return false;
}

static bool
range_expr_lower_safe(const Node *e, Oid elem_type)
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
		return empty || (!lo.infinite && date_or_ts_safe(elem_type, lo.val));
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
				date_or_ts_safe(DATEOID, lo->constvalue) && date_or_ts_safe(DATEOID, hi->constvalue);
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
values_col_ranges_safe(const RangeTblEntry *vrte, int attno, Oid elem_type)
{
	if (vrte->rtekind != RTE_VALUES || attno < 1)
		return false;
	foreach_ptr(List, row, vrte->values_lists)
		if (attno > list_length(row) || !range_expr_lower_safe((const Node *) list_nth(row, attno - 1), elem_type))
			return false;
	return vrte->values_lists != NIL;
}

static bool
ts_arg_safe_in_quals(const Node *ts_arg, Node *quals, List *rtable, List *queries)
{
	const Var  *v;

	while (ts_arg != NULL)
	{
		if (IsA(ts_arg, RelabelType))
			ts_arg = (const Node *) ((const RelabelType *) ts_arg)->arg;
		else if (IsA(ts_arg, FuncExpr) &&
				 (((const FuncExpr *) ts_arg)->funcid == F_TIMESTAMPTZ_DATE || ((const FuncExpr *) ts_arg)->funcid == F_TIMESTAMP_DATE) &&
				 list_length(((const FuncExpr *) ts_arg)->args) == 1)
			ts_arg = (const Node *) linitial(((const FuncExpr *) ts_arg)->args);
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
			if (range_expr_lower_safe(r, v->vartype))
				return true;
			if (IsA(r, Var))
			{
				const Var  *rv = (const Var *) r;
				int			att = 0;
				const Query *vq = find_cte_values_query(rv, rtable, queries, &att);

				if (vq != NULL && vq->rtable != NIL && values_col_ranges_safe(linitial_node(RangeTblEntry, vq->rtable), att, v->vartype))
					return true;
				if (vq == NULL && att > 0 && rv->varlevelsup == 0 && rv->varno >= 1 && rv->varno <= (Index) list_length(rtable) &&
					values_col_ranges_safe(rt_fetch(rv->varno, rtable), att, v->vartype))
					return true;
			}
		}
		if (equal(l, v) && IsA(r, Const) && !((const Const *) r)->constisnull &&
			(fid == F_DATE_GE || fid == F_DATE_GT || fid == F_DATE_EQ ||
			 fid == F_TIMESTAMP_GE || fid == F_TIMESTAMP_GT || fid == F_TIMESTAMP_EQ ||
			 fid == F_TIMESTAMPTZ_GE || fid == F_TIMESTAMPTZ_GT || fid == F_TIMESTAMPTZ_EQ) &&
			date_or_ts_safe(((const Const *) r)->consttype, ((const Const *) r)->constvalue))
			return true;
		if (equal(r, v) && IsA(l, Const) && !((const Const *) l)->constisnull &&
			(fid == F_DATE_LE || fid == F_DATE_LT || fid == F_DATE_EQ ||
			 fid == F_TIMESTAMP_LE || fid == F_TIMESTAMP_LT || fid == F_TIMESTAMP_EQ ||
			 fid == F_TIMESTAMPTZ_LE || fid == F_TIMESTAMPTZ_LT || fid == F_TIMESTAMPTZ_EQ) &&
			date_or_ts_safe(((const Const *) l)->consttype, ((const Const *) l)->constvalue))
			return true;
	}
	return false;
}

/* date_trunc and date_part raise unless the field is a valid constant (or NULL, as strict) on a timestamp/timestamptz, the 3-arg timezone is a valid constant, and any trunc unit that can move below MIN_TIMESTAMP has a safe in-range constant or bounded expression */
static bool
cal_unit_raises(const char *src, List *args, bool part, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)
{
	static const char *const base[] = {"microsecond", "microseconds", "millisecond", "milliseconds", "second", "seconds",
		"minute", "minutes", "hour", "hours", "day", "days", "week", "weeks", "month", "months", "quarter", "quarters",
		"year", "years", "decade", "decades", "century", "centuries", "millennium", "millennia"};
	static const char *const pext[] = {"epoch", "dow", "isodow", "doy", "isoyear", "julian", "timezone", "timezone_hour", "timezone_minute"};
	const Const *u = list_length(args) >= 1 ? linitial(args) : NULL;
	const Const *z = !part && list_length(args) == 3 ? lthird(args) : NULL;
	char	   *s;
	int			idx = -1;
	bool		ok = false;

	if (strcmp(src, "timestamp_trunc") != 0 && strcmp(src, "timestamptz_trunc") != 0 && strcmp(src, "timestamptz_trunc_zone") != 0 &&
		strcmp(src, "timestamp_part") != 0 && strcmp(src, "timestamptz_part") != 0)
		return true;
	if (list_length(args) < 2 || list_length(args) > (part ? 2 : 3) || u == NULL || !IsA(u, Const))
		return true;
	if (u->constisnull)
		return false;
	if (u->consttype != TEXTOID)
		return true;
	s = TextDatumGetCString(u->constvalue);
	for (int i = 0; i < lengthof(base) && !ok; i++)
		if (pg_strcasecmp(s, base[i]) == 0)
		{
			ok = true;
			idx = i;
		}
	for (int i = 0; part && i < lengthof(pext) - (strcmp(src, "timestamptz_part") == 0 ? 0 : 3) && !ok; i++)
		ok = pg_strcasecmp(s, pext[i]) == 0;
	pfree(s);
	if (!ok)
		return true;
	if (z != NULL)
	{
		if (!IsA(z, Const))
			return true;
		if (z->constisnull)
			return false;
		if (z->consttype != TEXTOID)
			return true;
		s = TextDatumGetCString(z->constvalue);
		ok = sift_agg_resolve_tz(s) != NULL;
		pfree(s);
		if (!ok)
			return true;
	}
	if (!ignore_bc_trunc && !part && idx >= (strcmp(src, "timestamp_trunc") == 0 ? 14 : 6))
		return !ts_arg_safe_in_quals(lsecond(args), quals, rtable, queries) &&
			!agg_time_in_range(lsecond(args), MIN_TIMESTAMP + INT64CONST(366002) * USECS_PER_DAY, END_TIMESTAMP - 1, true, quals);
	return false;
}

/* current_setting raises unless the name is a non-privileged, non-placeholder built-in setting that exists (missing_ok=true still throws 42501 on privileged settings) */
static bool
setting_raises(List *args)
{
	const Const *name = list_length(args) >= 1 ? linitial(args) : NULL;
	char	   *s;
	bool		safe;

	if (name == NULL || !IsA(name, Const) || name->constisnull || name->consttype != TEXTOID)
		return true;
	s = TextDatumGetCString(name->constvalue);
	safe = GetConfigOption(s, true, false) != NULL &&
		(GetConfigOptionFlags(s, true) & (GUC_SUPERUSER_ONLY | GUC_NO_SHOW_ALL | GUC_CUSTOM_PLACEHOLDER)) == 0;
	pfree(s);
	return !safe;
}

/* json[b]_build_object raises on an odd argument list, a NULL/non-constant key, or a value whose JSON conversion may raise */
static bool
build_object_raises(List *args)
{
	int			i = 0;

	if (list_length(args) % 2 != 0)
		return true;
	foreach_ptr(Node, a, args)
	{
		const Oid	t = getBaseType(exprType(a));

		if (i % 2 == 0)
		{
			const Const *k = (const Const *) a;

			if (!IsA(k, Const) || k->constisnull ||
				(t != TEXTOID && t != VARCHAROID && t != UNKNOWNOID && t != INT2OID && t != INT4OID && t != INT8OID && t != BOOLOID))
				return true;
		}
		else if (t != TEXTOID && t != VARCHAROID && t != UNKNOWNOID && t != BOOLOID && t != INT2OID && t != INT4OID && t != INT8OID &&
				 t != DATEOID && t != TIMESTAMPOID && t != TIMESTAMPTZOID && t != UUIDOID && t != JSONBOID)
			return true;
		i++;
	}
	return false;
}

/* date + int4, date - int4, int4 + date, date::timestamp, date::timestamptz cannot raise when bounded in range by quals */
static bool
date_op_safe(const char *name, List *args, Node *quals)
{
	if ((strcmp(name, "date_timestamp") == 0 || strcmp(name, "date_timestamptz") == 0) && list_length(args) == 1)
	{
		const int32 margin = strcmp(name, "date_timestamptz") == 0 ? 1 : 0;

		return agg_date_in_range(linitial(args), (DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) + margin,
								 (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - margin, true, quals);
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

static bool
name_raises(const char *name, List *args, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)
{
	static const char *const names[] = {"int2div", "int4div", "int8div", "int24div", "int42div", "int28div", "int82div", "int48div", "int84div",
		"int2mod", "int4mod", "int8mod", "numeric_div", "numeric_mod", "numeric_div_trunc", "float8div", "float4div", "float48div",
		"float84div", "float4pl", "float4mi", "float4mul", "float8pl", "float8mi", "float8mul", "float48pl", "float48mi", "float48mul",
		"float84pl", "float84mi", "float84mul", "dpow", "numeric_power", "dexp", "numeric_exp", "dlog1", "dlog10", "numeric_ln",
		"numeric_log", "dsqrt", "numeric_sqrt", "dcbrt", "acos", "asin", "acosh", "atanh", "int84", "int82", "i4toi2", "dtoi2", "dtoi4",
		"dtoi8", "ftoi2", "ftoi4", "ftoi8", "dtof", "numeric_int2", "numeric_int4", "numeric_int8", "numeric_float4", "numeric_float8",
		"jsonb_int2", "jsonb_int4", "jsonb_int8", "jsonb_float4", "jsonb_float8", "jsonb_numeric", "jsonb_bool", "jsonb_array_length",
		"json_array_length", "date_bin", "timestamp_bin", "timestamptz_bin", "to_date", "to_timestamp", "float8_timestamptz", "to_number",
		"numeric_to_number", "make_date", "make_time", "make_timestamp", "make_timestamptz", "make_interval", "decode", "get_byte",
		"set_byte", "get_bit", "set_bit", "width_bucket", "textregexeq", "textregexne", "texticregexeq", "texticregexne", "nameregexeq",
		"nameregexne", "nameicregexeq", "nameicregexne", "regexp_match", "regexp_matches", "regexp_replace", "textregexreplace",
		"textregexreplace_noopt", "regexp_like", "regexp_count", "regexp_instr", "regexp_substr", "regexp_split_to_array",
		"textregexsubstr", "range_union", "range_minus", "range_constructor2", "range_constructor3", "multirange_constructor2", "nextval",
		"currval", "setval", "lastval", "set_config", "pg_notify", "pg_convert", "pg_convert_from", "pg_convert_to",
		"pg_current_xact_id", "txid_current", "chr", "jsonb_object", "json_object",
		"date_pli", "date_mii", "integer_pl_date", "date_mi", "date_pl_interval", "date_mi_interval", "interval_pl_date",
		"date_timestamp", "date_timestamptz", "datetime_timestamp", "datetimetz_timestamptz", "timedate_pl", "timetzdate_pl",
		"timestamp_pl_interval", "timestamp_mi_interval", "interval_pl_timestamp", "timestamp_mi", "timestamp_timestamptz",
		"timestamp_zone", "timestamp_izone", "timestamp_at_local", "overlaps_timestamp",
		"timestamptz_pl_interval", "timestamptz_mi_interval", "interval_pl_timestamptz", "timestamptz_pl_interval_at_zone",
		"timestamptz_mi_interval_at_zone", "timestamptz_mi", "timestamptz_timestamp", "timestamptz_zone", "timestamptz_izone",
		"timestamptz_at_local", "timetz_zone",
		"interval_pl", "interval_mi", "interval_um", "interval_mul", "interval_div", "mul_d_interval",
		"justify_days", "justify_hours", "justify_interval", "interval_justify_days", "interval_justify_hours",
		"interval_justify_interval", "interval_time"};

	if (strncmp(name, "pg_advisory_", 12) == 0 || strncmp(name, "pg_try_advisory_", 16) == 0)
		return true;
	if (strncmp(name, "jsonb_path_", 11) == 0)
		return strstr(name, "_opr") == NULL && (strncmp(name + 11, "match", 5) == 0 || path_call_raises(args));
	for (int i = 0; i < lengthof(names); i++)
		if (strcmp(name, names[i]) == 0)
			return !safe_int_divisor(name, args) && !date_op_safe(name, args, quals);
	return agg_int_op_overflows(name, args, quals, rtable) || (strcmp(name, "numeric") == 0 && list_length(args) == 2) || (strcmp(name, "substring") == 0 && list_length(args) == 3) ||
		(strcmp(name, "split_part") == 0 && field_raises(args)) || (strcmp(name, "generate_series") == 0 && agg_series_raises(args)) ||
		(strcmp(name, "current_setting") == 0 && setting_raises(args)) ||
		((strcmp(name, "jsonb_build_object") == 0 || strcmp(name, "json_build_object") == 0) && build_object_raises(args)) ||
		((strcmp(name, "timestamp_trunc") == 0 || strcmp(name, "timestamptz_trunc") == 0 || strcmp(name, "timestamptz_trunc_zone") == 0 ||
		  strcmp(name, "interval_trunc") == 0) && cal_unit_raises(name, args, false, quals, rtable, queries, ignore_bc_trunc)) ||
		((strcmp(name, "timestamp_part") == 0 || strcmp(name, "timestamptz_part") == 0 || strcmp(name, "interval_part") == 0 ||
		  strcmp(name, "time_part") == 0 || strcmp(name, "timetz_part") == 0) && cal_unit_raises(name, args, true, quals, rtable, queries, ignore_bc_trunc)) ||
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

static bool
user_opr(Oid opr)
{
	return OidIsValid(opr) && (opr >= FirstNormalObjectId || get_opcode(opr) >= FirstNormalObjectId);
}

/* a composite compared by a btree or hash function or operator of a user's (an operator class of its own), not by record_cmp over its members */
static bool
own_comparison(Oid t)
{
	TypeCacheEntry *tc = lookup_type_cache(t, TYPECACHE_CMP_PROC | TYPECACHE_HASH_PROC | TYPECACHE_HASH_EXTENDED_PROC |
										   TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);

	return tc->cmp_proc >= FirstNormalObjectId || tc->hash_proc >= FirstNormalObjectId || tc->hash_extended_proc >= FirstNormalObjectId ||
		user_opr(tc->eq_opr) || user_opr(tc->lt_opr) || user_opr(tc->gt_opr);
}

/*
 * a value (of a domain too) a builtin function compares by a comparison of a user's: a range or multirange of a user's type, whose subtype's comparison it runs, or an array or
 * composite that holds one, a composite of its own comparison or a value of any type of a user's but an enum (whose order is builtin); a record, whose members are not known, may hold one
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
	if (own_comparison(t))
		return true;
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
		case T_JsonIsPredicate:
			return getBaseType(exprType(((JsonIsPredicate *) n)->expr)) == BYTEAOID;
		default:
			return false;
	}
}

bool
agg_volatile_call_quiet(const char *src, List *args)
{
	static const char *const quiet[] = {"drandom", "clock_timestamp", "timeofday", "gen_random_uuid", "uuidv7"};

	for (int i = 0; i < lengthof(quiet); i++)
		if (strcmp(src, quiet[i]) == 0)
			return args == NIL;
	return false;
}

bool
agg_rte_raises_itself(const RangeTblEntry *rte)
{
	HeapTuple	tup;
	bool		populated;

	if (rte->rtekind != RTE_RELATION)
		return rte->rtekind == RTE_TABLEFUNC;
	if (rte->tablesample != NULL)
		return true;
	if (rte->relkind != RELKIND_MATVIEW)
		return false;
	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(rte->relid));
	SIFT_INVARIANT(HeapTupleIsValid(tup), "relation %u of a query is in pg_class", rte->relid);
	populated = ((Form_pg_class) GETSTRUCT(tup))->relispopulated;
	ReleaseSysCache(tup);
	return !populated;
}

static bool
nonconst_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var) || IsA(n, Param) || IsA(n, Aggref) || IsA(n, WindowFunc) ||
		IsA(n, GroupingFunc) || IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, PlaceHolderVar) || IsA(n, CaseTestExpr))
		return true;
	return expression_tree_walker(n, nonconst_walker, cx);
}

static bool
widen_const_cast(Oid fid, List *args)
{
	return list_length(args) == 1 && IsA(linitial(args), Const) &&
		(fid == F_INT8_INT4 || fid == F_INT8_INT2 || fid == F_INT4_INT2 ||
		 fid == F_INT2_NUMERIC || fid == F_INT4_NUMERIC || fid == F_INT8_NUMERIC || fid == F_FLOAT8_FLOAT4);
}

bool
agg_unplanned_const_call(Oid fid, List *args)
{
	return !nonconst_walker((Node *) args, NULL) && !widen_const_cast(fid, args);
}

bool
agg_sublink_accumulates_arrays(SubLinkType kind, Oid coltype)
{
	return kind == ARRAY_SUBLINK && type_is_array_domain(coltype);
}

bool
agg_hashed_test_raises(Node *testexpr, AggSupportRaises raises, void *cx)
{
	bool		r = false;

	foreach_ptr(Node, t, is_andclause(testexpr) ? ((BoolExpr *) testexpr)->args : list_make1(testexpr))
	{
		OpExpr	   *op = (OpExpr *) t;
		Oid			lhash,
					rhash,
					rhs_eq;

		if (!IsA(t, OpExpr) || list_length(op->args) != 2 || !get_op_hash_functions(op->opno, &lhash, &rhash) || !get_compatible_hash_operators(op->opno, NULL, &rhs_eq))
			continue;
		r = r || raises(lhash, list_make1(linitial(op->args)), INT4OID, op->inputcollid, cx) || raises(rhash, list_make1(lsecond(op->args)), INT4OID, op->inputcollid, cx) ||
			raises(get_opcode(rhs_eq), list_make2(lsecond(op->args), lsecond(op->args)), BOOLOID, op->inputcollid, cx);
	}
	return r;
}

static bool
planned_support_raises(Oid fid, List *args, Oid type, Oid inputcollid, void *root)
{
	return agg_planned_support_call_may_raise(root, fid, args, type, inputcollid);
}

bool
agg_hashed_test_may_raise(PlannerInfo *root, SubPlan *sp)
{
	return agg_hashed_test_raises(sp->testexpr, planned_support_raises, root);
}

static bool
btree_family(Oid opf)
{
	HeapTuple	tup = SearchSysCache1(OPFAMILYOID, ObjectIdGetDatum(opf));
	const bool	btree = HeapTupleIsValid(tup) && ((Form_pg_opfamily) GETSTRUCT(tup))->opfmethod == BTREE_AM_OID;

	if (HeapTupleIsValid(tup))
		ReleaseSysCache(tup);
	return btree;
}

/* a merge join sorts each side by the comparison of its own type, then compares the two by that of the pair, those of its btree families */
bool
agg_op_support_raises(const OpExpr *op, AggSupportRaises raises, void *cx)
{
	Node	   *l = list_length(op->args) == 2 ? linitial(op->args) : NULL;
	Node	   *r = l != NULL ? lsecond(op->args) : NULL;
	Oid			lhash,
				rhash,
				lt,
				rt;
	bool		raising = false;

	if (op->opno < FirstNormalObjectId || l == NULL)
		return false;
	if (get_op_hash_functions(op->opno, &lhash, &rhash))
		raising = raises(lhash, list_make1(l), INT4OID, op->inputcollid, cx) || raises(rhash, list_make1(r), INT4OID, op->inputcollid, cx);
	op_input_types(op->opno, &lt, &rt);
	foreach_oid(opf, get_mergejoin_opfamilies(op->opno))
		raising = raising || (btree_family(opf) && (raises(get_opfamily_proc(opf, lt, rt, BTORDER_PROC), list_make2(l, r), INT4OID, op->inputcollid, cx) ||
												  raises(get_opfamily_proc(opf, lt, lt, BTORDER_PROC), list_make2(l, l), INT4OID, op->inputcollid, cx) ||
												  raises(get_opfamily_proc(opf, rt, rt, BTORDER_PROC), list_make2(r, r), INT4OID, op->inputcollid, cx)));
	return raising;
}

typedef struct UserFamilyMemo
{
	Oid			opf;
	uint64		gen;
	bool		user;
} UserFamilyMemo;

#define USER_FAMILY_MEMO_N 16

/* a btree family (the comparison of another kind of index is not called for an equality) that holds an operator or a support function of a user's */
static bool
family_of_user(Oid opf)
{
	static UserFamilyMemo memo[USER_FAMILY_MEMO_N];
	static SiftCatMemo family_memo_ring = {.syscache = true};
	static bool hooked;
	SiftCatMemoSnap snap;
	CatCList   *ops;
	CatCList   *procs;
	bool		user = false;

	if (!hooked)
	{
		sift_syscache_register(AMOPSTRATEGY, sift_catmemo_inval, PointerGetDatum(&family_memo_ring));
		sift_syscache_register(AMPROCNUM, sift_catmemo_inval, PointerGetDatum(&family_memo_ring));
		sift_syscache_register(OPFAMILYOID, sift_catmemo_inval, PointerGetDatum(&family_memo_ring));
		sift_syscache_register(OPEROID, sift_catmemo_inval, PointerGetDatum(&family_memo_ring));
		hooked = true;
	}
	snap = sift_catmemo_begin(&family_memo_ring);
	for (int i = 0; i < USER_FAMILY_MEMO_N; i++)
		if (memo[i].opf == opf && memo[i].gen == snap.gen)
			return memo[i].user;
	if (!btree_family(opf))
	{
		if (sift_catmemo_valid(&family_memo_ring, snap))
			memo[SIFT_CATMEMO_SLOT(family_memo_ring, USER_FAMILY_MEMO_N)] = (UserFamilyMemo) {opf, snap.gen, false};
		return false;
	}
	ops = SearchSysCacheList1(AMOPSTRATEGY, ObjectIdGetDatum(opf));
	procs = SearchSysCacheList1(AMPROCNUM, ObjectIdGetDatum(opf));

	for (int i = 0; i < ops->n_members && !user; i++)
	{
		const Oid	opr = ((Form_pg_amop) GETSTRUCT(&ops->members[i]->tuple))->amopopr;

		user = opr >= FirstNormalObjectId && get_opcode(opr) >= FirstNormalObjectId;
	}
	for (int i = 0; i < procs->n_members && !user; i++)
		user = ((Form_pg_amproc) GETSTRUCT(&procs->members[i]->tuple))->amproc >= FirstNormalObjectId;
	ReleaseSysCacheList(ops);
	ReleaseSysCacheList(procs);
	if (sift_catmemo_valid(&family_memo_ring, snap))
		memo[SIFT_CATMEMO_SLOT(family_memo_ring, USER_FAMILY_MEMO_N)] = (UserFamilyMemo) {opf, snap.gen, user};
	return user;
}

/* the merge-joinable equalities of n (the join tree of a query, its AND trees or the lists of its planned conditions) */
static void
collect_merge_ops(Node *n, List **ops)
{
	if (n == NULL)
		return;
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, ((FromExpr *) n)->fromlist)
			collect_merge_ops(item, ops);
		collect_merge_ops(((FromExpr *) n)->quals, ops);
	}
	else if (IsA(n, JoinExpr))
	{
		collect_merge_ops(((JoinExpr *) n)->larg, ops);
		collect_merge_ops(((JoinExpr *) n)->rarg, ops);
		collect_merge_ops(((JoinExpr *) n)->quals, ops);
	}
	else if (is_andclause(n) || IsA(n, List))
	{
		foreach_ptr(Node, a, IsA(n, List) ? (List *) n : ((BoolExpr *) n)->args)
			collect_merge_ops(a, ops);
	}
	else if (IsA(n, OpExpr) && list_length(((OpExpr *) n)->args) == 2 &&
			 op_mergejoinable(((OpExpr *) n)->opno, exprType(linitial(((OpExpr *) n)->args))))
		*ops = lappend(*ops, n);
}

bool
agg_query_derives_raising(const Query *q)
{
	List	   *ops = NIL;
	int			user = 0;

	collect_merge_ops((Node *) q->jointree, &ops);
	if (list_length(ops) >= 2)
		foreach_node(OpExpr, op, ops)
			foreach_oid(opf, get_mergejoin_opfamilies(op->opno))
				if (family_of_user(opf) || user_compared(exprType(linitial(op->args)), 0) || user_compared(exprType(lsecond(op->args)), 0))
				{
					user++;
					break;
				}
	list_free(ops);
	return user >= 2;
}

bool
agg_type_user_compared(Oid type)
{
	return user_compared(type, 0);
}

/*
 * a regular expression match (~, ~*, !~, !~*) of a constant pattern of a bounded length that compiles under a deterministic collation, with no bounded repetition, back reference or
 * lookaround, whose state pg_regexec may fail to allocate: the match raises for no input
 */
#define PATTERN_MAX 4096

static bool
constant_pattern_match(const char *name, List *args, Oid inputcollid)
{
	static const char *const ops[] = {"textregexeq", "textregexne", "nameregexeq", "nameregexne", "texticregexeq", "texticregexne", "nameicregexeq", "nameicregexne"};
	const Const *p = list_length(args) == 2 ? lsecond(args) : NULL;
	int			op = -1;
	text	   *t;
	pg_wchar   *wide;
	regex_t		re;
	int			rc;

	for (int i = 0; i < lengthof(ops); i++)
		op = strcmp(name, ops[i]) == 0 ? i : op;
	if (op < 0 || p == NULL || !IsA(p, Const) || p->consttype != TEXTOID || !OidIsValid(inputcollid) || !get_collation_isdeterministic(inputcollid))
		return false;
	if (p->constisnull)
		return true;
	t = DatumGetTextPP(p->constvalue);
	if (VARSIZE_ANY_EXHDR(t) > PATTERN_MAX)
		return false;
	wide = palloc_array(pg_wchar, VARSIZE_ANY_EXHDR(t) + 1);
	rc = pg_regcomp(&re, wide, pg_mb2wchar_with_len(VARDATA_ANY(t), wide, VARSIZE_ANY_EXHDR(t)), REG_ADVANCED | REG_NOSUB | (op >= 4 ? REG_ICASE : 0), inputcollid);
	pfree(wide);
	if (rc != REG_OKAY)
		return false;
	rc = re.re_info & (REG_UBOUNDS | REG_UBACKREF | REG_ULOOKAROUND);
	pg_regfree(&re);
	return rc == 0;
}

bool
agg_builtin_call_raises_queries(const char *name, const char *src, List *args, Oid result, Oid inputcollid, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)
{
	bool		raises = !constant_pattern_match(src, args, inputcollid) &&
		(user_range(result) || name_raises(name, args, quals, rtable, queries, ignore_bc_trunc) || name_raises(src, args, quals, rtable, queries, ignore_bc_trunc));

	foreach_ptr(Node, a, args)
		raises |= user_compared(exprType(a), 0);
	return raises;
}

bool
agg_builtin_call_raises(const char *name, const char *src, List *args, Oid result, Oid inputcollid, Node *quals, List *rtable)
{
	return agg_builtin_call_raises_queries(name, src, args, result, inputcollid, quals, rtable, NIL, false);
}

Node *
agg_inner_quals(Node *n)
{
	List	   *q = NIL;

	if (n == NULL)
		return NULL;
	if (IsA(n, FromExpr))
	{
		const FromExpr *f = (const FromExpr *) n;

		if (f->quals != NULL)
			q = list_concat_copy(q, make_ands_implicit((Expr *) f->quals));
		foreach_ptr(Node, item, f->fromlist)
		{
			Node	   *sub = agg_inner_quals(item);

			if (sub != NULL)
				q = list_concat_copy(q, make_ands_implicit((Expr *) sub));
		}
	}
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		if (j->jointype == JOIN_INNER)
		{
			Node	   *l = agg_inner_quals(j->larg);
			Node	   *r = agg_inner_quals(j->rarg);

			if (l != NULL)
				q = list_concat_copy(q, make_ands_implicit((Expr *) l));
			if (r != NULL)
				q = list_concat_copy(q, make_ands_implicit((Expr *) r));
			if (j->quals != NULL)
				q = list_concat_copy(q, make_ands_implicit((Expr *) j->quals));
		}
	}
	return q == NIL ? NULL : list_length(q) == 1 ? linitial(q) : (Node *) makeBoolExpr(AND_EXPR, q, -1);
}
