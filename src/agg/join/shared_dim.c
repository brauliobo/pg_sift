/*
 * agg/join/shared_dim.c - shared dimension hash tables across Sift Aggregate nodes in one statement (agg/join/lookup.h).
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the tables */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/dim_cache.h"
#include "agg/exec/int.h"
#include "agg/fuse/keys.h"
#include "agg/join/lookup.h"
#include "agg/scan_src.h"
#include "agg/session.h"
#include "core/compat.h"
#include "core/memtrack.h"

struct SiftAggSharedDim
{
	const EState *estate;
	Oid			relid;
	char	   *sig;
	SiftStarShape shape;
	List	   *key;			/* the expressions of the keys and payload columns and the conditions of the scan, with the relation numbered 1: what makes two tables the same */
	List	   *pay;
	List	   *qual;
	bool		ready;
	SiftStarDim dim;
	MemoryContext cx;
	MemoryContextCallback forget;
	SiftAggSharedDim *next;
};

static SiftAggSharedDim *shared_dims;

static void
shared_dim_forget(void *arg)
{
	for (SiftAggSharedDim **at = &shared_dims; *at != NULL; at = &(*at)->next)
		if (*at == arg)
		{
			*at = ((SiftAggSharedDim *) arg)->next;
			return;
		}
}

typedef struct Renumber
{
	Index		scanrelid;
	Index		to_varno;
	bool		same;			/* nothing that differs from one node to the next: a Var of another relation, a parameter, a sub-plan */
} Renumber;

/* the Vars of the scan as the relation to_varno (default 1), so that the same scan of two nodes (other range table entries) is equal */
static Node *
renumber(Node *n, Renumber *c)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		c->same &= v->varlevelsup == 0 && v->varno == c->scanrelid;
		v->varno = v->varnosyn = c->to_varno != 0 ? c->to_varno : 1;
		return (Node *) v;
	}
	c->same &= !IsA(n, Param) && !IsA(n, SubPlan) && !IsA(n, AlternativeSubPlan);
	return expression_tree_mutator(n, renumber, c);
}

/* the conditions that choose the rows of a scan of the table: those of a sequential scan, and the index conditions and the predicate of a partial index of an index scan */
static bool
scan_conditions(const PlanState *ps, Renumber *rn, List **qual)
{
	List	   *conds;
	List	   *pred;

	if (IsA(ps->plan, IndexOnlyScan) || !sift_agg_plan_scan_quals(ps, &conds, &pred))
		return false;
	*qual = list_concat_copy((List *) renumber((Node *) conds, rn), pred);
	return true;
}

typedef struct SubVarCtx
{
	Index		scanrelid;
	const List *tlist;
	bool		ok;
} SubVarCtx;

static Node *
sub_var_mutator(Node *n, SubVarCtx *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && v->varno == c->scanrelid)
		{
			if (v->varattno < 1 || v->varattno > list_length(c->tlist))
			{
				c->ok = false;
				return NULL;
			}
			return (Node *) copyObject(((const TargetEntry *) list_nth(c->tlist, v->varattno - 1))->expr);
		}
	}
	return expression_tree_mutator(n, sub_var_mutator, c);
}

static bool
plain_projection(const Plan *p)
{
	foreach_node(TargetEntry, te, p->targetlist)
		if (!IsA(te->expr, Var) && !IsA(te->expr, Const))
			return false;
	return true;
}

static const PlanState *
unwrap_subquery(const PlanState *ps)
{
	while (ps != NULL && IsA(ps, SubqueryScanState))
	{
		if (!plain_projection(ps->plan) || ps->plan->qual != NIL || ps->plan->initPlan != NIL || ps->subPlan != NIL ||
			((const SubqueryScanState *) ps)->subplan == NULL)
			return NULL;
		ps = ((const SubqueryScanState *) ps)->subplan;
	}
	return ps;
}

static Node *
resolve_subquery_expr(const PlanState *ps, Node *e, const PlanState **base_ps)
{
	Node	   *cur = copyObject(e);

	while (ps != NULL && IsA(ps, SubqueryScanState))
	{
		const PlanState *sub = ((const SubqueryScanState *) ps)->subplan;
		SubVarCtx	c = {0};

		if (!plain_projection(ps->plan) || ps->plan->qual != NIL || ps->plan->initPlan != NIL || ps->subPlan != NIL || sub == NULL)
			return NULL;
		c.scanrelid = ((const SubqueryScan *) ps->plan)->scan.scanrelid;
		c.tlist = sub->plan->targetlist;
		c.ok = true;
		cur = sub_var_mutator(cur, &c);
		if (!c.ok)
			return NULL;
		ps = sub;
	}
	*base_ps = ps;
	return cur;
}

