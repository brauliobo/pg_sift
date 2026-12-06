/*
 * agg/unnest/exists_lookup.c - Query-level rewrite of lookup-table filters inside EXISTS over jsonb_to_recordset
 * (JOIN, strict LEFT JOIN, IN (SELECT ...)) into e.col = ANY(ARRAY(SELECT ...)), plus InitPlan validation/adoption.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/ht/ht.h"
#include "agg/safety.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/exists_lookup.h"

typedef struct OuterRefCheck
{
	int			depth;
	bool		found;
} OuterRefCheck;

static bool
outer_ref_walk(Node *n, OuterRefCheck *c)
{
	bool		r;

	if (n == NULL || c->found)
		return false;
	if (IsA(n, Var))
	{
		if (((const Var *) n)->varlevelsup > c->depth)
			c->found = true;
		return false;
	}
	if (IsA(n, Aggref))
	{
		if (((const Aggref *) n)->agglevelsup > c->depth)
			c->found = true;
		return false;
	}
	if (IsA(n, GroupingFunc))
	{
		if (((const GroupingFunc *) n)->agglevelsup > c->depth)
			c->found = true;
		return false;
	}
	if (IsA(n, PlaceHolderVar))
	{
		if (((const PlaceHolderVar *) n)->phlevelsup > c->depth)
			c->found = true;
		return false;
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;

		if (rte->rtekind == RTE_CTE && rte->ctelevelsup > c->depth)
		{
			c->found = true;
			return false;
		}
		return false;
	}
	if (IsA(n, Query))
	{
		c->depth++;
		r = query_tree_walker((Query *) n, outer_ref_walk, c, QTW_EXAMINE_RTES_BEFORE);
		c->depth--;
		return r;
	}
	return expression_tree_walker(n, outer_ref_walk, c);
}

static bool
has_outer_refs(Node *n, int depth)
{
	OuterRefCheck c = {.depth = depth};

	(void) outer_ref_walk(n, &c);
	return c.found;
}

static bool
query_has_outer_refs(const Query *q)
{
	OuterRefCheck c = {.depth = 0};

	(void) query_tree_walker(unconstify(Query *, q), outer_ref_walk, &c, QTW_EXAMINE_RTES_BEFORE);
	return c.found;
}

typedef struct TablesampleWalk
{
	const PlannerInfo *inits;
	const PlannerGlobal *glob;
	bool		found;
} TablesampleWalk;

static const PlannerInfo *
subroot_of(const PlannerGlobal *glob, int plan_id)
{
	return glob != NULL && plan_id >= 1 && plan_id <= list_length(glob->subroots)
		? list_nth(glob->subroots, plan_id - 1) : NULL;
}

static bool tablesample_walker(Node *n, TablesampleWalk *w);

static bool
walk_subroot(TablesampleWalk *w, int plan_id)
{
	const PlannerInfo *sub = subroot_of(w->glob, plan_id);
	const PlannerInfo *prev = w->inits;

	if (sub == NULL)
		return (w->found = true);
	w->inits = sub;
	(void) tablesample_walker((Node *) sub->parse, w);
	w->inits = prev;
	return w->found;
}

static bool
tablesample_walker(Node *n, TablesampleWalk *w)
{
	if (n == NULL || w->found)
		return false;
	if (IsA(n, RangeTblEntry))
		return (((const RangeTblEntry *) n)->tablesample != NULL) && (w->found = true);
	if (IsA(n, Query))
	{
		check_stack_depth();
		return query_tree_walker((Query *) n, tablesample_walker, w, QTW_EXAMINE_RTES_BEFORE);
	}
	if (IsA(n, SubPlan))
		return walk_subroot(w, ((const SubPlan *) n)->plan_id) ||
			expression_tree_walker(n, tablesample_walker, w);
	if (IsA(n, Param))
	{
		const Param *pr = (const Param *) n;
		const SubPlan *isp = (w->inits != NULL && pr->paramkind == PARAM_EXEC)
			? initplan_of((PlannerInfo *) w->inits, pr) : NULL;

		return isp != NULL && walk_subroot(w, isp->plan_id);
	}
	return expression_tree_walker(n, tablesample_walker, w);
}

static bool
query_has_tablesample(const Query *q, const PlannerInfo *inits, const PlannerGlobal *glob)
{
	TablesampleWalk w = {.inits = inits,.glob = glob};

	(void) tablesample_walker((Node *) unconstify(Query *, q), &w);
	return w.found;
}

/* Strip a text/varchar RelabelType on the lookup side; NULL if node is a domain coercion or unsupported wrapper. */
static const Var *
lookup_var_of(const Node *n)
{
	if (IsA(n, RelabelType))
	{
		const RelabelType *rl = (const RelabelType *) n;

		if (rl->resulttype == TEXTOID && exprType((const Node *) rl->arg) == VARCHAROID)
			n = (const Node *) rl->arg;
	}
	return IsA(n, Var) ? (const Var *) n : NULL;
}

