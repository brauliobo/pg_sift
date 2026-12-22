/*
 * col/f2/scan/zones.c - the zone tests a scan of an index of format major 2 holds beyond the conjunction of its predicates (SiftColPrune, sift_f2_scan_set_zones): a granule is ruled out
 * when the zones of its leaves leave no row that passes one of them, an OR being kept when one of its kids may hold such a row.
 */
#include "postgres.h"

#include "agg/qual/time_bounds.h"
#include "agg/sip.h"
#include "core/cmp.h"
#include "core/simd_kern.h"
#include "col/f2/scan/int.h"
#include "col/f2/store/scan.h"
#include "col/granule/part/range_zone.h"

void
sift_f2_scan_set_zones(IndexScanDesc scan, const SiftColPrune *zones, int nzones)
{
	F2Scan	   *s = scan->opaque;

	s->zones = zones;
	s->nzones = nzones;
}

void
sift_f2_scan_set_dyn_preds(IndexScanDesc scan, const SiftDynPred *preds, int npreds)
{
	F2Scan	   *s = scan->opaque;

	s->dyn_preds = preds;
	s->ndyn_preds = npreds;
}

static bool
table_range_admits(Relation rel, SiftF2PartPin *pin, const SiftColPrune *z, uint32 g, uint32 nrows,
				   const SiftVariantExcSummary *exc, int nexc, const int16 *phys)
{
	const int	head = z->range_head - 1;
	const int	leaf = phys != NULL ? phys[head] : head;
	const SiftRangeZone *range = leaf >= 0 ? sift_f2_pin_range_zone(rel, pin, g, leaf, z->range_type) : NULL;
	const SiftColDef d = {.store = SIFT_COLS_INT,.type = SIFT_COLT_INT8,.parent = -1,.path = ""};

	if (range == NULL)
		return true;
	if (range->nvalues == 0)
		return false;
	for (int k = 0; k < z->npreds; k++)
	{
		const int	b = z->preds[k].col - z->range_head;
		const SiftZone zone = {.min = range->min[b],.max = range->max[b],.nnull = nrows - range->nvalues};
		const bool	has_exc = leaf >= 0 && sift_f2_exc_blocks_pred(rel, pin, pin ? pin->part : NULL, &d, &z->preds[k], exc, nexc, g, leaf);

		if (sift_f2_zone_verdict(&d, &z->preds[k], &zone, nrows, has_exc, NULL) == Z_NONE)
			return false;
	}
	return true;
}

typedef struct ZoneSrc
{
	Relation	rel;
	SiftF2PartPin *pin;
	const SiftPart *part;
	const SiftSecDirEntry *zs;
	const SiftZone *const *zone_by_leaf;
} ZoneSrc;

static bool
read_zone(const ZoneSrc *src, int leaf, uint32 g, SiftZone *out)
{
	if (leaf < 0)
		return false;
	if (src->pin != NULL)
	{
		const SiftZone *zones = sift_f2_pin_zones(src->rel, src->pin, leaf);

		if (zones == NULL)
			return false;
		*out = zones[g];
		return true;
	}
	if (src->zone_by_leaf != NULL)
	{
		if ((uint32) leaf >= src->part->hdr.ncols || src->zone_by_leaf[leaf] == NULL)
			return false;
		*out = src->zone_by_leaf[leaf][g];
		return true;
	}
	if (src->zs == NULL || (uint32) leaf >= src->part->hdr.ncols ||
		src->zs->len != (uint64) src->part->hdr.ncols * src->part->hdr.ngranules * sizeof(SiftZone))
		return false;
	sift_part_read_section_bytes(src->rel, src->part, src->zs, ((uint64) leaf * src->part->hdr.ngranules + g) * sizeof(SiftZone), sizeof(SiftZone), out);
	return true;
}

