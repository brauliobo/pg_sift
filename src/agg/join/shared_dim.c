/*
 * agg/join/shared_dim.c - shared dimension hash tables across Sift Aggregate nodes in one statement (agg/join/lookup.h).
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the tables */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "lib/stringinfo.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/memutils.h"

#include "agg/exec/int.h"
#include "agg/join/lookup.h"
#include "agg/plan_id.h"
#include "agg/scan_src.h"
#include "agg/scope/route.h"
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

static const PlanState *
unwrap_subquery(const PlanState *ps)
{
	while (ps != NULL && IsA(ps, SubqueryScanState))
	{
		if (ps->plan->qual != NIL || ps->plan->initPlan != NIL || ps->subPlan != NIL ||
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

		if (ps->plan->qual != NIL || ps->plan->initPlan != NIL || ps->subPlan != NIL || sub == NULL)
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

#define CANON_MAX_NL 8

typedef struct CanonNlFrame
{
	const PlanState *nl_ps;
	const List *nest_params;
} CanonNlFrame;

typedef struct CanonCtx
{
	int			next_id;
	int		   *id_map;
	int			id_cap;
	int			nl_depth;
	CanonNlFrame nl[CANON_MAX_NL];
} CanonCtx;

typedef struct CanonExprCtx
{
	CanonCtx   *cx;
	const PlanState *ps;
	Index		scanrelid;
	bool		ok;
} CanonExprCtx;

static int
canon_assign_id(CanonCtx *cx, Index rti)
{
	if (rti < 1 || (int) rti >= cx->id_cap)
		return 0;
	if (cx->id_map[rti] == 0)
		cx->id_map[rti] = ++cx->next_id;
	return cx->id_map[rti];
}

static Node *canon_expr(CanonCtx *cx, const PlanState *ps, Index scanrelid, Node *n, bool *ok);

static Node *
canon_expr_mutator(Node *n, CanonExprCtx *ec)
{
	if (n == NULL || !ec->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const PlanState *ps = ec->ps;

		if (v->varlevelsup != 0)
		{
			ec->ok = false;
			return NULL;
		}
		if (ps != NULL)
		{
			const List *tl = NULL;
			const PlanState *np = NULL;
			Index		nrti = 0;

			if (v->varno == OUTER_VAR || v->varno == INNER_VAR)
			{
				np = v->varno == OUTER_VAR ? outerPlanState(ps) : innerPlanState(ps);
				tl = np != NULL ? np->plan->targetlist : NIL;
			}
			else if (IsA(ps, SubqueryScanState) && v->varno == ((const SubqueryScan *) ps->plan)->scan.scanrelid)
			{
				np = ((const SubqueryScanState *) ps)->subplan;
				tl = np != NULL ? np->plan->targetlist : NIL;
			}
			else if (IsA(ps, IndexOnlyScanState) && v->varno == INDEX_VAR)
			{
				tl = ((const IndexOnlyScan *) ps->plan)->indextlist;
				nrti = ((const Scan *) ps->plan)->scanrelid;
			}
			else if ((IsA(ps, HashState) || IsA(ps, LimitState)) && outerPlanState(ps) != NULL)
				return canon_expr(ec->cx, outerPlanState(ps), 0, n, &ec->ok);
			if (tl != NIL || v->varno == OUTER_VAR || v->varno == INNER_VAR ||
				(IsA(ps, IndexOnlyScanState) && v->varno == INDEX_VAR))
			{
				if (v->varattno < 1 || v->varattno > list_length(tl))
					return (ec->ok = false), NULL;
				return canon_expr(ec->cx, np, nrti,
								  (Node *) ((const TargetEntry *) list_nth(tl, v->varattno - 1))->expr,
								  &ec->ok);
			}
		}
		{
			const Index rti = v->varno > 0 ? v->varno : (ps != NULL && IsA(ps, CustomScanState) ? 1 : ec->scanrelid);
			Var		   *cv = copyObject((Var *) v);

			cv->varno = cv->varnosyn = canon_assign_id(ec->cx, rti);
			if (cv->varno == 0)
				ec->ok = false;
			return (Node *) cv;
		}
	}
	if (IsA(n, Param))
	{
		const Param *prm = (const Param *) n;

		if (prm->paramkind == PARAM_EXEC)
			for (int i = ec->cx->nl_depth - 1; i >= 0; i--)
				foreach_node(NestLoopParam, nlp, ec->cx->nl[i].nest_params)
					if (nlp->paramno == prm->paramid)
						return canon_expr(ec->cx, ec->cx->nl[i].nl_ps, 0,
										  (Node *) nlp->paramval, &ec->ok);
		ec->ok = false;
		return NULL;
	}
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || IsA(n, PlaceHolderVar))
	{
		ec->ok = false;
		return NULL;
	}
	return expression_tree_mutator(n, canon_expr_mutator, ec);
}

static Node *
canon_expr(CanonCtx *cx, const PlanState *ps, Index scanrelid, Node *n, bool *ok)
{
	CanonExprCtx ec = {.cx = cx, .ps = ps, .scanrelid = scanrelid, .ok = *ok};
	Node	   *out = canon_expr_mutator(n, &ec);

	*ok = ec.ok;
	return out;
}

static void
canon_agg_col(StringInfo buf, const SiftAggCol *c)
{
	appendStringInfo(buf, "%d:%u:%d:%u:%d:%d:%d:%d:%d:%d:%d:%d:%d",
					 c->attno, c->typid, c->scale, c->collid, (int) c->src, c->dim, c->slot,
					 c->jleaf, c->jmember, c->jtype, c->jsonb_cast, c->jint, c->derive);
}

static bool
plan_canon_str_cx(const PlanState *ps, CanonCtx *cx, StringInfo buf)
{
	const Plan *p;
	List	   *conds = NIL,
			   *pred = NIL;
	bool		ok = true;

	if ((ps = unwrap_subquery(ps)) == NULL || ps->plan->initPlan != NIL || ps->subPlan != NIL)
		return false;
	p = ps->plan;
	if (IsA(p, SeqScan) || IsA(p, IndexScan) || IsA(p, IndexOnlyScan))
	{
		const Index rti = ((const Scan *) p)->scanrelid;
		const Oid	relid = exec_rt_fetch(rti, ps->state)->relid;
		const int	cid = canon_assign_id(cx, rti);

		if (!OidIsValid(relid) || cid == 0 || !sift_agg_plan_scan_quals(ps, &conds, &pred))
			return false;
		conds = list_concat_copy((List *) canon_expr(cx, ps, rti, (Node *) conds, &ok), pred);
		if (!ok)
			return false;
		appendStringInfo(buf, "S%d:%u:%u:%s", cid, relid,
						 IsA(p, IndexOnlyScan) ? ((const IndexOnlyScan *) p)->indexid : InvalidOid,
						 nodeToString(conds));
		return true;
	}
	if (IsA(p, CteScan))
	{
		const CteScan *cs = (const CteScan *) p;
		const int	cid = canon_assign_id(cx, cs->scan.scanrelid);
		Node	   *q;

		if (cid == 0)
			return false;
		if (p->extParam != NULL)
		{
			int			x = -1;

			while ((x = bms_next_member(p->extParam, x)) >= 0)
				if (x != cs->cteParam)
					return false;
		}
		q = canon_expr(cx, ps, cs->scan.scanrelid, (Node *) p->qual, &ok);
		if (!ok)
			return false;
		appendStringInfo(buf, "C%d:%d:%s", cid, cs->ctePlanId, nodeToString(q));
		return true;
	}
	if (IsA(ps, NestLoopState) || IsA(ps, HashJoinState) || IsA(ps, MergeJoinState))
	{
		const Join *j = (const Join *) p;
		const PlanState *outer = outerPlanState(ps);
		const PlanState *inner = innerPlanState(ps);
		Node	   *jq,
				   *pq,
				   *hc = NULL;

		if (j->jointype != JOIN_INNER || outer == NULL || inner == NULL)
			return false;
		appendStringInfo(buf, "J%d:%d:%d:(", nodeTag(p), j->jointype, j->inner_unique);
		if (!plan_canon_str_cx(outer, cx, buf))
			return false;
		appendStringInfoString(buf, ")(");
		if (IsA(ps, NestLoopState))
		{
			if (cx->nl_depth >= CANON_MAX_NL)
				return false;
			cx->nl[cx->nl_depth++] = (CanonNlFrame) {ps, ((const NestLoop *) p)->nestParams};
			ok = plan_canon_str_cx(inner, cx, buf);
			cx->nl_depth--;
		}
		else if (IsA(ps, HashJoinState))
		{
			const HashJoin *hj = (const HashJoin *) p;

			if (!IsA(inner, HashState) || inner->plan->qual != NIL || inner->plan->initPlan != NIL || inner->subPlan != NIL)
				return false;
			hc = canon_expr(cx, ps, 0, (Node *) hj->hashclauses, &ok);
			ok = ok && plan_canon_str_cx(outerPlanState(inner), cx, buf);
		}
		else
			return false;
		if (!ok)
			return false;
		jq = canon_expr(cx, ps, 0, (Node *) j->joinqual, &ok);
		pq = canon_expr(cx, ps, 0, (Node *) j->plan.qual, &ok);
		if (!ok)
			return false;
		appendStringInfo(buf, "):%s:%s:%s", nodeToString(jq), nodeToString(pq), hc != NULL ? nodeToString(hc) : "");
		return true;
	}
	if (IsA(ps, CustomScanState) && sift_is_agg_family_scan((const CustomScan *) p) &&
		strcmp(((const CustomScan *) p)->methods->CustomName, "Sift Aggregate") == 0)
	{
		const CustomScanState *css = (const CustomScanState *) ps;
		const SiftAggState *st = (const SiftAggState *) ps;
		const SiftAggSpec *sp = st->spec;
		const SiftAggExt *x = sp->ext;

		if (p->qual != NIL || !bms_is_empty(p->extParam) || sp->rows || sp->topk != 0 || sp->lock_k != 0 || sp->nparts > 0 || sp->text_indexoid != InvalidOid ||
			sp->nsets > 0 || sp->nfuncs > 0 || sp->having || sp->constant_groups || sp->tid_range || sp->affine)
			return false;
		appendStringInfo(buf, "A:%u:%d:%s:%s:%s:%s:%s:%d:%d", sp->relid, sp->is_table, nodeToString(sp->indexqual),
						 nodeToString(sp->jsonqual), nodeToString(sp->vqual), nodeToString(sp->jmembers),
						 nodeToString(sp->pgexpr), sp->nkeys, sp->naggs);
		if (sp->route != NULL)
			appendStringInfo(buf, ":R%d:%d:%s", sp->route->ord, sp->route->once, nodeToString(sp->route->keys));
		else
			appendStringInfoString(buf, ":R0");
		for (int i = 0; i < sp->nkeys; i++)
		{
			const SiftAggBin *bin = sift_agg_key_bin(sp, i);

			appendStringInfoChar(buf, ',');
			canon_agg_col(buf, &sp->key[i]);
			if (bin != NULL)
				appendStringInfo(buf, ":B%lld:%lld:%d", (long long) bin->stride_us, (long long) bin->origin, (int) bin->status);
			else
				appendStringInfoString(buf, ":B0");
		}
		if (sp->naggs > 0)
		{
			appendStringInfo(buf, ":G%d:%s:%s", sp->nfilters, nodeToString(sp->filter), nodeToString(sp->genref));
			for (int j = 0; j < sp->naggs; j++)
			{
				const SiftAggCall *a = &sp->agg[j];
				char	   *sep = a->sep != NULL ? text_to_cstring(a->sep) : NULL;

				appendStringInfo(buf, ";%d:%d:%u:%s:", (int) a->kind, a->fclause, a->restype, sep != NULL ? sep : "");
				if (sep != NULL)
					pfree(sep);
				canon_agg_col(buf, &a->arg);
				appendStringInfoChar(buf, ':');
				canon_agg_col(buf, &a->arg2);
				appendStringInfo(buf, ":%d", a->nxcols);
				for (int c = 0; c < a->nxcols; c++)
				{
					appendStringInfoChar(buf, ':');
					canon_agg_col(buf, &a->xcol[c]);
				}
			}
		}
		if (sp->nderive > 0)
		{
			appendStringInfo(buf, ":D%d", sp->nderive);
			for (int k = 0; k < sp->nderive; k++)
			{
				const SiftAggDerive *d = &sp->derive[k];

				appendStringInfo(buf, ";%d:", (int) d->kind);
				canon_agg_col(buf, &d->src);
				appendStringInfo(buf, ":%lld:%d:%d:%d", (long long) d->aux, d->ncond, d->else_len, d->utf8);
				for (int c = 0; c < d->ncond; c++)
				{
					appendStringInfoChar(buf, ':');
					canon_agg_col(buf, &d->cond[c]);
					appendStringInfo(buf, "=%lld", (long long) d->cval[c]);
				}
				for (int c = 0; c < d->else_len && c < SIFT_AGG_ELSE_BYTES; c++)
					appendStringInfo(buf, ":%02x", d->else_bytes[c]);
			}
		}
		if (x != NULL)
		{
			if (x->series.lo > 0 || x->kexpr != NIL || x->jexpr != NIL || x->resid != NIL ||
				x->ndims != list_length(css->custom_ps))
				return false;
			if (x->unnest)
			{
				const char *ekey = x->elem.key != NULL ? x->elem.key : "";

				appendStringInfo(buf, ":U%d:%d:%u:%d:%d:%zu:%s:%d:%d:%d:%d",
								 (int) x->elem.fn, x->elem.attno, x->elem.type, x->elem.group_leaf,
								 (int) x->elem.image, strlen(ekey), ekey, x->elem.left, x->elem.semi,
								 (int) x->elem.vread, x->elem.ncols);
				for (int c = 0; c < x->elem.ncols; c++)
				{
					const char *cname = c < list_length(x->elem_names) ? strVal(list_nth(x->elem_names, c)) : "";

					appendStringInfo(buf, ",%d:%u:%d:%u:%zu:%s",
									 x->elem.col_leaf[c], x->elem.col_type[c], x->elem.col_kind[c],
									 x->elem.col_valid_type[c], strlen(cname), cname);
				}
				appendStringInfo(buf, ":%s:%s:%s:%s",
								 nodeToString(x->where), nodeToString(x->elem_where),
								 nodeToString(x->elem_array), nodeToString(x->heap_where));
				if (x->nstreams > 0 || x->ntests > 0 || x->late_probe != NIL || x->late_where != NIL)
					return false;
			}
			appendStringInfo(buf, ":X%d:%d", x->ndims, x->nrcol);
			for (int c = 0; c < x->nrcol; c++)
			{
				appendStringInfoChar(buf, ';');
				canon_agg_col(buf, &x->rcol[c]);
			}
			for (int d = 0; d < x->ndims; d++)
			{
				const SiftAggXDim *xd = &x->dim[d];

				appendStringInfo(buf, "[%d:%d:%d:%u:%d:%d:%s", xd->mode, xd->nkeys, xd->npay, xd->null_safe,
								 xd->first_row, xd->probed, nodeToString(x->on[d]));
				for (int k = 0; k < xd->nkeys; k++)
					appendStringInfo(buf, ":%d:%d:%d:%d:%d:%u:%d:%d", xd->fatt[k], xd->fsrc[k], xd->fdim[k],
									 xd->fslot[k], xd->kx[k], xd->ktype[k], xd->kcol[k], xd->kres[k]);
				for (int c = 0; c < xd->npay; c++)
					appendStringInfo(buf, ":%d:%u", xd->pcol[c], xd->ptype[c]);
				appendStringInfoChar(buf, '(');
				if (!plan_canon_str_cx((const PlanState *) list_nth(css->custom_ps, d), cx, buf))
					return false;
				appendStringInfoChar(buf, ')');
			}
		}
		return true;
	}
	return false;
}

static bool
plan_canon_str(const PlanState *ps, StringInfo buf)
{
	const int	cap = ps != NULL && ps->state != NULL ? list_length(ps->state->es_range_table) + 1 : 1;
	CanonCtx	cx = {.id_map = palloc0(cap * sizeof(int)), .id_cap = cap};
	const bool	ok = ps != NULL && plan_canon_str_cx(ps, &cx, buf);

	pfree(cx.id_map);
	return ok;
}

typedef struct NlExprCtx
{
	Index		outer_relid;
	const PlanState *outer_ps;
	Index		inner_relid;
	const PlanState *inner_ps;
	const List *nest_params;
	bool		ok;
} NlExprCtx;

static Node *
nl_expr_mutator(Node *n, NlExprCtx *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0)
		{
			c->ok = false;
			return NULL;
		}
		if (v->varno == OUTER_VAR && c->outer_ps != NULL)
		{
			const PlanState *ob;
			Node	   *oe;
			Renumber	rn = {.to_varno = 2,.same = true};

			if (v->varattno < 1 || v->varattno > list_length(c->outer_ps->plan->targetlist))
			{
				c->ok = false;
				return NULL;
			}
			oe = resolve_subquery_expr(c->outer_ps, (Node *) ((const TargetEntry *) list_nth(c->outer_ps->plan->targetlist, v->varattno - 1))->expr, &ob);
			if (oe == NULL || ob == NULL)
			{
				c->ok = false;
				return NULL;
			}
			if (IsA(ob->plan, SeqScan) || IsA(ob->plan, IndexScan))
				rn.scanrelid = ((const Scan *) ob->plan)->scanrelid;
			else if (IsA(ob->plan, CustomScan))
			{
				if (IsA(oe, Var))
				{
					Var		   *ov = copyObject((Var *) oe);

					ov->varno = ov->varnosyn = 2;
					return (Node *) ov;
				}
				c->ok = false;
				return NULL;
			}
			else
			{
				c->ok = false;
				return NULL;
			}
			oe = renumber(oe, &rn);
			c->ok &= rn.same;
			return oe;
		}
		if (v->varno == INNER_VAR && c->inner_ps != NULL)
		{
			const PlanState *ib;
			Node	   *ie;
			Renumber	rn = {.same = true};

			if (v->varattno < 1 || v->varattno > list_length(c->inner_ps->plan->targetlist))
			{
				c->ok = false;
				return NULL;
			}
			ie = resolve_subquery_expr(c->inner_ps, (Node *) ((const TargetEntry *) list_nth(c->inner_ps->plan->targetlist, v->varattno - 1))->expr, &ib);
			if (ie == NULL || ib == NULL || (!IsA(ib->plan, SeqScan) && !IsA(ib->plan, IndexScan)))
			{
				c->ok = false;
				return NULL;
			}
			rn.scanrelid = ((const Scan *) ib->plan)->scanrelid;
			ie = renumber(ie, &rn);
			c->ok &= rn.same;
			return ie;
		}
		if (c->inner_relid != 0 && v->varno == c->inner_relid)
		{
			Var		   *iv = copyObject((Var *) v);

			iv->varno = iv->varnosyn = 1;
			return (Node *) iv;
		}
		c->ok = false;
		return NULL;
	}
	if (IsA(n, Param))
	{
		const Param *prm = (const Param *) n;

		if (prm->paramkind == PARAM_EXEC)
		{
			foreach_node(NestLoopParam, nlp, c->nest_params)
				if (nlp->paramno == prm->paramid)
					return nl_expr_mutator((Node *) nlp->paramval, c);
		}
		c->ok = false;
		return NULL;
	}
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || IsA(n, PlaceHolderVar))
	{
		c->ok = false;
		return NULL;
	}
	return expression_tree_mutator(n, nl_expr_mutator, c);
}

