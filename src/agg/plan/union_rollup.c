/*
 * agg/plan/union_rollup.c - UNION ALL multi-level rollup fusion (agg/plan/union_rollup.h).
 */
#include "postgres.h"

#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "agg/engine.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/union_rollup.h"
#include "col/am.h"
#include "core/catalog.h"

#define ROLLUP_BIT_CAP		30

static bool
scannable_rel(Oid relid)
{
	Relation	rel;
	bool		found = false;

	if (sift_relid_is_sift_table(relid))
		return true;
	rel = RelationIdGetRelation(relid);
	if (!RelationIsValid(rel))
		return false;
	if (rel->rd_rel->relhasindex)
		foreach_oid(ix, RelationGetIndexList(rel))
			found |= sift_relid_relam(ix) == sift_catalog()->col_am;
	RelationClose(rel);
	return found;
}

static bool
collect_union_all_arms(const Query *q, const Node *n, List **arms)
{
	const SetOperationStmt *op = (const SetOperationStmt *) n;

	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, q->rtable);

		if (rte->rtekind != RTE_SUBQUERY || rte->lateral || rte->security_barrier || rte->subquery == NULL)
			return false;
		*arms = lappend(*arms, rte->subquery);
		return true;
	}
	return IsA(n, SetOperationStmt) && op->op == SETOP_UNION && op->all &&
		collect_union_all_arms(q, op->larg, arms) && collect_union_all_arms(q, op->rarg, arms);
}

static bool
rollup_arm_ok(const Query *b)
{
	return b->commandType == CMD_SELECT && b->setOperations == NULL && b->cteList == NIL &&
		b->rowMarks == NIL && !b->hasWindowFuncs && !b->hasTargetSRFs && !b->hasDistinctOn &&
		b->distinctClause == NIL && b->limitCount == NULL && b->limitOffset == NULL &&
		b->sortClause == NIL && b->groupingSets == NIL && (b->hasAggs || b->groupClause != NIL) &&
		b->jointree != NULL && !contain_volatile_functions((Node *) b);
}

static bool
is_group_rte(const RangeTblEntry *rte)
{
#if PG_VERSION_NUM >= 180000
	return rte->rtekind == RTE_GROUP;
#else
	return false;
#endif
}

static bool
same_rte(const RangeTblEntry *a, const RangeTblEntry *b)
{
	if (a->rtekind != b->rtekind || a->lateral != b->lateral || a->security_barrier != b->security_barrier)
		return false;
	switch (a->rtekind)
	{
		case RTE_RELATION:
			return a->relid == b->relid && a->relkind == b->relkind && a->inh == b->inh &&
				a->tablesample == NULL && b->tablesample == NULL &&
				a->securityQuals == NIL && b->securityQuals == NIL;
		case RTE_CTE:
			return !a->self_reference && !b->self_reference &&
				a->ctelevelsup == b->ctelevelsup && strcmp(a->ctename, b->ctename) == 0;
		case RTE_SUBQUERY:
			return equal(a->subquery, b->subquery);
		case RTE_JOIN:
			return a->jointype == b->jointype && equal(a->joinaliasvars, b->joinaliasvars);
		default:
			return false;
	}
}

static bool
same_rtable(const Query *a, const Query *b)
{
	ListCell   *la = list_head(a->rtable);
	ListCell   *lb = list_head(b->rtable);
	int			idx = 0;

	while (la != NULL && lb != NULL)
	{
		const RangeTblEntry *ra = lfirst_node(RangeTblEntry, la);
		const RangeTblEntry *rb = lfirst_node(RangeTblEntry, lb);

		if (is_group_rte(ra) || is_group_rte(rb))
			break;
		if (!same_rte(ra, rb))
			return false;
		idx++;
		la = lnext(a->rtable, la);
		lb = lnext(b->rtable, lb);
	}
	while (la != NULL && is_group_rte(lfirst_node(RangeTblEntry, la)))
		la = lnext(a->rtable, la);
	while (lb != NULL && is_group_rte(lfirst_node(RangeTblEntry, lb)))
		lb = lnext(b->rtable, lb);
	return la == NULL && lb == NULL && idx > 0;
}

