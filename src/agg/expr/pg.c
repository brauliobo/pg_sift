/*
 * agg/expr/pg.c - PostgreSQL expressions over the vectors of a batch (agg/expr/pg.h).
 */
#include "postgres.h"

#include "access/detoast.h"
#include "access/tupdesc.h"
#include "miscadmin.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/datum.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/safety.h"
#include "agg/datum.h"
#include "agg/ext.h"
#include "agg/ht/ht.h"
#include "agg/pg_exec.h"
#include "agg/expr/pg.h"
#include "agg/scope/route.h"
#include "core/memtrack.h"

typedef struct PlanOkCtx
{
	PlannerInfo *root;
	List	   *subparams;		/* the parameters the sub-plans met so far set for their own test */
	bool		bound;			/* $n is a constant the node binds before it opens the expression (sift_agg_bind_params) */
	bool		ok;
} PlanOkCtx;

static bool
exec_walker(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || (IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC))
		return true;
	return expression_tree_walker(n, exec_walker, context);
}

bool
sift_agg_pgexpr_exec(const Node *e)
{
	return exec_walker((Node *) e, NULL);
}

bool
sift_agg_jsonb_number_cast(Oid funcid)
{
	return funcid == F_INT2_JSONB || funcid == F_INT4_JSONB || funcid == F_INT8_JSONB || funcid == F_FLOAT8_JSONB;
}

static bool
int_const_is(const Node *n, int32 v)
{
	const Const *c = (const Const *) n;

	return n != NULL && IsA(n, Const) && !c->constisnull &&
		(c->consttype == INT4OID ? DatumGetInt32(c->constvalue) == v : c->consttype == INT2OID && DatumGetInt16(c->constvalue) == v);
}

const Node *
sift_agg_case_count_pred(const Node *e, bool sum, const Node **res)
{
	const CaseExpr *ce;
	const CaseWhen *cw;

	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	if (e == NULL || !IsA(e, CaseExpr) || (ce = (const CaseExpr *) e)->arg != NULL || list_length(ce->args) != 1)
		return NULL;
	cw = linitial_node(CaseWhen, ce->args);
	if (sum ? !int_const_is((const Node *) cw->result, 1) || !int_const_is((const Node *) ce->defresult, 0) :
		ce->defresult != NULL && (!IsA(ce->defresult, Const) || !((const Const *) ce->defresult)->constisnull))
		return NULL;
	*res = (const Node *) cw->result;
	return (const Node *) cw->expr;
}

static bool
zero_interval(const Node *n)
{
	const Const *c = (const Const *) n;
	const Interval *iv;

	if (n == NULL || !IsA(n, Const) || c->constisnull || c->consttype != INTERVALOID)
		return false;
	iv = DatumGetIntervalP(c->constvalue);
	return iv->time == 0 && iv->day == 0 && iv->month == 0;
}

const Node *
sift_agg_strip_zero_interval(const Node *e)
{
	for (;;)
	{
		while (e != NULL && IsA(e, RelabelType))
			e = (const Node *) ((const RelabelType *) e)->arg;
		if (e != NULL && IsA(e, FuncExpr) && list_length(((const FuncExpr *) e)->args) == 1 &&
			(((const FuncExpr *) e)->funcid == F_DATE_TIMESTAMP || ((const FuncExpr *) e)->funcid == F_DATE_TIMESTAMPTZ))
		{
			const Node *inner = linitial(((const FuncExpr *) e)->args);

			if (IsA(inner, OpExpr) && list_length(((const OpExpr *) inner)->args) == 2 &&
				get_opcode(((const OpExpr *) inner)->opno) == F_DATE_PL_INTERVAL &&
				zero_interval(lsecond(((const OpExpr *) inner)->args)))
			{
				e = linitial(((const OpExpr *) inner)->args);
				continue;
			}
		}
		if (e != NULL && IsA(e, OpExpr) && list_length(((const OpExpr *) e)->args) == 2)
		{
			const Oid	fn = get_opcode(((const OpExpr *) e)->opno);
			const Node *arg = linitial(((const OpExpr *) e)->args),
					   *rhs = lsecond(((const OpExpr *) e)->args);

			if (((fn == F_TIMESTAMP_PL_INTERVAL || fn == F_TIMESTAMPTZ_PL_INTERVAL) && zero_interval(rhs)) ||
				(fn == F_DATE_PLI && int_const_is(rhs, 0)))
			{
				e = arg;
				continue;
			}
		}
		break;
	}
	return e;
}

