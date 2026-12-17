#include "postgres.h"

#include "utils/memutils.h"

#include "agg/datum.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/preagg/am.h"
#include "access/xact.h"
#include "optimizer/optimizer.h"
#include "utils/inval.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/f2.h"
#include "col/f2/store/store.h"
#include "core/catalog.h"
#include "core/inspect.h"
#include "core/steps.h"

/* ---- the cube of a part ---- */

/* The dimension of the cube that element column c is (in a part of a sift_table, the column the store maps its leaf to), -1: none */
static int
col_dim(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int c)
{
	return sift_agg_preagg_find_dim(cd, sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]));
}

/* Where each aggregate is in the cube; false when one reads what the cube does not keep */
static bool
bind_aggs(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb, const SiftF2GranOffer *dict)
{
	const SiftAggXElem *e = &m->spec->ext->elem;

	pb->has_dist = false;
	for (int j = 0; j < m->spec->naggs; j++)
	{
		const SiftAggCall *a = &m->spec->agg[j];
		const int	d = a->kind == SAGG_COUNT ? col_dim(m, o, cd, a->arg.slot) : -1;
		int			i;

		pb->dist_mode[j] = DIST_SRC_NONE;
		pb->dist[j] = -1;
		pb->dist_str[j] = false;
		if (a->kind == SAGG_COUNT_STAR)
			pb->meas[j] = MAP_ROWS_ONLY;
		else if (a->kind == SAGG_GROUPING)
			pb->meas[j] = MAP_DIST_ONLY;
		else if (a->kind == SAGG_COUNT_ROWS)
			pb->meas[j] = MAP_ROWS_COUNT;
		else if (a->kind == SAGG_COUNT_DISTINCT)
		{
			const bool	is_str = sift_agg_class(a->arg.typid) == SAGG_C_TEXT;
			bool		col_zone_ok = false;
			int			raw_leaf,
						leaf;

			if (a->arg.src == SAGG_SRC_ELEM)
			{
				raw_leaf = e->col_leaf[a->arg.slot];
				leaf = sift_f2_offer_leaf(o, raw_leaf);
			}
			else
			{
				const int	slot = m->u->pipe->arg_slot[j];
				const UnCol *uc;

				if (slot < 0 || slot >= m->u->ncols)
					return false;
				uc = &m->u->cols[slot];
				raw_leaf = uc->leaf;
				leaf = sift_f2_offer_leaf(o, raw_leaf);
				col_zone_ok = !uc->month && !uc->json && !uc->member && uc->mask == 0 && !uc->jtype;
			}
			if (!sift_agg_preagg_bind_dist_attr(dict, cd, raw_leaf, leaf, is_str, col_zone_ok, true,
												pb->ddict, &pb->dist_mode[j], &pb->dist[j]))
				return false;
			pb->meas[j] = MAP_DIST_ONLY;
			pb->dist_str[j] = is_str;
			pb->has_dist = true;
		}
		else if (d >= 0)
			pb->meas[j] = MAP_DIM_COUNT(d);
		else if ((i = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[a->arg.slot]))) < 0 ||
				 (a->kind != SAGG_COUNT && (cd->meas_kind[i] >= SIFT_PMEAS_F4) != (sift_agg_class(a->arg.typid) == SAGG_C_F64)))
			return false;
		else
			pb->meas[j] = i;
	}
	return true;
}

/* Every element column the statement reads as a dimension is one of the cube, as the statement reads it: plus at most one SIFT_PDIM_NULLFLAG dim bound to IS [NOT] NULL predicates */
static bool
bind_dims(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb, int *nf_covered, int *dim_score)
{
	const uint8 kind = sift_agg_preagg_fn_map(m->spec->ext->elem.fn) ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const bool	is_map = kind == SIFT_PCUBE_ELEMENTS;
	uint32		bound_mask = 0;
	int			nf_dim = -1;

	*nf_covered = 0;
	*dim_score = 0;
	pb->key_dim = -1;
	pb->is_per_fact = !is_map && (cd->flags & SIFT_PCUBE_PER_FACT);
	for (int c = 0; c < SIFT_AGG_XELEM_COLS; c++)
		pb->cdim[c] = -1;
	if ((cd->flags & SIFT_PCUBE_KIND) != kind || (is_map && cd->ndims < 1))
		return false;
	for (int c = 0; c < m->u->nel; c++)
		if ((m->dims >> c) & 1)
		{
			const SiftPreaggDimKind want = m->ev[c].type == SVEC_STRVIEW ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;

			if ((pb->cdim[c] = col_dim(m, o, cd, c)) < 0 && ((m->fonly >> c) & 1))
				continue;
			if (pb->cdim[c] < 0 || cd->dim_kind[pb->cdim[c]] != want || (m->ev[c].type != SVEC_STRVIEW && m->ev[c].type != SVEC_I64))
				return false;
			bound_mask |= UINT32_C(1) << pb->cdim[c];
		}
	if (is_map)
	{
		pb->key_dim = col_dim(m, o, cd, 0);
		if ((m->has_count_rows || m->dim_ctx.kdim >= 0) && (pb->key_dim < 0 || cd->dim_kind[pb->key_dim] != SIFT_PDIM_DICT32))
			return false;
		if (pb->key_dim >= 0)
			bound_mask |= UINT32_C(1) << pb->key_dim;
	}
	else if (m->dim_ctx.kdim >= 0)
		return false;
	if (!sift_agg_map_dim_bind_cube(m, o, cd, &pb->db, &bound_mask, dim_score))
		return false;
	for (int d = 0; d < cd->ndims; d++)
		if (!((bound_mask >> d) & 1))
		{
			if (cd->dim_kind[d] == SIFT_PDIM_NULLFLAG && nf_dim < 0 && (is_map || pb->is_per_fact))
				nf_dim = d;
			else if ((cd->dim_kind[d] == SIFT_PDIM_INT64 || sift_agg_preagg_month_dim(cd->dim_kind[d]) ||
					  sift_preagg_trunc_stride(cd->dim_kind[d]) != 0 || sift_preagg_dict_dim(cd->dim_kind[d])) &&
					 (((is_map || pb->is_per_fact) && sift_agg_preagg_row_dim_leaf(o, cd->dim_leaf[d])) ||
					  (!is_map && !m->has_count_rows && !sift_agg_preagg_row_dim_leaf(o, cd->dim_leaf[d]))))
				continue;
			else
				return false;
		}
	sift_agg_preagg_bind_nullflag_preds(o, cd, m->u->ps.pred, m->u->ps.npred, nf_dim, &pb->pbind, nf_covered);
	return pb->pbind.nf_dim < 0 || pb->pbind.nf_want != 2;
}

