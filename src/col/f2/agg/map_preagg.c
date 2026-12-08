/*
 * col/f2/agg/map_preagg.c - Sift Aggregate answering granules of a map or an array from the cubes of its elements (col/f2/agg/map_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the aggregates of one statement or the keys of one granule, not the rows of the table */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/stats.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/preagg/delta.h"
#include "core/cmp.h"
#include "core/popcount.h"

static void
note_miss(SiftAggMapPreagg *m, Relation rel, const char *slug, bool fixable)
{
	if (!OidIsValid(m->relid) && rel != NULL)
		m->relid = RelationGetRelid(rel);
	for (int i = 0; i < m->nmisses; i++)
		if (m->misses[i].fixable == fixable && strcmp(m->misses[i].slug, slug) == 0)
		{
			m->misses[i].units++;
			return;
		}
	if (m->nmisses < lengthof(m->misses))
		m->misses[m->nmisses++] = (typeof(m->misses[0])) {slug, fixable, 1};
}

static bool
in_dim_keys(const SiftColPred *in, const SiftStarDim *dim)
{
	const SiftStarPush push = sift_star_push(dim, 0);

	if (push.kind != SSP_EXACT || push.nkeys == 0 || in->nvals == 0)
		return false;
	for (int i = 0; i < in->nvals; i++)
		if (!sift_set_meets_i64(push.keys, push.nkeys, in->vals[i].v.i, in->vals[i].v.i))
			return false;
	return true;
}

static bool
dim_keys_pulled(const UnRun *u, int d)
{
	const SiftAggPipe *p = u->pipe;
	const SiftStarDim *dim = p->dim[d];
	const int	slot = p->fslot[d][0];

	if (dim == NULL || p->found[d] != NULL || p->nparts[d] > 1 || dim->shape.nkeys != 1 || dim->shape.kcls[0] != SSC_INT ||
		slot < 0 || slot >= u->ncols || u->cols[slot].mask > 0 || u->cols[slot].member || u->cols[slot].json || u->cols[slot].month)
		return false;
	if (dim->shape.mode == SAGG_J_RANGE_SMALL && !dim->shape.on)
		return true;
	if (!(dim->unique_keys || dim->shape.mode == SAGG_J_SEMI_EQUI))
		return false;
	for (int k = 0; k < u->ps.npred; k++)
		if (u->ps.pred[k].col == u->cols[slot].leaf && u->ps.pred[k].op == SIFT_COLOP_IN && in_dim_keys(&u->ps.pred[k], dim))
			return true;
	return false;
}

bool
sift_agg_unnest_joins_once(const UnRun *u)
{
	if (u->x->ndims > 0 && !u->where_preds)
		return false;
	for (int d = 0; d < u->x->ndims; d++)
		if (!dim_keys_pulled(u, d))
			return false;
	return true;
}

SiftAggMapPreagg *
sift_agg_map_preagg_begin(UnRun *u)
{
	const SiftAggSpec *spec = u->spec;
	SiftAggMapPreagg *m;
	const int	nn_col = sift_agg_map_notnull_col(spec);
	SiftAggElemEval *eev = nn_col < 0 ? u->eev : NULL;
	uint64		dims;
	uint32		common_mask = ~UINT32_C(0);

	if (u->x->elem.group_leaf < 0 || u->x->elem.image != 0 || u->pipe->sink != NULL || u->pipe->rows != NULL ||
		!sift_agg_elem_cells_ok_f2(spec, eev, &dims, true, true) || !sift_agg_preagg_fn_ok(u->x->elem.fn) ||
		(u->x->where != NIL && !u->where_preds))
		return NULL;
	for (int s = 0; s < spec->nsets; s++)
		common_mask &= spec->set_mask[s];
	m = palloc0(sizeof(SiftAggMapPreagg));
	*m = (SiftAggMapPreagg) {.u = u,.spec = spec,.dims = dims,.fonly = sift_agg_elem_filter_only(spec, eev),.eev = eev,.nn_col = nn_col,
		.range_dim = -1,.range_leaf = -1,.month_key_idx = -1,.month_leaf = -1};
	for (int j = 0; j < spec->naggs; j++)
		m->has_count_rows |= spec->agg[j].kind == SAGG_COUNT_ROWS;
	for (int d = 0; d < u->x->ndims; d++)
		if (u->x->dim[d].mode == SAGG_J_RANGE_SMALL)
		{
			m->range_dim = d;
			m->range_leaf = u->cols[u->pipe->fslot[d][0]].leaf;
			break;
		}
	for (int i = 0; i < spec->nkeys; i++)
	{
		m->rpay[i] = (m->range_dim >= 0 && spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_DIM && spec->key[i].dim == m->range_dim) ? spec->key[i].slot : -1;
		m->dist_rpay[i] = (spec->nsets == 0 || ((common_mask >> i) & 1)) ? m->rpay[i] : -1;
		if (m->rpay[i] >= 0 && m->has_count_rows && sift_agg_key_generic(spec, &spec->key[i]))
		{
			pfree(m);
			return NULL;
		}
	}
	if (!sift_agg_map_dim_init(m))
	{
		sift_agg_map_dim_close(m);
		pfree(m);
		return NULL;
	}
	m->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
	m->argvec = palloc0(Max(sift_agg_spec_nvec(spec), 1) * sizeof(SiftVec *));
	if (m->range_dim >= 0)
	{
		const SiftStarDim *dim = u->pipe->dim[m->range_dim];

		for (int i = 0; i < spec->nkeys; i++)
			if (m->rpay[i] >= 0)
			{
				const SiftVecType vt = sift_agg_preagg_star_vec_type(dim, m->rpay[i]);

				m->rvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
				m->rvec[i] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
					.valid = m->rvalid[i],.dense = true,.type = vt};
			}
	}
	if (u->ps.npred > 0)
		m->psets = sift_f2_pred_sets_new(CurrentMemoryContext, u->ps.npred);
	for (int c = 0; c < u->nel; c++)
		m->ev[c] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),.dense = true,.type = u->st[0].etype[c]};
	m->dv = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.all_valid = true,.dense = true};
	m->acc = palloc(SIFT_VEC_LEN * spec->naggs * sizeof(AggAcc));
	m->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg part");
	m->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg granule");
	return m;
}

