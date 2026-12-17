#include "postgres.h"
#include "core/bounds.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"
#include "utils/lsyscache.h"
#include "core/opclass.h"
#include "agg/datum.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/unnest/int.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "col/f2/f2.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/preagg/am.h"
#include "core/catalog.h"
#include "core/int_key.h"
#include "core/steps.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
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

static inline int
dead_slot(int8 v)
{
	const unsigned char u = (unsigned char) v;

	return u >= 0x80 ? -1 : (int) u;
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
			const int col = dead_slot(ext->jexpr_elem_slot[j]);
			const int out = output_for_col(ext, h, col);
			const int pay = dead_slot(ext->dead_lookup.jexpr_dead_pay[j]);

			if (out < 0 || pay < 0 || ext->dead_lookup.plan.out_attnum[pay] != h->out_attnum[out] ||
				e->col_leaf[col] < 0 || sift_f2_offer_leaf(o, e->col_leaf[col]) != h->raw_key_leaf[out])
				return false;
		}
	for (int c = 0; c < e->ncols; c++)
	{
		const int out = output_for_col(ext, h, c);
		const int pay = dead_slot(ext->dead_lookup.resid_dead_pay[c]);

		if (pay >= 0 && (out < 0 || output_for_pay(ext, h, pay) != out))
			return false;
		if (out >= 0 && (((ext->dead_lookup.raw_elem_cols >> c) & 1) || e->col_leaf[c] < 0 ||
						 sift_f2_offer_leaf(o, e->col_leaf[c]) != h->raw_key_leaf[out]))
			return false;
	}
	return true;
}

static bool
quals_match(TwoPreaggCtx *ctx, Relation index, const SiftDerivedListPart *dlp, List *actual)
{
	const Oid	index_oid = RelationGetRelid(index), lookup_oid = dlp->hdr.lookup_relid;
	const char *where_str = dlp->where != NULL ? dlp->where : "";
	Relation	lookup;
	List	   *expected;
	bool		matched = true;
	MemoryContext old;
	TwoQualCacheEntry *ent;

	foreach_ptr(TwoQualCacheEntry, e, ctx->qual_cache)
		if (e->index_oid == index_oid && e->lookup_relid == lookup_oid && strcmp(e->where_str, where_str) == 0)
			return SIFT_PREAGG_RSTAT(lookup_qual_hits), e->matched;
	SIFT_PREAGG_RSTAT(lookup_qual_parses);
	lookup = table_open(lookup_oid, NoLock);
	matched = sift_list_lookup_predicate(index, lookup, dlp->where, &expected);
	table_close(lookup, NoLock);
	if (matched)
	{
		fix_opfuncids((Node *) expected);
		if (!ctx->static_quals_ready)
		{
			old = MemoryContextSwitchTo(ctx->gcx);
			ctx->static_quals_canon = make_ands_implicit(canonicalize_qual(
				(Expr *) eval_const_expressions(NULL, (Node *) make_ands_explicit(actual)), true));
			ctx->static_quals_ready = true;
			MemoryContextSwitchTo(old);
		}
		foreach_ptr(Node, clause, expected)
			if (!list_member(ctx->static_quals_canon, clause))
				matched = false;
		foreach_ptr(Node, clause, ctx->static_quals_canon)
			if (matched && !list_member(expected, clause))
				matched = false;
	}
	old = MemoryContextSwitchTo(ctx->gcx);
	ent = palloc(sizeof(*ent));
	*ent = (TwoQualCacheEntry) {.index_oid = index_oid,.lookup_relid = lookup_oid,.where_str = pstrdup(where_str),.matched = matched};
	ctx->qual_cache = lappend(ctx->qual_cache, ent);
	MemoryContextSwitchTo(old);
	return matched;
}