static bool
plan_ok_walker(Node *n, PlanOkCtx *c)
{
	if (n == NULL)
		return false;
	switch (nodeTag(n))
	{
		case T_Param:
			if (((const Param *) n)->paramkind == PARAM_EXTERN && (c->bound || c->root != NULL))
				return false;
			if (((const Param *) n)->paramkind != PARAM_EXEC ||
				(!list_member_int(c->subparams, ((const Param *) n)->paramid) && (c->root == NULL || !initplan_ok(c->root, (Param *) n))))
			{
				c->ok = false;
				return true;
			}
			return false;
		case T_SubPlan:
			if (c->root == NULL || !lut_subplan_ok(c->root, (SubPlan *) n))
			{
				c->ok = false;
				return true;
			}
			c->subparams = list_concat(c->subparams, ((const SubPlan *) n)->paramIds);
			return expression_tree_walker(n, plan_ok_walker, c);
		case T_AlternativeSubPlan:
		case T_SubLink:
		case T_Aggref:
		case T_GroupingFunc:
		case T_WindowFunc:
		case T_PlaceHolderVar:
		case T_CurrentOfExpr:
		case T_NextValueExpr:
			c->ok = false;
			return true;
		case T_Var:
			if (((const Var *) n)->varlevelsup != 0 || ((const Var *) n)->varattno <= 0)
			{
				c->ok = false;
				return true;
			}
			return false;
		default:
			return expression_tree_walker(n, plan_ok_walker, c);
	}
}

static bool
plan_ok(PlannerInfo *root, const Expr *e, bool bound)
{
	PlanOkCtx	c = {.root = root,.bound = bound,.ok = true};

	if (contain_volatile_functions((Node *) e) || expression_returns_set((Node *) e))
		return false;
	plan_ok_walker((Node *) e, &c);
	return c.ok;
}

bool
sift_agg_pgexpr_plan_ok(PlannerInfo *root, const Expr *e)
{
	return plan_ok(root, e, false);
}

bool
sift_agg_pgexpr_plan_ok_bound(PlannerInfo *root, const Expr *e)
{
	return plan_ok(root, e, true);
}

typedef struct VarsCtx
{
	Index		relid;
	Index		elem_relid;
	List	   *vars;
	bool		overflow;
	bool		foreign;
} VarsCtx;

static bool
vars_walker(Node *n, VarsCtx *c)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) n;

		if (v->varno != c->relid && (c->elem_relid == 0 || v->varno != c->elem_relid))
		{
			c->foreign |= v->varlevelsup == 0;
			return false;
		}
		foreach_ptr(Var, seen, c->vars)
			if (seen->varno == v->varno && seen->varattno == v->varattno)
				return false;
		if (list_length(c->vars) == SIFT_AGG_MAX_COLS)
			c->overflow = true;
		else
			c->vars = lappend(c->vars, copyObject(v));
		return false;
	}
	return expression_tree_walker(n, vars_walker, c);
}

bool
sift_agg_pgexpr_vars(const Expr *e, Index relid, Index elem_relid, List **vars)
{
	VarsCtx		c = {.relid = relid,.elem_relid = elem_relid};

	vars_walker((Node *) e, &c);
	*vars = c.vars;
	return !c.overflow && !c.foreign;
}

typedef struct RenumberCtx
{
	Index		relid;
	Index		elem_relid;
	const List *vars;
} RenumberCtx;

static Node *
renumber_mutator(Node *n, RenumberCtx *c)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && (((const Var *) n)->varno == c->relid || (c->elem_relid != 0 && ((const Var *) n)->varno == c->elem_relid)))
	{
		Var		   *v = copyObject((Var *) n);

		for (int k = 0; k < list_length(c->vars); k++)
			if (((const Var *) list_nth(c->vars, k))->varno == v->varno && ((const Var *) list_nth(c->vars, k))->varattno == v->varattno)
			{
				v->varno = SIFT_AGG_PGX_RELID;
				v->varnosyn = SIFT_AGG_PGX_RELID;
				v->varattno = (AttrNumber) (k + 1);
				v->varattnosyn = v->varattno;
				v->vartype = getBaseType(v->vartype);	/* the scan hands a column of a domain over as its base type */
				return (Node *) v;
			}
		SIFT_INVARIANT(false, "a column of an expression of the aggregate scan is not among its inputs");
	}
	return expression_tree_mutator(n, renumber_mutator, c);
}

