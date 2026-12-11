/*
 * agg/unnest/late.c - the keys and aggregates that read a late column of the element, evaluated for a pair whose member raised (agg/unnest/late.h).
 */
/* check-memory: allow-allocs the items follow the expressions of one statement, not the rows of the table */
#include "postgres.h"

#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "agg/expr/num.h"
#include "agg/ext.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/qual.h"
#include "agg/unnest/late.h"
#include "agg/unnest/jsonb.h"
#include "core/errctx.h"

typedef struct ToExec
{
	Index		fact;
	Index		elem;
	bool		foreign;
	bool		elem_read;
} ToExec;

/* the Vars of the element as INNER_VAR, those of the table kept for the scan tuple; any other input of the expression is one the pair does not hold */
static Node *
to_exec(Node *n, ToExec *t)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		t->foreign |= v->varlevelsup != 0 || (v->varno != t->fact && v->varno != t->elem);
		t->elem_read |= v->varno == t->elem;
		if (v->varno == t->elem)
			v->varno = INNER_VAR;
		v->varnullingrels = NULL;
		return (Node *) v;
	}
	t->foreign |= IsA(n, Param) || IsA(n, SubPlan) || IsA(n, SubLink) || IsA(n, PlaceHolderVar) || IsA(n, Aggref);
	return expression_tree_mutator(n, to_exec, t);
}

/* the item that raises the error of every pair: its expressions read what the pair does not hold */
static List *
always(void)
{
	return list_make1(makeBoolConst(true, false));
}

/* n reads a late column of the element, or the element by a read that is no column of it, whose cast the statement may then make */
static bool
reads_late(Node *n, AggPlan *p)
{
	SiftAggCol	col;

	if (n == NULL)
		return false;
	if (sift_agg_unnest_column(p, (const Expr *) n, &col) && col.src == SAGG_SRC_ELEM)
		return sift_agg_elem_late(&p->xseed->elem, col.slot);
	if (IsA(n, Var))
		return ((Var *) n)->varno == p->elem_rel->relid;
	return expression_tree_walker(n, reads_late, p);
}

bool
sift_agg_late_col(const SiftAggExt *x, SiftAggSrc src, int slot)
{
	return src == SAGG_SRC_ELEM && sift_agg_elem_late(&x->elem, slot);
}

bool
sift_agg_late_key(const SiftAggExt *x, const SiftAggXDim *d, int k)
{
	return sift_agg_xdim_key_is_col(d, k) && sift_agg_late_col(x, d->fsrc[k], d->fslot[k]);
}

bool
sift_agg_late_joined(const SiftAggExt *x)
{
	List	   *conds = list_concat(list_copy(x->kexpr), x->resid);

	for (int d = 0; d < x->ndims; d++)
	{
		conds = list_concat(conds, x->on[d]);
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_late_key(x, &x->dim[d], k))
				return true;
	}
	foreach_node(Var, v, pull_var_clause((Node *) conds, PVC_RECURSE_PLACEHOLDERS))
		if (sift_agg_late_col(x, x->rcol[v->varattno - 1].src, x->rcol[v->varattno - 1].slot))
			return true;
	return false;
}

typedef struct ForeignShortCtx
{
	const AggPlan *p;
	bool		in_short;
} ForeignShortCtx;

static bool
has_foreign_var(Node *n, const AggPlan *p)
{
	ToExec		t = {.fact = p->rel->relid,.elem = p->elem_rel->relid};

	(void) to_exec(n, &t);
	return t.foreign;
}