/* The bins of the cube tell apart the values a predicate of a FILTER clause tells apart: it compares the bin measure with a cut, or tests it for NULL; *mask_out receives the 6-bit bin mask */
static bool
bin_pred_mask(const SiftPreaggCubeDesc *cd, const SiftPred *p, uint8 *mask_out)
{
	const bool	f8 = p->kind == SPK_F64;
	int			ci;

	if (p->op == SPO_IS_NULL)
	{
		*mask_out = 0x20;
		return true;
	}
	if (p->op == SPO_NOT_NULL)
	{
		*mask_out = 0x1F;
		return true;
	}
	if (p->op > SPO_GE || f8 != (cd->meas_kind[cd->bin_meas - 1] >= SIFT_PMEAS_F4) || (!f8 && p->kind != SPK_INT))
		return false;
	if (f8)
		ci = p->f == cd->bin_cut[0] ? 0 : p->f == cd->bin_cut[1] ? 1 : -1;
	else
		ci = p->i == (int64) cd->bin_cut[0] ? 0 : p->i == (int64) cd->bin_cut[1] ? 1 : -1;
	if (ci < 0)
		return false;
	switch (p->op)
	{
		case SPO_LT:
			*mask_out = ci == 0 ? 0x01 : 0x07;
			return true;
		case SPO_LE:
			*mask_out = ci == 0 ? 0x03 : 0x0F;
			return true;
		case SPO_EQ:
			*mask_out = ci == 0 ? 0x02 : 0x08;
			return true;
		case SPO_NE:
			*mask_out = ci == 0 ? 0x1D : 0x17;
			return true;
		case SPO_GT:
			*mask_out = ci == 0 ? 0x1C : 0x10;
			return true;
		case SPO_GE:
			*mask_out = ci == 0 ? 0x1E : 0x18;
			return true;
		default:
			return false;
	}
}

/* Every predicate of the FILTER clauses on element column c is one the bins answer; *read, bit f: clause f reads c; *pure_bin: every clause only reads c */
static bool
bin_filters(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, int c, uint64 *read, uint8 *clause_mask, bool *pure_bin)
{
	const SiftAggSpec *spec = m->spec;
	SiftClause	cl;

	*read = 0;
	*pure_bin = spec->nfilters > 0 && spec->nfilters <= 64;
	for (int f = 0; f < spec->nfilters; f++)
	{
		const bool	bound = sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &cl);
		uint8		cmask = 0x3F;

		SIFT_INVARIANT(bound, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
		for (int p = 0; p < cl.npred;)
		{
			const int	group = cl.pred[p].group;
			uint8		gmask = 0;

			do
			{
				const SiftAggCol *col = &spec->fcol[cl.pred[p].vec];
				uint8		pmask = 0;

				if (col->src != SAGG_SRC_ELEM || col->derive > 0 || col->slot != c)
				{
					*pure_bin = false;
					p++;
					continue;
				}
				if (!bin_pred_mask(cd, &cl.pred[p], &pmask))
					return false;
				gmask |= pmask;
				*read |= UINT64CONST(1) << f;
				p++;
			} while (group != 0 && p < cl.npred && cl.pred[p].group == group);
			cmask &= gmask;
		}
		if (f < 64)
			clause_mask[f] = cmask;
	}
	return true;
}

/* An aggregate whose FILTER clause reads the bin column counts: the elements, a dimension, or the values of the bin measure */
static bool
bin_aggs(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, uint64 read, int *meas)
{
	for (int j = 0; j < m->spec->naggs; j++)
	{
		const SiftAggCall *a = &m->spec->agg[j];

		if (a->kind == SAGG_COUNT && meas[j] == cd->bin_meas - 1)
			meas[j] = MAP_BIN_COUNT;
		if (a->fclause > 0 && ((read >> (a->fclause - 1)) & 1) && meas[j] >= 0 && meas[j] != MAP_BIN_COUNT)
			return false;
	}
	return true;
}