typedef struct CanonCtx
{
	const List *params;
	Bitmapset  *cte_params;
} CanonCtx;

typedef struct CanonExpr
{
	const List *params;
	Index		rti;
	bool		ok;
	bool		keyed;
} CanonExpr;

static Node *
canonical_expr(Node *n, CanonExpr *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		if (v->varno == c->rti && c->rti != 0)
			v->varno = 1;
		else if (v->varno != OUTER_VAR && v->varno != INNER_VAR && v->varno != INDEX_VAR)
			c->ok = false;
		c->ok &= v->varlevelsup == 0 && (!c->keyed || v->varattno > 0);
		v->varnosyn = v->varattnosyn = 0;
		v->varnullingrels = NULL;
		return (Node *) v;
	}
	if (IsA(n, Param))
	{
		Param	   *prm = copyObject((Param *) n);

		if (prm->paramkind == PARAM_EXTERN && !c->keyed)
			return (Node *) prm;
		if (prm->paramkind == PARAM_EXEC)
			foreach_node(NestLoopParam, nlp, c->params)
				if (nlp->paramno == prm->paramid)
				{
					prm->paramid = foreach_current_index(nlp);
					return (Node *) prm;
				}
		c->ok = false;
		return NULL;
	}
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || IsA(n, PlaceHolderVar) ||
		(c->keyed && IsA(n, CoerceToDomain)))
	{
		c->ok = false;
		return NULL;
	}
	return expression_tree_mutator(n, canonical_expr, c);
}

static bool
canon_node(StringInfo buf, Node *n, CanonExpr *c)
{
	Node	   *canon = canonical_expr(n, c);

	if (!c->ok || sift_agg_session_dependent(n))
		return false;
	appendStringInfo(buf, ":%s", nodeToString(canon));
	return true;
}

static bool
canon_projection(StringInfo buf, const Plan *p, CanonExpr *c)
{
	if (expression_returns_set((Node *) p->targetlist))
		return false;
	foreach_node(TargetEntry, te, p->targetlist)
	{
		appendStringInfo(buf, ":%d", te->resno);
		if (!canon_node(buf, (Node *) te->expr, c))
			return false;
	}
	return true;
}

static bool
unsafe_private_expr(Node *n, void *arg)
{
	if (n == NULL || IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList) ||
		IsA(n, Integer) || IsA(n, Float) || IsA(n, String) || IsA(n, Boolean) || IsA(n, BitString))
		return false;
	if (IsA(n, Param))
		return ((const Param *) n)->paramkind != PARAM_EXTERN;
	return IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) ||
		expression_tree_walker(n, unsafe_private_expr, arg);
}

static bool
canon_scan(StringInfo buf, const Scan *scan, EState *estate, CanonExpr *c)
{
	const Plan *p = &scan->plan;

	appendStringInfo(buf, ":%u", exec_rt_fetch(scan->scanrelid, estate)->relid);
	if (IsA(p, IndexScan))
	{
		const IndexScan *ix = (const IndexScan *) p;

		appendStringInfo(buf, ":%u:%d:%s", ix->indexid, ix->indexorderdir, nodeToString(ix->indexorderbyops));
		return canon_node(buf, (Node *) ix->indexqual, c) && canon_node(buf, (Node *) ix->indexqualorig, c) &&
			canon_node(buf, (Node *) ix->indexorderby, c) && canon_node(buf, (Node *) ix->indexorderbyorig, c);
	}
	if (IsA(p, IndexOnlyScan))
	{
		const IndexOnlyScan *ix = (const IndexOnlyScan *) p;

		appendStringInfo(buf, ":%u:%d", ix->indexid, ix->indexorderdir);
		return canon_node(buf, (Node *) ix->indexqual, c) && canon_node(buf, (Node *) ix->recheckqual, c) &&
			canon_node(buf, (Node *) ix->indexorderby, c) && canon_node(buf, (Node *) ix->indextlist, c);
	}
	return true;
}