static SiftDerivedListPart *
two_preagg_derived_bind_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, Relation source,
							const SiftPart *part, const SiftPreaggStored *stored, const SiftDerivedRecord *record)
{
	const SiftTwoExtPlan *ext = ctx->ext;
	SiftDerivedListPart *dlp;
	const SiftDerivedListHdr *h;
	int bypass;

	const bool mapped = ext != NULL && ext->dead_left_dim >= 0 && OidIsValid(ext->dead_lookup.plan.lookup_relid);

	if ((!mapped && record == NULL) || ctx->u->x->elem.group_leaf < 0)
		return NULL;
	dlp = sift_derived_list_open_query(source, part);
	if (dlp == NULL)
		return NULL;
	sift_derived_apply_lookup_cert(stored != NULL ? &stored->ledger : NULL, record,
								   &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
	bypass = !mapped || ext->mapped_raw_leaf < 0 ? -1 : sift_f2_offer_leaf(o, ext->mapped_raw_leaf);
	h = &dlp->hdr;
	/* The builder omits the section if any probed key has more than one match. */
	if (h->list_group1 == sift_f2_offer_leaf(o, ctx->u->x->elem.group_leaf) + 1 &&
		(!mapped || (h->lookup_relid == ext->dead_lookup.plan.lookup_relid && h->bypass_leaf == bypass &&
					 keys_match(ctx, o, h) && outputs_match(ctx, o, h))))
	{
		dlp->lookup_stale = !sift_derived_list_mvcc_ok(dlp, o->snap);
		if (dlp->lookup_stale && !sift_derived_list_mvcc_bypass(dlp, o->snap))
		{
			sift_derived_list_close(dlp);
			return NULL;
		}
		if (!mapped || quals_match(ctx, source, dlp, ext->dead_lookup.plan.static_quals))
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
	if (ctx->u->x->elem.group_leaf < 0)
		return;
	List *oids = sift_preagg_stored_indexes(heap, ctx->inner_spec->derived_list_preagg);
	SIFT_LINEAR_WALK(w, list_length(oids));
	foreach_oid(oid, oids)
	{
		SIFT_WALK_STEP(w);
		if (sift_relid_relam(oid) != am || list_member_oid(ctx->inner_spec->derived_list_veto, oid))
			continue;
		SiftPreaggStored *stored = palloc0(sizeof(*stored));
		if (sift_preagg_stored_open(stored, heap, ctx->u->host, oid, ctx->inner_spec->fact_quals, ctx->u->x->elem.group_leaf))
		{ ctx->stored = lappend(ctx->stored, stored); ctx->stored_granules |= stored->granularity == SIFT_PREAGG_GRANULE; }
		else pfree(stored);
	}
	two_preagg_sort_stored(ctx);
}

typedef struct LookupValidation
{
	Oid			index;
	Snapshot	snapshot;
	SiftDerivedListCache *cache;
} LookupValidation;

void
two_preagg_close_stored(TwoPreaggCtx *ctx)
{
	foreach_ptr(LookupValidation, v, ctx->validations)
		sift_derived_cache_close(v->cache, AccessShareLock);
	if (ctx->derived_cubes != NULL)
	{
		if (ctx->derived_cubes->derived != NULL)
		{
			sift_derived_list_unlock(ctx->derived_cubes->derived);
			sift_derived_list_close(ctx->derived_cubes->derived);
		}
		ctx->derived_cubes = NULL;
	}
	if (!ctx->stored_shared)
		foreach_ptr(SiftPreaggStored, stored, ctx->stored)
			sift_preagg_stored_close(stored);
}

int
two_preagg_elem_leaf(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const TwoPartBind *pb, int col)
{
	const int raw = ctx->u->x->elem.col_leaf[col];
	const int out = pb->derived != NULL && ctx->ext != NULL && ctx->ext->dead_left_dim >= 0 &&
		OidIsValid(ctx->ext->dead_lookup.plan.lookup_relid) ? output_for_col(ctx->ext, &pb->derived->hdr, col) : -1;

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

	while (*at != NULL && !two_part_bind_worse(*at, cube))
		at = &(*at)->next;
	*bind = *cube;
	bind->next = *at;
	*at = bind;
}
static int
col_dim(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, int col)
{
	return sift_agg_preagg_find_dim(cd, two_preagg_elem_leaf(ctx, o, pb, col));
}

static bool
bind_dims(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb, int *nf_covered)
{
	const bool	is_map = sift_agg_preagg_fn_map(ctx->inner_spec->ext->elem.fn);
	const uint8 want_kind = is_map ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const uint64 req_dims = ctx->plan->inner_elem_dims |
		(ctx->ext != NULL ? (ctx->ext->elem_where_cols | ctx->ext->mapped_elem_where_cols | ctx->ext->mapped_notnull_elem_mask) : 0);
	const int	nreq = pg_popcount64(req_dims);
	uint32		bound_mask = 0;
	int			nf_dim = -1;

	*nf_covered = 0;
	pb->key_dim = -1;
	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || cd->ndims < nreq)
		return false;
	if (!is_map && !(cd->flags & SIFT_PCUBE_PER_FACT))
		pb->elem_only = true;
	if ((ctx->eev_cols & ~req_dims) != 0)
		return false;
	for (int c = 0; c < ctx->u->nel; c++)
	{
		pb->cdim[c] = -1;
		if (!((req_dims >> c) & 1))
			continue;
		{
			const SiftVecType vt = ctx->ev[c].type;
			const SiftPreaggDimKind want = vt == SVEC_STRVIEW ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;
			const int	d = col_dim(ctx, o, cd, pb, c);

			if (d < 0 || cd->dim_kind[d] != want || (vt != SVEC_STRVIEW && vt != SVEC_I64))
				return false;
			pb->cdim[c] = d;
			bound_mask |= UINT32_C(1) << d;
		}
	}
	if (is_map)
		pb->key_dim = col_dim(ctx, o, cd, pb, 0);
	for (int d = 0; d < cd->ndims; d++)
		if (!((bound_mask >> d) & 1))
		{
			if (cd->dim_kind[d] == SIFT_PDIM_NULLFLAG && nf_dim < 0)
				nf_dim = d;
			else if ((cd->dim_kind[d] == SIFT_PDIM_INT64 || sift_agg_preagg_month_dim(cd->dim_kind[d]) ||
					  sift_preagg_trunc_stride(cd->dim_kind[d]) != 0 || sift_preagg_dict_dim(cd->dim_kind[d])) &&
					 (is_map || (cd->flags & SIFT_PCUBE_PER_FACT)) && sift_agg_preagg_row_dim_leaf(o, cd->dim_leaf[d]))
				continue;
			else if (cd->dim_kind[d] == SIFT_PDIM_INT64 || sift_preagg_dict_dim(cd->dim_kind[d]))
				pb->elem_only = true;
			else
				return false;
		}
	sift_agg_preagg_bind_nullflag_preds(o, cd, ctx->u->ps.pred, ctx->u->ps.npred, nf_dim, &pb->pbind, nf_covered);
	pb->is_list = !is_map;
	return pb->pbind.nf_dim < 0 || pb->pbind.nf_want != 2;
}

static bool
bind_aggs(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftF2GranOffer *dict,
		  const SiftPreaggCubeDesc *cd, TwoPartBind *pb)
{
	const SiftAggXElem *e = &ctx->inner_spec->ext->elem;

	pb->has_dist = false;
	for (int j = 0; j < ctx->plan->naggs; j++)
	{
		const SiftTwoAggMap *am = &ctx->plan->agg[j];
		const SiftAggCall *oa = &ctx->outer_spec->agg[j];

		pb->meas[j] = -1;
		pb->dist_mode[j] = DIST_SRC_NONE;
		pb->dist[j] = -1;
		pb->dist_str[j] = false;
		pb->bin_mask[j] = 63;
		switch (am->src)
		{
			case STWO_AGG_FACT_COUNT:
				if (pb->elem_only)
					return false;
				break;
			case STWO_AGG_GROUPING:
				break;
			case STWO_AGG_ELEM_CNT_STAR:
				if (pb->elem_only && oa->kind != SAGG_SUM)
					return false;
				if (ctx->ext != NULL && ctx->ext->agg_fclause[j] > 0 && pb->comp_cube < 0 && !pb->enum_used)
					return false;
				break;
			case STWO_AGG_DIM_COUNT:
				if (pb->elem_only || pb->cdim[am->ecol] < 0)
					return false;
				break;
			case STWO_AGG_FACT_NONNULL:
				if (pb->elem_only)
					return false;
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				break;
			case STWO_AGG_ELEM_CNT_COL:
				if (pb->elem_only && oa->kind != SAGG_SUM)
					return false;
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				break;
			case STWO_AGG_FACT_AVG:
				if (pb->elem_only)
					return false;
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				if (!pb->is_list && cd->meas_kind[pb->meas[j]] < SIFT_PMEAS_F4)
					return false;
				break;
			case STWO_AGG_ELEM_SUM:
			case STWO_AGG_ELEM_SUM_AVG:
			case STWO_AGG_ELEM_MINMAX:
				if (pb->elem_only && am->src == STWO_AGG_ELEM_SUM_AVG)
					return false;
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				if ((cd->meas_kind[pb->meas[j]] >= SIFT_PMEAS_F4) != (sift_agg_class(oa->arg.typid) == SAGG_C_F64))
					return false;
				break;
			case STWO_AGG_BIN_COUNT:
				if (pb->elem_only)
					return false;
				if ((am->map_only_bin && pb->is_list) || cd->bin_meas == 0 ||
					cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, e->col_leaf[am->bin.ecol]) ||
					!two_preagg_compile_bin_mask(cd, &am->bin, &pb->bin_mask[j]))
					return false;
				if (pb->nn_meas >= 0)
					pb->bin_mask[j] &= 31;
				break;
			case STWO_AGG_DIST_ATTR:
				{
					const int	slot = ctx->u->pipe->key_slot[am->inner_key];
					const bool	is_str = sift_agg_class(oa->arg.typid) == SAGG_C_TEXT;
					const UnCol *uc;
					int			leaf;
					bool		col_zone_ok;

					if (slot < 0 || slot >= ctx->u->ncols || (pb->elem_only && am->has_bin))
						return false;
					if (am->has_bin && ((am->map_only_bin && pb->is_list) || cd->bin_meas == 0 ||
										cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, e->col_leaf[am->bin.ecol]) ||
										!two_preagg_compile_bin_mask(cd, &am->bin, &pb->bin_mask[j])))
						return false;
					if (pb->nn_meas >= 0)
						pb->bin_mask[j] &= 31;
					uc = &ctx->u->cols[slot];
					leaf = sift_f2_offer_leaf(o, uc->leaf);
					col_zone_ok = !uc->month && !uc->json && !uc->member && uc->mask == 0 && !uc->jtype;
					if (!sift_agg_preagg_bind_dist_attr(dict, cd, uc->leaf, leaf, is_str, col_zone_ok,
														!(am->has_bin && pb->is_list), pb->ddict,
														&pb->dist_mode[j], &pb->dist[j]))
						return false;
					pb->dist_str[j] = is_str;
					pb->has_dist = true;
				}
				break;
			default:
				return false;
		}
	}
	return true;
}