Expr *
sift_agg_pgexpr_renumber(const Expr *e, Index relid, Index elem_relid, const List *vars)
{
	RenumberCtx c = {relid, elem_relid, vars};

	return (Expr *) renumber_mutator((Node *) e, &c);
}

bool
sift_agg_pgexpr_derive_of(PlannerInfo *root, const SiftAggResolver *rs, Index relid, Expr *e, bool needs_column, SiftAggDerive *d, Oid *restype, List **items)
{
	List	   *vars;
	List	   *ints;
	List	   *item;
	SiftAggCol	col;
	int			at = 0;

	if (IsA(e, Var) || !sift_agg_pgexpr_plan_ok(root, e) || !sift_agg_pgexpr_vars(e, relid, rs->elem_relid, &vars) || (vars == NIL && needs_column))
		return false;
	*restype = getBaseType(exprType((Node *) e));
	ints = list_make1_int((int) *restype);
	foreach_ptr(Var, v, vars)
	{
		if (!rs->column(rs->ctx, (Expr *) v, true, &col))
			return false;
		if (v == linitial(vars))
			d->src = col;
		ints = list_concat(ints, list_make5_int(sift_agg_col_input_attno(&col), (int) col.typid, col.scale, (int) col.src, col.slot));
	}
	item = list_make2(sift_agg_pgexpr_renumber(e, relid, rs->elem_relid, vars), ints);
	foreach_ptr(List, seen, *items)
	{
		if (equal(seen, item))
			break;
		at++;
	}
	if (at == list_length(*items))
		*items = lappend(*items, item);
	d->kind = SVD_PG_EXPR;
	d->aux = at;
	return true;
}

void
sift_agg_pgexpr_item_at(const SiftAggSpec *s, int at, SiftAggPgItem *out)
{
	const List *item = list_nth(s->pgexpr, at);
	const List *ints = lsecond(item);

	out->expr = linitial(item);
	out->restype = (Oid) linitial_int(ints);
	out->nin = (list_length(ints) - 1) / SIFT_AGG_PGX_INTS;
	for (int i = 0; i < out->nin; i++)
	{
		const int	at = 1 + SIFT_AGG_PGX_INTS * i;

		out->col[i] = (SiftAggCol) {.attno = list_nth_int(ints, at),.typid = (Oid) list_nth_int(ints, at + 1),.scale = list_nth_int(ints, at + 2),
		.src = (SiftAggSrc) list_nth_int(ints, at + 3),.slot = list_nth_int(ints, at + 4)};
	}
}

SiftVecType
sift_agg_pgexpr_vec_type(const SiftAggSpec *s, const SiftAggDerive *d)
{
	SiftAggPgItem it;

	sift_agg_pgexpr_item(s, d, &it);
	return sift_agg_type_native(it.restype) ? sift_agg_result_vec_type(it.restype) : SVEC_DATUM;
}

void
sift_agg_pgexpr_item(const SiftAggSpec *s, const SiftAggDerive *d, SiftAggPgItem *out)
{
	sift_agg_pgexpr_item_at(s, (int) d->aux, out);
}

bool
sift_agg_pgexpr_sourceless(const SiftAggSpec *s, const SiftAggDerive *d)
{
	SiftAggPgItem it;

	if (d->kind != SVD_PG_EXPR)
		return false;
	sift_agg_pgexpr_item(s, d, &it);
	return it.nin == 0;
}

/* A parameter only the leader holds: the output of an initplan, a PARAM_EXEC that no sub-plan of the expression sets for its own test (a sub-plan itself runs in each process) */
static bool
leader_param_walker(Node *n, List **own)
{
	if (n == NULL)
		return false;
	if (IsA(n, SubPlan))
		*own = list_concat(*own, ((const SubPlan *) n)->paramIds);
	if (IsA(n, Param))
		return ((const Param *) n)->paramkind == PARAM_EXEC && !list_member_int(*own, ((const Param *) n)->paramid);
	return expression_tree_walker(n, leader_param_walker, own);
}

static bool
leader_only(PlannerInfo *root, Node *e)
{
	List	   *own = NIL;

	return leader_param_walker(e, &own) || !is_parallel_safe(root, e);
}

