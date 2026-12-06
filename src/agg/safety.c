/*
 * agg/safety.c - the guards of agg/safety.h. A relation is read through its own check of privileges and policies by PostgreSQL's scans; the aggregation reads the
 * columns of an index directly, so it is used only where no policy, barrier, parameter, cursor or partial index can make its rows differ from the rows of the normal plan.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/nbtree.h"
#include "access/table.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_class.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_language.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "executor/functions.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "regex/regex.h"
#include "rewrite/rewriteHandler.h"
#include "tcop/tcopprot.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/resowner.h"
#include "utils/rls.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/int_bounds.h"
#include "agg/jsonpath.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "agg/unique_key.h"
#include "bm25/planner/planner.h"
#include "core/host.h"
#include "core/sift.h"

typedef struct RlsWalk
{
	const Query *query;			/* whose range table the entries are of: the one that holds their permission info */
} RlsWalk;

static bool query_has_rls(const Query *q);

/*
 * the role the policies of the entry apply to is the owner of the view it is read through, else the invoking one. A scan of the columns of an index refuses a table with row security
 * for the invoking role whoever owns the view (invoker_too); a read of the scope indexes alone is the view's own rows, and PostgreSQL applies the policies of the owner only.
 */
static bool
rte_has_rls(const Query *q, const RangeTblEntry *rte, bool invoker_too)
{
	Oid			view_owner = InvalidOid;

	if (rte == NULL)
		return true;
	if (rte->security_barrier || rte->securityQuals != NIL)
		return true;
	if (rte->rtekind != RTE_RELATION)
		return false;
	if (rte->perminfoindex > 0 && rte->perminfoindex <= list_length(q->rteperminfos))
		view_owner = getRTEPermissionInfo(q->rteperminfos, (RangeTblEntry *) rte)->checkAsUser;
	return check_enable_rls(rte->relid, view_owner, true) == RLS_ENABLED ||
		(invoker_too && OidIsValid(view_owner) && check_enable_rls(rte->relid, InvalidOid, true) == RLS_ENABLED);
}

static bool
rls_walker(Node *node, RlsWalk *w)
{
	if (node == NULL)
		return false;
	if (IsA(node, RangeTblEntry))
		return rte_has_rls(w->query, (RangeTblEntry *) node, true);
	if (IsA(node, Query))
		return query_has_rls((Query *) node);
	return expression_tree_walker(node, rls_walker, w);
}

static bool
query_has_rls(const Query *q)
{
	RlsWalk		w = {.query = q};

	return q->hasRowSecurity || query_tree_walker((Query *) q, rls_walker, &w, QTW_EXAMINE_RTES_BEFORE);
}

bool
agg_query_rte_has_rls(const Query *q, const RangeTblEntry *rte)
{
	return rte_has_rls(q, rte, false);
}

bool
agg_rte_has_rls(PlannerInfo *root, const RangeTblEntry *rte)
{
	return root == NULL || root->parse == NULL || rte_has_rls(root->parse, rte, true);
}

bool
agg_rel_security_ok(PlannerInfo *root, RelOptInfo *rel)
{
	if (agg_rte_has_rls(root, planner_rt_fetch(rel->relid, root)) || root->qual_security_level > 0)
		return false;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (ri->security_level > 0)
			return false;
	return true;
}

bool
agg_type_equal_image(Oid typid, Oid coll)
{
	TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_BTREE_OPFAMILY);
	Oid			proc = OidIsValid(tc->btree_opf) ? get_opfamily_proc(tc->btree_opf, tc->btree_opintype, tc->btree_opintype, BTEQUALIMAGE_PROC) : InvalidOid;

	return OidIsValid(proc) && DatumGetBool(OidFunctionCall1Coll(proc, coll, ObjectIdGetDatum(tc->btree_opintype)));
}