static bool
is_text_type(Oid t)
{
	return t == TEXTOID || t == VARCHAROID;
}

/* Compatibility between element column type and lookup column type matching filter/pg.c pred_kind. */
static bool
types_compatible(Oid fn_type, Oid lk_type)
{
	return getBaseType(fn_type) == fn_type && getBaseType(lk_type) == lk_type &&
		(((fn_type == INT2OID || fn_type == INT4OID || fn_type == INT8OID) &&
		  (lk_type == INT2OID || lk_type == INT4OID || lk_type == INT8OID)) ||
		 (is_text_type(fn_type) && is_text_type(lk_type)) ||
		 ((fn_type == FLOAT4OID || fn_type == FLOAT8OID) && (lk_type == FLOAT4OID || lk_type == FLOAT8OID)) ||
		 (fn_type == lk_type && fn_type == BOOLOID));
}

/* Validate the equality operator and collation for e_var = lk_expr. */
static bool
join_op_ok(const Var *e_var, const Node *lk_expr, Oid opno)
{
	const Oid	fn_type = e_var->vartype;
	const Oid	lk_type = exprType(lk_expr);

	return types_compatible(fn_type, lk_type) && OidIsValid(get_opcode(opno)) &&
		OidIsValid(get_array_type(lk_type)) && op_mergejoinable(opno, fn_type) &&
		agg_op_strategy(opno, fn_type) == BTEqualStrategyNumber;
}

static bool
fn_rte_ok(const RangeTblEntry *rte)
{
	const RangeTblFunction *rtf;
	const FuncExpr *fe;
	const Node *arg;

	if (rte->rtekind != RTE_FUNCTION || rte->funcordinality || list_length(rte->functions) != 1)
		return false;
	rtf = linitial_node(RangeTblFunction, rte->functions);
	if (!IsA(rtf->funcexpr, FuncExpr))
		return false;
	fe = (const FuncExpr *) rtf->funcexpr;
	if (fe->funcid != F_JSONB_TO_RECORDSET || list_length(fe->args) != 1)
		return false;
	arg = linitial(fe->args);
	if (checkExprHasSubLink(unconstify(Node *, arg)) || has_outer_refs(unconstify(Node *, arg), 1))
		return false;
	return bms_is_empty(pull_varnos_of_level(NULL, unconstify(Node *, arg), 0));
}

static bool
lk_rte_ok(const Query *sub, const RangeTblEntry *rte)
{
	return rte->rtekind == RTE_RELATION &&
		(rte->relkind == RELKIND_RELATION || rte->relkind == RELKIND_PARTITIONED_TABLE ||
		 rte->relkind == RELKIND_MATVIEW) &&
		rte->tablesample == NULL && !rte->security_barrier && rte->securityQuals == NIL &&
		!agg_query_rte_has_rls(sub, rte);
}

typedef struct StripNullingCtx
{
	Index		join_rti;
	int			depth;
} StripNullingCtx;

/* Remove join_rti from varnullingrels/phnullingrels at depth when lifting quals out of a LEFT JOIN. */
static Node *
strip_nulling_mutator(Node *n, StripNullingCtx *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		if (ctx->join_rti > 0 && v->varlevelsup == ctx->depth)
			v->varnullingrels = bms_del_member(v->varnullingrels, ctx->join_rti);
		return (Node *) v;
	}
	if (IsA(n, PlaceHolderVar))
	{
		PlaceHolderVar *phv = copyObject((PlaceHolderVar *) n);

		if (ctx->join_rti > 0 && phv->phlevelsup == ctx->depth)
			phv->phnullingrels = bms_del_member(phv->phnullingrels, ctx->join_rti);
		phv->phexpr = (Expr *) strip_nulling_mutator((Node *) phv->phexpr, ctx);
		return (Node *) phv;
	}
	if (IsA(n, Query))
	{
		Query	   *q;

		ctx->depth++;
		q = query_tree_mutator((Query *) n, strip_nulling_mutator, ctx, 0);
		ctx->depth--;
		return (Node *) q;
	}
	return expression_tree_mutator(n, strip_nulling_mutator, ctx);
}