const char *
sift_agg_spec_serial_why(PlannerInfo *root, const SiftAggSpec *s)
{
	bool		distinct = false;

	if (s->constant_groups)
		return "its group keys read no column: the one group is a row of the process that read some";
	for (int j = 0; j < s->naggs; j++)
	{
		distinct |= sift_agg_kind_distinct(s->agg[j].kind);
	}
	for (int i = 0; i < s->nkeys; i++)
		if (sift_agg_key_generic(s, &s->key[i]) && distinct)
			return "a group key of a type the scan does not group by its bytes is held by codes of the process that read it";
	return sift_agg_spec_expr_serial_why(root, s);
}

/* The keys of the scan (indexqual) are bound by every process from the values the Gather passes it (agg/exec.c bind_params): only what is not parallel safe keeps them in the leader; jsonqual
 * holds constants only, as value nodes that are no expression */
const char *
sift_agg_spec_expr_serial_why(PlannerInfo *root, const SiftAggSpec *s)
{
	foreach_ptr(List, item, s->pgexpr)
		if (leader_only(root, linitial(item)))
			return "an expression it computes reads a value the leader sets or runs a function that is not parallel safe";
	for (const SiftAggScopeRoute *r = s->route; r != NULL; r = r->next)
		if (leader_only(root, (Node *) r->keys))
			return "a condition it tests reads a value the leader sets or runs a function that is not parallel safe";
	if (leader_only(root, (Node *) s->vqual) || leader_only(root, (Node *) s->filter) || leader_only(root, (Node *) s->prune_array) ||
		(s->ext != NULL && (s->ext->test_inits != NIL || leader_only(root, (Node *) sift_agg_ext_exprs(s->ext)))) ||
		!is_parallel_safe(root, (Node *) s->indexqual))
		return "a condition it tests reads a value the leader sets or runs a function that is not parallel safe";
	if (leader_only(root, (Node *) s->topk_count) || leader_only(root, s->skip))
		return "its LIMIT or OFFSET reads a value the leader sets or runs a function that is not parallel safe";
	return NULL;
}

SiftVecType
sift_agg_derive_vec_type(const SiftAggSpec *s, const SiftAggDerive *d)
{
	switch (d->kind)
	{
		case SVD_PG_EXPR:
			return sift_agg_pgexpr_vec_type(s, d);
		case SVD_URL_HOST:
		case SVD_CASE_STR:
			return SVEC_STRVIEW;
		default:
			return SVEC_I64;
	}
}

bool
sift_agg_derive_vec_typed(const SiftAggDerive *d)
{
	return d->kind != SVD_NUM_EXPR && d->kind != SVD_ARITH;
}

int
sift_agg_spec_pg_inputs(const SiftAggSpec *s)
{
	int			n = 0;

	for (int k = 0; k < s->nderive; k++)
		if (s->derive[k].kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(s, &s->derive[k], &it);
			n += it.nin;
		}
	return n;
}

typedef struct CacheOkCtx
{
	PlanState  *ps;
	List	   *subparams;
	bool		ok;
} CacheOkCtx;

static bool
cache_input_ok(Oid typid)
{
	return typid == DATEOID || typid == INT2OID || typid == INT4OID ||
		typid == INT8OID || typid == TEXTOID || typid == VARCHAROID ||
		typid == BPCHAROID;
}

static bool
cacheable_expr_walker(Node *n, CacheOkCtx *c)
{
	if (n == NULL)
		return false;
	switch (nodeTag(n))
	{
		case T_SubPlan:
			{
				const SubPlan *sp = (const SubPlan *) n;
				const Plan *subp;

				if (c->ps == NULL || c->ps->state == NULL || c->ps->state->es_plannedstmt == NULL ||
					sp->subLinkType != ANY_SUBLINK || !sp->useHashTable || sp->testexpr == NULL ||
					sp->parParam != NIL || sp->args != NIL || sp->setParam != NIL ||
					sp->plan_id < 1 || sp->plan_id > list_length(c->ps->state->es_plannedstmt->subplans))
				{
					c->ok = false;
					return true;
				}
				subp = (Plan *) list_nth(c->ps->state->es_plannedstmt->subplans, sp->plan_id - 1);
				if (!bms_is_empty(subp->extParam))
				{
					c->ok = false;
					return true;
				}
				c->subparams = list_concat(c->subparams, sp->paramIds);
				return expression_tree_walker(n, cacheable_expr_walker, c);
			}
		case T_Param:
			{
				const Param *p = (const Param *) n;

				if (p->paramkind == PARAM_EXTERN)
					return false;
				if (p->paramkind != PARAM_EXEC || !list_member_int(c->subparams, p->paramid))
				{
					c->ok = false;
					return true;
				}
				return false;
			}
		case T_AlternativeSubPlan:
		case T_SubLink:
		case T_NextValueExpr:
			c->ok = false;
			return true;
		default:
			return expression_tree_walker(n, cacheable_expr_walker, c);
	}
}