/* The midpoint of the cuts is between them, so that it stands for the values that are */
static bool
cuts_apart(const SiftPreaggCubeDesc *cd)
{
	const double mid = sift_pag_bin_mid(cd->bin_cut);

	return cd->meas_kind[cd->bin_meas - 1] < SIFT_PMEAS_F4 || (cd->bin_cut[0] < mid && mid < cd->bin_cut[1]);
}

/* The element column bind_dims left to the bins, when the cube counts its values in bins that the FILTER clauses and the aggregates that read it can be answered from */
static bool
bind_bins(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	uint64		read;
	uint8		clause_mask[64];
	bool		pure_bin = false;

	pb->bcol = -1;
	pb->bin_direct = false;
	pb->bin_mask = NULL;
	for (int c = 0; c < m->u->nel; c++)
		if (((m->dims >> c) & 1) && pb->cdim[c] < 0)
		{
			const SiftVecType want = cd->bin_meas != 0 && cd->meas_kind[cd->bin_meas - 1] >= SIFT_PMEAS_F4 ? SVEC_F64 : SVEC_I64;

			if (pb->bcol >= 0 || cd->bin_meas == 0 || cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]) || m->ev[c].type != want)
				return false;
			pb->bcol = c;
		}
	if (pb->bcol < 0)
		return true;
	if (!bin_filters(m, cd, pb->bcol, &read, clause_mask, &pure_bin) || !bin_aggs(m, cd, read, pb->meas))
		return false;
	if (pure_bin)
	{
		pb->bin_direct = true;
		pb->bin_mask = palloc(Max(m->spec->naggs, 1));
		for (int j = 0; j < m->spec->naggs; j++)
		{
			const SiftAggCall *a = &m->spec->agg[j];
			uint8		mask = a->fclause > 0 ? clause_mask[a->fclause - 1] : 0x3F;

			if (pb->meas[j] == MAP_BIN_COUNT || pb->nn_meas >= 0)
				mask &= 0x1F;
			pb->bin_mask[j] = mask;
		}
		return true;
	}
	return cuts_apart(cd);
}

static bool
bind_cubes(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggPart *cubes,
		   SiftPreaggStored *stored, const SiftF2GranOffer *dict, int n_nf_preds, MemoryContext bind_cx)
{
	MapBind    *pb = &m->pb;
	const SiftAggSpec *spec = stored != NULL ? sift_preagg_stored_residual(stored, m->spec) : m->spec;
	const SiftStarDim *rdim = m->range_dim >= 0 ? m->u->pipe->dim[m->range_dim] : NULL;
	const Bitmapset *implied = stored != NULL ?
		sift_preagg_stored_implied_preds(stored, o->rel, o->schema, m->u->ps.pred, m->u->ps.npred) : NULL;
	SiftPreaggElemBind eb;
	const double part_rows = (double) Max(cubes != NULL ? cubes->hdr.ngranules : 1u, 1u) * (double) sift_f2_granule_rows();
	const bool	range_day_only = m->range_dim >= 0 && !sift_agg_preagg_range_month_aligned(rdim);
	int			best_miss = PG_INT32_MAX;
	double		best = DBL_MAX;
	bool		schema_ok = false;

	if (cubes == NULL || !sift_agg_preagg_map_vqual_bind(&eb, spec, o, rdim, m->range_leaf, m->u->ps.npred, m->u->vqual_exact, bind_cx))
		return false;
	for (int k = 0; cubes != NULL && k < cubes->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &cubes->cube[k];
		const SiftPreaggCubeStats st = sift_preagg_part_cube_stats(cubes, k);

		if (st.bytes == 0)
			continue;
		MapBind		try = {.key_dim = -1,.pp = cubes,.cube = k,.stored = stored,.stored_idx = pb->stored_idx,
			.dist_zones = pb->dist_zones,.dist_zones_done = pb->dist_zones_done,
			.pbind = {.implied = implied,.nf_dim = -1,.nf_want = 2,.pred_zones = pb->pbind.pred_zones,.pred_zones_done = pb->pbind.pred_zones_done,
				.exc = pb->pbind.exc,.nexc = pb->pbind.nexc},
			.eb = eb,.db = pb->db};
		int			nf_covered = 0,
					fb = 0;
		double		base_cost;

		try.meas = palloc(m->spec->naggs * sizeof(int));
		try.dist_mode = palloc(m->spec->naggs);
		try.dist = palloc(m->spec->naggs * sizeof(int));
		try.dist_str = palloc(m->spec->naggs * sizeof(bool));
		sift_agg_preagg_pred_bind_alloc(&try.pbind, m->u->ps.npred, false);
		try.eb.pred_dim = palloc(Max(m->u->ps.npred, 1) * sizeof(int));
		if (!bind_dims(m, o, cd, &try, &nf_covered, &fb))
			continue;
		if (m->spec->scope_weights != NULL)
		{
			const int	scol = m->u->scope_col;
			const int	raw = scol >= 0 ? m->u->cols[scol].leaf : -1;

			if (!sift_agg_preagg_scope_bind(m->spec->scope_weights, o, cd, raw, &try.scope))
				continue;
		}
		try.eb.range_day_only = range_day_only;
		try.eb.cal_stride = m->cal_stride;
		try.eb.cal_typid = m->cal_typid;
		try.eb.cal_date_source = m->cal_date_source;
		sift_agg_preagg_elem_bind_cube(o, cd, m->u->ps.pred, m->u->ps.npred, &try.pbind,
									   m->range_leaf, m->month_leaf, &try.eb, &fb);
		{
			const int	cand_miss = (n_nf_preds - nf_covered) + fb;

			base_cost = sift_preagg_physical_cost(&(SiftPreaggCostInput) {
				.cube_bytes = (double) st.bytes, .est_cells = st.est_cells,
				.uncovered_rows = stored != NULL ? 0.0 :
					(double) sift_preagg_cube_skipped_grans(o->rel, cubes, k) * (double) sift_f2_granule_rows(),
				.fallback_work = sift_preagg_fallback_work(n_nf_preds - nf_covered, false, fb, part_rows),
				.cell_size = st.cell_size, .ndims = st.ndims
			});
			if ((cand_miss < best_miss || (cand_miss == best_miss && base_cost < best)) &&
				sift_agg_map_bind_notnull(m, o, cd, &try) &&
				bind_aggs(m, o, cd, &try, dict) && bind_bins(m, o, cd, &try))
			{
				schema_ok = true;
				if (sift_agg_preagg_dim_dicts(dict, cd, try.dict, NULL) &&
					(!m->has_count_rows || m->dim_ctx.kdim >= 0 ||
					 sift_agg_preagg_map_injective(m->spec, &m->u->em, m->u->eev, m->u->pipe, &try.dict[try.key_dim].d, bind_cx, m->keep)))
				{
					const int	df = sift_agg_preagg_dist_score(try.dist_mode, m->spec->naggs);
					const double cost = base_cost + sift_preagg_fallback_work(0, false, df, part_rows);

					if (cand_miss > best_miss || (cand_miss == best_miss && cost >= best))
						continue;
					best_miss = cand_miss;
					best = cost;
					try.usable = true;
					*pb = try;
				}
			}
		}
	}
	return schema_ok;
}

