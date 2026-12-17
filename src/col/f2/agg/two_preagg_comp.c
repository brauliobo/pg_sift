/*
 * col/f2/agg/two_preagg_comp.c - companion filter-dim cubes, entity/cluster lookup expansion, and shifted-month verification for two_preagg.
 */
/* check-memory: allow-allocs arrays follow statement keys/aggregates, small dim tables, and granule cells */
#include "postgres.h"

#include "col/f2/lookup/sec.h"

#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/datum.h"
#include "agg/star/dense.h"
#include "agg/star/run.h"
#include "agg/unnest/cells_int.h"
#include "agg/win/datebin.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/sink/ext.h"
#include "col/f2/agg/two_keys.h"
#include "core/hash.h"

static bool
bind_attr_key(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int raw_leaf, Oid typid,
			  bool require_const, int *dim_out, int *zleaf_out, int *score_io)
{
	const int	phys = sift_f2_offer_leaf(o, raw_leaf);
	const bool	is_str = sift_agg_class(typid) == SAGG_C_TEXT;
	int			d = sift_agg_preagg_find_dim_kind(cd, phys, is_str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64);

	if (d < 0 && !is_str && typid == DATEOID && raw_leaf >= 0 && o->schema->cols[raw_leaf].type == SIFT_COLT_DATE)
		d = sift_agg_preagg_find_dim_kind(cd, phys, SIFT_PDIM_DATE_DAY);

	*dim_out = -1;
	*zleaf_out = -1;
	if (d >= 0)
		return (*dim_out = d), true;
	if (!is_str && (require_const ? sift_agg_preagg_zone_const_part_ok(o, raw_leaf, phys)
					: sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys)))
	{
		if (score_io != NULL)
			*score_io += 50;
		return (*zleaf_out = phys), true;
	}
	return false;
}

static int32
find_dict_code(const SiftPartDict *pd, const char *s, uint32 len)
{
	for (uint32 c = 0; c < pd->n; c++)
		if (pd->off[c + 1] - pd->off[c] == len && memcmp(pd->bytes + pd->off[c], s, len) == 0)
			return (int32) c;
	return -2;
}

static bool
match_companion_cube(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
					 const SiftPreaggCubeDesc *cand, int filter_phys, uint8 filter_kind, TwoPartBind *pb)
{
	uint32		used = 0;

	if ((cand->flags & SIFT_PCUBE_KIND) != (cd->flags & SIFT_PCUBE_KIND) || cand->ndims != cd->ndims + 1)
		return false;
	for (int d = 0; d < cd->ndims; d++)
	{
		int			hit = -1;

		for (int m = 0; m < cand->ndims; m++)
			if (!((used >> m) & 1) && cand->dim_leaf[m] == cd->dim_leaf[d] && cand->dim_kind[m] == cd->dim_kind[d])
			{
				hit = m;
				break;
			}
		if (hit < 0)
			return false;
		pb->comp_dim_map[d] = hit;
		used |= UINT32_C(1) << hit;
	}
	for (int m = 0; m < cand->ndims; m++)
		if (!((used >> m) & 1))
		{
			if (cand->dim_leaf[m] != filter_phys || cand->dim_kind[m] != filter_kind)
				return false;
			pb->comp_filter_dim = m;
		}
	if (pb->nn_meas >= 0)
	{
		const int	nn_ecol = pg_rightmost_one_pos64(ctx->ext->elem_notnull_cols);
		const int	nn_phys = sift_f2_offer_leaf(o, ctx->inner_spec->ext->elem.col_leaf[nn_ecol]);

		if ((pb->comp_nn_meas = sift_agg_preagg_find_meas(cand, nn_phys)) < 0)
			return false;
	}
	return true;
}