char *
sift_dimcache_keyed_identity(const PlanState *scan, const List *params)
{
	const Plan *p = scan->plan;
	CanonExpr	c = {.params = params,.rti = ((const Scan *) p)->scanrelid,.ok = true,.keyed = true};
	StringInfoData buf;

	initStringInfo(&buf);
	appendStringInfo(&buf, "keyed:%u:%d", GetUserId(), nodeTag(p));
	foreach_node(NestLoopParam, param, params)
	{
		const Var  *var = param->paramval;

		appendStringInfo(&buf, ":%u:%d:%u", var->vartype, var->vartypmod, var->varcollid);
	}
	if (!canon_scan(&buf, (const Scan *) p, scan->state, &c) ||
		!canon_node(&buf, (Node *) p->qual, &c) || !canon_projection(&buf, p, &c))
	{
		pfree(buf.data);
		return NULL;
	}
	return buf.data;
}

static bool
canon_nest_params(StringInfo buf, const List *params, CanonExpr *c)
{
	appendStringInfo(buf, ":%d", list_length(params));
	foreach_node(NestLoopParam, nlp, params)
		if (!canon_node(buf, (Node *) nlp->paramval, c))
			return false;
	return true;
}

static bool plan_canon_str_cx(const PlanState *ps, CanonCtx *cx, StringInfo buf);

static bool
canon_join(const PlanState *ps, CanonCtx *cx, StringInfo buf, CanonExpr *c)
{
	const Join *j = (const Join *) ps->plan;
	CanonCtx	inner;

	appendStringInfo(buf, ":%d:%d", j->jointype, j->inner_unique);
	if (!canon_node(buf, (Node *) j->joinqual, c) || !plan_canon_str_cx(outerPlanState(ps), cx, buf))
		return false;
	inner = *cx;
	if (IsA(j, NestLoop))
	{
		const NestLoop *nl = (const NestLoop *) j;

		inner.params = list_concat_copy(cx->params, nl->nestParams);
		if (!canon_nest_params(buf, nl->nestParams, c))
			return false;
	}
	else
	{
		const HashJoin *hj = (const HashJoin *) j;

		appendStringInfo(buf, ":%s:%s", nodeToString(hj->hashoperators), nodeToString(hj->hashcollations));
		if (!canon_node(buf, (Node *) hj->hashclauses, c) || !canon_node(buf, (Node *) hj->hashkeys, c))
			return false;
	}
	const bool	ok = plan_canon_str_cx(innerPlanState(ps), &inner, buf);

	cx->cte_params = inner.cte_params;
	return ok;
}

static bool
canon_agg(const SiftAggState *st, CanonCtx *cx, StringInfo buf, CanonExpr *c)
{
	const CustomScan *cs = (const CustomScan *) st->css.ss.ps.plan;
	const Plan *p = &cs->scan.plan;
	const SiftAggSpec *sp = st->spec;
	const SiftAggExt *x = sp->ext;
	const TupleDesc desc = st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;

	if (sp->rows || sp->topk != 0 || sp->lock_k != 0 || sp->par_strategy != 0 ||
		sp->nparts > 0 || sp->prune != NULL || sp->prune_array != NULL || sp->prune_opt != NIL || st->pg_fallback != NULL ||
		(x != NULL ? x->ndims : 0) != list_length(st->css.custom_ps) ||
		sift_agg_group_order_may_raise(sp) || unsafe_private_expr((Node *) cs->custom_private, NULL) ||
		sift_agg_session_dependent((Node *) cs->custom_private))
		return false;
	/* The executor's packed spec includes predicates, streams, row tests and group order. */
	appendStringInfo(buf, ":%u:%s:%s:%s", cs->flags, nodeToString(cs->custom_private),
					 nodeToString(p->extParam), nodeToString(p->allParam));
	for (int a = 0; a < desc->natts; a++)
	{
		const Form_pg_attribute att = TupleDescAttr(desc, a);

		appendStringInfo(buf, ":%u:%d:%u", att->atttypid, att->atttypmod, att->attcollation);
	}
	foreach_ptr(PlanState, child, st->css.custom_ps)
		if (!plan_canon_str_cx(child, cx, buf))
			return false;
	return canon_node(buf, (Node *) p->qual, c) && canon_projection(buf, p, c);
}

