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
#include "rewrite/rewriteHandler.h"
#include "tcop/tcopprot.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/resowner.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/int_bounds.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "agg/unique_key.h"
#include "bm25/planner/planner.h"
#include "core/subxact.h"
#include "core/host.h"
#include "core/sift.h"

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

typedef struct ParamWalk
{
	ParamKind	kind;
	bool		in_query;
} ParamWalk;

static bool
param_walker(Node *node, const ParamWalk *w)
{
	if (node == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(node, false);
	if (IsA(node, Param))
		return ((Param *) node)->paramkind == w->kind;
	if (w->in_query && IsA(node, Query))
		return query_tree_walker((Query *) node, param_walker, (void *) w, 0);
	return expression_tree_walker(node, param_walker, (void *) w);
}

bool
agg_node_has_extern_param(const Node *node)
{ const ParamWalk w = {PARAM_EXTERN, false}; return param_walker((Node *) node, &w); }

bool
agg_query_has_extern_param(const Node *node)
{ const ParamWalk w = {PARAM_EXTERN, true}; return param_walker((Node *) node, &w); }

bool
agg_node_alone(Node *node)
{ return !contain_volatile_functions(node) && !contain_subplans(node) && !agg_node_has_exec_param(node); }

bool
agg_node_has_exec_param(const Node *node)
{ const ParamWalk w = {PARAM_EXEC, false}; return param_walker((Node *) node, &w); }

static bool
any_param_walker(Node *n, void *context)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Param) || expression_tree_walker(n, any_param_walker, context);
}

bool
agg_node_has_param(const Node *node)
{ return any_param_walker((Node *) node, NULL); }

