/*
 * agg/scope/keys.c - the key of the scope a statement binds the pairs to: key = constant or parameter, or key = ANY(array), stated on the pairs relation or in the sub-select that is the pairs,
 * and the other conditions on the pairs, which must be the predicate of the unique btree that makes them (agg/scope/scope.h).
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/typcache.h"

#include "agg/explain.h"
#include "agg/expr/pg.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/scope.h"
#include "core/catname.h"

Node *
sift_agg_strip_relabel(Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	return n;
}

/* The attribute of the pairs relation a Var of the pairs side is: its own, or the one the sub-select or CTE takes it from */
AttrNumber
sift_agg_scope_pairs_attno(const ScopePlan *p, const Var *v)
{
	return v->varno == p->pairs->relid && v->varlevelsup == 0 ? sift_agg_scope_pairs_col(p, v->varattno) : InvalidAttrNumber;
}

AttrNumber
sift_agg_scope_pairs_col(const ScopePlan *p, AttrNumber att)
{
	const TargetEntry *te;

	if (p->pairs_member_att != InvalidAttrNumber)
		return att == p->pairs_member_att ? p->leg.member : InvalidAttrNumber;
	if (p->pairs_query == NULL)
		return att;
	te = att >= 1 && att <= list_length(p->pairs_query->targetList) ? list_nth(p->pairs_query->targetList, att - 1) : NULL;
	return te != NULL && IsA(te->expr, Var) ? ((Var *) te->expr)->varattno : InvalidAttrNumber;
}

bool
sift_agg_scope_key_var(const ScopePlan *p, const Node *n)
{
	return IsA(n, Var) && sift_agg_scope_pairs_attno(p, (const Var *) n) == p->leg.key;
}

/* count(DISTINCT key) of the scope key: the keys whose cube of the row holds a row of the join, which the summary counts as it reads them (a NULL key has no pair in it) */
bool
sift_agg_scope_key_count(const ScopePlan *p, const Aggref *a)
{
	SiftAggKind kind;
	const Node *arg = list_length(a->args) == 1 ? (const Node *) linitial_node(TargetEntry, a->args)->expr : NULL;

	return arg != NULL && sift_agg_agg_kind(a, &kind) && kind == SAGG_COUNT_DISTINCT && sift_agg_scope_key_var(p, arg) &&
		(!type_is_collatable(exprType(arg)) || !OidIsValid(a->inputcollid) || get_collation_isdeterministic(a->inputcollid));
}

bool
sift_agg_scope_distinct_count(ScopePlan *p, const Aggref *a, SiftAggCall *g)
{
	Aggref		plain = *a;
	SiftAggKind kind;
	const Node *arg;
	const Node *flt = NULL;
	const Var  *v;
	int			col;
	int			slot = 0;
	int			fclause = 0;

	plain.aggfilter = NULL;
	if (list_length(a->args) != 1 || !sift_agg_agg_kind(&plain, &kind) || kind != SAGG_COUNT_DISTINCT)
		return false;
	arg = sift_agg_strip_relabel((Node *) linitial_node(TargetEntry, a->args)->expr);
	if (a->aggfilter == NULL && arg != NULL && IsA(arg, CaseExpr))
	{
		const CaseExpr *ce = (const CaseExpr *) arg;
		const CaseWhen *cw;

		if (ce->arg != NULL || list_length(ce->args) != 1 ||
			(ce->defresult != NULL && (!IsA(ce->defresult, Const) || !((Const *) ce->defresult)->constisnull)))
			return false;
		cw = linitial_node(CaseWhen, ce->args);
		flt = sift_agg_strip_relabel((Node *) cw->expr);
		arg = sift_agg_strip_relabel((Node *) cw->result);
	}
	else if (a->aggfilter != NULL)
		flt = sift_agg_strip_relabel((Node *) a->aggfilter);
	v = arg != NULL && IsA(arg, Var) ? (const Var *) arg : NULL;
	col = v != NULL ? sift_agg_scope_index_col(p, v) : -1;
	if (col <= 0 ||
		(type_is_collatable(exprType(arg)) && OidIsValid(a->inputcollid) && !get_collation_isdeterministic(a->inputcollid)))
		return false;
	if (col != p->layout.member_col)
	{
		SiftScopeLayoutDimKind dim_kind;

		if (flt != NULL || p->spec.map_each || p->leaf != NULL)
			return false;
		slot = sift_agg_scope_scalar_dim(p, arg, &dim_kind);
		if (slot < 0)
			return false;
		fclause = SCOPE_FCLAUSE_DIST_DIM;
	}
	else if (!p->layout.has_dsets)
		return false;
	else if (flt != NULL)
	{
		const NullTest *nt;

		if (!IsA(flt, NullTest))
			return false;
		nt = (const NullTest *) flt;
		if (nt->nulltesttype != IS_NOT_NULL || nt->argisrow)
			return false;
		slot = sift_agg_scope_measure_of(p, (const Expr *) sift_agg_strip_relabel((Node *) nt->arg));
		if (slot < 0)
			return false;
		fclause = SCOPE_FCLAUSE_DIST_NOTNULL;
	}
	*g = (SiftAggCall) {.kind = SAGG_COUNT_DISTINCT,.arg = {.attno = slot,.typid = v->vartype},.restype = a->aggtype,.fclause = fclause};
	return true;
}