bool
two_preagg_bind_ext_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb, int *score_io)
{
	const SiftTwoExtPlan *ext = ctx->ext;

	pb->entity_key.dim = pb->entity_key.zleaf = -1;
	pb->nn_meas = pb->mapped_zleaf = pb->comp_cube = pb->comp_filter_dim = pb->comp_nn_meas = -1;
	pb->enum_used = false;
	for (int i = 0; i < SIFT_AGG_MAX_KEYS; i++)
		pb->attr_dim[i] = pb->attr_zleaf[i] = -1;
	for (int i = 0; i < SIFT_STAR_MAX_KEYS; i++)
		pb->spine_attr_dim[i] = pb->spine_attr_zleaf[i] = -1;
	for (int j = 0; j < SIFT_TWO_CELLS_MAX_AGGS; j++)
	{
		pb->filter_code[j] = -1;
		pb->enum_hash[j] = 0;
	}
	if (ext == NULL)
		return true;
	if (ext->mapped_raw_leaf >= 0 && pb->derived == NULL)
	{
		const int	raw = ext->mapped_raw_leaf;
		const int	phys = raw >= 0 ? sift_f2_offer_leaf(o, raw) : -1;
		const SiftColDef *d = raw >= 0 ? &o->schema->cols[raw] : NULL;
		const char *kname;
		int			klen;

		if (phys < 0 || d == NULL || d->parent >= 0 || d->lane != 0 || d->kind != SIFT_COLK_SCALAR ||
			sift_col_def_is_wide(d) || !sift_f2_def_top_key(d, &kname, &klen))
			return false;
		pb->mapped_zleaf = phys;
	}
	if (ext->elem_notnull_cols != 0)
	{
		const int	nn_ecol = pg_rightmost_one_pos64(ext->elem_notnull_cols);
		const int	nn_phys = sift_f2_offer_leaf(o, ctx->inner_spec->ext->elem.col_leaf[nn_ecol]);

		if ((pb->nn_meas = sift_agg_preagg_find_meas(cd, nn_phys)) < 0)
			return false;
	}
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ext->keys[i].kind == STWO_KEY_ATTR &&
			!bind_attr_key(o, cd, ctx->sp.attr_raw_leaf[i], ctx->outer_spec->key[i].typid, true,
						   &pb->attr_dim[i], &pb->attr_zleaf[i], score_io))
			return false;
	for (int s = 0; s < ext->n_spine_keys; s++)
		if (ext->spine_keys[s].kind == STWO_KEY_ATTR &&
			!bind_attr_key(o, cd, ctx->sp.spine_attr_raw_leaf[s],
						   exprType(list_nth((List *) ext->spine_cell_keys, s)), true,
						   &pb->spine_attr_dim[s], &pb->spine_attr_zleaf[s], score_io))
			return false;
	for (uint32 m = ext->lookup_dims; m != 0; m &= m - 1)
	{
		const int	d = pg_rightmost_one_pos32(m);
		TwoLookupKey *bind = &pb->lookup[d];

		bind->dim = bind->zleaf = -1;
		if (ctx->sp.lookup_leaf[d] >= 0 &&
			!bind_attr_key(o, cd, ctx->sp.lookup_leaf[d], ctx->u->x->dim[d].ftype[0], true,
						   &bind->dim, &bind->zleaf, score_io))
			return false;
	}
	if (ext->mapping_entity_dim >= 0 && ctx->sp.entity_raw_leaf >= 0 &&
		!bind_attr_key(o, cd, ctx->sp.entity_raw_leaf, ctx->u->x->dim[ext->mapping_entity_dim].ftype[0],
					   ctx->sp.entity_star == NULL, &pb->entity_key.dim, &pb->entity_key.zleaf, score_io))
		return false;
	if (ext->filter_ecol >= 0)
	{
		const int	f_phys = sift_f2_offer_leaf(o, ctx->inner_spec->ext->elem.col_leaf[ext->filter_ecol]);
		const bool	is_str = ctx->ev[ext->filter_ecol].type == SVEC_STRVIEW;
		const uint8 f_kind = is_str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;
		const bool	has_enum = is_str && (cd->flags & SIFT_PCUBE_ELEM_ENUM) &&
			(cd->flags & SIFT_PCUBE_PER_FACT) && cd->enum_leaf == f_phys;
		const SiftPartDict *pd = NULL;

		if (!has_enum || (pb->nn_meas >= 0 &&
						 (cd->bin_meas != pb->nn_meas + 1 || !(cd->flags & SIFT_PCUBE_ELEM_ENUM_NN))))
			for (int k = 0; k < pb->pp->hdr.ncubes; k++)
				if (match_companion_cube(ctx, o, cd, &pb->pp->cube[k], f_phys, f_kind, pb))
				{
					pb->comp_cube = k;
					break;
				}
		if (has_enum && pb->comp_cube < 0)
		{
			if ((pd = sift_part_dict_load(o->rel, o->part, f_phys, SIFT_DICT_KIND_STR)) == NULL)
				return false;
			for (int j = 0; j < ctx->outer_spec->naggs; j++)
				if (ext->agg_fclause[j] > 0)
				{
					const uint64 th = sift_pag_enum_hash(ctx->sp.filter_str[j], ctx->sp.filter_len[j]);

					if (!ctx->sp.filter_is_str[j])
						return false;
					for (uint32 c = 0; c < pd->n; c++)
					{
						const uint32 clen = pd->off[c + 1] - pd->off[c];
						const char *cs = pd->bytes + pd->off[c];

						if (sift_pag_enum_hash(cs, clen) == th &&
							(clen != ctx->sp.filter_len[j] || memcmp(cs, ctx->sp.filter_str[j], clen) != 0))
							return false;
					}
					pb->enum_hash[j] = th;
				}
			pb->enum_used = true;
			return true;
		}
		if (pb->comp_cube < 0 || (is_str && (pd = sift_part_dict_load(o->rel, o->part, f_phys, SIFT_DICT_KIND_STR)) == NULL))
			return false;
		pb->comp_is_str = is_str;
		for (int j = 0; j < ctx->outer_spec->naggs; j++)
			if (ext->agg_fclause[j] > 0)
			{
				if (ctx->sp.filter_is_str[j] != is_str)
					return false;
				pb->filter_code[j] = is_str
					? find_dict_code(pd, ctx->sp.filter_str[j], ctx->sp.filter_len[j])
					: ctx->sp.filter_int[j];
			}
	}
	return true;
}

