/* check-memory: allow-allocs mappings follow the keys, aggregates and dimensions of the statement */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/star/dense.h"
#include "agg/star/lazy.h"
#include "agg/unique_key.h"
#include "agg/unnest/cells_int.h"
#include "col/f2/agg/unnest/run.h"
#include "col/f2/agg/unnest/two_stream.h"
#include "core/bounds.h"
#include "core/popcount.h"

static const Node *
target(const List *tlist, int attno)
{
	const TargetEntry *te = get_tle_by_resno(unconstify(List *, tlist), attno);

	return te == NULL ? NULL : sift_agg_cells_strip_relabel((const Node *) te->expr);
}

static bool
arm_output(StreamArm *arm, const List *inner, int nout)
{
	const SiftAggSpec *spec = arm->state->spec;

	arm->out = palloc0(nout * sizeof(*arm->out));
	for (int i = 0; i < nout; i++)
	{
		const Node *n = target(arm->sub_tlist != NIL ? arm->sub_tlist : inner, i + 1);

		if (arm->sub_tlist != NIL && n != NULL && IsA(n, Var))
			n = target(inner, ((const Var *) n)->varattno);
		if (n == NULL)
			return false;
		if (IsA(n, Const))
			arm->out[i] = (StreamOutput) {.slot = -1,.constant = (const Const *) n};
		else if (IsA(n, Var) && ((const Var *) n)->varno == INDEX_VAR &&
				 ((const Var *) n)->varattno > 0 && ((const Var *) n)->varattno <= spec->nkeys + spec->naggs)
			arm->out[i].slot = ((const Var *) n)->varattno - 1;
		else
			return false;
	}
	return true;
}

static bool
test_parts_quiet(List *parts)
{
	foreach_ptr(List, quals, parts)
		foreach_ptr(Node, q, quals)
			if (!agg_node_quiet(IsA(q, List) ? linitial((List *) q) : q))
				return false;
	return true;
}

static bool
stream_tests_ok(const SiftAggExt *x)
{
	foreach_ptr(List, tq, x->test_quals)
	{
		const SiftAggXTest *t = &x->test[foreach_current_index(tq)];

		if (t->joined || t->dim >= 0 || agg_node_has_exec_param((Node *) tq) ||
			(lsecond(tq) == NIL && sift_agg_ext_stream(x, t->stream)->fn != SAGG_E_UNNEST) ||
			!test_parts_quiet(linitial(tq)) || !agg_node_quiet(lsecond(tq)) || !test_parts_quiet(lthird(tq)))
			return false;
	}
	return x->test_inits == NIL && !agg_node_has_exec_param((Node *) x->stream_arrays) &&
		agg_node_quiet((Node *) x->stream_arrays);
}

/* the inner aggregate of an arm, as planned, is one a stream folds: avg/count over a recordset unnest, keys it can hash, no raising tests */
static bool
stream_spec_ok(const SiftAggSpec *spec)
{
	const SiftAggExt *x = spec->ext;

	sift_phase_visit(sift_resource_id(agg_two_stream_specs, stream_spec_ok_visits, count));
	if (x == NULL || !x->unnest || x->elem.semi || x->elem.fn != SAGG_E_RECORDSET ||
		x->row_tests || x->series.lo || x->quals_first || x->key_raises || x->jexpr_row || x->late_joined ||
		x->late_where != NIL || spec->par_strategy || spec->rows || spec->topk || spec->nsets || spec->nfuncs ||
		spec->affine || spec->scope_weights != NULL || spec->tid_range || OidIsValid(spec->text_indexoid) ||
		spec->naggs < 1 || spec->naggs > STREAM_MAX_AGGS || !stream_tests_ok(x))
		return false;
	foreach_ptr(Node, q, x->elem_where)
		if (agg_node_may_raise(q))
			return false;
	for (int d = 0; d < x->ndims; d++)
		if (sift_star_preserves_dim(x->dim[d].mode) || x->dim[d].guard_dims != 0 ||
			(sift_star_keeps_fact(x->dim[d].mode) && x->on[d] != NIL))
			return false;
	for (int a = 0; a < spec->naggs; a++)
	{
		const SiftAggCall *agg = &spec->agg[a];

		if (agg->kind != SAGG_COUNT && agg->kind != SAGG_COUNT_STAR &&
			!(agg->kind == SAGG_AVG && agg->arg.typid == FLOAT8OID && agg->restype == FLOAT8OID))
			return false;
	}
	for (int k = 0; k < spec->nkeys; k++)
	{
		const SiftAggCol *c = &spec->key[k];
		const Oid typid = c->typid;

		if (!agg_coll_det(c->collid) || (typid != TEXTOID && typid != VARCHAROID && typid != INT2OID && typid != INT4OID &&
			typid != INT8OID && typid != DATEOID && typid != BOOLOID && typid != TIMESTAMPOID && typid != TIMESTAMPTZOID &&
			typid != JSONBOID))
			return false;
		if (!sift_agg_col_is_flag(c) && c->derive > 0)
		{
			SiftAggPgItem it;
			const SiftAggDerive *der = &spec->derive[c->derive - 1];

			if (der->kind != SVD_PG_EXPR)
				return false;
			sift_agg_pgexpr_item(spec, der, &it);
			if (!sift_agg_cells_pgexpr_ok((const Node *) it.expr))
				return false;
		}
	}
	return true;
}