/*
 * True when expr is guaranteed to evaluate to NULL whenever all columns of lk_rti are NULL.
 */
static bool
clause_null_on_rel(const Node *expr, Index lk_rti)
{
	if (expr == NULL)
		return false;
	if (IsA(expr, RelabelType))
		return clause_null_on_rel((const Node *) ((const RelabelType *) expr)->arg, lk_rti);
	if (IsA(expr, Var))
	{
		const Var  *v = (const Var *) expr;

		return v->varno == lk_rti && v->varlevelsup == 0 && v->varattno > 0;
	}
	if (IsA(expr, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) expr;

		if (be->boolop == NOT_EXPR)
			return be->args != NIL && clause_null_on_rel(linitial(be->args), lk_rti);
		if (be->boolop == AND_EXPR || be->boolop == OR_EXPR)
		{
			foreach_ptr(Node, arg, be->args)
				if (!clause_null_on_rel(arg, lk_rti))
					return false;
			return be->args != NIL;
		}
		return false;
	}
	if (IsA(expr, OpExpr) || IsA(expr, FuncExpr))
	{
		const List *args = IsA(expr, OpExpr) ? ((const OpExpr *) expr)->args : ((const FuncExpr *) expr)->args;
		const bool	strict = IsA(expr, OpExpr) ? op_strict(((const OpExpr *) expr)->opno) :
			func_strict(((const FuncExpr *) expr)->funcid);

		if (!strict)
			return false;
		foreach_ptr(Node, arg, args)
			if (clause_null_on_rel(arg, lk_rti))
				return true;
		return false;
	}
	return false;
}

/*
 * True when clause (in WHERE of a LEFT JOIN) is guaranteed to evaluate to false or NULL whenever all columns of lk_rti
 * are NULL, turning the LEFT JOIN into an inner join.
 */
static bool
clause_rejects_null_rel(const Node *clause, Index lk_rti)
{
	if (clause_null_on_rel(clause, lk_rti))
		return true;
	if (clause == NULL)
		return false;
	if (IsA(clause, RelabelType))
		return clause_rejects_null_rel((const Node *) ((const RelabelType *) clause)->arg, lk_rti);
	if (IsA(clause, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) clause;

		if (be->boolop == AND_EXPR)
		{
			foreach_ptr(Node, arg, be->args)
				if (clause_rejects_null_rel(arg, lk_rti))
					return true;
			return false;
		}
		if (be->boolop == OR_EXPR)
		{
			foreach_ptr(Node, arg, be->args)
				if (!clause_rejects_null_rel(arg, lk_rti))
					return false;
			return be->args != NIL;
		}
		if (be->boolop == NOT_EXPR)
			return be->args != NIL && clause_null_on_rel(linitial(be->args), lk_rti);
		return false;
	}
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;

		return !nt->argisrow && nt->nulltesttype == IS_NOT_NULL &&
			clause_null_on_rel((const Node *) nt->arg, lk_rti);
	}
	if (IsA(clause, BooleanTest))
	{
		const BooleanTest *bt = (const BooleanTest *) clause;

		if (bt->booltesttype == IS_TRUE)
			return clause_rejects_null_rel((const Node *) bt->arg, lk_rti);
		if (bt->booltesttype == IS_FALSE || bt->booltesttype == IS_NOT_UNKNOWN)
			return clause_null_on_rel((const Node *) bt->arg, lk_rti);
		return false;
	}
	if (IsA(clause, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) clause;

		if (!sa->useOr || list_length(sa->args) != 2)
			return false;
		return (op_strict(sa->opno) && clause_null_on_rel(linitial(sa->args), lk_rti)) ||
			clause_null_on_rel(lsecond(sa->args), lk_rti);
	}
	return false;
}

