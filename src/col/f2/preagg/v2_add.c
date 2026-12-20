#include "core/host.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/v2_int.h"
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
	bytes = ((Size) new_ng + 1) * sizeof(uint32);
	old = MemoryContextSwitchTo(b->cx);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		b->first[k] = repalloc(b->first[k], bytes);
		for (uint32 g = b->ng + 1; g <= new_ng; g++)
			b->first[k][g] = b->ncells[k];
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
	MemoryContext old = MemoryContextSwitchTo(b->gcx);

	sift_preagg_budget_add_granule(b->budget, granule_bytes, nrows, b->plan.ncols);
	for (int k = 0; k < b->plan.ncubes; k++)
		used_all += b->cells[k].len + b->plan.cube[k].nsketches * sizeof(SiftPreaggSketchSpec);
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
			sift_preagg_v2_cube_granule(&b->plan.cube[k], b->plan.sketches[k], cols, b->plan.ncols, nrows, dicts, selected, &b->plan, &cells, &dist, &ncells, &cflags) &&
			(uint64) b->ncells[k] + ncells <= PG_UINT32_MAX &&
			b->dist.len + dist.len <= off_max &&
			used_all + cells.len + dist.len <= SIFT_PAG_AGG_CAP &&
			(exempt ? sift_preagg_v2_exempt_fits(b->budget, cells.len + dist.len)
					: sift_preagg_v2_fits(b->budget, elements, cells.len + dist.len));
		if (ok)
		{
			uint64		dir_off = sizeof(SiftPreaggSecHdr) + (uint64) b->plan.ncubes * sizeof(SiftPreaggCubeDesc);

			for (int j = 0; j < b->plan.ncubes - 1; j++)
				dir_off += dir_bytes + b->plan.cube[j].nsketches * sizeof(SiftPreaggSketchSpec) + (j == k ? cells.len : b->cells[j].len);
			if (k < b->plan.ncubes - 1)
				dir_off += b->cells[k].len;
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

void *
sift_preagg_v2_finish_ng(SiftPreaggBuild *b, uint32 ng, uint64 *len)
{
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	void	   *sec;

	sift_preagg_v2_grow(b, ng);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		cube[k] = b->plan.cube[k];
		cube[k].flags |= b->cube_flags[k];
	}
	sec = sift_preagg_v2_assemble(b->plan.ncubes, cube, b->plan.sketches, ng, b->flags, b->first, b->cells, &b->dist, len);
	/* Release multi-MB staging buffers before part write; small ones stay for bulk scratch teardown without mid-heap holes */
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		if (b->cells[k].cap > (UINT64CONST(1) << 20))
			sift_part_buf_free(&b->cells[k]);
		if (b->first[k] != NULL && ((Size) b->ng + 1) * sizeof(uint32) > (1u << 20))
			pfree(b->first[k]);
	}
	if (b->dist.cap > (UINT64CONST(1) << 20))
		sift_part_buf_free(&b->dist);
	MemoryContextDelete(b->gcx);
	return sec;
}