bool
agg_eflags_rescannable(int eflags)
{ return (eflags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0; }

bool
agg_index_complete(const IndexOptInfo *ii)
{ return !ii->hypothetical && (ii->indpred == NIL || ii->predOK); }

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
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
		return ((Var *) n)->varlevelsup > o->depth + o->skip;
	if (IsA(n, Aggref) && ((Aggref *) n)->agglevelsup > o->depth + o->skip)
		return true;
	if ((IsA(n, GroupingFunc) && ((GroupingFunc *) n)->agglevelsup > o->depth + o->skip) ||
		(IsA(n, PlaceHolderVar) && ((PlaceHolderVar *) n)->phlevelsup > o->depth + o->skip))
		return true;
	if (IsA(n, RangeTblEntry))
	{
		RangeTblEntry *e = (RangeTblEntry *) n;
		PlannerInfo *owner = o->root;

		if (e->rtekind != RTE_CTE || e->ctelevelsup <= o->depth + o->skip)
			return false;
		if (owner == NULL)
			return true;
		for (int up = e->ctelevelsup - o->depth; up > 0 && owner != NULL; up--)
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

bool
agg_node_has_outer_ref(const Node *node, int depth)
{ OuterRef o = {NULL, depth, 0}; return outer_ref_walker((Node *) node, &o); }

bool
agg_query_has_outer_refs(const Query *q)
{ OuterRef o = {NULL, 0, 0}; return query_tree_walker((Query *) q, outer_ref_walker, &o, QTW_EXAMINE_RTES_BEFORE); }

bool
agg_planned_query_has_outer_refs(PlannerInfo *root)
{ OuterRef o = {root, 0, 0}; return query_tree_walker(root->parse, outer_ref_walker, &o, QTW_EXAMINE_RTES_BEFORE); }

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
	PlannerInfo *planned;		/* the planner of the first of queries, whose parents own the CTEs of the levels above it (cte_raises) */
	List	   *quiet_ctes;		/* the queries of the CTEs the walk found raise for no row: a CTE several scans read is walked once */
	int			in_body;		/* the statements of SQL functions PostgreSQL does not inline it is in, which fmgr_sql plans (and folds) only when the call runs */
	bool		outer_ctes_walked;	/* agg_cte_query_may_raise: the caller walks the CTEs of the levels above the walk's first query */
	bool		unrun;			/* what PostgreSQL may never run (a dimension, a sub-plan run at the start, a dropped LATERAL): a volatile builtin raises or has an effect */
	bool		unplanned;		/* what a rewrite drops before PostgreSQL plans it (a LATERAL), which then folds no constant of it */
	bool		virtual_top;	/* queries[0] is a planned target with virtual Vars, not base table columns */
	bool		ignore_bc_trunc;
	bool		top_quals;
	int			base_queries;
} RaiseWalk;

/* a sub-select whose value is its row: it raises when it gives more than one */
static bool
row_sublink(SubLinkType t)
{ return t == EXPR_SUBLINK || t == ROWCOMPARE_SUBLINK || t == MULTIEXPR_SUBLINK; }

/* an aggregate of no group, window or limit: exactly one row, so a sub-select of it raises only through what it computes */
bool
agg_query_one_row(const Query *q)
{
	return q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && q->havingQual == NULL && !q->hasTargetSRFs && q->setOperations == NULL &&
		!q->hasWindowFuncs && q->limitCount == NULL && q->limitOffset == NULL;
}

/* a LIMIT or OFFSET that may be negative: anything but a constant of 0 or more */
bool
agg_limit_raises(Node *l)
{ return l != NULL && !agg_int_const_in(l, 0, PG_INT64_MAX, true); }

/* a call of a function: the types its node resolved, whether PostgreSQL may inline it (no ScalarArrayOpExpr over an array, no VARIADIC call), or fold it (not a support function fmgr calls) */
typedef struct RaiseCall
{
	Oid			fid;
	List	   *args;
	Oid			type;
	Oid			collid;
	Oid			inputcollid;
	bool		inlinable;
	bool		unfolded;
} RaiseCall;

static bool raising_walker(Node *n, RaiseWalk *w);
static bool support_call_raises(Oid fid, List *args, Oid type, Oid inputcollid, void *w);
static bool subplan_raises(SubPlan *sp, RaiseWalk *w);
static bool cte_raises(const RangeTblEntry *rte, RaiseWalk *w);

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
	w->in_body++;
	foreach_node(Query, q, queries)
		r |= raising_walker((Node *) q, w);
	w->in_body--;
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
		if (IsA(a, Const))
			params = lappend(params, copyObject(a));
		else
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
	}
	call = makeFuncExpr(c->fid, c->type, params, c->collid, c->inputcollid, COERCE_EXPLICIT_CALL);
	body = eval_const_expressions(NULL, (Node *) call);
	return IsA(body, FuncExpr) && ((FuncExpr *) body)->funcid == c->fid ? sql_body_raises(call, w) : raising_walker(body, w);
}

typedef struct GuardedBodyCtx
{
	const RaiseCall *c;
	RaiseWalk  *w;
	bool		r;
} GuardedBodyCtx;

static void
guarded_body_cb(void *arg)
{ GuardedBodyCtx *ctx = arg; ctx->r = inlined_body_raises(ctx->c, ctx->w); }

/*
 * the body of the outermost call, read in a subtransaction: PostgreSQL parses, rewrites and folds it only where it plans the call, not in a branch it drops, so an error of that reading
 * (a syntax error check_function_bodies let through, a dropped table, a constant division by zero) is one the call may raise, not one of the statement
 */
static bool
guarded_body_raises(const RaiseCall *c, RaiseWalk *w)
{
	const int	nqueries = list_length(w->queries);
	const int	in_body = w->in_body;
	GuardedBodyCtx ctx = {.c = c,.w = w,.r = true};
	ErrorData  *e;

	if (IsInParallelMode())
		return true;
	e = sift_run_in_subxact(guarded_body_cb, &ctx, NULL, NULL, 0);
	if (e != NULL)
	{
		FreeErrorData(e);
		w->queries = list_truncate(w->queries, nqueries);
		w->depth = 1;
		w->in_body = in_body;
		return true;
	}
	return ctx.r;
}

