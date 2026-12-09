#include "postgres.h"

#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"

#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/preagg_source.h"
#include "core/f2/proj.h"
#include "core/catalog.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/part/pin_scan.h"

static const Var *
base_var(List *targetlist, AttrNumber slot)
{
	const TargetEntry *te = get_tle_by_resno(targetlist, slot);
	const Var *v;

	if (te == NULL || !IsA(te->expr, Var))
		return NULL;
	v = (const Var *) te->expr;
	return v->varlevelsup == 0 && bms_is_empty(v->varnullingrels) ? v : NULL;
}

static bool base_pair_matches(PlanState *ps, AttrNumber kslot, AttrNumber pslot, const SiftDerivedListHdr *h);

static bool
append_pair_matches(PlanState **plans, int nplans, AttrNumber kslot, AttrNumber pslot, const SiftDerivedListHdr *h)
{
	/* Append and MergeAppend return child slots without projecting. */
	for (int i = 0; i < nplans; i++)
		if (!base_pair_matches(plans[i], kslot, pslot, h))
			return false;
	return nplans > 0;
}

static bool
base_pair_matches(PlanState *ps, AttrNumber kslot, AttrNumber pslot, const SiftDerivedListHdr *h)
{
	const Var *k, *p;
	const RangeTblEntry *rte;
	PlanState *child = NULL;

	if (IsA(ps, AppendState))
	{
		const AppendState *as = (AppendState *) ps;

		return append_pair_matches(as->appendplans, as->as_nplans, kslot, pslot, h);
	}
	if (IsA(ps, MergeAppendState))
	{
		const MergeAppendState *ms = (MergeAppendState *) ps;

		return append_pair_matches(ms->mergeplans, ms->ms_nplans, kslot, pslot, h);
	}
	k = base_var(ps->plan->targetlist, kslot);
	p = base_var(ps->plan->targetlist, pslot);
	if (k == NULL || p == NULL || k->varno != p->varno)
		return false;
	if (IsA(ps, SubqueryScanState))
	{
		const SubqueryScanState *s = (SubqueryScanState *) ps;

		return k->varno == ((SubqueryScan *) ps->plan)->scan.scanrelid &&
			base_pair_matches(s->subplan, k->varattno, p->varattno, h);
	}
	if (IsA(ps, CteScanState))
	{
		const CteScanState *s = (const CteScanState *) ps;

		return k->varno == ((const CteScan *) ps->plan)->scan.scanrelid &&
			base_pair_matches(s->cteplanstate, k->varattno, p->varattno, h);
	}
	if (k->varno == OUTER_VAR)
		child = outerPlanState(ps);
	else if (k->varno == INNER_VAR)
		child = innerPlanState(ps);
	if (child != NULL)
		return base_pair_matches(child, k->varattno, p->varattno, h);

	if (IsA(ps, IndexOnlyScanState) && k->varno == INDEX_VAR)
	{
		const IndexOnlyScan *scan = (IndexOnlyScan *) ps->plan;

		k = base_var(scan->indextlist, k->varattno);
		p = base_var(scan->indextlist, p->varattno);
		if (k == NULL || p == NULL || k->varno != scan->scan.scanrelid || p->varno != k->varno)
			return false;
	}
	if (k->varattno != h->entity_pk_attnum || p->varattno != h->entity_attr_attnum ||
		k->varno <= 0 || k->varno > list_length(ps->state->es_range_table))
		return false;
	rte = exec_rt_fetch(k->varno, ps->state);
	return rte->rtekind == RTE_RELATION && rte->relid == h->entity_relid && !rte->inh;
}

static bool
entity_key_matches(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftDerivedListHdr *h, const SiftAggCol *key)
{
	const SiftAggXDim *dim;
	PlanState *ps;
	const UnCol *fk;
	const uint32 entity_dims = ctx->ext->mapping_entity_dim >= 0
		? UINT32_C(1) << ctx->ext->mapping_entity_dim : ctx->ext->lookup_dims;

	if (key->src != SAGG_SRC_DIM || !((entity_dims >> key->dim) & 1))
		return false;
	dim = &ctx->u->x->dim[key->dim];
	fk = &ctx->u->cols[ctx->u->pipe->fslot[key->dim][0]];
	ps = list_nth(ctx->ext->dead_lookup.dim_states, key->dim);
	if (dim->mode != SAGG_J_INNER_EQUI || dim->null_safe != 0 || fk->leaf < 0 ||
		sift_f2_offer_leaf(o, fk->leaf) != h->fk_leaf)
		return false;
	for (int k = 0; k < dim->nkeys; k++)
		if (dim->kres[k] == 0 && base_pair_matches(ps, dim->kcol[k], dim->pcol[key->slot], h))
			return true;
	return false;
}

