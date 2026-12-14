#include "postgres.h"

#include "utils/memutils.h"

#include "agg/datum.h"
#include "col/f2/agg/map_preagg_int.h"
#include "core/catalog.h"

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

static bool
bind_cubes(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggPart *cubes,
		   SiftPreaggStored *stored, const SiftF2GranOffer *dict, int n_nf_preds)
{
	MapBind    *pb = &m->pb;
	const SiftAggSpec *spec = stored != NULL ? sift_preagg_stored_residual(stored, m->spec) : m->spec;
	const SiftStarDim *rdim = m->range_dim >= 0 ? m->u->pipe->dim[m->range_dim] : NULL;
	const Bitmapset *implied = stored != NULL ?
		sift_preagg_stored_implied_preds(stored, o->rel, o->schema, m->u->ps.pred, m->u->ps.npred) : NULL;
	SiftPreaggElemBind eb;
	int         best = INT_MAX;
	bool		schema_ok = false;

	if (cubes == NULL || !sift_agg_preagg_map_vqual_bind(&eb, spec, o, rdim, m->range_leaf, m->u->ps.npred, m->bcx))
		return false;
	for (int k = 0; cubes != NULL && k < cubes->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &cubes->cube[k];
		MapBind		try = {.key_dim = -1,.pp = cubes,.cube = k,.stored = stored,
			.dist_zones = pb->dist_zones,.dist_zones_done = pb->dist_zones_done,
			.pbind = {.implied = implied,.nf_dim = -1,.nf_want = 2,.pred_zones = pb->pbind.pred_zones,.pred_zones_done = pb->pbind.pred_zones_done,
				.exc = pb->pbind.exc,.nexc = pb->pbind.nexc},
			.eb = eb,.db = pb->db};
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
			bind_aggs(m, o, cd, &try, dict) && bind_bins(m, o, cd, &try))
		{
			schema_ok = true;
			if (sift_agg_preagg_dim_dicts(dict, cd, try.dict, NULL) &&
				(!m->has_count_rows || m->dim_ctx.kdim >= 0 ||
				 sift_agg_preagg_map_injective(m->spec, &m->u->em, m->u->eev, m->u->pipe, &try.dict[try.key_dim].d, m->bcx, m->keep)))
			{
				const int	score = base_score + sift_agg_preagg_dist_score(try.dist_mode, m->spec->naggs);

				if (score >= best)
					continue;
				best = score;
				try.usable = true;
				*pb = try;
			}
		}
	}
	return schema_ok;
}

void
sift_agg_map_open_stored(SiftAggMapPreagg *m)
{
	Relation heap = m->u->vet.heap;
	Relation base = m->u->host;
	const Oid am = sift_catalog()->preagg_am;

	foreach_oid(oid, sift_preagg_stored_indexes(heap, m->spec->derived_list_preagg))
	{
		SiftPreaggStored *stored;

		if (sift_relid_relam(oid) != am)
			continue;
		stored = palloc0(sizeof(*stored));
		if (sift_preagg_stored_open(stored, heap, base, oid, m->spec->fact_quals, m->u->x->elem.group_leaf))
		{
			m->stored = lappend(m->stored, stored);
			m->stored_granules |= stored->granularity == SIFT_PREAGG_GRANULE;
		}
		else
			pfree(stored);
	}
	sift_preagg_stored_sort(m->stored, m->spec->derived_list_preagg);
}