bool
sift_two_stream_arm(StreamArm *arm, PlanState *node, int id_attno, int nout)
{
	CustomScanState *css;
	SiftAggState *st;
	const SiftAggSpec *spec;

	sift_phase_visit(sift_resource_id(agg_two_stream_specs, stream_arm_visits, count));
	if (id_attno <= 0 || id_attno > nout || ExecGetResultType(node)->natts != nout)
		return false;
	if (IsA(node, SubqueryScanState))
	{
		if (node->qual != NULL)
			return false;
		arm->sub_tlist = node->plan->targetlist;
		node = ((SubqueryScanState *) node)->subplan;
	}
	if (!IsA(node, CustomScanState) || node->qual != NULL || node->chgParam != NULL)
		return false;
	css = (CustomScanState *) node;
	if (strcmp(css->methods->CustomName, "Sift Aggregate") != 0)
		return false;
	arm->state = st = (SiftAggState *) css;
	spec = st->spec;
	if (st->ran || st->arm.started || !stream_spec_ok(spec) || st->nsources != 1 || st->sources[0].nrt != 0 ||
		st->sources[0].spec != spec || st->sources[0].ops->jsonb == NULL ||
		st->sources[0].ops->jsonb->unnest_run != sift_agg_unnest_run)
		return false;
	if (!arm_output(arm, node->plan->targetlist, nout))
		return false;
	arm->id = arm->out[id_attno - 1].slot;
	if (arm->id < 0 || arm->id >= spec->nkeys)
		return false;
	const SiftAggCol *id = &spec->key[arm->id];

	for (int a = 0; a < spec->naggs; a++)
		if (spec->agg[a].kind == SAGG_COUNT && !sift_agg_col_same(&spec->agg[a].arg, id))
			return false;

	if (id->src != SAGG_SRC_ATTR || id->derive != 0 || id->jleaf != 0 || id->attno <= 0 ||
		(id->typid != INT2OID && id->typid != INT4OID && id->typid != INT8OID))
		return false;
	const SiftAggScanSrc *src = &st->sources[0];
	const AttrNumber attno = src->index != NULL ? src->index->rd_index->indkey.values[id->attno - 1] : id->attno;
	const Oid eqop = lookup_type_cache(id->typid, TYPECACHE_EQ_OPR)->eq_opr;

	return attno > 0 && sift_agg_unique_column(RelationGetRelid(src->heap), attno, eqop);
}

static bool
same_col(const StreamArm *arm, const SiftAggSpec *base, const SiftAggCol *a, const SiftAggCol *b);

static bool same_expr(const StreamArm *arm, Node *a, Node *b);

typedef struct MapVars
{
	const StreamArm *arm;
	const SiftAggSpec *base;
	bool ok;
} MapVars;

static Node *
map_resid_vars(Node *n, MapVars *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const SiftAggExt *x = ctx->arm->state->spec->ext;
		const SiftAggExt *bx = ctx->base->ext;
		Var *v = castNode(Var, n);

		if (v->varattno <= 0 || v->varattno > x->nrcol)
		{
			ctx->ok = false;
			return n;
		}
		for (int i = 0; i < bx->nrcol; i++)
			if (same_col(ctx->arm, ctx->base, &x->rcol[v->varattno - 1], &bx->rcol[i]))
			{
				Var *out = copyObject(v);

				out->varattno = i + 1;
				return (Node *) out;
			}
		ctx->ok = false;
		return n;
	}
	return expression_tree_mutator(n, map_resid_vars, ctx);
}

static Node *
canon_base_vars(Node *n, const SiftAggExt *bx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var *v = castNode(Var, n);

		if (v->varattno > 0 && v->varattno <= bx->nrcol)
			for (int i = 0; i < v->varattno - 1; i++)
				if (sift_agg_col_same(&bx->rcol[v->varattno - 1], &bx->rcol[i]))
				{
					Var *out = copyObject(v);

					out->varattno = i + 1;
					return (Node *) out;
				}
		return n;
	}
	return expression_tree_mutator(n, canon_base_vars, (void *) bx);
}

static bool
same_resid(const StreamArm *a, const SiftAggSpec *b, Node *l, Node *r)
{
	MapVars ctx = {.arm = a,.base = b,.ok = true};
	Node *mapped = map_resid_vars(l, &ctx);

	return ctx.ok && same_expr(a, mapped, canon_base_vars(r, b->ext));
}