void
sift_agg_map_preagg_end(SiftAggMapPreagg *m)
{
	int64		total_miss = 0;

	for (int i = 0; i < m->nmisses; i++)
	{
		sift_stats_rollup_miss(m->relid, m->misses[i].slug, m->misses[i].fixable, 1, m->misses[i].units);
		total_miss += m->misses[i].units;
	}
	if (total_miss > 0)
		sift_stat_add(SIFT_STAT_UNITS_NO_ROLLUP, total_miss);
	sift_agg_map_dim_close(m);
	MemoryContextDelete(m->pcx);
	MemoryContextDelete(m->gcx);
}

/* ---- the cube of a part ---- */

/* The dimension of the cube that element column c is (in a part of a sift_table, the column the store maps its leaf to), -1: none */
static int
col_dim(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int c)
{
	return sift_agg_preagg_find_dim(cd, sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]));
}

/* Where each aggregate is in the cube; false when one reads what the cube does not keep */
static bool
bind_aggs(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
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
			if (!sift_agg_preagg_bind_dist_attr(o, cd, raw_leaf, leaf, is_str, col_zone_ok, true,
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
			else if ((cd->dim_kind[d] == SIFT_PDIM_INT64 || cd->dim_kind[d] == SIFT_PDIM_MONTH || cd->dim_kind[d] == SIFT_PDIM_DICT32) &&
					 (((is_map || pb->is_per_fact) && sift_agg_preagg_row_dim_leaf(o, cd->dim_leaf[d])) ||
					  (!is_map && !m->has_count_rows && !sift_agg_preagg_row_dim_leaf(o, cd->dim_leaf[d]))))
				continue;
			else
				return false;
		}
	sift_agg_preagg_bind_nullflag_preds(o, cd, m->u->ps.pred, m->u->ps.npred, nf_dim, &pb->pbind, nf_covered);
	return pb->pbind.nf_dim < 0 || pb->pbind.nf_want != 2;
}

/* The bins of the cube tell apart the values a predicate of a FILTER clause tells apart: it compares the bin measure with a cut, or tests it for NULL */
static bool
bin_pred(const SiftPreaggCubeDesc *cd, const SiftPred *p)
{
	const bool	f8 = p->kind == SPK_F64;

	if (p->op == SPO_IS_NULL || p->op == SPO_NOT_NULL)
		return true;
	if (p->op > SPO_GE || f8 != (cd->meas_kind[cd->bin_meas - 1] >= SIFT_PMEAS_F4) || (!f8 && p->kind != SPK_INT))
		return false;
	return f8 ? p->f == cd->bin_cut[0] || p->f == cd->bin_cut[1] : p->i == (int64) cd->bin_cut[0] || p->i == (int64) cd->bin_cut[1];
}

/* Every predicate of the FILTER clauses on element column c is one the bins answer; *read, bit f: clause f reads c */
static bool
bin_filters(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, int c, uint64 *read)
{
	const SiftAggSpec *spec = m->spec;
	SiftClause	cl;

	*read = 0;
	for (int f = 0; f < spec->nfilters; f++)
	{
		const bool	bound = sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &cl);

		SIFT_INVARIANT(bound, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
		for (int p = 0; p < cl.npred; p++)
		{
			const SiftAggCol *col = &spec->fcol[cl.pred[p].vec];

			if (col->src != SAGG_SRC_ELEM || col->derive > 0 || col->slot != c)
				continue;
			if (!bin_pred(cd, &cl.pred[p]))
				return false;
			*read |= UINT64CONST(1) << f;
		}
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

	pb->bcol = -1;
	for (int c = 0; c < m->u->nel; c++)
		if (((m->dims >> c) & 1) && pb->cdim[c] < 0)
		{
			const SiftVecType want = cd->bin_meas != 0 && cd->meas_kind[cd->bin_meas - 1] >= SIFT_PMEAS_F4 ? SVEC_F64 : SVEC_I64;

			if (pb->bcol >= 0 || cd->bin_meas == 0 || cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]) || m->ev[c].type != want)
				return false;
			pb->bcol = c;
		}
	return pb->bcol < 0 || (cuts_apart(cd) && bin_filters(m, cd, pb->bcol, &read) && bin_aggs(m, cd, read, pb->meas));
}