static bool
bind_payload(SiftAggMapPreagg *m, const SiftF2GranOffer *o, SiftPreaggStored *stored, const SiftDerivedRecord *record, bool *schema_incompat)
{
	const uint64 gen = record ? record->link.derived_gen : 0;
	const uint64 dict_gen = record && !(record->link.flags & SIFT_DERIVED_BASE_DICT_REF) ? gen : 0;
	MapBind *pb = &m->pb;
	SiftF2GranOffer dict = *o;
	Relation rel = stored != NULL ? stored->index : o->rel;
	const SiftPart *part;
	const SiftPreaggPart *pp;
	MemoryContext old;

	if (schema_incompat != NULL)
		*schema_incompat = false;
	if (m->bound && (pb->record ? pb->record->link.derived_gen : 0) == gen && pb->stored == stored)
		return pb->usable;
	MemoryContextReset(m->payload_cx);
	old = MemoryContextSwitchTo(m->payload_cx);
	record = sift_preagg_bind_record(&m->bound_record, record);
	part = record != NULL ? sift_part_open_desc(rel, &record->part, sift_derived_part_id(rel)) : o->part;
	pp = sift_preagg_part_open(rel, part);
	if (dict_gen != 0)
	{
		dict.rel = rel;
		dict.part = part;
		dict.desc = &record->part;
	}
	MemoryContextSwitchTo(old);
	if (!m->bound || pb->stored != stored || m->dict_gen != dict_gen ||
		!sift_preagg_bind_same_layout(&m->layout, pp))
	{
		int n_nf_preds = 0;
		bool schema_ok;

		MemoryContextReset(m->bcx);
		m->match_rows = NULL;
		m->match_cap = 0;
		old = MemoryContextSwitchTo(m->bcx);
		*pb = (MapBind) {.stored = stored,.key_dim = -1,.pbind = m->part_preds};
		pb->dist_zones = palloc0(m->spec->naggs * sizeof(SiftZone *));
		pb->dist_zones_done = palloc0(m->spec->naggs * sizeof(bool));
		sift_agg_preagg_pred_bind_alloc(&pb->pbind, m->u->ps.npred, true);
		sift_agg_map_dim_part_init(m, &pb->db);
		for (int k = 0; k < m->u->ps.npred; k++)
			if (m->u->ps.pred[k].op == SIFT_COLOP_ISNULL || m->u->ps.pred[k].op == SIFT_COLOP_NOTNULL)
				n_nf_preds++;
		schema_ok = bind_cubes(m, o, pp, stored, &dict, n_nf_preds);
		if (schema_incompat != NULL && pp != NULL && pp->hdr.ncubes > 0 && !pb->usable && !schema_ok)
			*schema_incompat = true;
		sift_preagg_bind_save_layout(&m->layout, pp);
		m->dict_gen = dict_gen;
		MemoryContextSwitchTo(old);
	}
	pb->pp = pp;
	pb->record = record;
	m->bound = true;
	return pb->usable;
}

static void
sift_agg_map_bind_part(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
{
	uint64 len;
	MemoryContext old;

	MemoryContextReset(m->pcx);
	m->bound = false;
	m->part_gen = o->desc->part_gen;
	old = MemoryContextSwitchTo(m->pcx);
	m->part_preds = (SiftPreaggPredBind) {.nf_dim = -1,.nf_want = 2};
	m->part_preds.exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
	m->part_preds.nexc = m->part_preds.exc != NULL ? (int) (len / sizeof(*m->part_preds.exc)) : 0;
	MemoryContextSwitchTo(old);
}

void
sift_agg_map_bind_granule(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
{
	const bool	whole_part = o->gd == NULL;

	if (!m->bound || m->part_gen != o->desc->part_gen)
		sift_agg_map_bind_part(m, o);
	if (o->phys == NULL)
	{
		if (m->bound && m->pb.usable && m->pb.stored != NULL && !m->pb.stored->rejected &&
			(whole_part ? m->pb.stored->granularity == SIFT_PREAGG_PART
			 : (m->pb.stored->granularity == SIFT_PREAGG_GRANULE || o->part->hdr.ngranules == 1)))
		{
			const SiftDerivedRecord *record = whole_part ? sift_preagg_stored_part(m->pb.stored, o->desc)
				: sift_preagg_elem_granule(m->pb.stored, o);

			if (record != NULL && bind_payload(m, o, m->pb.stored, record, NULL))
				return;
		}
		foreach_ptr(SiftPreaggStored, stored, m->stored)
		{
			const SiftDerivedRecord *record;
			bool		schema_incompat = false;

			if (stored->rejected || (m->bound && stored == m->pb.stored) ||
				(whole_part ? stored->granularity != SIFT_PREAGG_PART
				 : (stored->granularity != SIFT_PREAGG_GRANULE && o->part->hdr.ngranules != 1)))
				continue;
			record = whole_part ? sift_preagg_stored_part(stored, o->desc) : sift_preagg_elem_granule(stored, o);
			if (record == NULL)
				continue;
			if (bind_payload(m, o, stored, record, &schema_incompat))
				return;
			if (schema_incompat)
				stored->rejected = true;
		}
	}
	if (whole_part)
	{
		m->pb.usable = false;
		return;
	}
	bind_payload(m, o, NULL, NULL, NULL);
}