/*
 * a user's SQL function raises unless PostgreSQL inlines it (a SQL function of one expression) into a body that does not, or the statements it runs instead (sql_body_raises) do not.
 * An immutable call of no argument is run by eval_const_expressions, and a recursive one is not inlined again, so both raise, as a call nested deeper than the active list holds
 */
static bool
user_call_raises(const RaiseCall *c, RaiseWalk *w)
{
	bool		r;

	if (!c->inlinable || (w->unrun && func_volatile(c->fid) == PROVOLATILE_VOLATILE) || (c->args == NIL && func_volatile(c->fid) == PROVOLATILE_IMMUTABLE) || IsPolymorphicType(c->type) || w->depth == lengthof(w->active))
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
 * PostgreSQL computes an immutable call of constants when it plans the query (evaluate_function), but one that returns a set or a record: it raises there for every plan alike. The
 * statements of a SQL function it does not inline are planned when the call runs
 */
static bool
planned_constant(const RaiseCall *c, const RaiseWalk *w)
{
	if (c->unfolded || w->in_body > 0 || w->unplanned)
		return false;
	foreach_ptr(Node, a, c->args)
		if (!IsA(a, Const))
			return false;
	return func_volatile(c->fid) == PROVOLATILE_IMMUTABLE && !get_func_retset(c->fid) && c->type != RECORDOID && get_func_rettype(c->fid) != RECORDOID;
}

/*
 * a call that raises for some values of its input: a user's function that PostgreSQL does not inline into a body that cannot raise, or a builtin of agg_builtin_call_raises_queries; none
 * of constants it computes when it plans the query
 */
static bool
raising_call(const RaiseCall *c, RaiseWalk *w)
{
	Node	   *quals = w->depth == 0 && w->quals != NULL && list_length(w->queries) == w->base_queries ? w->quals : NULL;
	List	   *queries = (w->virtual_top && list_length(w->queries) == 1) ? NIL : w->queries;
	Query	   *cur_query = queries != NIL ? (Query *) llast(queries) : NULL;
	List	   *rtable = cur_query != NULL ? cur_query->rtable : NIL;
	int			ext;

	if (c->fid >= FirstNormalObjectId)
		return !planned_constant(c, w) && !sift_bm25_call_quiet(c->fid, c->args, cur_query) &&
			((ext = agg_ext_call_raises(c->fid, c->args, c->type, c->inputcollid, c->inlinable, quals, rtable, queries, w->ignore_bc_trunc)) >= 0 ? ext != 0 : user_call_raises(c, w));
	if (!c->inlinable && (c->fid == F_JSON_BUILD_OBJECT_ANY || c->fid == F_JSONB_BUILD_OBJECT_ANY ||
						  c->fid == F_JSON_BUILD_ARRAY_ANY || c->fid == F_JSONB_BUILD_ARRAY_ANY))
		return true;
	return agg_builtin_fid_raises(c->fid, c->args, c->type, c->inputcollid,
								  c->unfolded, w->in_body, w->unrun, w->unplanned,
								  quals, rtable, queries, w->ignore_bc_trunc);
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
	return (OidIsValid(c.fid) && raising_call(&c, w)) || (IsA(n, OpExpr) && agg_op_support_raises((OpExpr *) n, support_call_raises, w));
}

/* a support function PostgreSQL calls by fmgr on args; one it does not find raises */
static bool
support_call_raises(Oid fid, List *args, Oid type, Oid inputcollid, void *w)
{ return !OidIsValid(fid) || raising_call(&(RaiseCall) {fid, args, type, InvalidOid, inputcollid, false, true}, w); }

/* a row comparison calls the btree comparison of the family of each pair of columns (not its operator) up to the first pair that differs */
static bool
row_compare_raises(const RowCompareExpr *rc, RaiseWalk *w)
{
	ListCell   *o, *f, *ic, *l, *r;
	bool		raises = false;

	forfive(o, rc->opnos, f, rc->opfamilies, ic, rc->inputcollids, l, rc->largs, r, rc->rargs)
	{
		Oid			lt, rt;

		op_input_types(lfirst_oid(o), &lt, &rt);
		raises = raises || support_call_raises(get_opfamily_proc(lfirst_oid(f), lt, rt, BTORDER_PROC), list_make2(lfirst(l), lfirst(r)), INT4OID, lfirst_oid(ic), w);
	}
	return raises;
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

		t->other |= v->varattno <= 0 || IS_SPECIAL_VARNO(v->varno) || (t->varno != 0 && (v->varno != t->varno || v->varlevelsup != t->levelsup));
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
{ return n != NULL && (IsA(n, Var) ? !bms_is_empty(((Var *) n)->varnullingrels) : expression_tree_walker(n, nulled_walker, cx)); }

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
	const Query *q;
	const RangeTblEntry *rte;
	Relation	rel;
	Node	   *e;
	bool		held = false;

	if ((!IsA(n, FuncExpr) && !IsA(n, OpExpr)) || table_read_walker(n, &t) || t.varno == 0 || t.levelsup >= (Index) list_length(w->queries) ||
		(w->virtual_top && (int) t.levelsup == list_length(w->queries) - 1) || (nulled_walker(n, NULL) && agg_node_nonstrict(n)))
		return false;
	q = (const Query *) list_nth(w->queries, list_length(w->queries) - 1 - t.levelsup);
	if (t.varno > (Index) list_length(q->rtable))
		return false;
	rte = rt_fetch(t.varno, q->rtable);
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

/* an ARRAY of arrays, or an IN whose hashed test PostgreSQL may run (agg_hashed_test_raises) */
static bool
sublink_raises(SubLink *sl, RaiseWalk *w)
{
	return (sl->subLinkType == ARRAY_SUBLINK &&
			agg_sublink_accumulates_arrays(ARRAY_SUBLINK, exprType((Node *) linitial_node(TargetEntry, castNode(Query, sl->subselect)->targetList)->expr))) ||
		(sl->subLinkType == ANY_SUBLINK && agg_hashed_test_raises(sl->testexpr, support_call_raises, w));
}

static bool
planned_rte_raises(RangeTblEntry *rte, RaiseWalk *w)
{ return raising_walker((Node *) rte, w) || range_table_entry_walker(rte, raising_walker, w, 0); }

/* walk the live planned range table: skip pulled-up/removed RTE_SUBQUERYs and descend into subrel->subroot so pruned outputs are ignored */
static bool
planned_rtable_raises(PlannerInfo *root, RaiseWalk *w)
{
	bool		r = false;

	if (root->simple_rel_array == NULL)
		return range_table_walker(root->parse->rtable, raising_walker, w, QTW_EXAMINE_RTES_BEFORE);
	foreach_node(RangeTblEntry, rte, root->parse->rtable)
	{
		const Index rti = foreach_current_index(rte) + 1;
		RelOptInfo *rel;
		if (rti >= (Index) root->simple_rel_array_size || (rel = root->simple_rel_array[rti]) == NULL)
			continue;
		if (rte->rtekind != RTE_SUBQUERY)
			r |= planned_rte_raises(rte, w);
		else if ((root->parse->setOperations != NULL || bms_is_empty(root->all_baserels)) ?
				 (rel->reloptkind != RELOPT_BASEREL || IS_DUMMY_REL(rel)) :
				 !bms_is_member(rti, root->all_baserels))
			continue;
		else if (raising_walker((Node *) rte->securityQuals, w))
			return true;
		else if (rel->subroot != NULL)
			r |= agg_planned_query_may_raise(rel->subroot);
		else if (rte->inh)
		{
			foreach_node(AppendRelInfo, app, root->append_rel_list)
			{
				RelOptInfo *c;

				if (app->parent_relid != rti || app->child_relid >= (Index) root->simple_rel_array_size)
					continue;
				c = root->simple_rel_array[app->child_relid];
				if (c == NULL || IS_DUMMY_REL(c))
					continue;
				if (c->rtekind == RTE_SUBQUERY && c->subroot != NULL ? agg_planned_query_may_raise(c->subroot) :
					planned_rte_raises(planner_rt_fetch(app->child_relid, root), w))
					return true;
			}
		}
		else if (!IS_DUMMY_REL(rel))
			r |= raising_walker((Node *) rte->subquery, w);
		if (r)
			break;
	}
	return r;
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
	if (n == NULL || IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList))
		return false;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, RangeTblEntry))
		return agg_rte_raises_itself((RangeTblEntry *) n) || (((RangeTblEntry *) n)->rtekind == RTE_CTE && cte_raises((RangeTblEntry *) n, w));
	if (agg_node_raises_itself(n))
		return true;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		bool		r;

		check_stack_depth();
		if (q->commandType != CMD_SELECT || q->utilityStmt != NULL || q->rowMarks != NIL || q->hasModifyingCTE || agg_limit_raises(q->limitCount) || agg_limit_raises(q->limitOffset) ||
			(w->depth > 0 && !ExecCheckPermissions(q->rtable, q->rteperminfos, false)) || agg_query_sorts_raise(q) || agg_query_derives_raising(q))
			return true;
		w->queries = lappend(w->queries, n);
		if (w->top_quals && w->planned != NULL && q == w->planned->parse)
		{
			Query		post = *q;
			Node	   *quals = w->quals;
			const int	base_q = w->base_queries;

			w->quals = NULL;
			w->base_queries = list_length(w->queries);
			r = planned_rtable_raises(w->planned, w) ||
				raising_walker((Node *) q->jointree, w) || raising_walker(q->setOperations, w);
			foreach_node(CommonTableExpr, cte, q->cteList)
				r = r || raising_walker(cte->ctequery, w);
			w->quals = !r && q->jointree != NULL ? agg_inner_quals((Node *) q->jointree) : NULL;
			post.cteList = post.rtable = NIL;
			post.jointree = NULL;
			post.setOperations = NULL;
			r = r || query_tree_walker(&post, raising_walker, w, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
			w->quals = quals;
			w->base_queries = base_q;
		}
		else
			r = query_tree_walker((Query *) n, raising_walker, w, QTW_EXAMINE_RTES_BEFORE);
		w->queries = list_delete_last(w->queries);
		return r;
	}
	if (IsA(n, SubPlan))
		return subplan_raises((SubPlan *) n, w);
	if (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC && (w->root || (w->inits != NULL && initplan_of(w->inits, (Param *) n) != NULL && !initplan_ok(w->inits, (Param *) n))))
		return true;
	if ((IsA(n, Aggref) && agg_aggref_raises((Aggref *) n)) || (IsA(n, WindowFunc) && agg_winfunc_raises((WindowFunc *) n)))
		return true;
	if (IsA(n, SubLink) && ((row_sublink(((SubLink *) n)->subLinkType) && !agg_query_one_row(castNode(Query, ((SubLink *) n)->subselect))) || sublink_raises((SubLink *) n, w)))
		return true;
	if (IsA(n, CaseExpr))
	{
		CaseExpr   *ce = (CaseExpr *) n;
		Node	   *saved_quals = w->quals;
		const int	saved_base = w->base_queries;
		const int	cur_len = list_length(w->queries);

		if (raising_walker((Node *) ce->arg, w))
			return true;
		foreach_node(CaseWhen, cw, ce->args)
		{
			bool		r;

			if (raising_walker((Node *) cw->expr, w))
				return true;
			if (ce->arg == NULL && cw->expr != NULL)
			{
				w->quals = (saved_quals != NULL && cur_len == saved_base) ?
					(Node *) make_andclause(list_make2(saved_quals, cw->expr)) :
					(Node *) cw->expr;
				w->base_queries = cur_len;
			}
			r = raising_walker((Node *) cw->result, w);
			w->quals = saved_quals;
			w->base_queries = saved_base;
			if (r)
				return true;
		}
		return raising_walker((Node *) ce->defresult, w);
	}
	if ((IsA(n, RowCompareExpr) && row_compare_raises((RowCompareExpr *) n, w)) ||
		(IsA(n, MinMaxExpr) && support_call_raises(lookup_type_cache(((MinMaxExpr *) n)->minmaxtype, TYPECACHE_CMP_PROC)->cmp_proc, ((MinMaxExpr *) n)->args, INT4OID,
												   ((MinMaxExpr *) n)->inputcollid, w)))
		return true;
	return node_call_raises(n, w) ? !indexed_expr(n, w) : expression_tree_walker(n, raising_walker, w);
}