static bool
foreign_short_walker(Node *n, ForeignShortCtx *c)
{
	if (n == NULL)
		return false;
	if (IsA(n, CaseExpr))
	{
		const CaseExpr *cx = (const CaseExpr *) n;
		const bool	prev = c->in_short;
		bool		hit = false;

		if (sift_agg_is_lateral_arm_case(c->p->root, cx))
		{
			foreach_node(CaseWhen, w, cx->args)
				if (foreign_short_walker((Node *) w->result, c))
					return true;
			return foreign_short_walker((Node *) cx->defresult, c);
		}
		if (reads_late(n, unconstify(AggPlan *, c->p)) && (c->in_short || has_foreign_var(n, c->p)))
			return true;
		if (foreign_short_walker((Node *) cx->arg, c))
			return true;
		c->in_short = true;
		foreach_node(CaseWhen, w, cx->args)
		{
			if (cx->arg == NULL && foreach_current_index(w) == 0)
			{
				c->in_short = prev;
				hit = foreign_short_walker((Node *) w->expr, c);
				c->in_short = true;
			}
			else
				hit = foreign_short_walker((Node *) w->expr, c);
			if (hit || foreign_short_walker((Node *) w->result, c))
			{
				c->in_short = prev;
				return true;
			}
		}
		hit = foreign_short_walker((Node *) cx->defresult, c);
		c->in_short = prev;
		return hit;
	}
	if (IsA(n, CoalesceExpr) || IsA(n, MinMaxExpr) || is_andclause(n) || is_orclause(n))
	{
		if (reads_late(n, unconstify(AggPlan *, c->p)) && (c->in_short || has_foreign_var(n, c->p)))
			return true;
		if (IsA(n, CoalesceExpr) || is_andclause(n) || is_orclause(n))
		{
			const List *args = IsA(n, CoalesceExpr) ? ((const CoalesceExpr *) n)->args : ((const BoolExpr *) n)->args;
			const bool	prev = c->in_short;

			foreach_ptr(Node, a, args)
			{
				if (foreach_current_index(a) == 1)
					c->in_short = true;
				if (foreign_short_walker(a, c))
				{
					c->in_short = prev;
					return true;
				}
			}
			c->in_short = prev;
			return false;
		}
		return false;
	}
	if (IsA(n, RowCompareExpr))
	{
		const RowCompareExpr *rc = (const RowCompareExpr *) n;
		const bool	prev = c->in_short;

		if (reads_late(n, unconstify(AggPlan *, c->p)) && (c->in_short || has_foreign_var(n, c->p)))
			return true;
		foreach_ptr(Node, a, rc->largs)
		{
			c->in_short = foreach_current_index(a) == 0 ? prev : true;
			if (foreign_short_walker(a, c))
			{
				c->in_short = prev;
				return true;
			}
		}
		foreach_ptr(Node, a, rc->rargs)
		{
			c->in_short = foreach_current_index(a) == 0 ? prev : true;
			if (foreign_short_walker(a, c))
			{
				c->in_short = prev;
				return true;
			}
		}
		c->in_short = prev;
		return false;
	}
	if (IsA(n, JsonExpr))
	{
		const JsonExpr *je = (const JsonExpr *) n;
		const bool	prev = c->in_short;
		bool		hit;

		if (reads_late(n, unconstify(AggPlan *, c->p)) && (c->in_short || has_foreign_var(n, c->p)))
			return true;
		if (foreign_short_walker(je->formatted_expr, c))
			return true;
		c->in_short = true;
		hit = foreign_short_walker(je->path_spec, c) ||
			foreign_short_walker((Node *) je->passing_values, c) ||
			(je->on_empty != NULL && foreign_short_walker(je->on_empty->expr, c)) ||
			(je->on_error != NULL && foreign_short_walker(je->on_error->expr, c));
		c->in_short = prev;
		return hit;
	}
	if (c->in_short && reads_late(n, unconstify(AggPlan *, c->p)))
		return true;
	return expression_tree_walker(n, foreign_short_walker, c);
}

static bool
foreign_short_gates_late(const AggPlan *p, Node *n)
{
	ForeignShortCtx c = {.p = p,.in_short = false};

	return foreign_short_walker(n, &c);
}

static Node *
resolve_placeholders(const AggPlan *p, Node *n)
{
	Node	   *out;

	if (n == NULL)
		return NULL;
	if (!sift_agg_placeholder_values(unconstify(AggPlan *, p), n, &out))
		return n;
	return sift_agg_placeholder_strip(out);
}