int
agg_op_strategy(Oid opno, Oid type)
{
	const Oid	opf = lookup_type_cache(type, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
	const Oid	neg = get_negator(opno);

	if (!OidIsValid(opf))
		return 0;
	if (op_in_opfamily(opno, opf))
		return get_op_opfamily_strategy(opno, opf);
	return OidIsValid(neg) && get_op_opfamily_strategy(neg, opf) == BTEqualStrategyNumber ? AGG_OP_NE : 0;
}

bool
agg_query_has_rls(PlannerInfo *root)
{
	return root == NULL || root->parse == NULL || query_has_rls(root->parse);
}

bool
agg_query_reads_rls(const Query *q)
{
	return query_has_rls(q);
}

static bool
param_walker(Node *node, void *kind)
{
	if (node == NULL)
		return false;
	if (IsA(node, Param))
		return ((Param *) node)->paramkind == *(const ParamKind *) kind;
	return expression_tree_walker(node, param_walker, kind);
}

bool
agg_node_has_extern_param(const Node *node)
{
	const ParamKind kind = PARAM_EXTERN;

	return param_walker((Node *) node, (void *) &kind);
}

bool
agg_node_alone(Node *node)
{
	return !contain_volatile_functions(node) && !contain_subplans(node) && !agg_node_has_exec_param(node);
}

bool
agg_node_has_exec_param(const Node *node)
{
	const ParamKind kind = PARAM_EXEC;

	return param_walker((Node *) node, (void *) &kind);
}

static bool
any_param_walker(Node *n, void *context)
{
	return n != NULL && (IsA(n, Param) || expression_tree_walker(n, any_param_walker, context));
}

bool
agg_node_has_param(const Node *node)
{
	return any_param_walker((Node *) node, NULL);
}

bool
agg_eflags_rescannable(int eflags)
{
	return (eflags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0;
}

bool
agg_index_complete(const IndexOptInfo *ii)
{
	return !ii->hypothetical && (ii->indpred == NIL || ii->predOK);
}

int
agg_index_col(const IndexOptInfo *ii, AttrNumber attno)
{
	for (int i = 0; i < ii->ncolumns; i++)
		if (ii->indexkeys[i] == attno && attno > 0)
			return i;
	return -1;
}

/*
 * The sub-plans and init plans of a statement the scan may start when it first needs them. The sub-select is run when the scan starts, also when no row would reach
 * it in the normal plan, so it must not raise, be volatile, lock rows, hold a sub-plan of its own or read a column of an outer query (a CTE scan, an initplan of the
 * outer level, a parameter of its plan). The extParam of its plan says that only after PostgreSQL has finished the whole plan, so the sub-select itself is walked,
 * the copies of it that were planned too.
 */
typedef struct OuterRef
{
	PlannerInfo *root;			/* the query the examined RTE belongs to */
	int			depth;			/* the query levels below that RTE the walk is in */
	int			skip;			/* the levels above the RTE's query whose references do not count: 0 counts the query's own */
} OuterRef;

static bool outer_ref_walker(Node *n, OuterRef *o);

/* a CTE of this query level changes with the rows of a query above it: one of the top level never does, a lateral or correlated one does */
static bool
cte_owner_correlated(PlannerInfo *owner)
{
	OuterRef	oref = {owner, 0, 0};

	return owner->parent_root != NULL && query_tree_walker(owner->parse, outer_ref_walker, &oref, QTW_EXAMINE_RTES_BEFORE);
}

/* does the tree read a column or an aggregate of a query above it, or a common table expression of an enclosing subquery (a plan per row, not a list)? */
static bool
outer_ref_walker(Node *n, OuterRef *o)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((Var *) n)->varlevelsup > o->depth + o->skip;
	if (IsA(n, Aggref) && ((Aggref *) n)->agglevelsup > o->depth + o->skip)
		return true;
	if (IsA(n, RangeTblEntry))
	{
		RangeTblEntry *e = (RangeTblEntry *) n;
		PlannerInfo *owner = o->root;

		if (e->rtekind != RTE_CTE || e->ctelevelsup <= o->depth + o->skip)
			return false;
		for (int up = e->ctelevelsup - o->depth - 1; up > 0 && owner != NULL; up--)
			owner = owner->parent_root;
		return owner == NULL || cte_owner_correlated(owner);
	}
	if (IsA(n, Query))
	{
		bool		r;

		o->depth++;
		r = query_tree_walker((Query *) n, outer_ref_walker, o, QTW_EXAMINE_RTES_BEFORE);
		o->depth--;
		return r;
	}
	return expression_tree_walker(n, outer_ref_walker, o);
}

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
raising_name(const char *name, List *args, Node *quals, List *rtable)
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
		"regexp_instr", "regexp_substr", "regexp_split_to_array", "textregexsubstr"};

	if (strncmp(name, "jsonb_path_", 11) == 0)
		return strstr(name, "_opr") == NULL && (strncmp(name + 11, "match", 5) == 0 || path_call_raises(args));
	for (int i = 0; i < lengthof(names); i++)
		if (strcmp(name, names[i]) == 0)
			return !safe_int_divisor(name, args);
	return agg_int_op_overflows(name, args, quals, rtable) || (strcmp(name, "numeric") == 0 && list_length(args) == 2) || (strcmp(name, "substring") == 0 && list_length(args) == 3) ||
		(strcmp(name, "split_part") == 0 && field_raises(args)) || (strcmp(name, "generate_series") == 0 && agg_series_raises(args)) ||
		((strcmp(name, "text_substr") == 0 || strcmp(name, "bytea_substr") == 0) && !agg_int_const_in(llast(args), 0, PG_INT32_MAX, true));
}