static bool
zone_admits(const ZoneSrc *src, const struct SiftColSchema *schema, const SiftColPrune *z, uint32 g, uint32 nrows, const SiftVariantExcSummary *exc, int nexc,
			const int16 *phys)
{
	if (z->has_safe_guard)
	{
		const int	leaf = phys != NULL ? phys[z->safe_col] : z->safe_col;
		SiftZone	zv;

		if (!read_zone(src, leaf, g, &zv) || sift_f2_exc_has(exc, nexc, g, leaf))
			return true;
		if (!(zv.flags & SIFT_ZONE_NONE))
		{
			const SiftTimeBound guard = {
				.vartype = z->safe_type,
				.may_raise = true,
				.safe_allow_inf = z->safe_allow_inf,
				.safe_lo = z->safe_lo,
				.safe_hi = z->safe_hi
			};

			if (!sift_zone_has_int_range(&zv) || !sift_agg_time_bound_zone_safe(&guard, zv.min, zv.max))
				return true;
		}
	}
	if (z->sip != NULL || z->set != NULL)
	{
		const int	leaf = phys != NULL ? phys[z->key_col] : z->key_col;
		SiftZone	zv;

		if (read_zone(src, leaf, g, &zv) && !sift_f2_exc_has(exc, nexc, g, leaf) && sift_zone_has_int_range(&zv) &&
			!(z->sip != NULL ? sift_sip_probe_granule(z->sip, zv.min, zv.max, z->sip_stats) : sift_set_meets_i64(z->set, z->nset, zv.min, zv.max)))
			return false;
	}
	if (z->range_head > 0)
	{
		if (src->pin != NULL && !table_range_admits(src->rel, src->pin, z, g, nrows, exc, nexc, phys))
			return false;
	}
	else
	{
		for (int k = 0; k < z->npreds; k++)
		{
			const SiftColPred *p = &z->preds[k];
			const int	leaf = phys != NULL ? phys[p->col] : p->col;
			SiftZone zv;
			const SiftColDef *def = &schema->cols[p->col];
			bool		has_exc;

			if (!read_zone(src, leaf, g, &zv))
				continue;
			has_exc = sift_f2_exc_blocks_pred(src->rel, src->pin, src->part, def, p, exc, nexc, g, leaf);
			if (sift_col_def_range_lane(def) && zv.nnull > 0)
			{
				const int	head = phys != NULL ? phys[p->col - def->lane] : leaf - def->lane;
				SiftZone hv;

				if (!read_zone(src, head, g, &hv) || zv.nnull > hv.nnull ||
					sift_f2_exc_blocks_pred(src->rel, src->pin, src->part, &schema->cols[p->col - def->lane], p, exc, nexc, g, head))
					continue;
			}
			if (sift_f2_zone_verdict(def, p, &zv, nrows, has_exc, NULL) == Z_NONE)
				return false;
		}
	}
	for (int i = 0; i < z->nkids; i++)
		if (zone_admits(src, schema, &z->kids[i], g, nrows, exc, nexc, phys) == z->any)
			return z->any;
	return !z->any || z->nkids == 0;
}

bool
sift_f2_zone_admits(Relation rel, const struct SiftColSchema *schema, SiftF2PartPin *pin, const SiftColPrune *z, uint32 g, uint32 nrows, const SiftVariantExcSummary *exc, int nexc,
					const int16 *phys)
{
	const ZoneSrc src = {.rel = rel,.pin = pin};

	return zone_admits(&src, schema, z, g, nrows, exc, nexc, phys);
}

static void
tree_leaves(const SiftColPrune *z, bool *leaves)
{
	if (z->has_safe_guard)
		leaves[z->safe_col] = true;
	if (z->sip != NULL || z->set != NULL)
		leaves[z->key_col] = true;
	if (z->range_head > 0)
		leaves[z->range_head - 1] = true;
	else
		for (int k = 0; k < z->npreds; k++)
			leaves[z->preds[k].col] = true;
	for (int i = 0; i < z->nkids; i++)
		tree_leaves(&z->kids[i], leaves);
}