static bool
zone_key_ok(const SiftF2GranOffer *o, MemoryContext pcx, int phys, const SiftZone **zones, bool *done, const SiftStarDim *membership)
{
	const SiftZone *z;

	if (o->gd == NULL)
		return false;
	if (!*done)
	{
		*zones = sift_agg_preagg_read_zones(o, pcx, phys);
		*done = true;
	}
	if (*zones == NULL)
		return false;
	z = &(*zones)[o->g];
	if (z->nnull == o->gd->nrows)
		return true;
	if (z->nnull != 0 || !sift_zone_has_int_range(z))
		return false;
	if (z->min == z->max)
		return true;
	if (membership != NULL && membership->shape.nkeys == 1)
	{
		const SiftStarPush push = sift_star_push(membership, 0);

		/* When every key matches, the membership probe can use the zone minimum. */
		return push.kind == SSP_EXACT && sift_set_covers_i64(push.keys, push.nkeys, z->min, z->max);
	}
	return false;
}

static bool
lookup_key_gran_ok(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, TwoLookupKey *key, const SiftStarDim *membership)
{
	return key->zleaf < 0 ||
		(!sift_f2_exc_has(ctx->pb.pbind.exc, ctx->pb.pbind.nexc, o->g, key->zleaf) &&
		 zone_key_ok(o, ctx->pcx, key->zleaf, &key->zones, &key->zones_done, membership));
}

static uint64
comp_hash(const SiftPreaggCubeDesc *cd, uint16 nullmask, const int64 *keys, int64 fval)
{
	uint64		h = sift_fmix64((uint64) nullmask ^ (uint64) fval);

	for (int d = 0; d < cd->ndims; d++)
		if (!((nullmask >> d) & 1))
			h = sift_fmix64(h ^ (uint64) keys[d]) + d;
	return h;
}

void
two_preagg_build_comp_index(const TwoPartBind *pb, const SiftPreaggCubeDesc *cd,
							const SiftPreaggGran *comp_gran, TwoCompIndex *out)
{
	const SiftPreaggCubeDesc *ccd = &pb->pp->cube[pb->comp_cube];
	const uint32 size = pg_nextpower2_32(Max(comp_gran->ncells, 4) * 2);
	int32	   *slots = palloc(size * sizeof(int32));

	memset(slots, -1, size * sizeof(int32));
	for (uint32 c = 0; c < comp_gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *cgrp = sift_pag_group(ccd, comp_gran->cells, c);
		uint8		nm = 0;
		int64		k[SIFT_PREAGG_MAX_DIMS] = {0};
		uint32		at;

		if (cgrp->row_count == 0 || ((cgrp->dim_null_mask >> pb->comp_filter_dim) & 1))
			continue;
		for (int d = 0; d < cd->ndims; d++)
		{
			const int	md = pb->comp_dim_map[d];

			if ((cgrp->dim_null_mask >> md) & 1)
				nm |= (uint8) (1u << d);
			else
				k[d] = cgrp->keys[md];
		}
		at = (uint32) comp_hash(cd, nm, k, cgrp->keys[pb->comp_filter_dim]) & (size - 1);
		while (slots[at] >= 0)
			at = (at + 1) & (size - 1);
		slots[at] = (int32) c;
	}
	*out = (TwoCompIndex) {.cd = ccd,.gran = comp_gran,.mask = size - 1,.slots = slots};
}

static bool
two_preagg_shifted_month_safe(int32 d0, const Interval *iv)
{
	return sift_agg_shift_date(d0, iv, NULL);
}

/*
 * The dates of cell grp, whose month or unit starts on d0, stay in the cell when the query shifts them by its interval: a constant one, or the one
 * of each row of the range dimension that matches (a cell whose range month is NULL matches none)
 */
static bool
cell_shift_safe(TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, uint32 nmatch, int32 d0)
{
	const SiftTwoExtPlan *ext = ctx->ext;
	const TwoPartBind *pb = &ctx->pb;
	const SiftStarDim *rdim = ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	uint32		nm = nmatch;

	if (ext->month_iv_pay < 0)
		return two_preagg_shifted_month_safe(d0, &ext->month_const_iv);
	if (rdim == NULL)
		return true;
	if (ctx->use_month_cells)
	{
		if (pb->eb.range_month_dim >= 0 && ((grp->dim_null_mask >> pb->eb.range_month_dim) & 1))
			return true;
		if (!sift_agg_preagg_cell_range_matches(rdim, cd, grp, pb->eb.range_month_dim,
												true, ctx->rpay, ctx->outer_spec->nkeys, ctx->match_rows, &nm))
			return false;
	}
	for (uint32 p = 0; p < nm; p++)
	{
		Interval	iv;

		if (sift_agg_rdim_shift_interval(rdim, ext->month_iv_pay, ctx->match_rows[p], &iv) &&
			!two_preagg_shifted_month_safe(d0, &iv))
			return false;
	}
	return true;
}

static bool
has_nn_enum(const TwoPartBind *pb, const SiftPreaggCubeDesc *cd)
{
	return pb->nn_meas >= 0 && cd->bin_meas == pb->nn_meas + 1 && (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN);
}