/* the walk of raising_walker: with a query, a PARAM_EXEC is the parameter of one of its init plans; the user's SQL functions whose inlined bodies it is in, innermost last */
typedef struct RaiseWalk
{
	PlannerInfo *root;
	PlannerInfo *inits;			/* the query of the expression of agg_planned_expr_may_raise, whose init plans' parameters raise unless initplan_ok */
	Oid			active[8];
	int			depth;
	List	   *queries;		/* the queries the walk is in, innermost last: the levels of its Vars */
	Node	   *quals;			/* the conditions of the rows of the expression of agg_query_expr_may_raise, outside its sub-selects and functions */
	PlannerGlobal *glob;		/* agg_planned_rinfos_may_raise: a sub-plan raises through the sub-select it was planned from; NULL: any sub-plan raises */
} RaiseWalk;

/* a sub-select whose value is its row: it raises when it gives more than one */
static bool
row_sublink(SubLinkType t)
{
	return t == EXPR_SUBLINK || t == ROWCOMPARE_SUBLINK || t == MULTIEXPR_SUBLINK;
}

/* an aggregate of no group, window or limit: exactly one row, so a sub-select of it raises only through what it computes */
bool
agg_query_one_row(const Query *q)
{
	return q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && q->havingQual == NULL && !q->hasTargetSRFs && q->setOperations == NULL &&
		!q->hasWindowFuncs && q->limitCount == NULL && q->limitOffset == NULL;
}

/* a LIMIT or OFFSET that may be negative: anything but a constant of 0 or more */
static bool
limit_raises(Node *l)
{
	return l != NULL && !agg_int_const_in(l, 0, PG_INT64_MAX, true);
}

/*
 * an aggregate or window function that may raise for its input: any but a builtin count, bool_and, bool_or, every, ranking, integer sum or average (their sums are numeric or int8 of
 * int4 rows), and min or max of a type whose comparison raises for no value (not the arrays and records of a user's comparison)
 */
static bool
agg_fn_raises(Oid fid)
{
	static const Oid safe[] = {F_COUNT_, F_COUNT_ANY, F_BOOL_AND, F_BOOL_OR, F_EVERY, F_ROW_NUMBER, F_RANK_, F_DENSE_RANK_, F_PERCENT_RANK_, F_CUME_DIST_,
		F_SUM_INT2, F_SUM_INT4, F_SUM_INT8, F_AVG_INT2, F_AVG_INT4, F_AVG_INT8,
		F_MIN_INT2, F_MIN_INT4, F_MIN_INT8, F_MIN_OID, F_MIN_FLOAT4, F_MIN_FLOAT8, F_MIN_NUMERIC, F_MIN_DATE, F_MIN_TIME, F_MIN_TIMETZ, F_MIN_TIMESTAMP,
		F_MIN_TIMESTAMPTZ, F_MIN_INTERVAL, F_MIN_MONEY, F_MIN_TEXT, F_MIN_BPCHAR, F_MIN_TID, F_MIN_INET, F_MIN_PG_LSN, F_MIN_XID8,
		F_MAX_INT2, F_MAX_INT4, F_MAX_INT8, F_MAX_OID, F_MAX_FLOAT4, F_MAX_FLOAT8, F_MAX_NUMERIC, F_MAX_DATE, F_MAX_TIME, F_MAX_TIMETZ, F_MAX_TIMESTAMP,
		F_MAX_TIMESTAMPTZ, F_MAX_INTERVAL, F_MAX_MONEY, F_MAX_TEXT, F_MAX_BPCHAR, F_MAX_TID, F_MAX_INET, F_MAX_PG_LSN, F_MAX_XID8};

	for (int i = 0; i < lengthof(safe); i++)
		if (fid == safe[i])
			return false;
	return true;
}