/* a sub-plan raises through what its sub-select computes (with its own init plans), and as a value or a row when it may give more than one row; any one when the walk cannot see it */
static bool
subplan_raises(SubPlan *sp, RaiseWalk *w)
{
	PlannerInfo *sub = w->glob != NULL ? list_nth(w->glob->subroots, sp->plan_id - 1) : NULL;
	RaiseWalk	subwalk = *w;
	bool		raises = sub == NULL || (row_sublink(sp->subLinkType) && !agg_query_one_row(sub->parse)) || agg_sublink_accumulates_arrays(sp->subLinkType, sp->firstColType) ||
		(sp->useHashTable && agg_hashed_test_raises(sp->testexpr, support_call_raises, w));

	subwalk.inits = subwalk.planned = sub;
	subwalk.queries = NIL;
	subwalk.base_queries = 0;
	subwalk.quals = NULL;
	subwalk.virtual_top = false;
	subwalk.unrun = true;
	raises = raises || raising_walker((Node *) sub->parse, &subwalk);
	w->quiet_ctes = subwalk.quiet_ctes;
	return raises || expression_tree_walker((Node *) sp, raising_walker, w);
}

static Node *
cte_query(const Query *q, const char *name)
{
	Node	   *found = NULL;

	foreach_node(CommonTableExpr, cte, q->cteList)
		if (strcmp(cte->ctename, name) == 0)
			found = cte->ctequery;
	SIFT_INVARIANT(found != NULL, "the CTE \"%s\" a scan reads is one of its query", name);
	return found;
}