static bool
plan_cube_covers_preds(const SiftPreaggCubeDesc *cd, const SiftColSchema *schema,
					   const SiftColPred *preds, int npred, const Bitmapset *implied)
{
	for (int k = 0; k < npred; k++)
	{
		bool		covered = bms_is_member(k, implied);

		for (int d = 0; !covered && d < cd->ndims; d++)
			if (cd->dim_leaf[d] == preds[k].col &&
				sift_agg_preagg_pred_on_dim(&schema->cols[preds[k].col], &preds[k], cd->dim_kind[d]))
				covered = true;
		if (!covered)
			return false;
	}
	return true;
}

static bool
lazy_cand_viable_granule(SiftAggMapPreagg *m, const SiftF2GranOffer *o, MapLazyStored *cand)
{
	const SiftColPred *preds = m->u->ps.pred;
	const int	npred = m->u->ps.npred;
	const bool	have_decided = o->decided != NULL && o->npreds == npred;
	const bool	have_zones = !have_decided && o->zones != NULL && o->preds == preds &&
		o->npreds == npred && o->gd != NULL;

	if (npred == 0 || o->rows_pass)
	{
		for (int c = 0; c < cand->plan_layout.ncubes; c++)
			if (sift_agg_map_plan_calendar_ok(m, o, &cand->plan_layout.cube[c]))
				return true;
		return false;
	}
	for (int c = 0; c < cand->plan_layout.ncubes; c++)
	{
		const SiftPreaggCubeDesc *cd = &cand->plan_layout.cube[c];
		int			uncovered = 0;
		bool		decided_ok = true;

		if (!sift_agg_map_plan_calendar_ok(m, o, cd))
			continue;

		for (int k = 0; k < npred; k++)
		{
			bool		in_cube = bms_is_member(k, cand->implied);

			for (int d = 0; !in_cube && d < cd->ndims; d++)
				if (cd->dim_leaf[d] == preds[k].col &&
					sift_agg_preagg_pred_on_dim(&o->schema->cols[preds[k].col], &preds[k], cd->dim_kind[d]))
					in_cube = true;
			if (!in_cube)
			{
				uncovered++;
				if (have_decided && !o->decided[k])
					decided_ok = false;
				else if (have_zones)
				{
					const bool	zexc = o->exceptions != NULL ? o->exceptions[k] : false;

					if (o->zones[k] == NULL ||
						sift_f2_zone_verdict(&o->schema->cols[preds[k].col], &preds[k],
											 o->zones[k], o->gd->nrows, zexc, &m->psets[k]) != Z_ALL)
						decided_ok = false;
				}
			}
		}
		if (uncovered == 0)
			return true;
		if (have_decided || have_zones)
		{
			if (decided_ok)
				return true;
			continue;
		}
		/* Every predicate is uncovered and !o->rows_pass: at least one is unresolved on this granule. */
		if (uncovered == npred)
			continue;
		return true;
	}
	return false;
}