static bool
bind_cubes(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftF2GranOffer *dict,
		   const SiftPreaggPart *pp, SiftDerivedListPart *derived, SiftPreaggStored *stored, const SiftDerivedRecord *record)
{
	TwoPartBind *pb = &ctx->pb;
	const SiftStarDim *rdim = ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	const SiftAggSpec *spec = stored != NULL ? sift_preagg_stored_residual(stored, ctx->inner_spec) : ctx->inner_spec;
	const Bitmapset *implied = stored != NULL ?
		sift_preagg_stored_implied_preds(stored, o->rel, o->schema, ctx->u->ps.pred, ctx->u->ps.npred) : NULL;
	SiftPreaggElemBind eb;
	int			n_nf_preds = 0;
	bool		schema_ok = false;

	if (pp == NULL || !sift_agg_preagg_elem_bind_init(&eb, spec, o, rdim, ctx->range_leaf, ctx->u->ps.npred))
		return false;

	for (int k = 0; k < ctx->u->ps.npred; k++)
		if (ctx->u->ps.pred[k].op == SIFT_COLOP_ISNULL || ctx->u->ps.pred[k].op == SIFT_COLOP_NOTNULL)
			n_nf_preds++;
	for (int k = 0; pp != NULL && k < pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pp->cube[k];
		const SiftPreaggCubeStats st = sift_preagg_part_cube_stats(pp, k);
		if (st.bytes == 0)
			continue;
		const double ng = Max((double) pp->hdr.ngranules, 1.0), gran_rows = (double) sift_f2_granule_rows();
		TwoPartBind cand = {.pp = pp,.derived = derived,.stored = stored,.record = record,.eb = eb,.pbind = {.implied = implied}};
		int			nf_covered = 0, fb = 0;

		sift_agg_preagg_pred_bind_alloc(&cand.pbind, ctx->u->ps.npred, false);
		cand.pbind.exc = pb->pbind.exc;
		cand.pbind.nexc = pb->pbind.nexc;
		cand.eb.pred_dim = palloc(Max(ctx->u->ps.npred, 1) * sizeof(int));
		if (!bind_dims(ctx, o, cd, &cand, &nf_covered))
			continue;
		cand.eb.range_day_only = ctx->range_dim >= 0 && !sift_agg_preagg_range_month_aligned(rdim);
		cand.eb.cal_stride = ctx->cal_stride; cand.eb.cal_typid = ctx->cal_typid; cand.eb.cal_date_source = ctx->cal_date_source;
		sift_agg_preagg_elem_bind_cube(o, cd, ctx->u->ps.pred, ctx->u->ps.npred, &cand.pbind, ctx->range_leaf, ctx->month_leaf, &cand.eb, &fb);
		if (!two_preagg_bind_ext_part(ctx, o, cd, &cand, &fb) || !two_preagg_bind_jexpr_part(ctx, o, cd, &cand, &fb))
			continue;
		cand.cov_miss = (n_nf_preds - nf_covered) + (cand.elem_only ? 1 : 0) + fb;
		cand.score = sift_preagg_physical_cost(&(SiftPreaggCostInput) {
			.cube_bytes = (double) st.bytes / ng, .est_cells = st.est_cells / ng,
			.uncovered_rows = (stored != NULL || derived != NULL) ? 0.0 :
				((double) sift_preagg_cube_skipped_grans(o->rel, pp, k) / ng) * gran_rows,
			.fallback_work = sift_preagg_fallback_work(n_nf_preds - nf_covered, cand.elem_only, fb, gran_rows),
			.cell_size = st.cell_size, .ndims = st.ndims
		});
		if ((!derived && two_part_bind_worse(&cand, pb)) || !bind_aggs(ctx, o, dict, cd, &cand))
			continue;
		schema_ok = true;
		cand.score += sift_preagg_fallback_work(0, false, sift_agg_preagg_dist_score(cand.dist_mode, ctx->plan->naggs), gran_rows);
		if ((!derived && two_part_bind_worse(&cand, pb)) || !sift_agg_preagg_dim_dicts(dict, cd, cand.dict, derived))
			continue;
		cand.usable = true;
		cand.cube = k;
		cand.pbind.pred_zones = pb->pbind.pred_zones;
		cand.pbind.pred_zones_done = pb->pbind.pred_zones_done;
		if (derived)
			two_preagg_add_derived_cube(ctx, &cand);
		else
			*pb = cand;
	}
	return schema_ok;
}