/* an aggregate that may raise for its rows: a numeric sum or average overflows but over a column of a bounded precision, which would take more rows than a table holds */
static bool
aggref_raises(const Aggref *a)
{
	const Node *arg = list_length(a->args) == 1 ? (Node *) linitial_node(TargetEntry, a->args)->expr : NULL;

	if (a->aggkind != AGGKIND_NORMAL || agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	if (a->aggfnoid == F_SUM_NUMERIC || a->aggfnoid == F_AVG_NUMERIC)
		return !IsA(arg, Var) || exprTypmod(arg) < (int32) VARHDRSZ;
	return agg_fn_raises(a->aggfnoid);
}

/* a call of a function: the types its node resolved, and whether PostgreSQL may inline it (no ScalarArrayOpExpr over an array, no VARIADIC call) */
typedef struct RaiseCall
{
	Oid			fid;
	List	   *args;
	Oid			type;
	Oid			collid;
	Oid			inputcollid;
	bool		inlinable;
} RaiseCall;

static bool raising_walker(Node *n, RaiseWalk *w);
static bool subplan_raises(SubPlan *sp, RaiseWalk *w);

/* the conditions of inline_function that pg_proc holds: a plain SQL function of its own settings, no set, no support function, called with every argument */
static bool
sql_inlinable(const RaiseCall *c)
{
	HeapTuple	tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(c->fid));
	Form_pg_proc p;
	bool		r;

	SIFT_INVARIANT(HeapTupleIsValid(tup), "function %u of an expression is in pg_proc", c->fid);
	p = (Form_pg_proc) GETSTRUCT(tup);
	r = p->prolang == SQLlanguageId && p->prokind == PROKIND_FUNCTION && !p->prosecdef && !p->proretset && !OidIsValid(p->prosupport) &&
		p->pronargs == list_length(c->args) && heap_attisnull(tup, Anum_pg_proc_proconfig, NULL);
	ReleaseSysCache(tup);
	return r;
}

/*
 * the statements of a SQL function PostgreSQL does not inline, parsed and rewritten as fmgr_sql does (a record result, a volatile function, whose statements the scan would run at other
 * times, or a call the user may not run it does not parse): the call raises when one of them may (raising_walker), or when the last does not give the function's type in one column, which PostgreSQL casts
 */
static bool
sql_body_raises(FuncExpr *call, RaiseWalk *w)
{
	HeapTuple	tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(call->funcid));
	bool		isnull;
	Datum		sqlbody;
	List	   *queries = NIL;
	List	   *tlist;
	bool		r = false;

	SIFT_INVARIANT(HeapTupleIsValid(tup), "function %u of an expression is in pg_proc", call->funcid);
	if (call->funcresulttype == RECORDOID || ((Form_pg_proc) GETSTRUCT(tup))->provolatile == PROVOLATILE_VOLATILE || object_aclcheck(ProcedureRelationId, call->funcid, GetUserId(), ACL_EXECUTE) != ACLCHECK_OK)
	{
		ReleaseSysCache(tup);
		return true;
	}
	sqlbody = SysCacheGetAttr(PROCOID, tup, Anum_pg_proc_prosqlbody, &isnull);
	if (!isnull)
	{
		Node	   *n = stringToNode(TextDatumGetCString(sqlbody));

		foreach_node(Query, q, IsA(n, List) ? linitial_node(List, (List *) n) : list_make1(n))
		{
			AcquireRewriteLocks(q, true, false);
			queries = list_concat(queries, pg_rewrite_query(q));
		}
	}
	else
	{
		char	   *src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, tup, Anum_pg_proc_prosrc));
		SQLFunctionParseInfoPtr pinfo = prepare_sql_fn_parse_info(tup, (Node *) call, call->inputcollid);

		foreach_node(RawStmt, raw, pg_parse_query(src))
			queries = list_concat(queries, pg_analyze_and_rewrite_withcb(raw, src, (ParserSetupHook) sql_fn_parser_setup, pinfo, NULL));
	}
	ReleaseSysCache(tup);
	if (queries == NIL)
		return true;
	foreach_node(Query, q, queries)
		r |= raising_walker((Node *) q, w);
	tlist = ((Query *) llast(queries))->targetList;
	return r || list_length(tlist) != 1 || exprType((Node *) linitial_node(TargetEntry, tlist)->expr) != call->funcresulttype;
}

/* the body PostgreSQL inlines for the call, over parameters for its arguments; a call it keeps is the function itself, which may raise */
static bool
inlined_body_raises(const RaiseCall *c, RaiseWalk *w)
{
	List	   *params = NIL;
	FuncExpr   *call;
	Node	   *body;
	int			i = 0;

	foreach_ptr(Node, a, c->args)
	{
		Param	   *pa = makeNode(Param);

		pa->paramkind = PARAM_EXTERN;
		pa->paramid = ++i;
		pa->paramtype = exprType(a);
		pa->paramtypmod = exprTypmod(a);
		pa->paramcollid = exprCollation(a);
		pa->location = -1;
		params = lappend(params, pa);
	}
	call = makeFuncExpr(c->fid, c->type, params, c->collid, c->inputcollid, COERCE_EXPLICIT_CALL);
	body = eval_const_expressions(NULL, (Node *) call);
	return IsA(body, FuncExpr) && ((FuncExpr *) body)->funcid == c->fid ? sql_body_raises(call, w) : raising_walker(body, w);
}