/* A tuple of the summary is the cube of one key, or of every key the statement names when its scope is one summary: what the count of the keys of the tuple is read from */
bool
sift_agg_scope_key_count_ok(const ScopePlan *p, int nparts)
{
	bool		counts = false;
	bool		dist_ok = true;

	for (int i = 0; i < p->spec.ncols; i++)
		counts |= p->spec.col[i] == SCOPE_COL_KEYS;
	for (int j = 0; j < p->spec.naggs; j++)
		if (p->spec.agg[j].kind == SAGG_COUNT_DISTINCT &&
			((p->spec.has_dim_usage && !(p->spec.map_each && nparts == 1 && p->layout.has_entity_month &&
										 !sift_keymap_type(p->spec.agg[j].arg.typid) &&
										 j < 32 && ((p->spec.map_agg_mask >> j) & 1U) != 0 &&
										 p->spec.agg[j].fclause == SCOPE_FCLAUSE_DIST_NOTNULL)) ||
			 (nparts > 1 && sift_keymap_type(p->spec.agg[j].arg.typid))))
			dist_ok = false;
	return dist_ok && (!counts || (!p->spec.has_dim_usage && (nparts == 1 || p->spec.by_key || (sift_agg_scope_keys_bound(&p->spec) && !sift_agg_scope_keys_listed(&p->spec)))));
}

/* Is opno the equality of the scope key column, under a deterministic collation for a string key */
static bool
key_equality(Oid key_type, Oid opno, Oid inputcollid)
{
	const Oid	opfamily = lookup_type_cache(key_type, TYPECACHE_BTREE_OPFAMILY)->btree_opf;

	if (type_is_collatable(key_type) && OidIsValid(inputcollid) && !get_collation_isdeterministic(inputcollid))
		return false;
	return OidIsValid(opfamily) && get_op_opfamily_strategy(opno, opfamily) == BTEqualStrategyNumber;
}

/*
 * A value the node evaluates once when it starts: an expression of constants, parameters and stable functions (an array of parameters, a cast of one, a setting)
 * that reads no column and runs no sub-plan, so that every row of the join sees the same value
 */
bool
sift_agg_scope_runtime_stable_expr(Node *r)
{
	return !contain_var_clause(r) && !contain_volatile_functions(r) && !contain_subplans(r) && !contain_agg_clause(r) && !contain_window_function(r);
}

static bool
key_operand(Node *r)
{
	if (IsA(r, Const) && ((Const *) r)->constisnull)
		return false;
	return sift_agg_scope_runtime_stable_expr(r);
}