static SiftValCache *
val_cache_new(MemoryContext cx, Oid typid)
{
	SiftValCache *vc = MemoryContextAllocZero(cx, sizeof(SiftValCache));

	vc->cache_cx = sift_mem_allocset_create(cx, "sift expr cache");
	vc->cap = SIFT_VAL_CACHE_INIT_CAP;
	vc->slots = MemoryContextAllocZero(vc->cache_cx, (Size) vc->cap * sizeof(SiftValSlot));
	vc->mem_bytes = (Size) vc->cap * sizeof(SiftValSlot);
	vc->is_text = (typid == TEXTOID || typid == VARCHAROID || typid == BPCHAROID);
	return vc;
}

void
sift_agg_pgexpr_reset_cache(SiftAggPgExpr *x)
{
	SiftValCache *vc = x != NULL ? x->val_cache : NULL;

	if (vc == NULL)
		return;
	MemoryContextReset(vc->cache_cx);
	vc->cap = SIFT_VAL_CACHE_INIT_CAP;
	vc->slots = MemoryContextAllocZero(vc->cache_cx, (Size) vc->cap * sizeof(SiftValSlot));
	vc->mem_bytes = (Size) vc->cap * sizeof(SiftValSlot);
	vc->n_entries = vc->probes = vc->hits = 0;
	vc->null_valid = vc->null_isnull = vc->frozen = vc->disabled = false;
	vc->null_val = (Datum) 0;
}

SiftAggPgExpr *
sift_agg_pgexpr_open(MemoryContext cx, PlanState *ps, Expr *e, int nin, const SiftAggPgIn *in)
{
	SiftAggPgExpr *x = MemoryContextAllocZero(cx, sizeof(SiftAggPgExpr));
	MemoryContext old = MemoryContextSwitchTo(cx);
	TupleDesc	desc = CreateTemplateTupleDesc(Max(nin, 1));

	Assert(nin <= SIFT_AGG_MAX_COLS);
	x->cx = cx;
	x->nin = nin;
	memcpy(x->in, in, nin * sizeof(SiftAggPgIn));
	for (int i = 0; i < nin; i++)
	{
		x->in[i].typid = getBaseType(in[i].typid);
		TupleDescInitEntry(desc, (AttrNumber) (i + 1), NULL, x->in[i].typid, -1, 0);
	}
	if (nin == 0)
		TupleDescInitEntry(desc, 1, NULL, INT4OID, -1, 0);
	sift_tupdesc_finalize(desc);
	x->slot = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	x->econtext = ps != NULL ? CreateExprContext(ps->state) : CreateStandaloneExprContext();
	x->econtext->ecxt_scantuple = x->slot;
	x->state = ExecInitExpr(e, ps);
	get_typlenbyval(exprType((Node *) e), &x->eval_typlen, &x->eval_byval);
	if (!x->eval_byval)
		x->result_cx = sift_mem_allocset_create(cx, "sift expression results");
	sift_agg_coal_plan_init(x, e);
	if (nin == 1 && (x->in[0].typid == TIMESTAMPOID || x->in[0].typid == TIMESTAMPTZOID))
	{
		const Var  *col;

		sift_agg_step_open(cx, (const Node *) e, SIFT_AGG_PGX_RELID, &x->step, &col);
	}
	else if (nin == 1 && !x->coal.active && cache_input_ok(x->in[0].typid) && !contain_volatile_functions((Node *) e))
	{
		CacheOkCtx	c = {.ps = ps,.ok = true};

		cacheable_expr_walker((Node *) e, &c);
		list_free(c.subparams);
		if (c.ok)
			x->val_cache = val_cache_new(cx, x->in[0].typid);
	}
	MemoryContextSwitchTo(old);
	return x;
}

static Datum
eval_one_row(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r, MemoryContext res_cx, bool *isnull)
{
	ExprContext *ec = x->econtext;
	TupleTableSlot *slot = x->slot;
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	Datum		res;

	ExecClearTuple(slot);
	for (int i = 0; i < x->nin; i++)
		slot->tts_values[i] = sift_agg_vec_datum(in[i], r, x->in[i].typid, x->in[i].scale, &slot->tts_isnull[i]);
	ExecStoreVirtualTuple(slot);
	MemoryContextSwitchTo(old);
	res = ExecEvalExprSwitchContext(x->state, ec, isnull);
	if (!x->eval_byval && !*isnull)
	{
		old = MemoryContextSwitchTo(res_cx);
		res = datumCopy(res, false, x->eval_typlen);
		MemoryContextSwitchTo(old);
	}
	ResetExprContext(ec);
	return res;
}