static SiftDerivedListCache *
validation_cache(TwoPreaggCtx *ctx, Relation index, const SiftF2GranOffer *o)
{
	sift_phase_visit(sift_resource_id(col_lookup_validation, validation_cache_visits, count));
	const Oid	oid = RelationGetRelid(index);
	const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;
	const char *list = sift_list_lookup_option(index);
	MemoryContext cx = ctx->validation_mem.root_cx;
	MemoryContext old;
	LookupValidation *v;

	foreach_ptr(LookupValidation, entry, ctx->validations)
		if (entry->index == oid && entry->snapshot == o->snap)
			return entry->cache;
	if (!list || sift_mem_would_exceed(&ctx->validation_mem, SIFT_MEM_MAX_BLOCK))
		return NULL;
	old = MemoryContextSwitchTo(cx);
	v = palloc0(sizeof(*v));
	v->index = oid;
	v->snapshot = o->snap;
	ctx->validations = lappend(ctx->validations, v);
	const SiftListLookupSource source = {.index = index,.base = o->rel,.schema = o->schema,
		.decl = sift_list_lookup_parse(list, GET_STRING_RELOPTION(options, unnest))};

	v->cache = sift_derived_cache_open(&source, o->schema->ncols, NULL, o->snap, cx, &ctx->validation_mem);
	MemoryContextSwitchTo(old);
	return v->cache;
}