/* key = rhs (or rhs = key) or key = ANY(rhs) by the equality of the key, on the pairs relation (inner: in the sub-select that is the pairs), rhs a value of the run whose values the summary codes */
static bool
key_args(const ScopePlan *p, List *args, Oid opno, Oid inputcollid, bool inner, bool array, Expr **rhs)
{
	Node	   *l,
			   *r;

	if (list_length(args) != 2)
		return false;
	l = sift_agg_strip_relabel(linitial(args));
	r = sift_agg_strip_relabel(lsecond(args));
	if (!array && !IsA(l, Var) && IsA(r, Var))
	{
		Node	   *t = l;

		l = r;
		r = t;
		opno = get_commutator(opno);
	}
	if (!OidIsValid(opno) || !key_equality(p->spec.key_type, opno, inputcollid))
		return false;
	if (!(inner ? IsA(l, Var) && ((Var *) l)->varattno == p->leg.key : sift_agg_scope_key_var(p, l)) || !key_operand(r) ||
		!p->scope->key_codes(p->spec.key_type, array ? get_element_type(exprType(r)) : exprType(r)))
		return false;
	*rhs = (Expr *) r;
	return true;
}

static bool
key_clause(const ScopePlan *p, Node *clause, bool inner, Expr **rhs)
{
	if (IsA(clause, OpExpr))
		return key_args(p, ((OpExpr *) clause)->args, ((OpExpr *) clause)->opno, ((OpExpr *) clause)->inputcollid, inner, false, rhs);
	return IsA(clause, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) clause)->useOr &&
		key_args(p, ((ScalarArrayOpExpr *) clause)->args, ((ScalarArrayOpExpr *) clause)->opno, ((ScalarArrayOpExpr *) clause)->inputcollid, inner, true, rhs);
}

static void
refuse(ScopePlan *p, const char *why)
{
	if (p->why == NULL)
		p->why = why;
}

/* A condition on the pairs as the statement wrote it: over the relation of the sub-select (inner), or over the relations of the statement */
static char *
condition_text(const ScopePlan *p, Node *c, bool inner, bool prefix)
{
	if (inner)
		return deparse_expression(c, deparse_context_for(sift_rel_name(p->leg.rel), p->leg.rel), prefix, false);
	return sift_agg_deparse_planning(p->root, c, prefix);
}


/* The conditions of the statement on the pairs besides the key are the predicate of the unique btree that makes the pairs, no more and no less: it reads exactly the rows that are pairs */
static bool
pairs_predicate_ok(ScopePlan *p, List *rest, bool inner)
{
	List	   *pred = copyObject(p->leg.pred);
	const int	varno = inner ? 1 : p->pairs->relid;

	ChangeVarNodes((Node *) pred, 1, varno, 0);
	foreach_ptr(Node, c, rest)
		if (pred == NIL || !predicate_implied_by(list_make1(c), pred, false))
		{
			refuse(p, psprintf("the scope relation has another condition: %s", condition_text(p, c, inner, true)));
			return false;
		}
	if (pred != NIL && (rest == NIL || !predicate_implied_by(pred, rest, false)))
	{
		refuse(p, psprintf("the pairs of the scope are the rows of its unique btree that satisfy %s: the statement does not state it",
						   condition_text(p, (Node *) make_ands_explicit(pred), inner, false)));
		return false;
	}
	return true;
}

/* Does a condition on the pairs read a column of them other than the scope key: it is another condition, not a binding of the key */
static bool
reads_other_column(const ScopePlan *p, Node *c, bool inner)
{
	foreach_node(Var, v, pull_var_clause(c, PVC_RECURSE_PLACEHOLDERS))
		if ((inner ? v->varattno : sift_agg_scope_pairs_attno(p, v)) != p->leg.key)
			return true;
	return false;
}

/* A read of the keys the statement names: a scan of their members, the ring of one key, a semi join */
bool
sift_agg_scope_key_bound(ScopePlan *p)
{
	if (!p->spec.key_given)
		refuse(p, "the scope key is not bound by an equality or an IN list of constants or parameters");
	return p->spec.key_given;
}