static bool
same_col(const StreamArm *arm, const SiftAggSpec *base, const SiftAggCol *a, const SiftAggCol *b)
{
	const SiftAggSpec *spec = arm->state->spec;

	if (a->src != b->src || a->typid != b->typid || a->scale != b->scale)
		return false;
	if (a->src == SAGG_SRC_DIM)
	{
		if (a->dim == SIFT_AGG_JOINED_DIM)
			return b->dim == SIFT_AGG_JOINED_DIM &&
				same_resid(arm, base, list_nth(spec->ext->jexpr, a->slot), list_nth(base->ext->jexpr, b->slot));
		return arm->dim[a->dim] == b->dim && arm->pay[a->dim][a->slot] == b->slot;
	}
	if (a->derive == 0 || b->derive == 0)
		return sift_agg_col_same(a, b);
	{
		SiftAggPgItem x, y;

		if (spec->derive[a->derive - 1].kind != SVD_PG_EXPR || base->derive[b->derive - 1].kind != SVD_PG_EXPR)
			return false;
		sift_agg_pgexpr_item(spec, &spec->derive[a->derive - 1], &x);
		sift_agg_pgexpr_item(base, &base->derive[b->derive - 1], &y);
		if (x.nin != y.nin || !same_expr(arm, (Node *) x.expr, (Node *) y.expr))
			return false;
		for (int i = 0; i < x.nin; i++)
			if (!same_col(arm, base, &x.col[i], &y.col[i]))
				return false;
	}
	return true;
}

typedef struct HeapVars
{
	Index rti;
	bool ok;
} HeapVars;

static Node *
normalize_heap_vars(Node *n, HeapVars *ctx)
{
	if (n == NULL || !ctx->ok)
		return n;
	if (IsA(n, Var))
	{
		Var *v = copyObject(castNode(Var, n));

		if (v->varno != INDEX_VAR)
		{
			if (ctx->rti == 0)
				ctx->rti = v->varno;
			ctx->ok = v->varlevelsup == 0 && v->varno == ctx->rti && v->varno > 0 && !IS_SPECIAL_VARNO(v->varno);
			v->varno = 1;
		}
		v->varnosyn = 0;
		v->varattnosyn = 0;
		return (Node *) v;
	}
	return expression_tree_mutator(n, normalize_heap_vars, ctx);
}

static bool
same_scan_exprs(List *a, List *b)
{
	HeapVars x = {.ok = true}, y = {.ok = true};

	if (equal(a, b))
		return true;
	if (!agg_node_alone((Node *) a) || !agg_node_alone((Node *) b))
		return false;
	Node *l = normalize_heap_vars((Node *) a, &x), *r = normalize_heap_vars((Node *) b, &y);
	return x.ok && y.ok && equal(l, r);
}

typedef struct StreamSubplans
{
	List *plans;
	int param;
	bool unsupported;
} StreamSubplans;

/* PostgreSQL assigns each arm its own SubPlan and output parameter IDs. */
static Node *
normalize_subplans(Node *n, StreamSubplans *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, SubPlan))
	{
		SubPlan *sp = copyObject(castNode(SubPlan, n));

		if (ctx->param >= 0 || list_length(sp->paramIds) != 1)
		{
			ctx->unsupported = true;
			return n;
		}
		ctx->plans = lappend_int(ctx->plans, sp->plan_id);
		ctx->param = linitial_int(sp->paramIds);
		sp->testexpr = normalize_subplans(sp->testexpr, ctx);
		ctx->param = -1;
		sp->paramIds = list_make1_int(0);
		sp->plan_id = 0;
		sp->plan_name = NULL;
		return (Node *) sp;
	}
	if (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC && ((Param *) n)->paramid == ctx->param)
	{
		Param *p = copyObject(castNode(Param, n));

		p->paramid = 0;
		return (Node *) p;
	}
	return expression_tree_mutator(n, normalize_subplans, ctx);
}

static bool
same_lookup_exprs(List *a, List *b)
{
	return agg_node_quiet((Node *) a) && same_scan_exprs(a, b);
}

static bool
same_lookup(const PlannedStmt *stmt, int a, int b)
{
	const int nplans = list_length(stmt->subplans);

	if (a < 1 || a > nplans || b < 1 || b > nplans)
		return false;
	const Plan *l = list_nth(stmt->subplans, a - 1), *r = list_nth(stmt->subplans, b - 1);

	if (nodeTag(l) != nodeTag(r) || !(IsA(l, SeqScan) || IsA(l, IndexScan) || IsA(l, IndexOnlyScan)) ||
		l->initPlan != NIL || r->initPlan != NIL || !bms_is_empty(l->extParam) || !bms_is_empty(r->extParam) ||
		l->parallel_aware || r->parallel_aware || !same_lookup_exprs(l->targetlist, r->targetlist) ||
		!same_lookup_exprs(l->qual, r->qual))
		return false;
	const RangeTblEntry *lr = rt_fetch(((const Scan *) l)->scanrelid, stmt->rtable);
	const RangeTblEntry *rr = rt_fetch(((const Scan *) r)->scanrelid, stmt->rtable);
	if (lr->relid != rr->relid)
		return false;
	if (IsA(l, IndexScan))
	{
		const IndexScan *li = (const IndexScan *) l, *ri = (const IndexScan *) r;

		return li->indexid == ri->indexid && li->indexorderdir == ri->indexorderdir &&
			same_lookup_exprs(li->indexqual, ri->indexqual) && same_lookup_exprs(li->indexqualorig, ri->indexqualorig) &&
			same_lookup_exprs(li->indexorderby, ri->indexorderby) && equal(li->indexorderbyops, ri->indexorderbyops);
	}
	if (IsA(l, IndexOnlyScan))
	{
		const IndexOnlyScan *li = (const IndexOnlyScan *) l, *ri = (const IndexOnlyScan *) r;

		return li->indexid == ri->indexid && li->indexorderdir == ri->indexorderdir &&
			same_lookup_exprs(li->indexqual, ri->indexqual) && same_lookup_exprs(li->recheckqual, ri->recheckqual) &&
			same_lookup_exprs(li->indexorderby, ri->indexorderby);
	}
	return true;
}