static void
materialize_lazy_stored(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
{
	Relation	heap = m->u->vet.heap;
	Relation	base = m->u->host;
	bool		added = false;

	foreach_ptr(MapLazyStored, cand, m->lazy_stored)
	{
		SiftPreaggStored *stored;

		if (cand->opened || cand->rej_part_gen == o->desc->part_gen)
			continue;
		if (!lazy_cand_viable_granule(m, o, cand))
			continue;
		cand->opened = true;
		stored = palloc0(sizeof(*stored));
		if (sift_preagg_stored_open(stored, heap, base, cand->oid, m->spec->fact_quals, m->u->x->elem.group_leaf))
		{
			m->stored = lappend(m->stored, stored);
			added = true;
		}
		else
			pfree(stored);
	}
	if (added)
		sift_agg_map_sort_stored(m, heap, base);
}

#define MAP_SPEC_CACHE_SIZE 16

typedef struct MapSpecCacheEntry
{
	Oid			oid;
	Oid			base_oid;
	uint64		inval;
	CommandId	cid;
	bool		valid;
	bool		ok;
	bool		has_pred;
	int			group_leaf;
	SiftPreaggGranularity gran;
	SiftPreaggBindLayout plan_layout;
} MapSpecCacheEntry;

static bool
cached_map_preagg_spec(Relation heap, Relation base, Oid oid, const List *fact_quals,
					   const SiftColSchema *schema, const SiftColPred *preds, int npred,
					   int *group_leaf_out, SiftPreaggGranularity *gran_out,
					   SiftPreaggBindLayout *layout_out, Bitmapset **implied_out)
{
	static MapSpecCacheEntry ring[MAP_SPEC_CACHE_SIZE];
	static int	next_slot;
	const Oid	base_oid = RelationGetRelid(base);
	const uint64 inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	Relation	derived;
	SiftDerivedBase binding;
	const SiftPreaggIndexSpec *spec = NULL;
	bool		ok = false;
	bool		has_pred = false;
	int			group_leaf = -1;
	SiftPreaggGranularity gran = SIFT_PREAGG_PART;
	SiftPreaggBindLayout layout = {0};
	Bitmapset  *implied = NULL;

	*implied_out = NULL;
	for (int i = 0; i < MAP_SPEC_CACHE_SIZE; i++)
		if (ring[i].valid && ring[i].oid == oid && ring[i].base_oid == base_oid &&
			ring[i].inval == inval && ring[i].cid == cid && !ring[i].has_pred)
		{
			if (!ring[i].ok)
				return false;
			*group_leaf_out = ring[i].group_leaf;
			*gran_out = ring[i].gran;
			*layout_out = ring[i].plan_layout;
			return true;
		}
	bool		busy = false;

	derived = sift_try_index_open_nowait(oid, AccessShareLock, &busy);
	if (busy)
		return false;
	if (derived != NULL)
	{
		List	   *indpred = RelationGetIndexPredicate(derived);
		const bool	pred_ok = derived->rd_index->indisvalid &&
			sift_derived_kind(derived->rd_rel->relam) == SIFT_AM_PREAGG &&
			sift_derived_plan_base_oid(heap, oid) == base_oid &&
			predicate_implied_by(indpred, (List *) fact_quals, false);

		has_pred = indpred != NIL;
		if (pred_ok)
		{
			binding = sift_derived_bound(heap, derived, base);
			if (binding.rel != NULL)
				spec = sift_preagg_index_prepare(heap, derived, &binding, false);
			gran = sift_preagg_index_granularity(derived);
			if (spec != NULL)
			{
				ok = true;
				group_leaf = spec->group_leaf;
				layout.ncubes = spec->plan.ncubes;
				memcpy(layout.cube, spec->plan.cube, spec->plan.ncubes * sizeof(spec->plan.cube[0]));
				if (has_pred && schema != NULL && npred > 0)
				{
					SiftPreaggStored tmp = {.index = derived};

					implied = sift_preagg_stored_implied_preds(&tmp, base, schema, preds, npred);
				}
			}
		}
		index_close(derived, AccessShareLock);
	}
	if (!has_pred)
	{
		MapSpecCacheEntry *slot = NULL;

		for (int i = 0; i < MAP_SPEC_CACHE_SIZE; i++)
			if (ring[i].valid && ring[i].oid == oid && ring[i].base_oid == base_oid)
			{
				slot = &ring[i];
				break;
			}
		if (slot == NULL)
		{
			slot = &ring[next_slot];
			next_slot = (next_slot + 1) % MAP_SPEC_CACHE_SIZE;
		}
		*slot = (MapSpecCacheEntry) {
			.oid = oid, .base_oid = base_oid, .inval = inval, .cid = cid,
			.valid = true, .ok = ok, .has_pred = false, .group_leaf = group_leaf, .gran = gran,
			.plan_layout = layout
		};
	}
	if (!ok)
		return false;
	*group_leaf_out = group_leaf;
	*gran_out = gran;
	*layout_out = layout;
	*implied_out = implied;
	return true;
}

void
sift_agg_map_open_stored(SiftAggMapPreagg *m)
{
	Relation heap = m->u->vet.heap;
	Relation base = m->u->host;
	const Oid am = sift_catalog()->preagg_am;
	const int	group_leaf = m->u->x->elem.group_leaf;
	const SiftColSchema *schema = m->u->table ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema;
	List	   *oids = sift_preagg_stored_indexes(heap, sift_agg_map_preagg_preferred(m->spec));

	SIFT_LINEAR_WALK(oid_w, list_length(oids));
	foreach_oid(oid, oids)
	{
		int			cand_group_leaf = -1;
		SiftPreaggGranularity gran = SIFT_PREAGG_PART;
		SiftPreaggBindLayout layout = {0};
		Bitmapset  *implied = NULL;
		SiftPreaggStored *stored;

		SIFT_WALK_STEP(oid_w);

		if (sift_relid_relam(oid) != am || list_member_oid(m->spec->derived_list_veto, oid))
			continue;
		if (!cached_map_preagg_spec(heap, base, oid, m->spec->fact_quals,
									schema, m->u->ps.pred, m->u->ps.npred,
									&cand_group_leaf, &gran, &layout, &implied))
			continue;
		if ((group_leaf >= 0 && cand_group_leaf != group_leaf) ||
			!sift_agg_map_layout_req_dims_ok(m->spec, base, schema, &layout))
		{
			bms_free(implied);
			continue;
		}
		if (gran == SIFT_PREAGG_GRANULE)
		{
			MapLazyStored *cand = palloc0(sizeof(*cand));

			cand->oid = oid;
			cand->plan_layout = layout;
			cand->implied = implied;
			m->lazy_stored = lappend(m->lazy_stored, cand);
			m->stored_granules = true;
			continue;
		}
		if (m->u->ps.npred > 0 && schema != NULL)
		{
			bool		any_ok = false;

			for (int c = 0; c < layout.ncubes && !any_ok; c++)
				any_ok = plan_cube_covers_preds(&layout.cube[c], schema, m->u->ps.pred, m->u->ps.npred, implied);
			bms_free(implied);
			if (!any_ok)
				continue;
		}
		else
			bms_free(implied);
		stored = palloc0(sizeof(*stored));
		if (sift_preagg_stored_open(stored, heap, base, oid, m->spec->fact_quals, group_leaf))
		{
			m->stored = lappend(m->stored, stored);
			m->stored_granules |= stored->granularity == SIFT_PREAGG_GRANULE;
		}
		else
			pfree(stored);
	}
	sift_agg_map_sort_stored(m, heap, base);
}

static bool
bind_payload(SiftAggMapPreagg *m, const SiftF2GranOffer *o, SiftPreaggStored *stored, int stored_idx,
			 const SiftDerivedRecord *record, bool *schema_incompat)
{
	const uint64 gen = record ? record->link.derived_gen : 0;
	const uint64 dict_gen = record && !(record->link.flags & SIFT_DERIVED_BASE_DICT_REF) ? gen : 0;
	MapBind *pb = &m->pb;
	SiftF2GranOffer dict = *o;
	Relation rel = stored != NULL ? stored->index : o->rel;
	MapStoredPartCache *ce = (stored != NULL && record != NULL && gen != 0)
		? sift_agg_map_part_cache_at(m, stored, stored_idx) : NULL;
	MemoryContext pay_cx = ce != NULL ? ce->cx : m->payload_cx;
	MemoryContext bind_cx = ce != NULL ? ce->cx : m->bcx;
	const SiftPart *part;
	const SiftPreaggPart *pp;
	MemoryContext old;

	if (schema_incompat != NULL)
		*schema_incompat = false;
	if (ce != NULL && ce->derived_gen == gen)
	{
		*pb = ce->pb;
		m->bound_record = ce->rec;
		pb->record = &m->bound_record;
		m->bound = true;
		m->cur_cache = ce;
		return ce->usable;
	}
	if (ce == NULL && m->bound && (pb->record ? pb->record->link.derived_gen : 0) == gen && pb->stored == stored)
	{
		m->cur_cache = NULL;
		return pb->usable;
	}
	m->cur_cache = ce;
	record = sift_preagg_bind_record(&m->bound_record, record);
	if (ce != NULL && ce->part != NULL && ce->part_gen_cached == gen)
	{
		old = MemoryContextSwitchTo(pay_cx);
		part = ce->part;
	}
	else
	{
		MemoryContextReset(pay_cx);
		if (ce != NULL) { ce->part = NULL; ce->counts = NULL; ce->part_gen_cached = 0; }
		old = MemoryContextSwitchTo(pay_cx);
		part = record != NULL ? sift_part_open_desc(rel, &record->part, sift_derived_part_id(rel)) : o->part;
	}
	pp = (record == NULL || sift_preagg_record_covers_offer(stored, record, o)) ? sift_preagg_part_open(rel, part) : NULL;
	if (dict_gen != 0) { dict.rel = rel; dict.part = part; dict.desc = &record->part; }
	MemoryContextSwitchTo(old);
	if (ce != NULL || !m->bound || pb->stored != stored || m->dict_gen != dict_gen ||
		!sift_preagg_bind_same_layout(&m->layout, pp))
	{
		int n_nf_preds = 0;
		bool schema_ok;

		if (ce == NULL)
		{
			MemoryContextReset(m->bcx);
			m->match_rows = NULL;
			m->match_cap = 0;
		}
		if (!m->part_exc_loaded)
		{
			uint64		len;
			MemoryContext exc_old = MemoryContextSwitchTo(m->pcx);

			m->part_preds.exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
			m->part_preds.nexc = m->part_preds.exc != NULL ? (int) (len / sizeof(*m->part_preds.exc)) : 0;
			m->part_exc_loaded = true;
			MemoryContextSwitchTo(exc_old);
		}
		old = MemoryContextSwitchTo(bind_cx);
		*pb = (MapBind) {.stored = stored,.stored_idx = stored_idx,.key_dim = -1,.pbind = m->part_preds};
		pb->dist_zones = palloc0(m->spec->naggs * sizeof(SiftZone *));
		pb->dist_zones_done = palloc0(m->spec->naggs * sizeof(bool));
		sift_agg_preagg_pred_bind_alloc(&pb->pbind, m->u->ps.npred, true);
		sift_agg_map_dim_part_init(m, &pb->db);
		for (int k = 0; k < m->u->ps.npred; k++)
			if (m->u->ps.pred[k].op == SIFT_COLOP_ISNULL || m->u->ps.pred[k].op == SIFT_COLOP_NOTNULL)
				n_nf_preds++;
		schema_ok = bind_cubes(m, o, pp, stored, &dict, n_nf_preds, bind_cx);
		if (schema_incompat != NULL && pp != NULL && pp->hdr.ncubes > 0 && !pb->usable && !schema_ok &&
			o->gd != NULL && o->phys == NULL)
		{
			bool		all_leaves = true;

			for (int i = 0; i < m->dim_ctx.nreq && all_leaves; i++)
				if (sift_f2_offer_leaf(o, m->dim_ctx.req[i].raw_leaf) < 0)
					all_leaves = false;
			for (int c = 0; c < m->u->nel && all_leaves; c++)
				if (((m->dims >> c) & 1) && sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]) < 0)
					all_leaves = false;
			if (all_leaves)
				*schema_incompat = true;
		}
		if (ce == NULL)
		{
			if (pb->usable || (schema_incompat != NULL && *schema_incompat))
				sift_preagg_bind_save_layout(&m->layout, pp);
			else
				m->layout.ncubes = 0;
			m->dict_gen = dict_gen;
		}
		MemoryContextSwitchTo(old);
	}
	pb->pp = pp;
	pb->record = record;
	m->bound = true;
	if (ce != NULL)
		ce->derived_gen = gen, ce->rec = *record, ce->pb = *pb, ce->usable = pb->usable;
	return pb->usable;
}