void
sift_agg_pgexpr_eval_one(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r)
{
	x->vals[r] = eval_one_row(x, in, r, x->result_cx, &x->isnull[r]);
}

void
sift_agg_pgexpr_eval_rows(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs)
{
	if (x->coal.active)
	{
		sift_agg_coal_eval(x, in, bs);
		return;
	}
	for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
			sift_agg_pgexpr_eval_one(x, in, (uint16) (w * 64 + __builtin_ctzll(bits)));
}

static int64
extract_int_key(const SiftAggPgExpr *x, const SiftVec *v, uint16 r)
{
	if (v->type == SVEC_I32)
		return ((const int32 *) v->data)[r];
	if (v->type == SVEC_I64)
		return ((const int64 *) v->data)[r];
	{
		bool		isnull = false;
		Datum		d = sift_agg_vec_datum(v, r, x->in[0].typid, x->in[0].scale, &isnull);

		switch (x->in[0].typid)
		{
			case INT2OID:
				return DatumGetInt16(d);
			case INT4OID:
				return DatumGetInt32(d);
			case DATEOID:
				return DatumGetDateADT(d);
			default:
				return DatumGetInt64(d);
		}
	}
}

static bool
extract_text_key(SiftAggPgExpr *x, const SiftVec *v, uint16 r, const char **ptr, uint32 *len)
{
	if (v->type == SVEC_STRVIEW)
	{
		const SiftStrView *sv = &((const SiftStrView *) v->data)[r];

		*ptr = (const char *) sift_strview_bytes(sv);
		*len = sv->len;
		return *len <= SIFT_VAL_CACHE_MAX_KEY_LEN;
	}
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 code = ((const uint32 *) v->data)[r];

		*ptr = d->bytes + d->off[code];
		*len = d->off[code + 1] - d->off[code];
		return *len <= SIFT_VAL_CACHE_MAX_KEY_LEN;
	}
	{
		MemoryContext old = MemoryContextSwitchTo(x->econtext->ecxt_per_tuple_memory);
		bool		isnull = false;
		Datum		d = sift_agg_vec_datum(v, r, x->in[0].typid, x->in[0].scale, &isnull);
		struct varlena *t = isnull ? NULL : pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));

		*ptr = t != NULL ? VARDATA_ANY(t) : NULL;
		*len = t != NULL ? VARSIZE_ANY_EXHDR(t) : 0;
		MemoryContextSwitchTo(old);
		return t != NULL && *len <= SIFT_VAL_CACHE_MAX_KEY_LEN;
	}
}

static bool
val_cache_lookup(SiftValCache *vc, uint64 hash, int64 ikey, const char *sptr, uint32 slen, Datum *val, bool *isnull)
{
	const uint32 mask = vc->cap - 1;
	uint32		idx = (uint32) hash & mask;

	vc->probes++;
	for (;;)
	{
		const SiftValSlot *s = &vc->slots[idx];

		if (s->hash == 0)
			return false;
		if (s->hash == hash && (vc->is_text ? (s->slen == slen && (slen == 0 || memcmp(s->sptr, sptr, slen) == 0)) : s->ikey == ikey))
		{
			vc->hits++;
			*val = s->val;
			*isnull = s->isnull;
			return true;
		}
		idx = (idx + 1) & mask;
	}
}

static void
val_cache_rehash(SiftValCache *vc)
{
	const uint32 new_cap = vc->cap << 1;
	const Size	old_bytes = (Size) vc->cap * sizeof(SiftValSlot);
	const Size	new_bytes = (Size) new_cap * sizeof(SiftValSlot);
	SiftValSlot *old_slots = vc->slots;
	SiftValSlot *new_slots;
	const uint32 mask = new_cap - 1;

	if (vc->cap >= SIFT_VAL_CACHE_MAX_CAP)
		return;
	new_slots = MemoryContextAllocZero(vc->cache_cx, new_bytes);
	for (uint32 i = 0; i < vc->cap; i++)
	{
		uint32		idx;

		if (old_slots[i].hash == 0)
			continue;
		idx = (uint32) old_slots[i].hash & mask;
		while (new_slots[idx].hash != 0)
			idx = (idx + 1) & mask;
		new_slots[idx] = old_slots[i];
	}
	pfree(old_slots);
	vc->slots = new_slots;
	vc->cap = new_cap;
	vc->mem_bytes += new_bytes - old_bytes;
}