static bool
keys_match(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftDerivedListHdr *h)
{
	const SiftTwoDeadLookup *dl = &ctx->ext->dead_lookup;
	const SiftAggXElem *e = &ctx->u->x->elem;
	const SiftAggXDim *dim = &ctx->u->x->dim[ctx->ext->dead_left_dim];
	unsigned seen = 0;

	if (dim->null_safe != 0)
		return false;
	for (int k = 0; k < dim->nkeys; k++)
	{
		const SiftAggCol *key = &dl->key[k];
		const AttrNumber att = dl->plan.key_attnum[k];
		int bit;

		if (att == h->lk_attr_attnum && entity_key_matches(ctx, o, h, key))
			bit = 0;
		else if (key->src == SAGG_SRC_ELEM && key->typid == TEXTOID && e->col_leaf[key->slot] >= 0)
		{
			bit = att == h->lk_key_attnum[0] ? 1 : att == h->lk_key_attnum[1] ? 2 : 0;
			if (bit == 0 || sift_f2_offer_leaf(o, e->col_leaf[key->slot]) != h->raw_key_leaf[bit - 1])
				return false;
		}
		else
			return false;
		if (seen & (1U << bit))
			return false;
		seen |= 1U << bit;
	}
	return seen == (h->lk_key_attnum[1] ? 7U : 3U);
}

static int
output_for_pay(const SiftTwoExtPlan *ext, const SiftDerivedListHdr *h, int pay)
{
	for (int d = 0; pay >= 0 && d < h->n_out; d++)
		if (ext->dead_lookup.plan.out_attnum[pay] == h->out_attnum[d])
			return d;
	return -1;
}

static int
output_for_col(const SiftTwoExtPlan *ext, const SiftDerivedListHdr *h, int col)
{
	for (int j = 0; j < ext->njexpr; j++)
		if (ext->jexpr_elem_slot[j] == col)
			return output_for_pay(ext, h, ext->dead_lookup.jexpr_dead_pay[j]);
	return output_for_pay(ext, h, ext->dead_lookup.resid_dead_pay[col]);
}

static bool
outputs_match(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftDerivedListHdr *h)
{
	const SiftTwoExtPlan *ext = ctx->ext;
	const SiftAggXElem *e = &ctx->u->x->elem;

	for (int j = 0; j < ext->njexpr; j++)
		if (ext->jexpr_elem_slot[j] >= 0)
		{
			const int col = ext->jexpr_elem_slot[j];
			const int out = output_for_col(ext, h, col);
			const int pay = ext->dead_lookup.jexpr_dead_pay[j];

			if (out < 0 || pay < 0 || ext->dead_lookup.plan.out_attnum[pay] != h->out_attnum[out] ||
				e->col_leaf[col] < 0 || sift_f2_offer_leaf(o, e->col_leaf[col]) != h->raw_key_leaf[out])
				return false;
		}
	for (int c = 0; c < e->ncols; c++)
	{
		const int out = output_for_col(ext, h, c);
		const int pay = ext->dead_lookup.resid_dead_pay[c];

		if (pay >= 0 && (out < 0 || output_for_pay(ext, h, pay) != out))
			return false;
		if (out >= 0 && (((ext->dead_lookup.raw_elem_cols >> c) & 1) || e->col_leaf[c] < 0 ||
						 sift_f2_offer_leaf(o, e->col_leaf[c]) != h->raw_key_leaf[out]))
			return false;
	}
	return true;
}

static bool
quals_match(Relation index, const SiftDerivedListPart *dlp, List *actual)
{
	Relation	lookup = table_open(dlp->hdr.lookup_relid, NoLock);
	List	   *expected;
	bool		parsed;

	parsed = sift_list_lookup_predicate(index, lookup, dlp->where, &expected);
	table_close(lookup, NoLock);
	if (!parsed)
		return false;
	fix_opfuncids((Node *) expected);
	actual = make_ands_implicit(canonicalize_qual((Expr *) eval_const_expressions(NULL, (Node *) make_ands_explicit(actual)), true));
	foreach_ptr(Node, clause, expected)
		if (!list_member(actual, clause))
			return false;
	foreach_ptr(Node, clause, actual)
		if (!list_member(expected, clause))
			return false;
	return true;
}