static bool
lookup_granule_current(TwoPreaggCtx *ctx, SiftDerivedListPart *lookup, const SiftF2GranOffer *o, const SiftDerivedRecord *record)
{
	const uint32 slot = sift_preagg_stored_slot(record, o->g);
	SiftDerivedListCache *cache;
	bool		ok;

	if (lookup == NULL || !lookup->lookup_stale)
		return true;
	sift_derived_list_load_deps(lookup);
	if (!sift_derived_list_granule_dependent(lookup, slot))
		return true;
	if (!record || !sift_lookup_deps_has_slot_refs(lookup, slot))
		return false;
	cache = validation_cache(ctx, lookup->source, o);
	if (!cache || !sift_derived_list_matches_view(lookup,
		&(SiftDerivedListBuildView) {.snapshot = cache->snap,.header = cache->h,.where = (char *) cache->r.where}))
		return false;
	ok = sift_derived_list_refs_match(lookup, slot, cache, NULL);
	MemoryContextReset(cache->scratch_cx);
	return ok;
}

static bool
bind_payload(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, SiftPreaggStored *stored, const SiftDerivedRecord *record, bool *schema_incompat)
{
	const uint64 gen = record ? record->link.derived_gen : 0;
	const uint64 dict_gen = record && !(record->link.flags & SIFT_DERIVED_BASE_DICT_REF) ? gen : 0;
	TwoPartBind *pb = &ctx->pb;
	SiftF2GranOffer dict = *o;
	Relation rel = stored != NULL ? stored->index : o->rel;
	const SiftPart *part;
	SiftDerivedListPart *derived;
	const SiftPreaggPart *pp = NULL;
	MemoryContext old;

	if (schema_incompat != NULL)
		*schema_incompat = false;
	if (ctx->bound && (pb->record ? pb->record->link.derived_gen : 0) == gen && pb->stored == stored)
		return pb->usable;
	if (ctx->shared != NULL)
		two_preagg_shared_flush(ctx->shared);
	else
		two_preagg_batch_flush(ctx);
	if (ctx->derived_cubes != NULL)
	{
		sift_derived_list_unlock(ctx->derived_cubes->derived);
		sift_derived_list_close(ctx->derived_cubes->derived);
	}
	MemoryContextReset(ctx->payload_cx);
	old = MemoryContextSwitchTo(ctx->payload_cx);
	record = sift_preagg_bind_record(&ctx->bound_record, record);
	part = record != NULL ? sift_part_open_desc(rel, &record->part, SIFT_DERIVED_PART_ID) : o->part;
	derived = two_preagg_derived_bind_part(ctx, o, rel, part, stored, record);
	if (derived != NULL)
		pp = derived->preagg;
	else if (record == NULL || sift_preagg_record_covers_offer(stored, record, o))
		pp = sift_preagg_part_open(rel, part);
	MemoryContextSwitchTo(old);
	if (dict_gen != 0)
	{
		dict.rel = rel;
		dict.part = part;
		dict.desc = &record->part;
	}
	if (ctx->bound && pb->stored == stored && ctx->dict_gen == dict_gen &&
		ctx->layout_mapped == (derived != NULL) &&
		(derived == NULL || memcmp(ctx->layout_outputs, derived->hdr.out_attnum, sizeof(ctx->layout_outputs)) == 0) &&
		sift_preagg_bind_same_layout(&ctx->layout, pp))
	{
		for (TwoPartBind *cand = ctx->derived_cubes; cand != NULL; cand = cand->next)
		{
			cand->pp = pp;
			cand->record = record;
			cand->derived = derived;
			sift_agg_preagg_rebind_list_dicts(&pp->cube[cand->cube], cand->dict, derived);
		}
	}
	else
	{
		bool		schema_ok;

		MemoryContextReset(ctx->pcx);
		ctx->match_rows = NULL;
		ctx->match_cap = 0;
		ctx->derived_cubes = NULL;
		old = MemoryContextSwitchTo(ctx->pcx);
		*pb = (TwoPartBind) {.cov_miss = PG_INT32_MAX,.score = DBL_MAX,.key_dim = -1,.stored = stored,
			.pbind = {.exc = ctx->exceptions,.nexc = ctx->nexceptions}};
		sift_agg_preagg_pred_bind_alloc(&pb->pbind, ctx->u->ps.npred, true);
		schema_ok = bind_cubes(ctx, o, &dict, pp, derived, stored, record);
		if (record == NULL && derived != NULL && ctx->derived_cubes == NULL)
		{
			sift_derived_list_unlock(derived);
			sift_derived_list_close(derived);
			derived = NULL;
			MemoryContextSwitchTo(ctx->payload_cx);
			pp = sift_preagg_part_open(rel, part);
			MemoryContextSwitchTo(ctx->pcx);
			schema_ok = bind_cubes(ctx, o, &dict, pp, NULL, NULL, NULL);
		}
		if (schema_incompat != NULL && pp != NULL && pp->hdr.ncubes > 0 && !pb->usable &&
			ctx->derived_cubes == NULL && !schema_ok && o->gd != NULL && o->phys == NULL)
		{
			bool		all_leaves = true;

			for (int c = 0; c < ctx->u->nel && all_leaves; c++)
				if (((ctx->plan->outer_dims >> c) & 1) &&
					ctx->u->x->elem.col_leaf[c] >= 0 &&
					sift_f2_offer_leaf(o, ctx->u->x->elem.col_leaf[c]) < 0)
					all_leaves = false;
			if (all_leaves)
				*schema_incompat = true;
		}
		if (pb->usable || ctx->derived_cubes != NULL || (schema_incompat != NULL && *schema_incompat))
			sift_preagg_bind_save_layout(&ctx->layout, pp);
		else ctx->layout.ncubes = 0;
		ctx->dict_gen = dict_gen;
		ctx->layout_mapped = derived != NULL;
		if (derived != NULL) memcpy(ctx->layout_outputs, derived->hdr.out_attnum, sizeof(ctx->layout_outputs));
		MemoryContextSwitchTo(old);
	}
	if (ctx->derived_cubes != NULL) *pb = *ctx->derived_cubes;
	else if (derived != NULL)
	{
		sift_derived_list_unlock(derived); sift_derived_list_close(derived);
		pp = NULL;
	}
	pb->pp = pp;
	pb->record = record;
	ctx->bound = true;
	return pb->usable;
}