static bool
same_quals(const Node *qa, const Node *qb)
{
	List	   *ca = make_ands_implicit((Expr *) qa);
	List	   *cb = make_ands_implicit((Expr *) qb);

	if (list_length(ca) != list_length(cb))
		return false;
	foreach_ptr(Node, x, ca)
		if (!list_member(cb, x))
			return false;
	foreach_ptr(Node, y, cb)
		if (!list_member(ca, y))
			return false;
	return true;
}

static bool
same_from_and_where(const Query *a, const Query *b)
{
	if (!same_rtable(a, b))
		return false;
	if (!equal(a->jointree->fromlist, b->jointree->fromlist))
		return false;
	return same_quals(a->jointree->quals, b->jointree->quals);
}

static bool
has_scannable_rte(const Query *b)
{
	foreach_node(RangeTblEntry, rte, b->rtable)
		if (rte->rtekind == RTE_RELATION && scannable_rel(rte->relid))
			return true;
	return false;
}

/* Looks up (expr, eqop) in all_keys/all_sgcs, or appends if new. Returns -1 if key budget exceeded. */
static int
find_or_add_key(List **keys, List **sgcs, Node *expr, const SortGroupClause *sgc)
{
	ListCell   *lk,
			   *ls;
	int			i = 0;

	forboth(lk, *keys, ls, *sgcs)
	{
		const SortGroupClause *have = lfirst_node(SortGroupClause, ls);

		if (equal(lfirst(lk), expr) && have->eqop == sgc->eqop)
			return i;
		i++;
	}
	if (i >= Min(SIFT_AGG_MAX_KEYS, ROLLUP_BIT_CAP))
		return -1;
	*keys = lappend(*keys, expr);
	*sgcs = lappend(*sgcs, copyObject((SortGroupClause *) sgc));
	return i;
}

/* Rejects Aggrefs with DISTINCT, ORDER BY, or non-normal kind when branches differ and would need CASE gating. */
static bool
non_fusible_agg_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;

		if (a->aggdistinct != NIL || a->aggorder != NIL || a->aggkind != AGGKIND_NORMAL || a->agglevelsup != 0)
			return true;
	}
	if (IsA(n, Query))
		return true;
	return expression_tree_walker(n, non_fusible_agg_walker, cx);
}

typedef struct UngroupedVarCtx
{
	const List *arm_keys;
	bool		bad;
} UngroupedVarCtx;

/* Checks that no Var outside an Aggref is outside the branch's own group keys (and no WindowFunc/SubLink). */
static bool
expr_safe_for_sets_walker(Node *n, UngroupedVarCtx *ctx)
{
	if (n == NULL || ctx->bad)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref))
		return false;
	if (IsA(n, WindowFunc) || IsA(n, SubLink) || IsA(n, GroupingFunc) || IsA(n, Query))
	{
		ctx->bad = true;
		return true;
	}
	if (list_member(ctx->arm_keys, n))
		return false;
	if (IsA(n, Var))
	{
		ctx->bad = true;
		return true;
	}
	return expression_tree_walker(n, expr_safe_for_sets_walker, ctx);
}

static bool
expr_safe_for_branch(Node *n, const List *arm_keys)
{
	UngroupedVarCtx ctx = {.arm_keys = arm_keys, .bad = false};

	expr_safe_for_sets_walker(n, &ctx);
	return !ctx.bad;
}

static Node *
coerce_branch_expr(Node *e, Oid coltype, int32 coltypmod, Oid colcoll)
{
	Oid			etype = exprType(e);
	int32		etypmod = exprTypmod(e);

	if (IsA(e, Const) && ((Const *) e)->constisnull)
		return (Node *) makeNullConst(coltype, coltypmod, colcoll);
	if (etype != coltype || etypmod != coltypmod)
	{
		Node	   *c = coerce_to_target_type(NULL, e, etype, coltype, coltypmod, COERCION_IMPLICIT, COERCE_IMPLICIT_CAST, -1);

		if (c == NULL)
			c = coerce_to_target_type(NULL, e, etype, coltype, coltypmod, COERCION_ASSIGNMENT, COERCE_IMPLICIT_CAST, -1);
		if (c == NULL)
			return NULL;
		e = c;
	}
	if (type_is_collatable(coltype) && OidIsValid(colcoll) && exprCollation(e) != colcoll)
		e = (Node *) makeRelabelType((Expr *) e, coltype, exprTypmod(e), colcoll, COERCE_IMPLICIT_CAST);
	return e;
}