static SiftDerivedListPart *
bind_list(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, Relation source, const SiftPart *part)
{
	const SiftTwoExtPlan *ext = ctx->ext;
	const int bypass = ext->mapped_raw_leaf < 0 ? -1 : sift_f2_offer_leaf(o, ext->mapped_raw_leaf);
	SiftDerivedListPart *dlp = sift_derived_list_open(source, part);
	const SiftDerivedListHdr *h;

	if (dlp == NULL)
		return NULL;
	h = &dlp->hdr;
	/* The builder omits the section if any probed key has more than one match. */
	if (h->lookup_relid == ext->dead_lookup.plan.lookup_relid &&
		h->list_group1 == sift_f2_offer_leaf(o, ctx->u->x->elem.group_leaf) + 1 &&
		h->bypass_leaf == bypass &&
		keys_match(ctx, o, h) && outputs_match(ctx, o, h) && sift_derived_list_mvcc_ok(dlp, o->snap))
	{
		if (quals_match(source, dlp, ext->dead_lookup.plan.static_quals))
			return dlp;
		sift_derived_list_unlock(dlp);
	}
	sift_derived_list_close(dlp);
	return NULL;
}

void
two_preagg_open_stored(TwoPreaggCtx *ctx)
{
	Relation heap = ctx->u->vet.heap;
	const Oid am = sift_catalog()->preagg_am;

	if (ctx->ext == NULL || ctx->ext->dead_left_dim < 0 || ctx->u->x->elem.group_leaf < 0)
		return;
	foreach_oid(oid, RelationGetIndexList(heap))
		if (sift_relid_relam(oid) == am)
		{
			SiftPreaggStored *stored = palloc0(sizeof(*stored));

			if (sift_preagg_stored_open(stored, heap, ctx->u->host, oid, false))
				ctx->stored = lappend(ctx->stored, stored);
			else
				pfree(stored);
		}
}

void
two_preagg_close_stored(TwoPreaggCtx *ctx)
{
	foreach_ptr(SiftPreaggStored, stored, ctx->stored)
		sift_preagg_stored_close(stored);
}

SiftDerivedListPart *
two_preagg_derived_bind_part(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	const SiftTwoExtPlan *ext = ctx->ext;

	if (ext == NULL || ext->dead_left_dim < 0 || !OidIsValid(ext->dead_lookup.plan.lookup_relid) ||
		ctx->u->x->elem.group_leaf < 0)
		return NULL;
	if (o->phys == NULL)
		foreach_ptr(SiftPreaggStored, stored, ctx->stored)
		{
			const SiftDerivedRecord *r = sift_preagg_stored_part(stored, o->desc);
			SiftDerivedListPart *dlp;

			if (r == NULL)
				continue;
			dlp = bind_list(ctx, o, stored->index, sift_part_open_desc(stored->index, &r->part, SIFT_PROJ_PART_ID));
			if (dlp != NULL)
			{
				sift_preagg_stored_scan(stored);
				return dlp;
			}
		}
	return bind_list(ctx, o, o->rel, o->part);
}

int
two_preagg_elem_leaf(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const TwoPartBind *pb, int col)
{
	const int raw = ctx->u->x->elem.col_leaf[col];
	const int out = pb->derived ? output_for_col(ctx->ext, &pb->derived->hdr, col) : -1;

	return out >= 0 ? SIFT_DERIVED_LEAF(out) : raw >= 0 ? sift_f2_offer_leaf(o, raw) : -1;
}

bool
two_preagg_derived_gran_ok(const TwoPartBind *pb, const SiftF2GranOffer *o)
{
	const SiftDerivedListHdr *h = &pb->derived->hdr;
	/* The builder uses the key-presence tag even when the bypass value has a variant. */
	const int leaves[] = {h->fk_leaf, h->list_group1 - 1};

	for (int i = 0; i < lengthof(leaves); i++)
		if (sift_f2_exc_has(pb->pbind.exc, pb->pbind.nexc, o->g, leaves[i]))
			return false;
	return true;
}

void
two_preagg_add_derived_cube(TwoPreaggCtx *ctx, const TwoPartBind *cube)
{
	TwoPartBind **at = &ctx->derived_cubes;
	TwoPartBind *bind = palloc(sizeof(*bind));

	while (*at != NULL && (*at)->score <= cube->score)
		at = &(*at)->next;
	*bind = *cube;
	bind->next = *at;
	*at = bind;
}
