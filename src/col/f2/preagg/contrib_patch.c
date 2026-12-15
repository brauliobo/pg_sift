/*
 * col/f2/preagg/contrib_patch.c - Per-state-stream exact signed patching
 * (prev - retired + replacement) with extrema multiplicity verification.
 */
#include "postgres.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/merge.h"
#include "core/memtrack.h"

static bool
dict_find_code(const SiftPartDict *dst, const SiftPartDict *src, uint32 src_code, uint32 *out_code)
{
	const uint32 off = src->off[src_code];
	const uint32 len = src->off[src_code + 1] - off;
	const char *bytes = src->bytes + off;
	uint32		lo = 0,
				hi = dst->n;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const uint32 moff = dst->off[mid];
		const uint32 mlen = dst->off[mid + 1] - moff;
		int			cmp = memcmp(dst->bytes + moff, bytes, Min(mlen, len));

		if (cmp == 0)
			cmp = (mlen > len) - (mlen < len);
		if (cmp == 0)
		{
			*out_code = mid;
			return true;
		}
		if (cmp < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static int
find_sorted_cell_key(const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells, const SiftPreaggGroupHdr *key)
{
	uint32		lo = 0,
				hi = ncells;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const SiftPreaggGroupHdr *cand = sift_pag_group(cd, cells, mid);
		const int	c = sift_preagg_key_cmp(cand->dim_null_mask, cand->keys, key->dim_null_mask, key->keys, cd->ndims);

		if (c == 0)
			return (int) mid;
		if (c < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return -1;
}

static int
contrib_cell_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = a,
			   *y = b;

	return sift_preagg_key_cmp(x->dim_null_mask, x->keys, y->dim_null_mask, y->keys, SIFT_PREAGG_MAX_DIMS);
}

static bool
subtract_measure_i64(SiftPreaggMeasure *pm, const SiftPreaggMeasure *rm)
{
	const uint64 plo = (uint64) pm->u.i.sum_lo;
	const uint64 rlo = (uint64) rm->u.i.sum_lo;
	const int64 borrow = plo < rlo ? 1 : 0;

	if (pm->count_nonnull < rm->count_nonnull ||
		(pm->flags & SIFT_PM_SUM_OVERFLOW) || (rm->flags & SIFT_PM_SUM_OVERFLOW))
		return false;
	pm->count_nonnull -= rm->count_nonnull;
	pm->u.i.sum_lo = (int64) (plo - rlo);
	pm->u.i.sum_hi = pm->u.i.sum_hi - rm->u.i.sum_hi - borrow;
	if (pm->count_nonnull == 0)
	{
		pm->u.i.min_i = 0;
		pm->u.i.max_i = 0;
		pm->flags &= ~SIFT_PM_EXTREMA_MASK;
		return true;
	}
	if (rm->count_nonnull == 0)
		return true;
	if (rm->u.i.min_i < pm->u.i.min_i || rm->u.i.max_i > pm->u.i.max_i)
		return false;
	if (rm->u.i.min_i == pm->u.i.min_i)
	{
		const uint32 pmin = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN);
		const uint32 rmin = sift_preagg_extreme_count(rm, SIFT_PM_COUNT_SHIFT_MIN);

		if (pmin == 0 || rmin == 0 || pmin == SIFT_PM_COUNT_MASK || pmin <= rmin)
			return false;
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN, pmin - rmin);
	}
	if (rm->u.i.max_i == pm->u.i.max_i)
	{
		const uint32 pmax = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX);
		const uint32 rmax = sift_preagg_extreme_count(rm, SIFT_PM_COUNT_SHIFT_MAX);

		if (pmax == 0 || rmax == 0 || pmax == SIFT_PM_COUNT_MASK || pmax <= rmax)
			return false;
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX, pmax - rmax);
	}
	return true;
}

static bool
subtract_bins_exact(SiftPreaggBins *out, const SiftPreaggBins *in)
{
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		if (out->n[b] < in->n[b])
			return false;
		out->n[b] -= in->n[b];
	}
	return true;
}

static bool
add_bins_exact(SiftPreaggBins *out, const SiftPreaggBins *in)
{
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		if (PG_UINT32_MAX - out->n[b] < in->n[b])
			return false;
		out->n[b] += in->n[b];
	}
	return true;
}