typedef struct TwoTryArg { TwoPreaggCtx *ctx; TwoPreaggTryFn try_fn; } TwoTryArg;

static bool
bind_payload_cb(void *arg, const SiftF2GranOffer *o, SiftPreaggStored *stored, const SiftDerivedRecord *rec, bool *incompat)
{
	TwoTryArg  *ta = (TwoTryArg *) arg;
	TwoPreaggCtx *ctx = ta->ctx;
	TwoPartBind *head;
	bool		all_unusable = incompat != NULL;

	if (!bind_payload(ctx, o, stored, rec, incompat))
		return false;
	head = ctx->derived_cubes != NULL ? ctx->derived_cubes : &ctx->pb;
	for (TwoPartBind *cand = head; cand != NULL; cand = ctx->derived_cubes != NULL ? cand->next : NULL)
	{
		if (sift_agg_preagg_preds_pass_dims(o, ctx->pcx, ctx->u->ps.pred, ctx->u->ps.npred, ctx->psets,
											cand->eb.pred_dim, &cand->pp->cube[cand->cube], &cand->pbind) &&
			sift_agg_preagg_elem_cal_ok(o, ctx->pcx, ctx->month_leaf, &cand->pbind, &cand->eb, NULL, NULL))
		{
			if (ta->try_fn == NULL) return true;
			if (!lookup_granule_current(ctx, ctx->pb.derived, o, rec))
				return (ctx->gran_data_rejected = true), false;
			return ta->try_fn(ctx, o);
		}
		all_unusable &= sift_agg_preagg_preds_unusable_in_part(o, ctx->pcx, ctx->u->ps.pred, ctx->u->ps.npred,
															   ctx->psets, cand->eb.pred_dim, &cand->pp->cube[cand->cube], &cand->pbind);
	}
	if (all_unusable) *incompat = true;
	return false;
}