static Expr *
grouping_eq_const(const GroupingFunc *gf, int32 gval)
{
	OpExpr	   *eq = (OpExpr *) make_opclause(Int4EqualOperator, BOOLOID, false,
											  (Expr *) copyObject(gf),
											  (Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(gval), false, true),
											  InvalidOid, InvalidOid);

	set_opfuncid(eq);
	return (Expr *) eq;
}

static Expr *
make_grouping_case(const GroupingFunc *gf, const List *gvals, const List *exprs, Oid coltype, Oid colcoll)
{
	CaseExpr   *ce = makeNode(CaseExpr);
	int			n = list_length(exprs);

	ce->casetype = coltype;
	ce->casecollid = colcoll;
	ce->arg = NULL;
	ce->location = -1;
	for (int i = 0; i < n - 1; i++)
	{
		CaseWhen   *w = makeNode(CaseWhen);

		w->expr = grouping_eq_const(gf, list_nth_int(gvals, i));
		w->result = copyObject(list_nth(exprs, i));
		w->location = -1;
		ce->args = lappend(ce->args, w);
	}
	ce->defresult = copyObject(llast(exprs));
	return (Expr *) ce;
}

static bool
is_null_const(const Node *n)
{
	return n != NULL && IsA(n, Const) && ((const Const *) n)->constisnull;
}

/* Returns key index j >= 0 if column c is key k_j in every arm containing k_j and NULL in all others; else -1. */
static int
pure_key_column(const List *col_exprs, const List *all_keys, const List *arm_masks, Oid coltype, int32 coltypmod, Oid colcoll)
{
	int			nkeys = list_length(all_keys);
	int			narms = list_length(col_exprs);

	for (int j = 0; j < nkeys; j++)
	{
		Node	   *k = list_nth(all_keys, j);
		Node	   *ck = coerce_branch_expr(copyObject(k), coltype, coltypmod, colcoll);
		bool		match = ck != NULL;
		bool		any_present = false;

		if (!match)
			continue;
		for (int i = 0; i < narms && match; i++)
		{
			uint32		mask = (uint32) list_nth_int(arm_masks, i);
			Node	   *e = list_nth(col_exprs, i);

			if (mask & (1u << j))
			{
				any_present = true;
				match = equal(e, ck);
			}
			else
				match = is_null_const(e);
		}
		if (match && any_present)
			return j;
	}
	return -1;
}

typedef struct CteRefCount
{
	const char *name;
	int			level;
	int			count;
} CteRefCount;

static bool
count_cte_refs_walker(Node *n, CteRefCount *c)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;

		if (rte->rtekind == RTE_CTE && !rte->self_reference &&
			rte->ctelevelsup == (Index) c->level && strcmp(rte->ctename, c->name) == 0)
			c->count++;
		return false;
	}
	if (IsA(n, Query))
	{
		bool		r;

		c->level++;
		r = query_tree_walker((Query *) n, count_cte_refs_walker, c, QTW_EXAMINE_RTES_BEFORE);
		c->level--;
		return r;
	}
	return expression_tree_walker(n, count_cte_refs_walker, c);
}