/* A CTE scan raises through the query owned by an enclosing query or planner root, unless the caller checks it or it is a recursive self-reference. */
static bool
cte_raises(const RangeTblEntry *rte, RaiseWalk *w)
{
	int			level = list_length(w->queries) - 1 - (int) rte->ctelevelsup;
	PlannerInfo *planned = w->planned;
	PlannerInfo *root = planned;
	List	   *queries = w->queries;
	Node	   *cte;
	bool		raises;

	if (rte->self_reference)
		return false;
	for (int up = level; up < 0 && root != NULL; up++)
		root = root->parent_root;
	if (level < 0 && root == NULL)
		return !w->outer_ctes_walked;
	cte = cte_query(level >= 0 ? list_nth(queries, level) : root->parse, rte->ctename);
	if (list_member_ptr(w->quiet_ctes, cte))
		return false;
	w->queries = level >= 0 ? list_copy_head(queries, level + 1) : list_make1(root->parse);
	w->planned = level >= 0 ? w->planned : root;
	raises = raising_walker(cte, w);
	list_free(w->queries);
	w->queries = queries;
	w->planned = planned;
	if (!raises)
		w->quiet_ctes = lappend(w->quiet_ctes, cte);
	return raises;
}

bool
agg_query_expr_may_raise(Query *q, Node *n)
{ RaiseWalk w = {.queries = list_make1(q),.quals = agg_inner_quals((Node *) q->jointree),.base_queries = 1}; return raising_walker(n, &w); }