static bool
same_expr(const StreamArm *arm, Node *a, Node *b)
{
	if (!contain_subplans(a) && !contain_subplans(b))
		return equal(a, b);
	if (!sift_agg_cells_pgexpr_ok(a) || !sift_agg_cells_pgexpr_ok(b))
		return false;
	StreamSubplans x = {.param = -1}, y = {.param = -1};
	Node *l = normalize_subplans(a, &x), *r = normalize_subplans(b, &y);
	const PlannedStmt *stmt = arm->state->css.ss.ps.state->es_plannedstmt;
	ListCell *i, *j;

	if (x.unsupported || y.unsupported || !equal(l, r) || list_length(x.plans) != list_length(y.plans))
		return false;
	forboth(i, x.plans, j, y.plans)
		if (!same_lookup(stmt, lfirst_int(i), lfirst_int(j)))
			return false;
	return true;
}

static bool
same_tests(const SiftAggExt *x, const SiftAggExt *y)
{
	if (x->ntests != y->ntests)
		return false;
	for (int i = 0; i < x->ntests; i++)
	{
		const SiftAggXTest *a = &x->test[i], *b = &y->test[i];
		List *l = list_nth(x->test_quals, i), *r = list_nth(y->test_quals, i);

		if (a->need != b->need || a->nullable != b->nullable || a->stream != b->stream ||
			a->doc_leaf != b->doc_leaf || a->ncmps != b->ncmps ||
			!equal(linitial(l), linitial(r)) || !same_scan_exprs(lsecond(l), lsecond(r)) || !equal(lthird(l), lthird(r)))
			return false;
		for (int c = 0; c < a->ncmps; c++)
		{
			const SiftAggXCmp *ac = &a->cmp[c], *bc = &b->cmp[c];

			if (ac->op != bc->op || ac->elem != bc->elem || ac->outer != bc->outer ||
				ac->outer_type != bc->outer_type || ac->group != bc->group)
				return false;
		}
	}
	return true;
}

static bool
same_stream(const SiftAggXElem *a, const SiftAggXElem *b)
{
	if (a->fn != b->fn || a->attno != b->attno || a->group_leaf != b->group_leaf || a->left != b->left ||
		a->semi != b->semi || a->vread != b->vread || a->ncols != b->ncols || a->image != b->image ||
		a->type != b->type || (a->key == NULL) != (b->key == NULL) || (a->key != NULL && strcmp(a->key, b->key) != 0))
		return false;
	for (int c = 0; c < a->ncols; c++)
		if (a->col_leaf[c] != b->col_leaf[c] || a->col_type[c] != b->col_type[c] ||
			a->col_kind[c] != b->col_kind[c] || a->col_valid_type[c] != b->col_valid_type[c])
			return false;
	return true;
}

static bool
same_streams(const SiftAggExt *x, const SiftAggExt *y)
{
	if (x->nstreams != y->nstreams || !equal(x->elem_names, y->elem_names) ||
		!equal(x->stream_names, y->stream_names) || !same_scan_exprs(x->elem_array, y->elem_array) ||
		!same_scan_exprs(x->stream_arrays, y->stream_arrays))
		return false;
	for (int i = 0; i <= x->nstreams; i++)
		if (!same_stream(sift_agg_ext_stream(x, i), sift_agg_ext_stream(y, i)))
			return false;
	return true;
}

/* Member positions are virtual attribute numbers, including in the shared scan quals. */
static bool
same_member_slots(const List *members, const List *base)
{
	ListCell *a, *b;

	if (list_length(members) > list_length(base))
		return false;
	forboth(a, members, b, base)
		if (!equal(lfirst(a), lfirst(b)))
			return false;
	return true;
}

/* two arms read the same rows of the same unnest: equal quals, tests, streams and probes */
static bool
same_spec_rows(const SiftAggSpec *p, const SiftAggSpec *bp)
{
	const SiftAggExt *x = p->ext, *y = bp->ext;

	return same_tests(x, y) && same_streams(x, y) && equal(p->indexqual, bp->indexqual) &&
		equal(p->vqual, bp->vqual) && equal(p->jsonqual, bp->jsonqual) && same_member_slots(p->jmembers, bp->jmembers) &&
		equal(x->where, y->where) && same_scan_exprs(x->heap_where, y->heap_where) && equal(x->elem_where, y->elem_where) &&
		equal(x->late_probe, y->late_probe);
}