static void
val_cache_insert(SiftAggPgExpr *x, SiftValCache *vc, const SiftVec *const *in, uint16 r,
				 uint64 hash, int64 ikey, const char *sptr, uint32 slen)
{
	const bool	need_grow = (vc->n_entries + 1) * 2 > vc->cap;
	const char *kcopy = NULL;
	Size		extra = 0;
	bool		isnull = false;
	Datum		val;
	uint32		mask,
				idx;

	if (vc->n_entries >= SIFT_VAL_CACHE_MAX_ENTRIES || vc->mem_bytes >= SIFT_VAL_CACHE_MAX_BYTES ||
		(need_grow && (vc->cap >= SIFT_VAL_CACHE_MAX_CAP || vc->mem_bytes + (Size) vc->cap * sizeof(SiftValSlot) > SIFT_VAL_CACHE_MAX_BYTES)))
	{
		vc->frozen = true;
		x->vals[r] = eval_one_row(x, in, r, x->result_cx, &x->isnull[r]);
		return;
	}
	if (need_grow)
		val_cache_rehash(vc);
	/* Copy key before eval_one_row resets ecxt_per_tuple_memory (detoast fallback points there). */
	if (vc->is_text)
	{
		char	   *copy = MemoryContextAlloc(vc->cache_cx, slen + 1);

		if (slen > 0)
			memcpy(copy, sptr, slen);
		copy[slen] = '\0';
		kcopy = copy;
		extra += slen + 1;
	}
	val = eval_one_row(x, in, r, vc->cache_cx, &isnull);
	if (!x->eval_byval && !isnull)
		extra += datumGetSize(val, false, x->eval_typlen);
	mask = vc->cap - 1;
	idx = (uint32) hash & mask;
	while (vc->slots[idx].hash != 0)
		idx = (idx + 1) & mask;
	vc->slots[idx] = (SiftValSlot) {.hash = hash,.ikey = ikey,.sptr = kcopy,.slen = slen,.isnull = isnull,.val = val};
	vc->n_entries++;
	vc->mem_bytes += extra;
	vc->frozen = vc->n_entries >= SIFT_VAL_CACHE_MAX_ENTRIES || vc->mem_bytes >= SIFT_VAL_CACHE_MAX_BYTES;
	x->vals[r] = val;
	x->isnull[r] = isnull;
}

static void
eval_val_cached(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs)
{
	SiftValCache *vc = x->val_cache;
	const SiftVec *v = in[0];
	const bool	detoast_fallback = vc->is_text && v->type != SVEC_STRVIEW && v->type != SVEC_DICT32;

	for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));
			int64		ikey = 0;
			const char *sptr = NULL;
			uint32		slen = 0;
			uint64		hash;

			if (vc->disabled)
			{
				x->vals[r] = eval_one_row(x, in, r, x->result_cx, &x->isnull[r]);
				continue;
			}
			if (!sift_vec_valid_at(v, r))
			{
				if (!vc->null_valid)
				{
					vc->null_val = eval_one_row(x, in, r, vc->cache_cx, &vc->null_isnull);
					vc->null_valid = true;
					if (!x->eval_byval && !vc->null_isnull)
						vc->mem_bytes += datumGetSize(vc->null_val, false, x->eval_typlen);
				}
				x->vals[r] = vc->null_val;
				x->isnull[r] = vc->null_isnull;
				continue;
			}
			if (vc->is_text)
			{
				if (!extract_text_key(x, v, r, &sptr, &slen))
				{
					x->vals[r] = eval_one_row(x, in, r, x->result_cx, &x->isnull[r]);
					continue;
				}
				hash = hash_bytes_extended(slen > 0 ? (const unsigned char *) sptr : (const unsigned char *) "",
										   (int) slen, 0) | UINT64CONST(1);
			}
			else
			{
				ikey = extract_int_key(x, v, r);
				hash = murmurhash64((uint64) ikey) | UINT64CONST(1);
			}
			if (val_cache_lookup(vc, hash, ikey, sptr, slen, &x->vals[r], &x->isnull[r]))
				continue;
			if (vc->frozen)
			{
				if (vc->probes >= SIFT_VAL_CACHE_MAX_ENTRIES && (uint64) vc->hits * 10 < vc->probes)
					vc->disabled = true;
				x->vals[r] = eval_one_row(x, in, r, x->result_cx, &x->isnull[r]);
				continue;
			}
			val_cache_insert(x, vc, in, r, hash, ikey, sptr, slen);
		}
	if (detoast_fallback)
		ResetExprContext(x->econtext);
}