bool
agg_query_qual_may_raise(Query *q, Node *n)
{ RaiseWalk w = {.queries = list_make1(q),.quals = NULL}; return raising_walker(n, &w); }

bool
agg_cte_body_expr_may_raise_stack(const List *parents_top_first, Query *body, Node *n, const List *quiet_ctes, bool use_quals)
{
	const bool	is_q = n != NULL && IsA(n, Query);
	List	   *queries = list_copy(parents_top_first);
	RaiseWalk	w;
	bool		r;

	if (!is_q && body != NULL)
		queries = lappend(queries, body);
	w = (RaiseWalk) {
		.queries = queries,
		.quals = use_quals && !is_q && body != NULL ? agg_inner_quals((Node *) body->jointree) : NULL,
		.quiet_ctes = list_copy(quiet_ctes)
	};
	w.base_queries = list_length(w.queries) + (is_q ? 1 : 0);
	r = raising_walker(n, &w);
	list_free(queries);
	list_free(w.quiet_ctes);
	return r;
}

bool
agg_planned_expr_may_raise_after(PlannerInfo *root, Node *n, Node *quals)
{ RaiseWalk w = {.inits = root,.queries = list_make1(root->parse),.quals = quals,.glob = root->glob,.planned = root,.base_queries = 1}; return raising_walker(n, &w); }

