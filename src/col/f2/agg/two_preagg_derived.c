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
outputs_match(const UnRun *u, const SiftTwoExtPlan *ext, const SiftF2GranOffer *o, const SiftDerivedListHdr *h)
{
	const SiftAggXElem *e = &u->x->elem;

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
quals_match(SiftDerivedListBindCtx *lctx, Relation index, const SiftDerivedListPart *dlp, List *actual)
{
	const Oid	index_oid = RelationGetRelid(index), lookup_oid = dlp->hdr.lookup_relid;
	const char *where_str = dlp->where != NULL ? dlp->where : "";
	Relation	lookup;
	List	   *expected;
	bool		matched = true;
	MemoryContext old;
	TwoQualCacheEntry *ent;

	foreach_ptr(TwoQualCacheEntry, e, lctx->qual_cache)
		if (e->index_oid == index_oid && e->lookup_relid == lookup_oid && strcmp(e->where_str, where_str) == 0)
			return SIFT_PREAGG_RSTAT(lookup_qual_hits), e->matched;
	SIFT_PREAGG_RSTAT(lookup_qual_parses);
	lookup = table_open(lookup_oid, NoLock);
	matched = sift_list_lookup_predicate(index, lookup, dlp->where, &expected);
	if (matched)
	{
		fix_opfuncids((Node *) expected);
		if (!lctx->static_quals_ready)
		{
			old = MemoryContextSwitchTo(lctx->cache_cx);
			lctx->static_quals_canon = make_ands_implicit(canonicalize_qual(
				(Expr *) eval_const_expressions(NULL, (Node *) make_ands_explicit(actual)), true));
			lctx->static_quals_ready = true;
			MemoryContextSwitchTo(old);
		}
		foreach_ptr(Node, clause, expected)
			if (!sift_list_lookup_notnull_tautology(lookup, clause) && !list_member(lctx->static_quals_canon, clause))
				matched = false;
		foreach_ptr(Node, clause, lctx->static_quals_canon)
			if (matched && !sift_list_lookup_notnull_tautology(lookup, clause) && !list_member(expected, clause))
				matched = false;
	}
	table_close(lookup, NoLock);
	old = MemoryContextSwitchTo(lctx->cache_cx);
	ent = palloc(sizeof(*ent));
	*ent = (TwoQualCacheEntry) {.index_oid = index_oid,.lookup_relid = lookup_oid,.where_str = pstrdup(where_str),.matched = matched};
	lctx->qual_cache = lappend(lctx->qual_cache, ent);
	MemoryContextSwitchTo(old);
	return matched;
}

static bool
derived_list_matches_lctx(SiftDerivedListBindCtx *lctx, const SiftF2GranOffer *o, Relation source, SiftDerivedListPart *dlp)
{
	const SiftTwoExtPlan *ext = lctx->ext;
	const UnRun *u = lctx->u;
	const SiftDerivedListHdr *h = &dlp->hdr;
	const bool	mapped = ext != NULL && ext->dead_left_dim >= 0 && OidIsValid(ext->dead_lookup.plan.lookup_relid);
	const int	bypass = !mapped || ext->mapped_raw_leaf < 0 ? -1 : sift_f2_offer_leaf(o, ext->mapped_raw_leaf);

	if (u->x->elem.group_leaf < 0)
		return false;
	return h->list_group1 == sift_f2_offer_leaf(o, u->x->elem.group_leaf) + 1 &&
		(!mapped || (h->lookup_relid == ext->dead_lookup.plan.lookup_relid && h->bypass_leaf == bypass &&
					 two_preagg_derived_keys_match(u, ext, o, h) && outputs_match(u, ext, o, h) &&
					 quals_match(lctx, source, dlp, ext->dead_lookup.plan.static_quals)));
}

SiftDerivedListPart *
sift_derived_list_bind_part(SiftDerivedListBindCtx *lctx, const SiftF2GranOffer *o, Relation source,
							const SiftPart *part, const SiftPreaggStored *stored, const SiftDerivedRecord *record)
{
	const SiftTwoExtPlan *ext = lctx->ext;
	const UnRun *u = lctx->u;
	SiftDerivedListPart *dlp;
	const bool mapped = ext != NULL && ext->dead_left_dim >= 0 && OidIsValid(ext->dead_lookup.plan.lookup_relid);

	if ((!mapped && record == NULL) || u->x->elem.group_leaf < 0)
		return NULL;
	dlp = sift_derived_list_open_query(source, part);
	if (dlp == NULL)
		return NULL;
	sift_derived_apply_lookup_cert(stored != NULL ? &stored->ledger : NULL, record,
								   &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
	/* The builder omits the section if any probed key has more than one match. */
	if (mapped)
	{
		dlp->lookup_stale = !sift_derived_list_mvcc_cached(&lctx->mvcc_cache, lctx->cache_cx, dlp, o->snap);
		if (dlp->lookup_stale && !sift_derived_list_mvcc_bypass(dlp, o->snap))
		{
			sift_derived_list_close(dlp);
			return NULL;
		}
	}
	else
	{
		dlp->lookup_stale = false;
		dlp->mvcc_cached = true;
	}
	if (derived_list_matches_lctx(lctx, o, source, dlp))
		return dlp;
	sift_derived_list_release(&dlp);
	return NULL;
}

void
two_preagg_open_stored(TwoPreaggCtx *ctx)
{
	Relation heap = ctx->u->vet.heap;
	if (ctx->u->x->elem.group_leaf < 0)
		return;
	List *oids = sift_preagg_stored_candidates(heap, ctx->inner_spec->derived_list_preagg,
											   ctx->inner_spec->derived_list_veto);
	SIFT_LINEAR_WALK(w, list_length(oids));
	foreach_oid(oid, oids)
	{
		SIFT_WALK_STEP(w);
		SiftPreaggStored *stored = palloc0(sizeof(*stored));
		if (sift_preagg_stored_open(stored, heap, ctx->u->host, oid, ctx->inner_spec->fact_quals, ctx->u->x->elem.group_leaf))
		{ ctx->stored = lappend(ctx->stored, stored); ctx->stored_granules |= stored->granularity == SIFT_PREAGG_GRANULE; }
		else pfree(stored);
	}
	list_free(oids);
	two_preagg_sort_stored(ctx);
}

typedef struct LookupValidation
{
	Oid			index;
	Snapshot	snapshot;
	SiftDerivedListCache *cache;
} LookupValidation;

void
sift_derived_list_close_validations(List *validations)
{
	foreach_ptr(LookupValidation, v, validations)
		sift_derived_cache_close(v->cache, AccessShareLock);
}

static void
detach_derived_cubes(TwoPreaggCtx *ctx, bool clear_list)
{
	if (ctx->derived_cubes != NULL)
	{
		if (!ctx->derived_shared)
			sift_derived_list_release(&ctx->derived_cubes->derived);
		for (TwoPartBind *cand = ctx->derived_cubes; cand != NULL; cand = cand->next)
			cand->derived = NULL;
		if (clear_list) ctx->derived_cubes = NULL;
	}
	ctx->pb.derived = NULL;
	ctx->derived_shared = false;
}

void
two_preagg_close_stored(TwoPreaggCtx *ctx)
{
	sift_derived_list_close_validations(ctx->list_bind->validations);
	detach_derived_cubes(ctx, true);
	sift_derived_list_close_mvcc_cache(ctx->list_bind->mvcc_cache);
	ctx->list_bind->mvcc_cache = NIL;
	if (!ctx->stored_shared)
		foreach_ptr(SiftPreaggStored, stored, ctx->stored)
			sift_preagg_stored_close(stored);
}

int
sift_derived_list_elem_leaf(const UnRun *u, const SiftTwoExtPlan *ext, const SiftF2GranOffer *o,
							const SiftDerivedListPart *derived, int col)
{
	const int raw = u->x->elem.col_leaf[col];
	const int out = derived != NULL && ext != NULL && ext->dead_left_dim >= 0 &&
		OidIsValid(ext->dead_lookup.plan.lookup_relid) ? output_for_col(ext, &derived->hdr, col) : -1;

	return out >= 0 ? SIFT_DERIVED_LEAF(out) : raw >= 0 ? sift_f2_offer_leaf(o, raw) : -1;
}

int
two_preagg_elem_leaf(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const TwoPartBind *pb, int col)
{
	return sift_derived_list_elem_leaf(ctx->u, ctx->ext, o, pb->derived, col);
}

bool
sift_derived_list_gran_ok(const SiftDerivedListPart *derived, const SiftPreaggPredBind *pbind,
						  const SiftF2GranOffer *o)
{
	const SiftDerivedListHdr *h = &derived->hdr;
	/* The builder uses the key-presence tag even when the bypass value has a variant. */
	const int leaves[] = {h->fk_leaf, h->list_group1 - 1};

	if (o->gd == NULL)
	{
		for (int i = 0; i < lengthof(leaves); i++)
			for (uint32 g = 0; g < o->desc->ngranules; g++)
				if (sift_f2_exc_has(pbind->exc, pbind->nexc, g, leaves[i]))
					return false;
		return true;
	}
	for (int i = 0; i < lengthof(leaves); i++)
		if (sift_f2_exc_has(pbind->exc, pbind->nexc, o->g, leaves[i]))
			return false;
	return true;
}

Relation
two_preagg_read_rel(const TwoPartBind *pb, const SiftF2GranOffer *o)
{
	return pb->derived != NULL ? pb->derived->source : pb->stored != NULL ? pb->stored->index : o->rel;
}

bool
two_preagg_derived_gran_ok(const TwoPartBind *pb, const SiftF2GranOffer *o)
{
	return sift_derived_list_gran_ok(pb->derived, &pb->pbind, o);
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
bind_nn_check_cube(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggPart *pp,
				   const TwoPartBind *pb, uint8 want_kind, uint64 gran_nn_mask,
				   int *cube_out, uint16 *dim_mask_out)
{
	if (pp == NULL || (pp->hdr.flags & SIFT_PAG_HAS_DIM_NULLS_ANY) == 0)
		return false;
	for (int k = 0; k < pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cand = &pp->cube[k];
		uint16		mask = 0;
		bool		ok = true;

		if ((cand->flags & SIFT_PCUBE_KIND) != want_kind ||
			sift_preagg_part_cube_stats(pp, k).bytes == 0)
			continue;
		for (uint64 m = gran_nn_mask; m != 0; m &= m - 1)
		{
			const int	d = col_dim(ctx, o, cand, pb, pg_rightmost_one_pos64(m));

			if (d < 0 || d >= 16)
			{
				ok = false;
				break;
			}
			mask |= (uint16) (1u << d);
		}
		if (!ok)
			continue;
		*cube_out = k;
		*dim_mask_out = mask;
		return true;
	}
	return false;
}

static bool
bind_dims(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggPart *pp,
		  const SiftPreaggCubeDesc *cd, TwoPartBind *pb, int *nf_covered)
{
	const bool	is_map = sift_agg_preagg_fn_map(ctx->inner_spec->ext->elem.fn);
	const uint8 want_kind = is_map ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const uint64 inner_dims = ctx->plan->inner_elem_dims;
	const uint64 mapped_nn = ctx->ext != NULL ? ctx->ext->mapped_notnull_elem_mask : 0;
	const uint64 mapped_null = ctx->ext != NULL ? ctx->ext->mapped_null_elem_mask : 0;
	const uint64 must_dims = inner_dims |
		(ctx->ext != NULL ? (ctx->ext->elem_where_cols | ctx->ext->mapped_elem_where_cols | mapped_null) : 0);
	const uint64 opt_nn_dims = mapped_nn & ~must_dims;
	const uint64 non_single_dims = ctx->ext != NULL
		? (ctx->ext->elem_where_multi_cols | ctx->ext->mapped_elem_multi_in_cols | mapped_nn | mapped_null)
		: 0;
	const uint64 req_dims = must_dims | opt_nn_dims;
	const int	nmust = pg_popcount64(must_dims);
	uint64		gran_nn_mask = 0;
	uint32		bound_mask = 0;
	int			nf_dim = -1;

	*nf_covered = 0;
	pb->key_dim = -1;
	pb->gran_nn_mask = 0;
	pb->nn_check_cube = -1;
	pb->nn_check_dim_mask = 0;
	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || cd->ndims < nmust)
		return false;
	if (!is_map && !(cd->flags & SIFT_PCUBE_PER_FACT))
		pb->elem_only = true;
	if ((ctx->eev_cols & ~must_dims) != 0)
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

			if (d < 0)
			{
				if ((opt_nn_dims >> c) & 1)
				{
					gran_nn_mask |= UINT64_C(1) << c;
					continue;
				}
				return false;
			}
			if (cd->dim_kind[d] != want || (vt != SVEC_STRVIEW && vt != SVEC_I64))
				return false;
			pb->cdim[c] = d;
			bound_mask |= UINT32_C(1) << d;
			/* A cube dim outside inner_elem_dims splits facts across cells unless the filter fixes a single value. */
			if (!((inner_dims >> c) & 1) && ((non_single_dims >> c) & 1))
				pb->elem_only = true;
		}
	}
	if (gran_nn_mask != 0)
	{
		int			nn_cube = -1;
		uint16		nn_mask = 0;

		if (!bind_nn_check_cube(ctx, o, pp, pb, want_kind, gran_nn_mask, &nn_cube, &nn_mask))
			return false;
		pb->gran_nn_mask = gran_nn_mask;
		pb->nn_check_cube = nn_cube;
		pb->nn_check_dim_mask = nn_mask;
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
	pb->reads_lookup = (ctx->plan->inner_elem_dims |
		(ctx->ext != NULL ? (ctx->ext->mapped_elem_where_cols |
							 ctx->ext->mapped_notnull_elem_mask |
							 ctx->ext->mapped_null_elem_mask) : 0)) != 0;
	return pb->pbind.nf_dim < 0 || pb->pbind.nf_want != 2;
}

static bool
bind_aggs(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftF2GranOffer *dict,
		  const SiftPreaggCubeDesc *cd, TwoPartBind *pb)
{
	const SiftAggXElem *e = &ctx->inner_spec->ext->elem;
	const bool	fact_agg_blocked = pb->elem_only ||
		(ctx->ext != NULL &&
		 (((ctx->ext->mapped_notnull_elem_mask & ~pb->gran_nn_mask) |
		   ctx->ext->mapped_null_elem_mask) & ~ctx->plan->inner_elem_dims) != 0);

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
				if (fact_agg_blocked)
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
				if (fact_agg_blocked || pb->cdim[am->ecol] < 0)
					return false;
				break;
			case STWO_AGG_FACT_NONNULL:
				if (fact_agg_blocked)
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
				if (fact_agg_blocked)
					return false;
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				if (!pb->is_list && cd->meas_kind[pb->meas[j]] < SIFT_PMEAS_F4)
					return false;
				break;
			case STWO_AGG_ELEM_SUM:
			case STWO_AGG_ELEM_SUM_AVG:
			case STWO_AGG_ELEM_MINMAX:
				if (fact_agg_blocked && am->src == STWO_AGG_ELEM_SUM_AVG)
					return false;
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				if ((cd->meas_kind[pb->meas[j]] >= SIFT_PMEAS_F4) != (sift_agg_class(oa->arg.typid) == SAGG_C_F64))
					return false;
				break;
			case STWO_AGG_BIN_COUNT:
				if (fact_agg_blocked)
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

					if (slot < 0 || slot >= ctx->u->ncols || (fact_agg_blocked && am->has_bin))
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
		if (!bind_dims(ctx, o, pp, cd, &cand, &nf_covered))
			continue;
		cand.eb.range_day_only = ctx->range_dim >= 0 && !sift_agg_preagg_range_month_aligned(rdim);
		cand.eb.cal_stride = ctx->cal_stride; cand.eb.cal_typid = ctx->cal_typid; cand.eb.cal_date_source = ctx->cal_date_source;
		sift_agg_preagg_elem_bind_cube(o, cd, ctx->u->ps.pred, ctx->u->ps.npred, &cand.pbind, ctx->range_leaf, ctx->month_leaf, &cand.eb, &fb);
		if (!sift_agg_preagg_elem_bind_fdims(o, cd, ctx->fdims, ctx->nfdims, &cand.eb))
			continue;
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
validation_cache(SiftDerivedListBindCtx *lctx, Relation index, const SiftF2GranOffer *o)
{
	sift_phase_visit(sift_resource_id(col_lookup_validation, validation_cache_visits, count));
	const Oid	oid = RelationGetRelid(index);
	const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;
	const char *list = sift_list_lookup_option(index);
	MemoryContext cx = lctx->validation_mem->root_cx;
	MemoryContext old;
	LookupValidation *v;

	foreach_ptr(LookupValidation, entry, lctx->validations)
		if (entry->index == oid && entry->snapshot == o->snap)
			return entry->cache;
	if (!list || sift_mem_would_exceed(lctx->validation_mem, SIFT_MEM_MAX_BLOCK))
		return NULL;
	old = MemoryContextSwitchTo(cx);
	v = palloc0(sizeof(*v));
	v->index = oid;
	v->snapshot = o->snap;
	lctx->validations = lappend(lctx->validations, v);
	const SiftListLookupSource source = {.index = index,.base = o->rel,.schema = o->schema,
		.decl = sift_list_lookup_parse(list, GET_STRING_RELOPTION(options, unnest))};

	v->cache = sift_derived_cache_open(&source, o->schema->ncols, NULL, o->snap, cx, lctx->validation_mem);
	MemoryContextSwitchTo(old);
	return v->cache;
}

bool
sift_derived_list_granule_current(SiftDerivedListBindCtx *lctx, SiftDerivedListPart *lookup,
								  const SiftF2GranOffer *o, const SiftDerivedRecord *record)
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
	cache = validation_cache(lctx, lookup->source, o);
	if (!cache || !sift_derived_list_matches_view(lookup,
		&(SiftDerivedListBuildView) {.snapshot = cache->snap,.header = cache->h,.where = (char *) cache->r.where}))
		return false;
	ok = sift_lookup_granule_current_rdep(lookup, slot, cache);
	MemoryContextReset(cache->scratch_cx);
	return ok;
}

static bool
bind_payload(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, SiftPreaggStored *stored, const SiftDerivedRecord *record, bool *schema_incompat)
{
	const uint64 gen = record ? record->link.derived_gen : 0;
	const uint64 dict_gen = record && !(record->link.flags & SIFT_DERIVED_BASE_DICT_REF) ? gen : 0;
	const uint16 want_tag = sift_preagg_record_section(stored, record, o);
	TwoPartBind *pb = &ctx->pb;
	SiftF2GranOffer dict = *o;
	Relation rel = stored != NULL ? stored->index : o->rel;
	const SiftPart *part;
	SiftDerivedListPart *derived;
	const SiftPreaggPart *pp = NULL;
	MemoryContext old;

	if (schema_incompat != NULL)
		*schema_incompat = false;
	if (ctx->bound && (pb->record ? pb->record->link.derived_gen : 0) == gen && pb->stored == stored &&
		(ctx->derived_cubes != NULL || (pb->pp != NULL && pb->pp->sec_tag == want_tag)))
	{
		if (record != NULL)
			ctx->bound_record = *record;
		return pb->usable;
	}
	if (ctx->shared != NULL) two_preagg_shared_flush(ctx->shared);
	else two_preagg_batch_flush(ctx);
	detach_derived_cubes(ctx, false);
	MemoryContextReset(ctx->payload_cx);
	old = MemoryContextSwitchTo(ctx->payload_cx);
	record = sift_preagg_bind_record(&ctx->bound_record, record);
	if (ctx->shared != NULL && record != NULL &&
		two_preagg_shared_open_part(ctx->shared, rel, o, stored, record, &part, &derived, &pp))
	{
		if (derived != NULL && !derived_list_matches_lctx(ctx->list_bind, o, rel, derived))
			derived = NULL;
		if (derived != NULL) { pp = derived->preagg; ctx->derived_shared = true; }
		else if (!sift_preagg_record_covers_offer(stored, record, o)) pp = NULL;
	}
	else
	{
		SiftPart   *opened = record != NULL ? sift_part_open_desc(rel, &record->part, SIFT_DERIVED_PART_ID) : NULL;

		if (opened != NULL) sift_part_set_read_page(opened, palloc0(sizeof(SiftPartReadPage)), 0);
		part = opened != NULL ? opened : o->part;
		derived = sift_derived_list_bind_part(ctx->list_bind, o, rel, part, stored, record);
		if (derived != NULL) pp = derived->preagg;
		else if (record == NULL || sift_preagg_record_covers_offer(stored, record, o))
			pp = sift_preagg_record_open(stored, rel, part, record, o);
	}
	MemoryContextSwitchTo(old);
	if (dict_gen != 0) { dict.rel = rel; dict.part = part; dict.desc = &record->part; }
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
		*pb = (TwoPartBind) {.cov_miss = PG_INT32_MAX,.score = DBL_MAX,.key_dim = -1,.nn_check_cube = -1,.stored = stored,
			.pbind = {.exc = ctx->exceptions,.nexc = ctx->nexceptions}};
		sift_agg_preagg_pred_bind_alloc(&pb->pbind, ctx->u->ps.npred, true);
		schema_ok = bind_cubes(ctx, o, &dict, pp, derived, stored, record);
		if (record == NULL && derived != NULL && ctx->derived_cubes == NULL)
		{
			sift_derived_list_release(&derived);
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
		if (!ctx->derived_shared)
			sift_derived_list_release(&derived);
		ctx->derived_shared = false;
		pp = NULL;
	}
	pb->pp = pp;
	pb->record = record;
	ctx->bound = true;
	return pb->usable;
}

typedef struct TwoTryArg { TwoPreaggCtx *ctx; TwoPreaggTryFn try_fn; } TwoTryArg;

static bool
cal_grain_unusable(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int month_leaf,
				   const SiftPreaggElemBind *eb)
{
	const int	phys = month_leaf >= 0 ? sift_f2_offer_leaf(o, month_leaf) : -1;

	if (month_leaf < 0 || eb->month_key_dim >= 0)
		return false;
	if (o->gd == NULL)
		return true;
	for (int d = 0; phys >= 0 && d < cd->ndims; d++)
	{
		const SiftPreaggDimKind kind = cd->dim_kind[d];

		if (cd->dim_leaf[d] == phys &&
			(kind == SIFT_PDIM_MONTH || sift_preagg_trunc_stride(kind) != 0))
			return true;
	}
	return false;
}

static bool
bind_payload_cb(void *arg, const SiftF2GranOffer *o, SiftPreaggStored *stored, const SiftDerivedRecord *rec, bool *incompat)
{
	TwoTryArg  *ta = (TwoTryArg *) arg;
	TwoPreaggCtx *ctx = ta->ctx;
	TwoPartBind *head;
	bool		all_unusable = incompat != NULL;

	if (ctx->gran_no_months)
		return false;
	if (!bind_payload(ctx, o, stored, rec, incompat))
		return false;
	head = ctx->derived_cubes != NULL ? ctx->derived_cubes : &ctx->pb;
	for (TwoPartBind *cand = head; cand != NULL; cand = ctx->derived_cubes != NULL ? cand->next : NULL)
	{
		const bool	allow_partial = ctx->allow_partial_month &&
			!(cand->derived != NULL && cand->derived->lookup_stale);
		const SiftPreaggPredPass ppass = sift_agg_preagg_preds_pass_or_partial(
			o, ctx->pcx, ctx->u->ps.pred, ctx->u->ps.npred, ctx->psets,
			cand->eb.pred_dim, &cand->pp->cube[cand->cube], &cand->pbind,
			allow_partial, NULL, NULL);
		if (ppass != SIFT_PPASS_NONE &&
			sift_agg_preagg_elem_cal_ok(o, ctx->pcx, ctx->month_leaf, &cand->pbind, &cand->eb, NULL, NULL))
		{
			if (cand->reads_lookup && !sift_derived_list_granule_current(ctx->list_bind, ctx->pb.derived, o, rec))
			{
				if (ta->try_fn != NULL) ctx->gran_data_rejected = true;
				return false;
			}
			if (cand->nn_check_cube >= 0)
			{
				Relation	read_rel = two_preagg_read_rel(cand, o);
				const uint32 read_slot = sift_preagg_stored_slot(rec, o->g);
				SiftPreaggGranNulls gn;

				if (!sift_preagg_gran_nulls_read(read_rel, cand->pp, cand->nn_check_cube, read_slot, &gn) ||
					!sift_preagg_gran_nulls_none_have_mask(&gn, cand->pp->hdr.flags, cand->nn_check_dim_mask))
				{
					if (ta->try_fn != NULL) ctx->gran_data_rejected = true;
					return false;
				}
			}
			if (ta->try_fn == NULL) return true;
			return ta->try_fn(ctx, o);
		}
		all_unusable &= ((o->gd == NULL || ppass != SIFT_PPASS_NONE) &&
						 cal_grain_unusable(o, &cand->pp->cube[cand->cube], ctx->month_leaf, &cand->eb)) ||
			sift_agg_preagg_preds_unusable_in_part_ex(
				o, ctx->pcx, ctx->u->ps.pred, ctx->u->ps.npred,
				ctx->psets, cand->eb.pred_dim, &cand->pp->cube[cand->cube], &cand->pbind,
				allow_partial);
	}
	if (all_unusable) *incompat = true;
	return false;
}

static bool
two_try_combine_month_day(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, TwoTryArg *ta)
{
	int			lo_idx, hi_idx, date_leaf;
	SiftPreaggMonthDaySplit split;
	SiftPreaggStored *month_stored = NULL;
	SiftPreaggStored *day_stored = NULL;
	const SiftDerivedRecord *month_rec;
	const SiftDerivedRecord *day_rec;
	SiftColPred *preds;
	SiftColPred orig_lo, orig_hi;
	SiftColValue tmp_lo = {0};
	SiftColValue tmp_hi = {0};
	struct { int32 lo; int32 hi; bool want_month; } spans[3];
	int			nspans = 0;
	bool		ok = true;

	if (ta->try_fn == NULL || ctx->range_dim >= 0 || list_length(ctx->stored) < 2)
		return false;
	if (!sift_agg_preagg_find_date_span(ctx->u->ps.pred, ctx->u->ps.npred, o->schema,
										&lo_idx, &hi_idx, &date_leaf, &split))
		return false;
	foreach_ptr(SiftPreaggStored, stored, ctx->stored)
	{
		if (stored->rejected || stored->plan_layout.ncubes <= 0)
			continue;
		if (month_stored == NULL && sift_agg_preagg_cube_is_month_for_leaf(&stored->plan_layout.cube[0], date_leaf))
			month_stored = stored;
		else if (day_stored == NULL && sift_agg_preagg_cube_is_day_for_leaf(&stored->plan_layout.cube[0], date_leaf))
			day_stored = stored;
	}
	if (month_stored == NULL || day_stored == NULL)
		return false;
	month_rec = sift_preagg_stored_elem_record(month_stored, o);
	day_rec = sift_preagg_stored_elem_record(day_stored, o);
	if (month_rec == NULL || day_rec == NULL)
		return false;
	spans[nspans].lo = split.interior_lo;
	spans[nspans].hi = split.interior_hi;
	spans[nspans++].want_month = true;
	for (int i = 0; i < split.nboundary; i++)
	{
		spans[nspans].lo = split.boundary[i].lo;
		spans[nspans].hi = split.boundary[i].hi;
		spans[nspans++].want_month = false;
	}

	preds = (SiftColPred *) ctx->u->ps.pred;
	orig_lo = preds[lo_idx];
	orig_hi = preds[hi_idx];
	preds[lo_idx].op = SIFT_COLOP_GE;
	preds[lo_idx].vals = &tmp_lo;
	preds[hi_idx].op = SIFT_COLOP_LE;
	preds[hi_idx].vals = &tmp_hi;

	{
		TwoTryArg	preflight = {.ctx = ctx, .try_fn = NULL};

		for (int s = 0; s < nspans; s++)
		{
			SiftPreaggStored *st = spans[s].want_month ? month_stored : day_stored;
			const SiftDerivedRecord *rec = spans[s].want_month ? month_rec : day_rec;

			tmp_lo.v.i = spans[s].lo;
			tmp_hi.v.i = spans[s].hi;
			if (!bind_payload_cb(&preflight, o, st, rec, NULL))
			{
				ok = false;
				break;
			}
		}
	}
	for (int s = 0; ok && s < nspans; s++)
	{
		SiftPreaggStored *st = spans[s].want_month ? month_stored : day_stored;
		const SiftDerivedRecord *rec = spans[s].want_month ? month_rec : day_rec;

		tmp_lo.v.i = spans[s].lo;
		tmp_hi.v.i = spans[s].hi;
		if (!bind_payload_cb(ta, o, st, rec, NULL))
		{
			ok = false;
			break;
		}
	}

	preds[lo_idx] = orig_lo;
	preds[hi_idx] = orig_hi;
	return ok;
}

bool
two_preagg_bind_or_try_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, TwoPreaggTryFn try_fn)
{
	const bool	whole_part = o->gd == NULL;
	TwoTryArg	ta = {.ctx = ctx,.try_fn = try_fn};
	bool		emb_incompat = false;
	const bool	no_emb = o->desc->level > 0 || !sift_f2_rel_has_embedded_preagg(o->rel);

	ctx->gran_no_months = false;
	if (!ctx->bound || ctx->part_gen != o->desc->part_gen) two_preagg_bind_part(ctx, o);
	if (o->phys == NULL && two_try_combine_month_day(ctx, o, &ta))
		return true;
	if (o->phys == NULL && sift_preagg_try_stored_elem(ctx->bound, ctx->pb.usable, ctx->pb.stored, ctx->stored, &ctx->stored_rejected_mask, o, bind_payload_cb, &ta))
		return true;
	if (whole_part) return (ctx->pb.usable = false);
	if (no_emb && ctx->gran_no_months)
		return false;
	bind_payload(ctx, o, NULL, NULL, &emb_incompat);
	if (o->gd != NULL && o->phys == NULL && !ctx->pb.usable && ctx->derived_cubes == NULL &&
		!two_preagg_has_viable_stored(ctx) && (emb_incompat || (ctx->pb.pp == NULL && no_emb)))
		ctx->permanent_no_cube = true;
	return try_fn != NULL ? try_fn(ctx, o) : (ctx->pb.usable || ctx->derived_cubes != NULL);
}
void two_preagg_bind_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o) { (void) two_preagg_bind_or_try_granule(ctx, o, NULL); }