bool
two_preagg_verify_ext_gran(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
						   const SiftPreaggGran *gran, uint32 nmatch, const uint32 *sel, uint32 nsel)
{
	TwoPartBind *pb = &ctx->pb;
	const SiftTwoExtPlan *ext = ctx->ext;
	int			sub_dim = -1;
	bool		need_nn_elems = false;
	const bool	check_shift = ext != NULL && ext->has_month && ext->month_shifted;

	ctx->shared_comp = NULL;
	if (ext == NULL)
		return true;
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (pb->attr_zleaf[i] >= 0 &&
			(sift_f2_exc_has(pb->pbind.exc, pb->pbind.nexc, o->g, pb->attr_zleaf[i]) ||
			 !zone_key_ok(o, ctx->pcx, pb->attr_zleaf[i], &pb->attr_zones[i], &pb->attr_zones_done[i], NULL)))
			return false;
	for (int s = 0; s < ext->n_spine_keys; s++)
		if (pb->spine_attr_zleaf[s] >= 0 &&
			(sift_f2_exc_has(pb->pbind.exc, pb->pbind.nexc, o->g, pb->spine_attr_zleaf[s]) ||
			 !zone_key_ok(o, ctx->pcx, pb->spine_attr_zleaf[s], &pb->spine_attr_zones[s], &pb->spine_attr_zones_done[s], NULL)))
			return false;
	for (uint32 m = ext->lookup_dims; m != 0; m &= m - 1)
	{
		const int	d = pg_rightmost_one_pos32(m);

		if (ctx->sp.lookup_leaf[d] >= 0 && !lookup_key_gran_ok(ctx, o, &pb->lookup[d], NULL))
			return false;
	}
	if (!lookup_key_gran_ok(ctx, o, &pb->entity_key, ctx->sp.entity_star))
		return false;
	if (pb->mapped_zleaf >= 0)
	{
		const SiftZone *mz;

		if (o->gd == NULL)
			return false;

		if (!pb->mapped_zones_done)
		{
			pb->mapped_zones = sift_agg_preagg_read_zones(o, ctx->pcx, pb->mapped_zleaf);
			pb->mapped_zones_done = true;
		}
		if (pb->mapped_zones == NULL)
			return false;
		mz = &pb->mapped_zones[o->g];
		if ((mz->flags & (SIFT_ZONE_KEY_EXACT | SIFT_ZONE_KEY_ALL_PRESENT)) !=
			(SIFT_ZONE_KEY_EXACT | SIFT_ZONE_KEY_ALL_PRESENT))
			return false;
	}
	if (ext->pair_disjoint_ecol >= 0)
	{
		sub_dim = pb->cdim[ext->pair_disjoint_ecol];
		if (sub_dim < 0)
			return (ctx->gran_data_rejected = true, false);
	}
	if (pb->nn_meas >= 0)
	{
		for (int j = 0; j < ctx->plan->naggs; j++)
		{
			const uint8 src = ctx->plan->agg[j].src;

			need_nn_elems |= (src == STWO_AGG_BIN_COUNT || (src == STWO_AGG_DIST_ATTR && ctx->plan->agg[j].has_bin)) &&
				cd->bin_meas != pb->nn_meas + 1;
			need_nn_elems |= (src == STWO_AGG_FACT_AVG || src == STWO_AGG_FACT_NONNULL ||
							  src == STWO_AGG_ELEM_SUM || src == STWO_AGG_ELEM_SUM_AVG ||
							  src == STWO_AGG_ELEM_MINMAX || src == STWO_AGG_ELEM_CNT_COL) && pb->meas[j] != pb->nn_meas;
			need_nn_elems |= src == STWO_AGG_DIST_ATTR && pb->dist_mode[j] == DIST_SRC_LIST && cd->bin_meas != pb->nn_meas + 1;
			need_nn_elems |= src == STWO_AGG_ELEM_CNT_STAR && ext->agg_fclause[j] > 0 && pb->enum_used && !has_nn_enum(pb, cd);
		}
	}
	if (sub_dim >= 0 || need_nn_elems || check_shift)
	{
		for (uint32 si = 0; si < nsel; si++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, sel[si]);

			if (sub_dim >= 0 && ((grp->dim_null_mask >> sub_dim) & 1))
				return (ctx->gran_data_rejected = true, false);
			if (need_nn_elems && sift_pag_measure(cd, grp, pb->nn_meas)->count_nonnull != grp->row_count)
				return false;
			if (check_shift)
			{
				int64		val;
				int32		d0;

				if (ctx->has_const_month)
					d0 = (int32) ctx->const_month;
				else if ((grp->dim_null_mask >> pb->eb.month_key_dim) & 1)
					continue;
				else if (!sift_agg_preagg_cal_value(cd, grp, pb->eb.month_key_dim,
													sift_agg_month_unit_stride(ext->month_unit),
													DATEOID, true, true, &val))
					return false;
				else
					d0 = (int32) val;
				if (!cell_shift_safe(ctx, cd, grp, nmatch, d0))
					return false;
			}
		}
	}
	if (pb->comp_cube >= 0)
	{
		Relation	read_rel = pb->derived != NULL ? pb->derived->source : pb->stored != NULL ? pb->stored->index : o->rel;
		const uint64 read_gen = pb->record != NULL ? pb->record->link.derived_gen : o->desc->part_gen;
		const uint32 read_slot = sift_preagg_stored_slot(pb->record, o->g);

		if (ctx->shared != NULL)
		{
			TwoSharedComp *sc = two_preagg_shared_comp_get(ctx, o, cd, read_rel, read_gen, read_slot);

			if (sc == NULL)
				return false;
			ctx->shared_comp = sc;
			ctx->comp_ix = sc->ix;
		}
		else
		{
			SiftPreaggGran *comp_gran = palloc(sizeof(SiftPreaggGran));

			sift_preagg_gran_read_view(read_rel, pb->pp, pb->comp_cube, read_slot, comp_gran);
			if (comp_gran->ncells == 0)
				return false;
			two_preagg_build_comp_index(pb, cd, comp_gran, &ctx->comp_ix);
		}
	}
	else
		ctx->comp_ix = (TwoCompIndex) {0};
	return true;
}