/* The cube of the part that holds the statement with the fewest dimensions (preferring cubes covering IS [NOT] NULL and row predicates) */
static void
bind_part(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
{
	MapBind    *pb = &m->pb;
	const struct SiftStarDim *rdim = m->range_dim >= 0 ? m->u->pipe->dim[m->range_dim] : NULL;
	int			best = INT_MAX,
				n_nf_preds = 0;
	uint64		len;
	MemoryContext old;

	MemoryContextReset(m->pcx);
	m->match_rows = NULL;
	m->match_cap = 0;
	old = MemoryContextSwitchTo(m->pcx);
	*pb = (MapBind) {.gen = o->desc->part_gen,.bound = true,.key_dim = -1,.pbind = {.nf_dim = -1,.nf_want = 2}};
	if (!sift_agg_preagg_map_vqual_bind(&pb->eb, m->spec, o, rdim, m->range_leaf, m->u->ps.npred, m->pcx))
	{
		MemoryContextSwitchTo(old);
		return;
	}
	for (int k = 0; k < m->u->ps.npred; k++)
		if (m->u->ps.pred[k].op == SIFT_COLOP_ISNULL || m->u->ps.pred[k].op == SIFT_COLOP_NOTNULL)
			n_nf_preds++;
	pb->dist_zones = palloc0(m->spec->naggs * sizeof(SiftZone *));
	pb->dist_zones_done = palloc0(m->spec->naggs * sizeof(bool));
	sift_agg_preagg_pred_bind_alloc(&pb->pbind, m->u->ps.npred, true);
	sift_agg_map_dim_part_init(m, &pb->db);
	pb->pp = sift_preagg_part_open(o->rel, o->part);
	pb->pbind.exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
	pb->pbind.nexc = pb->pbind.exc != NULL ? (int) (len / sizeof(*pb->pbind.exc)) : 0;
	for (int k = 0; pb->pp != NULL && k < pb->pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[k];
		MapBind		try = {.gen = pb->gen,.bound = true,.key_dim = -1,.pp = pb->pp,.cube = k,
			.dist_zones = pb->dist_zones,.dist_zones_done = pb->dist_zones_done,
			.pbind = {.nf_dim = -1,.nf_want = 2,.pred_zones = pb->pbind.pred_zones,.pred_zones_done = pb->pbind.pred_zones_done,
				.exc = pb->pbind.exc,.nexc = pb->pbind.nexc},
			.eb = pb->eb,.db = pb->db};
		int			nf_covered = 0,
					dim_score = 0,
					base_score;

		try.meas = palloc(m->spec->naggs * sizeof(int));
		try.dist_mode = palloc(m->spec->naggs);
		try.dist = palloc(m->spec->naggs * sizeof(int));
		try.dist_str = palloc(m->spec->naggs * sizeof(bool));
		sift_agg_preagg_pred_bind_alloc(&try.pbind, m->u->ps.npred, false);
		try.eb.pred_dim = palloc(Max(m->u->ps.npred, 1) * sizeof(int));
		if (!bind_dims(m, o, cd, &try, &nf_covered, &dim_score))
			continue;
		base_score = (n_nf_preds - nf_covered) * 100 + cd->ndims + dim_score;
		sift_agg_preagg_elem_bind_cube(o, cd, m->u->ps.pred, m->u->ps.npred, &try.pbind,
									   m->range_leaf, m->month_leaf, &try.eb, &base_score);
		if (base_score < best && sift_agg_map_bind_notnull(m, o, cd, &try) &&
			bind_aggs(m, o, cd, &try) && bind_bins(m, o, cd, &try) &&
			sift_agg_preagg_dim_dicts(o, cd, try.dict, NULL) &&
			(!m->has_count_rows || m->dim_ctx.kdim >= 0 ||
			 sift_agg_preagg_map_injective(m->spec, &m->u->em, m->u->eev, m->u->pipe, &try.dict[try.key_dim].d, m->pcx, m->keep)))
		{
			const int	score = base_score + sift_agg_preagg_dist_score(try.dist_mode, m->spec->naggs);

			if (score >= best)
				continue;
			best = score;
			try.usable = true;
			*pb = try;
		}
	}
	MemoryContextSwitchTo(old);
}

/* The values of the dimensions of cell grp as row n of the element columns */
static void
cell_dims(SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const MapBind *pb = &m->pb;

	for (int c = 0; c < m->u->nel; c++)
		if (((m->dims >> c) & 1) && pb->cdim[c] >= 0)
		{
			const int	d = pb->cdim[c];
			const bool	null = (grp->dim_null_mask >> d) & 1;

			if (null)
				continue;
			sift_agg_preagg_dict_str_vec(&m->ev[c], &pb->dict[d], grp->keys[d], n);
			m->ev[c].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	if (m->month_key_idx >= 0 && !m->dim_ctx.month_shifted)
	{
		const int	slot = m->u->pipe->key_slot[m->month_key_idx];

		sift_agg_preagg_month_vec_put(m->u->em.out_data[slot], m->u->em.out_valid[slot], false,
									  m->pb.eb.month_key_dim, m->has_const_month, m->const_month, grp, n);
	}
	if (m->has_period_row)
		sift_agg_preagg_range_set_period_row(m->u->pipe->dim[m->range_dim], m->period_row,
											 m->rpay, m->spec->nkeys, m->rvec, m->rvalid, n);
	sift_agg_map_dim_cell(m, grp, n);
}

/* The state of aggregate j from n elements of cell grp, nv of them with a value of the bin measure; whole: the measures of the whole cell go with them */
static void
cell_acc(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int j, uint64 n, uint64 nv, bool whole, AggAcc *out)
{
	const int	meas = m->pb.meas[j];

	*out = (AggAcc) {0};
	if (meas == MAP_DIST_ONLY)
		return;
	if (meas == MAP_ROWS_ONLY)
		out->n = m->pb.nn_meas >= 0 && m->pb.nn_dim < 0
			? sift_pag_measure(cd, grp, m->pb.nn_meas)->count_nonnull : n;
	else if (meas == MAP_ROWS_COUNT)
	{
		out->n = n;
		if (n > 0)
		{
			const uint64 tag = ((UINT64CONST(0xD6E8FEB86659FD93) ^
				(((uint64) MyProcPid << 32) ^ (++m->rows_tag * UINT64CONST(0x9E3779B97F4A7C15)))) |
				UINT64CONST(0xC000000000000000)) & ~UINT64CONST(1);

			out->v0 = tag;
			out->v1 = (int64) (tag | 1ULL);
		}
	}
	else if (meas == MAP_BIN_COUNT)
		out->n = nv;
	else if (meas < MAP_ROWS_ONLY)
		out->n = ((grp->dim_null_mask >> (MAP_DIM_COUNT(0) - meas)) & 1) ? 0 : n;
	else if (whole)
		sift_agg_preagg_meas_acc(&m->spec->agg[j], sift_pag_measure(cd, grp, meas), out);
}

static void
prep_batch(SiftAggMapPreagg *m, uint32 n, bool eval_derives)
{
	const SiftUnEmit *em = &m->u->em;
	SiftBatchSel *bs = em->obs;

	memset(m->keep, 0, sizeof(m->keep));
	for (int c = 0; c < m->u->nel; c++)
		m->ev[c].len = (uint16) n;
	if (m->eev != NULL)
		sift_agg_elem_eval(m->eev, m->ev, 0, n, NULL, m->keep);
	else
		for (uint32 i = 0; i < n; i++)
			m->keep[i >> 6] |= UINT64CONST(1) << (i & 63);
	if (m->month_key_idx >= 0 && !m->dim_ctx.month_shifted)
	{
		const int	slot = m->u->pipe->key_slot[m->month_key_idx];

		*em->out[slot] = (SiftVec) {.data = em->out_data[slot],.valid = em->out_valid[slot],
			.len = (uint16) n,.dense = true,.type = SVEC_I64};
	}
	sift_agg_map_dim_emit_prep(m, n);
	for (uint32 i = 0; i < n; i++)
		em->eidx[i] = i;
	for (int c = 0; c < em->nel; c++)
		if (em->eused[c])
			sift_vec_gather(em->out[em->ncols + c], em->out_valid[em->ncols + c], em->out_data[em->ncols + c], &m->ev[c], em->eidx, n);
	*bs = (SiftBatchSel) {.n_raw = (uint16) n};
	for (uint32 w = 0; w < (n + 63) / 64; w++)
		bs->n_active += (uint16) sift_pc64(bs->mask[w] = m->keep[w]);
	bs->all_active = bs->n_active == n;
	if (!eval_derives)
		return;
	if (m->dim_ctx.has_ldim_derive)
	{
		for (int k = 0; k < m->spec->nderive; k++)
			if (m->dim_ctx.derive_on[k])
			{
				if (m->spec->derive[k].kind == SVD_PG_EXPR)
					sift_un_emit_pg_pairs(em, k);
				else
					sift_un_emit_arith_pairs(em, k, n);
			}
	}
	else
		sift_un_emit_derive_pairs(em, n);
	if (bs->n_active == 0)
		return;
	sift_agg_map_dim_eval_jexpr(m, bs, n);
	sift_agg_map_dim_build_keys(m, n);
}

/* The n cells in the element columns and the states, through the quals of the element, on to the groups */
static void
emit_cells(SiftAggMapPreagg *m, int dist_agg, SiftVec *dist_arg, uint32 n)
{
	const SiftUnEmit *em = &m->u->em;
	SiftAggPipe *p = em->pipe;
	SiftBatchSel *bs = em->obs;

	if (dist_arg != NULL)
		dist_arg->len = (uint16) n;
	prep_batch(m, n, true);
	if (bs->n_active == 0)
		return;
	for (int j = 0; j < sift_agg_spec_nvec(m->spec); j++)
		m->argvec[j] = p->arg_slot[j] < 0 ? NULL : em->out[p->arg_slot[j]];
	if (dist_arg != NULL)
	{
		m->argvec[dist_agg] = dist_arg;
		sift_agg_group_update_dist_cells(p->group, dist_agg, bs, m->keyvec, m->argvec, true);
		m->argvec[dist_agg] = NULL;
	}
	else
		sift_agg_group_update_cells(p->group, bs, m->keyvec, m->argvec, m->acc);
}

static void emit_batch(SiftAggMapPreagg *m, int dist_agg, SiftVec *dist_arg, uint32 n) { emit_cells(m, dist_agg, dist_arg, n); }

static void
batch_reset(SiftAggMapPreagg *m)
{
	for (int c = 0; c < m->u->nel; c++)
		memset(m->ev[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (m->month_key_idx >= 0 && !m->dim_ctx.month_shifted)
		memset(m->u->em.out_valid[m->u->pipe->key_slot[m->month_key_idx]], 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (m->use_month_cells)
		for (int i = 0; i < m->spec->nkeys; i++)
			if (m->rpay[i] >= 0)
			{
				m->rvec[i].all_valid = false;
				memset(m->rvalid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
			}
	sift_agg_map_dim_batch_reset(m);
}

/* Row n of the bin column: a value of bin b (SIFT_PAG_NBINS: NULL), which every predicate bin_pred takes compares with the cuts as the values of the bin do */
static void
bin_value(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, int b, uint32 n)
{
	SiftVec    *v = &m->ev[m->pb.bcol];

	if (b == SIFT_PAG_NBINS)
		return;
	if (v->type == SVEC_F64)
		((double *) v->data)[n] = sift_pag_bin_rep_f8(cd->bin_cut, b);
	else
		((int64 *) v->data)[n] = sift_pag_bin_rep_i64(cd->bin_cut, b);
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

/* One more cell in the batch: the batch goes on when it is full */
static uint32
batch_push(SiftAggMapPreagg *m, uint32 n)
{
	if (++n < SIFT_VEC_LEN)
		return n;
	emit_batch(m, 0, NULL, n);
	batch_reset(m);
	return 0;
}

/* The cell as one cell of each bin that holds elements, then one of the elements whose value is NULL; the measures of the cell go with the first */
static uint32
push_bins(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const SiftPreaggBins *bins = sift_pag_bins(cd, grp);
	uint64		left = grp->row_count;
	bool		whole = true;

	for (int b = 0; b <= SIFT_PAG_NBINS; b++)
	{
		const uint64 cnt = b < SIFT_PAG_NBINS ? bins->n[b] : left;

		left -= b < SIFT_PAG_NBINS ? cnt : 0;
		if (cnt == 0)
			continue;
		cell_dims(m, grp, n);
		bin_value(m, cd, b, n);
		for (int j = 0; j < m->spec->naggs; j++)
			cell_acc(m, cd, grp, j, cnt, b < SIFT_PAG_NBINS ? cnt : 0, whole, &m->acc[n * m->spec->naggs + j]);
		whole = false;
		n = batch_push(m, n);
	}
	return n;
}

/* Every needed distinct set of the granule is exact (no overflow) and matches the aggregate's type */
static bool
dist_gran_ok(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	return sift_agg_preagg_dist3_gran_ok(o, m->pcx, cd, gran, m->spec->naggs, m->pb.dist_mode, m->pb.dist,
										 m->pb.dist_str, NULL, &m->pb.pbind, m->pb.dist_zones, m->pb.dist_zones_done);
}

static bool
cell_passes(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	return sift_agg_map_cell_notnull(&m->pb, cd, grp) &&
		sift_agg_preagg_elem_cell_passes(o, m->u->ps.pred, m->u->ps.npred, cd, m->pb.dict, grp,
											&m->pb.pbind, &m->pb.eb, m->psets, m->pb.key_dim,
											m->pb.is_per_fact, m->use_vq_cells);
}

static uint32
push_dist_row(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
			  const SiftKeyDict *dict, int64 val, int b, int agg, uint32 n)
{
	cell_dims(m, grp, n);
	if (b >= 0)
		bin_value(m, cd, b, n);
	sift_agg_preagg_dict_str_vec(&m->dv, dict, val, n);
	if (++n == SIFT_VEC_LEN)
	{
		emit_cells(m, agg, &m->dv, n);
		batch_reset(m);
		return 0;
	}
	return n;
}

static uint32
push_dist_cell(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
			   const SiftKeyDict *dict, int64 val, int agg, uint32 n)
{
	const MapBind *pb = &m->pb;
	const SiftPreaggBins *bins;
	uint64		left;

	if (pb->bcol < 0)
		return push_dist_row(m, cd, grp, dict, val, -1, agg, n);
	bins = sift_pag_bins(cd, grp);
	left = grp->row_count;
	for (int b = 0; b <= SIFT_PAG_NBINS; b++)
	{
		const uint64 cnt = b < SIFT_PAG_NBINS ? bins->n[b] : left;

		left -= b < SIFT_PAG_NBINS ? cnt : 0;
		if (cnt > 0)
			n = push_dist_row(m, cd, grp, dict, val, b, agg, n);
	}
	return n;
}

static uint32
fold_dist_one(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
			  const SiftPreaggGroupHdr *grp, int j, uint8 mode, int d, bool is_str,
			  int64 zval, int nb, uint32 cap, uint32 cmatch, uint32 n)
{
	if (mode != DIST_SRC_LIST)
	{
		if (mode == DIST_SRC_DIM && ((grp->dim_null_mask >> d) & 1))
			return n;
		for (uint32 p = 0; p < cmatch; p++)
		{
			m->has_period_row = m->use_month_cells;
			if (m->use_month_cells)
				m->period_row = m->match_rows[p];
			n = push_dist_cell(m, cd, grp, mode == DIST_SRC_DIM && is_str ? &m->pb.dict[d] : NULL,
							   mode == DIST_SRC_DIM ? grp->keys[d] : zval, j, n);
		}
		return n;
	}
	for (int b = 0; b < nb; b++)
	{
		const SiftPreaggDistRef *ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
		uint8	   *bytes;
		uint32		nv;

		if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
			continue;
		bytes = sift_preagg_gran_dist_read(gran->rel, gran, ref);
		nv = sift_preagg_dist_values(ref, bytes, m->dvals, cap);
		if (nv > cap)
			SIFT_FAIL_CORRUPT("sift: a set of distinct values names more codes than its dictionary holds");
		for (uint32 p = 0; p < cmatch; p++)
		{
			m->has_period_row = m->use_month_cells;
			if (m->use_month_cells)
				m->period_row = m->match_rows[p];
			for (uint32 v = 0; v < nv; v++)
				n = push_dist_row(m, cd, grp, is_str ? &m->pb.ddict[d] : NULL, m->dvals[v],
								  m->pb.bcol >= 0 ? b : -1, j, n);
		}
	}
	return n;
}

static void
fold_dist_cells(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const MapBind *pb = &m->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < m->spec->naggs; j++)
	{
		const uint8 mode = pb->dist_mode[j];
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];
		const SiftAggCall *a = &m->spec->agg[j];
		uint32		cap = 0,
					n = 0;
		int64		zval = 0;

		if (mode == DIST_SRC_NONE)
			continue;
		if (mode == DIST_SRC_ZONE_CONST)
		{
			const SiftZone *z = &pb->dist_zones[j][o->g];

			if (z->nnull == o->gd->nrows)
				continue;
			zval = z->min;
		}
		m->dv.type = is_str ? SVEC_STRVIEW : (sift_agg_class(a->arg.typid) == SAGG_C_I32 ? SVEC_I32 : SVEC_I64);
		if (mode == DIST_SRC_LIST)
		{
			cap = is_str ? Max(pb->ddict[d].d.n, SIFT_PAG_DIST_LIST_MAX) : SIFT_PAG_DIST_LIST_MAX;
			sift_agg_preagg_dist_dvals_grow(GetMemoryChunkContext(m), &m->dvals, &m->dvals_cap, cap);
		}
		batch_reset(m);
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
			uint32		cmatch = 1;

			if (grp->row_count == 0 || !cell_passes(m, o, cd, grp))
				continue;
			if (m->use_month_cells &&
				(((grp->dim_null_mask >> pb->eb.range_month_dim) & 1) ||
				 !sift_agg_preagg_month_cell_matches(m->u->pipe->dim[m->range_dim],
													 (int32) grp->keys[pb->eb.range_month_dim],
													 m->has_count_rows, m->has_count_rows ? m->dist_rpay : m->rpay,
													 m->spec->nkeys, m->match_rows, &cmatch) || cmatch == 0))
				continue;
			if (m->dim_ctx.ldim >= 0)
			{
				for (uint32 dr = sift_agg_map_dim_ldim_first(m, grp); dr != 0; dr = sift_agg_map_dim_ldim_next(m, dr))
				{
					m->dim_ctx.ldim_row = dr;
					n = sift_agg_map_kmap_fold_dist(m, cd, gran, grp, j, mode, d, is_str, zval, nb, cap, cmatch, n, fold_dist_one);
				}
			}
			else
				n = sift_agg_map_kmap_fold_dist(m, cd, gran, grp, j, mode, d, is_str, zval, nb, cap, cmatch, n, fold_dist_one);
		}
		if (n > 0)
			emit_cells(m, j, &m->dv, n);
	}
	m->has_period_row = false;
}

static uint32
fold_cell_one(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, uint32 cmatch, uint32 n)
{
	const int	naggs = m->spec->naggs;

	for (uint32 p = 0; p < cmatch; p++)
	{
		m->has_period_row = m->use_month_cells;
		if (m->use_month_cells)
			m->period_row = m->match_rows[p];
		if (m->pb.bcol >= 0)
		{
			n = push_bins(m, cd, grp, n);
			continue;
		}
		cell_dims(m, grp, n);
		for (int j = 0; j < naggs; j++)
			cell_acc(m, cd, grp, j, grp->row_count, 0, true, &m->acc[n * naggs + j]);
		n = batch_push(m, n);
	}
	return n;
}

/* The cells of the granule that hold elements, a batch at a time */
static void
fold_cells(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	uint32		n = 0;

	batch_reset(m);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		uint32		cmatch = 1;

		if (grp->row_count == 0 || !cell_passes(m, o, cd, grp))
			continue;
		if (m->use_month_cells &&
			(((grp->dim_null_mask >> m->pb.eb.range_month_dim) & 1) ||
			 !sift_agg_preagg_month_cell_matches(m->u->pipe->dim[m->range_dim],
												 (int32) grp->keys[m->pb.eb.range_month_dim],
												 m->has_count_rows, m->has_count_rows ? m->dist_rpay : m->rpay,
												 m->spec->nkeys, m->match_rows, &cmatch) || cmatch == 0))
			continue;
		if (m->dim_ctx.ldim >= 0)
		{
			for (uint32 dr = sift_agg_map_dim_ldim_first(m, grp); dr != 0; dr = sift_agg_map_dim_ldim_next(m, dr))
			{
				m->dim_ctx.ldim_row = dr;
				n = sift_agg_map_kmap_fold_cell(m, cd, grp, cmatch, n, fold_cell_one);
			}
		}
		else
			n = sift_agg_map_kmap_fold_cell(m, cd, grp, cmatch, n, fold_cell_one);
	}
	if (n > 0)
		emit_batch(m, 0, NULL, n);
	m->has_period_row = false;
}
static const MapKmapOps kmap_ops = {cell_passes, cell_dims, prep_batch, batch_reset};

bool
sift_agg_map_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	SiftAggMapPreagg *m = arg;
	MapBind    *pb = &m->pb;
	const SiftPreaggCubeDesc *cd;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint32		nmatch = 1;
	MemoryContext old;
	SiftPreaggGran gran;
	ZoneVerdict absence;
	bool		pruned, done = false;

	if (m->u->pipe->group == NULL || !sift_agg_group_takes_cells(m->u->pipe->group))
		return false;
	if (!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) || !(o->gd->flags & SIFT_GDESC_HAS_PREAGG))
	{
		note_miss(m, o->rel, o->desc->level == 0 ? "l0_part" : "no_preagg", true);
		return false;
	}
	if (o->patch != NULL)
	{
		note_miss(m, o->rel, "col_delta_patch", false);
		return false;
	}
	if (!pb->bound || pb->gen != o->desc->part_gen)
		bind_part(m, o);
	if (!pb->usable)
	{
		note_miss(m, o->rel, "no_matching_cube", true);
		return false;
	}
	cd = &pb->pp->cube[pb->cube];
	if (!sift_agg_preagg_preds_pass_dims(o, m->pcx, m->u->ps.pred, m->u->ps.npred, m->psets, pb->eb.pred_dim, cd, &pb->pbind))
	{
		note_miss(m, o->rel, "pred_not_in_cube", true);
		return false;
	}
	if (!sift_agg_preagg_rows_known(&m->u->vet, &m->u->vis, o))
	{
		note_miss(m, o->rel, "unsettled_visibility", true);
		return false;
	}
	if (sift_preagg_dead_rows(o, dead) != 0)
	{
		note_miss(m, o->rel, "dead_rows_in_granule", true);
		return false;
	}
	absence = sift_agg_preagg_vqual_absence(pb->eb.vq, o);
	pruned = absence == Z_NONE;
	if (absence == Z_MAYBE ||
		(!pruned && !sift_agg_preagg_elem_post_vis_ok(o, m->pcx, cd,
													m->range_dim >= 0 ? m->u->pipe->dim[m->range_dim] : NULL,
													m->range_leaf, m->month_leaf, m->has_count_rows,
													m->has_count_rows ? m->dist_rpay : m->rpay,
													m->spec->nkeys, &pb->pbind, &pb->eb,
													&m->use_vq_cells, &m->use_month_cells,
													&m->has_const_month, &m->const_month, &pruned,
													&m->match_rows, &m->match_cap, &nmatch)) ||
		(!pruned && !sift_agg_map_dim_gran_ok(m, o, &pruned)))
	{
		note_miss(m, o->rel, "pred_not_in_cube", true);
		return false;
	}
	if (pruned)
	{
		m->u->stats->grans_preagg++;
		return true;
	}
	MemoryContextReset(m->gcx);
	old = MemoryContextSwitchTo(m->gcx);
	sift_preagg_gran_read(o->rel, pb->pp, pb->cube, o->g, &gran);
	if (gran.ncells > 0)
	{
		if (pb->has_dist && !dist_gran_ok(m, o, cd, &gran))
			note_miss(m, o->rel, "dist_overflow", false);
		else if (!sift_agg_preagg_elem_verify_cells(o, m->u->ps.pred, m->u->ps.npred, cd, pb->dict, &gran,
													&pb->pbind, &pb->eb, m->psets, pb->key_dim, pb->is_per_fact,
													m->use_vq_cells,
													m->month_key_idx >= 0 && !m->has_const_month) ||
				 !sift_agg_map_dim_verify_shift(m, o, cd, &gran, nmatch, cell_passes))
			note_miss(m, o->rel, "pred_not_in_cube", true);
		else if (m->has_count_rows && m->dim_ctx.kdim >= 0 &&
				 !sift_agg_map_dim_kmap_gran_injective(m, o, cd, &gran, nmatch, &kmap_ops))
			note_miss(m, o->rel, "kmap_collision", false);
		else
		{
			m->has_period_row = false;
			if (m->range_dim < 0 || m->use_month_cells)
			{
				fold_cells(m, o, cd, &gran);
				if (pb->has_dist)
					fold_dist_cells(m, o, cd, &gran);
			}
			else
				for (uint32 p = 0; p < nmatch; p++)
				{
					m->period_row = m->match_rows[p];
					sift_agg_preagg_range_set_period(m->u->pipe->dim[m->range_dim], m->match_rows[p], m->rpay, m->spec->nkeys, m->rvec, m->rvalid);
					fold_cells(m, o, cd, &gran);
					if (pb->has_dist)
						fold_dist_cells(m, o, cd, &gran);
				}
			done = true;
		}
	}
	else
		note_miss(m, o->rel, "granule_skipped", false);
	MemoryContextSwitchTo(old);
	m->u->stats->grans_preagg += done;
	return done;
}