static bool
subtract_enum_exact(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in)
{
	SiftPreaggElemEnum *dst = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, out);
	const SiftPreaggElemEnum *src = sift_pag_fact_enum(cd, in);
	uint32	   *nn = (uint32 *) sift_pag_fact_enum_nn(cd, out);
	const uint32 *src_nn = sift_pag_fact_enum_nn(cd, in);

	for (int i = 0; i < SIFT_PAG_ENUM_SLOTS; i++)
		if (src->hash[i] != 0)
		{
			int			slot = 0;

			while (slot < SIFT_PAG_ENUM_SLOTS && dst->hash[slot] != src->hash[i])
				slot++;
			if (slot == SIFT_PAG_ENUM_SLOTS || dst->cnt[slot] < src->cnt[i])
				return false;
			if ((cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) && nn[slot] < src_nn[i])
				return false;
			dst->cnt[slot] -= src->cnt[i];
			if (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN)
				nn[slot] -= src_nn[i];
			if (dst->cnt[slot] == 0)
				dst->hash[slot] = 0;
		}
	return true;
}

static bool
add_enum_exact(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in)
{
	SiftPreaggElemEnum *dst = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, out);
	const SiftPreaggElemEnum *src = sift_pag_fact_enum(cd, in);
	uint32	   *nn = (uint32 *) sift_pag_fact_enum_nn(cd, out);
	const uint32 *src_nn = sift_pag_fact_enum_nn(cd, in);

	for (int i = 0; i < SIFT_PAG_ENUM_SLOTS; i++)
		if (src->hash[i] != 0)
		{
			int			slot = 0;

			while (slot < SIFT_PAG_ENUM_SLOTS && dst->hash[slot] != 0 && dst->hash[slot] != src->hash[i])
				slot++;
			if (slot == SIFT_PAG_ENUM_SLOTS || PG_UINT32_MAX - dst->cnt[slot] < src->cnt[i])
				return false;
			if ((cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) && PG_UINT32_MAX - nn[slot] < src_nn[i])
				return false;
			dst->hash[slot] = src->hash[i];
			dst->cnt[slot] += src->cnt[i];
			if (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN)
				nn[slot] += src_nn[i];
		}
	return true;
}

static bool
subtract_cell_exact(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *pc, const SiftPreaggGroupHdr *rc)
{
	if (pc->row_count < rc->row_count)
		return false;
	pc->row_count -= rc->row_count;
	for (int m = 0; m < cd->nmeasures; m++)
		if (!subtract_measure_i64((SiftPreaggMeasure *) sift_pag_measure(cd, pc, m), sift_pag_measure(cd, rc, m)))
			return false;
	if (cd->bin_meas && !subtract_bins_exact((SiftPreaggBins *) sift_pag_bins(cd, pc), sift_pag_bins(cd, rc)))
		return false;
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		uint64	   *fc = (uint64 *) sift_pag_fact_count(cd, pc);
		const uint64 rfc = *sift_pag_fact_count(cd, rc);

		if (*fc < rfc)
			return false;
		*fc -= rfc;
		for (int m = 0; m < cd->nmeasures; m++)
			if (!subtract_measure_i64((SiftPreaggMeasure *) sift_pag_fact_meas(cd, pc, m), sift_pag_fact_meas(cd, rc, m)))
				return false;
		if (cd->bin_meas && !subtract_bins_exact((SiftPreaggBins *) sift_pag_fact_bins(cd, pc), sift_pag_fact_bins(cd, rc)))
			return false;
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && !subtract_enum_exact(cd, pc, rc))
			return false;
	}
	return true;
}

static bool
add_cell_exact(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *pc, const SiftPreaggGroupHdr *ac)
{
	if (PG_UINT64_MAX - pc->row_count < ac->row_count)
		return false;
	pc->row_count += ac->row_count;
	for (int m = 0; m < cd->nmeasures; m++)
		if (!sift_preagg_measure_merge((SiftPreaggMeasure *) sift_pag_measure(cd, pc, m),
									   sift_pag_measure(cd, ac, m), false))
			return false;
	if (cd->bin_meas && !add_bins_exact((SiftPreaggBins *) sift_pag_bins(cd, pc), sift_pag_bins(cd, ac)))
		return false;
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		uint64	   *fc = (uint64 *) sift_pag_fact_count(cd, pc);
		const uint64 afc = *sift_pag_fact_count(cd, ac);

		if (PG_UINT64_MAX - *fc < afc)
			return false;
		*fc += afc;
		for (int m = 0; m < cd->nmeasures; m++)
			if (!sift_preagg_measure_merge((SiftPreaggMeasure *) sift_pag_fact_meas(cd, pc, m),
										   sift_pag_fact_meas(cd, ac, m), false))
				return false;
		if (cd->bin_meas && !add_bins_exact((SiftPreaggBins *) sift_pag_fact_bins(cd, pc), sift_pag_fact_bins(cd, ac)))
			return false;
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && !add_enum_exact(cd, pc, ac))
			return false;
	}
	return true;
}