static ScalarArrayOpExpr *
make_array_saop(const Var *e_var, Oid eq_opno, Oid inputcollid, Query *arr_q, int location)
{
	SubLink    *arr_sl = makeNode(SubLink);
	ScalarArrayOpExpr *saop = makeNode(ScalarArrayOpExpr);

	arr_sl->subLinkType = ARRAY_SUBLINK;
	arr_sl->subselect = (Node *) arr_q;
	arr_sl->location = location;
	saop->opno = eq_opno;
	saop->opfuncid = get_opcode(eq_opno);
	saop->useOr = true;
	saop->inputcollid = inputcollid;
	saop->args = list_make2(copyObject(unconstify(Var *, e_var)), arr_sl);
	saop->location = location;
	return saop;
}

static ScalarArrayOpExpr *
build_array_saop(const Var *e_var, Oid eq_opno, Oid inputcollid, const Node *lk_expr, RangeTblEntry *lk_rte,
				 const Query *sub, Index lk_rti, Index join_rti, List *lk_quals)
{
	Query	   *arr_q = makeNode(Query);
	RangeTblEntry *lk_copy = copyObject(lk_rte);
	RangeTblRef *rtr = makeNode(RangeTblRef);
	List	   *quals = (List *) copyObject(lk_quals);
	Node	   *target = (Node *) copyObject(lk_expr);
	StripNullingCtx sn = {.join_rti = join_rti};
	NullTest   *nonnull = makeNode(NullTest);

	ChangeVarNodes((Node *) quals, lk_rti, 1, 0);
	quals = (List *) strip_nulling_mutator((Node *) quals, &sn);
	ChangeVarNodes(target, lk_rti, 1, 0);
	target = strip_nulling_mutator(target, &sn);

	nonnull->arg = (Expr *) copyObject(target);
	nonnull->nulltesttype = IS_NOT_NULL;
	nonnull->argisrow = false;
	nonnull->location = -1;
	quals = lappend(quals, nonnull);

	lk_copy->inFromCl = true;
	lk_copy->perminfoindex = lk_rte->perminfoindex == 0 ? 0 : 1;
	rtr->rtindex = 1;
	arr_q->commandType = CMD_SELECT;
	arr_q->querySource = QSRC_ORIGINAL;
	arr_q->canSetTag = true;
	arr_q->rtable = list_make1(lk_copy);
	arr_q->rteperminfos = lk_rte->perminfoindex == 0 ? NIL :
		list_make1(copyObject(getRTEPermissionInfo(sub->rteperminfos, lk_rte)));
	arr_q->jointree = makeFromExpr(list_make1(rtr), (Node *) make_ands_explicit(quals));
	arr_q->targetList = list_make1(makeTargetEntry((Expr *) target, 1, "k", false));
	return make_array_saop(e_var, eq_opno, inputcollid, arr_q, -1);
}

static bool
match_join_eq(Node *c, Index fn_rti, Index lk_rti, const Var **e_var, const Node **lk_expr, Oid *eq_opno, Oid *collid)
{
	const OpExpr *op = (const OpExpr *) c;
	const Node *l;
	const Node *r;
	const Var  *lv;
	const Var  *rv;
	Oid			opno;

	if (!IsA(c, OpExpr) || list_length(op->args) != 2 || checkExprHasSubLink(c) ||
		contain_volatile_functions(c) || has_outer_refs(c, 0) || agg_node_may_raise(c))
		return false;
	l = linitial(op->args);
	r = lsecond(op->args);
	if (IsA(l, Var) && ((const Var *) l)->varno == fn_rti && ((const Var *) l)->varlevelsup == 0 && ((const Var *) l)->varattno > 0)
	{
		lv = (const Var *) l;
		rv = lookup_var_of(r);
		if (rv == NULL || rv->varno != lk_rti || rv->varlevelsup != 0 || rv->varattno <= 0)
			return false;
		opno = op->opno;
		*e_var = lv;
		*lk_expr = r;
	}
	else if (IsA(r, Var) && ((const Var *) r)->varno == fn_rti && ((const Var *) r)->varlevelsup == 0 && ((const Var *) r)->varattno > 0)
	{
		lv = (const Var *) r;
		rv = lookup_var_of(l);
		if (rv == NULL || rv->varno != lk_rti || rv->varlevelsup != 0 || rv->varattno <= 0)
			return false;
		opno = get_commutator(op->opno);
		if (!OidIsValid(opno))
			return false;
		*e_var = lv;
		*lk_expr = l;
	}
	else
		return false;
	if (!join_op_ok(*e_var, *lk_expr, opno))
		return false;
	if (is_text_type((*e_var)->vartype) && !sift_text_bytes_equal(op->inputcollid))
		return false;
	*eq_opno = opno;
	*collid = op->inputcollid;
	return true;
}