static bool
same_source(const SiftAggState *st, const SiftAggState *base)
{
	const SiftAggScanSrc *s = st->sources, *b = base->sources;
	const SiftAggSpec *p = st->spec, *bp = base->spec;
	const SiftAggScopeRoute *r = p->route, *br = bp->route;
	const bool	s_star = r != NULL && r->keys == NULL;
	const bool	b_star = br != NULL && br->keys == NULL;
	const bool	star_route = s_star && b_star && p->marker == NULL && bp->marker == NULL;

	if (s->heap != b->heap || s->index != b->index || !same_spec_rows(p, bp) || s_star != b_star ||
		(star_route
		 ? (r->summary_oid != br->summary_oid || r->ord != br->ord)
		 : ((s->router != NULL) != (b->router != NULL) ||
			(s->router != NULL && (r == NULL || br == NULL || r->summary_oid != br->summary_oid || r->ord != br->ord ||
								   (r->keys == NULL) != (br->keys == NULL) || !equal(r->keys, br->keys))))))
		return false;
	return true;
}

static bool
keep_prefix(StreamPlan *plan, int n)
{
	plan->narms = n;
	return n >= 2 && plan->base < plan->arm + n;
}

bool
sift_two_stream_match(StreamPlan *plan)
{
	const SiftAggSpec *base = plan->base->state->spec;

	for (int a = 0; a < plan->narms; a++)
	{
		const StreamArm *arm = &plan->arm[a];
		const SiftAggSpec *spec = arm->state->spec;

		if (!same_source(arm->state, plan->base->state) ||
			spec->naggs != base->naggs || spec->nfcols != base->nfcols ||
			spec->ext->ndims > base->ext->ndims ||
			!sift_agg_col_same(&spec->key[arm->id], &base->key[plan->base->id]))
			return keep_prefix(plan, a);
	}
	return true;
}

/*
 * The planned arms fold in one stream: every inner aggregate is one a stream folds, over the same rows of the same index
 * and route, with the aggregates of the richest arm. The executor still checks the plan states (sift_two_stream_match).
 */
bool
sift_two_stream_specs(const SiftAggSpec *const *specs, int n)
{
	const SiftAggSpec *base = NULL;

	sift_phase_visit(sift_resource_id(agg_two_stream_specs, stream_specs_visits, count));
	if (n < 2 || n > 32 || sift_agg_exact_float)
		return false;
	for (int a = 0; a < n; a++)
	{
		if (!stream_spec_ok(specs[a]))
			return false;
		if (base == NULL || sift_two_stream_rank(specs[a]) > sift_two_stream_rank(base))
			base = specs[a];
	}
	for (int a = 0; a < n; a++)
	{
		const SiftAggSpec *spec = specs[a];
		const SiftAggScopeRoute *r = spec->route, *br = base->route;

		if (spec->relid != base->relid || spec->is_table != base->is_table || !same_spec_rows(spec, base) ||
			(r == NULL) != (br == NULL) ||
			(r != NULL && (r->summary_oid != br->summary_oid || r->ord != br->ord || !equal(r->keys, br->keys))) ||
			spec->naggs != base->naggs || spec->nfcols != base->nfcols || spec->ext->ndims > base->ext->ndims)
			return false;
	}
	return true;
}

static bool
same_payload(const SiftStarDim *a, int ap, uint32 ar, const SiftStarDim *b, int bp, uint32 br)
{
	const bool an = sift_star_pay_null(a, ap, ar), bn = sift_star_pay_null(b, bp, br);

	if (an || bn)
		return an == bn;
	const uint64 av = sift_star_pay_bits(a, ap, ar), bv = sift_star_pay_bits(b, bp, br);

	if (a->shape.pcls[ap] != SSC_STR)
		return av == bv;
	const uint32 len = sift_star_pay_len(a, ap, ar);

	return len == sift_star_pay_len(b, bp, br) &&
		(len == 0 || memcmp(a->arena + av, b->arena + bv, len) == 0);
}

static bool
same_payload_column(const SiftStarDim *a, int ap, const SiftStarDim *b, int bp)
{
	if (a->shape.pcls[ap] != b->shape.pcls[bp])
		return false;
	if (a->arena == b->arena && a->col[a->shape.nkeys + ap] == b->col[b->shape.nkeys + bp] &&
		a->dpay[ap] == b->dpay[bp] && a->dnull[ap] == b->dnull[bp] && a->null[a->shape.nkeys + ap] == b->null[b->shape.nkeys + bp])
		return true;
	if (a->dense)
	{
		for (uint32 i = sift_star_dense_next(a, 0); i < a->dcap; i = sift_star_dense_next(a, (uint64) i + 1))
			if (!same_payload(a, ap, i, b, bp, i))
				return false;
	}
	else
		for (uint32 i = 0; i < a->nrows; i++)
			if (!same_payload(a, ap, i, b, bp, i))
				return false;
	return true;
}