/* The conditions on the pairs are the key = K or key IN (K1, K2, ...), from the statement or from the sub-select, and the predicate of the pairs; no key: every key */
bool
sift_agg_scope_key_filter(ScopePlan *p)
{
	List	   *outer = p->pairs->baserestrictinfo;
	Node	   *quals = p->pairs_query != NULL ? p->pairs_query->jointree->quals : NULL;
	List	   *inner = quals == NULL ? NIL : IsA(quals, List) ? (List *) quals : make_ands_implicit((Expr *) quals);
	List	   *rest_outer = NIL,
			   *rest_inner = NIL;
	Expr	   *rhs = NULL;
	int			nkeys = 0;
	bool		other = false;

	foreach_node(RestrictInfo, ri, outer)
		if (key_clause(p, (Node *) ri->clause, false, &rhs))
			nkeys++;
		else
		{
			rest_outer = lappend(rest_outer, ri->clause);
			other |= reads_other_column(p, (Node *) ri->clause, false);
		}
	foreach_ptr(Node, q, inner)
		if (key_clause(p, q, true, &rhs))
			nkeys++;
		else
		{
			rest_inner = lappend(rest_inner, q);
			other |= reads_other_column(p, q, true);
		}
	if (rhs == NULL && !p->spec.by_key && !other)
		refuse(p, "the scope key is not bound by an equality or an IN list of constants or parameters");
	if (nkeys > 1)
	{
		refuse(p, "the scope key is bound more than once");
		return false;
	}
	if (p->pairs->joininfo != NIL && !p->outer && !p->route)
	{
		refuse(p, psprintf("the scope relation has another condition: %s", condition_text(p, (Node *) linitial_node(RestrictInfo, p->pairs->joininfo)->clause, false, true)));
		return false;
	}
	if (p->pairs_query != NULL && rest_outer != NIL)
	{
		refuse(p, "the sub-select over the scope relation has a condition outside it");
		return false;
	}
	if (!(p->pairs_query != NULL ? pairs_predicate_ok(p, rest_inner, true) : pairs_predicate_ok(p, rest_outer, false)))
		return false;
	if (rhs == NULL)
		return true;
	p->key_expr = rhs;
	p->spec.key_given = true;
	p->spec.key_array = type_is_array(exprType((Node *) rhs));
	return true;
}

const Node *
sift_agg_scope_case_count(const Aggref *a, SiftAggKind kind)
{
	const Node *arg = list_length(a->args) == 1 ? (const Node *) ((const TargetEntry *) linitial(a->args))->expr : NULL;
	const Node *res;
	const Node *pred = a->aggfilter != NULL || (kind != SAGG_COUNT && (kind != SAGG_SUM || a->aggtype != INT8OID)) ? NULL : sift_agg_case_count_pred(arg, kind == SAGG_SUM, &res);

	return pred != NULL && IsA(res, Const) && !((const Const *) res)->constisnull ? pred : NULL;
}