/*
 * the body of the outermost call, read in a subtransaction: PostgreSQL parses, rewrites and folds it only where it plans the call, not in a branch it drops, so an error of that reading
 * (a syntax error check_function_bodies let through, a dropped table, a constant division by zero) is one the call may raise, not one of the statement
 */
static bool
guarded_body_raises(const RaiseCall *c, RaiseWalk *w)
{
	const MemoryContext cx = CurrentMemoryContext;
	const ResourceOwner owner = CurrentResourceOwner;
	const int	nqueries = list_length(w->queries);
	volatile bool r = true;

	if (IsInParallelMode())
		return true;
	BeginInternalSubTransaction(NULL);
	MemoryContextSwitchTo(cx);
	SIFT_PG_TRY_QUIET();
	{
		r = inlined_body_raises(c, w);
		ReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(cx);
		CurrentResourceOwner = owner;
	}
	SIFT_PG_CATCH_QUIET();
	{
		ErrorData  *e;

		MemoryContextSwitchTo(cx);
		e = CopyErrorData();
		FlushErrorState();
		RollbackAndReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(cx);
		CurrentResourceOwner = owner;
		if (e->sqlerrcode == ERRCODE_QUERY_CANCELED)
			ReThrowError(e);
		FreeErrorData(e);
		w->queries = list_truncate(w->queries, nqueries);
		w->depth = 1;
	}
	SIFT_PG_END_TRY_QUIET();
	return r;
}

/*
 * a user's SQL function raises unless PostgreSQL inlines it (a SQL function of one expression) into a body that does not, or the statements it runs instead (sql_body_raises) do not.
 * An immutable call of no argument is run by eval_const_expressions, and a recursive one is not inlined again, so both raise, as a call nested deeper than the active list holds
 */
static bool
user_call_raises(const RaiseCall *c, RaiseWalk *w)
{
	bool		r;

	if (!c->inlinable || (c->args == NIL && func_volatile(c->fid) == PROVOLATILE_IMMUTABLE) || IsPolymorphicType(c->type) || w->depth == lengthof(w->active))
		return true;
	for (int i = 0; i < w->depth; i++)
		if (w->active[i] == c->fid)
			return true;
	if (!sql_inlinable(c))
		return true;
	check_stack_depth();
	w->active[w->depth++] = c->fid;
	r = w->depth == 1 ? guarded_body_raises(c, w) : inlined_body_raises(c, w);
	w->depth--;
	return r;
}

/*
 * a regular expression match (~, ~*, !~, !~*) of a constant pattern of a bounded length that compiles under a deterministic collation, with no bounded repetition, back reference or
 * lookaround, whose state pg_regexec may fail to allocate: the match raises for no input
 */
#define PATTERN_MAX 4096

static bool
constant_pattern_match(const RaiseCall *c, const char *name)
{
	static const char *const ops[] = {"textregexeq", "textregexne", "nameregexeq", "nameregexne", "texticregexeq", "texticregexne", "nameicregexeq", "nameicregexne"};
	const Const *p = list_length(c->args) == 2 ? lsecond(c->args) : NULL;
	int			op = -1;
	text	   *t;
	pg_wchar   *wide;
	regex_t		re;
	int			rc;

	for (int i = 0; i < lengthof(ops); i++)
		op = strcmp(name, ops[i]) == 0 ? i : op;
	if (op < 0 || p == NULL || !IsA(p, Const) || p->consttype != TEXTOID || !OidIsValid(c->inputcollid) || !get_collation_isdeterministic(c->inputcollid))
		return false;
	if (p->constisnull)
		return true;
	t = DatumGetTextPP(p->constvalue);
	if (VARSIZE_ANY_EXHDR(t) > PATTERN_MAX)
		return false;
	wide = palloc_array(pg_wchar, VARSIZE_ANY_EXHDR(t) + 1);
	rc = pg_regcomp(&re, wide, pg_mb2wchar_with_len(VARDATA_ANY(t), wide, VARSIZE_ANY_EXHDR(t)), REG_ADVANCED | REG_NOSUB | (op >= 4 ? REG_ICASE : 0), c->inputcollid);
	pfree(wide);
	if (rc != REG_OKAY)
		return false;
	rc = re.re_info & (REG_UBOUNDS | REG_UBACKREF | REG_ULOOKAROUND);
	pg_regfree(&re);
	return rc == 0;
}