/* Equality of the built tables proves the same matches even when the arms have different dimension plans. */
static bool
same_dim_keys(const SiftStarDim *a, const SiftStarDim *b)
{
	const SiftStarShape *x = &a->shape, *y = &b->shape;
	const uint32 n = a->nrows;

	if (x->mode != y->mode || x->nkeys != y->nkeys || x->null_safe != y->null_safe || x->on != y->on ||
		x->date_to_ts_mask != y->date_to_ts_mask || x->dim_date_to_ts_mask != y->dim_date_to_ts_mask ||
		n != b->nrows || a->dense != b->dense)
		return false;
	if (n == 0)
		return true;
	if (a->dense)
		return a->dbase == b->dbase && a->dcap == b->dcap &&
			memcmp(a->dhas, b->dhas, ((a->dcap + 63) / 64) * sizeof(uint64)) == 0;
	if (sift_star_period(x->mode))
		return x->lo_inc == y->lo_inc && x->hi_inc == y->hi_inc &&
			memcmp(a->period_ok, b->period_ok, n) == 0 &&
			memcmp(a->lo, b->lo, n * sizeof(int64)) == 0 && memcmp(a->hi, b->hi, n * sizeof(int64)) == 0;
	for (int k = 0; k < x->nkeys; k++)
	{
		if (x->kcls[k] != y->kcls[k] || memcmp(a->null[k], b->null[k], n) != 0)
			return false;
		if (a->col[k] == b->col[k])
			continue;
		for (uint32 i = 0; i < n; i++)
		{
			if (a->null[k][i])
				continue;
			if (x->kcls[k] == SSC_STR)
			{
				const uint32 len = a->len[k][i];

				if (len != b->len[k][i] || (len > 0 && memcmp(a->arena + a->col[k][i], b->arena + b->col[k][i], len) != 0))
					return false;
			}
			else if (a->col[k][i] != b->col[k][i])
				return false;
		}
	}
	return true;
}

static bool
bind_dim(StreamArm *arm, const StreamArm *base, const SiftStarDim *a, int d, const SiftStarDim *b, int j)
{
	const SiftAggExt *x = arm->state->spec->ext, *y = base->state->spec->ext;
	const SiftAggSpec *spec = base->state->spec;
	const SiftAggXDim *xd = &x->dim[d], *yd = &y->dim[j];

	if (a != b)
	{
		if (a->lazy != NULL || b->lazy != NULL)
		{
			if (!sift_star_lazy_same(a->lazy, b->lazy))
				return false;
		}
		else if (!same_dim_keys(a, b))
			return false;
	}
	for (int k = 0; k < xd->nkeys; k++)
	{
		const SiftAggCol ak = sift_agg_xdim_key_col(xd, k), bk = sift_agg_xdim_key_col(yd, k);

		if (xd->kx[k] == 0 || yd->kx[k] == 0)
		{
			if (xd->kx[k] != yd->kx[k] || !same_col(arm, spec, &ak, &bk))
				return false;
		}
		else if (!same_resid(arm, spec, list_nth(x->kexpr, xd->kx[k] - 1), list_nth(y->kexpr, yd->kx[k] - 1)))
			return false;
	}
	for (int p = 0; p < xd->npay; p++)
	{
		int q = 0;

		while (q < yd->npay && (xd->ptype[p] != yd->ptype[q] ||
								(a->lazy != NULL ? !sift_star_lazy_same_pay(a->lazy, p, b->lazy, q) :
								 !same_payload_column(a, p, b, q))))
			q++;
		if (q == yd->npay)
			return false;
		arm->pay[d][p] = arm == base ? p : q;
	}
	arm->dim[d] = j;
	if (same_resid(arm, spec, (Node *) x->on[d], (Node *) y->on[j]))
		return true;
	arm->dim[d] = -1;
	return false;
}

static bool
filter_dim(const SiftAggExt *x, const SiftStarDim *dim, int d)
{
	const SiftAggXDim *xd = &x->dim[d];
	const SiftAggJoinMode mode = xd->mode;

	return x->on[d] == NIL && dim->shape.null_safe == 0 && xd->nkeys == 1 && xd->kx[0] == 0 && xd->fsrc[0] == SAGG_SRC_ATTR &&
		(mode == SAGG_J_SEMI_EQUI || (mode == SAGG_J_INNER_EQUI && dim->unique_keys));
}

static uint64
key_row(const SiftStarDim *dim, uint64 row)
{
	return dim->dense ? sift_star_dense_next(dim, row) : row;
}

static bool
in_intersection(const SiftStarDim *const *dims, int n, const SiftStarDim *src, uint32 row)
{
	for (int i = 0; i < n; i++)
		if (dims[i] != src && sift_star_probe_key(dims[i], src, row) == 0)
			return false;
	return true;
}

static bool
same_intersection(const SiftStarDim *a, const SiftStarDim *const *dims, int n, const SiftStarDim *small)
{
	const uint64 aend = a->dense ? a->dcap : a->nrows;
	const uint64 bend = small->dense ? small->dcap : small->nrows;

	for (uint64 i = key_row(a, 0); i < aend; i = key_row(a, i + 1))
		if (!sift_star_row_null_key(a, i) && !in_intersection(dims, n, a, i))
			return false;
	for (uint64 i = key_row(small, 0); i < bend; i = key_row(small, i + 1))
		if (!sift_star_row_null_key(small, i) && sift_star_probe_key(a, small, i) == 0 &&
			in_intersection(dims, n, small, i))
			return false;
	return true;
}