static bool
remap_cell_key(const SiftPreaggCubeDesc *cd, const SiftPartDict *const *pdicts,
			   const SiftPartDict *const *sdicts, const SiftPreaggGroupHdr *in, SiftPreaggGroupHdr *key_out)
{
	*key_out = *in;
	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
	{
		if (d >= cd->ndims || (key_out->dim_null_mask & (1U << d)) != 0)
			key_out->keys[d] = 0;
		else if (sift_preagg_dict_dim(cd->dim_kind[d]))
		{
			uint32		mapped = 0;

			if (pdicts[d] == NULL || sdicts[d] == NULL ||
				(uint64) key_out->keys[d] >= sdicts[d]->n ||
				!dict_find_code(pdicts[d], sdicts[d], (uint32) key_out->keys[d], &mapped))
				return false;
			key_out->keys[d] = (int64) mapped;
		}
	}
	return true;
}

static bool
load_cube_dicts(Relation index, const SiftPart *part, const SiftPreaggCubeDesc *cd, const SiftPartDict *out[SIFT_PREAGG_MAX_DIMS])
{
	memset(out, 0, sizeof(const SiftPartDict *) * SIFT_PREAGG_MAX_DIMS);
	for (int d = 0; d < cd->ndims; d++)
		if (sift_preagg_dict_dim(cd->dim_kind[d]))
		{
			out[d] = sift_part_dict_load(index, part, cd->dim_leaf[d], SIFT_DICT_KIND_STR);
			if (out[d] == NULL)
				return false;
		}
	return true;
}