typedef struct RelUseWalk
{
	Index		fn_rti;
	Index		lk_rti;
	Index		join_rti;
	bool		has_fn;
	bool		has_lk;
	bool		has_join;
} RelUseWalk;

static bool
rel_use_walker(Node *n, RelUseWalk *w)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0)
		{
			w->has_fn |= v->varno == w->fn_rti;
			w->has_lk |= v->varno == w->lk_rti;
			w->has_join |= w->join_rti > 0 && v->varno == w->join_rti;
		}
		return false;
	}
	return expression_tree_walker(n, rel_use_walker, w);
}

static bool
try_rewrite_join(Query *sub, bool apply)
{
	JoinType	jtype = JOIN_INNER;
	Index		fn_rti = 0;
	Index		lk_rti = 0;
	Index		join_rti = 0;
	List	   *on_quals = NIL;
	List	   *where_quals;
	List	   *all_quals;
	List	   *lk_quals = NIL;
	List	   *elem_quals = NIL;
	const Var  *e_var = NULL;
	const Node *lk_expr = NULL;
	Oid			eq_opno = InvalidOid;
	Oid			collid = InvalidOid;
	RangeTblEntry *fn_rte;
	RangeTblEntry *lk_rte;

	if (list_length(sub->jointree->fromlist) == 1 && IsA(linitial(sub->jointree->fromlist), JoinExpr))
	{
		const JoinExpr *j = linitial_node(JoinExpr, sub->jointree->fromlist);

		if ((j->jointype != JOIN_INNER && j->jointype != JOIN_LEFT) ||
			!IsA(j->larg, RangeTblRef) || !IsA(j->rarg, RangeTblRef))
			return false;
		jtype = j->jointype;
		join_rti = j->rtindex;
		fn_rti = ((const RangeTblRef *) j->larg)->rtindex;
		lk_rti = ((const RangeTblRef *) j->rarg)->rtindex;
		on_quals = j->quals != NULL ? make_ands_implicit((Expr *) j->quals) : NIL;
		if (jtype == JOIN_INNER && rt_fetch(fn_rti, sub->rtable)->rtekind != RTE_FUNCTION)
		{
			Index		tmp = fn_rti;

			fn_rti = lk_rti;
			lk_rti = tmp;
		}
	}
	else if (list_length(sub->jointree->fromlist) == 2 &&
			 IsA(linitial(sub->jointree->fromlist), RangeTblRef) &&
			 IsA(lsecond(sub->jointree->fromlist), RangeTblRef))
	{
		fn_rti = linitial_node(RangeTblRef, sub->jointree->fromlist)->rtindex;
		lk_rti = lsecond_node(RangeTblRef, sub->jointree->fromlist)->rtindex;
		if (rt_fetch(fn_rti, sub->rtable)->rtekind != RTE_FUNCTION)
		{
			Index		tmp = fn_rti;

			fn_rti = lk_rti;
			lk_rti = tmp;
		}
	}
	else
		return false;

	fn_rte = rt_fetch(fn_rti, sub->rtable);
	lk_rte = rt_fetch(lk_rti, sub->rtable);
	if (!fn_rte_ok(fn_rte) || !lk_rte_ok(sub, lk_rte))
		return false;

	where_quals = sub->jointree->quals != NULL ? make_ands_implicit((Expr *) sub->jointree->quals) : NIL;
	all_quals = list_concat(list_copy(on_quals), where_quals);
	foreach_ptr(Node, c, all_quals)
	{
		RelUseWalk	ru = {.fn_rti = fn_rti,.lk_rti = lk_rti,.join_rti = join_rti};

		if (checkExprHasSubLink(c))
			return false;
		(void) rel_use_walker(c, &ru);
		if (ru.has_join || has_outer_refs(c, 1))
			return false;
		if (ru.has_lk)
		{
			if (ru.has_fn)
			{
				if (e_var != NULL || !match_join_eq(c, fn_rti, lk_rti, &e_var, &lk_expr, &eq_opno, &collid))
					return false;
			}
			else
			{
				if (has_outer_refs(c, 0) ||
					contain_volatile_functions(c) || agg_query_expr_may_raise(sub, c))
					return false;
				lk_quals = lappend(lk_quals, c);
			}
		}
		else
			elem_quals = lappend(elem_quals, c);
	}
	if (e_var == NULL)
		return false;
	if (jtype == JOIN_LEFT)
	{
		bool		strict = false;

		foreach_ptr(Node, w, where_quals)
			strict |= clause_rejects_null_rel(w, lk_rti);
		if (!strict)
			return false;
	}
	if (apply)
	{
		RangeTblRef *fn_rtr = makeNode(RangeTblRef);
		StripNullingCtx sn = {.join_rti = join_rti};
		ScalarArrayOpExpr *saop = build_array_saop(e_var, eq_opno, collid, lk_expr, lk_rte, sub, lk_rti, join_rti, lk_quals);

		fn_rtr->rtindex = fn_rti;
		elem_quals = (List *) strip_nulling_mutator((Node *) elem_quals, &sn);
		sub->jointree = makeFromExpr(list_make1(fn_rtr), (Node *) make_ands_explicit(lappend(elem_quals, saop)));
		sub->hasSubLinks = true;
		lk_rte->inFromCl = false;
		if (join_rti > 0)
		{
			RangeTblEntry *jrte = rt_fetch(join_rti, sub->rtable);

			jrte->jointype = JOIN_INNER;
			jrte->inFromCl = false;
		}
		sub->targetList = list_make1(makeTargetEntry((Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(1), false, true),
													 1, NULL, false));
	}
	return true;
}