static uint32
bind_intersection(const StreamArm *arm, const StreamArm *base, const SiftStarDim *a, int d,
				  const SiftAggPipe *bp, uint32 used)
{
	const SiftAggSpec *spec = base->state->spec;
	const SiftAggExt *x = arm->state->spec->ext, *y = spec->ext;
	const SiftAggXDim *xd = &x->dim[d];
	const SiftStarShape *s = &a->shape;
	const SiftStarDim *dims[SIFT_STAR_MAX_DIMS], *small = NULL;
	uint32 mask = 0;
	int n = 0;

	if (xd->npay != 0 || a->nrows > 4096 || !filter_dim(x, a, d))
		return 0;
	const SiftAggCol ak = sift_agg_xdim_key_col(xd, 0);

	for (int j = 0; j < y->ndims; j++)
	{
		const SiftStarDim *b = bp->dim[j];
		const SiftStarShape *t = &b->shape;

		if (((used >> j) & 1) || !filter_dim(y, b, j) || s->kcls[0] != t->kcls[0] ||
			s->null_safe != t->null_safe || s->date_to_ts_mask != t->date_to_ts_mask ||
			s->dim_date_to_ts_mask != t->dim_date_to_ts_mask)
			continue;
		const SiftAggCol bk = sift_agg_xdim_key_col(&y->dim[j], 0);

		if (!same_col(arm, spec, &ak, &bk))
			continue;
		mask |= UINT32_C(1) << j;
		dims[n++] = b;
		if (small == NULL || b->nrows < small->nrows)
			small = b;
	}
	return n > 0 && small->nrows <= 4096 && same_intersection(a, dims, n, small) ? mask : 0;
}

static bool
bind_dims(StreamArm *arm, const StreamArm *base, bool residual)
{
	const SiftAggExt *x = arm->state->spec->ext, *y = base->state->spec->ext;
	SiftAggPipe ap = {0}, bp = {0};
	bool live_lookup = false;
	uint32 used = 0, empty = 0;

	if (arm->state->star != NULL)
		sift_agg_star_attach(arm->state->star, &ap);
	if (base->state->star != NULL)
		sift_agg_star_attach(base->state->star, &bp);
	for (int j = 0; j < y->ndims; j++)
		if (bp.dim[j] == NULL || bp.found[j] != NULL || !bp.dim[j]->finished)
			return false;
	for (int d = 0; d < x->ndims; d++)
		arm->dim[d] = -1;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftStarDim *a = ap.dim[d];
		int j = arm == base ? d : 0;

		if (a == NULL || ap.found[d] != NULL || !a->finished)
			return false;
		if (arm != base && x->dim[d].mode == SAGG_J_LEFT_EQUI && x->dim[d].npay == 0 &&
			a->nrows == 0 && a->lazy == NULL)
		{
			empty |= UINT32_C(1) << d;
			continue;
		}
		while (j < y->ndims && (((used >> j) & 1) || !bind_dim(arm, base, a, d, bp.dim[j], j)))
			j++;
		if (j < y->ndims)
			used |= UINT32_C(1) << j;
		else if (x->ndims == y->ndims)
			return false;
	}
	if (x->ndims < y->ndims)
		for (int d = 0; d < x->ndims; d++)
		{
			if ((empty >> d) & 1)
				continue;
			const int j = arm->dim[d];
			const uint32 matched = j < 0 ? 0 : UINT32_C(1) << j;
			const uint32 group = bind_intersection(arm, base, ap.dim[d], d, &bp, used & ~matched);

			if (j < 0 && group == 0)
				return false;
			used |= group;
		}
	for (int j = 0; j < y->ndims; j++)
	{
		const SiftStarDim *b = bp.dim[j];
		const SiftAggXDim *yd = &y->dim[j];
		const bool optional = yd->mode == SAGG_J_LEFT_EQUI && b->unique_keys;

		if (!((used >> j) & 1) && !optional)
			return false;
		if (optional && (b->nrows > 0 || b->lazy != NULL))
			for (int k = 0; k < yd->nkeys; k++)
				live_lookup |= yd->fsrc[k] == SAGG_SRC_ELEM;
	}
	/* a full stream only beats the cell path with a live lookup; a hybrid residual has no cell path */
	if (!live_lookup && !residual)
		return false;
	foreach_ptr(Node, q, x->jexpr)
		if ((!sift_agg_cells_pgexpr_ok(q) || (contain_subplans(q) && !same_expr(arm, q, q))) &&
			!(agg_node_alone(q) && sift_two_stream_date_key(x, q, &ap)))
			return false;
	return true;
}