bool
sift_two_payload_equal(const SiftStarDim *dim, uint32 left, uint32 right, uint32 pay_mask)
{
	for (uint32 m = pay_mask; m != 0; m &= m - 1)
	{
		const int	c = pg_rightmost_one_pos32(m);
		const bool	lnull = sift_star_pay_null(dim, c, left),
					rnull = sift_star_pay_null(dim, c, right);

		if (lnull != rnull)
			return false;
		if (!lnull)
		{
			const uint64 lbits = sift_star_pay_bits(dim, c, left),
						 rbits = sift_star_pay_bits(dim, c, right);

			if (dim->shape.pcls[c] == SSC_STR)
			{
				const uint32 len = sift_star_pay_len(dim, c, left);

				if (len != sift_star_pay_len(dim, c, right) ||
					memcmp(dim->arena + lbits, dim->arena + rbits, len) != 0)
					return false;
			}
			else if (lbits != rbits)
				return false;
		}
	}
	return true;
}

static bool
lookup_common_distinct(const SiftStarDim *dim, uint32 group_pay, uint32 common_pay)
{
	if (dim->unique_keys || group_pay == common_pay)
		return true;
	for (uint32 slot = 0; slot < dim->ht_cap; slot++)
	{
		uint32		r1 = dim->head[slot];

		if (r1 == 0 || dim->next[r1 - 1] == 0)
			continue;
		while (r1 != 0)
		{
			for (uint32 r2 = dim->next[r1 - 1]; r2 != 0; r2 = dim->next[r2 - 1])
				if ((common_pay == 0 || sift_two_payload_equal(dim, r1 - 1, r2 - 1, common_pay)) &&
					!sift_two_payload_equal(dim, r1 - 1, r2 - 1, group_pay))
					return false;
			r1 = dim->next[r1 - 1];
		}
	}
	return true;
}

bool
two_preagg_lookup_distinct_ok(const SiftAggStarRun *star, const SiftTwoExtPlan *ext)
{
	if (ext->mapping_entity_dim >= 0)
	{
		const SiftStarDim *dim = sift_agg_star_dim_try(star, ext->mapping_entity_dim);

		if (dim == NULL || (dim->shape.nkeys > 0 ? !sift_agg_ldim_keys_unique(dim) : dim->nrows != 1))
			return false;
	}

	for (uint32 m = ext->lookup_dims; m != 0; m &= m - 1)
	{
		const int	d = pg_rightmost_one_pos32(m);
		const SiftStarDim *dim = sift_agg_star_dim_try(star, d);

		if (dim == NULL || (dim->shape.nkeys == 0 && dim->nrows != 1))
			return false;
		if (ext->base.rewrite_dist_id != 0 && dim->shape.nkeys > 0 &&
			!lookup_common_distinct(dim, ext->lookup_group_pay[d], ext->lookup_common_pay[d]))
			return false;
	}
	return true;
}

static uint32
lookup_head(const SiftStarDim *dim, const TwoLookupKey *bind, const SiftF2GranOffer *o,
			const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	const int	k = bind->dim;
	const SiftZone *z = k < 0 ? &bind->zones[o->g] : NULL;
	const bool valid = k >= 0 ? !((grp->dim_null_mask >> k) & 1) : z->nnull != o->gd->nrows;
	const int64 key = valid
		? (k >= 0 ? (cd->dim_kind[k] == SIFT_PDIM_DATE_DAY
					 ? (int64) sift_agg_preagg_cell_day(cd, grp, k) : grp->keys[k]) : z->min)
		: 0;

	return sift_star_probe_i64(dim, key, valid);
}

bool
two_preagg_entity_gran_ok(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	return ctx->sp.entity_star == NULL || ctx->sp.entity_raw_leaf < 0 ||
		lookup_key_gran_ok(ctx, o, &ctx->pb.entity_key, ctx->sp.entity_star);
}