static ScalarArrayOpExpr *
rewrite_in_sublink(Query *sub, SubLink *sl, Index fn_rti)
{
	const OpExpr *op;
	const Var  *e_var;
	const Param *prm;
	Oid			opno;
	Query	   *lk_q;
	TargetEntry *tle = NULL;

	if (sl->subLinkType != ANY_SUBLINK || !IsA(sl->testexpr, OpExpr) || !IsA(sl->subselect, Query))
		return NULL;
	op = (const OpExpr *) sl->testexpr;
	if (list_length(op->args) != 2)
		return NULL;
	if (IsA(linitial(op->args), Var) && IsA(lsecond(op->args), Param))
	{
		e_var = linitial(op->args);
		prm = lsecond(op->args);
		opno = op->opno;
	}
	else if (IsA(lsecond(op->args), Var) && IsA(linitial(op->args), Param))
	{
		e_var = lsecond(op->args);
		prm = linitial(op->args);
		opno = get_commutator(op->opno);
		if (!OidIsValid(opno))
			return NULL;
	}
	else
		return NULL;
	if (e_var->varno != fn_rti || e_var->varlevelsup != 0 || e_var->varattno <= 0 ||
		prm->paramkind != PARAM_SUBLINK || prm->paramid != 1)
		return NULL;

	lk_q = (Query *) sl->subselect;
	if (lk_q->commandType != CMD_SELECT || lk_q->rowMarks != NIL || lk_q->hasModifyingCTE ||
		lk_q->hasForUpdate || lk_q->hasTargetSRFs)
		return NULL;
	foreach_node(TargetEntry, te, lk_q->targetList)
	{
		if (te->resjunk)
			continue;
		if (tle != NULL)
			return NULL;
		tle = te;
	}
	if (tle == NULL || !join_op_ok(e_var, (const Node *) tle->expr, opno))
		return NULL;
	if (is_text_type(e_var->vartype) && !sift_text_bytes_equal(op->inputcollid))
		return NULL;
	if (query_has_outer_refs(lk_q) || contain_volatile_functions((Node *) lk_q) ||
		agg_query_expr_may_raise(sub, (Node *) lk_q) || agg_query_reads_rls(lk_q) ||
		query_has_tablesample(lk_q, NULL, NULL))
		return NULL;
	return make_array_saop(e_var, opno, op->inputcollid, copyObject(lk_q), sl->location);
}

