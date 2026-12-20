#include "postgres.h"

#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/settings.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/jsonb.h"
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

/* Element slot of a SAGG_SRC_ELEM or mapped SIFT_AGG_JOINED_DIM argument, -1: none */
static int
list_lookup_elem_slot(const SiftTwoExtPlan *ext, const SiftAggCol *arg)
{
	if (arg->derive != 0)
		return -1;
	if (arg->src == SAGG_SRC_ELEM)
		return arg->slot;
	if (ext != NULL && arg->src == SAGG_SRC_DIM && arg->dim == SIFT_AGG_JOINED_DIM &&
		arg->slot >= 0 && arg->slot < ext->njexpr && ext->jexpr_elem_slot != NULL)
		return ext->jexpr_elem_slot[arg->slot];
	return -1;
}

/* The dimension of the cube that element column c is (in a part of a sift_table, the column the store maps its leaf to), -1: none */
static int
col_dim(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const MapBind *pb, int c)
{
	return sift_agg_preagg_find_dim(cd, sift_derived_list_elem_leaf(m->u, m->list_ext, o, pb->derived, c));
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
		const int	c = a->kind == SAGG_COUNT ? list_lookup_elem_slot(m->list_ext, &a->arg) : -1;
		const int	d = c >= 0 ? col_dim(m, o, cd, pb, c) : -1;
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
	pb->enum_direct = pb->enum_where = pb->enum_nn = false;
	pb->enum_group_col = -1;
	pb->enum_dict = NULL;
	pb->enum_where_hash = 0;
	pb->is_per_fact = !is_map && (cd->flags & SIFT_PCUBE_PER_FACT);
	for (int c = 0; c < SIFT_AGG_XELEM_COLS; c++)
		pb->cdim[c] = -1;
	if ((cd->flags & SIFT_PCUBE_KIND) != kind || (is_map && cd->ndims < 1))
		return false;
	for (int c = 0; c < m->u->nel; c++)
		if ((m->dims >> c) & 1)
		{
			const SiftPreaggDimKind want = m->ev[c].type == SVEC_STRVIEW ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;

			if ((pb->cdim[c] = col_dim(m, o, cd, pb, c)) < 0 && ((m->fonly >> c) & 1))
				continue;
			if (pb->cdim[c] < 0 && m->spec->nfilters > 0 && sift_agg_map_enum_filters_bind(m, o, cd, pb))
				continue;
			if (pb->cdim[c] < 0 && m->eev != NULL && m->spec->nfilters == 0 &&
				sift_agg_map_enum_where_bind(m, o, cd, pb, c))
				continue;
			if (pb->cdim[c] < 0 && m->eev == NULL && m->spec->nfilters == 0 &&
				sift_agg_map_enum_group_bind(m, o, cd, pb, c))
				continue;
			if (pb->cdim[c] < 0 && m->eev != NULL && cd->bin_meas != 0 &&
				cd->meas_leaf[cd->bin_meas - 1] == sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]) &&
				((sift_agg_elem_eval_cols(m->eev) >> c) & 1))
				continue;
			if (pb->cdim[c] < 0 || cd->dim_kind[pb->cdim[c]] != want || (m->ev[c].type != SVEC_STRVIEW && m->ev[c].type != SVEC_I64))
				return false;
			bound_mask |= UINT32_C(1) << pb->cdim[c];
		}
	if (is_map)
	{
		pb->key_dim = col_dim(m, o, cd, pb, 0);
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

static bool
bin_pred_mask_cb(const SiftPred *p, const void *ctx, uint8 *mask_out)
{
	return bin_pred_mask((const SiftPreaggCubeDesc *) ctx, p, mask_out);
}

/* The element column bind_dims left to the bins, when the cube counts its values in bins that the FILTER/WHERE clauses and the aggregates that read it can be answered from */
static bool
bind_bins(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	uint64		read;
	uint8		clause_mask[64];
	uint8		where_mask = 0x3F;
	bool		pure_bin = false;
	bool		has_where = false;

	pb->bcol = -1;
	pb->bin_direct = false;
	pb->where_bin_mask = 0x3F;
	pb->bin_mask = NULL;
	if (pb->enum_direct)
		return true;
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
	if (m->eev != NULL && ((sift_agg_elem_eval_cols(m->eev) >> pb->bcol) & 1))
	{
		if (!sift_agg_elem_eval_where_mask(m->eev, pb->bcol, bin_pred_mask_cb, cd, &where_mask))
			return false;
		for (int j = 0; j < m->spec->naggs; j++)
		{
			const SiftAggKind k = m->spec->agg[j].kind;

			if (k != SAGG_COUNT_STAR && k != SAGG_COUNT_ROWS && k != SAGG_GROUPING &&
				!(k == SAGG_COUNT && pb->meas[j] < MAP_ROWS_ONLY) && pb->meas[j] != MAP_BIN_COUNT)
				return false;
		}
		has_where = true;
	}
	if (!bin_filters(m, cd, pb->bcol, &read, clause_mask, &pure_bin) || !bin_aggs(m, cd, read, pb->meas))
		return false;
	if (has_where && m->spec->nfilters > 0 && !pure_bin)
		return false;
	if (pure_bin || has_where)
	{
		pb->bin_direct = true;
		pb->where_bin_mask = where_mask;
		pb->bin_mask = palloc(Max(m->spec->naggs, 1));
		for (int j = 0; j < m->spec->naggs; j++)
		{
			const SiftAggCall *a = &m->spec->agg[j];
			uint8		mask = (a->fclause > 0 ? clause_mask[a->fclause - 1] : 0x3F) & where_mask;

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
		   SiftDerivedListPart *derived, SiftPreaggStored *stored, const SiftF2GranOffer *dict,
		   int n_nf_preds, MemoryContext bind_cx)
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
		MapBind		try = {.key_dim = -1,.pp = cubes,.derived = derived,.cube = k,.stored = stored,.stored_idx = pb->stored_idx,
			.dist_zones = pb->dist_zones,.dist_zones_done = pb->dist_zones_done,
			.pbind = {.implied = implied,.nf_dim = -1,.nf_want = 2,.pred_zones = pb->pbind.pred_zones,.pred_zones_done = pb->pbind.pred_zones_done,
				.exc = pb->pbind.exc,.nexc = pb->pbind.nexc},
			.eb = eb,.db = pb->db};
		int			nf_covered = 0,
					fb = 0;
		double		base_cost;

		try.meas = palloc(Max(m->spec->naggs, 1) * sizeof(int));
		try.dist_mode = palloc(Max(m->spec->naggs, 1));
		try.dist = palloc(Max(m->spec->naggs, 1) * sizeof(int));
		try.dist_str = palloc(Max(m->spec->naggs, 1) * sizeof(bool));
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
				if (sift_agg_preagg_dim_dicts(dict, cd, try.dict, derived) &&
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

void
sift_agg_map_materialize_lazy_stored(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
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
	const int	group_leaf = m->u->x->elem.group_leaf;
	const SiftColSchema *schema = m->u->table ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema;
	List	   *oids = sift_preagg_stored_candidates(heap, sift_agg_map_preagg_preferred(m->spec),
													 m->spec->derived_list_veto);

	SIFT_LINEAR_WALK(oid_w, list_length(oids));
	foreach_oid(oid, oids)
	{
		int			cand_group_leaf = -1;
		SiftPreaggGranularity gran = SIFT_PREAGG_PART;
		SiftPreaggBindLayout layout = {0};
		Bitmapset  *implied = NULL;
		SiftPreaggStored *stored;

		SIFT_WALK_STEP(oid_w);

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
	list_free(oids);
	sift_agg_map_sort_stored(m, heap, base);
}

bool
sift_agg_map_list_lookup_init(UnRun *u, const SiftAggSpec *spec, const SiftAggElemEval *eev,
							  uint64 *dims_out, SiftTwoExtPlan *ext_out)
{
	const SiftAggExt *x = spec != NULL ? spec->ext : NULL;
	SiftTwoExtPlan ext = {0};
	uint32		lookup_dims = 0;
	uint32		key_lookup_dims = 0;
	int			dead_left = -1;
	int			mapped_rcol = -1;
	int			rdim;
	uint64		dims = eev != NULL ? sift_agg_elem_eval_cols(eev) : 0;
	bool		has_month = false;

	if (spec == NULL || x == NULL || !x->unnest || x->elem.group_leaf < 0 || x->elem.image != 0 ||
		!OidIsValid(spec->derived_list_preagg) || u->star == NULL || !sift_agg_preagg_fn_ok(x->elem.fn))
		return false;
	if (spec->nbins > 1 || spec->text_queries != NIL || spec->jsonqual != NIL ||
		spec->genref != NIL || spec->constant_groups || spec->lock_k != 0 || spec->rows ||
		spec->affine || spec->tid_range || spec->indexqual != NIL ||
		(spec->naggs == 0 && spec->nkeys == 0) ||
		x->ntests != 0 || x->elem.left || x->elem.semi ||
		sift_agg_elem_null_cast_raises(&x->elem, 1) ||
		(spec->vqual != NIL && !sift_agg_cells_vqual_ok(spec, sift_agg_cells_range_dim(x))) ||
		sift_agg_cells_may_raise(spec))
		return false;
	for (int c = 0; c < x->elem.ncols; c++)
		if (x->elem.col_leaf[c] == SIFT_AGG_ORD_LEAF || x->elem.col_kind[c] || sift_agg_elem_int_bits(&x->elem, c) > 0)
			return false;
	ext.dead_left_dim = -1;
	ext.mapping_entity_dim = -1;
	ext.mapped_raw_leaf = -1;
	ext.njexpr = list_length(x->jexpr);
	if (ext.njexpr > SIFT_AGG_MAX_KEYS)
		return false;
	if (!sift_agg_two_filter_dims_ok(spec, -1, &ext, &lookup_dims, &dead_left, &mapped_rcol) ||
		dead_left < 0 || mapped_rcol < 0)
		return false;
	ext.lookup_dims = lookup_dims;
	ext.mapped_raw_leaf = x->rcol[mapped_rcol].jleaf - 1;
	if (ext.mapped_raw_leaf < 0)
		return false;
	if (ext.njexpr > 0)
	{
		ext.jexpr_elem_slot = palloc_array(int8, ext.njexpr);
		memset(ext.jexpr_elem_slot, -1, ext.njexpr * sizeof(*ext.jexpr_elem_slot));
		foreach_ptr(Expr, je, x->jexpr)
		{
			int			eslot = -1;

			if (sift_agg_two_dead_jexpr_elem(x, mapped_rcol, (const Node *) je, &eslot))
			{
				ext.jexpr_elem_slot[foreach_current_index(je)] = (int8) eslot;
				dims |= UINT64CONST(1) << eslot;
			}
		}
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		const int	eslot = a->kind == SAGG_COUNT ? list_lookup_elem_slot(&ext, &a->arg) : -1;

		if (a->nxcols == 0 && eslot >= 0 && a->arg.src == SAGG_SRC_DIM)
		{
			dims |= UINT64CONST(1) << eslot;
			continue;
		}
		if (!sift_agg_cells_agg_ok(spec, a, true))
			return false;
	}
	dims |= ext.mapped_notnull_elem_mask | ext.mapped_null_elem_mask | ext.mapped_elem_where_cols;
	rdim = sift_agg_cells_range_dim(x);
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (rdim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == rdim &&
			k->scale == 0 && sift_agg_type_native(k->typid) && !sift_agg_key_generic(spec, k) &&
			sift_agg_key_bin(spec, i) == NULL)
			continue;
		if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM &&
			sift_agg_key_bin(spec, i) == NULL)
		{
			if (k->slot < 0 || k->slot >= ext.njexpr || ext.jexpr_elem_slot == NULL ||
				ext.jexpr_elem_slot[k->slot] < 0)
				return false;
			continue;
		}
		if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim >= 0 && k->dim < x->ndims &&
			((lookup_dims >> k->dim) & 1) && (k->scale == 0 || k->scale == SIFT_AGG_SCALE_DATUM) &&
			sift_agg_key_bin(spec, i) == NULL)
		{
			key_lookup_dims |= UINT32_C(1) << k->dim;
			continue;
		}
		if (sift_agg_cells_month_key_ok(spec, i))
		{
			if (has_month)
				return false;
			has_month = true;
			continue;
		}
		if (k->derive == 0 && k->src == SAGG_SRC_ATTR && !k->jtype && !k->jmember && !k->jint &&
			k->scale == 0 && sift_agg_key_bin(spec, i) == NULL)
			continue;
		if (k->derive == 0 && k->src == SAGG_SRC_ELEM)
		{
			dims |= UINT64CONST(1) << k->slot;
			continue;
		}
		return false;
	}
	ext.dead_lookup.raw_elem_cols |= sift_agg_raw_elem_cols(spec, eev);
	if (spec->nbins > 0 && !has_month)
		return false;
	dims |= sift_agg_elem_filter_only(spec, eev);
	sift_agg_two_classify_mapping_dim(&ext, key_lookup_dims);
	ext.dead_lookup.dim_states = sift_agg_star_dim_states(u->star);
	{
		const SiftAggScanSrc fact = sift_agg_scan_src_make(spec, u->vet.heap, u->table ? NULL : u->host,
														   sift_store_ops_require(RelationGetRelid(u->host), u->table));

		sift_two_bind_dead_lookup_plan(&x->dim[dead_left],
									   sift_agg_star_dim_ps(u->star, dead_left),
									   &fact, &ext.dead_lookup, CurrentMemoryContext);
	}
	if (!OidIsValid(ext.dead_lookup.plan.lookup_relid))
		return false;
	*dims_out = dims;
	*ext_out = ext;
	return true;
}

/* Unlock and close the derived list the cache opened in its context, before that context is reset */
void
sift_agg_map_part_cache_drop_derived(MapStoredPartCache *ce)
{
	if (ce->derived == NULL)
		return;
	sift_derived_list_unlock(ce->derived);
	sift_derived_list_close(ce->derived);
	ce->derived = NULL;
}

bool
sift_agg_map_bind_payload(SiftAggMapPreagg *m, const SiftF2GranOffer *o, SiftPreaggStored *stored, int stored_idx,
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
	SiftDerivedListPart *derived = NULL;
	const SiftPreaggPart *pp = NULL;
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
		sift_agg_map_part_cache_drop_derived(ce);
	}
	else
	{
		if (ce != NULL)
			sift_agg_map_part_cache_drop_derived(ce);
		else if (m->cur_derived != NULL)
		{
			sift_derived_list_unlock(m->cur_derived);
			sift_derived_list_close(m->cur_derived);
			m->cur_derived = NULL;
		}
		MemoryContextReset(pay_cx);
		if (ce != NULL) { ce->part = NULL; ce->counts = NULL; ce->part_gen_cached = 0; }
		old = MemoryContextSwitchTo(pay_cx);
		part = record != NULL ? sift_part_open_desc(rel, &record->part, sift_derived_part_id(rel)) : o->part;
	}
	if (m->list_ext != NULL)
	{
		derived = sift_derived_list_bind_part(&m->list_bind, o, rel, part, stored, record);
		if (derived != NULL)
			pp = derived->preagg;
	}
	else if (record == NULL || sift_preagg_record_covers_offer(stored, record, o))
		pp = sift_preagg_record_open(stored, rel, part, record, o);
	if (dict_gen != 0) { dict.rel = rel; dict.part = part; dict.desc = &record->part; }
	MemoryContextSwitchTo(old);
	if (ce != NULL || !m->bound || pb->stored != stored || m->dict_gen != dict_gen ||
		m->layout_mapped != (derived != NULL) ||
		(derived != NULL && memcmp(m->layout_outputs, derived->hdr.out_attnum, sizeof(m->layout_outputs)) != 0) ||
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
		pb->dist_zones = palloc0(Max(m->spec->naggs, 1) * sizeof(SiftZone *));
		pb->dist_zones_done = palloc0(Max(m->spec->naggs, 1) * sizeof(bool));
		sift_agg_preagg_pred_bind_alloc(&pb->pbind, m->u->ps.npred, true);
		sift_agg_map_dim_part_init(m, &pb->db);
		for (int k = 0; k < m->u->ps.npred; k++)
			if (m->u->ps.pred[k].op == SIFT_COLOP_ISNULL || m->u->ps.pred[k].op == SIFT_COLOP_NOTNULL)
				n_nf_preds++;
		schema_ok = bind_cubes(m, o, pp, derived, stored, &dict, n_nf_preds, bind_cx);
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
			m->layout_mapped = derived != NULL;
			if (derived != NULL)
				memcpy(m->layout_outputs, derived->hdr.out_attnum, sizeof(m->layout_outputs));
		}
		MemoryContextSwitchTo(old);
	}
	else if (derived != NULL && pb->usable)
		sift_agg_preagg_rebind_list_dicts(&pp->cube[pb->cube], pb->dict, derived);
	if (!pb->usable && derived != NULL)
	{
		sift_derived_list_unlock(derived);
		sift_derived_list_close(derived);
		derived = NULL;
		pp = NULL;
	}
	pb->pp = pp;
	pb->derived = derived;
	pb->record = record;
	m->bound = true;
	if (ce != NULL)
	{
		ce->derived_gen = gen;
		ce->rec = *record;
		ce->pb = *pb;
		ce->usable = pb->usable;
		ce->derived = derived;
	}
	else
		m->cur_derived = derived;
	return pb->usable;
}