bool
two_preagg_entity_present(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp)
{
	const SiftPreaggCubeDesc *cd = ctx->pb.entity_key.dim >= 0 ? &ctx->pb.pp->cube[ctx->pb.cube] : NULL;

	return ctx->sp.entity_star == NULL || ctx->sp.entity_raw_leaf < 0 ||
		lookup_head(ctx->sp.entity_star, &ctx->pb.entity_key, o, cd, grp) != 0;
}

bool
two_preagg_lookup_rows(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const SiftF2GranOffer *o,
						const SiftPreaggGroupHdr *grp, uint32 *first)
{
	const SiftPreaggCubeDesc *cd = pb->pp != NULL && pb->cube >= 0 ? &pb->pp->cube[pb->cube] : NULL;

	for (uint32 m = ctx->ext != NULL ? ctx->ext->lookup_dims : 0; m != 0; m &= m - 1)
	{
		const int	d = pg_rightmost_one_pos32(m);

		first[d] = ctx->sp.lookup_leaf[d] < 0 ? 1 : lookup_head(ctx->u->pipe->dim[d], &pb->lookup[d], o, cd, grp);
		if (first[d] == 0)
			return false;
	}
	return true;
}

static uint32
lookup_row_mult(const SiftStarDim *dim, uint32 r, uint32 pay_mask)
{
	uint32		mult = 1;

	if (dim->unique_keys || dim->next[r - 1] == 0)
		return 1;
	for (uint32 q = dim->next[r - 1]; q != 0; q = dim->next[q - 1])
		if (pay_mask == 0 || sift_two_payload_equal(dim, r - 1, q - 1, pay_mask))
			mult++;
	return mult;
}

static bool
lookup_row_seen(const SiftStarDim *dim, uint32 first, uint32 r, uint32 pay_mask)
{
	for (uint32 p = first; p != r && p != 0; p = dim->next[p - 1])
		if (pay_mask == 0 || sift_two_payload_equal(dim, p - 1, r - 1, pay_mask))
			return true;
	return false;
}

static void
lookup_recompute_mult(TwoPreaggCtx *ctx)
{
	uint64		mult = 1;

	for (uint32 m = ctx->sp.lookup_expand; m != 0; m &= m - 1)
		mult *= ctx->lookup_dim_mult[pg_rightmost_one_pos32(m)];
	ctx->lookup_mult = mult;
}

void
two_preagg_lookup_init_mult(TwoPreaggCtx *ctx, const uint32 *first)
{
	const uint32 ldims = ctx->ext != NULL ? ctx->ext->lookup_dims : 0;

	ctx->lookup_mult = 1;
	for (uint32 m = ldims; m != 0; m &= m - 1)
	{
		const int	d = pg_rightmost_one_pos32(m);

		ctx->lookup_row[d] = first[d];
		if ((ctx->sp.lookup_expand >> d) & 1)
		{
			ctx->lookup_dim_mult[d] = lookup_row_mult(ctx->u->pipe->dim[d], first[d], ctx->ext->lookup_group_pay[d]);
			ctx->lookup_mult *= ctx->lookup_dim_mult[d];
		}
		else
			ctx->lookup_dim_mult[d] = 1;
	}
}

bool
two_preagg_lookup_next(TwoPreaggCtx *ctx, const uint32 *first)
{
	for (uint32 m = ctx->sp.lookup_expand; m != 0; m &= m - 1)
	{
		const int	d = pg_rightmost_one_pos32(m);
		const SiftStarDim *dim = ctx->u->pipe->dim[d];
		const uint32 pay_mask = ctx->ext->lookup_group_pay[d];
		uint32		next = dim->next[ctx->lookup_row[d] - 1];

		while (next != 0 && lookup_row_seen(dim, first[d], next, pay_mask))
			next = dim->next[next - 1];
		ctx->lookup_row[d] = next != 0 ? next : first[d];
		ctx->lookup_dim_mult[d] = lookup_row_mult(dim, ctx->lookup_row[d], pay_mask);
		if (next != 0)
		{
			lookup_recompute_mult(ctx);
			return true;
		}
	}
	return false;
}

uint64
two_preagg_comp_count(const TwoPartBind *pb, const TwoCompIndex *ix, const SiftPreaggGroupHdr *grp, int agg)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const SiftPreaggCubeDesc *ccd = ix->cd;
	const int64 fval = pb->filter_code[agg];
	uint32		at;

	if (pb->enum_used)
	{
		const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);
		const uint64 th = pb->enum_hash[agg];

		for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
			if (ee->hash[s] == th)
				return has_nn_enum(pb, cd) ? sift_pag_fact_enum_nn(cd, grp)[s] : ee->cnt[s];
		return 0;
	}

	if ((pb->comp_is_str && fval == -2) || ix->slots == NULL)
		return 0;
	at = (uint32) comp_hash(cd, grp->dim_null_mask, grp->keys, fval) & ix->mask;
	for (; ix->slots[at] >= 0; at = (at + 1) & ix->mask)
	{
		const SiftPreaggGroupHdr *cgrp = sift_pag_group(ccd, ix->gran->cells, (uint32) ix->slots[at]);
		bool		same = cgrp->keys[pb->comp_filter_dim] == fval;

		for (int d = 0; same && d < cd->ndims; d++)
		{
			const int	md = pb->comp_dim_map[d];
			const bool	n0 = (grp->dim_null_mask >> d) & 1,
						n1 = (cgrp->dim_null_mask >> md) & 1;

			same = n0 == n1 && (n0 || grp->keys[d] == cgrp->keys[md]);
		}
		if (same)
			return pb->comp_nn_meas >= 0
				? sift_pag_measure(ccd, cgrp, pb->comp_nn_meas)->count_nonnull
				: cgrp->row_count;
	}
	return 0;
}

