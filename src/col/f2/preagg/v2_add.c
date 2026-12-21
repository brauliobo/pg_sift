#include "core/host.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/engine.h"
#include "core/limits.h"

void
sift_preagg_v2_grow(SiftPreaggBuild *b, uint32 new_ng)
{
	MemoryContext old;
	Size		bytes;

	if (new_ng <= b->ng)
		return;
	if (b->ng <= PG_UINT32_MAX / 2)
		new_ng = Max(new_ng, b->ng * 2);
	const Size	staged_old = ((Size) b->ng + 1) * sizeof(uint64);
	const Size	staged_new = ((Size) new_ng + 1) * sizeof(uint64);

	bytes = ((Size) new_ng + 1) * sizeof(uint32);
	old = MemoryContextSwitchTo(b->cx);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		b->first[k] = repalloc(b->first[k], bytes);
		for (uint32 g = b->ng + 1; g <= new_ng; g++)
			b->first[k][g] = b->ncells[k];
		if (b->staged_at[k] != NULL)
			b->staged_at[k] = repalloc0(b->staged_at[k], staged_old, staged_new);
	}
	b->ng = new_ng;
	MemoryContextSwitchTo(old);
}

void
sift_preagg_v2_skip_granule(SiftPreaggBuild *b, uint32 g)
{
	sift_preagg_v2_grow(b, g + 1);
	for (int k = 0; k < b->plan.ncubes; k++)
		b->first[k][g + 1] = b->ncells[k];
}

bool
sift_preagg_v2_add_selected(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts,
							const bool *selected, uint64 granule_bytes)
{
	const uint64 off_max = (uint64) sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF);
	const uint64 dir_bytes = MAXALIGN(((uint64) b->ng + 1) * sizeof(uint32));
	uint64		used_all = sizeof(SiftPreaggSecHdr) + (uint64) b->plan.ncubes * (sizeof(SiftPreaggCubeDesc) + dir_bytes) + b->dist.len;
	bool		all = true;
	MemoryContext old;

	sift_preagg_build_seal(b, g);
	old = MemoryContextSwitchTo(b->gcx);
	sift_preagg_budget_add_granule(b->budget, granule_bytes, nrows, b->plan.ncols);
	if (selected == NULL)
		b->member_rows += nrows;
	else
		for (int r = 0; r < nrows; r++)
			b->member_rows += selected[r] ? 1 : 0;
	for (int k = 0; k < b->plan.ncubes; k++)
		used_all += sift_preagg_build_cube_bytes(b, k) + b->plan.cube[k].nsketches * sizeof(SiftPreaggSketchSpec);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		SiftPartBuf cells = {0},
					dist = {0};
		uint32		ncells = 0;
		uint8		cflags = 0;
		const bool	elements = (b->plan.cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
		bool		ok;
		const bool	exempt = (b->plan.exempt >> k) & 1;
		const uint64 min_bytes = nrows > 0 ? sift_pag_cell_size(&b->plan.cube[k]) : 0;

		ok = (exempt ? sift_preagg_v2_exempt_fits(b->budget, min_bytes)
						: sift_preagg_v2_fits(b->budget, elements, min_bytes)) &&
			sift_preagg_v2_cube_granule(&b->plan.cube[k], b->plan.sketches[k], cols, b->plan.ncols, nrows, dicts, selected, &b->plan, b->budget, &cells, &dist, &ncells, &cflags) &&
			(uint64) b->ncells[k] + ncells <= PG_UINT32_MAX &&
			b->dist.len + dist.len <= off_max &&
			used_all + cells.len + dist.len <= SIFT_PAG_AGG_CAP &&
			(exempt ? sift_preagg_v2_exempt_fits(b->budget, cells.len + dist.len)
					: sift_preagg_v2_fits(b->budget, elements, cells.len + dist.len));
		if (ok)
		{
			uint64		dir_off = sizeof(SiftPreaggSecHdr) + (uint64) b->plan.ncubes * sizeof(SiftPreaggCubeDesc);

			for (int j = 0; j < b->plan.ncubes - 1; j++)
				dir_off += dir_bytes + b->plan.cube[j].nsketches * sizeof(SiftPreaggSketchSpec) + (j == k ? cells.len : sift_preagg_build_cube_bytes(b, j));
			if (k < b->plan.ncubes - 1)
				dir_off += sift_preagg_build_cube_bytes(b, k);
			ok = dir_off <= off_max && used_all + cells.len + dist.len <= PG_UINT32_MAX;
		}
		b->first[k][g] = b->ncells[k];
		if (ok)
		{
			SiftPreaggCubeDesc *cd = &b->plan.cube[k];
			const uint32 csize = sift_pag_cell_size(cd);
			const uint32 nd = sift_pag_cell_ndist(cd);

			for (uint32 i = 0; i < ncells; i++)
			{
				const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) (cells.data + (uint64) i * csize);

				if (!((cd->flags & SIFT_PCUBE_ELEMENTS) != 0 && cd->ndims > 1 &&
					  (grp->dim_null_mask & (1u << (cd->ndims - 1))) != 0))
					b->cube_elems[k] += grp->row_count;
				for (int j = 0; j < cd->nsketches; j++)
				{
					SiftPreaggSketchRef *ref = (SiftPreaggSketchRef *) sift_pag_sketch(cd, grp, j);

					if (ref->len != 0)
						ref->off += (uint32) b->dist.len;
				}
				for (uint32 slot = 0; slot < nd; slot++)
				{
					SiftPreaggDistRef *dref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) slot);

					if (dref->len != 0)
						dref->off += (uint32) b->dist.len;
				}
			}
			MemoryContextSwitchTo(b->cx);
			sift_part_buf_append(&b->cells[k], cells.data, cells.len);
			sift_part_buf_append(&b->dist, dist.data, dist.len);
			MemoryContextSwitchTo(b->gcx);
			b->ncells[k] += ncells;
			sift_preagg_budget_use(b->budget, exempt, elements, cells.len + dist.len);
			used_all += cells.len + dist.len;
			b->cube_flags[k] |= cflags;
		}
		all &= ok;
		MemoryContextReset(b->gcx);
	}
	MemoryContextSwitchTo(old);
	for (int k = 0; k < b->plan.ncubes; k++)
		b->first[k][g + 1] = b->ncells[k];
	return all;
}