void *
sift_preagg_contrib_patch_parts(Relation index, const SiftPart *prior_part,
								const SiftPart *const *retired_parts, int nretired,
								const SiftPart *const *added_parts, int nadded,
								uint64 *out_len)
{
	const SiftPreaggPart *prior = sift_preagg_part_open(index, prior_part);
	SiftPreaggCubeDesc cd[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggSketchSpec sketches[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_SKETCHES] = {{{0}}};
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext cx;
	uint32		first_data[SIFT_PREAGG_MAX_CUBES][2] = {{0}};
	uint32	   *first_ptrs[SIFT_PREAGG_MAX_CUBES];
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}};
	SiftPartBuf dist = {0};
	void	   *result = NULL;
	int			ncubes;

	*out_len = 0;
	if (prior == NULL || prior->hdr.ncubes < 1 || prior->hdr.ncubes > SIFT_PREAGG_MAX_CUBES ||
		prior->hdr.ngranules != 1 || (nretired <= 0 && nadded <= 0))
		return NULL;
	ncubes = prior->hdr.ncubes;
	for (int k = 0; k < ncubes; k++)
	{
		cd[k] = prior->cube[k];
		first_ptrs[k] = first_data[k];
		if (cd[k].ndistinct != 0 || cd[k].nsketches != 0)
			return NULL;
		for (int m = 0; m < cd[k].nmeasures; m++)
			if (cd[k].meas_kind[m] != SIFT_PMEAS_INT64 && cd[k].meas_kind[m] != SIFT_PMEAS_NUM64)
				return NULL;
	}
	cx = sift_mem_allocset_create(outer, "sift preagg contrib patch");
	MemoryContextSwitchTo(cx);
	for (int k = 0; k < ncubes; k++)
	{
		SiftPreaggGran base = {0};
		const uint32 csize = sift_pag_cell_size(&cd[k]);
		const SiftPartDict *pdicts[SIFT_PREAGG_MAX_DIMS];
		SiftPartBuf extra = {0};

		if (!load_cube_dicts(index, prior_part, &cd[k], pdicts))
			goto done;
		sift_preagg_gran_read(index, prior, k, 0, &base);
		for (int a = 0; a < nadded; a++)
		{
			const SiftPreaggPart *ap = sift_preagg_part_open(index, added_parts[a]);
			const SiftPartDict *adicts[SIFT_PREAGG_MAX_DIMS];
			SiftPreaggGran add = {0};

			if (ap == NULL || ap->hdr.ncubes != ncubes || ap->hdr.ngranules != 1 ||
				!load_cube_dicts(index, added_parts[a], &cd[k], adicts))
				goto done;
			sift_preagg_gran_read(index, ap, k, 0, &add);
			for (uint32 i = 0; i < add.ncells; i++)
			{
				const SiftPreaggGroupHdr *ac = sift_pag_group(&cd[k], add.cells, i);
				SiftPreaggGroupHdr key;
				int			at;

				if (!remap_cell_key(&cd[k], pdicts, adicts, ac, &key))
					goto done;
				at = find_sorted_cell_key(&cd[k], base.cells, base.ncells, &key);
				if (at >= 0)
				{
					SiftPreaggGroupHdr *pc = (SiftPreaggGroupHdr *) sift_pag_group(&cd[k], base.cells, (uint32) at);

					if (pc->row_count == 0)
					{
						memcpy(pc, ac, csize);
						pc->dim_null_mask = key.dim_null_mask;
						memcpy(pc->keys, key.keys, sizeof(key.keys));
					}
					else if (!add_cell_exact(&cd[k], pc, ac))
						goto done;
				}
				else
				{
					const uint32 n_extra = (uint32) (extra.len / csize);
					bool		merged = false;

					for (uint32 e = 0; e < n_extra; e++)
					{
						SiftPreaggGroupHdr *ec = (SiftPreaggGroupHdr *) sift_pag_group(&cd[k], extra.data, e);

						if (sift_preagg_key_cmp(ec->dim_null_mask, ec->keys, key.dim_null_mask, key.keys, cd[k].ndims) == 0)
						{
							if (!add_cell_exact(&cd[k], ec, ac))
								goto done;
							merged = true;
							break;
						}
					}
					if (!merged)
					{
						sift_part_buf_append(&extra, &key, sizeof(key));
						sift_part_buf_append(&extra, ac + 1, csize - sizeof(*ac));
					}
				}
			}
		}
		for (int r = 0; r < nretired; r++)
		{
			const SiftPreaggPart *rp = sift_preagg_part_open(index, retired_parts[r]);
			const SiftPartDict *rdicts[SIFT_PREAGG_MAX_DIMS];
			SiftPreaggGran rem = {0};

			if (rp == NULL || rp->hdr.ncubes != ncubes || rp->hdr.ngranules != 1 ||
				!load_cube_dicts(index, retired_parts[r], &cd[k], rdicts))
				goto done;
			sift_preagg_gran_read(index, rp, k, 0, &rem);
			for (uint32 i = 0; i < rem.ncells; i++)
			{
				const SiftPreaggGroupHdr *rc = sift_pag_group(&cd[k], rem.cells, i);
				SiftPreaggGroupHdr key;
				int			at;

				if (!remap_cell_key(&cd[k], pdicts, rdicts, rc, &key))
					goto done;
				at = find_sorted_cell_key(&cd[k], base.cells, base.ncells, &key);
				if (at < 0 || !subtract_cell_exact(&cd[k], (SiftPreaggGroupHdr *) sift_pag_group(&cd[k], base.cells, (uint32) at), rc))
					goto done;
			}
		}
		for (uint32 i = 0; i < base.ncells; i++)
		{
			const SiftPreaggGroupHdr *pc = sift_pag_group(&cd[k], base.cells, i);

			if (pc->row_count > 0)
			{
				sift_part_buf_append(&cells[k], pc, csize);
				first_data[k][1]++;
			}
		}
		if (extra.len > 0)
		{
			const uint32 n_extra = (uint32) (extra.len / csize);

			sift_part_buf_append(&cells[k], extra.data, extra.len);
			first_data[k][1] += n_extra;
			if (first_data[k][1] > 1)
				qsort(cells[k].data, first_data[k][1], csize, contrib_cell_cmp);
		}
		cd[k].max_groups_per_gran = first_data[k][1];
	}
	MemoryContextSwitchTo(outer);
	result = sift_preagg_v2_assemble(ncubes, cd, sketches, 1, prior->hdr.flags, first_ptrs, cells, &dist, out_len);
done:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(cx);
	return result;
}