static bool
try_rewrite_in(Query *sub, bool apply)
{
	Index		fn_rti;
	const RangeTblEntry *fn_rte;
	List	   *quals;
	List	   *out = NIL;
	bool		changed = false;

	if (list_length(sub->jointree->fromlist) != 1 || !IsA(linitial(sub->jointree->fromlist), RangeTblRef))
		return false;
	fn_rti = linitial_node(RangeTblRef, sub->jointree->fromlist)->rtindex;
	fn_rte = rt_fetch(fn_rti, sub->rtable);
	if (!fn_rte_ok(fn_rte) || sub->jointree->quals == NULL)
		return false;

	quals = make_ands_implicit((Expr *) sub->jointree->quals);
	foreach_ptr(Node, c, quals)
	{
		ScalarArrayOpExpr *saop = IsA(c, SubLink) ? rewrite_in_sublink(sub, (SubLink *) c, fn_rti) : NULL;

		if (saop != NULL)
		{
			changed = true;
			if (!apply)
				return true;
			out = lappend(out, saop);
		}
		else
			out = lappend(out, c);
	}
	if (changed && apply)
	{
		sub->jointree->quals = (Node *) make_ands_explicit(out);
		sub->hasSubLinks = true;
	}
	return changed;
}

static bool
rewrite_exists_sublink(Query *sub, bool apply)
{
	if (sub->commandType != CMD_SELECT || sub->hasAggs || sub->hasWindowFuncs || sub->hasTargetSRFs ||
		sub->hasForUpdate || sub->groupClause != NIL || sub->groupingSets != NIL || sub->havingQual != NULL ||
		sub->limitCount != NULL || sub->limitOffset != NULL || sub->distinctClause != NIL ||
		sub->rowMarks != NIL || sub->setOperations != NULL || sub->cteList != NIL || sub->jointree == NULL)
		return false;
	if (checkExprHasSubLink((Node *) sub->targetList) || has_outer_refs((Node *) sub->targetList, 1) ||
		contain_volatile_functions((Node *) sub->targetList) ||
		agg_query_expr_may_raise(sub, (Node *) sub->targetList))
		return false;
	if (try_rewrite_join(sub, apply))
		return true;
	return try_rewrite_in(sub, apply);
}

typedef struct RewriteCtx
{
	bool		apply;
	bool		changed;
} RewriteCtx;

static bool rewrite_query(Query *q, RewriteCtx *ctx);

static bool
rewrite_walker(Node *n, RewriteCtx *ctx)
{
	if (n == NULL)
		return false;
	if (IsA(n, SubLink))
	{
		SubLink    *sl = (SubLink *) n;

		if (sl->subLinkType == EXISTS_SUBLINK && IsA(sl->subselect, Query))
		{
			if (rewrite_exists_sublink((Query *) sl->subselect, ctx->apply))
			{
				ctx->changed = true;
				if (!ctx->apply)
					return true;
				return false;
			}
			return rewrite_query((Query *) sl->subselect, ctx);
		}
		if (IsA(sl->subselect, Query))
			return rewrite_query((Query *) sl->subselect, ctx);
		return false;
	}
	if (IsA(n, Query))
		return rewrite_query((Query *) n, ctx);
	return expression_tree_walker(n, rewrite_walker, ctx);
}

static bool
rewrite_query(Query *q, RewriteCtx *ctx)
{
	if (q == NULL)
		return false;
	foreach_node(CommonTableExpr, cte, q->cteList)
		if (IsA(cte->ctequery, Query) && rewrite_query((Query *) cte->ctequery, ctx) && !ctx->apply)
			return true;
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL && rewrite_query(rte->subquery, ctx) && !ctx->apply)
			return true;
	if (q->jointree != NULL && rewrite_walker(q->jointree->quals, ctx) && !ctx->apply)
		return true;
	if (rewrite_walker((Node *) q->targetList, ctx) && !ctx->apply)
		return true;
	if (rewrite_walker(q->havingQual, ctx) && !ctx->apply)
		return true;
	return false;
}

bool
sift_agg_exists_lookup_rewrite(Query *q, bool apply)
{
	RewriteCtx	ctx = {.apply = apply};

	if (q == NULL || q->commandType != CMD_SELECT || q->rowMarks != NIL || q->hasModifyingCTE)
		return false;
	rewrite_query(q, &ctx);
	return ctx.changed;
}

typedef struct SubPlanParamWalk
{
	const SubPlan *sp;
	bool		found;
} SubPlanParamWalk;