static bool
plan_canon_str_cx(const PlanState *ps, CanonCtx *cx, StringInfo buf)
{
	const Plan *p = ps->plan;
	CanonExpr	c = {.params = cx->params,.ok = true};
	bool		ok;

	if (p->initPlan != NIL || ps->subPlan != NIL || p->parallel_aware)
		return false;
	appendStringInfo(buf, "(%d", nodeTag(p));
	switch (nodeTag(p))
	{
		case T_CustomScan:
			ok = ((const CustomScan *) p)->methods == &sift_agg_plan_methods &&
				canon_agg((const SiftAggState *) ps, cx, buf, &c);
			break;
		case T_NestLoop:
		case T_HashJoin:
			ok = canon_join(ps, cx, buf, &c) && canon_node(buf, (Node *) p->qual, &c) && canon_projection(buf, p, &c);
			break;
		case T_Hash:
			ok = p->qual == NIL && canon_node(buf, (Node *) ((const Hash *) p)->hashkeys, &c) &&
				plan_canon_str_cx(outerPlanState(ps), cx, buf);
			break;
		case T_SubqueryScan:
			c.rti = ((const SubqueryScan *) p)->scan.scanrelid;
			ok = plan_canon_str_cx(((const SubqueryScanState *) ps)->subplan, cx, buf) &&
				canon_node(buf, (Node *) p->qual, &c) && canon_projection(buf, p, &c);
			break;
		case T_CteScan:
		{
			const CteScan *cs = (const CteScan *) p;
			const PlanState *producer = ((const CteScanState *) ps)->cteplanstate;

			/* A CteScan discards its tuplestore only for changed parameters of the producer. */
			if (!bms_is_empty(producer->plan->extParam) || !bms_is_empty(producer->chgParam))
				return false;
			cx->cte_params = bms_add_member(cx->cte_params, cs->cteParam);
			appendStringInfo(buf, ":%d:%d", cs->ctePlanId, cs->cteParam);
			c.rti = cs->scan.scanrelid;
			ok = canon_node(buf, (Node *) p->qual, &c) && canon_projection(buf, p, &c);
			break;
		}
		case T_ValuesScan:
			c.rti = ((const ValuesScan *) p)->scan.scanrelid;
			ok = canon_node(buf, (Node *) ((const ValuesScan *) p)->values_lists, &c) &&
				canon_node(buf, (Node *) p->qual, &c) && canon_projection(buf, p, &c);
			break;
		case T_SeqScan:
		case T_IndexScan:
		case T_IndexOnlyScan:
			c.rti = ((const Scan *) p)->scanrelid;
			ok = canon_scan(buf, (const Scan *) p, ps->state, &c) &&
				canon_node(buf, (Node *) p->qual, &c) && canon_projection(buf, p, &c);
			break;
		default:
			return false;
	}
	appendStringInfoChar(buf, ')');
	return ok;
}

typedef struct NlPayload
{
	const PlanState *inner;
	bool		ok;
} NlPayload;

static Node *
nl_payload(Node *n, NlPayload *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (IsA(n, Var) && ((const Var *) n)->varno == INNER_VAR)
	{
		const Var  *v = (const Var *) n;
		const PlanState *base;
		const List *tlist = c->inner->plan->targetlist;
		Node	   *e;
		Node	   *resolved;
		Renumber	rn = {.same = true};

		if (v->varattno < 1 || v->varattno > list_length(tlist))
			return (c->ok = false), NULL;
		e = (Node *) ((const TargetEntry *) list_nth(tlist, v->varattno - 1))->expr;
		resolved = resolve_subquery_expr(c->inner, e, &base);
		if (resolved == NULL)
			return (c->ok = false), NULL;
		rn.scanrelid = ((const Scan *) base->plan)->scanrelid;
		e = renumber(resolved, &rn);
		c->ok = rn.same;
		return e;
	}
	c->ok &= !IsA(n, Param) && !IsA(n, SubPlan) && !IsA(n, AlternativeSubPlan) && !IsA(n, PlaceHolderVar);
	return expression_tree_mutator(n, nl_payload, c);
}