static bool
try_fuse_union_rollup(Query *q, bool apply)
{
	SetOperationStmt *top_op = (SetOperationStmt *) q->setOperations;
	List	   *arms = NIL;
	Query	   *b0;
	List	   *all_keys = NIL;
	List	   *all_sgcs = NIL;
	List	   *arm_key_lists = NIL;
	List	   *arm_masks = NIL;
	List	   *gvals = NIL;
	bool		branches_distinct = true;
	int			ncols;
	int			narms;
	int			nkeys;
	List	   *fused_cols = NIL;
	List	   *pure_key_idx = NIL;
	Node	   *fused_having = NULL;
	bool		any_having = false;
	GroupingFunc *gf;

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL || q->hasTargetSRFs ||
		q->hasWindowFuncs || q->hasModifyingCTE || q->hasDistinctOn || q->distinctClause != NIL ||
		q->limitCount != NULL || q->limitOffset != NULL || top_op == NULL)
		return false;
	if (!collect_union_all_arms(q, q->setOperations, &arms) || list_length(arms) < 2)
		return false;
	b0 = linitial_node(Query, arms);
	if (!has_scannable_rte(b0))
		return false;
	foreach_node(Query, b, arms)
	{
		uint32		mask = 0;
		List	   *bkeys = NIL;

		if (!rollup_arm_ok(b) || (b != b0 && !same_from_and_where(b0, b)))
			return false;
		foreach_node(SortGroupClause, sgc, b->groupClause)
		{
			Node	   *expr = copyObject(sift_agg_ungroup_expr(b, get_sortgroupclause_expr(sgc, b->targetList)));
			int			kidx;

			if (IsA(expr, Const) || !contain_var_clause(expr) || contain_agg_clause(expr) || checkExprHasSubLink(expr))
				return false;
			kidx = find_or_add_key(&all_keys, &all_sgcs, expr, sgc);
			if (kidx < 0)
				return false;
			mask |= (1u << kidx);
			bkeys = lappend(bkeys, expr);
		}
		arm_key_lists = lappend(arm_key_lists, bkeys);
		arm_masks = lappend_int(arm_masks, (int) mask);
	}
	nkeys = list_length(all_keys);
	narms = list_length(arms);
	if (nkeys == 0)
		return false;
	foreach_int(um, arm_masks)
	{
		int32		gv = 0;

		for (int j = 0; j < nkeys; j++)
			if ((((uint32) um) & (1u << j)) == 0)
				gv |= (1 << (nkeys - 1 - j));
		if (list_member_int(gvals, gv))
			branches_distinct = false;
		gvals = lappend_int(gvals, gv);
	}
	ncols = list_length(top_op->colTypes);
	gf = makeNode(GroupingFunc);
	gf->args = copyObject(all_keys);
	gf->agglevelsup = 0;
	gf->location = -1;
	for (int c = 0; c < ncols; c++)
	{
		Oid			coltype = list_nth_oid(top_op->colTypes, c);
		int32		coltypmod = list_nth_int(top_op->colTypmods, c);
		Oid			colcoll = list_nth_oid(top_op->colCollations, c);
		List	   *col_exprs = NIL;
		bool		all_same = true;
		int			pk_idx;

		for (int i = 0; i < narms; i++)
		{
			Query	   *b = list_nth_node(Query, arms, i);
			List	   *bkeys = list_nth(arm_key_lists, i);
			TargetEntry *te = NULL;
			int			seen = 0;
			Node	   *e;

			foreach_node(TargetEntry, cand, b->targetList)
			{
				if (!cand->resjunk && seen++ == c)
				{
					te = cand;
					break;
				}
			}
			if (te == NULL)
				return false;
			e = copyObject(sift_agg_ungroup_expr(b, (Node *) te->expr));
			if (checkExprHasSubLink(e) || contain_window_function(e) || contain_volatile_functions(e) || !expr_safe_for_branch(e, bkeys))
				return false;
			e = coerce_branch_expr(e, coltype, coltypmod, colcoll);
			if (e == NULL)
				return false;
			if (i > 0 && !equal(linitial(col_exprs), e))
				all_same = false;
			col_exprs = lappend(col_exprs, e);
		}
		if (all_same)
		{
			int			same_pk = pure_key_column(col_exprs, all_keys, arm_masks, coltype, coltypmod, colcoll);

			fused_cols = lappend(fused_cols, linitial(col_exprs));
			if (same_pk >= 0)
			{
				Node	   *k = list_nth(all_keys, same_pk);

				same_pk = (exprType(k) == coltype && exprTypmod(k) == coltypmod && exprCollation(k) == colcoll) ? same_pk : -1;
			}
			pure_key_idx = lappend_int(pure_key_idx, same_pk);
			continue;
		}
		pk_idx = pure_key_column(col_exprs, all_keys, arm_masks, coltype, coltypmod, colcoll);
		if (pk_idx >= 0)
		{
			Node	   *k = list_nth(all_keys, pk_idx);

			if (exprType(k) == coltype && exprTypmod(k) == coltypmod && exprCollation(k) == colcoll)
			{
				fused_cols = lappend(fused_cols, copyObject(k));
				pure_key_idx = lappend_int(pure_key_idx, pk_idx);
			}
			else
			{
				fused_cols = lappend(fused_cols, coerce_branch_expr(copyObject(k), coltype, coltypmod, colcoll));
				pure_key_idx = lappend_int(pure_key_idx, -1);
			}
			continue;
		}
		if (!branches_distinct)
			return false;
		foreach_ptr(Node, ce, col_exprs)
			if (non_fusible_agg_walker(ce, NULL))
				return false;
		fused_cols = lappend(fused_cols, make_grouping_case(gf, gvals, col_exprs, coltype, colcoll));
		pure_key_idx = lappend_int(pure_key_idx, -1);
	}
	foreach_node(Query, b, arms)
		any_having |= (b->havingQual != NULL);
	if (any_having)
	{
		List	   *h_arms = NIL;

		if (!branches_distinct)
			return false;
		for (int i = 0; i < narms; i++)
		{
			Query	   *b = list_nth_node(Query, arms, i);
			List	   *bkeys = list_nth(arm_key_lists, i);
			Expr	   *cond = grouping_eq_const(gf, list_nth_int(gvals, i));

			if (b->havingQual != NULL)
			{
				Node	   *h = copyObject(sift_agg_ungroup_expr(b, b->havingQual));

				if (checkExprHasSubLink(h) || contain_volatile_functions(h) ||
					non_fusible_agg_walker(h, NULL) || !expr_safe_for_branch(h, bkeys))
					return false;
				cond = (Expr *) make_and_qual((Node *) cond, h);
			}
			h_arms = lappend(h_arms, cond);
		}
		fused_having = (Node *) make_orclause(h_arms);
	}
	if (!apply)
		return true;

	/* Build fused Query in-place on q. */
	{
		List	   *new_rtable = NIL;
		List	   *new_tlist = NIL;
		List	   *new_group = NIL;
		List	   *new_sets = NIL;
		int			key_refs[Min(SIFT_AGG_MAX_KEYS, ROLLUP_BIT_CAP)];
		Index		max_ref = 0;
		int			c = 0;

		foreach_node(RangeTblEntry, rte, b0->rtable)
			if (!is_group_rte(rte))
				new_rtable = lappend(new_rtable, copyObject(rte));
		IncrementVarSublevelsUp((Node *) new_rtable, -1, 1);

		foreach_node(TargetEntry, te, q->targetList)
			if (!te->resjunk && te->ressortgroupref > max_ref)
				max_ref = te->ressortgroupref;
		for (int j = 0; j < nkeys; j++)
			key_refs[j] = 0;

		foreach_node(TargetEntry, orig_te, q->targetList)
		{
			TargetEntry *nte;
			int			pk_idx;

			if (orig_te->resjunk)
				continue;
			pk_idx = list_nth_int(pure_key_idx, c);
			nte = makeTargetEntry(copyObject(list_nth(fused_cols, c)), c + 1,
								  orig_te->resname ? pstrdup(orig_te->resname) : NULL, false);
			nte->ressortgroupref = orig_te->ressortgroupref;
			if (pk_idx >= 0 && key_refs[pk_idx] == 0)
			{
				if (nte->ressortgroupref == 0)
					nte->ressortgroupref = ++max_ref;
				key_refs[pk_idx] = (int) nte->ressortgroupref;
			}
			new_tlist = lappend(new_tlist, nte);
			c++;
		}
		for (int j = 0; j < nkeys; j++)
		{
			SortGroupClause *sgc = copyObject(list_nth_node(SortGroupClause, all_sgcs, j));

			if (key_refs[j] == 0)
			{
				TargetEntry *jte = makeTargetEntry(copyObject(list_nth(all_keys, j)),
												   list_length(new_tlist) + 1, NULL, true);

				jte->ressortgroupref = ++max_ref;
				key_refs[j] = (int) jte->ressortgroupref;
				new_tlist = lappend(new_tlist, jte);
			}
			sgc->tleSortGroupRef = (Index) key_refs[j];
			new_group = lappend(new_group, sgc);
			gf->refs = lappend_int(gf->refs, key_refs[j]);
		}
		foreach_int(um, arm_masks)
		{
			GroupingSet *gs = makeNode(GroupingSet);

			gs->location = -1;
			if (um == 0)
			{
				gs->kind = GROUPING_SET_EMPTY;
				gs->content = NIL;
			}
			else
			{
				gs->kind = GROUPING_SET_SIMPLE;
				for (int j = 0; j < nkeys; j++)
					if (((uint32) um) & (1u << j))
						gs->content = lappend_int(gs->content, key_refs[j]);
			}
			new_sets = lappend(new_sets, gs);
		}
		/* Patch gf->refs inside every CaseExpr / Having GroupingFunc. */
		{
			List	   *gfs = pull_var_clause((Node *) list_make2(new_tlist, fused_having),
											  PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS);

			foreach_ptr(Node, gn, gfs)
				if (IsA(gn, GroupingFunc))
					((GroupingFunc *) gn)->refs = list_copy(gf->refs);
		}
		IncrementVarSublevelsUp((Node *) new_tlist, -1, 1);
		IncrementVarSublevelsUp(fused_having, -1, 1);

		q->setOperations = NULL;
		q->rtable = new_rtable;
		q->rteperminfos = copyObject(b0->rteperminfos);
		q->jointree = copyObject(b0->jointree);
		IncrementVarSublevelsUp((Node *) q->jointree, -1, 1);
		q->targetList = new_tlist;
		q->groupClause = new_group;
		{
			GroupingSet *top_gs = makeNode(GroupingSet);

			top_gs->kind = GROUPING_SET_SETS;
			top_gs->content = new_sets;
			top_gs->location = -1;
			q->groupingSets = list_make1(top_gs);
		}
		q->havingQual = fused_having;
		q->hasAggs = true;
		q->hasGroupRTE = false;
		q->hasSubLinks = b0->hasSubLinks;
		foreach_node(CommonTableExpr, cte, q->cteList)
		{
			CteRefCount rc = {.name = cte->ctename, .level = -1, .count = 0};

			count_cte_refs_walker((Node *) q, &rc);
			if (rc.count > 0)
				cte->cterefcount = rc.count;
		}
	}
	return true;
}

typedef struct RollupWalk
{
	bool		apply;
	bool		found;
} RollupWalk;

static bool
rollup_walker(Node *n, RollupWalk *w)
{
	Query	   *q;

	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, rollup_walker, w);
	q = (Query *) n;
	if (q->setOperations != NULL && try_fuse_union_rollup(q, w->apply))
	{
		w->found = true;
		if (!w->apply)
			return true;
	}
	foreach_node(CommonTableExpr, cte, q->cteList)
		if (rollup_walker(cte->ctequery, w) && !w->apply)
			return true;
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier &&
			!q->hasWindowFuncs && q->sortClause == NIL &&
			rollup_walker((Node *) rte->subquery, w) && !w->apply)
			return true;
	if (q->hasSubLinks)
		return query_tree_walker(q, rollup_walker, w, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
	return false;
}

bool
sift_agg_union_rollup(Query *q, bool apply)
{
	RollupWalk	w = {.apply = apply};

	if (q == NULL || q->commandType != CMD_SELECT)
		return false;
	rollup_walker((Node *) q, &w);
	return w.found;
}