bool
sift_preagg_v2_add_granule(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 granule_bytes)
{ return sift_preagg_v2_add_selected(b, g, cols, nrows, dicts, NULL, granule_bytes); }

void *
sift_preagg_v2_finish(SiftPreaggBuild *b, uint64 *len)
{ return sift_preagg_v2_finish_ng(b, b->ng, len); }

const uint64 *
sift_preagg_v2_cube_elems(const SiftPreaggBuild *b)
{ return b != NULL ? b->cube_elems : NULL; }

uint64
sift_preagg_v2_member_rows(const SiftPreaggBuild *b)
{ return b != NULL ? b->member_rows : 0; }

static int
cell_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = a;
	const SiftPreaggGroupHdr *y = b;

	return sift_preagg_key_cmp(x->dim_null_mask, x->keys, y->dim_null_mask, y->keys, SIFT_PREAGG_MAX_DIMS);
}

static void
remap_cell(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *cell, const SiftDictEnc *const *dicts, int ndicts,
		   const SiftPartBuf *old, SiftPartBuf *dist)
{
	for (int d = 0; cell->row_count != 0 && d < cd->ndims; d++)
	{
		const uint16 leaf = cd->dim_leaf[d];
		const SiftDictEnc *dict = sift_preagg_dict_dim(cd->dim_kind[d]) && leaf < ndicts ? dicts[leaf] : NULL;

		if (dict != NULL && dict->row_codes != NULL && !(cell->dim_null_mask & (1U << d)))
			cell->keys[d] = dict->row_codes[cell->keys[d]];
	}
	for (int s = 0; s < cd->nsketches; s++)
	{
		SiftPreaggSketchRef *ref = (SiftPreaggSketchRef *) sift_pag_sketch(cd, cell, s);

		if (ref->len > 0)
		{
			sift_part_buf_append(dist, old->data + ref->off, ref->len);
			ref->off = dist->len - ref->len;
		}
	}
	for (uint32 slot = 0; slot < sift_pag_cell_ndist(cd); slot++)
	{
		const uint16 leaf = cd->dist_leaf[cd->bin_meas ? slot / (SIFT_PAG_NBINS + 1) : slot];
		const SiftDictEnc *dict = leaf < ndicts ? dicts[leaf] : NULL;
		SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, cell, slot);
		const uint8 *bytes = (const uint8 *) old->data + ref->off;

		if ((ref->mode == SIFT_PDIST_INLINE_U32 || ref->len != 0) && dict != NULL && dict->row_codes != NULL)
		{
			*ref = sift_preagg_distinct_remap(dist, ref, bytes, dict);
			if (ref->mode == SIFT_PDIST_OVERFLOW)
				cell->flags |= SIFT_PGRP_DIST_OVERFLOW;
		}
		else if (ref->len != 0)
		{
			ref->off = dist->len;
			sift_part_buf_append(dist, bytes, ref->len);
		}
	}
}