static bool
nestloop_open(const NestLoopState *nls, const SiftAggXDim *xd, List *kexprs, List *pexprs, List **key_out, List **pay_out, List **qual_out, char **sig_out)
{
	const NestLoop *nl = (const NestLoop *) nls->js.ps.plan;
	const PlanState *outer_raw = outerPlanState(nls);
	const PlanState *inner_raw = innerPlanState(nls);
	const PlanState *outer = unwrap_subquery(outer_raw);
	const PlanState *inner = unwrap_subquery(inner_raw);
	const PlanState *inner_leaf;
	bool		limit_one = false;
	List	   *conds = NIL,
			   *pred = NIL,
			   *orderby = NIL,
			   *orderby_ops = NIL;
	Oid			inner_relid,
				inner_indexid = InvalidOid;
	int			inner_dir = 0;
	NlExprCtx	ctx = {.outer_ps = outer_raw,.nest_params = nl->nestParams,.ok = true};
	StringInfoData buf;

	if (nl->join.jointype != JOIN_INNER || nl->join.plan.qual != NIL || nl->join.joinqual != NIL ||
		nl->join.plan.initPlan != NIL || nls->js.ps.subPlan != NIL || outer == NULL || inner == NULL)
		return false;
	if (IsA(inner, LimitState))
	{
		const Limit *lim = (const Limit *) inner->plan;
		const Const *lc;

		if (lim->limitOption != LIMIT_OPTION_COUNT || lim->limitOffset != NULL || lim->limitCount == NULL ||
			lim->plan.qual != NIL || lim->plan.initPlan != NIL || inner->subPlan != NIL)
			return false;
		lc = (const Const *) eval_const_expressions(NULL, lim->limitCount);
		if (lc == NULL || !IsA(lc, Const) || lc->constisnull || lc->consttype != INT8OID || DatumGetInt64(lc->constvalue) != 1)
			return false;
		limit_one = true;
		inner_leaf = unwrap_subquery(outerPlanState(inner));
		ctx.inner_ps = outerPlanState(inner);
	}
	else
	{
		inner_leaf = inner;
		ctx.inner_ps = inner_raw;
	}
	if (inner_leaf == NULL || !(IsA(inner_leaf->plan, SeqScan) || IsA(inner_leaf->plan, IndexScan)) ||
		inner_leaf->plan->initPlan != NIL || inner_leaf->subPlan != NIL)
		return false;
	if (IsA(inner_leaf->plan, IndexOnlyScan) || !sift_agg_plan_scan_quals(inner_leaf, &conds, &pred))
		return false;
	inner_relid = exec_rt_fetch(((const Scan *) inner_leaf->plan)->scanrelid, nls->js.ps.state)->relid;
	if (!OidIsValid(inner_relid))
		return false;
	ctx.inner_relid = ((const Scan *) inner_leaf->plan)->scanrelid;
	if (limit_one && IsA(inner_leaf->plan, IndexScan))
	{
		const IndexScan *ix = (const IndexScan *) inner_leaf->plan;

		if (ix->indexorderby != NIL && ix->indexorderbyorig == NIL)
			return false;
		inner_indexid = ix->indexid;
		inner_dir = (int) ix->indexorderdir;
		orderby = ix->indexorderbyorig != NIL ? (List *) nl_expr_mutator((Node *) ix->indexorderbyorig, &ctx) : NIL;
		orderby_ops = ix->indexorderbyops;
	}
	*qual_out = list_concat_copy((List *) nl_expr_mutator((Node *) conds, &ctx), pred);
	*key_out = (List *) nl_expr_mutator((Node *) kexprs, &ctx);
	*pay_out = (List *) nl_expr_mutator((Node *) pexprs, &ctx);
	if (!ctx.ok || contain_volatile_functions((Node *) list_make4(*qual_out, *key_out, *pay_out, orderby)))
		return false;
	initStringInfo(&buf);
	appendStringInfo(&buf, "NL:%d:%u:%d:%u:%d:%s:%s:(", limit_one, inner_relid,
					 limit_one ? (int) nodeTag(inner_leaf->plan) : 0,
					 inner_indexid, inner_dir, nodeToString(orderby), nodeToString(orderby_ops));
	if (!plan_canon_str(outer_raw, &buf))
	{
		pfree(buf.data);
		return false;
	}
	appendStringInfoChar(&buf, ')');
	*sig_out = buf.data;
	(void) xd;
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
	if (sift_star_period(e->shape.mode) != sift_star_period(sh->mode) || e->shape.nkeys != sh->nkeys || e->shape.null_safe != sh->null_safe ||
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
			   *qual;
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
		if (!nestloop_open((const NestLoopState *) base_ps, xd, kexprs, pexprs, &key, &pay, &qual, &sig))
			return NULL;
	}
	else
	{
		const Scan *scan = (const Scan *) base_ps->plan;
		Renumber	rn = {.scanrelid = scan->scanrelid,.same = true};

		if (base_ps->plan->initPlan != NIL || !scan_conditions(base_ps, &rn, &qual))
			return NULL;
		key = (List *) renumber((Node *) kexprs, &rn);
		pay = (List *) renumber((Node *) pexprs, &rn);
		relid = exec_rt_fetch(scan->scanrelid, estate)->relid;
		if (!rn.same || !OidIsValid(relid) || contain_volatile_functions((Node *) list_make3(qual, key, pay)))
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