bool
sift_agg_scope_bin_filter(ScopePlan *p, const Node *n, int *meas, int *mask)
{
	if (IsA(n, NullTest))
	{
		const NullTest *nt = (const NullTest *) n;
		const int	m = nt->argisrow ? -1 : sift_agg_scope_measure_of(p, nt->arg);

		if (m < 0 || !((p->layout.bin_meas >> m) & 1))
			return false;
		*meas = m;
		*mask = nt->nulltesttype == IS_NULL ? 32 : 31;
		return true;
	}
	if (IsA(n, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) n;
		const Node *l, *r;
		double		v;
		int			m, ci, st, flip = 0;

		if (list_length(op->args) != 2)
			return false;
		l = linitial(op->args);
		r = lsecond(op->args);
		if (IsA(l, Const))
		{
			const Node *t = l;

			l = r;
			r = t;
			flip = 1;
		}
		if (!IsA(r, Const) || !sift_agg_scope_const_double((const Const *) r, &v))
			return false;
		m = sift_agg_scope_measure_of(p, (const Expr *) l);
		if (m < 0 || !((p->layout.bin_meas >> m) & 1))
			return false;
		ci = v == p->layout.bin_cut[m][0] ? 0 : v == p->layout.bin_cut[m][1] ? 1 : -1;
		st = agg_op_strategy(op->opno, exprType(l));
		if (ci < 0 || st == 0)
			return false;
		if (flip && st != BTEqualStrategyNumber && st != AGG_OP_NE)
			st = BTGreaterStrategyNumber + BTLessStrategyNumber - st;
		*meas = m;
		switch (st)
		{
			case BTEqualStrategyNumber:
				*mask = ci == 0 ? 0x02 : 0x08;
				return true;
			case AGG_OP_NE:
				*mask = ci == 0 ? 0x1D : 0x17;
				return true;
			case BTLessStrategyNumber:
				*mask = ci == 0 ? 0x01 : 0x07;
				return true;
			case BTLessEqualStrategyNumber:
				*mask = ci == 0 ? 0x03 : 0x0F;
				return true;
			case BTGreaterStrategyNumber:
				*mask = ci == 0 ? 0x1C : 0x10;
				return true;
			default:
				*mask = ci == 0 ? 0x1E : 0x18;
				return true;
		}
	}
	if (IsA(n, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) n;
		int			acc = be->boolop == AND_EXPR ? 63 : 0,
					m0 = -1;

		if (be->boolop != AND_EXPR && be->boolop != OR_EXPR)
			return false;
		foreach_ptr(Node, arg, be->args)
		{
			int			m, bm;

			if (!sift_agg_scope_bin_filter(p, arg, &m, &bm) || (m0 >= 0 && m != m0))
				return false;
			m0 = m;
			acc = be->boolop == AND_EXPR ? (acc & bm) : (acc | bm);
		}
		if (m0 < 0)
			return false;
		*meas = m0;
		*mask = acc;
		return true;
	}
	return false;
}

typedef struct ScanByKeyWalk
{
	Index		pairs_relid;
	const Var  *kv;
	bool		in_agg;
} ScanByKeyWalk;

static bool
scan_by_key_bad_walker(Node *n, ScanByKeyWalk *w)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		return v->varno == w->pairs_relid && v->varlevelsup == 0 && (w->in_agg || !equal(v, w->kv));
	}
	if (IsA(n, Aggref) || IsA(n, GroupingFunc) || IsA(n, WindowFunc))
	{
		const bool	saved = w->in_agg;
		bool		bad;

		w->in_agg = true;
		bad = expression_tree_walker(n, scan_by_key_bad_walker, w);
		w->in_agg = saved;
		return bad;
	}
	return expression_tree_walker(n, scan_by_key_bad_walker, w);
}

bool
sift_agg_scope_scan_by_key_ok(const ScopePlan *p, const RelOptInfo *out, const GroupPathExtraData *extra, bool *by_key, Var **key_var)
{
	Var		   *kv = NULL;
	const PathTarget *upper = p->root->upper_targets[UPPERREL_GROUP_AGG];
	ScanByKeyWalk w;

	*by_key = false;
	*key_var = NULL;
	foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, p->root->parse->targetList);

		if (sift_agg_scope_key_var(p, g))
			kv = (Var *) g;
	}
	if (kv == NULL)
		return true;
	if (!p->spec.key_array || kv->vartype != p->spec.key_type || !get_typbyval(kv->vartype) ||
		exprType((Node *) p->key_expr) != get_array_type(p->spec.key_type) ||
		(IsA(p->key_expr, Const) && sift_agg_scope_const_keys((const Const *) p->key_expr) > SCOPE_TOPK_MAX_KEYS))
		return false;
	w = (ScanByKeyWalk) {.pairs_relid = p->pairs->relid,.kv = kv,.in_agg = true};
	foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, p->root->parse->targetList);

		if (!sift_agg_scope_key_var(p, g) && scan_by_key_bad_walker(g, &w))
			return false;
	}
	w.in_agg = false;
	if (scan_by_key_bad_walker((Node *) list_make3(out->reltarget->exprs, extra->havingQual, upper != NULL ? upper->exprs : NIL), &w))
		return false;
	*by_key = true;
	*key_var = kv;
	return true;
}