/* an item that reads what the pair does not hold raises only when it may read the late column: count(*) FILTER (WHERE d.flag AND e->>'kind' = 'b') reads none; a FILTER or short-circuiting arg reading foreign columns refuses */
static List *
item_of(const AggPlan *p, Expr *filter, List *args, bool *ok)
{
	Node	   *rf = resolve_placeholders(p, (Node *) filter);
	Node	   *ra = resolve_placeholders(p, (Node *) args);
	ToExec		tf = {.fact = p->rel->relid,.elem = p->elem_rel->relid};
	ToExec		ta = {.fact = p->rel->relid,.elem = p->elem_rel->relid};
	Node	   *f = to_exec(rf, &tf);
	Node	   *a = to_exec(ra, &ta);
	const bool	filter_late = reads_late(rf, unconstify(AggPlan *, p));
	const bool	args_late = reads_late(ra, unconstify(AggPlan *, p));

	if (!tf.elem_read && !ta.elem_read)
		return NIL;
	if (!tf.foreign && !ta.foreign)
		return list_make2(f != NULL ? f : (Node *) makeBoolConst(true, false), a);
	if (!filter_late && !args_late)
		return NIL;
	if (tf.foreign || (ta.foreign && args_late && foreign_short_gates_late(p, ra)))
	{
		*ok = false;
		return NIL;
	}
	if (f == NULL)
		return always();
	return args_late ? list_make1(f) : list_make2(f, NIL);
}

static bool
has_late_column(const SiftAggXElem *e)
{
	for (int c = 0; c < e->ncols; c++)
		if (sift_agg_elem_late(e, c))
			return true;
	return false;
}

List *
sift_agg_late_probe_plan(const AggPlan *p, bool *ok)
{
	List	   *items = NIL;
	List	   *item;
	List	   *exprs;
	Node	   *having;

	*ok = true;
	if (!has_late_column(&p->xseed->elem))
		return NIL;
	if (p->elem_rel == NULL)
		return list_make1(always());
	foreach_ptr(Expr, key, sift_agg_group_exprs_of(p->root))
		if ((item = item_of(p, NULL, list_make1(key), ok)) != NIL)
			items = lappend(items, item);
	exprs = sift_vn_rewrite_target(p->out->reltarget);
	having = sift_vn_rewrite_aggs(p->root->parse->havingQual);
	foreach_ptr(Node, n, pull_var_clause((Node *) list_make2(exprs, having), PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS))
	{
		const Aggref *a = (const Aggref *) n;
		List	   *args = NIL;

		if (!IsA(n, Aggref))
			continue;
		foreach_node(TargetEntry, te, a->args)
			args = lappend(args, te->expr);
		if ((item = item_of(p, a->aggfilter, args, ok)) != NIL)
			items = lappend(items, item);
	}
	return items;
}

List *
sift_agg_late_where_plan(const AggPlan *p)
{
	ToExec		t = {.fact = p->rel->relid,.elem = p->elem_rel->relid};
	List	   *where = NIL;

	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, p->elem_rel->baserestrictinfo))
		where = lappend(where, to_exec((Node *) ri->clause, &t));
	SIFT_INVARIANT(!t.foreign, "the quals of the element the scan decides read the element alone");
	return where;
}

typedef struct LateItem
{
	ExprState  *filter;
	bool		raises;			/* the pair raises the error once the filter passes (always) */
	int			nargs;
	ExprState **args;
} LateItem;

struct SiftAggLateProbe
{
	int			nitems;
	LateItem   *item;
	const SiftAggRecFn *rec;
	TupleTableSlot *member;		/* the member of the pair as the function gives it: its key and value of jsonb_each, the element of jsonb_array_elements */
	ExprState  *where;			/* SiftAggExt.late_where; NULL: none */
};