/*
 * a call that raises for some values of its input: a user's function that PostgreSQL does not inline into a body that cannot raise, or a builtin whose name or C function is a zero
 * divisor, a negative root, an overflow of the ranges of its Vars, a narrowing cast (int4(int8) is int84), a text that is no date, number or pattern, a JSON path
 */
static bool
raising_call(const RaiseCall *c, RaiseWalk *w)
{
	Node	   *quals = list_length(w->queries) == 1 && w->depth == 0 ? w->quals : NULL;
	List	   *rtable = w->queries != NIL ? ((Query *) llast(w->queries))->rtable : NIL;
	HeapTuple	tup;
	char	   *src;
	bool		r;

	if (c->fid >= FirstNormalObjectId)
		return !sift_bm25_call_quiet(c->fid, c->args) && user_call_raises(c, w);
	tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(c->fid));
	SIFT_INVARIANT(HeapTupleIsValid(tup), "function %u of an expression is in pg_proc", c->fid);
	src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, tup, Anum_pg_proc_prosrc));
	r = !constant_pattern_match(c, src) && (raising_name(NameStr(((Form_pg_proc) GETSTRUCT(tup))->proname), c->args, quals, rtable) || raising_name(src, c->args, quals, rtable));
	pfree(src);
	ReleaseSysCache(tup);
	return r;
}

/* the call of a node that calls a function: DISTINCT and NULLIF call the equality of their arguments, which returns a boolean */
static bool
node_call_raises(Node *n, RaiseWalk *w)
{
	RaiseCall	c = {0};

	if (IsA(n, FuncExpr))
	{
		const FuncExpr *f = (FuncExpr *) n;

		c = (RaiseCall) {f->funcid, f->args, f->funcresulttype, f->funccollid, f->inputcollid, !f->funcvariadic};
	}
	else if (IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr))
	{
		OpExpr	   *o = (OpExpr *) n;

		set_opfuncid(o);
		c = IsA(n, OpExpr) ? (RaiseCall) {o->opfuncid, o->args, o->opresulttype, o->opcollid, o->inputcollid, true} :
			(RaiseCall) {o->opfuncid, o->args, BOOLOID, InvalidOid, o->inputcollid, true};
	}
	else if (IsA(n, ScalarArrayOpExpr))
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) n;

		set_sa_opfuncid(sa);
		c = (RaiseCall) {sa->opfuncid, sa->args, BOOLOID, InvalidOid, sa->inputcollid, false};
	}
	return OidIsValid(c.fid) && raising_call(&c, w);
}

/* the one table whose columns n reads, at a level of the walk; 0 for a node that reads another level or table, or a node other than an expression of columns */
typedef struct TableRead
{
	Index		varno;
	Index		levelsup;
	bool		other;
} TableRead;

static bool
table_read_walker(Node *n, TableRead *t)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		t->other |= v->varattno <= 0 || (t->varno != 0 && (v->varno != t->varno || v->varlevelsup != t->levelsup));
		t->varno = v->varno;
		t->levelsup = v->varlevelsup;
		return t->other;
	}
	if (IsA(n, Aggref) || IsA(n, WindowFunc) || IsA(n, GroupingFunc) || IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, PlaceHolderVar) || IsA(n, Param))
		return t->other = true;
	return expression_tree_walker(n, table_read_walker, t);
}

/* a column of an outer join's nullable side: NULL on a row that join adds */
static bool
nulled_walker(Node *n, void *cx)
{
	return n != NULL && (IsA(n, Var) ? !bms_is_empty(((Var *) n)->varnullingrels) : expression_tree_walker(n, nulled_walker, cx));
}

/* n without the outer joins of its columns, as an index expression reads them */
static Node *
unnulled(Node *n, void *cx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varnullingrels = NULL;
		v->varno = 1;
		v->varlevelsup = 0;
		return (Node *) v;
	}
	return expression_tree_mutator(n, unnulled, cx);
}

/* the indexes of rel hold every row the entry reads: the table itself, a table no other inherits, or a partitioned table no foreign table is a partition of, which has no index */
static bool
rows_indexed(const RangeTblEntry *rte, Relation rel)
{
	if (!rte->inh)
		return true;
	if (rel->rd_rel->relkind != RELKIND_PARTITIONED_TABLE)
		return !rel->rd_rel->relhassubclass;
	foreach_oid(child, find_all_inheritors(RelationGetRelid(rel), AccessShareLock, NULL))
		if (get_rel_relkind(child) == RELKIND_FOREIGN_TABLE)
			return false;
	return true;
}