static bool
nestloop_open(const NestLoopState *nls, List *kexprs, List *pexprs, List **key_out, List **pay_out, char **sig_out)
{
	const NestLoop *nl = (const NestLoop *) nls->js.ps.plan;
	const PlanState *outer = outerPlanState(nls);
	const PlanState *inner = innerPlanState(nls);
	const PlanState *leaf = unwrap_subquery(inner);
	CanonCtx	cx = {0};
	CanonExpr	c = {.params = nl->nestParams,.ok = true};
	CanonExpr	outer_slots = {.ok = true};
	NlPayload	payload = {.ok = true};
	StringInfoData buf;
	bool		limited;

	if (nl->join.jointype != JOIN_INNER || nl->join.plan.qual != NIL || nl->join.joinqual != NIL ||
		nl->join.plan.initPlan != NIL || nls->js.ps.subPlan != NIL || leaf == NULL ||
		nl->join.plan.parallel_aware || !plain_projection(&nl->join.plan))
		return false;
	limited = IsA(leaf, LimitState);
	if (limited)
	{
		const Limit *lim = (const Limit *) leaf->plan;
		const Const *count = (const Const *) lim->limitCount;

		if (leaf != inner || lim->limitOption != LIMIT_OPTION_COUNT || lim->limitOffset != NULL ||
			count == NULL || !IsA(count, Const) || count->constisnull || count->consttype != INT8OID ||
			DatumGetInt64(count->constvalue) != 1 || lim->plan.qual != NIL ||
			lim->plan.initPlan != NIL || leaf->subPlan != NIL)
			return false;
		inner = outerPlanState(leaf);
		leaf = unwrap_subquery(inner);
	}
	if (leaf == NULL || (!IsA(leaf->plan, SeqScan) && !IsA(leaf->plan, IndexScan)) ||
		leaf->plan->initPlan != NIL || leaf->subPlan != NIL || leaf->plan->parallel_aware ||
		!plain_projection(leaf->plan))
		return false;
	payload.inner = inner;
	*key_out = (List *) nl_payload((Node *) kexprs, &payload);
	*pay_out = (List *) nl_payload((Node *) pexprs, &payload);
	if (!payload.ok)
		return false;

	c.rti = ((const Scan *) leaf->plan)->scanrelid;
	initStringInfo(&buf);
	appendStringInfo(&buf, "NL:%d:%d:%d:%s", limited, nodeTag(leaf->plan), nl->join.inner_unique,
					 nodeToString(nl->join.plan.extParam));
	/* A statement-wide entry may depend on its bound loop keys and on invariant CTEs. */
	if (!canon_nest_params(&buf, nl->nestParams, &outer_slots) ||
		!plan_canon_str_cx(outer, &cx, &buf) ||
		!canon_scan(&buf, (const Scan *) leaf->plan, leaf->state, &c) ||
		!canon_node(&buf, (Node *) leaf->plan->qual, &c) ||
		!bms_is_subset(outer->plan->extParam, cx.cte_params) ||
		!bms_is_subset(nl->join.plan.extParam, cx.cte_params))
	{
		bms_free(cx.cte_params);
		pfree(buf.data);
		return false;
	}
	bms_free(cx.cte_params);
	*sig_out = buf.data;
	return true;
}

static List *
target_exprs_of(const List *tlist, const AttrNumber *col, int n)
{
	List	   *out = NIL;

	for (int i = 0; i < n; i++)
		out = lappend(out, ((const TargetEntry *) list_nth(tlist, col[i] - 1))->expr);
	return out;
}

static bool
keys_equal(const SiftAggSharedDim *e, const SiftStarShape *sh, const List *key)
{
	const bool	e_dedup = sift_star_filters(e->shape.mode) && !e->shape.on && !sift_star_period(e->shape.mode) && e->shape.npay == 0;
	const bool	sh_dedup = sift_star_filters(sh->mode) && !sh->on && !sift_star_period(sh->mode) && sh->npay == 0;

	if ((e_dedup && !sh_dedup) ||
		sift_star_period(e->shape.mode) != sift_star_period(sh->mode) || e->shape.nkeys != sh->nkeys || e->shape.null_safe != sh->null_safe ||
		e->shape.date_to_ts_mask != sh->date_to_ts_mask || e->shape.dim_date_to_ts_mask != sh->dim_date_to_ts_mask ||
		e->dim.bytes > sh->budget || !equal(e->key, key))
		return false;
	for (int k = 0; k < sh->nkeys; k++)
		if (e->shape.kcls[k] != sh->kcls[k])
			return false;
	return true;
}

static bool
pay_found(const SiftAggSharedDim *e, const SiftStarShape *sh, const List *pay, int *pay_of)
{
	for (int c = 0; c < sh->npay; c++)
	{
		pay_of[c] = -1;
		for (int j = 0; j < e->shape.npay && pay_of[c] < 0; j++)
			if (e->shape.pcls[j] == sh->pcls[c] && e->shape.pwidth[j] == sh->pwidth[c] && equal(list_nth(e->pay, j), list_nth(pay, c)))
				pay_of[c] = j;
		if (pay_of[c] < 0)
			return false;
	}
	return true;
}