void
sift_f2_prune_leaves(const SiftColPrune *zones, int nzones, bool *leaves)
{
	for (int i = 0; i < nzones; i++)
		tree_leaves(&zones[i], leaves);
}

void
sift_f2_zones_leaves(const F2Scan *s, bool *leaves)
{
	sift_f2_prune_leaves(s->zones, s->nzones, leaves);
}

bool
sift_f2_zones_exclude(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, uint32 g, uint32 nrows, const SiftVariantExcSummary *exc, int nexc)
{
	const ZoneSrc src = {.rel = rel,.pin = pin};

	for (int i = 0; i < s->nzones; i++)
		if (!zone_admits(&src, schema, &s->zones[i], g, nrows, exc, nexc, NULL))
			return true;
	return false;
}

SiftZone **
sift_f2_prune_preload_zones(Relation rel, const SiftColPrune *zones, int nzones, const SiftPart *part,
							const SiftSecDirEntry *zs, SiftZone **zone_by_leaf)
{
	const uint32 ncols = part->hdr.ncols;
	const uint32 ng = part->hdr.ngranules;
	bool	   *leaves;

	if (nzones <= 0 || zs == NULL || zs->len != (uint64) ncols * ng * sizeof(SiftZone))
		return zone_by_leaf;
	if (zone_by_leaf == NULL)
		zone_by_leaf = palloc0((Size) ncols * sizeof(SiftZone *));
	leaves = palloc0(ncols);
	sift_f2_prune_leaves(zones, nzones, leaves);
	for (uint32 leaf = 0; leaf < ncols; leaf++)
	{
		if (!leaves[leaf] || zone_by_leaf[leaf] != NULL)
			continue;
		zone_by_leaf[leaf] = palloc((Size) ng * sizeof(SiftZone));
		sift_part_read_section_bytes(rel, part, zs, (uint64) leaf * ng * sizeof(SiftZone), (uint64) ng * sizeof(SiftZone), zone_by_leaf[leaf]);
	}
	return zone_by_leaf;
}

bool
sift_f2_prune_exclude_part(Relation rel, const SiftColPrune *zones, int nzones, const SiftColSchema *schema, const SiftPart *part,
						   const SiftSecDirEntry *zs, const SiftZone *const *zone_by_leaf, uint32 g, uint32 nrows,
						   const SiftVariantExcSummary *exc, int nexc)
{
	const ZoneSrc src = {.rel = rel,.part = part,.zs = zs,.zone_by_leaf = zone_by_leaf};

	for (int i = 0; i < nzones; i++)
		if (!zone_admits(&src, schema, &zones[i], g, nrows, exc, nexc, NULL))
			return true;
	return false;
}

bool
sift_f2_zones_exclude_part(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftSecDirEntry *zs,
						   const SiftZone *const *zone_by_leaf, uint32 g, uint32 nrows,
						   const SiftVariantExcSummary *exc, int nexc)
{
	return sift_f2_prune_exclude_part(rel, s->zones, s->nzones, schema, part, zs, zone_by_leaf, g, nrows, exc, nexc);
}

