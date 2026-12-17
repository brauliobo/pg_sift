/*
 * col/f2/agg/two_preagg_derived_keys.c - Whether the lookup keys a derived list part was built on are the keys the
 * query joins on: base pair columns through projections and appends, and constant entity keys from the quals.
 */
#include "postgres.h"

#include "parser/parsetree.h"

#include "col/f2/agg/two_preagg_derived.h"
#include "core/int_key.h"
#include "core/opclass.h"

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
int_const_val(const Node *n, EState *estate, int64 *val)
{
	Oid			typid = InvalidOid;
	Datum		d = (Datum) 0;

	if (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	if (n == NULL)
		return false;
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;

		if (c->constisnull)
			return false;
		typid = c->consttype;
		d = c->constvalue;
	}
	else if (IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN && estate->es_param_list_info != NULL)
	{
		const Param *p = (const Param *) n;
		ParamExternData prmdata;
		ParamExternData *prm;

		if (p->paramid <= 0 || p->paramid > estate->es_param_list_info->numParams)
			return false;
		prm = estate->es_param_list_info->paramFetch != NULL
			? estate->es_param_list_info->paramFetch(estate->es_param_list_info, p->paramid, true, &prmdata)
			: &estate->es_param_list_info->params[p->paramid - 1];
		if (prm->isnull || !OidIsValid(prm->ptype))
			return false;
		typid = prm->ptype;
		d = prm->value;
	}
	if (typid != INT2OID && typid != INT4OID && typid != INT8OID)
		return false;
	*val = sift_int_key(typid, d);
	return true;
}

static bool
op_matches_pk_side(const OpExpr *op, const Node *lhs, const Node *rhs, Index relid, AttrNumber pk_attnum, PlanState *ps, int64 *val)
{
	const Var *v;
	Oid family;

	if (lhs != NULL && IsA(lhs, RelabelType))
		lhs = (const Node *) ((const RelabelType *) lhs)->arg;
	if (lhs == NULL || !IsA(lhs, Var))
		return false;
	v = (const Var *) lhs;
	if (v->varno == INDEX_VAR && IsA(ps->plan, IndexOnlyScan))
		v = base_var(((const IndexOnlyScan *) ps->plan)->indextlist, v->varattno);
	if (v == NULL || v->varlevelsup != 0 || v->varno != relid || v->varattno != pk_attnum ||
		!bms_is_empty(v->varnullingrels))
		return false;
	family = sift_default_btree_opfamily(v->vartype);
	return OidIsValid(family) && get_op_opfamily_strategy(op->opno, family) == BTEqualStrategyNumber &&
		int_const_val(rhs, ps->state, val);
}

static bool
quals_have_pk_eq(List *quals, Index relid, AttrNumber pk_attnum, PlanState *ps, int64 *val)
{
	for (int i = 0; i < list_length(quals); i++)
	{
		const OpExpr *op = (const OpExpr *) list_nth(quals, i);

		if (!IsA(op, OpExpr) || list_length(op->args) != 2)
			continue;
		if (op_matches_pk_side(op, linitial(op->args), lsecond(op->args), relid, pk_attnum, ps, val) ||
			op_matches_pk_side(op, lsecond(op->args), linitial(op->args), relid, pk_attnum, ps, val))
			return true;
	}
	return false;
}

static bool
const_entity_matches(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftDerivedListHdr *h,
					 PlanState *ps, AttrNumber pslot)
{
	const Var *p = NULL;
	const RangeTblEntry *rte;
	int64		pk_val;
	bool		found = false;

	for (int depth = 0; depth < 16; depth++)
	{
		p = base_var(ps->plan->targetlist, pslot);
		if (p == NULL)
			return false;
		if (IsA(ps, SubqueryScanState) && p->varno == ((SubqueryScan *) ps->plan)->scan.scanrelid)
		{
			ps = ((SubqueryScanState *) ps)->subplan;
			pslot = p->varattno;
		}
		else if (IsA(ps, CteScanState) && p->varno == ((CteScan *) ps->plan)->scan.scanrelid)
		{
			ps = ((CteScanState *) ps)->cteplanstate;
			pslot = p->varattno;
		}
		else if (p->varno == OUTER_VAR && outerPlanState(ps) != NULL)
		{
			ps = outerPlanState(ps);
			pslot = p->varattno;
		}
		else if (p->varno == INNER_VAR && innerPlanState(ps) != NULL)
		{
			ps = innerPlanState(ps);
			pslot = p->varattno;
		}
		else
			break;
	}
	if (p == NULL)
		return false;
	if (IsA(ps, IndexOnlyScanState) && p->varno == INDEX_VAR)
	{
		const IndexOnlyScan *scan = (const IndexOnlyScan *) ps->plan;

		p = base_var(scan->indextlist, p->varattno);
		if (p == NULL || p->varno != scan->scan.scanrelid)
			return false;
	}
	if (p->varattno != h->entity_attr_attnum || p->varno <= 0 || p->varno > list_length(ps->state->es_range_table))
		return false;
	rte = exec_rt_fetch(p->varno, ps->state);
	if (rte->rtekind != RTE_RELATION || rte->relid != h->entity_relid || rte->inh)
		return false;
	found = quals_have_pk_eq(ps->plan->qual, p->varno, h->entity_pk_attnum, ps, &pk_val);
	if (!found && IsA(ps->plan, IndexScan))
		found = quals_have_pk_eq(((const IndexScan *) ps->plan)->indexqualorig, p->varno, h->entity_pk_attnum, ps, &pk_val);
	else if (!found && IsA(ps->plan, IndexOnlyScan))
	{
		const IndexOnlyScan *scan = (const IndexOnlyScan *) ps->plan;

		found = quals_have_pk_eq(scan->indexqual, p->varno, h->entity_pk_attnum, ps, &pk_val) ||
			quals_have_pk_eq(scan->recheckqual, p->varno, h->entity_pk_attnum, ps, &pk_val);
	}
	else if (!found && IsA(ps->plan, BitmapHeapScan))
		found = quals_have_pk_eq(((const BitmapHeapScan *) ps->plan)->bitmapqualorig, p->varno, h->entity_pk_attnum, ps, &pk_val);
	if (!found)
		return false;
	for (int k = 0; k < ctx->u->ps.npred; k++)
	{
		const SiftColPred *pred = &ctx->u->ps.pred[k];

		if (pred->op == SIFT_COLOP_EQ && pred->nvals == 1 &&
			!pred->vals[0].isnull && !pred->vals[0].overflow &&
			sift_f2_offer_leaf(o, pred->col) == h->fk_leaf && pred->vals[0].v.i == pk_val)
			return true;
	}
	return false;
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
	ps = list_nth(ctx->ext->dead_lookup.dim_states, key->dim);
	if (dim->mode != SAGG_J_INNER_EQUI || dim->null_safe != 0)
		return false;
	if (dim->nkeys == 0)
		return const_entity_matches(ctx, o, h, ps, dim->pcol[key->slot]);
	fk = &ctx->u->cols[ctx->u->pipe->fslot[key->dim][0]];
	if (fk->leaf < 0 || sift_f2_offer_leaf(o, fk->leaf) != h->fk_leaf)
		return false;
	for (int k = 0; k < dim->nkeys; k++)
		if (dim->kres[k] == 0 && base_pair_matches(ps, dim->kcol[k], dim->pcol[key->slot], h))
			return true;
	return false;
}

bool
two_preagg_derived_keys_match(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftDerivedListHdr *h)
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