static void
mark_stored_part_rejected(SiftAggMapPreagg *m, const SiftPreaggStored *stored)
{
	int			idx = 0;

	foreach_ptr(SiftPreaggStored, s, m->stored)
	{
		if (s == stored)
		{
			if (idx < 64)
				m->part_rejected_mask |= UINT64CONST(1) << idx;
			return;
		}
		idx++;
	}
}

static bool
has_viable_stored(const SiftAggMapPreagg *m, uint64 rej_mask)
{
	int			idx = 0;

	foreach_ptr(SiftPreaggStored, s, m->stored)
	{
		if (!s->rejected && (idx >= 64 || !((rej_mask >> idx) & 1)))
			return true;
		idx++;
	}
	return false;
}

static bool
bind_payload_cb(SiftAggMapPreagg *m, const SiftF2GranOffer *o, SiftPreaggStored *stored, int stored_idx,
				const SiftDerivedRecord *rec, bool *incompat)
{
	const SiftPreaggCubeDesc *cd;
	bool		pruned = false;

	if (!bind_payload(m, o, stored, stored_idx, rec, incompat))
		return false;
	cd = &m->pb.pp->cube[m->pb.cube];
	if (!sift_agg_preagg_preds_pass_dims(o, m->bcx, m->u->ps.pred, m->u->ps.npred, m->psets,
										 m->pb.eb.pred_dim, cd, &m->pb.pbind))
	{
		if (sift_agg_preagg_preds_unusable_in_part(o, m->bcx, m->u->ps.pred, m->u->ps.npred,
												   m->psets, m->pb.eb.pred_dim, cd, &m->pb.pbind))
			mark_stored_part_rejected(m, stored);
		return false;
	}
	if (!sift_agg_preagg_elem_cal_ok(o, m->bcx, m->month_leaf, &m->pb.pbind, &m->pb.eb, NULL, NULL))
		return false;
	if (!sift_agg_map_dim_gran_ok(m, o, &pruned))
	{
		for (int i = 0; i < m->dim_ctx.nreq; i++)
			if (m->pb.db.req[i].dim < 0 &&
				!sift_agg_preagg_zone_const_part_ok(o, m->dim_ctx.req[i].raw_leaf, m->pb.db.req[i].phys_leaf))
			{
				mark_stored_part_rejected(m, stored);
				break;
			}
		return false;
	}
	if (!pruned && m->range_dim >= 0 && o->gd != NULL &&
		(m->pb.eb.range_month_dim < 0 || !sift_agg_preagg_date_day_dim(cd->dim_kind[m->pb.eb.range_month_dim])))
	{
		uint32		nmatch = 0;

		if (!sift_agg_preagg_range_match_month(o, m->bcx, m->u->pipe->dim[m->range_dim], m->range_leaf, cd,
											   m->pb.eb.range_month_dim, &m->pb.pbind, m->has_count_rows,
											   m->has_count_rows ? m->dist_rpay : m->rpay, m->spec->nkeys,
											   NULL, &m->match_rows, &m->match_cap, &nmatch))
			return false;
	}
	m->preds_checked = true;
	return true;
}