bool
two_preagg_compile_bin_mask(const SiftPreaggCubeDesc *cd, const SiftTwoBinPred *bp, uint8 *mask_out)
{
	return sift_f2_unnest_bin_mask(cd->bin_cut, bp, bp->want_nonnull ? 31 : 63, mask_out);
}

typedef struct TwoGranKey
{
	Oid			relid;
	uint32		g;
	uint64		part_gen;
} TwoGranKey;

struct TwoGranSet
{
	MemoryContext cx;
	uint32		cap;
	uint32		count;
	TwoGranKey *slots;
};

static uint64
gran_key_hash(Oid relid, uint64 part_gen, uint32 g)
{
	return sift_fmix64(sift_fmix64((uint64) relid ^ part_gen) ^ (uint64) g) | UINT64_C(1);
}

struct TwoGranSet *
two_preagg_gran_set_new(MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	struct TwoGranSet *s = palloc0(sizeof(struct TwoGranSet));

	s->cx = cx;
	s->cap = 64;
	s->slots = palloc0(s->cap * sizeof(TwoGranKey));
	MemoryContextSwitchTo(old);
	return s;
}

static bool
gran_set_insert(TwoGranKey *slots, uint32 mask, TwoGranKey k)
{
	uint32		at = (uint32) gran_key_hash(k.relid, k.part_gen, k.g) & mask;

	while (slots[at].relid != InvalidOid)
	{
		if (slots[at].relid == k.relid && slots[at].part_gen == k.part_gen && slots[at].g == k.g)
			return false;
		at = (at + 1) & mask;
	}
	slots[at] = k;
	return true;
}

#define TWO_GRAN_WHOLE_PART UINT32_MAX

static bool
gran_set_has(const struct TwoGranSet *s, Oid relid, uint64 part_gen, uint32 g)
{
	const uint32 mask = s->cap - 1;
	uint32		at = (uint32) gran_key_hash(relid, part_gen, g) & mask;

	while (s->slots[at].relid != InvalidOid)
	{
		if (s->slots[at].relid == relid && s->slots[at].part_gen == part_gen && s->slots[at].g == g)
			return true;
		at = (at + 1) & mask;
	}
	return false;
}

static bool
gran_set_contains(const struct TwoGranSet *s, const SiftF2GranOffer *o)
{
	const Oid	relid = RelationGetRelid(o->rel);
	const uint64 gen = o->desc->part_gen;

	if (o->gd == NULL)
		return gran_set_has(s, relid, gen, TWO_GRAN_WHOLE_PART);
	return gran_set_has(s, relid, gen, o->g) || gran_set_has(s, relid, gen, TWO_GRAN_WHOLE_PART);
}

bool
two_preagg_pair_gran_ok(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	const struct TwoGranSet *s = ctx->ext != NULL ? ctx->ext->pair_check_grans : NULL;

	return s == NULL || gran_set_contains(s, o);
}

void
two_preagg_gran_set_add(struct TwoGranSet *s, const SiftF2GranOffer *o)
{
	Oid			relid;
	TwoGranKey	k;

	if (s == NULL)
		return;
	relid = RelationGetRelid(o->rel);
	if (s->count * 10 >= s->cap * 7)
	{
		MemoryContext old = MemoryContextSwitchTo(s->cx);
		const uint32 ncap = s->cap * 2;
		TwoGranKey *nslots = palloc0(ncap * sizeof(TwoGranKey));

		for (uint32 i = 0; i < s->cap; i++)
			if (s->slots[i].relid != InvalidOid)
				gran_set_insert(nslots, ncap - 1, s->slots[i]);
		pfree(s->slots);
		s->slots = nslots;
		s->cap = ncap;
		MemoryContextSwitchTo(old);
	}
	k = (TwoGranKey) {.relid = relid,.g = o->gd == NULL ? TWO_GRAN_WHOLE_PART : o->g,.part_gen = o->desc->part_gen};
	if (gran_set_insert(s->slots, s->cap - 1, k))
		s->count++;
}

void
two_preagg_pair_note_gran(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	two_preagg_gran_set_add(ctx->served, o);
	two_preagg_gran_set_add(ctx->ext != NULL ? ctx->ext->pair_ok_grans : NULL, o);
}

bool
two_preagg_gran_set_skip(void *arg, const SiftF2GranOffer *o)
{
	return gran_set_contains(arg, o);
}

static void
solo_probe_cb(void *arg, const SiftF2GranOffer *o)
{
	const bool	no_emb = o->desc->level > 0 ||
		(o->rel->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(o->rel)->spec.preagg);

	two_preagg_probe_one((TwoPreaggCtx *) arg, o, no_emb);
}