bool agg_planned_expr_may_raise(PlannerInfo *root, Node *n)
{ return agg_planned_expr_may_raise_after(root, n, root->parse->jointree != NULL ? root->parse->jointree->quals : NULL); }

bool
agg_planned_virtual_expr_may_raise_opt(PlannerInfo *root, Node *n, bool ignore_bc_trunc)
{ RaiseWalk w = {.inits = root,.queries = root != NULL ? list_make1(root->parse) : NIL,.glob = root != NULL ? root->glob : NULL,.planned = root,.virtual_top = true,.ignore_bc_trunc = ignore_bc_trunc}; return raising_walker(n, &w); }

bool
agg_planned_virtual_expr_may_raise(PlannerInfo *root, Node *n)
{ return agg_planned_virtual_expr_may_raise_opt(root, n, false); }

bool
agg_query_dropped_may_raise(Query *q, Node *n)
{ RaiseWalk w = {.queries = list_make1(q),.unrun = true,.unplanned = true}; return raising_walker(n, &w); }

bool
agg_planned_dim_may_raise(PlannerInfo *root, Node *n)
{ RaiseWalk w = {.inits = root,.queries = list_make1(root->parse),.glob = root->glob,.planned = root,.unrun = true}; return raising_walker(n, &w); }

bool
agg_planned_query_may_raise(PlannerInfo *root)
{ RaiseWalk w = {.inits = root,.glob = root->glob,.planned = root,.unrun = true,.base_queries = 1,.top_quals = true}; return raising_walker((Node *) root->parse, &w); }

static bool
aggs_raise_walker(Node *n, Query *q)
{
	if (n == NULL) return false;
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Aggref) ? agg_query_expr_may_raise(q, n) : expression_tree_walker(n, aggs_raise_walker, q);
}

bool
agg_query_aggs_may_raise(Query *q)
{ return aggs_raise_walker((Node *) q->targetList, q) || aggs_raise_walker(q->havingQual, q); }

bool agg_node_may_raise(Node *n) { RaiseWalk w = {0}; return raising_walker(n, &w); }
bool agg_unplanned_node_may_raise(Node *n) { RaiseWalk w = {.unplanned = true}; return raising_walker(n, &w); }
bool agg_node_quiet(Node *n) { return !contain_volatile_functions(n) && !contain_subplans(n) && !agg_node_may_raise(n); }