static bool
remap_granule(const SiftPreaggCubeDesc *cd, char *cells, uint32 n, uint32 size, const SiftDictEnc *const *dicts,
			  int ndicts, const SiftPartBuf *src_dist, SiftPartBuf *dist, uint64 dist_cap)
{
	for (uint32 i = 0; i < n; i++)
	{
		remap_cell(cd, (SiftPreaggGroupHdr *) (cells + (uint64) i * size), dicts, ndicts, src_dist, dist);
		if (dist->len > dist_cap)
			return false;
	}
	if (n > 1)
		qsort(cells, n, size, cell_cmp);
	return true;
}

/* remaps the cells of cube k granule by granule, staging the sealed ones again */
static bool
remap_cube(SiftPreaggBuild *b, int k, uint32 ng, const SiftDictEnc *const *dicts, int ndicts, SiftPartBuf *dist,
		   uint64 dist_cap)
{
	const SiftPreaggCubeDesc *cd = &b->plan.cube[k];
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 *first = b->first[k];
	SiftPartBuf staged = {0},
				scratch = {0},
				packed = {0};
	uint64	   *at = b->sealed > 0 ? palloc0_array(uint64, (Size) b->ng + 1) : NULL;

	for (uint32 g = 0; g < ng; g++)
	{
		const uint32 n = first[g + 1] - first[g];
		char	   *cells = n > 0 ? sift_preagg_build_granule_cells(b, k, g, &scratch) : NULL;

		if (!remap_granule(cd, cells, n, size, dicts, ndicts, &b->dist, dist, dist_cap))
			return false;
		if (g < b->sealed)
		{
			if (n > 0)
				sift_preagg_build_stage_run(b->stage_alg, &staged, &packed, cells, (uint64) n * size);
			at[g + 1] = staged.len;
		}
	}
	if (at != NULL)
	{
		sift_part_buf_free(&b->staged[k]);
		pfree(b->staged_at[k]);
		b->staged[k] = staged;
		b->staged_at[k] = at;
	}
	sift_part_buf_free(&scratch);
	sift_part_buf_free(&packed);
	return true;
}

bool
sift_preagg_v2_remap_images(SiftPreaggBuild *b, uint32 ng, const SiftDictEnc *const *dicts, int ndicts)
{
	SiftPartBuf dist = {0};
	SiftPreaggBudget budget = *b->budget;
	uint64 cells_bytes = 0;
	bool fits = true;

	Assert(ng <= b->ng);
	for (int k = 0; k < b->plan.ncubes; k++)
		cells_bytes += sift_preagg_build_cube_bytes(b, k);
	for (int k = 0; fits && k < b->plan.ncubes; k++)
		fits = remap_cube(b, k, ng, dicts, ndicts, &dist, SIFT_PAG_AGG_CAP - cells_bytes);
	budget.used_exempt = 0;
	fits = fits && sift_preagg_build_fits(b, ng, &dist, -1, 0, 0) &&
		sift_preagg_v2_exempt_fits(&budget, cells_bytes + dist.len);
	sift_part_buf_free(&b->dist);
	b->dist = dist;
	return fits;
}