static bool
subplan_param_walker(Node *n, SubPlanParamWalk *w)
{
	if (n == NULL || w->found)
		return false;
	if (IsA(n, Param))
	{
		const Param *pr = (const Param *) n;

		if (pr->paramkind == PARAM_EXEC && list_member_int(w->sp->parParam, pr->paramid))
			w->found = true;
		return false;
	}
	return expression_tree_walker(n, subplan_param_walker, w);
}

bool
sift_agg_exists_has_subplan_param(const Node *n, const SubPlan *sp)
{
	SubPlanParamWalk w = {.sp = sp};

	(void) subplan_param_walker(unconstify(Node *, n), &w);
	return w.found;
}

static bool
outer_exec_param(const PlannerInfo *root, int paramid)
{
	for (PlannerInfo *r = root->parent_root; r != NULL; r = r->parent_root)
		foreach_node(PlannerParamItem, it, r->plan_params)
			if (it->paramId == paramid)
				return true;
	return false;
}

static void
append_init_unique(List **inits, SubPlan *isp)
{
	foreach_node(SubPlan, seen, *inits)
		if (seen->plan_id == isp->plan_id)
			return;
	*inits = lappend(*inits, isp);
}

typedef struct CollectInitCtx
{
	const AggPlan *p;
	const PlannerInfo *sub;
	const SubPlan *sp;
	List	  **inits;
	bool		ok;
} CollectInitCtx;

static bool
adopt_initplan_ok(const PlannerInfo *root, Param *pr, const SubPlan *isp)
{
	const PlannerInfo *isp_sub = subroot_of(root->glob, isp->plan_id);

	return isp_sub != NULL && initplan_ok((PlannerInfo *) root, pr) &&
		isp->subLinkType == ARRAY_SUBLINK && !agg_query_reads_rls(isp_sub->parse) &&
		!query_has_tablesample(isp_sub->parse, isp_sub, root->glob);
}

static bool
collect_inits_walker(Node *n, CollectInitCtx *c)
{
	if (n == NULL || !c->ok)
		return false;
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || IsA(n, SubLink))
	{
		c->ok = false;
		return true;
	}
	if (IsA(n, Param))
	{
		Param	   *pr = (Param *) n;

		if (pr->paramkind == PARAM_EXTERN)
			return false;
		if (pr->paramkind == PARAM_EXEC && !list_member_int(c->sp->parParam, pr->paramid))
		{
			SubPlan    *isp = initplan_of((PlannerInfo *) c->sub, pr);

			if (isp != NULL)
			{
				if (!adopt_initplan_ok(c->sub, pr, isp))
				{
					c->ok = false;
					return true;
				}
				append_init_unique(c->inits, isp);
				return false;
			}
			isp = initplan_of(c->p->root, pr);
			if (isp != NULL)
			{
				if (!adopt_initplan_ok(c->p->root, pr, isp))
				{
					c->ok = false;
					return true;
				}
				return false;
			}
			if (outer_exec_param(c->p->root, pr->paramid))
				return false;
		}
		c->ok = false;
		return true;
	}
	return expression_tree_walker(n, collect_inits_walker, c);
}

bool
sift_agg_exists_collect_inits(const AggPlan *p, const PlannerInfo *sub, const SubPlan *sp,
							  const Node *clause, List **inits)
{
	CollectInitCtx c = {.p = p,.sub = sub,.sp = sp,.inits = inits,.ok = true};

	(void) collect_inits_walker(unconstify(Node *, clause), &c);
	return c.ok;
}

Cost
sift_agg_exists_inits_cost(const PlannerInfo *root, const List *inits)
{
	Cost		cost = 0;

	foreach_node(SubPlan, isp, inits)
	{
		if (isp->plan_id >= 1 && isp->plan_id <= list_length(root->glob->subplans))
		{
			const Plan *ip = list_nth(root->glob->subplans, isp->plan_id - 1);

			cost += ip->total_cost;
		}
	}
	return cost;
}

void
sift_agg_exists_adopt_inits(PlannerInfo *root, SiftAggExt *ext)
{
	if (ext != NULL && ext->test_inits != NIL)
	{
		root->init_plans = list_concat(root->init_plans, copyObject(ext->test_inits));
		ext->test_inits = NIL;
	}
}