bool
two_preagg_pull(TwoPreaggCtx *ctx, Snapshot snap, bool *used_fallback)
{
	UnRun *u = ctx->u;
	const uint64 grans0 = u->stats->grans_preagg;
	const SiftF2ExtBatch *b;

	if (!two_preagg_prune_stored_static(ctx, u->host) && ctx->ext != NULL && ctx->ext->bail_no_cube)
	{
		if (ctx->ext->data_bailed != NULL)
			*ctx->ext->data_bailed = true;
		return false;
	}
	if (ctx->ext != NULL && ctx->ext->bail_no_cube)
	{
		sift_preagg_probe_first_granule(u->vet.heap, u->host, snap, solo_probe_cb, ctx);
		if (ctx->permanent_no_cube)
		{
			if (ctx->gran_data_rejected && ctx->ext->data_bailed != NULL)
				*ctx->ext->data_bailed = true;
			return false;
		}
	}

	if (ctx->ext != NULL && ctx->ext->dead_left_dim >= 0)
		ctx->served = two_preagg_gran_set_new(CurrentMemoryContext);
	if (ctx->stored != NIL && (u->star == NULL || (ctx->ext != NULL && ctx->ext->dead_left_dim < 0)))
	{
		u->ps.plan = sift_preagg_cover_parts(u->vet.heap, u->host, snap, u->ps.router, ctx->stored,
											 &u->ps.skip_gens, &u->ps.nskip_gens,
											 two_preagg_try_granule, ctx);
		two_preagg_batch_flush(ctx);
	}
	ctx->pull_grans0 = grans0;
	ctx->gran_bailed = false;
	ctx->pull_used_fallback = false;
	u->ps.gran_bail = ctx->ext != NULL && ctx->ext->bail_no_cube ? &ctx->gran_bailed : NULL;
	do
	{
		SIFT_PREAGG_RSTAT(source_traversals);
		u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
		while ((b = sift_f2_pull_next(u->pull)) != NULL)
		{
			two_preagg_batch_flush(ctx);
			if (!*used_fallback)
			{
				if (ctx->ext != NULL && ctx->ext->bail_no_cube && u->stats->grans_preagg == grans0 &&
					(ctx->permanent_no_cube || ctx->gran_data_rejected ||
					 (((ctx->ext->pair_ok_grans != NULL && ctx->derived_cubes == NULL) ||
					   ctx->stored != NIL) && !two_preagg_has_viable_stored(ctx))))
				{
					if (ctx->gran_data_rejected && ctx->ext->data_bailed != NULL)
						*ctx->ext->data_bailed = true;
					sift_f2_unnest_pull_end(u);
					return false;
				}
				if (u->star != NULL)
				{
					sift_agg_star_open_raw(u->star);
					sift_agg_star_attach(u->star, u->pipe);
				}
				*used_fallback = true;
				ctx->pull_used_fallback = true;
			}
			sift_f2_unnest_batch(u, b);
		}
		if (ctx->gran_bailed)
		{
			Assert(!*used_fallback);
			if (ctx->gran_data_rejected && ctx->ext != NULL && ctx->ext->data_bailed != NULL)
				*ctx->ext->data_bailed = true;
			sift_f2_unnest_pull_end(u);
			return false;
		}
		two_preagg_batch_flush(ctx);
		sift_f2_unnest_pull_end(u);
		if (!*used_fallback || u->star == NULL || !sift_agg_star_next_raw(u->star))
			break;
		sift_agg_star_attach(u->star, u->pipe);
		sift_f2_unnest_dict_close(u);
		sift_f2_unnest_dict_open(u);
		u->ps.gran_sink = two_preagg_gran_set_skip;
		u->ps.gran_flush = NULL;
		u->ps.gran_bail = NULL;
		u->ps.gran_arg = ctx->served;
	} while (true);
	return true;
}

bool
two_preagg_verify_month_unit(TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd,
							 const SiftPreaggGran *gran, uint32 nmatch, const uint32 *sel, uint32 nsel)
{
	const SiftTwoExtPlan *ext = ctx->ext;
	const TwoPartBind *pb = &ctx->pb;
	int64		stride;

	if (ext == NULL || !ext->has_month || ext->month_unit == SIFT_MUNIT_MONTH || ext->month_unit == SIFT_MUNIT_DAY)
		return true;
	stride = sift_agg_month_unit_stride(ext->month_unit);
	for (uint32 si = 0; si < nsel; si++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, sel[si]);
		int64		val;
		int32		d0;

		if (ctx->has_const_month)
		{
			bool		ok = false;

			d0 = sift_agg_preagg_cal_start_date((int32) ctx->const_month, stride, &ok);
			if (!ok)
				return false;
		}
		else if ((grp->dim_null_mask >> pb->eb.month_key_dim) & 1)
			continue;
		else if (!sift_agg_preagg_cal_value(cd, grp, pb->eb.month_key_dim, stride, DATEOID, true, true, &val))
			return false;
		else
			d0 = (int32) val;
		if (ext->month_shifted && !cell_shift_safe(ctx, cd, grp, nmatch, d0))
			return false;
	}
	return true;
}