/* The richest arm exposes the value of the test as a grouping key, so only the arms with the test drop the pair. */
static int
nonnull_key(const StreamArm *arm, const SiftAggSpec *base, Node *n)
{
	if (!IsA(n, NullTest) || ((NullTest *) n)->argisrow || ((NullTest *) n)->nulltesttype != IS_NOT_NULL)
		return -1;
	Node *expr = (Node *) ((NullTest *) n)->arg;

	for (int k = 0; k < base->nkeys; k++)
	{
		const SiftAggCol *c = &base->key[k];

		if (c->src == SAGG_SRC_DIM && c->dim == SIFT_AGG_JOINED_DIM)
		{
			if (same_resid(arm, base, expr, list_nth(base->ext->jexpr, c->slot)))
				return k;
		}
		else if (sift_agg_key_bin(base, k) == NULL && IsA(expr, Var))
		{
			const StreamArm *a = arm;
			const int i = ((Var *) expr)->varattno - 1;

			if (i >= 0 && i < a->state->spec->ext->nrcol && same_col(a, base, &a->state->spec->ext->rcol[i], c))
				return k;
		}
	}
	return -1;
}

static bool
same_key(const StreamArm *arm, int k, const SiftAggSpec *base, int j)
{
	const SiftAggSpec *spec = arm->state->spec;
	const SiftAggBin *a = sift_agg_key_bin(spec, k), *b = sift_agg_key_bin(base, j);

	return (a == NULL ? b == NULL : b != NULL && a->stride_us == b->stride_us && a->origin == b->origin && a->status == b->status) &&
		spec->key[k].collid == base->key[j].collid && same_col(arm, base, &spec->key[k], &base->key[j]);
}

static bool
bind_columns(StreamArm *arm, StreamPlan *plan)
{
	const SiftAggSpec *spec = arm->state->spec, *base = plan->base->state->spec;
	List *common = NIL;

	for (int k = 0; k < spec->nkeys; k++)
	{
		int j = 0;

		while (j < base->nkeys && !same_key(arm, k, base, j))
			j++;
		if (j == base->nkeys)
			return false;
		arm->key[k] = j;
		arm->key_mask |= UINT32_C(1) << j;
	}
	for (int a = 0; a < spec->naggs; a++)
		if (spec->agg[a].kind != base->agg[a].kind || spec->agg[a].restype != base->agg[a].restype ||
			spec->agg[a].fclause != base->agg[a].fclause ||
			!same_col(arm, base, &spec->agg[a].arg, &base->agg[a].arg))
			return false;
	for (int f = 0; f < spec->nfcols; f++)
		if (!same_col(arm, base, &spec->fcol[f], &base->fcol[f]))
			return false;
	if (!equal(spec->filter, base->filter))
		return false;
	foreach_ptr(Node, q, spec->ext->resid)
	{
		const int k = nonnull_key(arm, base, q);

		if (k >= 0)
			arm->notnull |= UINT32_C(1) << k;
		else
		{
			if (agg_node_may_raise(q))
				return false;
			common = lappend(common, q);
		}
	}
	if (arm == plan->base)
		plan->resid = common;
	return same_resid(arm, base, (Node *) common, (Node *) plan->resid);
}

static void
build_rollup_dag(StreamPlan *plan)
{
	bool		placed[32] = {0};

	plan->nroots = 0;
	plan->nchildren = 0;
	for (int a = 0; a < plan->narms; a++)
	{
		const uint32 ma = plan->arm[a].key_mask;
		const uint32 na = plan->arm[a].notnull;
		const int	ba = (int) sift_pc64((uint64) ma);
		int			best = -1;
		int			best_bits = 64;

		for (int p = 0; p < plan->narms; p++)
		{
			const uint32 mp = plan->arm[p].key_mask;
			const uint32 np = plan->arm[p].notnull;
			const uint32 extra_nn = na & ~np;
			const int	bp = (int) sift_pc64((uint64) mp);

			if (p == a || (ma & mp) != ma || (np & na) != np || (extra_nn & mp) != extra_nn)
				continue;
			if (bp < ba || (bp == ba && p > a))
				continue;
			if (bp < best_bits)
			{
				best = p;
				best_bits = bp;
			}
		}
		plan->rollup_parent[a] = (int8) best;
		if (best < 0)
		{
			plan->roots[plan->nroots++] = (uint8) a;
			placed[a] = true;
		}
	}
	while (plan->nroots + plan->nchildren < plan->narms)
	{
		for (int a = 0; a < plan->narms; a++)
		{
			if (!placed[a] && placed[plan->rollup_parent[a]])
			{
				plan->children[plan->nchildren++] = (uint8) a;
				placed[a] = true;
			}
		}
	}
}

bool
sift_two_stream_bind(StreamPlan *plan)
{
	const SiftAggSpec *base = plan->base->state->spec;

	if (!bind_dims(plan->base, plan->base, plan->residual) || !bind_columns(plan->base, plan))
		return false;
	for (int a = 0; a < plan->narms; a++)
	{
		StreamArm *arm = &plan->arm[a];

		if (arm != plan->base && (!bind_dims(arm, plan->base, plan->residual) || !bind_columns(arm, plan)))
		{
			if (!keep_prefix(plan, a))
				return false;
			break;
		}
	}
	for (int a = 0; a < base->naggs; a++)
	{
		const int f = base->agg[a].fclause;

		if (f > 0 && !sift_agg_clause_bind(CurrentMemoryContext, list_nth(base->filter, f - 1), base, &plan->filter[a]))
			return false;
	}
	build_rollup_dag(plan);
	return true;
}