/*
 * an expression of the columns of one table that a valid index of it without a predicate holds: PostgreSQL computed it for every row of the table, so it raises for none of them,
 * nor, when strict, for the NULL columns of a row an outer join adds
 */
static bool
indexed_expr(Node *n, const RaiseWalk *w)
{
	TableRead	t = {0};
	const RangeTblEntry *rte;
	Relation	rel;
	Node	   *e;
	bool		held = false;

	if ((!IsA(n, FuncExpr) && !IsA(n, OpExpr)) || table_read_walker(n, &t) || t.varno == 0 || t.levelsup >= (Index) list_length(w->queries) ||
		(nulled_walker(n, NULL) && agg_node_nonstrict(n)))
		return false;
	rte = rt_fetch(t.varno, ((Query *) list_nth(w->queries, list_length(w->queries) - 1 - t.levelsup))->rtable);
	if (rte->rtekind != RTE_RELATION)
		return false;
	e = unnulled(n, NULL);
	rel = table_open(rte->relid, AccessShareLock);
	foreach_oid(ix, rows_indexed(rte, rel) ? RelationGetIndexList(rel) : NIL)
	{
		Relation	ir = index_open(ix, AccessShareLock);

		held |= ir->rd_index->indisvalid && heap_attisnull(ir->rd_indextuple, Anum_pg_index_indpred, NULL) && list_member(RelationGetIndexExpressions(ir), e);
		index_close(ir, NoLock);
	}
	table_close(rel, NoLock);
	return held;
}

/*
 * A query raises unless it only reads, within a limit of no negative count, under the privileges of the invoker when it is a statement of a user's function (the statement it is in had
 * them checked). Functions that raise an error for some values of their input (raising_call, a user's function, an aggregate or window function but the plain ones of agg_fn_raises, a
 * domain's check, a JSON query, a cast through text (agg_cast_raises)); a sub-plan, and a sub-select of a value or a row, may raise too (more than one row, unless it is one aggregate row), and with a
 * query the parameter of an init plan, where a sub-select that is an EXISTS, an IN or an ARRAY raises only through what it contains, which is walked. Without one a parameter is taken for
 * a correlated one, which reads a column of the query above. A call an index holds (indexed_expr) raises for no row of its table.
 */
static bool
raising_walker(Node *n, RaiseWalk *w)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		bool		r;

		if (q->commandType != CMD_SELECT || q->utilityStmt != NULL || q->rowMarks != NIL || q->hasModifyingCTE || limit_raises(q->limitCount) || limit_raises(q->limitOffset) ||
			(w->depth > 0 && !ExecCheckPermissions(q->rtable, q->rteperminfos, false)) || agg_query_sorts_raise(q))
			return true;
		w->queries = lappend(w->queries, n);
		r = query_tree_walker((Query *) n, raising_walker, w, 0);
		w->queries = list_delete_last(w->queries);
		return r;
	}
	if ((IsA(n, CoerceViaIO) && agg_cast_raises((CoerceViaIO *) n)) || IsA(n, CoerceToDomain) || IsA(n, JsonExpr))
		return true;
	if (IsA(n, SubPlan))
		return subplan_raises((SubPlan *) n, w);
	if (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC && (w->root || (w->inits != NULL && initplan_of(w->inits, (Param *) n) != NULL && !initplan_ok(w->inits, (Param *) n))))
		return true;
	if ((IsA(n, Aggref) && aggref_raises((Aggref *) n)) || (IsA(n, WindowFunc) && agg_fn_raises(((WindowFunc *) n)->winfnoid)))
		return true;
	if (IsA(n, SubLink) && row_sublink(((SubLink *) n)->subLinkType) && !agg_query_one_row(castNode(Query, ((SubLink *) n)->subselect)))
		return true;
	return node_call_raises(n, w) ? !indexed_expr(n, w) : expression_tree_walker(n, raising_walker, w);
}

/* a sub-plan raises through what its sub-select computes (with its own init plans), and as a value or a row when it may give more than one row; any one when the walk cannot see it */
static bool
subplan_raises(SubPlan *sp, RaiseWalk *w)
{
	PlannerInfo *sub = w->glob != NULL ? list_nth(w->glob->subroots, sp->plan_id - 1) : NULL;
	PlannerInfo *inits = w->inits;
	bool		raises = sub == NULL || (row_sublink(sp->subLinkType) && !agg_query_one_row(sub->parse));

	w->inits = sub;
	raises = raises || raising_walker((Node *) sub->parse, w);
	w->inits = inits;
	return raises || expression_tree_walker((Node *) sp, raising_walker, w);
}