void
sift_agg_pgexpr_eval(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs)
{
	SiftBatchSel heads;
	uint16		head_of[SIFT_VEC_LEN];

	CHECK_FOR_INTERRUPTS();
	if (x->result_cx != NULL)
		MemoryContextReset(x->result_cx);
	if (x->val_cache != NULL && x->val_cache->disabled)
	{
		MemoryContextDelete(x->val_cache->cache_cx);
		pfree(x->val_cache);
		x->val_cache = NULL;
	}
	if (x->val_cache != NULL)
	{
		eval_val_cached(x, in, bs);
		return;
	}
	if (x->step.us == 0)
	{
		sift_agg_pgexpr_eval_rows(x, in, bs);
		return;
	}
	sift_agg_step_runs(&x->step, in[0], bs, &heads, head_of);
	sift_agg_pgexpr_eval_rows(x, in, &heads);
	for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
		for (uint64 bits = bs->mask[w] & ~heads.mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			x->vals[r] = x->vals[head_of[r]];
			x->isnull[r] = x->isnull[head_of[r]];
		}
}

static void
resolve_result(SiftAggPgExpr *x)
{
	x->res_of = x->restype;
	x->res_native = sift_agg_type_native(x->restype);
	x->res_typlen = 0;
	x->res_typbyval = false;
	if (!x->res_native)
		get_typlenbyval(x->restype, &x->res_typlen, &x->res_typbyval);
}

void
sift_agg_pgexpr_resolve(SiftAggPgExpr *x)
{
	if (x->res_of != x->restype)
		resolve_result(x);
}

void
sift_agg_pgexpr_derive_put(const SiftAggPgExpr *x, const uint64 *mask, uint16 nwords, SiftVxOut *out, bool *all_valid)
{
	MemoryContext old = MemoryContextSwitchTo(x->econtext->ecxt_per_tuple_memory);

	for (uint16 w = 0; w < nwords; w++)
		for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			*all_valid &= !x->isnull[r];
			if (x->isnull[r])
				continue;
			out->valid[r >> 6] |= UINT64CONST(1) << (r & 63);
			sift_agg_coal_put_const(x, x->vals[r], r, out);
		}
	MemoryContextSwitchTo(old);
}

void
sift_agg_pgexpr_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out)
{
	bool		all_valid = bs->all_active;

	sift_agg_pgexpr_resolve(x);
	if (x->coal.active && x->step.us == 0)
	{
		CHECK_FOR_INTERRUPTS();
		sift_agg_coal_derive(x, in, bs, out);
		return;
	}
	sift_agg_pgexpr_eval(x, in, bs);
	memset(out->valid, 0, sizeof(out->valid));
	sift_agg_pgexpr_derive_put(x, bs->mask, (bs->n_raw + 63) / 64, out, &all_valid);
	sift_agg_pgexpr_derive_end(x, bs, all_valid, out);
}

SiftAggPgExpr *
sift_agg_pgexpr_bind(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, SiftAggBqCol col, void *arg, const SiftVec **in)
{
	SiftAggPgItem it;
	SiftAggPgIn	pin[SIFT_AGG_MAX_COLS];

	sift_agg_pgexpr_item(s, d, &it);
	for (int i = 0; i < it.nin; i++)
	{
		const SiftAggInCol c = {.attno = it.col[i].attno,.typid = it.col[i].typid,.scale = it.col[i].scale};

		in[i] = col(arg, &c);
		pin[i] = (SiftAggPgIn) {.typid = it.col[i].typid,.scale = it.col[i].scale};
	}
	return sift_agg_pgexpr_of(cx, s, d, &it, pin);
}

SiftAggPgExpr *
sift_agg_pgexpr_of(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, const SiftAggPgItem *it, const SiftAggPgIn *pin)
{
	SiftAggPgExpr *x;

	if (s->exec != NULL && s->exec->item[d->aux] != NULL)
		return s->exec->item[d->aux];
	x = sift_agg_pgexpr_open(cx, NULL, it->expr, it->nin, pin);
	x->restype = it->restype;
	return x;
}