static bool
zone_pred_int_bounds(const SiftColPred *p, int64 *lo_out, int64 *hi_out, bool *is_range)
{
	if (p->op == SIFT_COLOP_NOTNULL)
	{
		*is_range = false;
		return true;
	}
	if (p->nvals != 1 || p->vals[0].isnull || p->vals[0].overflow)
		return false;
	*is_range = true;
	switch (p->op)
	{
		case SIFT_COLOP_EQ:
			*lo_out = p->vals[0].v.i;
			*hi_out = p->vals[0].v.i;
			return true;
		case SIFT_COLOP_GE:
			*lo_out = p->vals[0].v.i;
			*hi_out = PG_INT64_MAX;
			return true;
		case SIFT_COLOP_GT:
			if (p->vals[0].v.i == PG_INT64_MAX)
			{
				*lo_out = 1;
				*hi_out = 0;
			}
			else
			{
				*lo_out = p->vals[0].v.i + 1;
				*hi_out = PG_INT64_MAX;
			}
			return true;
		case SIFT_COLOP_LE:
			*lo_out = PG_INT64_MIN;
			*hi_out = p->vals[0].v.i;
			return true;
		case SIFT_COLOP_LT:
			if (p->vals[0].v.i == PG_INT64_MIN)
			{
				*lo_out = 1;
				*hi_out = 0;
			}
			else
			{
				*lo_out = PG_INT64_MIN;
				*hi_out = p->vals[0].v.i - 1;
			}
			return true;
		default:
			return false;
	}
}

bool *
sift_f2_zones_filter_batch(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftSecDirEntry *zs,
						   const SiftZone *const *zone_by_leaf, const uint32 *gids, const SiftGranuleDesc *gds, uint32 ng,
						   const SiftVariantExcSummary *exc, int nexc)
{
	const ZoneSrc src = {.rel = rel,.part = part,.zs = zs,.zone_by_leaf = zone_by_leaf};
	bool	   *excluded;

	if (s->nzones <= 0 || ng < 8u || zone_by_leaf == NULL)
		return NULL;
	excluded = palloc0_array(bool, ng);
	for (uint32 base = 0; base < ng; base += 64u)
	{
		const uint32 cnt = Min(ng - base, 64u);
		uint64		alive = cnt == 64u ? ~UINT64_C(0) : ((UINT64_C(1) << cnt) - 1u);

		if (cnt >= 8u && zone_by_leaf != NULL)
		{
			for (int zi = 0; zi < s->nzones && alive != 0; zi++)
			{
				const SiftColPrune *z = &s->zones[zi];

				if (z->has_safe_guard || z->range_head > 0 || z->nkids > 0 || z->npreds <= 0)
					continue;
				for (int k = 0; k < z->npreds && alive != 0; k++)
				{
					const SiftColPred *p = &z->preds[k];
					const int	leaf = p->col;
					const SiftColDef *def = &schema->cols[leaf];
					int64		lo = 0,
								hi = 0;
					bool		is_range = false;
					int64		mn[64 + SIFT_COL_PAD / sizeof(int64)];
					int64		mx[64 + SIFT_COL_PAD / sizeof(int64)];
					uint32		nnull[64 + SIFT_COL_PAD / sizeof(uint32)];
					uint32		nvals[64 + SIFT_COL_PAD / sizeof(uint32)];
					uint64		zw[SIFT_COL_SELWORDS];
					uint64		bypass = 0;

					if (def->store != SIFT_COLS_INT || sift_col_def_range_lane(def) || sift_col_def_has_kinds(def) ||
						(uint32) leaf >= part->hdr.ncols || zone_by_leaf[leaf] == NULL ||
						!zone_pred_int_bounds(p, &lo, &hi, &is_range))
						continue;
					for (uint32 j = 0; j < cnt; j++)
					{
						const uint32 g = gids[base + j];
						const SiftZone *zv = &zone_by_leaf[leaf][g];

						nnull[j] = zv->nnull;
						nvals[j] = gds[base + j].nrows;
						if (sift_f2_exc_blocks_pred(rel, NULL, part, def, p, exc, nexc, g, leaf))
						{
							bypass |= UINT64_C(1) << j;
							mn[j] = 0;
							mx[j] = 0;
							continue;
						}
						if (is_range && !sift_zone_has_int_range(zv))
						{
							if (!(zv->flags & SIFT_ZONE_NONE))
								bypass |= UINT64_C(1) << j;
							mn[j] = 0;
							mx[j] = 0;
						}
						else
						{
							mn[j] = zv->min;
							mx[j] = zv->max;
						}
					}
					zw[0] = alive;
					sift_colk->zone_notnull(nnull, nvals, cnt, zw);
					alive = (zw[0] & ~bypass) | (alive & bypass);
					if (is_range && alive != 0)
					{
						if (lo > hi)
							zw[0] = 0;
						else
							sift_colk->zone_range(mn, mx, cnt, lo, hi, zw);
						alive &= (zw[0] | bypass);
					}
				}
			}
		}
		for (uint32 j = 0; j < cnt; j++)
		{
			if (!(alive & (UINT64_C(1) << j)))
			{
				excluded[base + j] = true;
				continue;
			}
			for (int zi = 0; zi < s->nzones; zi++)
				if (!zone_admits(&src, schema, &s->zones[zi], gids[base + j], gds[base + j].nrows, exc, nexc, NULL))
				{
					excluded[base + j] = true;
					break;
				}
		}
	}
	return excluded;
}