SiftAggLateProbe *
sift_agg_late_probe_open(const List *items, const List *where, EState *estate, const SiftAggRecFn *rec)
{
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	SiftAggLateProbe *lp = palloc0(sizeof(SiftAggLateProbe));
	int			i = 0;

	lp->rec = rec;
	lp->member = ExecInitExtraTupleSlot(estate, rec->desc, &TTSOpsVirtual);
	lp->where = where != NIL ? ExecPrepareQual(unconstify(List *, where), estate) : NULL;
	lp->nitems = list_length(items);
	lp->item = palloc0(Max(lp->nitems, 1) * sizeof(LateItem));
	foreach_node(List, it, items)
	{
		LateItem   *li = &lp->item[i++];
		List	   *args = list_length(it) == 2 ? lsecond(it) : NIL;
		int			a = 0;

		li->filter = ExecPrepareQual(list_make1(linitial(it)), estate);
		li->raises = list_length(it) == 1;
		li->nargs = list_length(args);
		li->args = palloc0(Max(li->nargs, 1) * sizeof(ExprState *));
		foreach_ptr(Expr, arg, args)
			li->args[a++] = ExecPrepareExpr(arg, estate);
	}
	MemoryContextSwitchTo(old);
	return lp;
}

static TupleTableSlot *
member_slot(SiftAggLateProbe *lp, uint32 k)
{
	const SiftAggRecFn *f = lp->rec;
	const int	v = f->fn >= SAGG_E_EACH ? 1 : 0;

	ExecClearTuple(lp->member);
	if (v == 1)
	{
		lp->member->tts_values[0] = f->key[k];
		lp->member->tts_isnull[0] = false;
	}
	lp->member->tts_values[v] = f->val[k];
	lp->member->tts_isnull[v] = f->val_null[k];
	return ExecStoreVirtualTuple(lp->member);
}

void
sift_agg_late_probe_check(SiftAggLateProbe *lp, ExprContext *econtext, uint32 k, ErrorData *err)
{
	econtext->ecxt_innertuple = member_slot(lp, k);
	for (int i = 0; i < lp->nitems; i++)
	{
		const LateItem *li = &lp->item[i];
		bool		isnull;

		if (!ExecQual(li->filter, econtext))
			continue;
		if (li->raises)
			sift_error_throw(err);
		for (int a = 0; a < li->nargs; a++)
			(void) ExecEvalExprSwitchContext(li->args[a], econtext, &isnull);
	}
}

uint64 *
sift_agg_late_keep(SiftAggLateProbe *lp, SiftAggElemEval *ee, SiftAggRecFn *rec, ExprContext *econtext, MemoryContext cx, SiftVec *ev, uint32 nel, ErrorData ***late)
{
	const bool	where = lp != NULL && lp->where != NULL;
	uint64	   *keep = NULL;

	*late = rec != NULL ? palloc0_array(ErrorData *, Max(nel, 1)) : NULL;
	if (where)
		sift_agg_recfn_values(rec, NULL, cx, ev, nel, *late);
	if ((ee != NULL || where) && nel > 0)
	{
		keep = palloc0((((Size) nel + 63) / 64 + 1) * sizeof(uint64));
		if (ee != NULL)
			sift_agg_elem_eval(ee, ev, 0, nel, NULL, keep);
		else
			for (uint32 k = 0; k < nel; k++)
			{
				econtext->ecxt_innertuple = member_slot(lp, k);
				if (ExecQual(lp->where, econtext))
					keep[k >> 6] |= UINT64CONST(1) << (k & 63);
			}
	}
	if (!where)
	{
		if (rec != NULL)
			sift_agg_recfn_values(rec, keep, cx, ev, nel, *late);
		return keep;
	}
	for (uint32 k = 0; k < nel; k++)
		if (ee != NULL && (*late)[k] != NULL)
		{
			econtext->ecxt_innertuple = member_slot(lp, k);
			if (ExecQual(lp->where, econtext))
				keep[k >> 6] |= UINT64CONST(1) << (k & 63);
			else
			{
				keep[k >> 6] &= ~(UINT64CONST(1) << (k & 63));
				(*late)[k] = NULL;
			}
		}
	return keep;
}
