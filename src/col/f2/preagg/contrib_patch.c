/*
 * col/f2/preagg/contrib_patch.c - Per-state-stream exact signed patching
 * (prev - retired + replacement) with extrema multiplicity verification.
 */
#include "postgres.h"
#include "core/steps.h"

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

static uint32
finalize_patched_cube_cells(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *base,
							const SiftPartBuf *extra, uint32 csize, SiftPartBuf *out_cells)
{
	uint32		n = 0;

	for (uint32 i = 0; i < base->ncells; i++)
	{
		const SiftPreaggGroupHdr *pc = sift_pag_group(cd, base->cells, i);

		if (pc->row_count > 0)
		{
			sift_part_buf_append(out_cells, pc, csize);
			n++;
		}
	}
	if (extra->len > 0)
	{
		const uint32 n_extra = (uint32) (extra->len / csize);

		sift_part_buf_append(out_cells, extra->data, extra->len);
		n += n_extra;
		if (n > 1)
			qsort(out_cells->data, n, csize, contrib_cell_cmp);
	}
	return n;
}

static bool
open_patch_granule(Relation index, const SiftPart *part, int ncubes,
				   const SiftPreaggCubeDesc *cd, int k,
				   const SiftPartDict **dicts, SiftPreaggGran *gran)
{
	const SiftPreaggPart *pp = sift_preagg_part_open(index, part);

	if (pp == NULL || pp->hdr.ncubes != ncubes || pp->hdr.ngranules != 1 ||
		!load_cube_dicts(index, part, cd, dicts))
		return false;
	sift_preagg_gran_read(index, pp, k, 0, gran);
	return true;
}

static bool
apply_patch_parts(Relation index, const SiftPart *const *parts, int nparts, int ncubes,
				  const SiftPreaggCubeDesc *cd, int k, uint32 csize,
				  const SiftPartDict *const *pdicts, SiftPreaggGran *base,
				  SiftPartBuf *extra, bool subtract)
{
	for (int p = 0; p < nparts; p++)
	{
		const SiftPartDict *sdicts[SIFT_PREAGG_MAX_DIMS];
		SiftPreaggGran gran = {0};

		if (!open_patch_granule(index, parts[p], ncubes, cd, k, sdicts, &gran) || gran.ncells == 0)
			return false;
		SIFT_DISJOINT_WALK(cell_w, (uint64) gran.ncells);

		for (uint32 i = 0; i < gran.ncells; i++)
		{
			const SiftPreaggGroupHdr *sc = sift_pag_group(cd, gran.cells, i);
			SiftPreaggGroupHdr key;
			int			at;

			SIFT_WALK_STEP(cell_w);

			if (!remap_cell_key(cd, pdicts, sdicts, sc, &key))
				return false;
			at = find_sorted_cell_key(cd, base->cells, base->ncells, &key);
			if (subtract)
			{
				if (at < 0 || !sift_preagg_cell_subtract(cd, (SiftPreaggGroupHdr *) sift_pag_group(cd, base->cells, (uint32) at), sc))
					return false;
				continue;
			}
			if (at >= 0)
			{
				SiftPreaggGroupHdr *pc = (SiftPreaggGroupHdr *) sift_pag_group(cd, base->cells, (uint32) at);

				if (pc->row_count == 0)
				{
					memcpy(pc, sc, csize);
					pc->dim_null_mask = key.dim_null_mask;
					memcpy(pc->keys, key.keys, sizeof(key.keys));
				}
				else if (!sift_preagg_cell_merge(cd, pc, sc))
					return false;
			}
			else
			{
				const uint32 n_extra = (uint32) (extra->len / csize);
				bool		merged = false;
				SIFT_DISJOINT_WALK(extra_w, (uint64) n_extra);

				for (uint32 e = 0; e < n_extra; e++)
				{
					SiftPreaggGroupHdr *ec = (SiftPreaggGroupHdr *) sift_pag_group(cd, extra->data, e);

					SIFT_WALK_STEP(extra_w);

					if (sift_preagg_key_cmp(ec->dim_null_mask, ec->keys, key.dim_null_mask, key.keys, cd->ndims) == 0)
					{
						if (!sift_preagg_cell_merge(cd, ec, sc))
							return false;
						merged = true;
						break;
					}
				}
				if (!merged)
				{
					sift_part_buf_append(extra, &key, sizeof(key));
					sift_part_buf_append(extra, sc + 1, csize - sizeof(*sc));
				}
			}
		}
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
		if (base.ncells == 0 ||
			!apply_patch_parts(index, added_parts, nadded, ncubes, &cd[k], k, csize, pdicts, &base, &extra, false) ||
			!apply_patch_parts(index, retired_parts, nretired, ncubes, &cd[k], k, csize, pdicts, &base, &extra, true))
			goto done;
		first_data[k][1] = finalize_patched_cube_cells(&cd[k], &base, &extra, csize, &cells[k]);
		cd[k].max_groups_per_gran = first_data[k][1];
	}
	MemoryContextSwitchTo(outer);
	result = sift_preagg_v2_assemble(ncubes, cd, sketches, 1, prior->hdr.flags, first_ptrs, cells, &dist, out_len);
done:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(cx);
	return result;
}