void
sift_f2_sparse_preload_zones(Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, const SiftColSchema *schema,
							 const SiftColPred *preds, int npreds, const uint32 *gids, uint32 ng, SiftZone *pred_z, bool *has_pred_z)
{
	const ZoneSrc src = {.rel = rel,.part = part,.zs = zs};
	const size_t np = Max(npreds, 1);

	if (zs == NULL || npreds <= 0)
		return;
	/* Read cheap predicate zones column-major (reusing duplicate columns) to avoid thrashing part->read_page. */
	for (int k = 0; k < npreds; k++)
	{
		const int	col = preds[k].col;
		int			prev = -1;

		if (schema->cols[col].store == SIFT_COLS_STR)
			continue;
		for (int j = 0; j < k; j++)
			if (preds[j].col == col)
			{
				prev = j;
				break;
			}
		for (uint32 i = 0; i < ng; i++)
		{
			if (prev >= 0)
			{
				has_pred_z[i * np + k] = has_pred_z[i * np + prev];
				if (has_pred_z[i * np + k])
					pred_z[i * np + k] = pred_z[i * np + prev];
			}
			else if (read_zone(&src, col, gids[i], &pred_z[i * np + k]))
				has_pred_z[i * np + k] = true;
		}
	}
}

bool
sift_f2_entry_meets_keys(const SiftPartitionEntry *e, const SiftF2KeySet *ks)
{
	const SiftPartDesc d = {.part_gen = UINT64_MAX};
	bool		hi_inf = true;

	if (!sift_f2_entry_overlaps(e, ks))
		return false;
	if (ks->n_in_vals == 0 && ks->n <= 1)
		return true;
	for (int i = 0; i < SIFT_BOUND_BYTES; i++)
		if (e->key_hi[i] != 0)
		{
			hi_inf = false;
			break;
		}
	if (hi_inf)
	{
		SiftPartDesc open_d = d;

		memcpy(open_d.key_lo, e->key_lo, SIFT_BOUND_BYTES);
		memset(open_d.key_hi, 0xFF, SIFT_BOUND_BYTES);
		if (ks->n_in_vals > 0)
			return sift_f2_part_overlaps(&open_d, ks);
		for (int i = 0; i < ks->n; i++)
		{
			const SiftF2KeyRange *r = ks->n > SIFT_F2_MAX_RANGES ? &ks->overflow[i] : &ks->range[i];

			if (sift_manifest_overlaps(e->key_lo, e->key_hi, r->has_lo ? r->lo : NULL, r->has_hi ? r->hi : NULL))
				return true;
		}
		return false;
	}
	else
	{
		SiftPartDesc closed_d = d;

		memcpy(closed_d.key_lo, e->key_lo, SIFT_BOUND_BYTES);
		memcpy(closed_d.key_hi, e->key_hi, SIFT_BOUND_BYTES);
		return sift_f2_part_overlaps(&closed_d, ks);
	}
}