bool
agg_cte_query_may_raise_except(Node *n, const List *quiet_ctes)
{ RaiseWalk w = {.outer_ctes_walked = true,.quiet_ctes = list_copy(quiet_ctes)}; return raising_walker(n, &w); }

bool
agg_cte_query_may_raise(Node *n)
{ return agg_cte_query_may_raise_except(n, NIL); }

/* the nodes contain_nonstrict_functions passes that give a value for a NULL input (a JSON query of a constant document passing it) or raise on one (a domain that is NOT NULL) */
static bool
nonstrict_walker(Node *n, void *context)
{
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, JsonExpr) || IsA(n, CoerceToDomain) || expression_tree_walker(n, nonstrict_walker, context);
}

bool
agg_node_nonstrict(Node *n)
{ return contain_nonstrict_functions(n) || nonstrict_walker(n, NULL); }

/* a column of the query, read directly or by a placeholder: contain_var_clause takes every placeholder for one, whatever it computes */
static bool
column_walker(Node *n, void *context)
{
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Var) ? ((Var *) n)->varlevelsup == 0 : expression_tree_walker(n, column_walker, context);
}

bool
agg_node_null_on_null(Node *n)
{ return column_walker(n, NULL) && !agg_node_nonstrict(n); }

bool
agg_rinfos_may_raise(const List *rinfos)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, rinfos)
		raises |= !ri->pseudoconstant && agg_node_may_raise((Node *) ri->clause);
	return raises;
}

bool agg_planned_qual_may_raise(PlannerInfo *root, Node *n) { return agg_planned_expr_may_raise_after(root, n, NULL); }
bool
agg_planned_support_call_may_raise(PlannerInfo *root, Oid fid, List *args, Oid type, Oid inputcollid)
{ RaiseWalk w = {.queries = list_make1(root->parse),.glob = root->glob,.planned = root}; return support_call_raises(fid, args, type, inputcollid, &w); }

bool
agg_planned_rinfos_may_raise(PlannerInfo *root, const List *rinfos)
{
	List	   *clauses = NIL;

	foreach_node(RestrictInfo, ri, rinfos)
		if (!ri->pseudoconstant)
			clauses = lappend(clauses, ri->clause);
	return clauses != NIL && agg_planned_qual_may_raise(root, (Node *) clauses);
}

static bool
subplan_runs_at_start(PlannerInfo *root, SubPlan *sp)
{
	PlannerGlobal *glob = root->glob;
	PlannerInfo *sub;
	Query	   *q;
	OuterRef	oref = {NULL, 0, 0};
	RaiseWalk	w = {.root = root,.glob = glob,.unrun = true};

	if (sp->plan_id < 1 || sp->plan_id > list_length(glob->subroots))
		return false;
	sub = list_nth(glob->subroots, sp->plan_id - 1);
	q = sub->parse;
	oref.root = sub;
	w.planned = sub;
	return q->rowMarks == NIL && !contain_volatile_functions((Node *) q) && !raising_walker((Node *) q, &w) &&
		!query_tree_walker(q, outer_ref_walker, &oref, QTW_EXAMINE_RTES_BEFORE);
}

bool
lut_subplan_ok(PlannerInfo *root, SubPlan *sp)
{
	return sp->subLinkType == ANY_SUBLINK && sp->useHashTable && sp->testexpr != NULL && sp->parParam == NIL && sp->args == NIL &&
		sp->setParam == NIL && subplan_runs_at_start(root, sp) && !agg_hashed_test_may_raise(root, sp);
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
	return (sp->subLinkType == ARRAY_SUBLINK && !agg_sublink_accumulates_arrays(sp->subLinkType, sp->firstColType)) || (sp->subLinkType == EXPR_SUBLINK && sift_agg_query_one_row_at_most(((PlannerInfo *) list_nth(root->glob->subroots, sp->plan_id - 1))->parse));
}