SiftAggSharedDim *
sift_agg_shared_dim_open(const PlanState *ps, const SiftAggXDim *xd, const SiftStarShape *sh, SiftStarDim *dim, bool *hit)
{
	EState	   *estate = ps->state;
	const PlanState *base_ps = NULL;
	List	   *kexprs = NIL,
			   *pexprs = NIL;
	MemoryContext cx,
				old;
	SiftAggSharedDim *h;
	List	   *key,
			   *pay,
			   *qual = NIL;
	Oid			relid = InvalidOid;
	char	   *sig = NULL;
	int			pay_of[SIFT_STAR_MAX_PAY];

	*hit = false;
	if (sift_star_preserves_dim(sh->mode) || ps->plan->initPlan != NIL || ps->subPlan != NIL)
		return NULL;
	foreach_ptr(Expr, e, target_exprs_of(ps->plan->targetlist, xd->kcol, xd->nkeys))
	{
		const PlanState *b = NULL;
		Node	   *re = resolve_subquery_expr(ps, (Node *) e, &b);

		if (re == NULL || (base_ps != NULL && b != base_ps))
			return NULL;
		base_ps = b;
		kexprs = lappend(kexprs, re);
	}
	foreach_ptr(Expr, e, target_exprs_of(ps->plan->targetlist, xd->pcol, xd->npay))
	{
		const PlanState *b = NULL;
		Node	   *re = resolve_subquery_expr(ps, (Node *) e, &b);

		if (re == NULL || (base_ps != NULL && b != base_ps))
			return NULL;
		base_ps = b;
		pexprs = lappend(pexprs, re);
	}
	if (base_ps == NULL)
		base_ps = unwrap_subquery(ps);
	if (base_ps == NULL)
		return NULL;
	if (IsA(base_ps, NestLoopState))
	{
		if (!nestloop_open((const NestLoopState *) base_ps, kexprs, pexprs, &key, &pay, &sig))
			return NULL;
	}
	else
	{
		const Scan *scan = (const Scan *) base_ps->plan;
		Renumber	rn = {.scanrelid = scan->scanrelid,.same = true};

		if (!bms_is_empty(ps->plan->extParam) || base_ps->plan->initPlan != NIL || !scan_conditions(base_ps, &rn, &qual))
			return NULL;
		key = (List *) renumber((Node *) kexprs, &rn);
		pay = (List *) renumber((Node *) pexprs, &rn);
		relid = exec_rt_fetch(scan->scanrelid, estate)->relid;
		if (!rn.same || !OidIsValid(relid) || sift_agg_session_dependent((Node *) list_make3(qual, key, pay)))
			return NULL;
	}
	for (SiftAggSharedDim *e = shared_dims; e != NULL; e = e->next)
		if (e->ready && e->estate == estate && e->relid == relid &&
			(e->sig == NULL) == (sig == NULL) && (sig == NULL || strcmp(e->sig, sig) == 0) &&
			equal(e->qual, qual) && keys_equal(e, sh, key) && pay_found(e, sh, pay, pay_of))
		{
			sift_star_dim_view(dim, &e->dim, sh, pay_of);
			if (sig != NULL)
				pfree(sig);
			*hit = true;
			return NULL;
		}
	cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg shared dimension");
	h = MemoryContextAllocZero(cx, sizeof(SiftAggSharedDim));
	h->estate = estate;
	h->relid = relid;
	h->shape = *sh;
	h->cx = cx;
	old = MemoryContextSwitchTo(cx);
	h->sig = sig != NULL ? pstrdup(sig) : NULL;
	h->key = copyObject(key);
	h->pay = copyObject(pay);
	h->qual = copyObject(qual);
	MemoryContextSwitchTo(old);
	if (sig != NULL)
		pfree(sig);
	h->forget = (MemoryContextCallback) {.func = shared_dim_forget,.arg = h};
	MemoryContextRegisterResetCallback(cx, &h->forget);
	h->next = shared_dims;
	shared_dims = h;
	return h;
}

MemoryContext
sift_agg_shared_dim_cx(const SiftAggSharedDim *h)
{
	return h->cx;
}

void
sift_agg_shared_dim_publish(SiftAggSharedDim *h, const SiftStarDim *dim)
{
	h->dim = *dim;
	h->ready = true;
}

void
sift_agg_shared_dim_abort(SiftAggSharedDim *h)
{
	MemoryContextDelete(h->cx);
}