/* n, an expression of query q that its WHERE runs before, may raise (agg_node_may_raise): its columns are those of q's range table */
bool
agg_query_expr_may_raise(Query *q, Node *n)
{
	RaiseWalk	w = {.queries = list_make1(q),.quals = q->jointree != NULL ? q->jointree->quals : NULL};

	return raising_walker(n, &w);
}

bool
agg_planned_expr_may_raise(PlannerInfo *root, Node *n)
{
	RaiseWalk	w = {.inits = root,.queries = list_make1(root->parse),.quals = root->parse->jointree != NULL ? root->parse->jointree->quals : NULL,.glob = root->glob};

	return raising_walker(n, &w);
}

static bool
aggs_raise_walker(Node *n, Query *q)
{
	return n != NULL && (IsA(n, Aggref) ? agg_query_expr_may_raise(q, n) : expression_tree_walker(n, aggs_raise_walker, q));
}

bool
agg_query_aggs_may_raise(Query *q)
{
	return aggs_raise_walker((Node *) q->targetList, q);
}

bool
agg_node_may_raise(Node *n)
{
	RaiseWalk	w = {0};

	return raising_walker(n, &w);
}

/* the nodes contain_nonstrict_functions passes that give a value for a NULL input (a JSON query of a constant document passing it) or raise on one (a domain that is NOT NULL) */
static bool
nonstrict_walker(Node *n, void *context)
{
	return n != NULL && (IsA(n, JsonExpr) || IsA(n, CoerceToDomain) || expression_tree_walker(n, nonstrict_walker, context));
}

bool
agg_node_nonstrict(Node *n)
{
	return contain_nonstrict_functions(n) || nonstrict_walker(n, NULL);
}

/* a column of the query, read directly or by a placeholder: contain_var_clause takes every placeholder for one, whatever it computes */
static bool
column_walker(Node *n, void *context)
{
	return n != NULL && (IsA(n, Var) ? ((Var *) n)->varlevelsup == 0 : expression_tree_walker(n, column_walker, context));
}

bool
agg_node_null_on_null(Node *n)
{
	return column_walker(n, NULL) && !agg_node_nonstrict(n);
}

bool
agg_rinfos_may_raise(const List *rinfos)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, rinfos)
		raises |= !ri->pseudoconstant && agg_node_may_raise((Node *) ri->clause);
	return raises;
}

bool
agg_planned_rinfos_may_raise(PlannerInfo *root, const List *rinfos)
{
	RaiseWalk	w = {.inits = root,.queries = list_make1(root->parse),.glob = root->glob};
	bool		raises = false;

	foreach_node(RestrictInfo, ri, rinfos)
		raises |= !ri->pseudoconstant && raising_walker((Node *) ri->clause, &w);
	return raises;
}

static bool
subplan_runs_at_start(PlannerInfo *root, SubPlan *sp)
{
	PlannerGlobal *glob = root->glob;
	Query	   *q;
	OuterRef	oref = {root, 0, 0};
	RaiseWalk	w = {.root = root};

	if (sp->plan_id < 1 || sp->plan_id > list_length(glob->subroots))
		return false;
	q = ((PlannerInfo *) list_nth(glob->subroots, sp->plan_id - 1))->parse;
	return q->rowMarks == NIL && !contain_volatile_functions((Node *) q) && !raising_walker((Node *) q, &w) &&
		!query_tree_walker(q, outer_ref_walker, &oref, QTW_EXAMINE_RTES_BEFORE);
}

bool
lut_subplan_ok(PlannerInfo *root, SubPlan *sp)
{
	return sp->subLinkType == ANY_SUBLINK && sp->useHashTable && sp->testexpr != NULL && sp->parParam == NIL && sp->args == NIL &&
		sp->setParam == NIL && subplan_runs_at_start(root, sp);
}

SubPlan *
initplan_of(PlannerInfo *root, const Param *prm)
{
	foreach_ptr(SubPlan, sp, root->init_plans)
		if (list_member_int(sp->setParam, prm->paramid))
			return sp;
	return NULL;
}

bool
initplan_ok(PlannerInfo *root, Param *prm)
{
	SubPlan    *sp = initplan_of(root, prm);

	if (sp == NULL || sp->parParam != NIL || sp->args != NIL || !subplan_runs_at_start(root, sp))
		return false;
	return sp->subLinkType == ARRAY_SUBLINK || (sp->subLinkType == EXPR_SUBLINK && sift_agg_query_one_row_at_most(((PlannerInfo *) list_nth(root->glob->subroots, sp->plan_id - 1))->parse));
}