static bool
inline_may_have_elem_cubes(const SiftF2GranOffer *o)
{
	if (o->gd == NULL || !(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) ||
		!(o->gd->flags & SIFT_GDESC_HAS_PREAGG))
		return false;
	if (o->rel->rd_rel->relkind == RELKIND_INDEX && sift_f2_rel(o->rel)->spec.preagg_decl == NULL)
		return false;
	return true;
}

bool
sift_agg_map_bind_granule(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
						  MapPreaggTryFn try_fn, const char **miss_reason, bool *miss_fixable)
{
	const bool	whole_part = o->gd == NULL;
	const bool	inline_ok = !whole_part && inline_may_have_elem_cubes(o);

	m->preds_checked = false;
	if (!m->part_bound || m->part_gen != o->desc->part_gen)
		sift_agg_map_bind_part(m, o);
	if (o->phys == NULL && !whole_part && m->lazy_stored != NIL)
		materialize_lazy_stored(m, o);
	if (m->stored == NIL && !inline_ok)
		return (m->pb.usable = false);
	if (o->phys == NULL && m->stored != NIL)
	{
		const uint64 prev_mask = m->stored_rejected_mask | m->part_rejected_mask;
		const bool	fast_tried = m->bound && m->pb.usable && m->pb.stored != NULL &&
			!m->pb.stored->rejected && sift_agg_map_stored_plan_preds_ok(m, o, m->pb.stored);
		SiftPreaggStored *const fast_stored = fast_tried ? m->pb.stored : NULL;
		const int	fast_idx = fast_tried ? m->pb.stored_idx : -1;
		int			idx = 0;

		if (fast_tried)
		{
			const SiftDerivedRecord *rec = sift_preagg_stored_elem_record(fast_stored, o);
			MapStoredPartCache *ce = rec != NULL ? sift_agg_map_part_cache_at(m, fast_stored, fast_idx) : NULL;

			if (rec != NULL && (sift_agg_map_budget_rec_rejects(m, ce, o, rec) ||
								sift_agg_map_preopen_budget_rejects(m, o, fast_stored, ce, rec)))
				*miss_reason = "cube_cost_exceeds_raw", *miss_fixable = false;
			else if (rec != NULL && bind_payload_cb(m, o, fast_stored, fast_idx, rec, NULL) &&
					 try_fn(m, o, miss_reason, miss_fixable))
				return true;
		}
		SIFT_LINEAR_WALK(stored_w, list_length(m->stored));
		foreach_ptr(SiftPreaggStored, stored, m->stored)
		{
			const SiftDerivedRecord *rec;
			MapStoredPartCache *ce;
			bool		incompat = false;
			const int	cur_idx = idx++;
			const bool	skip = stored->rejected || (cur_idx < 64 && ((prev_mask >> cur_idx) & 1)) ||
				(fast_tried && stored == fast_stored);

			SIFT_WALK_STEP(stored_w);
			if (skip || !sift_agg_map_stored_plan_preds_ok(m, o, stored))
				continue;
			if (sift_agg_map_budget_dominated(m, stored))
			{ *miss_reason = "cube_cost_exceeds_raw"; *miss_fixable = false; continue; }
			rec = sift_preagg_stored_elem_record(stored, o);
			if (rec == NULL)
				continue;
			ce = sift_agg_map_part_cache_at(m, stored, cur_idx);
			if (sift_agg_map_budget_rec_rejects(m, ce, o, rec) ||
				sift_agg_map_preopen_budget_rejects(m, o, stored, ce, rec))
			{ *miss_reason = "cube_cost_exceeds_raw"; *miss_fixable = false; continue; }
			if (bind_payload_cb(m, o, stored, cur_idx, rec, &incompat))
			{
				if (try_fn(m, o, miss_reason, miss_fixable)) return true;
				continue;
			}
			if (incompat)
			{
				stored->rejected = true;
				if (cur_idx < 64) m->stored_rejected_mask |= UINT64CONST(1) << cur_idx;
			}
		}
	}
	if (!inline_ok)
	{
		if (m->pb.stored == NULL) m->pb.usable = false;
		if (!whole_part && o->phys == NULL && m->lazy_stored == NIL)
		{
			if (!has_viable_stored(m, m->stored_rejected_mask)) m->permanent_no_cube = true;
			else if (!has_viable_stored(m, m->stored_rejected_mask | m->part_rejected_mask)) m->part_no_cube = true;
		}
		return false;
	}
	if (!m->emb_checked)
	{
		bool		emb_incompat = false;
		const bool	no_emb = o->desc->level > 0 ||
			(o->rel->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(o->rel)->spec.preagg);

		if (bind_payload(m, o, NULL, -1, NULL, &emb_incompat))
			return try_fn(m, o, miss_reason, miss_fixable);
		if (emb_incompat || (m->pb.pp == NULL && no_emb))
		{
			m->emb_checked = true; m->emb_unusable = true;
			if (o->gd != NULL && o->phys == NULL && m->lazy_stored == NIL)
			{
				if (!has_viable_stored(m, m->stored_rejected_mask)) m->permanent_no_cube = true;
				else if (!has_viable_stored(m, m->stored_rejected_mask | m->part_rejected_mask)) m->part_no_cube = true;
			}
		}
		return false;
	}
	if (m->emb_unusable)
		return false;
	return bind_payload(m, o, NULL, -1, NULL, NULL) && try_fn(m, o, miss_reason, miss_fixable);
}