bool
two_preagg_bind_or_try_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, TwoPreaggTryFn try_fn)
{
	const bool	whole_part = o->gd == NULL;
	TwoTryArg	ta = {.ctx = ctx,.try_fn = try_fn};
	bool		emb_incompat = false;
	const bool	no_emb = o->desc->level > 0 || (o->rel->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(o->rel)->spec.preagg);

	if (!ctx->bound || ctx->part_gen != o->desc->part_gen) two_preagg_bind_part(ctx, o);
	if (o->phys == NULL && sift_preagg_try_stored_elem(ctx->bound, ctx->pb.usable, ctx->pb.stored, ctx->stored, &ctx->stored_rejected_mask, o, bind_payload_cb, &ta))
		return true;
	if (whole_part) return (ctx->pb.usable = false);
	bind_payload(ctx, o, NULL, NULL, &emb_incompat);
	if (o->gd != NULL && o->phys == NULL && !ctx->pb.usable && ctx->derived_cubes == NULL &&
		!two_preagg_has_viable_stored(ctx) && (emb_incompat || (ctx->pb.pp == NULL && no_emb)))
		ctx->permanent_no_cube = true;
	return try_fn != NULL ? try_fn(ctx, o) : (ctx->pb.usable || ctx->derived_cubes != NULL);
}
void two_preagg_bind_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o) { (void) two_preagg_bind_or_try_granule(ctx, o, NULL); }
